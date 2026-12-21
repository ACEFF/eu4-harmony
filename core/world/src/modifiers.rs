//! A country's modifiers as the game's own getters read them: the values
//! its getters of one modifier take, and its yes-or-no modifiers; and a set
//! of modifiers read pair by pair, each modifier named by its key
//! (docs/game/countries/modifiers.md). Every group that asks a country's
//! modifiers asks them here.
use super::{thousandths, GResult};
use eu4_harmony_core_native::{
    memory::Memory,
    objects::{Country, CountryModifiers, ModifierSet, ModifierType, NamedModifier as NativeNamedModifier, StructVec},
    points::{GameFunction, Point},
};
use eu4_harmony_remote::{
    countries::{ModifierValue, NamedModifier},
    Date,
};
use std::collections::HashMap;
use std::sync::Mutex;

struct ModifierKeyCache {
    begin: usize,
    count: usize,
    by_key: HashMap<Box<str>, i32>,
}

static MODIFIER_KEY_CACHE: Mutex<Option<ModifierKeyCache>> = Mutex::new(None);

/// Drops cached modifier key-to-index lookups and releases their heap memory.
pub fn clear_cache() {
    *MODIFIER_KEY_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// `(country + MODIFIERS)`: the country's modifiers, brought up to date;
/// their values are at its answer's [`VALUES`].
pub const OF_COUNTRY: GameFunction<1> = eu4_harmony_core_native::objects::campaign::functions::COUNTRY_MODIFIERS;
/// `(values, modifier) -> bool`: whether a yes-or-no modifier is set.
pub const HAS: GameFunction<2> = GameFunction::at(0x8e7b60);
/// Where the getter's answer holds the values the game's getters of one
/// modifier read.
pub const VALUES: usize = CountryModifiers::OWN;
/// `(set, out, modifier) -> out`: what a set has of one modifier, as the
/// game's getters total it.
const VALUE: GameFunction<3> = GameFunction::at(0x8e6bd0);

/// The most kinds of modifier believed: the game builds 0x287.
const MOST_TYPES: usize = 0x1000;

pub fn points() -> Vec<Point> {
    vec![
        Point::keep(OF_COUNTRY, "48 89 5c 24 10 48 89 7c 24 18 55 48 8d 6c 24 b0 48 81 ec 50 01 00 00 48", "country modifiers"),
        Point::keep(HAS, "48 89 5c 24 08 57 48 83 ec 20 4c 8b 0d 0f 05 a7 01 48 8b f9 8b da 4c 8d", "has a modifier"),
        Point::keep(VALUE, "40 53 48 83 ec 20 80 79 10 00 48 8b da 4c 8b d9 74 17", "a modifier's value").uses(&[ModifierSet::BY_MODIFIER]),
        // A named modifier's save writer: its set's key, the day it ends
        // unless it is none, and the bytes for one that does not end and one
        // that is hidden.
        Point::keep(0xb35bc3usize, "48 8b 5e 30", "named modifier's set").uses(&[NativeNamedModifier::SET]),
        Point::keep(0xb35bd9usize, "48 8d 93 58 01 00 00", "named set's key").uses(&[ModifierSet::NAME]),
        Point::keep(0xb35c6ausize, "81 7e 44 f8 77 9c 02", "named modifier's end").uses(&[NativeNamedModifier::EXPIRES, NativeNamedModifier::NEVER as usize]),
        Point::keep(0xb35d18usize, "0f b6 5e 4a", "named modifier that does not end").uses(&[NativeNamedModifier::PERMANENT]),
        Point::keep(0xb35d40usize, "0f b6 5e 4b", "hidden named modifier").uses(&[NativeNamedModifier::HIDDEN]),
        // The getter of one modifier's value: by the modifier's place, or
        // its pairs searched.
        Point::keep(0x8e6be2usize, "41 81 f8 86 02 00 00 7f 0e 48 8b 41 58 4d 63 c8 46 8b 54 c8 04", "modifier set by modifier").uses(&[
            ModifierSet::NONE as usize,
            ModifierSet::PAIRS,
            ModifierSet::PAIR / 2,
        ]),
        Point::keep(0x8e6bf9usize, "48 63 41 64 45 33 d2 85 c0 7e 23", "modifier set pairs").uses(&[ModifierSet::COUNT]),
        // The kinds' records as they are built: the index times 0x60 into
        // the vector, and a record's index read back.
        Point::keep(0x8f09eausize, "48 8d 0c 5b 48 c1 e1 05 48 03 0d 87 76 a6 01", "modifier types").uses(&[ModifierType::TYPES]),
        Point::keep(0x8e7b76usize, "4c 8d 04 5b 49 c1 e0 05 4b 8b 4c 08 40 47 8b 54 08 54", "modifier type's index").uses(&[ModifierType::INDEX]),
    ]
}

/// The country's modifiers handle, brought up to date, as the game's getter
/// answers them.
fn of_country_handle(m: &Memory, country: usize) -> GResult<CountryModifiers> {
    let Some(country) = Country::from_addr(country) else {
        return Err("no country".to_string().into());
    };
    CountryModifiers::from_addr(OF_COUNTRY.call(m, [country.modifiers().addr()])?).ok_or_else(|| "no modifier values".to_string().into())
}

/// The country's modifiers, brought up to date, as the game's getter
/// answers them.
pub fn of_country(m: &Memory, country: usize) -> GResult<usize> {
    Ok(of_country_handle(m, country)?.addr())
}

/// The values of the modifiers of the country at `country`, as the game's
/// getters of one modifier take them.
pub fn values(m: &Memory, country: usize) -> GResult<usize> {
    Ok(of_country_handle(m, country)?.own().addr())
}

/// Whether the yes-or-no modifier `modifier`, by its index, is set for the
/// country at `country`.
pub fn has(m: &Memory, country: usize, modifier: usize) -> GResult<bool> {
    let values = of_country_handle(m, country)?.own();
    Ok(HAS.call(m, [values.addr(), modifier])? & 0xff != 0)
}

/// The kinds of modifier, by index.
fn types(m: &Memory) -> GResult<StructVec<ModifierType>> {
    StructVec::from_addr(m.at(ModifierType::TYPES)).ok_or_else(|| "modifier types vector is null".to_string().into())
}

/// The key of the modifier of index `index`, such as `discipline`.
pub fn key(m: &Memory, index: i32) -> GResult<String> {
    let table = types(m)?;
    let count = table.len(m, MOST_TYPES)?;
    let Some(record) = usize::try_from(index).ok().map(|i| table.get(m, i, MOST_TYPES)).transpose()?.flatten() else {
        return Err(format!("modifier {index} of {count}").into());
    };
    if record.index(m)? != index {
        return Err(format!("modifier {index}'s record holds another").into());
    }
    Ok(record.key().key(m)?)
}

/// The indices of the modifiers `keys` name, in their order; refused for a
/// key that names none.
///
/// Uses a session-scoped key-to-index cache validated on every hit against live
/// modifier records so stale or relocated tables are never served.
pub fn indices(m: &Memory, keys: &[String]) -> GResult<Vec<i32>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let table = types(m)?;
    let (begin, end) = table.bounds(m)?;
    let count = eu4_harmony_core_native::containers::span(begin, end, <ModifierType as eu4_harmony_core_native::layout::SizedNativeObject>::SIZE, MOST_TYPES)?;
    let cached: Option<Vec<Option<i32>>> = {
        let guard = MODIFIER_KEY_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().filter(|c| c.begin == begin && c.count == count).map(|c| keys.iter().map(|k| c.by_key.get(k.as_str()).copied()).collect())
    };
    if let Some(hit) = cached {
        let mut valid = true;
        let mut resolved = Vec::with_capacity(keys.len());
        for (asked, maybe_index) in keys.iter().zip(hit) {
            let Some(index) = maybe_index else {
                // Never serve an unvalidated negative cache hit; rescan live memory.
                valid = false;
                break;
            };
            let ok = usize::try_from(index)
                .ok()
                .and_then(|i| table.get(m, i, MOST_TYPES).transpose())
                .transpose()?
                .is_some_and(|rec| rec.index(m).is_ok_and(|idx| idx == index) && rec.key().key(m).is_ok_and(|k| k == *asked));
            if !ok {
                valid = false;
                break;
            }
            resolved.push(index);
        }
        if valid {
            return Ok(resolved);
        }
    }
    let records = table.read(m, MOST_TYPES)?;
    let mut by_key = HashMap::with_capacity(records.len());
    for (index, record) in records.into_iter().enumerate() {
        let key = record.key().key(m)?;
        let slot = record.index(m)?;
        if slot == index as i32 {
            by_key.entry(key.into_boxed_str()).or_insert(slot);
        }
    }
    let result = keys.iter().map(|asked| by_key.get(asked.as_str()).copied().ok_or_else(|| checks::not_found(asked))).collect();
    *MODIFIER_KEY_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(ModifierKeyCache { begin, count, by_key });
    result
}

