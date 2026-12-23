//! Whole-core static audits and offline `eu4.exe` dependency-point checks.
//!
//! Scans every `core/<crate>/src/` crate (including `core/app`, `core/base`,
//! and `core/native`) so safety invariants cover the entire core regardless
//! of crate boundaries.
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::points::{
    blank_non_code_after_cfg_test, check, describe, disjoint, hex, malformed, strip_comments_and_cfg_test, Action, Checked, Lookup, Module, Place,
};
use std::ffi::CStr;
use std::path::{Path, PathBuf};

/// All production/library source roots belonging to the core (`core/<crate>/src`
/// except proc-macros and native-sys), paired with their crate directory name.
pub(super) fn core_source_roots() -> Vec<(String, PathBuf)> {
    let core_dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut roots = Vec::new();
    for entry in std::fs::read_dir(core_dir).unwrap().map(Result::unwrap) {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if matches!(name.as_str(), "macros" | "native-sys" | "localisation" | "target") {
            continue;
        }
        let sub_src = path.join("src");
        if sub_src.is_dir() && path.join("Cargo.toml").is_file() {
            roots.push((name, sub_src));
        }
    }
    roots.sort_by(|a, b| a.0.cmp(&b.0));
    roots
}

/// Every `.rs` source file across `core/<crate>/src` crates, with its owning
/// root and crate module prefix.
pub(super) struct CoreSource {
    pub(super) prefix: String,
    pub(super) root: PathBuf,
    pub(super) path: PathBuf,
}

impl CoreSource {
    pub(super) fn rel_display(&self) -> String {
        let rel = self.path.strip_prefix(&self.root).unwrap().display().to_string().replace('\\', "/");
        format!("{}/{rel}", self.prefix)
    }

    pub(super) fn module_path(&self) -> Vec<String> {
        let rel = self.path.strip_prefix(&self.root).unwrap();
        let mut parts = vec![self.prefix.clone()];
        if let Some(parent) = rel.parent() {
            parts.extend(parent.components().map(|c| c.as_os_str().to_string_lossy().into_owned()));
        }
        let stem = rel.file_stem().unwrap().to_string_lossy();
        if stem != "mod" && stem != "lib" {
            parts.push(stem.into_owned());
        }
        parts
    }
}

