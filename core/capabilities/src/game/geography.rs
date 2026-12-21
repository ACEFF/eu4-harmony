//! Reading the map's provinces and the countries: the provinces' graph,
//! fog of war and discovery, and who is at war with whom. One army or fleet is
//! read by [`super::army`].
use super::{country, fail, player::Eyes, special_countries, GResult, InWorld, NativeWorld, Status, Tag};
use eu4_harmony_core_native::{
    memory::Memory,
    objects::{campaign::globals, Adjacency, Country, CountryManager, Map, Province as NativeProvince, ProvinceGeometry},
    points::{GameFunction, Point},
};
pub(super) const STRAIT_BLOCKED: GameFunction<2> = GameFunction::at(0x96f650);
/// The game's getters of a province's base tax, production and manpower, as
/// triggers and the province window read them: (unused, out, province).
const BASE_TAX: GameFunction<3> = GameFunction::at(0x6de7a0);
const BASE_PRODUCTION: GameFunction<3> = GameFunction::at(0x6de830);
const BASE_MANPOWER: GameFunction<3> = GameFunction::at(0x6de8c0);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Province {
    pub id: u32,
    pub land: bool,
    pub lake: bool,
    pub impassable: bool,
    /// Not under fog of war; false while visibility is not current.
    pub visible: bool,
    pub owner: Option<Tag>,
    pub controller: Option<Tag>,
}

/// A province reachable over land, possibly across a strait.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Neighbor {
    pub to: u32,
    pub strait: bool,
}

pub fn points() -> Vec<Point> {
    let getter = |function: GameFunction<3>, bytes: &'static str, what: &'static str, value: &'static [usize]| Point::keep(function, bytes, what).uses(value);
    vec![
        Point::keep(STRAIT_BLOCKED, "48 89 5c 24 10 48 89 6c 24 18 48 89 74 24 20 48", "strait blockade query"),
        getter(
            BASE_TAX,
            "4c 8b ca 49 8b 88 68 04 00 00 48 8b 05 1f f1 c5 01 48 c1 e9 20 48 0f bf c9 48 8b 80 18 01 00 00 48 8b 14 c8 \
             48 8b 8a 78 9a 00 00 48 85 c9 74 26 41 8b 40 20 39 82 b8 14 00 00 75 1a b8 d3 4d 62 10 f7 69 1c c1 fa 06 8b c2 \
             c1 e8 1f 03 d0 69 c2 e8 03 00 00 eb 02 33 c0 41 8b 90 e4 03 00 00 03 d0 41 89 11 49 8b c1 c3",
            "base tax getter",
            &[NativeProvince::OWNER, globals::COUNTRY_MANAGER, CountryManager::LIST, NativeProvince::ID, NativeProvince::BASE_TAX],
        ),
        getter(
            BASE_PRODUCTION,
            "4c 8b ca 49 8b 88 68 04 00 00 48 8b 05 8f f0 c5 01 48 c1 e9 20 48 0f bf c9 48 8b 80 18 01 00 00 48 8b 14 c8 \
             48 8b 8a 78 9a 00 00 48 85 c9 74 26 41 8b 40 20 39 82 b8 14 00 00 75 1a b8 d3 4d 62 10 f7 69 20 c1 fa 06 8b c2 \
             c1 e8 1f 03 d0 69 c2 e8 03 00 00 eb 02 33 c0 41 8b 90 e8 03 00 00 03 d0 41 89 11 49 8b c1 c3",
            "base production getter",
            &[NativeProvince::OWNER, globals::COUNTRY_MANAGER, CountryManager::LIST, NativeProvince::ID, NativeProvince::BASE_PRODUCTION],
        ),
        getter(
            BASE_MANPOWER,
            "4c 8b ca 49 8b 88 68 04 00 00 48 8b 05 ff ef c5 01 48 c1 e9 20 48 0f bf c9 48 8b 80 18 01 00 00 48 8b 14 c8 \
             48 8b 8a 78 9a 00 00 48 85 c9 74 26 41 8b 40 20 39 82 b8 14 00 00 75 1a b8 d3 4d 62 10 f7 69 24 c1 fa 06 8b c2 \
             c1 e8 1f 03 d0 69 c2 e8 03 00 00 eb 02 33 c0 41 8b 90 e0 03 00 00 03 d0 41 89 11 49 8b c1 c3",
            "base manpower getter",
            &[NativeProvince::OWNER, globals::COUNTRY_MANAGER, CountryManager::LIST, NativeProvince::ID, NativeProvince::BASE_MANPOWER],
        ),
    ]
}