/// What the set at `set` has of each modifier `keys` name, as the game's
/// getters total it; refused for a key that names none.
pub fn totals(m: &Memory, set: usize, keys: &[String]) -> GResult<Vec<ModifierValue>> {
    let mut out = Vec::with_capacity(keys.len());
    for (key, index) in keys.iter().zip(indices(m, keys)?) {
        out.push(ModifierValue { modifier: key.clone(), value: thousandths(value(m, set, index)?) });
    }
    Ok(out)
}

/// A known modifier's value in the game's thousandths, including its callback.
pub fn value(m: &Memory, set: usize, index: i32) -> GResult<i32> {
    let mut value = 0i32;
    let at = &mut value as *mut i32 as usize;
    if VALUE.call(m, [set, at, index as usize])? != at {
        return Err("modifier getter returned an unexpected pointer".to_string().into());
    }
    Ok(value)
}

/// The named modifiers in `entries`, each with the day it ends; one the
/// scripts hide only with `hidden`.
pub fn named_modifiers(m: &Memory, entries: Vec<NativeNamedModifier>, hidden: bool) -> GResult<Vec<NamedModifier>> {
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        if !hidden && entry.hidden(m)? {
            continue;
        }
        let Some(set) = entry.set(m)? else {
            return Err("a named modifier without its set".to_string().into());
        };
        let expires = entry.expires(m)?;
        let lasts = entry.permanent(m)? || expires <= NativeNamedModifier::NEVER;
        out.push(NamedModifier { key: set.name().key(m)?, expires: (!lasts).then_some(Date(expires)) });
    }
    Ok(out)
}

