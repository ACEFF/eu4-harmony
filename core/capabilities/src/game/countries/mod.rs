//! Countries: finding one by its tag, its tag, whether two are hostile, one
//! read of a country and its budget (docs/game/countries/countries.md).
mod opinions;

use super::{commands, country, geography, modifiers, thousandths, Country as NativeCountry, GResult, InWorld, Session, Tag, WorldSession};
use eu4_harmony_core_native::containers;
use eu4_harmony_core_native::game_string;
use eu4_harmony_core_native::layout::NativeObject;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{
    campaign::classes,
    CountryModifiers, Dynasty, IdeaGroup as NativeIdeaGroup, Loan as NativeLoan, Person as NativePerson, RebelFaction, RebelFactionType, SubjectEntry,
    Technology as NativeTechnology, War as NativeWar,
};
use eu4_harmony_core_native::points::{GameFunction, Point};
use eu4_harmony_core_native::game_text;
use eu4_harmony_remote::{
    countries::{
        args, Budget, Country, Entry, GoverningCapacity, IdeaGroup, Legitimacy, LegitimacyKind, Loan, Loans, ModifierValue, Modifiers, Person, Power, Rebels,
        Relation, RelationKind, Technology,
    },
    CountryTag, Date,
};

/// The country a capability's argument names by its tag (for example
/// `CAS`); [`super::Status::NotFound`] when there is none. Every capability
/// that takes a country finds it here.
pub fn named(m: &Memory, ctx: &impl InWorld, tag: CountryTag) -> GResult<Tag> {
    eu4_harmony_core_world::country_named(m, ctx, tag)
}

/// Whether the two countries are at war, or either is a rebel faction.
pub fn hostile(WorldSession { m, world: ctx, .. }: WorldSession, args::Hostile { country, other }: args::Hostile) -> GResult<bool> {
    geography::hostile(m, &ctx, named(m, &ctx, country)?, named(m, &ctx, other)?)
}

/// A war going on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct War {
    /// Its name, as the game shows it.
    pub name: String,
    /// The first of each side is its leader.
    pub attackers: Vec<Tag>,
    pub defenders: Vec<Tag>,
}

/// The most tags a list of a country's, or wars, are believed to hold.
const MOST: usize = 4096;

/// The maximum governing capacity: (country, out, modifier values, text).
const MAX_GOVERNING_CAPACITY: GameFunction<4> = GameFunction::at(0x3f2e10);

/// A country's government reforms, as the game finds them: (country).
const REFORMS: GameFunction<1> = GameFunction::at(0x40a6d0);
/// What the reforms make the government, each (reforms) -> bool: a horde,
/// whose legitimacy is horde unity; one with meritocracy; a monarchy; a
/// republic; one with devotion.
const NOMAD: GameFunction<1> = GameFunction::at(0x7ac7f0);
const HAS_MERITOCRACY: GameFunction<1> = GameFunction::at(0x7ac710);
const MONARCHY: GameFunction<1> = GameFunction::at(0x7ac1a0);
const REPUBLIC: GameFunction<1> = GameFunction::at(0x7ac3a0);
const HAS_DEVOTION: GameFunction<1> = GameFunction::at(0x7ac6e0);
/// A horde's horde unity and a monarchy's legitimacy, as the game shows
/// them: (country, out). A personal union's junior partner has its senior
/// partner's legitimacy.
const HORDE_UNITY: GameFunction<2> = GameFunction::at(0x362990);
const MONARCH_LEGITIMACY: GameFunction<2> = GameFunction::at(0x362b70);
/// A person's age in whole years, as the court view and the `heir_age`
/// scope value work it out from their birth date and the world's: (person).
const AGE: GameFunction<1> = GameFunction::at(0xa4e2d0);
/// Every kind of legitimacy is whole at 100, in thousandths, as strengthening
/// the government checks it.
const WHOLE: usize = 100_000;

