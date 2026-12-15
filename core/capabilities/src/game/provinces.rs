//! Provinces: every province, a province's land neighbors, and one
//! province's snapshot: its name, development, terrain, fort, buildings,
//! autonomy, culture, religion, unrest, trade, state, cores and claims, what
//! is being built or done there, and what the player can recruit there
//! (docs/game/provinces/provinces.md).
use super::{commands, modifiers, player::Eyes, signals, thousandths, with_state, Ctx, GResult, InWorld, Tag, World, WorldSession};
use eu4_harmony_core_native::containers;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::campaign::{
        building, classes, construction, country, geometry, globals, institution, map, province as field, terrain, unit_type, world as world_field,
    };
use eu4_harmony_core_native::objects::list;
use eu4_harmony_core_native::points::{GameFunction, Point};
use eu4_harmony_core_native::game_text;
use eu4_harmony_remote::provinces::args;
use eu4_harmony_remote::{
    countries::ModifierValue,
    provinces::{self as remote, Construction, Development, Fort, ProvinceKind, ProvinceSnapshot, StateKind},
    recruiting::Recruit,
    CountryTag, Date, ProvinceId, ProvinceList,
};

pub use super::army::UnitKind;
pub use super::geography::Province;

/// The provinces asked for that there are, in their order, or every
/// province. In the player's view a province the player has not discovered
/// has no owner or controller, as the map shows it.
pub fn list(WorldSession { m, world, view, .. }: WorldSession, args::List { provinces: asked }: args::List) -> GResult<Vec<remote::Province>> {
    let visible = signals::visibility_current(m, &world);
    let provinces = match asked {
        // The geography's whole list starts with a placeholder for number 0.
        None => with_state(|s| s.geography.provinces(m, &world, visible))?.into_iter().filter(|p| p.id != 0).collect(),
        Some(ProvinceList(ids)) => {
            let ids: Vec<u32> = ids.iter().map(|id| id.0).collect();
            with_state(|s| s.geography.named_provinces(m, &world, visible, &ids))?
        }
    };
    Ok(discovered(m, &world, Eyes::of(view, world.player), provinces)?.into_iter().map(listed).collect())
}

/// A province as the list gives it.
fn listed(p: Province) -> remote::Province {
    let tag = |tag: Option<Tag>| tag.map(|t| CountryTag(t.letters()));
    remote::Province {
        id: ProvinceId(p.id),
        kind: match (p.land, p.lake, p.impassable) {
            (_, true, _) => ProvinceKind::Lake,
            (true, _, true) => ProvinceKind::Wasteland,
            (true, _, false) => ProvinceKind::Land,
            (false, _, _) => ProvinceKind::Sea,
        },
        visible: p.visible,
        owner: tag(p.owner),
        controller: tag(p.controller),
    }
}

/// `provinces` with the owner and controller of those `eyes` see as terra
/// incognita left out.
fn discovered(m: &Memory, world: &World, eyes: Eyes, mut provinces: Vec<Province>) -> GResult<Vec<Province>> {
    if eyes.discovering().is_none() {
        return Ok(provinces);
    }
    for p in provinces.iter_mut().filter(|p| p.id != 0) {
        let address = with_state(|s| s.geography.province_address(m, world, p.id))?;
        if super::geography::undiscovered(m, eyes, address)? {
            (p.owner, p.controller) = (None, None);
        }
    }
    Ok(provinces)
}

/// The passable land provinces next to a province; none for a province an
/// army cannot stand on.
pub fn neighbors(
    WorldSession { m, world, .. }: WorldSession,
    args::Neighbors { province: ProvinceId(province) }: args::Neighbors,
) -> GResult<Vec<remote::Neighbor>> {
    let neighbors = with_state(|s| s.geography.neighbors(m, &world, province))?;
    Ok(neighbors.into_iter().map(|n| remote::Neighbor { province: ProvinceId(n.to), strait: n.strait }).collect())
}

// ---------- the snapshot ----------

/// The address of the province `id` that a caller seeing with `eyes` may
/// read: [`Status::NotFound`] for a number that names no province, and one
/// the player has not discovered refused as terra incognita.
pub(super) fn readable(m: &Memory, world: &impl InWorld, eyes: Eyes, id: u32) -> GResult<usize> {
    if id == 0 {
        return Err(eu4_harmony_remote::checks::provinces::not_found(0).into());
    }
    let address = with_state(|s| s.geography.province_address(m, world, id))?;
    if super::geography::undiscovered(m, eyes, address)? {
        return Err(eu4_harmony_remote::checks::provinces::not_discovered(id).into());
    }
    Ok(address)
}