/// One of the base development getters.
fn base_development(m: &Memory, getter: GameFunction<3>, province: usize) -> GResult<i32> {
    let mut out = 0i32;
    let ptr = &mut out as *mut i32 as usize;
    if getter.call(m, [0, ptr, province])? != ptr {
        return Err("development getter returned an unexpected pointer".to_string().into());
    }
    Ok(out)
}

/// Base tax, production and manpower of a province, in the game's fixed point.
pub(super) fn development_parts(m: &Memory, province: usize) -> GResult<(i32, i32, i32)> {
    Ok((base_development(m, BASE_TAX, province)?, base_development(m, BASE_PRODUCTION, province)?, base_development(m, BASE_MANPOWER, province)?))
}

/// Total development in the game's fixed point, including tribal development.
pub(super) fn development(m: &Memory, province: usize) -> GResult<i32> {
    let (tax, production, manpower) = development_parts(m, province)?;
    tax.checked_add(production).and_then(|sum| sum.checked_add(manpower)).ok_or_else(|| "province development overflow".to_string().into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Edge {
    to: u32,
    through: i32,
    kind: i32,
    address: Adjacency,
}

/// Immutable map data of one province. Ownership, units and fog are never cached.
#[derive(Clone, Debug)]
struct Node {
    id: u32,
    province: NativeProvince,
    geometry: ProvinceGeometry,
    land: bool,
    lake: bool,
    impassable: bool,
    adjacent: usize,
    adjacent_end: usize,
    edges: Vec<Edge>,
}
impl Node {
    fn admissible(&self) -> bool {
        self.id > 0 && self.land && !self.lake && !self.impassable
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MapKey {
    world: NativeWorld,
    map: Map,
    provinces: ProvinceArray,
}

/// Static topology, rebuilt when the world or province array changes and
/// cleared on every session change.
#[derive(Default)]
pub struct Geography {
    entry: Option<(MapKey, Vec<Node>)>,
}

fn le_u32(bytes: &[u8], offset: usize) -> GResult<u32> {
    Ok(u32::from_le_bytes(bytes.get(offset..offset + 4).ok_or_else(|| "truncated read".to_string())?.try_into().unwrap()))
}

fn decode_edges(bytes: &[u8], id: usize, total: usize, address: usize) -> GResult<Vec<Edge>> {
    if !bytes.len().is_multiple_of(Adjacency::SIZE) || bytes.len() / Adjacency::SIZE > total {
        return Err("adjacency vector bound".to_string().into());
    }
    let mut edges = Vec::with_capacity(bytes.len() / Adjacency::SIZE);
    for (j, record) in bytes.chunks_exact(Adjacency::SIZE).enumerate() {
        let to = le_u32(record, Adjacency::TO)? as i32;
        let from = le_u32(record, Adjacency::FROM)? as i32;
        let kind = le_u32(record, Adjacency::KIND)? as i32;
        if from != id as i32 || to < 0 || to as usize >= total || to == from || !(Adjacency::LAND..=Adjacency::CANAL).contains(&kind) {
            return Err("invalid adjacency record".to_string().into());
        }
        let through = le_u32(record, Adjacency::THROUGH)? as i32;
        let edge_addr = address.checked_add(j * Adjacency::SIZE).and_then(Adjacency::from_addr).ok_or_else(|| "adjacency address overflow".to_string())?;
        edges.push(Edge { to: to as u32, through, kind, address: edge_addr });
    }
    Ok(edges)
}

/// A connection a land army can take: plain, across a strait or over a river.
fn by_land(kind: i32) -> bool {
    (Adjacency::LAND..=Adjacency::RIVER).contains(&kind)
}

fn read_node(m: &Memory, provinces: ProvinceArray, id: usize) -> GResult<Node> {
    let province = provinces.get(id).ok_or_else(|| "province address overflow".to_string())?;
    if province.id(m)? as u32 != id as u32 {
        return Err("province ID does not match its index".to_string().into());
    }
    let Some(geometry) = province.geometry(m)? else {
        return Err("province without geometry".to_string().into());
    };
    if geometry.id(m)? as u32 != id as u32 {
        return Err("geometry ID mismatch".to_string().into());
    }
    let (adjacent, adjacent_end) = geometry.adjacent().bounds(m)?;
    let bytes = adjacent_end.checked_sub(adjacent).ok_or_else(|| "reversed adjacency".to_string())?;
    let edges = if bytes == 0 { Vec::new() } else { decode_edges(&m.bytes(adjacent, bytes)?, id, provinces.count, adjacent)? };
    let terrain = geometry.terrain(m)?;
    Ok(Node {
        id: id as u32,
        province,
        geometry,
        land: terrain & ProvinceGeometry::LAND != 0,
        lake: terrain & ProvinceGeometry::LAKE != 0,
        impassable: geometry.climate(m)? & ProvinceGeometry::IMPASSABLE != 0,
        adjacent,
        adjacent_end,
        edges,
    })
}

/// Re-reads a cached node's identity, terrain flags and adjacency vector header
/// so a changed map is never served from the cache. EU4 populates
/// `ProvinceGeometry::ADJACENT` once at map load (`0x87fa10`) and does not mutate
/// individual edge records in place, so `[adjacent, adjacent_end)` contents are
/// not re-decoded on every lookup.
fn validate_node(m: &Memory, n: &Node) -> GResult<()> {
    if n.province.id(m)? as u32 != n.id {
        return Err("cached map data changed".to_string().into());
    }
    let Some(geometry) = n.province.geometry(m)? else {
        return Err("cached map data changed".to_string().into());
    };
    if geometry != n.geometry || geometry.id(m)? as u32 != n.id {
        return Err("cached map data changed".to_string().into());
    }
    let (adjacent, adjacent_end) = geometry.adjacent().bounds(m)?;
    let terrain = geometry.terrain(m)?;
    let impassable = geometry.climate(m)? & ProvinceGeometry::IMPASSABLE != 0;
    if adjacent != n.adjacent
        || adjacent_end != n.adjacent_end
        || (terrain & ProvinceGeometry::LAND != 0) != n.land
        || (terrain & ProvinceGeometry::LAKE != 0) != n.lake
        || impassable != n.impassable
    {
        return Err("cached map data changed".to_string().into());
    }
    Ok(())
}

pub(crate) use eu4_harmony_core_world::{owned_provinces, province_array, provinces_owned_by, ProvinceArray};

impl Geography {
    pub fn clear(&mut self) {
        self.entry = None;
    }

    fn nodes(&mut self, m: &Memory, ctx: &impl InWorld) -> GResult<&[Node]> {
        let provinces = province_array(m, ctx.world())?;
        let map = Map::current(m)?.ok_or_else(|| "map is null".to_string())?;
        let key = MapKey { world: ctx.world(), map, provinces };
        if self.entry.as_ref().map(|(k, _)| *k) != Some(key) {
            self.entry = None;
            let nodes = (0..provinces.count).map(|id| read_node(m, provinces, id)).collect::<GResult<Vec<_>>>()?;
            self.entry = Some((key, nodes));
        }
        Ok(&self.entry.as_ref().unwrap().1)
    }

    fn node_and_all(&mut self, m: &Memory, ctx: &impl InWorld, id: u32) -> GResult<(&Node, &[Node])> {
        let idx = id as usize;
        let valid = {
            let nodes = self.nodes(m, ctx)?;
            let Some(node) = nodes.get(idx) else {
                return Err(eu4_harmony_remote::checks::provinces::not_found(id).into());
            };
            validate_node(m, node)
        };
        if let Err(e) = valid {
            self.clear();
            return Err(e);
        }
        let nodes = self.entry.as_ref().unwrap().1.as_slice();
        Ok((&nodes[idx], nodes))
    }

    /// Address of a province object.
    pub fn province_address(&mut self, m: &Memory, ctx: &impl InWorld, id: u32) -> GResult<usize> {
        Ok(self.node_and_all(m, ctx, id)?.0.province.addr())
    }

    pub fn provinces(&mut self, m: &Memory, ctx: &impl InWorld, visibility_current: bool) -> GResult<Vec<Province>> {
        self.nodes(m, ctx)?.iter().map(|n| if n.id == 0 { Ok(Province::default()) } else { province_now(m, n, visibility_current) }).collect()
    }

    /// Every province's owner, by number; none for the placeholder 0 and a
    /// province no country owns. Only the owner is read.
    pub fn owners(&mut self, m: &Memory, ctx: &impl InWorld) -> GResult<Vec<Option<Tag>>> {
        self.nodes(m, ctx)?.iter().map(|n| if n.id == 0 { Ok(None) } else { Ok(Some(n.province.owner(m)?).filter(|t| t.valid())) }).collect()
    }

    /// The provinces numbered in `ids` that there are, in their order; only
    /// those are read.
    pub fn named_provinces(&mut self, m: &Memory, ctx: &impl InWorld, visibility_current: bool, ids: &[u32]) -> GResult<Vec<Province>> {
        let nodes = self.nodes(m, ctx)?;
        ids.iter().filter_map(|id| nodes.get(*id as usize).filter(|n| n.id != 0)).map(|n| province_now(m, n, visibility_current)).collect()
    }

    /// Every province's address, land, sea and lake.
    pub fn addresses(&mut self, m: &Memory, ctx: &impl InWorld) -> GResult<Vec<usize>> {
        Ok(self.nodes(m, ctx)?.iter().filter(|n| n.id != 0).map(|n| n.province.addr()).collect())
    }

    /// Land connections between passable land provinces.
    pub fn neighbors(&mut self, m: &Memory, ctx: &impl InWorld, id: u32) -> GResult<Vec<Neighbor>> {
        let (node, nodes) = self.node_and_all(m, ctx, id)?;
        if !node.admissible() {
            return Ok(Vec::new());
        }
        Ok(node
            .edges
            .iter()
            .filter(|e| by_land(e.kind) && nodes.get(e.to as usize).is_some_and(Node::admissible))
            .map(|e| Neighbor { to: e.to, strait: e.kind == Adjacency::STRAIT })
            .collect())
    }

    /// Resolves the land connection from `from` to `to`: `None` for a plain land
    /// or river neighbor, or `Some(edge_address)` for a strait whose crossed sea
    /// zone has been verified. Call [`strait_open`] outside the geography state
    /// lock to query live blockades.
    pub fn strait_edge(&mut self, m: &Memory, ctx: &impl InWorld, from: u32, to: u32) -> GResult<Option<usize>> {
        let (node, nodes) = self.node_and_all(m, ctx, from)?;
        let Some(&edge) = node.edges.iter().find(|e| e.to == to && by_land(e.kind)) else {
            return fail(Status::NotFound, format!("{to} is not a land neighbor of {from}"));
        };
        if edge.kind != Adjacency::STRAIT {
            return Ok(None);
        }
        if edge.through != 0 && (edge.through < 0 || !nodes.get(edge.through as usize).is_some_and(|n| !n.land && !n.lake)) {
            return Err("strait crosses an invalid province".to_string().into());
        }
        Ok(Some(edge.address.addr()))
    }
}

/// Whether the strait connection at `edge_address` is open to a country fighting
/// under `military`.
pub fn strait_open(m: &Memory, military: Tag, edge_address: usize) -> GResult<bool> {
    Ok(STRAIT_BLOCKED.call(m, [military.0 as usize, edge_address])? as u8 == 0)
}

/// A province's owner, controller and fog now, with its cached map data.
fn province_now(m: &Memory, n: &Node, visibility_current: bool) -> GResult<Province> {
    Ok(Province {
        id: n.id,
        land: n.land,
        lake: n.lake,
        impassable: n.impassable,
        visible: visibility_current && !province_hidden(m, n.province)?,
        owner: Some(n.province.owner(m)?).filter(|t| t.valid()),
        controller: Some(n.province.controller(m)?).filter(|t| t.valid()),
    })
}

/// `eyes` see this province as terra incognita: the country whose
/// discoveries they go by has not discovered it.
pub fn undiscovered(m: &Memory, eyes: Eyes, province: usize) -> GResult<bool> {
    let Some(country) = eyes.discovering() else { return Ok(false) };
    let province = NativeProvince::from_addr(province).ok_or_else(|| "null province".to_string())?;
    if province.fogged(m)? & NativeProvince::UNDISCOVERED_BIT == 0 {
        return Ok(false);
    }
    let index = country.index() as u16 as usize;
    let word = m.u32(province.discovered_by(m)? + index / 32 * 4)?;
    Ok(word >> (index % 32) & 1 == 0)
}

fn province_hidden(m: &Memory, province: NativeProvince) -> GResult<bool> {
    let fogged = province.fogged(m)? & NativeProvince::FOGGED_BIT != 0;
    Ok(fogged && province.hidden(m)? & NativeProvince::HIDDEN_BIT != 0)
}

/// Fog of war hides this province.
pub fn hidden(m: &Memory, province: usize) -> GResult<bool> {
    let province = NativeProvince::from_addr(province).ok_or_else(|| "null province".to_string())?;
    province_hidden(m, province)
}

pub(crate) use eu4_harmony_core_world::countries;

/// At war with each other, or either is a hostile special country (rebels).
pub fn hostile(m: &Memory, ctx: &impl InWorld, a: Tag, b: Tag) -> GResult<bool> {
    if a == b {
        return Ok(false);
    }
    let specials = special_countries(m)?;
    if specials.contains(&(a.index() as i32)) || specials.contains(&(b.index() as i32)) {
        return Ok(true);
    }
    at_war(m, ctx, a, b)
}

/// In a war with each other: a special country, hostile to every country,
/// is in none.
pub fn at_war(m: &Memory, ctx: &impl InWorld, a: Tag, b: Tag) -> GResult<bool> {
    if a == b {
        return Ok(false);
    }
    let specials = special_countries(m)?;
    if specials.contains(&(a.index() as i32)) || specials.contains(&(b.index() as i32)) {
        return Ok(false);
    }
    let c = country(m, ctx, a)?;
    country(m, ctx, b)?;
    let count = c.hostile_count(m)?;
    if !(0..=32767).contains(&count) {
        return Err("hostility table bound".to_string().into());
    }
    let entries = c.hostile(m)?;
    for i in 0..count as usize {
        let index = m.i32(entries + i * Country::HOSTILE_SIZE)?;
        if !(0..=32767).contains(&index) {
            return Err("invalid hostility entry".to_string().into());
        }
        if index == b.index() as i32 {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_game::buffers::tur;
    use crate::game::{
        buffers::{self, Image, Object, Provinces},
        As, Caller,
    };

    #[test]
    fn cached_node_header_change_invalidates_geography_cache() {
        let image = Image::new();
        let m = image.memory();
        let provinces = Provinces::new(&image, 3);
        let player = Object::country(tur(), Country::UNITS + 8);
        let countries = Object::countries(&[&player]);
        let session = buffers::session(m, provinces.world(), tur(), player.at(), countries.at(), Caller::Remote(As::Player));
        let mut geo = Geography::default();

        assert_eq!(geo.province_address(m, &session.ctx, 1).unwrap(), provinces.province(1));
        assert!(geo.entry.as_ref().unwrap().1[1].land);

        // 1. Mutate cached terrain flag and confirm lookup rejects stale cache, clears it, and rebuilds with updated terrain.
        let geom = m.ptr(provinces.province(1) + NativeProvince::GEOMETRY).unwrap();
        m.write(geom + ProvinceGeometry::TERRAIN, &[0]).unwrap();
        let err = geo.province_address(m, &session.ctx, 1).unwrap_err();
        assert_eq!(err.message, "cached map data changed");
        assert!(geo.entry.is_none());

        assert_eq!(geo.province_address(m, &session.ctx, 1).unwrap(), provinces.province(1));
        assert!(!geo.entry.as_ref().unwrap().1[1].land);

        // 2. Mutate adjacency vector header (`adjacent_end`) and confirm cache invalidates.
        m.write(geom + ProvinceGeometry::ADJACENT + 8, &8u64.to_le_bytes()).unwrap();
        let err = geo.province_address(m, &session.ctx, 1).unwrap_err();
        assert_eq!(err.message, "cached map data changed");
        assert!(geo.entry.is_none());
        m.write(geom + ProvinceGeometry::ADJACENT + 8, &0u64.to_le_bytes()).unwrap();

        // 3. Populate cache again, then null out NativeProvince::GEOMETRY and confirm short-circuit without fault.
        assert_eq!(geo.province_address(m, &session.ctx, 1).unwrap(), provinces.province(1));
        m.write(provinces.province(1) + NativeProvince::GEOMETRY, &0u64.to_le_bytes()).unwrap();
        let err = geo.province_address(m, &session.ctx, 1).unwrap_err();
        assert_eq!(err.message, "cached map data changed");
        assert!(geo.entry.is_none());
    }
}