/// The refusals the framework words itself for modifiers.
pub mod checks {
    use crate::{Fail, Status};

    /// The refusal of a key that names no modifier.
    pub fn not_found(key: &str) -> Fail {
        Fail::new(Status::NotFound, format!("no modifier {key:?}"))
    }
}

/// The modifiers the set at `set` holds, each with what it gives, in the
/// set's order; a place kept by modifier that holds none, and a value of
/// nothing, are left out.
pub fn pairs(m: &Memory, set: usize) -> GResult<Vec<(i32, i32)>> {
    let Some(set) = ModifierSet::from_addr(set) else {
        return Err("no modifier set".to_string().into());
    };
    let count = set.count(m)?;
    if !(0..=MOST_TYPES as i32).contains(&count) {
        return Err(format!("a modifier set of {count} pairs").into());
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    let bytes = m.bytes(set.pairs(m)?, count as usize * ModifierSet::PAIR)?;
    Ok(bytes
        .chunks_exact(ModifierSet::PAIR)
        .map(|pair| (i32::from_le_bytes(pair[..4].try_into().unwrap()), i32::from_le_bytes(pair[4..].try_into().unwrap())))
        .filter(|&(modifier, value)| modifier != ModifierSet::NONE && value != 0)
        .collect())
}

/// What the set at `set` gives, each modifier by its key.
pub fn named(m: &Memory, set: usize) -> GResult<Vec<ModifierValue>> {
    pairs(m, set)?.into_iter().map(|(modifier, value)| Ok(ModifierValue { modifier: key(m, modifier)?, value: thousandths(value) })).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use eu4_harmony_core_native::test_image::{Image, Object};

    /// A set kept as pairs and one kept by modifier, with an empty place and
    /// a value of nothing: each read as the modifiers it gives, by key.
    #[test]
    fn a_set_s_modifiers_are_read_by_their_keys() {
        let image = Image::new();
        let m = image.memory();
        let mut table = Object::new(ModifierType::SIZE * 3);
        for (i, key) in ["discipline", "land_morale", "prestige"].into_iter().enumerate() {
            let record = i * ModifierType::SIZE;
            table = table.string(record + ModifierType::KEY, key).i32(record + ModifierType::INDEX, i as i32);
        }
        image.u64(ModifierType::TYPES, table.at() as u64).u64(ModifierType::TYPES + 8, (table.at() + ModifierType::SIZE * 3) as u64);
        let pairs = |pairs: &[(i32, i32)]| {
            let array = Object::new(pairs.len().max(1) * ModifierSet::PAIR);
            for (i, (modifier, value)) in pairs.iter().enumerate() {
                array.set(i * ModifierSet::PAIR, &modifier.to_le_bytes());
                array.set(i * ModifierSet::PAIR + 4, &value.to_le_bytes());
            }
            Object::new(ModifierSet::COUNT + 4).points_to(ModifierSet::PAIRS, array).i32(ModifierSet::COUNT, pairs.len() as i32)
        };
        let as_pairs = pairs(&[(2, 500), (0, 50), (1, 0)]);
        assert_eq!(
            named(m, as_pairs.at()).unwrap(),
            [ModifierValue { modifier: "prestige".into(), value: 0.5 }, ModifierValue { modifier: "discipline".into(), value: 0.05 }]
        );
        let by_modifier = pairs(&[(0, -100), (ModifierSet::NONE, 0), (2, 1000)]).u8(ModifierSet::BY_MODIFIER, 1);
        assert_eq!(
            named(m, by_modifier.at()).unwrap(),
            [ModifierValue { modifier: "discipline".into(), value: -0.1 }, ModifierValue { modifier: "prestige".into(), value: 1.0 }]
        );
        assert!(key(m, 3).is_err());
    }

    /// Keys asked in another order than the kinds', and one that names
    /// none.
    #[test]
    fn keys_are_found_by_their_kinds_and_an_unknown_one_refused() {
        clear_cache();
        let image = Image::new();
        let m = image.memory();
        let mut table = Object::new(ModifierType::SIZE * 2);
        for (i, key) in ["discipline", "land_morale"].into_iter().enumerate() {
            let record = i * ModifierType::SIZE;
            table = table.string(record + ModifierType::KEY, key).i32(record + ModifierType::INDEX, i as i32);
        }
        image.u64(ModifierType::TYPES, table.at() as u64).u64(ModifierType::TYPES + 8, (table.at() + ModifierType::SIZE * 2) as u64);
        let keys = |keys: &[&str]| keys.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        assert!(indices(m, &[]).unwrap().is_empty());
        assert_eq!(indices(m, &keys(&["land_morale", "discipline", "land_morale"])).unwrap(), [1, 0, 1]);
        assert_eq!(indices(m, &keys(&["discipline", "flying"])).unwrap_err(), checks::not_found("flying"));

        // Repeated lookup hits the cache; in-place overwrite at the same (begin, count) invalidates both hits and misses.
        assert_eq!(indices(m, &keys(&["discipline"])).unwrap(), [0]);
        let replacement = Object::new(ModifierType::SIZE).string(ModifierType::KEY, "war_exhaustion").i32(ModifierType::INDEX, 0);
        let bytes = unsafe { std::slice::from_raw_parts(replacement.at() as *const u8, ModifierType::SIZE) };
        table.set(0, bytes);
        assert_eq!(indices(m, &keys(&["war_exhaustion", "land_morale"])).unwrap(), [0, 1]);
        assert_eq!(indices(m, &keys(&["discipline"])).unwrap_err(), checks::not_found("discipline"));

        // Relocating the table also rebuilds the cache.
        let mut moved = Object::new(ModifierType::SIZE * 2);
        for (i, key) in ["land_morale", "discipline"].into_iter().enumerate() {
            let record = i * ModifierType::SIZE;
            moved = moved.string(record + ModifierType::KEY, key).i32(record + ModifierType::INDEX, i as i32);
        }
        image.u64(ModifierType::TYPES, moved.at() as u64).u64(ModifierType::TYPES + 8, (moved.at() + ModifierType::SIZE * 2) as u64);
        assert_eq!(indices(m, &keys(&["discipline", "land_morale"])).unwrap(), [1, 0]);
        clear_cache();
    }

    /// A named modifier that ends, one that does not, one whose day is none,
    /// and a hidden one, read with and without it.
    #[test]
    fn named_modifiers_are_read_with_the_day_they_end() {
        use eu4_harmony_core_native::game_string;
        let m = Memory { base: 0x1_4000_0000 };
        let entry = |key: &str, expires: i32, permanent: bool, hidden: bool| {
            let set = Object::new(ModifierSet::NAME + game_string::OBJECT).string(ModifierSet::NAME, key);
            Object::new(NativeNamedModifier::HIDDEN + 1)
                .points_to(NativeNamedModifier::SET, set)
                .i32(NativeNamedModifier::EXPIRES, expires)
                .u8(NativeNamedModifier::PERMANENT, u8::from(permanent))
                .u8(NativeNamedModifier::HIDDEN, u8::from(hidden))
        };
        let day = Date::from_ymd(1500, 1, 1).unwrap().0;
        let entries = [
            entry("war_taxes", day, false, false),
            entry("the_wonder", day, true, false),
            entry("old_glory", NativeNamedModifier::NEVER, false, false),
            entry("for_good", NativeNamedModifier::NEVER - 2 * 8760, false, false),
            entry("secret_plan", day, false, true),
        ];
        let at = || entries.iter().map(|o| NativeNamedModifier::from_addr(o.at()).unwrap()).collect::<Vec<_>>();
        let named = |key: &str, expires: Option<i32>| NamedModifier { key: key.into(), expires: expires.map(Date) };
        assert_eq!(
            named_modifiers(&m, at(), false).unwrap(),
            [named("war_taxes", Some(day)), named("the_wonder", None), named("old_glory", None), named("for_good", None)]
        );
        assert_eq!(named_modifiers(&m, at(), true).unwrap().last(), Some(&named("secret_plan", Some(day))));
    }
}