/// A province's snapshot; [`Status::NotFound`] for a number that names no
/// province. In the player's view a province another country owns leaves
/// out its unrest, its constructions and its missionary, and one the player
/// has not discovered is refused as terra incognita.
pub fn province(session: WorldSession, args::Get { province: ProvinceId(id) }: args::Get) -> GResult<Box<ProvinceSnapshot>> {
    let address = session.readable_province(id)?;
    Ok(Box::new(snapshot(session.m, &session.world, address, session.eyes())?))
}

/// What a province has of each modifier `keys` name, as the game totals
/// the province's own set; one the player has not discovered is refused in
/// the player's view, as its snapshot is.
pub fn modifiers(session: WorldSession, args::Modifiers { province: ProvinceId(id), keys }: args::Modifiers) -> GResult<Vec<ModifierValue>> {
    let address = session.readable_province(id)?;
    modifiers::totals(session.m, address + field::MODIFIERS, &keys.0)
}

/// Whether a country can recruit a unit type in a province: (country,
/// province, unit type, special kind, any province, check resources,
/// reasons, ...), with the reasons appended to a `std::string`.
pub(super) const CAN_RECRUIT: GameFunction<10> = GameFunction::at(0x346570);
/// What the recruit command checks after it: (province, unit type); ships
/// need the province's port.
pub(super) const RECRUIT_PLACE: GameFunction<2> = GameFunction::at(0xa1fe50);
/// The game's local autonomy and unrest as it shows them: (unused, out,
/// province), as the scope values "local_autonomy" and "unrest".
const AUTONOMY: GameFunction<3> = GameFunction::at(0x6de950);
const UNREST: GameFunction<3> = GameFunction::at(0x6de660);
/// The manpower a province gives its owner, as the province view's
/// `manpower_value` shows it: (province, out, explanation, scratch, int*,
/// int*, flag), as the view calls it with no explanation.
const LOCAL_MANPOWER: GameFunction<7> = GameFunction::at(0xa0b740);
/// A province's supply limit for a country: (province, out, tag by value,
/// explanation, flag), as the supply limit trigger calls it.
const SUPPLY_LIMIT: GameFunction<5> = GameFunction::at(0x9fbce0);
/// The institutions' database: its getter, which makes it on first use.
pub(super) const INSTITUTIONS: GameFunction<0> = GameFunction::at(0x855ad0);