pub fn points() -> Vec<Point> {
    let mut points = vec![
        // The technology view's cost of a kind picks its category by these.
        Point::keep(0x37f39ausize, "8b 0d 58 0c fc 01 eb 16 8b 40 04 e9 43 ff ff ff 8b 0d 4c 0c fc 01 eb 06 8b 0d 48 0c fc 01", "technology kinds' categories")
            .uses(&[NativeTechnology::ADM, NativeTechnology::DIP, NativeTechnology::MIL]),
        // A country's diplomatic technology level, checked against the levels' count.
        Point::keep(0x3c6143usize, "48 8b 87 40 24 00 00 4c 8b 80 28 01 00 00 48 8b 88 30 01 00 00 49 2b c8 48 c1 f9 02", "country technology levels").uses(&[
            NativeCountry::TECHNOLOGY,
            NativeTechnology::LEVELS,
            NativeTechnology::LEVELS + 8,
        ]),
        Point::keep(0xcf470usize, "8b 41 08 c3", "idea group's ideas taken").uses(&[NativeCountry::IDEA_GROUP_COUNT]),
        Point::keep(0x43f280usize, "8b 81 6c 05 00 00 c3", "idea group's token").uses(&[NativeIdeaGroup::TOKEN]),
        // Governing capacity used, as a share of its maximum.
        Point::keep(
            0x9a1f0usize,
            "48 89 5c 24 10 48 89 74 24 18 57 48 83 ec 20 48 8b fa 48 8b d9 48 63 b1 2c 0e 00 00 48 81 c1 c0 28 00 00 e8 38 35 8a 00 \
             4c 8d 40 08 45 33 c9 48 8d 54 24 30 48 8b cb e8 e4 8b 35 00",
            "governing capacity share",
        )
        .uses(&[NativeCountry::USED_GOVERNING_CAPACITY, NativeCountry::MODIFIERS]),
        Point::keep(MAX_GOVERNING_CAPACITY, "40 55 53 56 57 41 54 41 56 41 57 48 8d 6c 24 d9 48 81 ec b0 00 00 00", "maximum governing capacity"),
        // The government's kind of legitimacy, asked as strengthening the
        // government (0x3f78e0) asks it: a horde, meritocracy, a monarchy, a
        // republic, devotion, in that order, each kind whole at 100.
        Point::keep(REFORMS, "40 53 48 83 ec 20 48 8b 99 20 14 00 00 48 85 db 74 06 48 8b", "country's reforms"),
        Point::keep(NOMAD, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 20 80 3d 25 37", "government is a horde"),
        Point::keep(HAS_MERITOCRACY, "48 89 5c 24 08 57 48 83 ec 60 48 8b f9 80 3d 08 38 b9 01 00 74 09 80 3d", "government has meritocracy"),
        Point::keep(MONARCHY, "40 53 48 83 ec 60 48 8b 99 f0 00 00 00 48 85 db 74 45 44 8b 03 41 8b c0", "government is a monarchy"),
        Point::keep(REPUBLIC, "40 53 48 83 ec 20 48 8b d9 e8 62 03 00 00 84 c0 75 20 48 8b cb e8 26 00", "government is a republic"),
        Point::keep(HAS_DEVOTION, "40 53 48 83 ec 20 48 8b d9 e8 12 ff ff ff 84 c0 74 14 48 8b cb e8 16 00", "government has devotion"),
        Point::keep(HORDE_UNITY, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 48 8b da 48 8b f1 48 8b b9", "horde unity"),
        Point::keep(0x362a01usize, "8b 86 90 10 00 00", "horde unity's place").uses(&[NativeCountry::LEGITIMACY]),
        Point::keep(MONARCH_LEGITIMACY, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 57 48 83 ec 20 48 8b da 48", "monarch's legitimacy"),
        Point::keep(0x3f7986usize, "e8 65 4e 3b 00", "strengthening the government asks for a horde first"),
        Point::keep(0x3f7a1eusize, "81 bf 34 14 00 00 a0 86 01 00", "meritocracy whole").uses(&[NativeCountry::MERITOCRACY, WHOLE]),
        Point::keep(0x3f7af4usize, "81 bf 94 10 00 00 a0 86 01 00", "republican tradition whole").uses(&[NativeCountry::REPUBLICAN_TRADITION, WHOLE]),
        Point::keep(0x3f7b61usize, "81 bf 30 14 00 00 a0 86 01 00", "devotion whole").uses(&[NativeCountry::DEVOTION, WHOLE]),
        // The country's modifiers made again: what legitimacy adds, scaled
        // from its middle (a value less 500 tenths), and a republic's two.
        Point::keep(0x92e7afusize, "81 c3 0c fe ff ff", "legitimacy's effects from the middle"),
        Point::keep(0x92e7bausize, "49 8b 3e 48 81 c7 08 2f 00 00", "legitimacy's effects").uses(&[CountryModifiers::LEGITIMACY_EFFECTS]),
        Point::keep(0x92e999usize, "48 8b 1f 48 81 c3 c8 2f 00 00", "republican tradition's second effects")
            .uses(&[CountryModifiers::LEGITIMACY_EFFECTS_SECOND]),
        // The country's save writer.
        Point::keep(0x2df4eeusize, "49 8d 97 40 0e 00 00", "country army tradition").uses(&[NativeCountry::ARMY_TRADITION]),
        Point::keep(0x2df516usize, "49 8d 97 44 0e 00 00", "country navy tradition").uses(&[NativeCountry::NAVY_TRADITION]),
        Point::keep(0x2df930usize, "49 8d 97 d0 0e 00 00", "country corruption").uses(&[NativeCountry::CORRUPTION]),
        Point::keep(0x2dfb94usize, "49 8d 57 4c", "country absolutism").uses(&[NativeCountry::ABSOLUTISM]),
        Point::keep(0x2dfbf8usize, "49 8d 4f 50", "country army professionalism").uses(&[NativeCountry::ARMY_PROFESSIONALISM]),
        // The country's save writer.
        Point::keep(0x2df1e1usize, "41 39 87 d4 0b 00 00", "country inflation").uses(&[NativeCountry::INFLATION]),
        Point::keep(0x2dfb51usize, "49 8d 97 98 10 00 00", "country mercantilism").uses(&[NativeCountry::MERCANTILISM]),
        Point::keep(0x2df601usize, "49 8b 87 e8 0d 00 00", "country loans").uses(&[NativeCountry::LOANS]),
        Point::keep(0x2e0046usize, "49 8b 87 f0 01 00 00", "country named modifiers").uses(&[NativeCountry::NAMED_MODIFIERS]),
        // It writes each of its persons only when it is not the null one.
        Point::keep(0x2e0588usize, "49 8b 8f 80 12 00 00 48 8b 01 ff 50 58", "country ruler").uses(&[NativeCountry::RULER, NativePerson::PRESENT]),
        Point::keep(0x2e05b5usize, "49 8b 8f 98 12 00 00 48 8b 01 ff 50 58", "country heir").uses(&[NativeCountry::HEIR, NativePerson::PRESENT]),
        Point::keep(0x2e05e2usize, "49 8b 8f b0 12 00 00 48 8b 01 ff 50 58", "country consort").uses(&[NativeCountry::CONSORT, NativePerson::PRESENT]),
        // The person's save writer.
        Point::keep(0xa4a7a3usize, "48 8d 56 28", "person's given name").uses(&[NativePerson::GIVEN_NAME]),
        Point::keep(0xa4a7efusize, "8b 7e 4c", "person's diplomatic skill").uses(&[NativePerson::DIP]),
        Point::keep(0xa4a837usize, "8b 7e 48", "person's administrative skill").uses(&[NativePerson::ADM]),
        Point::keep(0xa4a87fusize, "8b 7e 50", "person's military skill").uses(&[NativePerson::MIL]),
        Point::keep(0xa4b159usize, "48 8b 4e 68 48 8b 01 ff 50 08 84 c0 74 30 48 8b 7e 68 48 83 c7 08", "person's dynasty").uses(&[
            NativePerson::DYNASTY,
            Dynasty::VALID,
            Dynasty::NAME,
        ]),
        Point::keep(AGE, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48 89 7c 24 20 41 54 41 56", "person's age"),
        Point::keep(0xa4e2eeusize, "4c 8d 61 70 49 8b cc e8", "person's age from the birth date").uses(&[NativePerson::BIRTH]),
        // The army_professionalism trigger's tooltip shows its value times
        // 2^-15 (the double at 0x1dc1580).
        Point::keep(0xd02fd3usize, "0f 57 d2 f2 48 0f 2a 56 68 f2 0f 10 35 9c e5 0b 01 f2 0f 59 d6", "army professionalism's fixed point"),
        // The loan's save writer.
        Point::keep(0x86b109usize, "48 8d 56 20", "loan lender").uses(&[NativeLoan::LENDER]),
        Point::keep(0x86b1afusize, "8b 5e 28", "loan interest").uses(&[NativeLoan::INTEREST]),
        Point::keep(0x86b202usize, "8b 5e 2c", "loan amount").uses(&[NativeLoan::AMOUNT]),
        Point::keep(0x86b24busize, "48 8d 4e 30", "loan due date").uses(&[NativeLoan::DUE]),
        // The rebel faction's save writer.
        Point::keep(0xa949beusize, "49 8d 56 60", "rebel faction name").uses(&[RebelFaction::NAME]),
        Point::keep(0xa949dausize, "49 8b 5e 20 48 83 c3 18", "rebel faction type").uses(&[RebelFaction::TYPE, RebelFactionType::KEY]),
        Point::keep(0xa94a36usize, "41 8b 9e 48 01 00 00", "rebel faction progress").uses(&[RebelFaction::PROGRESS]),
        // The economy view's budget reads both tables.
        Point::keep(0x11a9f76usize, "48 63 94 86 b4 0a 00 00", "budget income").uses(&[NativeCountry::INCOME]),
        Point::keep(0x11ade66usize, "48 63 94 86 00 0b 00 00", "budget expenses").uses(&[NativeCountry::EXPENSES]),
        // The categories' names by index: their count, and the jump tables
        // that give each index its name, which keep their order.
        Point::keep(0xaf28a0usize, "40 53 48 83 ec 20 48 8b d9 83 fa 12", "income category names").uses(&[NativeCountry::INCOME_CATEGORIES - 1]),
        Point::keep(
            0xaf29a0usize,
            "c8 28 af 00 28 29 af 00 e0 28 af 00 ec 28 af 00 d4 28 af 00 f8 28 af 00 3a 29 af 00 31 29 af 00 43 29 af 00 04 29 af 00 \
             0d 29 af 00 16 29 af 00 1f 29 af 00 4c 29 af 00 55 29 af 00 5e 29 af 00 67 29 af 00 70 29 af 00 79 29 af 00",
            "income category names' order",
        ),
        Point::keep(0xaf29f0usize, "40 53 48 83 ec 20 48 8b d9 83 fa 25", "expense category names").uses(&[NativeCountry::EXPENSE_CATEGORIES - 1]),
        Point::keep(
            0xaf2bc8usize,
            "d8 2a af 00 60 2a af 00 7d 2b af 00 2c 2b af 00 14 2b af 00 3e 2b af 00 18 2a af 00 54 2a af 00 24 2a af 00 30 2a af 00 \
             48 2a af 00 90 2a af 00 84 2a af 00 c0 2a af 00 9c 2a af 00 cc 2a af 00 6c 2a af 00 78 2a af 00 e4 2a af 00 fc 2a af 00 \
             08 2b af 00 20 2b af 00 35 2b af 00 50 2b af 00 59 2b af 00 47 2b af 00 6b 2b af 00 74 2b af 00 f0 2a af 00 86 2b af 00 \
             62 2b af 00 8f 2b af 00 aa 2b af 00 98 2b af 00 a1 2b af 00 b4 2a af 00 a8 2a af 00 3c 2a af 00",
            "expense category names' order",
        ),
    ];
    points.extend(opinions::points());
    points
}

/// The keys of the budget's categories, the localisation keys of their
/// names, in the order the game names them (`0xaf28a0` and `0xaf29f0`).
/// Expense 32, named `NONE`, is no category.
const INCOME_KEYS: [&str; NativeCountry::INCOME_CATEGORIES] = [
    "INCOMETAX",
    "INCOMEPROD",
    "INCOMETRADE",
    "INCOMEGOLD",
    "INCOMETARRIFFS",
    "INCOMEVASSAL",
    "INCOMEHARBORFEES",
    "INCOMESUBS",
    "INCOME_WAR_REPARATION",
    "INCOMELOAN",
    "INCOMEGIFT",
    "INCOMEEVENT",
    "SPOILS_OF_WAR_ECOVIEW",
    "INCOME_TREASURE_FLEET",
    "SIPHON_INCOME",
    "CONDOTTIERI",
    "KNOWLEDGE_SHARING",
    "INC_BLOCKADES",
    "INC_LOOTING",
];
const EXPENSE_KEYS: [&str; NativeCountry::EXPENSE_CATEGORIES] = [
    "EXPENSECOURTMAINTENANCE",
    "EXPENSEINTEREST",
    "EXPENSE_STATE_MAINTENANCE",
    "EXPENSEHARBORFEES",
    "EXPENSESUBS",
    "EXPENSE_WAR_REPARATIONS",
    "EXPENSEAM",
    "EXPENSEFM",
    "EXPENSEFORTM",
    "COLONIAL_MAINTENANCE",
    "EXPENSEMISSIONARY",
    "EXPENSEARMY",
    "EXPENSEFLEET",
    "EXPENSEFORT",
    "EXPENSEMAN",
    "EXPENSESUPPORTREBELS",
    "EXPENSELOAN",
    "EXPENSEGIFT",
    "EXPENSECOURT",
    "EXPENSEEVENTS",
    "EXPENSEPEACE",
    "EXPENSEVASSAL",
    "EXPENSETARIFFS",
    "SUPPORT_LOYALISTS",
    "SEND_OFFICERS",
    "EXPENSE_SIPHON_INCOME",
    "CONDOTTIERI",
    "EXPENSE_CORRUPTION",
    "EXPENSE_TECHNOLOGY",
    "EXPENSE_GREAT_POWER",
    "KNOWLEDGE_SHARING",
    "TRADE_COMPANY_INVESTMENTS",
    "NONE",
    "EXP_BLOCKADES",
    "EXP_LOOTING",
    "EXPENSEGREATPROJECTS",
    "CENTRE_OF_TRADE_UPGRADE",
    "COLONY_CHANGES",
];

/// One read of a country: its treasury, manpower, stability, prestige,
/// monarch points, wars, diplomatic relations, technology and ideas, and
/// what only it sees of itself. In the player's view another country's
/// treasury, monarch points and what only it sees are left out.
pub fn get(session: WorldSession, args::Get { country: asked }: args::Get) -> GResult<Box<Country>> {
    let WorldSession { m, world: ctx, .. } = session;
    let tag = named(m, &ctx, asked)?;
    let c = country(m, &ctx, tag)?;
    let all = session.sees_all_of(tag);
    let letters = |tag: Tag| CountryTag(tag.letters());
    let mut relations = Vec::new();
    let mut add = |kind: RelationKind, country: Tag, subject_type: Option<String>| relations.push(Relation { kind, country: letters(country), subject_type });
    for ally in checked(m, &ctx, c.allies().read(m, MOST)?)? {
        add(RelationKind::Ally, ally, None);
    }
    for subject in checked(m, &ctx, c.subjects().read(m, MOST)?)? {
        match subject_of(m, country(m, &ctx, subject)?)? {
            Some((overlord, key)) if overlord == tag => add(RelationKind::Subject, subject, Some(key)),
            _ => return Err(format!("{:#x} is no subject of {:#x}", subject.0, tag.0).into()),
        }
    }
    if let Some((overlord, key)) = subject_of(m, c)? {
        add(RelationKind::Overlord, checked(m, &ctx, vec![overlord])?[0], Some(key));
    }
    for rival in checked(m, &ctx, rival_tags(m, c)?)? {
        add(RelationKind::Rival, rival, None);
    }
    let tags = |tags: Vec<Tag>| tags.into_iter().map(letters).collect();
    let own = if all { Some(own_of(m, &ctx, c)?) } else { None };
    Ok(Box::new(Country {
        tag: letters(tag),
        treasury: if all { Some(thousandths(c.treasury(m)?)) } else { None },
        manpower: c.manpower(m)?,
        max_manpower: c.max_manpower(m)?,
        stability: thousandths(c.stability(m)?),
        prestige: thousandths(c.prestige(m)?),
        power: if all { Some(Power { adm: c.power(m)?, dip: c.power_dip(m)?, mil: c.power_mil(m)? }) } else { None },
        wars: wars_of(m, &ctx, tag)?
            .into_iter()
            .map(|w| eu4_harmony_remote::countries::War { name: w.name, attackers: tags(w.attackers), defenders: tags(w.defenders) })
            .collect(),
        relations,
        technology: technology_of(m, c)?,
        ideas: ideas_of(m, c)?,
        governing_capacity: own.as_ref().map(|o| o.governing_capacity),
        inflation: own.as_ref().map(|o| thousandths(o.inflation)),
        mercantilism: own.as_ref().map(|o| thousandths(o.mercantilism)),
        loans: own.as_ref().map(|o| o.loans),
        rebels: own.map(|o| o.rebels),
        ruler: person_of(m, c.ruler(m)?)?,
        heir: person_of(m, c.heir(m)?)?,
        consort: person_of(m, c.consort(m)?)?,
        legitimacy: legitimacy_of(m, c, all)?,
        corruption: if all { Some(thousandths(c.corruption(m)?)) } else { None },
        absolutism: if all { Some(thousandths(c.absolutism(m)?)) } else { None },
        army_professionalism: if all { Some(professionalism(c.army_professionalism(m)?)) } else { None },
        army_tradition: thousandths(c.army_tradition(m)?),
        navy_tradition: thousandths(c.navy_tradition(m)?),
        named_modifiers: if all { Some(named_modifiers_of(m, c, session.sees_full())?) } else { None },
    }))
}

/// The named modifiers the country has; one its scripts hide only with
/// `hidden`.
fn named_modifiers_of(m: &Memory, c: NativeCountry, hidden: bool) -> GResult<Vec<eu4_harmony_remote::countries::NamedModifier>> {
    modifiers::named_modifiers(m, c.named_modifiers().read(m, MOST)?, hidden)
}

/// What a country has of each modifier `keys` name, as the game totals it;
/// in the player's view another country's are left out, the keys still
/// checked.
pub fn modifiers(session: WorldSession, args::Modifiers { country: asked, keys }: args::Modifiers) -> GResult<Modifiers> {
    let WorldSession { m, world: ctx, .. } = session;
    let tag = named(m, &ctx, asked)?;
    let c = country(m, &ctx, tag)?;
    let values = if session.sees_all_of(tag) {
        Some(modifiers::totals(m, modifiers::values(m, c.addr())?, &keys.0)?)
    } else {
        modifiers::indices(m, &keys.0)?;
        None
    };
    Ok(Modifiers { country: CountryTag(tag.letters()), values })
}

/// Army professionalism in percent, from the game's fixed point.
fn professionalism(raw: i64) -> f64 {
    raw as f64 * 100.0 / NativeCountry::ARMY_PROFESSIONALISM_ONE as f64
}

/// The country's kind of legitimacy, as strengthening the government asks
/// for it: None for a government with none.
fn legitimacy_kind(m: &Memory, c: NativeCountry) -> GResult<Option<LegitimacyKind>> {
    let reforms = REFORMS.call(m, [c.addr()])?;
    let is = |function: GameFunction<1>| -> GResult<bool> { Ok(function.call(m, [reforms])? & 0xff != 0) };
    Ok(if is(NOMAD)? {
        Some(LegitimacyKind::HordeUnity)
    } else if is(HAS_MERITOCRACY)? {
        Some(LegitimacyKind::Meritocracy)
    } else if is(MONARCHY)? {
        Some(LegitimacyKind::Legitimacy)
    } else if is(REPUBLIC)? {
        Some(LegitimacyKind::RepublicanTradition)
    } else if is(HAS_DEVOTION)? {
        Some(LegitimacyKind::Devotion)
    } else {
        None
    })
}

/// The country's legitimacy, of its government's kind, and with `effects`
/// what it adds to the country's modifiers now.
fn legitimacy_of(m: &Memory, c: NativeCountry, effects: bool) -> GResult<Option<Legitimacy>> {
    let Some(kind) = legitimacy_kind(m, c)? else { return Ok(None) };
    let shown = |getter: GameFunction<2>| -> GResult<i32> {
        let mut value = 0i32;
        let out = &mut value as *mut i32 as usize;
        if getter.call(m, [c.addr(), out])? != out {
            return Err("legitimacy getter returned an unexpected pointer".to_string().into());
        }
        Ok(value)
    };
    let value = match kind {
        LegitimacyKind::Legitimacy => shown(MONARCH_LEGITIMACY)?,
        LegitimacyKind::HordeUnity => shown(HORDE_UNITY)?,
        LegitimacyKind::RepublicanTradition => c.republican_tradition(m)?,
        LegitimacyKind::Devotion => c.devotion(m)?,
        LegitimacyKind::Meritocracy => c.meritocracy(m)?,
    };
    let effects = if effects { Some(legitimacy_effects(m, c, kind, value)?) } else { None };
    Ok(Some(Legitimacy { kind, value: thousandths(value), max: thousandths(WHOLE as i32), effects }))
}

/// What the country's legitimacy of `kind` at `value` adds to its
/// modifiers, as they were last made again (docs/game/countries/modifiers.md): the
/// set made for it, and a republic's second; nothing for a legitimacy, horde
/// unity or devotion at its middle, which adds none.
fn legitimacy_effects(m: &Memory, c: NativeCountry, kind: LegitimacyKind, value: i32) -> GResult<Vec<ModifierValue>> {
    let mods = CountryModifiers::from_addr(modifiers::of_country(m, c.addr())?).ok_or_else(|| "null country modifiers".to_string())?;
    let sets = match kind {
        LegitimacyKind::RepublicanTradition => vec![mods.legitimacy_effects(), mods.legitimacy_effects_second()],
        LegitimacyKind::Meritocracy => vec![mods.legitimacy_effects()],
        _ if i64::from(value) * 10 / 1000 == 500 => Vec::new(),
        _ => vec![mods.legitimacy_effects()],
    };
    let mut out: Vec<ModifierValue> = Vec::new();
    for set in sets {
        for effect in modifiers::named(m, set.addr())? {
            match out.iter_mut().find(|e| e.modifier == effect.modifier) {
                Some(same) => same.value += effect.value,
                None => out.push(effect),
            }
        }
    }
    Ok(out)
}

/// The person a country's field holds, as the court view shows them; None
/// for the game's null person, which holds the place while there is none.
fn person_of(m: &Memory, p: Option<NativePerson>) -> GResult<Option<Person>> {
    let Some(p) = p else {
        return Ok(None);
    };
    if m.call(p.vslot(m, NativePerson::PRESENT)?, &[p.addr()])? & 0xff == 0 {
        return Ok(None);
    }
    let dynasty = if let Some(dynasty) = p.dynasty(m)? {
        if m.call(dynasty.vslot(m, Dynasty::VALID)?, &[dynasty.addr()])? & 0xff != 0 {
            let raw = dynasty.name().shown(m)?;
            Some(raw.strip_prefix('¿').map_or(raw.as_str(), |s| s.trim_end_matches(' ')).to_string())
        } else {
            None
        }
    } else {
        None
    };
    let name_raw = p.given_name().shown(m)?;
    let name = name_raw.strip_prefix('¿').unwrap_or(&name_raw).to_string();
    Ok(Some(Person { name, dynasty, adm: p.adm(m)?, dip: p.dip(m)?, mil: p.mil(m)?, age: AGE.call(m, [p.addr()])? as i32 }))
}

/// The country's technology levels, each kind's category found as the game
/// finds it.
fn technology_of(m: &Memory, c: NativeCountry) -> GResult<Technology> {
    let Some(technology) = c.technology(m)? else {
        return Err("country has no technology".to_string().into());
    };
    let levels = technology.levels().read(m, MOST)?;
    let level = |kind: usize| -> GResult<i32> {
        let index = m.i32(m.at(kind))?;
        usize::try_from(index)
            .ok()
            .and_then(|i| levels.get(i).copied())
            .ok_or_else(|| format!("technology category {index} of {}", levels.len()).into())
    };
    Ok(Technology { adm: level(NativeTechnology::ADM)?, dip: level(NativeTechnology::DIP)?, mil: level(NativeTechnology::MIL)? })
}

/// The idea groups the country has taken, each named by its token's name.
fn ideas_of(m: &Memory, c: NativeCountry) -> GResult<Vec<IdeaGroup>> {
    let items = c.idea_groups().read(m, MOST)?;
    let mut out = Vec::with_capacity(items.len());
    for entry in items {
        let Some(group) = entry.group(m)? else {
            return Err("idea group entry has null group".to_string().into());
        };
        let token = group.token(m)?;
        let key = commands::type_name(m, token).ok_or_else(|| format!("idea group token {token:#x} has no name"))?;
        out.push(IdeaGroup { group: key, ideas: entry.count(m)?, national: group.free(m)? });
    }
    Ok(out)
}

/// What a country's panels show only to the country itself.
struct Own {
    governing_capacity: GoverningCapacity,
    /// Thousandths of a percentage point.
    inflation: i32,
    mercantilism: i32,
    loans: Loans,
    rebels: Vec<Rebels>,
}

fn own_of(m: &Memory, ctx: &impl InWorld, c: NativeCountry) -> GResult<Own> {
    let loans = loans_of(m, ctx, c)?;
    Ok(Own {
        governing_capacity: governing_capacity(m, c)?,
        inflation: c.inflation(m)?,
        mercantilism: c.mercantilism(m)?,
        loans: Loans { count: loans.len() as i32, ducats: loans.iter().fold(0.0, |sum, l| sum + l.ducats) },
        rebels: rebels_of(m, c)?,
    })
}

/// Governing capacity used and its maximum, as the game's own share of them
/// reads them.
fn governing_capacity(m: &Memory, c: NativeCountry) -> GResult<GoverningCapacity> {
    let max = maximum_governing_capacity(m, c)?;
    Ok(GoverningCapacity { used: thousandths(c.used_governing_capacity(m)?), max: thousandths(max) })
}

pub(super) fn maximum_governing_capacity(m: &Memory, c: NativeCountry) -> GResult<i32> {
    let values = modifiers::values(m, c.addr())?;
    let mut max = 0i32;
    let out = &mut max as *mut i32 as usize;
    if MAX_GOVERNING_CAPACITY.call(m, [c.addr(), out, values, 0])? != out {
        return Err("governing capacity getter returned an unexpected pointer".to_string().into());
    }
    Ok(max)
}

/// The country's loans, in the order it keeps them.
fn loans_of(m: &Memory, ctx: &impl InWorld, c: NativeCountry) -> GResult<Vec<Loan>> {
    let mut out = Vec::new();
    for l in c.loans().read(m, MOST)? {
        let lender = l.lender(m)?;
        // A lender that is no country now, as one gone since, leaves the loan
        // with none rather than the whole read failing.
        let lender = (lender.normal() && country(m, ctx, lender).is_ok()).then(|| CountryTag(lender.letters()));
        out.push(Loan { lender, ducats: l.amount(m)? as f64, interest: thousandths(l.interest(m)?), due: Date(l.due(m)?) });
    }
    Ok(out)
}

/// The rebel faction of `kind` against the country, the first when there are
/// more.
pub(crate) fn rebel_faction(m: &Memory, c: NativeCountry, kind: &str) -> GResult<Option<RebelFaction>> {
    for faction in factions(m, c)? {
        if faction_kind(m, faction)? == kind {
            return Ok(Some(faction));
        }
    }
    Ok(None)
}

/// The rebel factions against the country.
fn rebels_of(m: &Memory, c: NativeCountry) -> GResult<Vec<Rebels>> {
    factions(m, c)?
        .into_iter()
        .map(|f| Ok(Rebels { kind: faction_kind(m, f)?, name: f.name().shown(m)?, progress: thousandths(f.progress(m)?) }))
        .collect()
}

/// The rebel factions against the country at `c`: their objects.
pub(crate) fn rebel_factions(m: &Memory, c: usize) -> GResult<Vec<usize>> {
    let c = NativeCountry::from_addr(c).ok_or_else(|| "null country".to_string())?;
    Ok(factions(m, c)?.into_iter().map(RebelFaction::addr).collect())
}

/// A rebel faction's rebel type, by its key.
pub(crate) fn rebel_kind(m: &Memory, faction: usize) -> GResult<String> {
    let f = RebelFaction::from_addr(faction).ok_or_else(|| "a rebel faction that is none".to_string())?;
    faction_kind(m, f)
}

/// The country's rebel factions' objects.
fn factions(m: &Memory, c: NativeCountry) -> GResult<Vec<RebelFaction>> {
    c.rebel_factions()
        .slots(m, MOST)?
        .into_iter()
        .map(|slot| {
            let Some(faction) = slot else {
                return Err("a rebel faction that is none".to_string().into());
            };
            if !faction.is_class(m, classes::REBEL_FACTION)? {
                return Err("a rebel faction that is none".to_string().into());
            }
            Ok(faction)
        })
        .collect()
}

/// A rebel faction's kind, its type's key.
fn faction_kind(m: &Memory, f: RebelFaction) -> GResult<String> {
    let kind = f.r#type(m)?.ok_or_else(|| "rebel faction has no type".to_string())?;
    Ok(kind.key().key(m)?)
}

/// A country's budget as the economy view shows it: this month's income and
/// expenses by category, and its loans; in the player's view another
/// country's are left out.
pub fn budget(session: WorldSession, args::Budget { country: asked }: args::Budget) -> GResult<Budget> {
    let WorldSession { m, world: ctx, .. } = session;
    let tag = named(m, &ctx, asked)?;
    let c = country(m, &ctx, tag)?;
    let letters = CountryTag(tag.letters());
    if !session.sees_all_of(tag) {
        return Ok(Budget { country: letters, income: None, expenses: None, loans: None });
    }
    let entries = |values: &[i32], keys: &[&str]| -> GResult<Vec<Entry>> {
        let mut out = Vec::new();
        for (&value, &key) in values.iter().zip(keys.iter()).filter(|(_, k)| **k != "NONE") {
            let name = std::ffi::CString::new(key).map_err(|e| e.to_string())?;
            out.push(Entry {
                category: key.to_string(),
                name: game_text::plain(&game_string::localized(m, name.as_ptr() as usize)?),
                ducats: thousandths(value),
            });
        }
        Ok(out)
    };
    let income = c.income().read_all(m)?;
    let expenses = c.expenses().read_all(m)?;
    Ok(Budget {
        country: letters,
        income: Some(entries(&income, &INCOME_KEYS)?),
        expenses: Some(entries(&expenses, &EXPENSE_KEYS)?),
        loans: Some(loans_of(m, &ctx, c)?),
    })
}

/// The overlord of the country at `country` and the key of the subject type
/// it is to it, read as the game's own getter reads them; None when it has no
/// overlord.
fn subject_of(m: &Memory, country: NativeCountry) -> GResult<Option<(Tag, String)>> {
    let overlord = country.overlord(m)?;
    if !overlord.valid() {
        return Ok(None);
    }
    if overlord.index() < 0 {
        return Err(format!("{:#x} is no overlord's tag", overlord.0).into());
    }
    let record = country
        .relations()
        .get(m, overlord.index() as usize, 32768)?
        .ok_or_else(|| format!("no relation record for overlord {:#x}", overlord.0))?;
    let diplomacy = record.diplomacy(m)?.ok_or_else(|| "null country diplomacy".to_string())?;
    let other = record.other(m)?.index() as i32;
    let items = diplomacy.subjects(m)?;
    let count = diplomacy.subject_count(m)?;
    if !(0..=MOST as i32).contains(&count) {
        return Err("subject relation array bound".to_string().into());
    }
    for i in 0..count as usize {
        let Some(entry) = SubjectEntry::at_index(items, i) else {
            break;
        };
        if entry.target(m)? != other {
            continue;
        }
        let Some(relation) = entry.relation(m)? else {
            break;
        };
        if !relation.is_class(m, classes::SUBJECT_RELATION)? {
            break;
        }
        let Some(kind) = relation.r#type(m)? else {
            break;
        };
        return Ok(Some((overlord, kind.key().key(m)?)));
    }
    Err(format!("no subject relation to its overlord {:#x}", overlord.0).into())
}

/// The tags, each checked to be a country.
fn checked(m: &Memory, ctx: &impl InWorld, tags: Vec<Tag>) -> GResult<Vec<Tag>> {
    for &tag in &tags {
        if !tag.normal() {
            return Err(format!("{:#x} is no country's tag", tag.0).into());
        }
        country(m, ctx, tag)?;
    }
    Ok(tags)
}

fn rival_tags(m: &Memory, country: NativeCountry) -> GResult<Vec<Tag>> {
    chain(m, country.rivals(m)?, NativeCountry::RIVAL_TAG, NativeCountry::RIVAL_NEXT)
}

/// The tags in a chain of nodes from `first`, each with a tag at `tag` and
/// the next node at `next`.
fn chain(m: &Memory, first: usize, tag: usize, next: usize) -> GResult<Vec<Tag>> {
    containers::chain(m, first, next, MOST)?.into_iter().map(|node| Ok(Tag(m.u64(node + tag)?))).collect()
}

/// The wars going on that `country` takes part in, on either side. Only
/// these are read in full, so another war cannot fail the snapshot: one that
/// is no war or whose sides cannot be read is left out, as the country is on
/// neither side of it that can be seen; one with a tag that is no country's
/// fails the snapshot only when it is the country's.
pub(super) fn wars_of(m: &Memory, ctx: &impl InWorld, country: Tag) -> GResult<Vec<War>> {
    let data = ctx.world().wars(m)?;
    let count = ctx.world().war_count(m)?;
    if !(0..=MOST as i32).contains(&count) {
        return Err("war array bound".to_string().into());
    }
    let mut out = Vec::new();
    for i in 0..count as usize {
        let Some(war) = NativeWar::from_addr(m.ptr(data + i * 8)?) else { continue };
        let Some((attackers, defenders)) = war_sides(m, war) else { continue };
        if !attackers.iter().chain(&defenders).any(|t| t.valid() && t.index() == country.index()) {
            continue;
        }
        let name = war.name().shown(m)?;
        out.push(War { name, attackers: checked(m, ctx, attackers)?, defenders: checked(m, ctx, defenders)? });
    }
    Ok(out)
}

/// The tags of a war's attackers and defenders, not yet checked; None when
/// `war` is no war or its sides cannot be read.
pub(super) fn sides(m: &Memory, war: usize) -> Option<(Vec<Tag>, Vec<Tag>)> {
    war_sides(m, NativeWar::from_addr(war)?)
}

fn war_sides(m: &Memory, war: NativeWar) -> Option<(Vec<Tag>, Vec<Tag>)> {
    match war.vtable(m) {
        Ok(vtable) if vtable == m.at(classes::WAR) => {}
        Ok(_) => return None,
        Err(e) => {
            log_once!("countries: cannot read war vtable at {:#x}: {e}", war.addr());
            return None;
        }
    }
    let attackers = match war.attackers().read(m, MOST) {
        Ok(tags) => tags,
        Err(e) => {
            log_once!("countries: cannot read war attackers at {:#x}: {e}", war.addr());
            return None;
        }
    };
    let defenders = match war.defenders().read(m, MOST) {
        Ok(tags) => tags,
        Err(e) => {
            log_once!("countries: cannot read war defenders at {:#x}: {e}", war.addr());
            return None;
        }
    };
    Some((attackers, defenders))
}

pub fn current_governing_capacity(
    Session { m, ctx, .. }: Session,
    _: args::GoverningCapacity,
) -> GResult<eu4_harmony_remote::countries::CurrentGoverningCapacity> {
    Ok(eu4_harmony_remote::countries::CurrentGoverningCapacity {
        used: super::areas::total_used(m, ctx.country)?,
        max: maximum_governing_capacity(m, ctx.country)?,
    })
}

crate::catalogue::bind! {
    eu4_harmony_remote::countries: CountryRequest => CountryAnswer;
    Hostile => hostile;
    Get => get;
    GoverningCapacity => current_governing_capacity;
    Modifiers => modifiers;
    Budget => budget;
    Opinion => opinions::opinion;
    Opinions => opinions::opinions;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake_game::buffers::{game_tag, Object};

    /// A war of the game's class with these sides; its name is empty.
    fn war_object(m: &Memory, attackers: &[Tag], defenders: &[Tag]) -> Object {
        let tags = |tags: &[Tag]| tags.iter().map(|t| t.0).collect::<Vec<u64>>();
        Object::new(NativeWar::DEFENDERS + 16)
            .u64(0, m.at(classes::WAR) as u64)
            .string(NativeWar::NAME, "")
            .vector(NativeWar::ATTACKERS, &tags(attackers))
            .vector(NativeWar::DEFENDERS, &tags(defenders))
    }

    /// An object whose vtable's method at `slot` answers `answer`.
    fn answering(slot: usize, answer: extern "C" fn() -> usize, size: usize) -> Object {
        let vtable = Object::new(slot + 8).u64(slot, answer as usize as u64);
        Object::new(size).points_to(0, vtable)
    }

    /// The game's age of a person, here the years the test put at its birth
    /// date.
    extern "C" fn years_at_birth(person: usize) -> usize {
        unsafe { *((person + NativePerson::BIRTH) as *const i32) as usize }
    }

    /// A ruler of a dynasty, an heir of none and the game's null consort:
    /// each read as the court view shows them, the null one as none.
    #[test]
    fn a_country_s_persons_are_read_and_the_null_one_is_none() {
        use crate::fake_game::buffers::{no, yes, Image};
        let image = Image::new();
        image.function(AGE.rva(), years_at_birth as *const ());
        let m = image.memory();
        let person = |name: &str, dynasty: Object, skills: [i32; 3], age: i32| {
            answering(NativePerson::PRESENT, yes, NativePerson::BIRTH + 4)
                .string(NativePerson::GIVEN_NAME, name)
                .points_to(NativePerson::DYNASTY, dynasty)
                .i32(NativePerson::ADM, skills[0])
                .i32(NativePerson::DIP, skills[1])
                .i32(NativePerson::MIL, skills[2])
                .i32(NativePerson::BIRTH, age)
        };
        let dynasty = answering(Dynasty::VALID, yes, Dynasty::NAME + game_string::OBJECT).string(Dynasty::NAME, "de Valois");
        let marked_dynasty = answering(Dynasty::VALID, yes, Dynasty::NAME + game_string::OBJECT).string(Dynasty::NAME, "\u{bf}爱新觉罗 ");
        let han_dynasty = answering(Dynasty::VALID, yes, Dynasty::NAME + game_string::OBJECT).string(Dynasty::NAME, "\u{bf}朱");
        let ruler = person("Louis XI", dynasty, [4, 5, 2], 30);
        let heir = person("Charles", answering(Dynasty::VALID, no, 16), [1, 0, 3], 0);
        let consort = answering(NativePerson::PRESENT, no, 8);
        let marked_ruler = person("努尔哈赤", marked_dynasty, [6, 5, 6], 40);
        let stray_heir = person("\u{bf}季犛", han_dynasty, [1, 2, 2], 20);
        let country = Object::new(NativeCountry::CONSORT + 8).points_to(NativeCountry::RULER, ruler).points_to(NativeCountry::HEIR, heir).points_to(NativeCountry::CONSORT, consort);
        let marked_country = Object::new(NativeCountry::HEIR + 8).points_to(NativeCountry::RULER, marked_ruler).points_to(NativeCountry::HEIR, stray_heir);
        let c = NativeCountry::from_addr(country.at()).unwrap();
        let mc = NativeCountry::from_addr(marked_country.at()).unwrap();
        assert_eq!(person_of(m, c.ruler(m).unwrap()).unwrap(), Some(Person { name: "Louis XI".into(), dynasty: Some("de Valois".into()), adm: 4, dip: 5, mil: 2, age: 30 }));
        assert_eq!(person_of(m, c.heir(m).unwrap()).unwrap(), Some(Person { name: "Charles".into(), dynasty: None, adm: 1, dip: 0, mil: 3, age: 0 }));
        assert_eq!(person_of(m, c.consort(m).unwrap()).unwrap(), None);
        assert_eq!(
            person_of(m, mc.ruler(m).unwrap()).unwrap(),
            Some(Person { name: "努尔哈赤".into(), dynasty: Some("爱新觉罗".into()), adm: 6, dip: 5, mil: 6, age: 40 })
        );
        assert_eq!(
            person_of(m, mc.heir(m).unwrap()).unwrap(),
            Some(Person { name: "季犛".into(), dynasty: Some("朱".into()), adm: 1, dip: 2, mil: 2, age: 20 })
        );
    }

    /// Wars between countries 1 to 3, one with a tag that is no country's,
    /// and an entry that is no war: each country reads only its own wars,
    /// and only the country in the bad war fails.
    #[test]
    fn a_bad_war_fails_only_its_own_countries() {
        let m = Memory { base: 0x1_4000_0000 };
        let (a, b, c) = (game_tag(b"AAA", 1), game_tag(b"BBB", 2), game_tag(b"CCC", 3));
        let objects = [a, b, c].map(|t| Object::country(t, 0));
        let countries = Object::countries(&objects.iter().collect::<Vec<_>>());
        let first = war_object(&m, &[a, c], &[b]);
        let bad = war_object(&m, &[b], &[game_tag(b"ZZZ", 9)]);
        let not_a_war = Object::new(NativeWar::DEFENDERS + 16);
        let wars = Object::new(32).u64(0, first.at() as u64).u64(8, bad.at() as u64).u64(16, not_a_war.at() as u64);
        let world = Object::new(super::super::NativeWorld::WAR_COUNT + 4)
            .points_to(super::super::NativeWorld::WARS, wars)
            .i32(super::super::NativeWorld::WAR_COUNT, 4);
        let ctx = super::super::Ctx {
            world: super::super::NativeWorld::from_addr(world.at()).unwrap(),
            date: 0,
            player: a,
            country: NativeCountry::new(eu4_harmony_core_native::layout::DUMMY_ADDR),
            countries: super::super::CountryTable::from_addr(countries.at()).unwrap(),
        };
        let first_war = War { name: String::new(), attackers: vec![a, c], defenders: vec![b] };
        assert_eq!(wars_of(&m, &ctx, a).unwrap(), std::slice::from_ref(&first_war));
        assert_eq!(wars_of(&m, &ctx, c).unwrap(), [first_war]);
        assert!(wars_of(&m, &ctx, b).is_err());
        assert_eq!(wars_of(&m, &ctx, game_tag(b"DDD", 4)).unwrap(), []);
    }

    /// A subject whose diplomacy keeps two subject relations, one to another
    /// country and one to its overlord: the overlord's is read, with its
    /// subject type's key; a country without an overlord has none; a
    /// relation that is not of the game's class fails.
    #[test]
    fn a_subject_s_type_is_read_as_the_game_reads_it() {
        use eu4_harmony_core_native::objects::{CountryDiplomacy, CountryRelation, SubjectRelation, SubjectType};
        let m = Memory { base: 0x1_4000_0000 };
        let overlord = game_tag(b"TUR", 2);
        let kind = Object::new(SubjectType::KEY + game_string::OBJECT).string(SubjectType::KEY, "march");
        let relation = Object::new(SubjectRelation::TYPE + 8).u64(0, m.at(classes::SUBJECT_RELATION) as u64).points_to(SubjectRelation::TYPE, kind);
        let items = Object::new(SubjectEntry::SIZE * 2)
            .u64(0, 5)
            .u64(SubjectEntry::SIZE, overlord.index() as u64)
            .u64(SubjectEntry::SIZE + SubjectEntry::RELATION, relation.at() as u64);
        let diplomacy =
            Object::new(CountryDiplomacy::SUBJECT_COUNT + 8).points_to(CountryDiplomacy::SUBJECTS, items).i32(CountryDiplomacy::SUBJECT_COUNT, 2);
        let record = overlord.index() as usize * CountryRelation::SIZE;
        let records_len = CountryRelation::SIZE * 3;
        let records = Object::new(records_len).points_to(record, diplomacy).u64(record + CountryRelation::OTHER, overlord.0);
        let country = |overlord: u64| {
            Object::new(NativeCountry::OVERLORD + 8)
                .u64(NativeCountry::OVERLORD, overlord)
                .u64(NativeCountry::RELATIONS, records.at() as u64)
                .u64(NativeCountry::RELATIONS + 8, (records.at() + records_len) as u64)
        };
        let subject = country(overlord.0);
        let independent = country(0);
        assert_eq!(subject_of(&m, NativeCountry::from_addr(subject.at()).unwrap()).unwrap(), Some((overlord, "march".to_string())));
        assert_eq!(subject_of(&m, NativeCountry::from_addr(independent.at()).unwrap()).unwrap(), None);
        relation.set(0, &(m.at(classes::WAR) as u64).to_le_bytes());
        assert!(subject_of(&m, NativeCountry::from_addr(subject.at()).unwrap()).is_err());
    }

    #[test]
    fn country_named_caches_hits_validates_live_tags_and_finds_newly_added_countries() {
        use crate::fake_game::buffers::{Image, Object};
        use eu4_harmony_core_world::{clear_country_cache, CountryTable, Ctx, NativeWorld};
        clear_country_cache();
        let mng_tag = game_tag(b"MNG", 1);
        let fra_tag = game_tag(b"FRA", 2);
        let eng_tag = game_tag(b"ENG", 3);
        let mng = Object::country(mng_tag, 0);
        let fra = Object::country(fra_tag, 0);
        let eng = Object::country(eng_tag, 0);
        let list = Object::countries(&[&mng, &fra]);
        let image = Image::new();
        let _manager = image.country_manager(&list);
        let m = image.memory();
        let ctx = Ctx {
            world: NativeWorld::from_addr(1).unwrap(),
            date: 0,
            player: mng_tag,
            country: NativeCountry::from_addr(mng.at()).unwrap(),
            countries: CountryTable::from_addr(list.at()).unwrap(),
        };
        // First lookup builds the cache; repeated lookup hits it and validates.
        assert_eq!(named(m, &ctx, CountryTag(*b"FRA")).unwrap(), fra_tag);
        assert_eq!(named(m, &ctx, CountryTag(*b"MNG")).unwrap(), mng_tag);
        assert!(named(m, &ctx, CountryTag(*b"ENG")).is_err());
        // Adding a dynamic country into a previously empty slot is picked up on miss.
        list.set(eng_tag.index() as usize * 8, &(eng.at() as u64).to_le_bytes());
        assert_eq!(named(m, &ctx, CountryTag(*b"ENG")).unwrap(), eng_tag);
        // Relocating/overwriting a cached slot invalidates the stale hit and rescans.
        let tur_tag = game_tag(b"TUR", 2);
        fra.set(NativeCountry::TAG, &tur_tag.0.to_le_bytes());
        assert!(named(m, &ctx, CountryTag(*b"FRA")).is_err());
        assert_eq!(named(m, &ctx, CountryTag(*b"TUR")).unwrap(), tur_tag);
        clear_country_cache();
    }
}