pub(super) fn all_core_sources() -> Vec<CoreSource> {
    fn under(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if path.is_dir() {
                under(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    for (prefix, root) in core_source_roots() {
        let mut files = Vec::new();
        under(&root, &mut files);
        for path in files {
            out.push(CoreSource { prefix: prefix.clone(), root: root.clone(), path });
        }
    }
    out
}

/// How every point is written, without the game: its bytes parse, a
/// replacement keeps their length, a hook has room, and no two points
/// change the same bytes.
#[test]
fn every_point_is_well_formed() {
    let points = crate::this_build::declared();
    let problems: Vec<String> = points.iter().flat_map(malformed).collect();
    assert!(problems.is_empty(), "{problems:#?}");
    // Exports are far from the image and from each other.
    let addresses: Vec<usize> = points
        .iter()
        .enumerate()
        .map(|(i, p)| match p.place {
            Place::Rva(rva) => rva,
            Place::Export(_) => 0x1_0000_0000 + 0x1000 * i,
            // Another module lies far from the image and from exports.
            Place::In(_, rva) => 0x10_0000_0000 + rva,
        })
        .collect();
    disjoint(&points, &addresses).unwrap();
}

/// A jump stub continues where a point checks the code: inside one's
/// bytes, or right after them, where the jump's own bytes end.
#[test]
fn every_jump_resumes_at_code_a_point_checks() {
    let points = crate::this_build::declared();
    let checked: Vec<(usize, usize)> = points
        .iter()
        .filter(|p| p.method.is_none())
        .filter_map(|p| match p.place {
            Place::Rva(rva) => Some((rva, rva + p.bytes.split_whitespace().count())),
            Place::Export(_) | Place::In(..) => None,
        })
        .collect();
    let mut loose = Vec::new();
    for point in &points {
        if let Action::Jump { resume, .. } = point.action {
            for r in resume.iter().filter(|r| !checked.iter().any(|&(start, end)| (start..=end).contains(&r.rva))) {
                loose.push(format!("{} resumes at {:#x}, which no point checks", describe(point), r.rva));
            }
        }
    }
    assert!(loose.is_empty(), "{loose:#?}");
}

/// Every point carries in its own bytes, decoded where they lie, the
/// numbers it says it uses: a named field or global and the instruction
/// kept for it cannot drift apart.
#[test]
fn every_point_uses_what_it_names() {
    let mut wrong = Vec::new();
    for point in crate::this_build::declared().iter().filter(|p| !p.uses.is_empty()) {
        let Place::Rva(rva) = point.place else { continue };
        let code = eu4_harmony_analysis::instructions(&hex(&point.bytes).unwrap(), rva);
        let carried: Vec<u64> = code.iter().flat_map(eu4_harmony_analysis::values).collect();
        for &value in point.uses {
            if !carried.contains(&(value as u64)) {
                wrong.push(format!("{} does not use {value:#x}", describe(point)));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The least RVA a constant counts as an address from: above every
/// field's offset (the largest, 0x32604, is the interface's), below the
/// game's code.
const IMAGE: usize = 1 << 18;

/// The game addresses a source file names: the constants of at least
/// `IMAGE`, and the places its points are given, as a number or as one
/// of its constants.
fn addresses_named(text: &str) -> std::collections::BTreeSet<usize> {
    let hex = |token: &str| token.strip_prefix("0x").and_then(|digits| usize::from_str_radix(&digits.replace('_', ""), 16).ok());
    let mut constants = std::collections::HashMap::new();
    let mut named = std::collections::BTreeSet::new();
    for line in text.lines().map(str::trim).filter(|l| !l.starts_with("//")) {
        // A game function, wherever it is declared: its RVA.
        for (at, _) in line.match_indices("GameFunction::at(") {
            let value = line[at + "GameFunction::at(".len()..].split(')').next().and_then(hex);
            if let Some(value) = value {
                named.insert(value);
                if let Some((name, _)) = line.split_once("const ").and_then(|(_, rest)| rest.split_once(": GameFunction<")) {
                    constants.insert(name.to_string(), value);
                }
            }
        }
        let Some((_, rest)) = line.split_once("const ") else { continue };
        // An array of them: each of its numbers.
        if let Some((_, values)) = rest.split_once("] = [").filter(|(kind, _)| kind.contains(": [usize; ")) {
            named.extend(values.trim_end_matches("];").split(',').filter_map(|v| hex(v.trim())).filter(|&v| v >= IMAGE));
            continue;
        }
        let Some((name, value)) = rest.split_once(": usize = ") else { continue };
        if let Some(value) = hex(value.trim_end_matches(';')) {
            constants.insert(name.to_string(), value);
            if value >= IMAGE {
                named.insert(value);
            }
        }
    }
    let word = |text: &str| -> String { text.trim_start().chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect() };
    let number = |token: &str| {
        let token = token.trim_end_matches("usize");
        hex(token).or_else(|| token.parse().ok()).or_else(|| constants.get(token).copied())
    };
    for (i, _) in text.match_indices("Point::") {
        let Some(open) = text[i..].find('(') else { continue };
        let after = text[i + open + 1..].trim_start();
        let first = word(after);
        let Some(mut place) = number(&first) else { continue };
        // A place written as an offset from another: `NAME + 0x41`.
        let rest = after[first.len()..].trim_start();
        if let Some((sign, operand)) = rest.strip_prefix('+').map(|r| (1, r)).or_else(|| rest.strip_prefix('-').map(|r| (-1, r))) {
            if let Some(offset) = number(&word(operand)) {
                place = if sign > 0 { place + offset } else { place - offset };
            }
        }
        named.insert(place);
    }
    named
}

/// Each function, global and place of the game's code is named in one
/// file, which every part that relies on it reads it from: a second
/// declaration of it is a second understanding of it, which a fix would
/// not reach.
#[test]
fn every_game_address_is_named_in_one_file() {
    let files = all_core_sources();
    let mut by_address: std::collections::BTreeMap<usize, Vec<String>> = std::collections::BTreeMap::new();
    for src in &files {
        let name = src.rel_display();
        for address in addresses_named(&std::fs::read_to_string(&src.path).unwrap()) {
            by_address.entry(address).or_default().push(name.clone());
        }
    }
    let twice: Vec<String> = by_address.iter().filter(|(_, files)| files.len() > 1).map(|(a, files)| format!("{a:#x}: {}", files.join(", "))).collect();
    assert!(twice.is_empty(), "{twice:#?}");
}

/// Every `Place::Rva` `Action::Keep` dependency point across the build is
/// declared at most once (ADR framework-succeeds-or-fails-as-a-whole):
/// shared RVAs belong in `native::objects::points()`, not re-declared by
/// each consumer.
#[test]
fn every_rva_keep_point_is_declared_once() {
    let mut by_rva: std::collections::BTreeMap<usize, Vec<&'static str>> = std::collections::BTreeMap::new();
    for point in crate::this_build::declared() {
        if let (Place::Rva(rva), Action::Keep) = (point.place, point.action) {
            by_rva.entry(rva).or_default().push(point.what);
        }
    }
    let twice: Vec<String> = by_rva.iter().filter(|(_, whats)| whats.len() > 1).map(|(rva, whats)| format!("{rva:#x}: {}", whats.join(", "))).collect();
    assert!(twice.is_empty(), "duplicate Point::keep RVAs:\n{twice:#?}");
}

/// Extracts `(UPPER_FIELD_NAME, offset)` from either a `const NAME: usize = 0x...;`
/// line or a `native_object!` field line (`[mut | sub ]name: Type @ 0x...,` or
/// `addr name @ 0x...,`). Expression offsets like `0x100 + 8` are skipped rather
/// than truncated.
fn field_offset_from_line(line: &str) -> Option<(String, usize)> {
    let parse_hex_literal = |raw: &str| -> Option<usize> {
        let rest = raw.trim().strip_prefix("0x").or_else(|| raw.trim().strip_prefix("0X"))?;
        let end = rest.find(|c: char| !(c.is_ascii_hexdigit() || c == '_')).unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        let trailing = rest[end..].trim_start();
        if !trailing.is_empty() && !trailing.starts_with(',') && !trailing.starts_with('}') && !trailing.starts_with(';') {
            return None;
        }
        usize::from_str_radix(&rest[..end].replace('_', ""), 16).ok()
    };

    if let Some((field, value)) = line.split_once("const ").and_then(|(_, rest)| rest.split_once(": usize =")) {
        let offset = parse_hex_literal(value)?;
        return Some((field.trim().to_string(), offset));
    }

    let (lhs, rhs) = line.split_once('@')?;
    let offset = parse_hex_literal(rhs)?;
    let trimmed = lhs.trim();
    let ident = if let Some(rest) = trimmed.strip_prefix("addr ") {
        rest.trim()
    } else {
        let (raw_name, _) = trimmed.split_once(':')?;
        let raw_name = raw_name.trim();
        raw_name.strip_prefix("mut ").or_else(|| raw_name.strip_prefix("sub ")).unwrap_or(raw_name).trim()
    };
    let ident = ident.strip_prefix("r#").unwrap_or(ident);
    if ident.is_empty() || !ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some((ident.to_ascii_uppercase(), offset))
}

/// A field of the game's objects that more than one module reads is
/// named in `objects`, and no other file names it again. A field is
/// told by its name and its offset together: small offsets are shared
/// by many unrelated objects, so only those of at least `0x100` count,
/// where the same name at the same offset is the same field. Within a
/// `native_object!`, compile-time assertions also forbid any two fields
/// from sharing an offset even under different names.
#[test]
fn every_field_is_named_in_one_file() {
    const LEAST: usize = 0x100;
    let files = all_core_sources();
    let mut by_field: std::collections::BTreeMap<(String, usize), std::collections::BTreeSet<String>> = std::collections::BTreeMap::new();
    for src in &files {
        let name = src.rel_display();
        let prod = blank_non_code_after_cfg_test(&std::fs::read_to_string(&src.path).unwrap());
        for line in prod.lines().map(str::trim) {
            let Some((field, offset)) = field_offset_from_line(line) else { continue };
            if (LEAST..IMAGE).contains(&offset) {
                by_field.entry((field, offset)).or_default().insert(name.clone());
            }
        }
    }
    let twice: Vec<String> = by_field
        .iter()
        .filter(|(_, files)| files.len() > 1)
        .map(|((field, offset), files)| format!("{field} = {offset:#x}: {}", files.iter().cloned().collect::<Vec<_>>().join(", ")))
        .collect();
    assert!(twice.is_empty(), "{twice:#?}");
}

#[test]
fn field_offset_parser_handles_consts_and_native_object_fields() {
    assert_eq!(field_offset_from_line("pub const DATE: usize = 0x1dd0;"), Some(("DATE".into(), 0x1dd0)));
    assert_eq!(field_offset_from_line("date: i32 @ 0x1dd0,"), Some(("DATE".into(), 0x1dd0)));
    assert_eq!(field_offset_from_line("date: i32 @0X1DD0,"), Some(("DATE".into(), 0x1dd0)));
    assert_eq!(field_offset_from_line("mut speed: i32 @ 0x1e08,"), Some(("SPEED".into(), 0x1e08)));
    assert_eq!(field_offset_from_line("sub diplomacy: CountryDiplomacy @ 0x14f8,"), Some(("DIPLOMACY".into(), 0x14f8)));
    assert_eq!(field_offset_from_line("addr income @ 0xab4,"), Some(("INCOME".into(), 0xab4)));
    assert_eq!(field_offset_from_line("r#type: u32 @ 0x120,"), Some(("TYPE".into(), 0x120)));
    assert_eq!(field_offset_from_line("derived: i32 @ 0x100 + 8,"), None);
    assert_eq!(field_offset_from_line("pub struct Province (size = 0x2e10) {"), None);
    assert_eq!(field_offset_from_line("pub const DATE: usize = NativeWorld::DATE;"), None);
}

/// A game function is called through its [`GameFunction`], which says
/// how many arguments it takes, never at its address: what is called at
/// an address is a method or a pointer the game keeps.
#[test]
fn game_functions_are_called_through_their_handles() {
    let files = all_core_sources();
    let mut found = Vec::new();
    for src in &files {
        let text = std::fs::read_to_string(&src.path).unwrap();
        for (i, _) in text.match_indices(".call(") {
            let first = text[i + ".call(".len()..].split([',', ')']).next().unwrap_or("");
            if first.contains(".at(") {
                found.push(format!("{}: {}", src.rel_display(), text[i..].lines().next().unwrap()));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn addresses_are_read_from_constants_and_points() {
    let text = "const FIELD: usize = 0x28c0;\nconst F: usize = 0x93d750;\n// const OLD: usize = 0x200000;\n\
                    const SITE: usize = 0x9a1f0;\nconst BOTH: [usize; 2] = [0x300000, 0x300010];\nPoint::keep(SITE, \"c3\", \"x\");\nPoint::keep(\n    0xcd1db1usize, \"c3\", \"y\");\nPoint::keep(FIELD + 1, \"c3\", \"z\");\n\
                    const CALLED: GameFunction<2> = GameFunction::at(0x500000);\nPoint::keep(CALLED, \"c3\", \"w\");\n\
                    const TABLE: [(usize, GameFunction<1>); 1] = [(0x10, GameFunction::at(0x600000))];";
    assert_eq!(addresses_named(text), [0x28c1, 0x9a1f0, 0x93d750, 0xcd1db1, 0x300000, 0x300010, 0x500000, 0x600000].into());
}

/// Maps a module from disk the way the loader lays it out, without running
/// it, and returns where.
fn map_module(path: &std::path::Path) -> usize {
    let image = eu4_harmony_analysis::map_file(&std::fs::read(path).unwrap()).leak();
    eu4_harmony_analysis::relocate(image, image.as_ptr() as u64);
    image.as_ptr() as usize
}

/// The game's files, mapped: `eu4.exe` and the other modules points are
/// in. Calls `with` with the image and what to look places up with.
fn with_game(with: impl FnOnce(Memory, &Lookup)) {
    let dir = std::path::PathBuf::from(std::env::var("EU4_GAME_DIR").expect("set EU4_GAME_DIR"));
    let (m, exports) = map_game(&dir.join("eu4.exe"));
    let pops = map_module(&dir.join(Module::Pops.file()));
    let export = |name: &CStr| exports.get(name.to_str().unwrap()).map(|&rva| m.base + rva).ok_or_else(|| format!("no export {name:?}"));
    let module = |module: Module| match module {
        Module::Pops => Ok(pops),
    };
    with(m, &Lookup { export: &export, module: &module });
}

/// Maps `eu4.exe` from disk the way the loader lays it out, without running
/// it, and returns it with its exports.
fn map_game(path: &std::path::Path) -> (Memory, std::collections::HashMap<String, usize>) {
    let image = eu4_harmony_analysis::map_file(&std::fs::read(path).unwrap()).leak();
    eu4_harmony_analysis::relocate(image, image.as_ptr() as u64);
    let rd = |rva: usize| u32::from_le_bytes(image[rva..rva + 4].try_into().unwrap()) as usize;
    let export_dir = rd(rd(0x3c) + 24 + 112);
    let (names, ordinals, functions) = (rd(export_dir + 32), rd(export_dir + 36), rd(export_dir + 28));
    let mut exports = std::collections::HashMap::new();
    for i in 0..rd(export_dir + 24) {
        let name_rva = rd(names + 4 * i);
        let end = image[name_rva..].iter().position(|&b| b == 0).unwrap();
        let name = String::from_utf8_lossy(&image[name_rva..name_rva + end]).into_owned();
        let ordinal = u16::from_le_bytes(image[ordinals + 2 * i..ordinals + 2 * i + 2].try_into().unwrap()) as usize;
        exports.insert(name, rd(functions + 4 * ordinal));
    }
    (Memory { base: image.as_ptr() as usize }, exports)
}

/// Every dependency point against the installed game:
/// `EU4_GAME_DIR=<install dir> cargo test -p eu4-harmony-core -- --ignored`
#[test]
#[ignore = "needs the game, EU4_GAME_DIR"]
fn every_point_matches_the_installed_game() {
    with_game(|m, lookup| {
        assert_eq!(eu4_harmony_core_native::baseline::recognize(&m).unwrap(), "1.37.5");
        let points = crate::this_build::declared();
        let addresses = check(m, &points, lookup).unwrap();
        assert_eq!(addresses.len(), points.len());
    });
}

/// Every observe point forwards at least as many arguments as its function
/// reads, by the function's code: same environment variable as above.
#[test]
#[ignore = "needs the game, EU4_GAME_DIR"]
fn observers_forward_every_argument_their_function_reads() {
    let mut found = None;
    with_game(|m, lookup| found = Some((m, check(m, &crate::this_build::declared(), lookup).unwrap())));
    let (m, addresses) = found.unwrap();
    let points = crate::this_build::declared();
    let image = unsafe { eu4_harmony_analysis::loaded(m.base) };
    let mut short = Vec::new();
    for (point, &at) in points.iter().zip(&addresses) {
        let (Place::Rva(_) | Place::Export(_), Action::Observe { argc, .. }) = (point.place, &point.action) else { continue };
        let argc = *argc;
        let rva = at - m.base;
        // Exports (PhysFS) live outside the game's code; their arity is
        // the library's documented one.
        let Some(range) = eu4_harmony_analysis::bounds(image, rva) else { continue };
        let needed = eu4_harmony_analysis::arguments(&image[range.clone()], rva);
        if needed > argc {
            short.push(format!("{} at {rva:#x}: forwards {argc}, reads {needed}", point.what));
        }
    }
    assert!(short.is_empty(), "{short:#?}");
    // The check sees stack arguments: the main text method takes eleven,
    // the button text method fifteen (forwarding fewer once crashed the game).
    // The map's markers' update reads its first argument only in the
    // body the compiler split from its prologue.
    for (rva, count) in [(0x15988e0, 11), (0x1596660, 15), (0x10a6d00, 4)] {
        let range = eu4_harmony_analysis::bounds(image, rva).unwrap();
        assert_eq!(eu4_harmony_analysis::arguments(&image[range], rva), count, "{rva:#x}");
    }
}

/// Resolves `eu4_harmony_core_<subcrate>::`, `crate::`, `self::`, and
/// nested `super::` prefixes against the current module path `scope` and
/// crate prefix `crate_prefix`.
fn qualify_path(raw: &str, scope: &[String], crate_prefix: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("eu4_harmony_core_") {
        return rest.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix("crate::") {
        return format!("{crate_prefix}::{rest}");
    }
    if let Some(rest) = trimmed.strip_prefix("self::") {
        return if scope.is_empty() { rest.to_string() } else { format!("{}::{rest}", scope.join("::")) };
    }
    let mut s = trimmed;
    let mut ups = 0usize;
    while let Some(rest) = s.strip_prefix("super::") {
        ups += 1;
        s = rest;
    }
    if ups > 0 {
        let keep = scope.len().saturating_sub(ups);
        return if keep == 0 { s.to_string() } else { format!("{}::{s}", scope[..keep].join("::")) };
    }
    trimmed.to_string()
}

struct RvaIndex {
    qualified_scalars: std::collections::HashMap<String, usize>,
    unique_scalars: std::collections::HashMap<String, usize>,
    qualified_arrays: std::collections::HashMap<String, Vec<usize>>,
    unique_arrays: std::collections::HashMap<String, Vec<usize>>,
    qualified_game_fns: std::collections::HashMap<String, usize>,
    unique_game_fns: std::collections::HashMap<String, usize>,
}

impl RvaIndex {
    fn build(files: &[CoreSource]) -> Self {
        use std::collections::{BTreeSet, HashMap};
        let hex = |token: &str| token.strip_prefix("0x").and_then(|digits| usize::from_str_radix(&digits.replace('_', ""), 16).ok());
        let mut qualified_scalars = HashMap::new();
        let mut scalar_sets: HashMap<String, BTreeSet<usize>> = HashMap::new();
        let mut qualified_arrays = HashMap::new();
        let mut array_sets: HashMap<String, BTreeSet<Vec<usize>>> = HashMap::new();
        let mut qualified_game_fns = HashMap::new();
        let mut game_fn_sets: HashMap<String, BTreeSet<usize>> = HashMap::new();
        struct Forwarded {
            scope: Vec<String>,
            prefix: String,
            name: String,
            rhs: String,
            is_game_fn: bool,
        }
        let mut forwarded: Vec<Forwarded> = Vec::new();

        for src in files {
            let file_mod = src.module_path();
            let text = std::fs::read_to_string(&src.path).unwrap();
            let code = blank_non_code_after_cfg_test(&text);
            let bytes = code.as_bytes();
            let n = bytes.len();
            let mut mod_stack: Vec<(String, usize)> = Vec::new();
            let mut brace_depth = 0usize;
            let mut i = 0usize;
            while i < n {
                match bytes[i] {
                    b'{' => {
                        brace_depth += 1;
                        i += 1;
                        continue;
                    }
                    b'}' => {
                        brace_depth = brace_depth.saturating_sub(1);
                        while mod_stack.last().is_some_and(|&(_, d)| brace_depth <= d) {
                            mod_stack.pop();
                        }
                        i += 1;
                        continue;
                    }
                    _ => {}
                }
                let prev_ok = i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_' || bytes[i - 1] == b'*');
                if prev_ok && brace_depth == mod_stack.len() && bytes[i..].starts_with(b"mod ") {
                    let after = code[i + 4..].trim_start();
                    let mname: String = after.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                    let after_name = after[mname.len()..].trim_start();
                    if !mname.is_empty() && after_name.starts_with('{') {
                        mod_stack.push((mname, brace_depth));
                        i += 4;
                        continue;
                    }
                }
                if prev_ok && brace_depth == mod_stack.len() && bytes[i..].starts_with(b"const ") && !bytes[i + 6..].starts_with(b"fn ") {
                    let start = i + 6;
                    let mut j = start;
                    let mut d = 0usize;
                    while j < n {
                        match bytes[j] {
                            b'{' | b'(' | b'[' => d += 1,
                            b'}' | b')' | b']' => d = d.saturating_sub(1),
                            b';' if d == 0 => break,
                            _ => {}
                        }
                        j += 1;
                    }
                    if j < n && bytes[j] == b';' {
                        let stmt: String = code[start..j].split_whitespace().collect::<Vec<_>>().join(" ");
                        let mut scope = file_mod.clone();
                        scope.extend(mod_stack.iter().map(|(m, _)| m.clone()));
                        let qual = |name: &str| if scope.is_empty() { name.to_string() } else { format!("{}::{name}", scope.join("::")) };
                        if let Some((name, after)) = stmt
                            .split_once(": GameFunction<")
                            .or_else(|| stmt.split_once(": crate::points::GameFunction<"))
                            .or_else(|| stmt.split_once(": eu4_harmony_core_native::points::GameFunction<"))
                        {
                            let name = name.trim();
                            if let Some(at) = after.find("GameFunction::at(") {
                                if let Some(val) = after[at + "GameFunction::at(".len()..].split(')').next().and_then(|s| hex(s.trim())) {
                                    let q = qual(name);
                                    qualified_scalars.insert(q.clone(), val);
                                    scalar_sets.entry(name.to_string()).or_default().insert(val);
                                    qualified_game_fns.insert(q, val);
                                    game_fn_sets.entry(name.to_string()).or_default().insert(val);
                                }
                            } else if let Some((_, rhs)) = after.split_once('=') {
                                forwarded.push(Forwarded {
                                    scope: scope.clone(),
                                    prefix: src.prefix.clone(),
                                    name: name.to_string(),
                                    rhs: rhs.trim().to_string(),
                                    is_game_fn: true,
                                });
                            }
                        } else if let Some((head, values)) = stmt.split_once("] = [").filter(|(kind, _)| kind.contains(": [usize;")) {
                            if let Some((name, _)) = head.split_once(':') {
                                let vals: Vec<usize> = values.trim_end_matches(']').split(',').filter_map(|v| hex(v.trim())).filter(|&v| v >= IMAGE).collect();
                                if !vals.is_empty() {
                                    let name = name.trim();
                                    qualified_arrays.insert(qual(name), vals.clone());
                                    array_sets.entry(name.to_string()).or_default().insert(vals);
                                }
                            }
                        } else if let Some((name, value)) = stmt.split_once(": usize =") {
                            let name = name.trim();
                            let rhs = value.trim();
                            if let Some(val) = hex(rhs.trim_end_matches("usize").trim()) {
                                if val >= IMAGE {
                                    qualified_scalars.insert(qual(name), val);
                                    scalar_sets.entry(name.to_string()).or_default().insert(val);
                                }
                            } else {
                                forwarded.push(Forwarded {
                                    scope: scope.clone(),
                                    prefix: src.prefix.clone(),
                                    name: name.to_string(),
                                    rhs: rhs.to_string(),
                                    is_game_fn: false,
                                });
                            }
                        }
                        i = j + 1;
                        continue;
                    }
                }
                i += 1;
            }
        }

        for Forwarded { scope, prefix, name, rhs, is_game_fn } in forwarded {
            let target = rhs.strip_suffix(".rva()").unwrap_or(&rhs).trim();
            if target.is_empty() || !target.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':') {
                continue;
            }
            let q_target = qualify_path(target, &scope, &prefix);
            let val = Self::resolve_qualified(&qualified_scalars, &q_target).or_else(|| {
                (!q_target.contains("::")).then(|| scalar_sets.get(&q_target).filter(|s| s.len() == 1).map(|s| *s.iter().next().unwrap())).flatten()
            });
            if let Some(val) = val {
                let q = if scope.is_empty() { name.clone() } else { format!("{}::{name}", scope.join("::")) };
                qualified_scalars.insert(q.clone(), val);
                scalar_sets.entry(name.clone()).or_default().insert(val);
                if is_game_fn {
                    qualified_game_fns.insert(q, val);
                    game_fn_sets.entry(name).or_default().insert(val);
                }
            }
        }

        let unique_scalars = scalar_sets.into_iter().filter_map(|(k, s)| (s.len() == 1).then(|| (k, *s.iter().next().unwrap()))).collect();
        let unique_arrays = array_sets.into_iter().filter_map(|(k, s)| (s.len() == 1).then(|| (k, s.into_iter().next().unwrap()))).collect();
        let unique_game_fns = game_fn_sets.into_iter().filter_map(|(k, s)| (s.len() == 1).then(|| (k, *s.iter().next().unwrap()))).collect();
        Self { qualified_scalars, unique_scalars, qualified_arrays, unique_arrays, qualified_game_fns, unique_game_fns }
    }

    fn resolve_qualified(map: &std::collections::HashMap<String, usize>, path: &str) -> Option<usize> {
        let suffix = format!("::{path}");
        let mut found: Option<usize> = None;
        for (k, &v) in map {
            if k == path || k.ends_with(&suffix) {
                if let Some(prev) = found {
                    if prev != v {
                        return None;
                    }
                }
                found = Some(v);
            }
        }
        found
    }

    fn resolve_qualified_array(map: &std::collections::HashMap<String, Vec<usize>>, path: &str) -> Option<Vec<usize>> {
        let suffix = format!("::{path}");
        let mut found: Option<Vec<usize>> = None;
        for (k, v) in map {
            if k == path || k.ends_with(&suffix) {
                if let Some(prev) = &found {
                    if prev != v {
                        return None;
                    }
                }
                found = Some(v.clone());
            }
        }
        found
    }
}

/// Parses every `m.at(...)` and `GAME_FN.call(...)` game-address lookup in
/// `raw_src` and resolves it using `super::`/`self::`/`crate::`-aware paths,
/// file-local constants (including forwarded constants), qualified module
/// paths, and uniquely named crate-wide constants.
fn memory_at_rvas(raw_src: &str, file_mod: &[String], crate_prefix: &str, index: &RvaIndex) -> Vec<(String, usize)> {
    let code = blank_non_code_after_cfg_test(raw_src);
    let hex = |token: &str| token.strip_prefix("0x").and_then(|digits| usize::from_str_radix(&digits.replace('_', ""), 16).ok());
    let mut aliases: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for (idx, _) in code.match_indices(" as ") {
        let before = code[..idx].trim_end();
        let orig: String = before.chars().rev().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':').collect::<String>().chars().rev().collect();
        let alias: String = code[idx + 4..].trim_start().chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
        let orig_tail = orig.rsplit("::").next().unwrap_or(&orig);
        if !orig_tail.is_empty() && !alias.is_empty() && orig_tail.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
            aliases.insert(alias, orig);
        }
    }
    let prefix = if file_mod.is_empty() { String::new() } else { format!("{}::", file_mod.join("::")) };
    let mut local_scalars = std::collections::HashMap::new();
    let mut local_arrays = std::collections::HashMap::new();
    let mut local_game_fns = std::collections::HashMap::new();
    for (k, &v) in &index.qualified_scalars {
        if let Some(tail) = k.strip_prefix(&prefix) {
            if !tail.contains("::") {
                local_scalars.insert(tail.to_string(), v);
            }
        }
    }
    for (k, v) in &index.qualified_arrays {
        if let Some(tail) = k.strip_prefix(&prefix) {
            if !tail.contains("::") {
                local_arrays.insert(tail.to_string(), v.clone());
            }
        }
    }
    for (k, &v) in &index.qualified_game_fns {
        if let Some(tail) = k.strip_prefix(&prefix) {
            if !tail.contains("::") {
                local_game_fns.insert(tail.to_string(), v);
            }
        }
    }

    let resolve_from = |raw_path: &str,
                        locals: &std::collections::HashMap<String, usize>,
                        qualified: &std::collections::HashMap<String, usize>,
                        uniques: &std::collections::HashMap<String, usize>|
     -> Option<usize> {
        let trimmed = raw_path.trim();
        if !trimmed.contains("::") {
            if let Some(&v) = locals.get(trimmed) {
                return Some(v);
            }
            if let Some(orig) = aliases.get(trimmed) {
                let q = qualify_path(orig, file_mod, crate_prefix);
                if let Some(v) = RvaIndex::resolve_qualified(qualified, &q) {
                    return Some(v);
                }
                let tail = q.rsplit("::").next().unwrap_or(&q);
                if let Some(&v) = uniques.get(tail) {
                    return Some(v);
                }
            }
            return uniques.get(trimmed).copied();
        }
        let q = qualify_path(trimmed, file_mod, crate_prefix);
        RvaIndex::resolve_qualified(qualified, &q)
    };

    let mut out = Vec::new();
    let mut off = 0usize;
    while let Some(pos) = code[off..].find(".at(") {
        let abs = off + pos;
        let before = &code[..abs];
        let after = &code[abs + 4..];
        off = abs + 4;
        if before.ends_with("GameFunction:") || before.ends_with(':') {
            continue;
        }
        let mut depth = 1usize;
        let mut arg_end = None;
        for (i, ch) in after.char_indices() {
            if ch == '(' {
                depth += 1;
            } else if ch == ')' {
                depth -= 1;
                if depth == 0 {
                    arg_end = Some(i);
                    break;
                }
            }
        }
        let Some(arg_end) = arg_end else { continue };
        let expr: String = after[..arg_end].split_whitespace().collect::<Vec<_>>().join(" ");
        let base = expr.strip_suffix(".rva()").unwrap_or(&expr).trim();
        if let Some(val) = hex(base.trim_end_matches("usize")) {
            if val >= IMAGE {
                out.push((expr, val));
            }
            continue;
        }
        if let Some((arr_part, idx_part)) = base.split_once('[').and_then(|(a, b)| b.strip_suffix(']').map(|i| (a, i))) {
            let arr_trim = arr_part.trim();
            let arr = if !arr_trim.contains("::") {
                local_arrays.get(arr_trim).cloned().or_else(|| {
                    let canonical = aliases.get(arr_trim).map(String::as_str).unwrap_or(arr_trim);
                    let q = qualify_path(canonical, file_mod, crate_prefix);
                    if q.contains("::") {
                        RvaIndex::resolve_qualified_array(&index.qualified_arrays, &q)
                    } else {
                        index.unique_arrays.get(&q).cloned()
                    }
                })
            } else {
                let q = qualify_path(arr_trim, file_mod, crate_prefix);
                RvaIndex::resolve_qualified_array(&index.qualified_arrays, &q)
            };
            if let (Some(vals), Ok(i)) = (arr, idx_part.trim().parse::<usize>()) {
                if let Some(&val) = vals.get(i) {
                    out.push((expr, val));
                }
            }
            continue;
        }
        if let Some(val) = resolve_from(base, &local_scalars, &index.qualified_scalars, &index.unique_scalars) {
            out.push((expr, val));
        }
    }

    let mut call_off = 0usize;
    while let Some(pos) = code[call_off..].find(".call(") {
        let abs = call_off + pos;
        call_off = abs + 6;
        let before = code[..abs].trim_end();
        let recv: String = before.chars().rev().take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':').collect::<String>().chars().rev().collect();
        let tail = recv.rsplit("::").next().unwrap_or(&recv);
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') {
            if let Some(val) = resolve_from(&recv, &local_game_fns, &index.qualified_game_fns, &index.unique_game_fns) {
                out.push((format!("{recv}.call"), val));
            }
        }
    }
    out
}

fn declared_speed_up_name(raw_src: &str) -> Option<String> {
    let prod = strip_comments_and_cfg_test(raw_src);
    let at = prod.find("SpeedUp::new(")?;
    let rest = prod[at + "SpeedUp::new(".len()..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// Every game address passed to `Memory::at(...)` or `GameFunction::call(...)`
/// anywhere in production code must be covered by a dependency point in
/// `this_build::declared()`.
#[test]
fn every_memory_at_address_is_checked() {
    let files = all_core_sources();
    let index = RvaIndex::build(&files);
    let checked = Checked::of(&crate::this_build::declared());
    let mut unchecked = Vec::new();
    for src in &files {
        let rel = src.rel_display();
        // `dev/` modules are only compiled and declared in `dev` builds.
        if !cfg!(feature = "dev") && (rel.starts_with("dev\\") || rel.starts_with("dev/")) {
            continue;
        }
        let text = std::fs::read_to_string(&src.path).unwrap();
        let file_mod = src.module_path();
        for (expr, rva) in memory_at_rvas(&text, &file_mod, &src.prefix, &index) {
            if !checked.contains(rva) {
                unchecked.push(format!("{rel}: {expr} -> {rva:#x} is not covered by any dependency point"));
            }
        }
    }
    assert!(unchecked.is_empty(), "unchecked Memory::at / GameFunction::call addresses:\n{unchecked:#?}");
}

/// Every speed-up must remain self-contained with the always-installed
/// base points (`this_build::base_points()` + its own `points()`): no
/// speed-up may rely on a `Memory::at(...)` or `GameFunction::call(...)`
/// RVA that is only checked by a different speed-up (which `dev.toml`'s
/// `game-paths` can disable). Covers single-file, `mod.rs`, and Rust 2018
/// `<stem>.rs` + `<stem>/` directory-module speed-ups.
#[test]
fn speed_ups_do_not_borrow_other_speed_ups_points() {
    let files = all_core_sources();
    let index = RvaIndex::build(&files);
    let base_checked = Checked::of(&crate::this_build::base_points());
    let mut decls: Vec<(std::path::PathBuf, Option<std::path::PathBuf>, String)> = Vec::new();
    let mut decl_files = std::collections::HashSet::new();
    for src in &files {
        let text = std::fs::read_to_string(&src.path).unwrap();
        let Some(name) = declared_speed_up_name(&text) else { continue };
        let dir_scope = if src.path.file_name().is_some_and(|n| n == "mod.rs") {
            Some(src.path.parent().unwrap().to_path_buf())
        } else {
            let sibling = src.path.with_extension("");
            sibling.is_dir().then_some(sibling)
        };
        decl_files.insert(src.path.clone());
        decls.push((src.path.clone(), dir_scope, name));
    }

    let mut borrowed = Vec::new();
    for (decl_file, dir_scope, name) in &decls {
        let Some(su_points) = crate::this_build::speed_up_points(name) else { continue };
        let own_checked = Checked::of(&su_points);
        for src in &files {
            let in_scope = &src.path == decl_file || (dir_scope.as_ref().is_some_and(|d| src.path.starts_with(d)) && !decl_files.contains(&src.path));
            if !in_scope {
                continue;
            }
            let text = std::fs::read_to_string(&src.path).unwrap();
            let file_mod = src.module_path();
            let rel = src.rel_display();
            for (expr, rva) in memory_at_rvas(&text, &file_mod, &src.prefix, &index) {
                if !base_checked.contains(rva) && !own_checked.contains(rva) {
                    borrowed.push(format!("{rel} ({name}): {expr} -> {rva:#x} is not checked by base points or `{name}` itself"));
                }
            }
        }
    }
    assert!(borrowed.is_empty(), "speed-ups borrowing another speed-up's dependency points:\n{borrowed:#?}");
}

/// Every function with a body that the game's code may call, an
/// `extern` one, is marked `#[called_by_game]`, or is a naked stub that
/// calls one through `call_rust!`: none can let a panic into the game's
/// code. The proxy's bootstrap catches its own, as under the loader lock
/// it cannot tell the player.
#[test]
fn every_function_the_game_calls_is_guarded() {
    /// Whether `file` is a module built only for tests, such as the game's
    /// memory as a test lays it out: declared under `#[cfg(test)]` in
    /// its parent, whose stand-ins for the game's functions the game never
    /// calls.
    fn for_tests(src: &std::path::Path, file: &std::path::Path) -> bool {
        let mut cur = file;
        while let Some(dir) = cur.parent() {
            let stem = if cur.file_name().and_then(|s| s.to_str()) == Some("mod.rs") {
                dir.file_name().and_then(|s| s.to_str())
            } else {
                cur.file_stem().and_then(|s| s.to_str())
            };
            let search_dir = if cur.file_name().and_then(|s| s.to_str()) == Some("mod.rs") { dir.parent() } else { Some(dir) };
            if let (Some(parent_dir), Some(stem)) = (search_dir, stem) {
                let parents = [parent_dir.join("mod.rs"), parent_dir.join("lib.rs"), parent_dir.with_extension("rs")];
                let matched = parents.iter().filter_map(|p| std::fs::read_to_string(p).ok()).any(|text| {
                    let lines: Vec<&str> = text.lines().map(str::trim).collect();
                    lines.windows(2).any(|w| {
                        (w[0] == "#[cfg(test)]" || w[0] == "#[cfg(any(test, feature = \"testing\"))]")
                            && [format!("mod {stem};"), format!("pub mod {stem};"), format!("pub(crate) mod {stem};"), format!("pub(super) mod {stem};")]
                                .iter()
                                .any(|d| w[1] == d)
                    })
                });
                if matched {
                    return true;
                }
            }
            if dir == src {
                break;
            }
            cur = dir;
        }
        false
    }
    let mut bare = Vec::new();
    for src in all_core_sources().into_iter().filter(|s| !for_tests(&s.root, &s.path)) {
        let text = std::fs::read_to_string(&src.path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        // A file's tests, at its end, call nothing of the game's.
        let tests = lines.windows(2).position(|w| w[0].trim() == "#[cfg(test)]" && w[1].starts_with("mod tests")).unwrap_or(lines.len());
        for (n, line) in lines[..tests].iter().enumerate() {
            let code = line.trim_start();
            let code = match code.strip_prefix("pub") {
                Some(rest) if rest.starts_with('(') => rest.split_once(") ").map_or(code, |(_, after)| after),
                Some(rest) => rest.trim_start(),
                None => code,
            };
            let code = code.strip_prefix("unsafe ").unwrap_or(code);
            if !(code.starts_with("extern \"C\" fn ") || code.starts_with("extern \"C-unwind\" fn ") || code.starts_with("extern \"system\" fn "))
                || code.contains("eu4_harmony_bootstrap")
                // `bootstrap_entry` runs under its own `catch_unwind` + `fail_startup`
                // and uses non-unwinding `"system"` ABI so `eu4_harmony_bootstrap` in
                // `.text$zzz` compiles to a tail jump without a trailing EH funclet.
                || (src.path.ends_with("app/src/lib.rs") && code.starts_with("extern \"system\" fn bootstrap_entry("))
            {
                continue;
            }
            // A declaration has no body.
            let ends = lines[n..].iter().find(|l| l.trim_end().ends_with('{') || l.trim_end().ends_with(';'));
            if ends.is_some_and(|l| l.trim_end().ends_with(';')) {
                continue;
            }
            let attributes = lines[..n].iter().rev().map(|l| l.trim()).take_while(|l| l.starts_with("#[") || l.starts_with("//"));
            let is_mid_hook_macro_handler = src.path.ends_with("mid_hook.rs")
                && (code.starts_with("extern \"C\" fn __handler(") || code.starts_with("extern \"C-unwind\" fn __handler("))
                && lines.get(n + 1).is_some_and(|next| next.trim_start().starts_with("$crate::mid_hook::__guarded("));
            if !is_mid_hook_macro_handler && !attributes.into_iter().any(|a| a == "#[called_by_game]" || a == "#[unsafe(naked)]") {
                bare.push(format!("{}:{}", src.path.display(), n + 1));
            }
        }
    }
    assert!(bare.is_empty(), "functions the game calls that are not #[called_by_game]: {bare:#?}");
}

/// Every stub's call into Rust goes through `call_rust!`, `mid_hook!`, or
/// `replace_hook!`: a stub that writes `call {name}` itself is a frame someone
/// worked out by hand.
#[test]
fn stubs_call_rust_only_through_the_shared_frame() {
    let mut found = Vec::new();
    for src in all_core_sources() {
        if src.path.ends_with("stub.rs") || src.path.ends_with("mid_hook.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&src.path).unwrap();
        for (n, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("\"call {") {
                found.push(format!("{}:{}", src.path.display(), n + 1));
            }
        }
    }
    assert!(found.is_empty(), "hand-written calls into Rust: {found:?}");
}

/// Every production naked function that calls `call_rust!(...)` without
/// `called,` must be registered in a `Point::jump`; `Point::replace` naked
/// wrappers must use `call_rust!(called, ...)` so `eu4h_call_rust_called`
/// never probes `JUMP_STUBS`.
#[test]
fn non_jump_naked_stubs_use_called_call_rust() {
    fn contains_ident(haystack: &str, ident: &str) -> bool {
        let b = haystack.as_bytes();
        let is_ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        haystack.match_indices(ident).any(|(i, _)| {
            let left_ok = i == 0 || !is_ident(b[i - 1]);
            let right_ok = i + ident.len() >= b.len() || !is_ident(b[i + ident.len()]);
            left_ok && right_ok
        })
    }

    let mut bad = Vec::new();
    for src in all_core_sources() {
        if src.path.ends_with("stub.rs") || src.path.ends_with("mid_hook.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&src.path).unwrap();
        // Blank comments and string/char interiors so commented-out
        // `Point::jump`, description strings containing `(` / `)`,
        // or comments mentioning `fn ` / `call_rust!` cannot fool
        // the scanner.
        let prod = blank_non_code_after_cfg_test(&text);
        let mut search_from = 0usize;
        while let Some(pos) = prod[search_from..].find("#[unsafe(naked)]") {
            let start = search_from + pos;
            let rest = &prod[start..];
            let Some(fn_pos) = rest.find("fn ") else { break };
            let name: String = rest[fn_pos + 3..].chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
            let Some(open) = rest[fn_pos..].find('{') else { break };
            let mut depth = 0usize;
            let mut end = fn_pos + open;
            for (off, ch) in rest[fn_pos + open..].char_indices() {
                if ch == '{' {
                    depth += 1;
                } else if ch == '}' {
                    depth -= 1;
                    if depth == 0 {
                        end = fn_pos + open + off + 1;
                        break;
                    }
                }
            }
            if name.is_empty() {
                search_from = start + end;
                continue;
            }
            let body = &rest[fn_pos + open..end];
            let mut call_off = 0usize;
            let mut uses_jump_call_rust = false;
            while let Some(ci) = body[call_off..].find("call_rust!(") {
                let args = body[call_off + ci + "call_rust!(".len()..].trim_start();
                if !args.starts_with("called,") {
                    uses_jump_call_rust = true;
                    break;
                }
                call_off += ci + "call_rust!(".len();
            }
            if uses_jump_call_rust {
                let registered_as_jump = prod.match_indices("Point::jump(").any(|(ji, _)| {
                    let args_start = ji + "Point::jump(".len();
                    let slice = &prod[args_start..];
                    let mut paren = 1usize;
                    let mut args_end = slice.len();
                    for (k, ch) in slice.char_indices() {
                        if ch == '(' {
                            paren += 1;
                        } else if ch == ')' {
                            paren -= 1;
                            if paren == 0 {
                                args_end = k;
                                break;
                            }
                        }
                    }
                    contains_ident(&slice[..args_end], &name)
                });
                if !registered_as_jump {
                    bad.push(format!("{}:{name}", src.path.display()));
                }
            }
            search_from = start + end;
        }
    }
    assert!(bad.is_empty(), "non-jump naked functions using jump-mode call_rust! (use `call_rust!(called, ...)`): {bad:?}");
}

/// Hand-computing `[rbp + ...]` or `[rbp - ...]` inside `call_rust!` mixes
/// game `rsp`, game `rbp`, and the stub frame pointer (`push rbp; mov rbp, rsp`)
/// and is a recurring source of off-by-8 / wrong-base bugs. New hooks must use
/// `mid_hook!` (`ctx.frame_addr(...)` / `ctx.stack_addr(...)`) instead; this
/// legacy table is strictly ratchet-only (shrink it as old stubs migrate).
#[test]
fn call_rust_does_not_add_new_rbp_offsets() {
    const LEGACY: &[(&str, usize)] = &[];

    fn count_call_rust_with_rbp_offset(prod: &str) -> usize {
        let mut count = 0usize;
        let mut search_from = 0usize;
        while let Some(pos) = prod[search_from..].find("call_rust!") {
            let after_bang = search_from + pos + "call_rust!".len();
            let ws_len = prod[after_bang..].len() - prod[after_bang..].trim_start().len();
            let open_pos = after_bang + ws_len;
            let Some((open, close)) = prod[open_pos..].chars().next().and_then(|c| match c {
                '(' => Some(('(', ')')),
                '[' => Some(('[', ']')),
                '{' => Some(('{', '}')),
                _ => None,
            }) else {
                search_from = after_bang;
                continue;
            };
            let args_start = open_pos + 1;
            let slice = &prod[args_start..];
            let mut depth = 1usize;
            let mut in_str = false;
            let mut escaped = false;
            let mut args_end = slice.len();
            for (k, ch) in slice.char_indices() {
                if in_str {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        in_str = false;
                    }
                    continue;
                }
                if ch == '"' {
                    in_str = true;
                } else if ch == open {
                    depth += 1;
                } else if ch == close {
                    depth -= 1;
                    if depth == 0 {
                        args_end = k;
                        break;
                    }
                }
            }
            let block = &slice[..args_end];
            let has_rbp_offset = block.match_indices("[rbp").any(|(i, _)| {
                let after = block[i + "[rbp".len()..].trim_start();
                after.starts_with('+') || after.starts_with('-')
            });
            if has_rbp_offset {
                count += 1;
            }
            search_from = args_start + args_end;
        }
        count
    }

    let legacy: std::collections::BTreeMap<&str, usize> = LEGACY.iter().copied().collect();
    let mut actual: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();

    for src in all_core_sources() {
        if src.path.ends_with("stub.rs") || src.path.ends_with("mid_hook.rs") || src.path.ends_with("points_audit_test.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&src.path).unwrap();
        let prod = strip_comments_and_cfg_test(&text);
        let hits = count_call_rust_with_rbp_offset(&prod);
        if hits > 0 {
            actual.insert(src.rel_display().replace('\\', "/"), hits);
        }
    }

    let mut problems = Vec::new();
    for (file, &hits) in &actual {
        match legacy.get(file.as_str()) {
            None => problems.push(format!("{file}: {hits} new `call_rust!` site(s) using `[rbp +/- ...]`; use `mid_hook!` instead")),
            Some(&limit) if hits > limit => {
                problems.push(format!("{file}: {hits} > legacy limit {limit} `call_rust!` `[rbp +/- ...]` sites; use `mid_hook!` instead"))
            }
            Some(&limit) if hits < limit => {
                problems.push(format!("{file}: dropped from {limit} to {hits}; tighten LEGACY in call_rust_does_not_add_new_rbp_offsets"))
            }
            Some(_) => {}
        }
    }
    for (&file, &limit) in &legacy {
        if !actual.contains_key(file) {
            problems.push(format!("{file}: dropped from {limit} to 0; remove it from LEGACY in call_rust_does_not_add_new_rbp_offsets"));
        }
    }
    assert!(problems.is_empty(), "call_rust! `[rbp +/- ...]` ratchet violations:\n{problems:#?}");
}

/// Speed-ups may be toggled independently via `dev.toml` `game-paths`, so one
/// speed-up module must not call into another speed-up module (shared native
/// helpers belong in an always-on module or `native::objects`). The allowlisted
/// edges share only pure-Rust constants/thread-pool helpers or functions that
/// check `speed::game_path(&SPEED_UP)` and fall back cleanly when disabled.
#[test]
fn speed_ups_do_not_reference_other_speed_up_modules() {
    const ALLOWED_PURE_RUST_EDGES: &[(&str, &str)] = &[
        // `saving/stored.rs` reads `COPY_LEVEL` (const) and runs CRC chunks on `parallel::each` (thread pool).
        ("speed/saving/stored.rs", "background"),
        ("speed/saving/stored.rs", "parallel"),
        // `saving/sum.rs` runs checksum chunks on `parallel::pool`/`parallel::each` (pure Rust thread pool).
        ("speed/saving/sum.rs", "parallel"),
        // `loading/fast_lexer.rs` calls `token_lookup::lookup_ascii_slice`, which checks `speed::game_path(&SPEED_UP)`
        // and returns `None` (falling back to vanilla lexing) whenever `token-lookup` is disabled.
        ("speed/loading/fast_lexer.rs", "token_lookup"),
    ];

    fn is_ident(c: u8) -> bool {
        c.is_ascii_alphanumeric() || c == b'_'
    }

    /// Matches `needle` at token boundaries: not preceded by ident/`.`/`:` and
    /// not followed by an identifier character (covering `::`, `;`, `,`, `}`,
    /// ` as `, etc.).
    fn contains_path_token(haystack: &str, needle: &str) -> bool {
        let b = haystack.as_bytes();
        haystack.match_indices(needle).any(|(i, _)| {
            let left_ok = i == 0 || (!is_ident(b[i - 1]) && b[i - 1] != b'.' && b[i - 1] != b':');
            let end = i + needle.len();
            let right_ok = end >= b.len() || !is_ident(b[end]);
            left_ok && right_ok
        })
    }

    /// Matches grouped `use <prefix>::{..., <leaf>, ...}` imports.
    fn contains_grouped_import(haystack: &str, prefix: &str, leaf: &str) -> bool {
        let needle = format!("{prefix}::{{");
        let b = haystack.as_bytes();
        haystack.match_indices(&needle).any(|(i, _)| {
            let left_ok = i == 0 || (!is_ident(b[i - 1]) && b[i - 1] != b'.' && b[i - 1] != b':');
            if !left_ok {
                return false;
            }
            let slice = &haystack[i + needle.len()..];
            let mut depth = 1usize;
            let mut end = slice.len();
            for (k, ch) in slice.char_indices() {
                if ch == '{' {
                    depth += 1;
                } else if ch == '}' {
                    depth -= 1;
                    if depth == 0 {
                        end = k;
                        break;
                    }
                }
            }
            contains_path_token(&slice[..end], leaf)
        })
    }

    struct SpeedUpDecl {
        decl_file: PathBuf,
        dir_scope: Option<PathBuf>,
        prefix: String,
        rel_mod: Vec<String>,
        name: String,
    }

    let files = all_core_sources();
    let mut decls = Vec::new();
    let mut decl_files = std::collections::HashSet::new();
    for src in &files {
        let text = std::fs::read_to_string(&src.path).unwrap();
        let Some(name) = declared_speed_up_name(&text) else { continue };
        let full_mod = src.module_path();
        let rel_mod = full_mod[1..].to_vec();
        if rel_mod.is_empty() {
            continue;
        }
        let dir_scope = if src.path.file_name().is_some_and(|n| n == "mod.rs") {
            Some(src.path.parent().unwrap().to_path_buf())
        } else {
            let sibling = src.path.with_extension("");
            sibling.is_dir().then_some(sibling)
        };
        decl_files.insert(src.path.clone());
        decls.push(SpeedUpDecl { decl_file: src.path.clone(), dir_scope, prefix: src.prefix.clone(), rel_mod, name });
    }

    let mut violations = Vec::new();
    for src_su in &decls {
        for src in &files {
            let in_scope =
                src.path == src_su.decl_file || (src_su.dir_scope.as_ref().is_some_and(|d| src.path.starts_with(d)) && !decl_files.contains(&src.path));
            if !in_scope {
                continue;
            }
            let src_rel = src.rel_display().replace('\\', "/");
            let text = std::fs::read_to_string(&src.path).unwrap();
            let prod = blank_non_code_after_cfg_test(&text);
            let src_full_mod = src.module_path();
            let src_rel_mod = &src_full_mod[1..];
            let src_parent = &src_rel_mod[..src_rel_mod.len().saturating_sub(1)];

            for dst in &decls {
                if src_su.decl_file == dst.decl_file {
                    continue;
                }
                let Some(dst_leaf) = dst.rel_mod.last() else { continue };
                let dst_parent = &dst.rel_mod[..dst.rel_mod.len().saturating_sub(1)];
                let dst_joined = dst.rel_mod.join("::");
                let mut references = false;

                if src.prefix == dst.prefix {
                    if contains_path_token(&prod, &format!("crate::{dst_joined}")) {
                        references = true;
                    } else if dst_parent.is_empty() {
                        if contains_grouped_import(&prod, "crate", dst_leaf) {
                            references = true;
                        }
                    } else if contains_grouped_import(&prod, &format!("crate::{}", dst_parent.join("::")), dst_leaf) {
                        references = true;
                    }
                    if !references && src_parent.starts_with(dst_parent) {
                        let ups = 1 + (src_parent.len() - dst_parent.len());
                        let supers = vec!["super"; ups].join("::");
                        if contains_path_token(&prod, &format!("{supers}::{dst_leaf}"))
                            || contains_grouped_import(&prod, &supers, dst_leaf)
                            || (ups == 1 && contains_path_token(&prod, &format!("{dst_leaf}::")))
                        {
                            references = true;
                        }
                    }
                } else {
                    let crate_ident = format!("eu4_harmony_core_{}", dst.prefix.replace('-', "_"));
                    if contains_path_token(&prod, &format!("{crate_ident}::{dst_joined}")) {
                        references = true;
                    } else if dst_parent.is_empty() {
                        if contains_grouped_import(&prod, &crate_ident, dst_leaf) {
                            references = true;
                        }
                    } else if contains_grouped_import(&prod, &format!("{crate_ident}::{}", dst_parent.join("::")), dst_leaf) {
                        references = true;
                    }
                }

                if references && !ALLOWED_PURE_RUST_EDGES.contains(&(src_rel.as_str(), dst_leaf.as_str())) {
                    violations.push(format!("{src_rel} ({}) references speed-up module `{dst_leaf}` ({})", src_su.name, dst.name));
                }
            }
        }
    }
    assert!(violations.is_empty(), "cross-speed-up module references:\n{violations:#?}");
}