/// The most kinds of terrain or building believed.
const MOST_KINDS: usize = 10_000;

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(CAN_RECRUIT, "44 89 4c 24 20 4c 89 44 24 18 48 89 54 24 10 55 53 56 57 41 54 41 55 41 56 41 57", "recruit check"),
        // It reads the unit type's kind: regiments may go anywhere.
        Point::keep(RECRUIT_PLACE, "40 57 48 83 ec 20 44 8b 42 10 4c 8b c9 45 85 c0 0f 84 f2 00 00 00", "recruit place check").uses(&[unit_type::KIND]),
        // Local autonomy as the game shows it: the stored value between its bounds.
        Point::keep(
            AUTONOMY,
            "41 8b 80 28 04 00 00 89 02 41 8b 88 f0 2d 00 00 3b c1 0f 4f c8 89 0a 41 8b 80 f4 2d 00 00 3b c8 0f 4c c1 89 02 48 8b c2 c3",
            "local autonomy getter",
        ),
        // Unrest as the game shows it, from the province's own base.
        Point::keep(
            UNREST,
            "4c 89 4c 24 20 53 48 83 ec 20 41 8b 80 e4 2d 00 00 49 8b c8 4c 8d 44 24 48 89 44 24 48 48 8b da e8 9b 8c 32 00 48 8b c3 48 83 c4 20 5b c3",
            "unrest getter",
        ),
        // The province's save writer.
        Point::keep(0x9d782ausize, "49 8b 8f 40 04 00 00 48 8b 01 ff 50 40 84 c0 74 29 49 8b 87 40 04 00 00 8b 58 10", "province culture").uses(&[
            field::CULTURE,
            field::VALID,
            field::CULTURE_TOKEN,
        ]),
        Point::keep(0x9d7864usize, "49 8b 8f 48 04 00 00 48 8b 01 ff 50 40 84 c0 74 2c 49 8b 87 48 04 00 00 8b 98 d0 00 00 00", "province religion").uses(&[
            field::RELIGION,
            field::VALID,
            field::RELIGION_TOKEN,
        ]),
        Point::keep(0x9d7d15usize, "49 8b 87 58 04 00 00 8b 58 10", "province trade good").uses(&[field::TRADE_GOOD, field::TRADE_GOOD_TOKEN]),
        Point::keep(0x9d758eusize, "49 8b 87 e8 00 00 00 48 8b 98 a8 00 00 00 48 83 c3 10", "province trade node").uses(&[
            field::TRADE_NODE,
            field::TRADE_NODE_DEFINITION,
            field::TRADE_NODE_KEY,
        ]),
        Point::keep(0x9d8ea7usize, "49 8b 87 60 09 00 00 48 85 c0 74 15 48 8b 40 08 44 8b 40 14", "province center of trade").uses(&[
            field::CENTER_OF_TRADE,
            field::CENTER_OF_TRADE_DATA,
            field::CENTER_OF_TRADE_LEVEL,
        ]),
        Point::keep(0x9d75c8usize, "41 f6 87 58 09 00 00 04", "province in a trade company").uses(&[field::HIDDEN, field::TRADE_COMPANY_BIT as usize]),
        // is_city: the bit 4 of the byte.
        Point::keep(0x9d7914usize, "41 0f b6 9f 58 09 00 00 c0 eb 04 80 e3 01", "province is a city").uses(&[field::HIDDEN]),
        Point::keep(0x9d7962usize, "41 8b 9f f8 03 00 00", "province colony size").uses(&[field::COLONY_SIZE]),
        Point::keep(0x9d7c64usize, "41 8b 9f 94 08 00 00", "province missionary progress").uses(&[field::MISSIONARY_PROGRESS]),
        Point::keep(0x9d754eusize, "49 8d 97 90 04 00 00", "province cores").uses(&[field::CORES]),
        Point::keep(0x9d893eusize, "49 8b 8f f0 02 00 00 49 8b 87 f8 02 00 00", "province named modifiers")
            .uses(&[field::NAMED_MODIFIERS, field::NAMED_MODIFIERS + 8]),
        // A province's own modifiers, a value read from them.
        Point::keep(0xa1091cusize, "49 8d 8d 98 09 00 00 e8 a8 62 ed ff", "province modifiers").uses(&[field::MODIFIERS]),
        // Whether a claim is permanent walks the claims.
        Point::keep(
            0xa07294usize,
            "48 8b 81 c0 04 00 00 4c 8b c2 48 85 c0 74 23 4c 8b ca 49 c1 e9 20 66 0f 1f 44 00 00 48 8b 10 48 c1 ea 20 66 41 3b d1 74 10 48 8b 40 10",
            "province claims",
        )
        .uses(&[field::CLAIMS, list::NEXT]),
        // is_state, and has_state_edict through the state.
        Point::keep(0xce2eb2usize, "48 83 bc 0a e0 02 00 00 00", "province state").uses(&[field::STATE]),
        Point::keep(0xcf57f2usize, "48 8b 8c 0a e0 02 00 00 48 85 c9 74 c3 48 8b 49 28 48 85 c9 74 ba 48 8b 43 68 48 39 41 10", "province state edict")
            .uses(&[field::STATE, field::STATE_EDICT, field::EDICT_DEFINITION]),
        Point::keep(0xcf585eusize, "48 83 c2 10", "state edict key").uses(&[field::EDICT_KEY]),
        // The writer walks the constructions, writing each under its kind.
        Point::keep(
            0x9d8a5busize,
            "49 8b 9f d8 04 00 00 48 85 db 74 2f 66 0f 1f 84 00 00 00 00 00 48 8b 33 4c 8b 73 10 49 8b de 8b 56 08",
            "province constructions",
        )
        .uses(&[field::CONSTRUCTIONS, list::NEXT, construction::KIND]),
        Point::keep(0x24f9e8usize, "48 83 c1 20", "construction start").uses(&[construction::START]),
        Point::keep(0xa1bc53usize, "48 8d 4e 24", "construction end").uses(&[construction::END]),
        // The building construction's progress method answers its progress.
        Point::keep(0x24fff0usize, "8b 41 30 89 02 48 8b c2", "construction progress").uses(&[construction::PROGRESS]),
        Point::keep(0xcd1db1usize, "48 8b 4f 40", "construction country").uses(&[construction::COUNTRY]),
        Point::keep(0x25368dusize, "48 8b 87 80 00 00 00 8b 58 14", "building construction's building").uses(&[construction::MAKES, building::INDEX]),
        Point::keep(0x9d9977usize, "48 8b 8b 80 00 00 00", "military construction's unit type").uses(&[construction::MAKES]),
        Point::keep(LOCAL_MANPOWER, "48 89 5c 24 18 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 d0 48 81 ec 30 01 00 00", "province manpower getter"),
        Point::keep(
            SUPPLY_LIMIT,
            "48 89 5c 24 18 48 89 54 24 10 48 89 4c 24 08 55 56 57 41 54 41 55 41 56 41 57 48 8d 6c 24 e0 48 81 ec 20 01 00 00",
            "province supply limit getter",
        ),
        Point::keep(INSTITUTIONS, "48 83 ec 28 ba 08 00 00 00 65 48 8b 04 25 58 00 00 00", "institutions database"),
        // An institution by its index, from the database's vector.
        Point::keep(0x8571f0usize, "48 8b 41 10 8b d2 48 8b 04 d0 c3", "institution by index").uses(&[institution::DATABASE_LIST]),
        // The institution's name: its key, looked up.
        Point::keep(0x1f786eusize, "48 8d 51 18", "institution key").uses(&[institution::KEY]),
        // Whether an institution has appeared in the world.
        Point::keep(0x770fe0usize, "48 8b 81 a0 22 00 00 8b 52 10 83 3c 90 00 0f 95 c0 c3", "institution appeared")
            .uses(&[world_field::INSTITUTIONS, institution::INDEX]),
        // A province's progress toward an institution.
        Point::keep(0xa28650usize, "48 8b 81 d0 00 00 00 45 8b 40 10 42 8b 0c 80 48 8b c2 89 0a c3", "province institution progress")
            .uses(&[field::INSTITUTIONS, institution::INDEX]),
        Point::keep(0x9d7fc7usize, "41 8b 9f 2c 04 00 00", "province devastation").uses(&[field::DEVASTATION]),
        Point::keep(0x9d88f0usize, "45 8b 87 a0 05 00 00", "province separatism").uses(&[field::SEPARATISM]),
        // The country state's writer, before the token prosperity.
        Point::keep(0xabbae8usize, "8b 59 18", "state prosperity").uses(&[field::STATE_PROSPERITY]),
    ]
}

fn snapshot(m: &Memory, ctx: &World, address: usize, eyes: Eyes) -> GResult<ProvinceSnapshot> {
    let geometry = m.ptr(address + field::GEOMETRY)?;
    let tag_at = |at: usize| -> GResult<Option<Tag>> { Ok(Some(Tag(m.u64(address + at)?)).filter(|t| t.valid())) };
    let letters = |tag: Option<Tag>| tag.map(|t| CountryTag(t.letters()));
    let mothballed = m.u8(address + field::MOTHBALL)? == field::MOTHBALLED;
    let owner = tag_at(field::OWNER)?;
    // The province view shows another country's province without these.
    let all = eyes.sees_inside(owner);
    let flags = m.u8(address + field::HIDDEN)?;
    let (state, edict) = state_of(m, address, owner)?;
    let constructions = constructions(m, ctx, address)?;
    let missionary = constructions.iter().any(|c| c.kind == "missionary_construction");
    let colony = m.i32(address + field::COLONY_SIZE)?;
    let (tax, production, manpower) = super::geography::development_parts(m, address)?;
    Ok(ProvinceSnapshot {
        id: ProvinceId(m.u32(address + field::ID)?),
        name: text_at(m, geometry + geometry::NAME)?,
        owner: letters(owner),
        controller: letters(tag_at(field::CONTROLLER)?),
        development: Development { tax: thousandths(tax), production: thousandths(production), manpower: thousandths(manpower) },
        terrain: terrain_of(m, geometry)?,
        fort: Fort { level: m.i32(address + if mothballed { field::FORT_LEVEL_MOTHBALLED } else { field::FORT_LEVEL })?, mothballed },
        buildings: buildings(m, address)?,
        autonomy: thousandths(shown(m, AUTONOMY, address)?),
        culture: token_key(m, address, field::CULTURE, field::CULTURE_TOKEN, true)?,
        religion: token_key(m, address, field::RELIGION, field::RELIGION_TOKEN, true)?,
        trade_good: token_key(m, address, field::TRADE_GOOD, field::TRADE_GOOD_TOKEN, false)?,
        unrest: if all { Some(thousandths(shown(m, UNREST, address)?)) } else { None },
        trade_node: trade_node_of(m, address)?,
        center_of_trade: center_of_trade(m, address)?,
        trade_company: flags & field::TRADE_COMPANY_BIT != 0,
        state,
        edict,
        cores: vector_tags(m, ctx, address + field::CORES)?,
        claims: list_items(m, address + field::CLAIMS)?.into_iter().map(|tag| country_tag(m, ctx, Tag(tag as u64))).collect::<GResult<_>>()?,
        constructions: if all { Some(constructions) } else { None },
        missionary: if all && missionary { Some(thousandths(m.i32(address + field::MISSIONARY_PROGRESS)?)) } else { None },
        colony_size: if colony > 0 && flags & field::CITY_BIT == 0 { Some(thousandths(colony)) } else { None },
        named_modifiers: modifiers::named_modifiers(m, pointers(m, address + field::NAMED_MODIFIERS)?, eyes == Eyes::All)?,
        prosperity: prosperity(m, address)?,
        devastation: thousandths(m.i32(address + field::DEVASTATION)?),
        local_manpower: thousandths(local_manpower(m, address)?),
        supply_limit: thousandths(supply_limit(m, address, ctx.player.seen_as())?),
        separatism: m.i32(address + field::SEPARATISM)?,
        institutions: institutions(m, ctx, address)?,
    })
}

/// The pointers in a vector (begin, end) of them at `vector`.
fn pointers(m: &Memory, vector: usize) -> GResult<Vec<usize>> {
    let begin = m.ptr(vector)?;
    let count = containers::span(begin, m.ptr(vector + 8)?, 8, MOST_KINDS)?;
    (0..count).map(|i| Ok(m.ptr(begin + i * 8)?)).collect()
}

/// The prosperity of the province's state; none in a territory.
fn prosperity(m: &Memory, province: usize) -> GResult<Option<f64>> {
    let state = m.ptr(province + field::STATE)?;
    if state == 0 {
        return Ok(None);
    }
    Ok(Some(thousandths(m.i32(state + field::STATE_PROSPERITY)?)))
}

/// The manpower the province gives its owner, fixed point, as the province
/// view asks it: no explanation, the rest the view's zeros.
fn local_manpower(m: &Memory, province: usize) -> GResult<i32> {
    let mut out = 0i32;
    let mut scratch = [0u64; 2];
    let (mut first, mut second) = (0i32, 0i32);
    let ptr = &mut out as *mut i32 as usize;
    let args = [province, ptr, 0, scratch.as_mut_ptr() as usize, &mut first as *mut i32 as usize, &mut second as *mut i32 as usize, 0];
    if LOCAL_MANPOWER.call(m, args)? != ptr {
        return Err("the manpower getter returned an unexpected pointer".to_string().into());
    }
    Ok(out)
}

/// The province's supply limit for the country `seen_as`, fixed point, as
/// the map's tooltip asks it: the tooltip's country is the game's own
/// "player's country".
fn supply_limit(m: &Memory, province: usize, seen_as: Tag) -> GResult<i32> {
    let mut out = 0i32;
    let ptr = &mut out as *mut i32 as usize;
    if SUPPLY_LIMIT.call(m, [province, ptr, seen_as.0 as usize, 0, 0])? != ptr {
        return Err("the supply limit getter returned an unexpected pointer".to_string().into());
    }
    Ok(out)
}

/// The province's progress toward each institution that has appeared in
/// the world, as the map's tooltip lists them.
fn institutions(m: &Memory, ctx: &impl InWorld, province: usize) -> GResult<Vec<remote::InstitutionProgress>> {
    let database = INSTITUTIONS.call(m, [])?;
    let first = m.ptr(database + institution::DATABASE_LIST)?;
    let count = containers::span(first, m.ptr(database + institution::DATABASE_LIST + 8)?, 8, MOST_KINDS)?;
    let world = ctx.world();
    let appeared = i32s(m, world.addr() + world_field::INSTITUTIONS)?;
    let progress = i32s(m, province + field::INSTITUTIONS)?;
    let mut out = Vec::new();
    for slot in 0..count {
        let it = m.ptr(first + slot * 8)?;
        let index = m.i32(it + institution::INDEX)?;
        if index as usize != slot {
            return Err(format!("institution {index} is in slot {slot}").into());
        }
        if appeared.get(slot).copied().unwrap_or(0) == 0 {
            continue;
        }
        let Some(&value) = progress.get(slot) else {
            return Err(format!("the province has no progress for institution {slot}").into());
        };
        out.push(remote::InstitutionProgress { institution: text_at(m, it + institution::KEY)?, progress: thousandths(value) });
    }
    Ok(out)
}

/// The i32s of a vector (begin, end) at `vector`.
pub(super) fn i32s(m: &Memory, vector: usize) -> GResult<Vec<i32>> {
    let begin = m.ptr(vector)?;
    let count = containers::span(begin, m.ptr(vector + 8)?, 4, MOST_KINDS)?;
    (0..count).map(|i| Ok(m.i32(begin + i * 4)?)).collect()
}

/// One of the province's scope values the game computes as it shows them:
/// (unused, out, province).
fn shown(m: &Memory, getter: GameFunction<3>, province: usize) -> GResult<i32> {
    let mut out = 0i32;
    let ptr = &mut out as *mut i32 as usize;
    if getter.call(m, [0, ptr, province])? != ptr {
        return Err("province getter returned an unexpected pointer".to_string().into());
    }
    Ok(out)
}

/// The key of the object at `province + at`, the name of its token at
/// `token`; None for none, or, when `valid`, for one its validity method
/// says is not.
fn token_key(m: &Memory, province: usize, at: usize, token: usize, valid: bool) -> GResult<Option<String>> {
    let object = m.ptr(province + at)?;
    if object == 0 || (valid && m.call(m.vslot(object, field::VALID)?, &[object])? as u8 == 0) {
        return Ok(None);
    }
    let token = m.u32(object + token)?;
    Ok(Some(commands::type_name(m, token).ok_or_else(|| format!("token {token:#x} has no name"))?))
}

/// The key of the province's trade node.
fn trade_node_of(m: &Memory, province: usize) -> GResult<Option<String>> {
    let node = m.ptr(province + field::TRADE_NODE)?;
    if node == 0 {
        return Ok(None);
    }
    let definition = m.ptr(node + field::TRADE_NODE_DEFINITION)?;
    if definition == 0 {
        return Err("a trade node without its definition".to_string().into());
    }
    Ok(Some(text_at(m, definition + field::TRADE_NODE_KEY)?))
}

fn center_of_trade(m: &Memory, province: usize) -> GResult<i32> {
    let center = m.ptr(province + field::CENTER_OF_TRADE)?;
    if center == 0 {
        return Ok(0);
    }
    Ok(m.i32(m.ptr(center + field::CENTER_OF_TRADE_DATA)? + field::CENTER_OF_TRADE_LEVEL)?)
}

/// Whether it is in its owner's state or a territory, and the state's
/// edict.
fn state_of(m: &Memory, province: usize, owner: Option<Tag>) -> GResult<(Option<StateKind>, Option<String>)> {
    if owner.is_none() {
        return Ok((None, None));
    }
    let state = m.ptr(province + field::STATE)?;
    if state == 0 {
        return Ok((Some(StateKind::Territory), None));
    }
    let edict = m.ptr(state + field::STATE_EDICT)?;
    let key = if edict == 0 { None } else { Some(text_at(m, m.ptr(edict + field::EDICT_DEFINITION)? + field::EDICT_KEY)?) };
    Ok((Some(StateKind::State), key))
}

/// The tags in a vector (begin, end) of tags at `vector`, each a country's.
fn vector_tags(m: &Memory, ctx: &impl InWorld, vector: usize) -> GResult<Vec<CountryTag>> {
    let begin = m.ptr(vector)?;
    let count = containers::span(begin, m.ptr(vector + 8)?, 8, MOST_KINDS)?;
    (0..count).map(|i| country_tag(m, ctx, Tag(m.u64(begin + i * 8)?))).collect()
}

/// The items of a [`list`] at `at`, in its order.
fn list_items(m: &Memory, at: usize) -> GResult<Vec<usize>> {
    Ok(containers::items(m, at, MOST_KINDS)?)
}

/// A tag the game keeps, checked to be a country's.
fn country_tag(m: &Memory, ctx: &impl InWorld, tag: Tag) -> GResult<CountryTag> {
    super::country(m, ctx, tag)?;
    Ok(CountryTag(tag.letters()))
}

/// The constructions in the province, each with its kind's key.
fn constructions(m: &Memory, ctx: &impl InWorld, province: usize) -> GResult<Vec<Construction>> {
    let mut out = Vec::new();
    for c in list_items(m, province + field::CONSTRUCTIONS)? {
        let token = m.u32(c + construction::KIND)?;
        let kind = commands::type_name(m, token).ok_or_else(|| format!("construction token {token:#x} has no name"))?;
        let country = Tag(m.u64(c + construction::COUNTRY)?);
        let makes = match kind.as_str() {
            "building_construction" => Some(text_at(m, m.ptr(c + construction::MAKES)? + building::NAME)?),
            "military_construction" => {
                let made = m.ptr(c + construction::MAKES)?;
                if made != 0 && m.ptr(made)? == m.at(classes::UNIT_TYPE) {
                    Some(text_at(m, made + unit_type::NAME)?)
                } else {
                    None
                }
            }
            _ => None,
        };
        out.push(Construction {
            kind,
            country: if country.valid() { Some(country_tag(m, ctx, country)?) } else { None },
            progress: thousandths(m.i32(c + construction::PROGRESS)?),
            start: Date(m.i32(c + construction::START)?),
            end: Date(m.i32(c + construction::END)?),
            makes,
        });
    }
    Ok(out)
}

/// The game text of the `std::string` at `string`, as Unicode: a name or a
/// key.
fn text_at(m: &Memory, string: usize) -> GResult<String> {
    Ok(game_string::key(m, string)?)
}

/// The key of the province's terrain, checked to be one of the map's.
fn terrain_of(m: &Memory, geometry: usize) -> GResult<Option<String>> {
    let terrain = m.ptr(geometry + geometry::TERRAIN_TYPE)?;
    if terrain == 0 {
        return Ok(None);
    }
    let map = m.ptr(m.at(globals::MAP))?;
    let first = m.ptr(map + map::TERRAINS)?;
    let count = containers::span(first, m.ptr(map + map::TERRAINS + 8)?, 8, MOST_KINDS)?;
    if !(0..count).any(|i| m.ptr(first + i * 8).ok() == Some(terrain)) {
        return Err("the province's terrain is not one of the map's".to_string().into());
    }
    Ok(Some(text_at(m, terrain + terrain::NAME)?))
}

/// The keys of the buildings in the province: the slots holding a building,
/// each at its building's index.
fn buildings(m: &Memory, province: usize) -> GResult<Vec<String>> {
    let first = m.ptr(province + field::BUILDINGS)?;
    let count = containers::span(first, m.ptr(province + field::BUILDINGS + 8)?, field::BUILDING_SLOT, MOST_KINDS)?;
    let mut out = Vec::new();
    for slot in 0..count {
        let building = m.ptr(first + slot * field::BUILDING_SLOT)?;
        if building == 0 {
            continue;
        }
        match m.u32(building + building::INDEX)? as usize {
            0 => continue,
            index if index != slot => return Err(format!("building {index} is in slot {slot}").into()),
            _ => out.push(text_at(m, building + building::NAME)?),
        }
    }
    Ok(out)
}

/// The unit type a country recruits of a kind; None for the placeholder
/// that stands for none.
pub fn unit_type(m: &Memory, country_address: usize, kind: UnitKind) -> GResult<Option<usize>> {
    let unit_type = m.ptr(country_address + country::UNIT_TYPES + kind.index() * 8)?;
    if unit_type == 0 || m.ptr(unit_type)? != m.at(classes::UNIT_TYPE) {
        return Ok(None);
    }
    if m.u32(unit_type + unit_type::KIND)? as usize != kind.index() {
        return Err(format!("the {kind:?} unit type is of another kind").into());
    }
    Ok(Some(unit_type))
}

/// Whether the player can recruit one of a unit type in a province now, and
/// the game's reasons why not, as lines of plain text
/// ([`game_text::plain`]): what the game's recruit command checks.
pub fn can_recruit(m: &Memory, ctx: &Ctx, province: usize, unit_type: usize) -> GResult<(bool, Vec<String>)> {
    // A regular unit (special kind 0), in a province of the country's own,
    // with its money, manpower and sailors checked.
    let (checked, text) = game_string::written(m, |reasons| CAN_RECRUIT.call(m, [ctx.country.addr(), province, unit_type, 0, 0, 1, reasons, 0, 0, 0]))?;
    let allowed = checked as u8 != 0 && RECRUIT_PLACE.call(m, [province, unit_type])? as u8 != 0;
    let reasons = game_text::plain(&text).lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
    Ok((allowed, reasons))
}

/// Whether the player can recruit one regiment or ship of each kind in the
/// province at `province` now, in the kinds' order: the key of the unit type
/// the player recruits of it, and why not, in the game's words from its
/// localisation for the language in the game's settings (not the player
/// language), as plain text ([`game_text::plain`]).
pub(super) fn recruit(m: &Memory, ctx: &Ctx, province: usize) -> GResult<Vec<Recruit>> {
    UnitKind::ALL
        .into_iter()
        .map(|kind| {
            let Some(unit_type) = unit_type(m, ctx.country.addr(), kind)? else {
                return Ok(Recruit { kind: kind.into(), unit_type: None, allowed: false, reasons: Vec::new() });
            };
            let (allowed, reasons) = can_recruit(m, ctx, province, unit_type)?;
            let name = text_at(m, unit_type + unit_type::NAME)?;
            Ok(Recruit { kind: kind.into(), unit_type: Some(name), allowed, reasons: if allowed { Vec::new() } else { reasons } })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `std::string` holding `text` on the heap, as the game keeps a name
    /// longer than 15 bytes.
    fn on_heap(text: &[u8]) -> [u8; game_string::OBJECT] {
        let mut string = [0u8; game_string::OBJECT];
        string[..8].copy_from_slice(&(text.as_ptr() as usize).to_le_bytes());
        string[game_string::SIZE..game_string::SIZE + 8].copy_from_slice(&text.len().to_le_bytes());
        string[game_string::CAPACITY..game_string::CAPACITY + 8].copy_from_slice(&(text.len() + 1).to_le_bytes());
        string
    }

    #[test]
    fn a_mixed_name_reads_as_its_characters() {
        // Windows-1252 bytes for what 1252 has (Î, ·), UTF-8 for the rest.
        let text = b"\xcele-de-France \xb7 \xe5\xb7\xb4\xe9\xbb\x8e".to_vec();
        let mut geometry = [0u8; geometry::NAME + game_string::OBJECT];
        geometry[geometry::NAME..].copy_from_slice(&on_heap(&text));
        let m = Memory { base: 0 };
        assert_eq!(text_at(&m, geometry.as_ptr() as usize + geometry::NAME).unwrap(), "Île-de-France · 巴黎");
    }

    #[test]
    fn a_province_snapshot_serializes_its_utf8_name_and_matches_its_result_shape() {
        use eu4_harmony_remote::{
            provinces::{Development, Fort, InstitutionProgress, ProvinceAnswer, ProvinceSnapshot, StateKind},
            response_json, result_shape, Answer, CountryTag, ProvinceId,
        };
        let snapshot = ProvinceSnapshot {
            id: ProvinceId(151),
            name: "君士坦丁堡".into(),
            owner: Some(CountryTag(*b"BYZ")),
            controller: Some(CountryTag(*b"BYZ")),
            development: Development { tax: 10.0, production: 9.5, manpower: 6.0 },
            terrain: Some("farmlands".into()),
            fort: Fort { level: 2, mothballed: false },
            buildings: vec!["fort_15th".into(), "marketplace".into()],
            autonomy: 25.0,
            culture: Some("greek".into()),
            religion: Some("orthodox".into()),
            trade_good: Some("silk".into()),
            unrest: None,
            trade_node: Some("constantinople".into()),
            center_of_trade: 3,
            trade_company: false,
            state: Some(StateKind::State),
            edict: None,
            cores: vec![CountryTag(*b"BYZ")],
            claims: vec![CountryTag(*b"TUR")],
            constructions: None,
            missionary: None,
            colony_size: None,
            named_modifiers: Vec::new(),
            prosperity: Some(40.0),
            devastation: 0.0,
            local_manpower: 1.5,
            supply_limit: 12.5,
            separatism: 0,
            institutions: vec![InstitutionProgress { institution: "feudalism".into(), progress: 100.0 }],
        };
        let answer = Answer::Province(ProvinceAnswer::Get(Box::new(snapshot)));
        let lua = eu4_harmony_remote::form::as_lua(|| serde_json::to_value(&answer)).unwrap();
        result_shape("province.get").unwrap().check(&lua).unwrap();
        let line = response_json(&Ok(answer)).to_string();
        assert!(line.contains(r#""name":"君士坦丁堡""#), "{line}");
    }
}

crate::catalogue::bind! {
    eu4_harmony_remote::provinces: ProvinceRequest => ProvinceAnswer;
    List => list;
    Neighbors => neighbors;
    Get => province;
    Area => super::areas::area;
    Modifiers => modifiers;
    Options => super::administration::options;
    DevelopTax { province } => session super::administration::act(province, super::administration::Action::Develop(super::administration::Development::Tax));
    DevelopProduction { province } => session super::administration::act(province, super::administration::Action::Develop(super::administration::Development::Production));
    DevelopManpower { province } => session super::administration::act(province, super::administration::Action::Develop(super::administration::Development::Manpower));
    ExploitTax { province } => session super::administration::act(province, super::administration::Action::Exploit(super::administration::Development::Tax));
    ExploitProduction { province } => session super::administration::act(province, super::administration::Action::Exploit(super::administration::Development::Production));
    ExploitManpower { province } => session super::administration::act(province, super::administration::Action::Exploit(super::administration::Development::Manpower));
    RaiseAutonomy { province } => session super::administration::act(province, super::administration::Action::RaiseAutonomy);
    LowerAutonomy { province } => session super::administration::act(province, super::administration::Action::LowerAutonomy);
    MakeState { province } => session super::administration::act(province, super::administration::Action::MakeState);
    MakeTerritory { province } => session super::administration::act(province, super::administration::Action::MakeTerritory);
    SetEdict => super::administration::set_edict;
    CancelEdict { province } => session super::administration::act(province, super::administration::Action::CancelEdict);
    Core { province } => session super::administration::act(province, super::administration::Action::Core);
    CancelCore { province } => session super::administration::act(province, super::administration::Action::CancelCore);
    ChangeCulture { province } => session super::administration::act(province, super::administration::Action::ChangeCulture);
    CancelCulture { province } => session super::administration::act(province, super::administration::Action::CancelCulture);
    MoveCapital { province } => session super::spendings::press_in_province(province, super::spendings::InProvince::MoveCapital);
    MoveTradePort { province } => session super::spendings::press_in_province(province, super::spendings::InProvince::MoveTradePort);
    EstablishSiberianFrontier { province } => session super::spendings::press_in_province(province, super::spendings::InProvince::SiberianFrontier);
    AddTribalLand { province } => session super::spendings::press_in_province(province, super::spendings::InProvince::TribalLand);
    Raze { province } => session super::spendings::press_in_province(province, super::spendings::InProvince::Raze);
}
