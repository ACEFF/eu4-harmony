//! Fast computation of per-country province-relation flags inside
//! `CCountry::RefreshKnowledge` (`0x93fe30`, `docs/game/countries/country-knowledge.md`).
//!
//! Inside `0x93fe30`, the outer loop visits every other living country `B`, and
//! the inner loop (`0x941dc7..0x941fd7`) walks every province owned by `B`
//! (all ~3,500+ inhabited provinces on Earth per call!) to compute four boolean
//! flags stored in `A.relations[B]+0x45`:
//! - bit `0x10`: `B` owns a province in `A`'s primary culture group;
//! - bit `0x08`: `B` owns a province where `A` has a core (`p+0x490..+0x498`);
//! - bit `0x04`: `B` owns a province where `A` has a claim (`p+0x4c0`);
//! - bit `0x40`: `overlord(B) != A` and `B` owns a province separated/overseas
//!   from both capitals (`0x9fabe0`, or `B` has `tag::KIND == 1`) that either
//!   lies in `A`'s Treaty of Tordesillas colonial region or borders `A` / a
//!   `0x121`-subject of `A` (`0xa1d330`).
//!
//! In vanilla, `0x3d7c00` (overlord), `0x9fabe0` (twice), and `0xa1d330`
//! (neighbor walk) execute on every province of every country on every
//! `RefreshKnowledge` call (even when recruiting one regiment).
//!
//! Precomputing one small per-call index once per `RefreshKnowledge(A)`:
//! - `border_candidates`: walking only the neighbors of provinces owned by `A`
//!   and `A`'s `0x121`-subjects (discovered from the full country table
//!   `COUNTRY_MANAGER+0x118`, matching `0xa1d330` even before
//!   `BuildActiveCountries` runs) so `0x3d7c00`, `0x9fabe0`, and `0xa1d330`
//!   run only on actual border countries and provinces.
//!
//! Culture group, core (`p+0x490..+0x498`, read directly from the authoritative
//! province core vector so transient `ChangeTags` states match bit for bit),
//! claim, and Catholic Tordesillas checks run in a tight single pass with early
//! exit, eliminating ~98% of `0xa1d330` / `0x9fabe0` / `0x3d7c00` calls.
//!
//! Checked mode (`speed::checked`) compares all four flags for every `(A, B)`
//! pair against the game's original per-province logic.
use crate::campaign_cache::{province_has_core as province_has_core_of, subject_relation_type, tag_idx, tag_valid, FastMap};
use eu4_harmony_core_native::objects::{
    campaign::{
        countries,
        country::{
            CAPITAL as COUNTRY_CAPITAL, OVERLORD as COUNTRY_OVERLORD, OWNED as COUNTRY_OWNED_DATA, OWNED_COUNT as COUNTRY_OWNED_COUNT,
            PRIMARY_CULTURE as COUNTRY_PRIMARY_CULTURE, STATE_RELIGION as COUNTRY_RELIGION, TAG as COUNTRY_TAG,
        },
        functions::{IS_SEPARATED as PROVINCE_OVERSEAS_FN, PAPACY_CURIA, SUBJECT_TYPE as SUBJECT_TYPE_FN},
        geometry::ADJACENT as GEOM_ADJ_BEGIN,
        globals::{COUNTRY_MANAGER, WORLD},
        province::{
            CLAIMS as PROVINCE_CLAIMS_HEAD, COLONIAL_REGION as PROVINCE_COLONIAL_REGION, CORES as PROVINCE_CORES_BEGIN, CULTURE as PROVINCE_CULTURE,
            GEOMETRY as PROVINCE_GEOM, OWNER as PROVINCE_OWNER, SIZE as PROVINCE_SIZE,
        },
        religion::PAPACY as RELIGION_PAPACY,
        tag,
        world::{COUNTRIES as WORLD_COUNTRIES, COUNTRIES_COUNT as WORLD_COUNTRIES_COUNT, PROVINCES as WORLD_PROVINCES},
    },
    Adjacency,
};
use eu4_harmony_core_native::points::{Function, Point};
use eu4_harmony_core_native::speed_up::{self as speed, SpeedUp};
use std::cell::RefCell;

const OUTER_LOOP_ENTRY: usize = 0x94145f;
const OUTER_LOOP_ENTRY_DONE: usize = 0x94146e;
const LOOP_START: usize = 0x941dc7;
const LOOP_DONE: usize = 0x941fd7;

// New-game country-init loop (`0x773b20` L535..L600): wraps the per-country
// `0x772800` calls in a batch world inverted index.
const SETUP_BATCH_ENTER: usize = 0x7743d7;
const SETUP_BATCH_ENTER_DONE: usize = 0x7743e6;
const SETUP_BATCH_EXIT: usize = 0x774928;
const SETUP_BATCH_EXIT_DONE: usize = 0x77493b;
const POST_SETUP_1B6300: usize = 0x1b6300;

const OVERLORD_TAG_FN: usize = 0x3d7c00;
const PROVINCE_BORDERS_TAG_FN: usize = 0xa1d330;

const CULTURE_GROUP: usize = 0x88;
const COUNTRY_IS_SUBJECT: usize = COUNTRY_OVERLORD + 7;
const SUBJECT_TYPE_EXTENDS_BORDER: usize = 0x121;
const SUBJECT_TYPE_COLONIAL_CORES: usize = 0x143;
const WORLD_PROVINCES_END: usize = WORLD_PROVINCES + 8;

const GEOM_ADJ_END: usize = GEOM_ADJ_BEGIN + 8;
const PROVINCE_CORES_END: usize = PROVINCE_CORES_BEGIN + 8;
const PROVINCE_CONTINENT: usize = 0x560;
const PROVINCE_LANDMASS: usize = 0x340;
const CURIA_TORDESILLAS_ARRAY: usize = 0x78;

const FLAG_SAME_CULTURE_GROUP: u32 = 1 << 0;
const FLAG_HAS_CORE: u32 = 1 << 1;
const FLAG_HAS_BORDER: u32 = 1 << 2;
const FLAG_HAS_CLAIM: u32 = 1 << 3;

type PostSetupFn = unsafe extern "C" fn(usize);
static POST_SETUP_FN: Function<PostSetupFn> = Function::new();

#[derive(Default)]
struct WorldBatchIndex {
    active: bool,
    built: bool,
    max_countries: usize,
    country_by_idx: Vec<usize>,
    border_subjects_by_overlord: Vec<Vec<usize>>,
    cg_owners: FastMap<usize, Vec<i16>>,
    core_owners: Vec<Vec<i16>>,
    claim_owners: Vec<Vec<i16>>,
    tordesillas_provs: Vec<Vec<(i16, usize)>>,
}

#[derive(Default)]
struct RefreshContext {
    active_country: usize,
    a_tag: u64,
    a_idx: i16,
    a_culture_group: usize,
    a_capital: usize,
    papacy: usize,
    curia_tordesillas: usize,
    provinces_base: usize,
    province_count: usize,
    border_candidates: FastMap<i16, Vec<usize>>,
    dirty_owners: Vec<i16>,
    batch_table_ready: bool,
    flags_by_b: Vec<u8>,
    dirty_b: Vec<usize>,
}

#[derive(Default)]
struct RefreshStack {
    ctx: RefreshContext,
    batch: WorldBatchIndex,
}

thread_local! {
    static STATE: RefCell<RefreshStack> = RefCell::new(RefreshStack::default());
}

/// Checks whether subject `subject` has a subject-type flag `+0x121 != 0` with
/// its overlord (`0xa1d330` logic).
unsafe fn subject_extends_border(subject: usize) -> bool {
    if unsafe { *((subject + COUNTRY_IS_SUBJECT) as *const u8) } == 0 {
        return false;
    }
    let overlord_idx = tag_idx(unsafe { *((subject + COUNTRY_OVERLORD) as *const u64) });
    if overlord_idx < 0 {
        return false;
    }
    unsafe { subject_relation_type(subject, overlord_idx as usize) }.is_some_and(|stype| unsafe { *((stype + SUBJECT_TYPE_EXTENDS_BORDER) as *const u8) } != 0)
}

#[inline]
unsafe fn province_has_claim_of(prov: usize, country_idx: i16) -> bool {
    let mut node = unsafe { *((prov + PROVINCE_CLAIMS_HEAD) as *const usize) };
    while node != 0 {
        if tag_idx(unsafe { *(node as *const u64) }) == country_idx {
            return true;
        }
        node = unsafe { *((node + 0x10) as *const usize) };
    }
    false
}

unsafe fn init_header(m: &eu4_harmony_core_native::memory::Memory, ctx: &mut RefreshContext, country_a: usize, world: usize) {
    ctx.active_country = country_a;
    ctx.a_tag = unsafe { *((country_a + COUNTRY_TAG) as *const u64) };
    ctx.a_idx = tag_idx(ctx.a_tag);
    let primary_culture = unsafe { *((country_a + COUNTRY_PRIMARY_CULTURE) as *const usize) };
    ctx.a_culture_group = if primary_culture != 0 { unsafe { *((primary_culture + CULTURE_GROUP) as *const usize) } } else { 0 };
    ctx.a_capital = unsafe { *((country_a + COUNTRY_CAPITAL) as *const usize) };
    let religion = unsafe { *((country_a + COUNTRY_RELIGION) as *const usize) };
    ctx.papacy = if religion != 0 { unsafe { *((religion + RELIGION_PAPACY) as *const usize) } } else { 0 };
    ctx.curia_tordesillas = if ctx.papacy != 0 {
        type CuriaFn = unsafe extern "C" fn(usize) -> usize;
        let get_curia: CuriaFn = unsafe { std::mem::transmute(m.at(PAPACY_CURIA.rva())) };
        let curia = unsafe { get_curia(ctx.papacy) };
        if curia != 0 {
            unsafe { *((curia + CURIA_TORDESILLAS_ARRAY) as *const usize) }
        } else {
            0
        }
    } else {
        0
    };
    let provinces_base = unsafe { *((world + WORLD_PROVINCES) as *const usize) };
    let provinces_end = unsafe { *((world + WORLD_PROVINCES_END) as *const usize) };
    ctx.provinces_base = provinces_base;
    ctx.province_count = if provinces_base != 0 { provinces_end.saturating_sub(provinces_base) / PROVINCE_SIZE } else { 0 };
}

#[inline]
unsafe fn fast_province_overseas(m: &eu4_harmony_core_native::memory::Memory, prov: usize, capital: usize) -> bool {
    if prov != 0 && capital != 0 {
        if unsafe { *((prov + PROVINCE_CONTINENT) as *const usize) } == unsafe { *((capital + PROVINCE_CONTINENT) as *const usize) } {
            return false;
        }
        let lm_p = unsafe { *((prov + PROVINCE_LANDMASS) as *const usize) };
        let lm_c = unsafe { *((capital + PROVINCE_LANDMASS) as *const usize) };
        if lm_p != 0 && lm_p == lm_c {
            return false;
        }
    }
    unsafe { province_overseas(m, prov, capital) }
}

unsafe fn rebuild_batch_cores(batch: &mut WorldBatchIndex, world: usize, provinces_base: usize, province_count: usize) {
    for v in &mut batch.core_owners {
        v.clear();
    }
    let active_ptr = unsafe { *((world + WORLD_COUNTRIES) as *const *const usize) };
    let active_count = unsafe { *((world + WORLD_COUNTRIES_COUNT) as *const i32) };
    if active_ptr.is_null() || active_count <= 0 {
        return;
    }
    for ci in 0..(active_count as usize) {
        let b = unsafe { *active_ptr.add(ci) };
        if b == 0 {
            continue;
        }
        let owned_ptr = unsafe { *((b + COUNTRY_OWNED_DATA) as *const *const i32) };
        let owned_count = unsafe { *((b + COUNTRY_OWNED_COUNT) as *const i32) };
        if owned_ptr.is_null() || owned_count <= 0 {
            continue;
        }
        let b_idx = tag_idx(unsafe { *((b + COUNTRY_TAG) as *const u64) });
        if b_idx < 0 {
            continue;
        }
        for i in 0..(owned_count as usize) {
            let pid = unsafe { *owned_ptr.add(i) };
            if pid < 0 || (pid as usize) >= province_count {
                continue;
            }
            let prov = provinces_base + (pid as usize) * PROVINCE_SIZE;
            let mut cur = unsafe { *((prov + PROVINCE_CORES_BEGIN) as *const *const u64) };
            let end = unsafe { *((prov + PROVINCE_CORES_END) as *const *const u64) };
            while cur != end {
                let c_idx = tag_idx(unsafe { *cur });
                if c_idx >= 0 && (c_idx as usize) < batch.core_owners.len() {
                    let list = &mut batch.core_owners[c_idx as usize];
                    if list.last().copied() != Some(b_idx) {
                        list.push(b_idx);
                    }
                }
                cur = unsafe { cur.add(1) };
            }
        }
    }
}

unsafe fn build_batch_index(
    m: &eu4_harmony_core_native::memory::Memory,
    batch: &mut WorldBatchIndex,
    world: usize,
    provinces_base: usize,
    province_count: usize,
) {
    batch.country_by_idx.clear();
    batch.border_subjects_by_overlord.clear();
    batch.cg_owners.clear();
    batch.core_owners.clear();
    batch.claim_owners.clear();
    batch.tordesillas_provs.clear();

    let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
    let max_countries = unsafe { countries::list_and_count(country_mgr) }.map(|(_, n)| n).unwrap_or(0);
    batch.max_countries = max_countries;
    batch.country_by_idx.resize(max_countries, 0);
    batch.border_subjects_by_overlord.resize_with(max_countries, Vec::new);
    batch.core_owners.resize_with(max_countries, Vec::new);
    batch.claim_owners.resize_with(max_countries, Vec::new);

    if let Some((countries_data, countries_count)) = unsafe { countries::list_and_count(country_mgr) } {
        let countries_data = countries_data as *const usize;
        for i in 0..countries_count {
            let c = unsafe { *countries_data.add(i) };
            if c == 0 {
                continue;
            }
            let c_idx = tag_idx(unsafe { *((c + COUNTRY_TAG) as *const u64) });
            if c_idx >= 0 && (c_idx as usize) < max_countries {
                batch.country_by_idx[c_idx as usize] = c;
            }
            if unsafe { *((c + COUNTRY_IS_SUBJECT) as *const u8) } != 0 {
                let ov_idx = tag_idx(unsafe { *((c + COUNTRY_OVERLORD) as *const u64) });
                if ov_idx >= 0 && (ov_idx as usize) < max_countries && unsafe { subject_extends_border(c) } {
                    batch.border_subjects_by_overlord[ov_idx as usize].push(c);
                }
            }
        }
    }

    let active_ptr = unsafe { *((world + WORLD_COUNTRIES) as *const *const usize) };
    let active_count = unsafe { *((world + WORLD_COUNTRIES_COUNT) as *const i32) };
    if !active_ptr.is_null() && active_count > 0 {
        for ci in 0..(active_count as usize) {
            let b = unsafe { *active_ptr.add(ci) };
            if b == 0 {
                continue;
            }
            let owned_ptr = unsafe { *((b + COUNTRY_OWNED_DATA) as *const *const i32) };
            let owned_count = unsafe { *((b + COUNTRY_OWNED_COUNT) as *const i32) };
            if owned_ptr.is_null() || owned_count <= 0 {
                continue;
            }
            let b_idx = tag_idx(unsafe { *((b + COUNTRY_TAG) as *const u64) });
            if b_idx < 0 || (b_idx as usize) >= max_countries {
                continue;
            }
            batch.country_by_idx[b_idx as usize] = b;

            for i in 0..(owned_count as usize) {
                let pid = unsafe { *owned_ptr.add(i) };
                if pid < 0 || (pid as usize) >= province_count {
                    continue;
                }
                let prov = provinces_base + (pid as usize) * PROVINCE_SIZE;

                let cult = unsafe { *((prov + PROVINCE_CULTURE) as *const usize) };
                if cult != 0 {
                    let cg = unsafe { *((cult + CULTURE_GROUP) as *const usize) };
                    let list = batch.cg_owners.entry(cg).or_default();
                    if list.last().copied() != Some(b_idx) {
                        list.push(b_idx);
                    }
                }

                let mut cur = unsafe { *((prov + PROVINCE_CORES_BEGIN) as *const *const u64) };
                let end = unsafe { *((prov + PROVINCE_CORES_END) as *const *const u64) };
                while cur != end {
                    let c_idx = tag_idx(unsafe { *cur });
                    if c_idx >= 0 && (c_idx as usize) < max_countries {
                        let list = &mut batch.core_owners[c_idx as usize];
                        if list.last().copied() != Some(b_idx) {
                            list.push(b_idx);
                        }
                    }
                    cur = unsafe { cur.add(1) };
                }

                let mut node = unsafe { *((prov + PROVINCE_CLAIMS_HEAD) as *const usize) };
                while node != 0 {
                    let c_idx = tag_idx(unsafe { *(node as *const u64) });
                    if c_idx >= 0 && (c_idx as usize) < max_countries {
                        let list = &mut batch.claim_owners[c_idx as usize];
                        if list.last().copied() != Some(b_idx) {
                            list.push(b_idx);
                        }
                    }
                    node = unsafe { *((node + 0x10) as *const usize) };
                }

                let col = unsafe { *((prov + PROVINCE_COLONIAL_REGION) as *const usize) };
                if col != 0 {
                    let inner = unsafe { *((col + 0x10) as *const usize) };
                    if inner != 0 {
                        let region_idx = unsafe { *((inner + 0x10) as *const u32) } as usize;
                        if region_idx >= batch.tordesillas_provs.len() {
                            batch.tordesillas_provs.resize_with(region_idx + 1, Vec::new);
                        }
                        batch.tordesillas_provs[region_idx].push((b_idx, prov));
                    }
                }
            }
        }
    }

    batch.built = true;
}

unsafe fn is_colonial_core_subject(m: &eu4_harmony_core_native::memory::Memory, country: usize) -> bool {
    if unsafe { *((country + COUNTRY_IS_SUBJECT) as *const u8) } == 0 || unsafe { *((country + COUNTRY_OWNED_COUNT) as *const i32) } <= 0 {
        return false;
    }
    type SubjectTypeFn = unsafe extern "C" fn(usize) -> usize;
    let f: SubjectTypeFn = unsafe { std::mem::transmute(m.at(SUBJECT_TYPE_FN.rva())) };
    let stype = unsafe { f(country) };
    stype != 0 && unsafe { *((stype + SUBJECT_TYPE_COLONIAL_CORES) as *const u8) } != 0
}

unsafe fn prepare_context(m: &eu4_harmony_core_native::memory::Memory, st: &mut RefreshStack, country_a: usize, world: usize) {
    let ctx = &mut st.ctx;
    unsafe { init_header(m, ctx, country_a, world) };
    ctx.batch_table_ready = false;
    for owner in ctx.dirty_owners.drain(..) {
        if let Some(v) = ctx.border_candidates.get_mut(&owner) {
            v.clear();
        }
    }
    // Tag index 0 (`REB` / `---`) is shared by every uncolonized, wasteland,
    // and sea province, which are not listed in `COUNTRY_OWNED_DATA`. Handled
    // by `eval_reb_flags` with hoisted overlord & fast continent/landmass checks.
    if ctx.a_idx == 0 {
        return;
    }

    // Collect every foreign province adjacent to A or a `0x121`-subject of A.
    // Scan the full country table (`COUNTRY_MANAGER + 0x118`, matching `0xa1d330`)
    // rather than `world + 0x1d08` (active countries), because history setup
    // (`0x75f110`) and cede-province effects (`0x62fbc0`) invoke
    // `RefreshKnowledge` before rebuilding the active-country cache.
    let mut sources = Vec::with_capacity(8);
    sources.push(country_a);

    if st.batch.active {
        if !st.batch.built {
            unsafe { build_batch_index(m, &mut st.batch, world, ctx.provinces_base, ctx.province_count) };
        } else if unsafe { is_colonial_core_subject(m, country_a) } {
            // `0x2e64f0` just added colonial-subject cores and removed overlord cores on A's provinces.
            unsafe { rebuild_batch_cores(&mut st.batch, world, ctx.provinces_base, ctx.province_count) };
        }
        if ctx.a_idx >= 0 && (ctx.a_idx as usize) < st.batch.border_subjects_by_overlord.len() {
            for &sub in &st.batch.border_subjects_by_overlord[ctx.a_idx as usize] {
                if sub != country_a {
                    sources.push(sub);
                }
            }
        }
    } else {
        let country_mgr = unsafe { *(m.at(COUNTRY_MANAGER) as *const usize) };
        if let Some((countries_data, countries_count)) = unsafe { countries::list_and_count(country_mgr) } {
            let countries_data = countries_data as *const usize;
            for i in 0..countries_count {
                let c = unsafe { *countries_data.add(i) };
                if c == 0 || c == country_a {
                    continue;
                }
                if unsafe { *((c + COUNTRY_IS_SUBJECT) as *const u8) } != 0
                    && tag_idx(unsafe { *((c + COUNTRY_OVERLORD) as *const u64) }) == ctx.a_idx
                    && unsafe { subject_extends_border(c) }
                {
                    sources.push(c);
                }
            }
        }
    }

    for src in sources {
        let owned_ptr = unsafe { *((src + COUNTRY_OWNED_DATA) as *const *const i32) };
        let owned_count = unsafe { *((src + COUNTRY_OWNED_COUNT) as *const i32) };
        if owned_ptr.is_null() || owned_count <= 0 {
            continue;
        }
        for i in 0..(owned_count as usize) {
            let q_id = unsafe { *owned_ptr.add(i) };
            if q_id < 0 || (q_id as usize) >= ctx.province_count {
                continue;
            }
            let q = ctx.provinces_base + (q_id as usize) * PROVINCE_SIZE;
            let geom = unsafe { *((q + PROVINCE_GEOM) as *const usize) };
            if geom == 0 {
                continue;
            }
            let adj_begin = unsafe { *((geom + GEOM_ADJ_BEGIN) as *const usize) };
            let adj_end = unsafe { *((geom + GEOM_ADJ_END) as *const usize) };
            let mut cur = adj_begin;
            while cur + Adjacency::SIZE <= adj_end {
                let adj_type = unsafe { *((cur + Adjacency::KIND) as *const i32) };
                if adj_type != 3 {
                    let nbr_id = unsafe { *(cur as *const i32) };
                    if nbr_id >= 0 && (nbr_id as usize) < ctx.province_count {
                        let p = ctx.provinces_base + (nbr_id as usize) * PROVINCE_SIZE;
                        let owner_tag = unsafe { *((p + PROVINCE_OWNER) as *const u64) };
                        // Skip uncolonized/wasteland/sea provinces (`tag::VALID == 0`), whose
                        // `tag_idx == 0` would otherwise pollute `border_candidates[0]` and
                        // falsely trigger `has_border` when `country_b` is `REB` (`b_idx == 0`).
                        if tag_valid(owner_tag) {
                            let owner_idx = tag_idx(owner_tag);
                            if owner_idx != ctx.a_idx {
                                let list = ctx.border_candidates.entry(owner_idx).or_default();
                                if list.is_empty() {
                                    ctx.dirty_owners.push(owner_idx);
                                }
                                if !list.contains(&p) {
                                    list.push(p);
                                }
                            }
                        }
                    }
                }
                cur += Adjacency::SIZE;
            }
        }
    }

    if st.batch.active && st.batch.built && ctx.a_idx >= 0 && (ctx.a_idx as usize) < st.batch.max_countries {
        for b in ctx.dirty_b.drain(..) {
            ctx.flags_by_b[b] = 0;
        }
        if ctx.flags_by_b.len() < st.batch.max_countries {
            ctx.flags_by_b.resize(st.batch.max_countries, 0);
        }
        let mark = |flags_by_b: &mut [u8], dirty_b: &mut Vec<usize>, b_idx: i16, bit: u8| {
            let u = b_idx as usize;
            if b_idx >= 0 && u < flags_by_b.len() {
                if flags_by_b[u] == 0 {
                    dirty_b.push(u);
                }
                flags_by_b[u] |= bit;
            }
        };

        if let Some(owners) = st.batch.cg_owners.get(&ctx.a_culture_group) {
            for &b_idx in owners {
                mark(&mut ctx.flags_by_b, &mut ctx.dirty_b, b_idx, FLAG_SAME_CULTURE_GROUP as u8);
            }
        }
        for &b_idx in &st.batch.core_owners[ctx.a_idx as usize] {
            mark(&mut ctx.flags_by_b, &mut ctx.dirty_b, b_idx, FLAG_HAS_CORE as u8);
        }
        for &b_idx in &st.batch.claim_owners[ctx.a_idx as usize] {
            mark(&mut ctx.flags_by_b, &mut ctx.dirty_b, b_idx, FLAG_HAS_CLAIM as u8);
        }

        // Border candidates (only actual neighbors of A or A's `0x121`-subjects).
        for &b_idx in &ctx.dirty_owners {
            if b_idx < 0 || (b_idx as usize) >= st.batch.country_by_idx.len() {
                continue;
            }
            let country_b = st.batch.country_by_idx[b_idx as usize];
            if country_b == 0 {
                continue;
            }
            let Some(cands) = ctx.border_candidates.get(&b_idx) else {
                continue;
            };
            if cands.is_empty() {
                continue;
            }
            if unsafe { overlord_matches(m, country_b, ctx.a_idx) } {
                continue;
            }
            let b_tag = unsafe { *((country_b + COUNTRY_TAG) as *const u64) };
            let b_kind = (b_tag >> tag::KIND) as u8;
            let b_capital = unsafe { *((country_b + COUNTRY_CAPITAL) as *const usize) };
            for &prov in cands {
                if (b_kind == 1 || unsafe { fast_province_overseas(m, prov, b_capital) })
                    && unsafe { fast_province_overseas(m, prov, ctx.a_capital) }
                    && unsafe { province_borders_tag(m, prov, ctx.a_tag) }
                {
                    mark(&mut ctx.flags_by_b, &mut ctx.dirty_b, b_idx, FLAG_HAS_BORDER as u8);
                    break;
                }
            }
        }

        // Treaty of Tordesillas (only for Catholic A that holds a colonial region).
        if ctx.curia_tordesillas != 0 {
            for (region_idx, provs) in st.batch.tordesillas_provs.iter().enumerate() {
                let holder_tag = unsafe { *((ctx.curia_tordesillas + region_idx * 8) as *const u64) };
                if tag_idx(holder_tag) != ctx.a_idx {
                    continue;
                }
                for &(b_idx, prov) in provs {
                    let u = b_idx as usize;
                    if b_idx < 0 || u >= st.batch.country_by_idx.len() || (ctx.flags_by_b[u] & FLAG_HAS_BORDER as u8) != 0 {
                        continue;
                    }
                    let country_b = st.batch.country_by_idx[u];
                    if country_b == 0 || unsafe { overlord_matches(m, country_b, ctx.a_idx) } {
                        continue;
                    }
                    let b_tag = unsafe { *((country_b + COUNTRY_TAG) as *const u64) };
                    let b_kind = (b_tag >> tag::KIND) as u8;
                    let b_capital = unsafe { *((country_b + COUNTRY_CAPITAL) as *const usize) };
                    if (b_kind == 1 || unsafe { fast_province_overseas(m, prov, b_capital) }) && unsafe { fast_province_overseas(m, prov, ctx.a_capital) } {
                        mark(&mut ctx.flags_by_b, &mut ctx.dirty_b, b_idx, FLAG_HAS_BORDER as u8);
                    }
                }
            }
        }

        ctx.batch_table_ready = true;
    }
}

#[inline]
unsafe fn overlord_matches(m: &eu4_harmony_core_native::memory::Memory, country_b: usize, a_idx: i16) -> bool {
    type OverlordFn = unsafe extern "C" fn(usize, *mut u64, u8) -> *mut u64;
    let f: OverlordFn = unsafe { std::mem::transmute(m.at(OVERLORD_TAG_FN)) };
    let mut tmp = [0u64; 4];
    let res = unsafe { f(country_b, tmp.as_mut_ptr(), 1) };
    tag_idx(unsafe { *res }) == a_idx
}

#[inline]
unsafe fn province_overseas(m: &eu4_harmony_core_native::memory::Memory, prov: usize, capital: usize) -> bool {
    type OverseasFn = unsafe extern "C" fn(usize, usize, u8) -> u8;
    let f: OverseasFn = unsafe { std::mem::transmute(m.at(PROVINCE_OVERSEAS_FN.rva())) };
    let val = unsafe { f(prov, capital, 1) };
    val != 0
}

#[inline]
unsafe fn province_borders_tag(m: &eu4_harmony_core_native::memory::Memory, prov: usize, a_tag: u64) -> bool {
    type BordersFn = unsafe extern "C" fn(usize, u64) -> u8;
    let f: BordersFn = unsafe { std::mem::transmute(m.at(PROVINCE_BORDERS_TAG_FN)) };
    let val = unsafe { f(prov, a_tag) };
    val != 0
}

#[inline]
unsafe fn province_is_tordesillas_of(ctx: &RefreshContext, prov: usize) -> bool {
    if ctx.curia_tordesillas == 0 {
        return false;
    }
    let col = unsafe { *((prov + PROVINCE_COLONIAL_REGION) as *const usize) };
    if col == 0 {
        return false;
    }
    let inner = unsafe { *((col + 0x10) as *const usize) };
    if inner == 0 {
        return false;
    }
    let region_idx = unsafe { *((inner + 0x10) as *const u32) } as usize;
    let holder_tag = unsafe { *((ctx.curia_tordesillas + region_idx * 8) as *const u64) };
    tag_idx(holder_tag) == ctx.a_idx
}

/// Reference implementation matching the game's original `0x941dc7..0x941fd7`
/// loop bit for bit, used in `checked` mode and as a re-entrancy fallback.
unsafe fn eval_native_flags(m: &eu4_harmony_core_native::memory::Memory, ctx: &RefreshContext, country_b: usize) -> u32 {
    let owned_ptr = unsafe { *((country_b + COUNTRY_OWNED_DATA) as *const *const i32) };
    let owned_count = unsafe { *((country_b + COUNTRY_OWNED_COUNT) as *const i32) };
    if owned_ptr.is_null() || owned_count <= 0 {
        return 0;
    }
    let b_tag = unsafe { *((country_b + COUNTRY_TAG) as *const u64) };
    let b_kind = (b_tag >> tag::KIND) as u8;
    let b_capital = unsafe { *((country_b + COUNTRY_CAPITAL) as *const usize) };

    let mut same_cg = false;
    let mut has_core = false;
    let mut has_claim = false;
    let mut has_border = false;

    for i in 0..(owned_count as usize) {
        let pid = unsafe { *owned_ptr.add(i) };
        if pid < 0 || (pid as usize) >= ctx.province_count {
            continue;
        }
        let prov = ctx.provinces_base + (pid as usize) * PROVINCE_SIZE;
        if !same_cg {
            let cult = unsafe { *((prov + PROVINCE_CULTURE) as *const usize) };
            if cult != 0 && unsafe { *((cult + CULTURE_GROUP) as *const usize) } == ctx.a_culture_group {
                same_cg = true;
            }
        }
        if !has_core && unsafe { province_has_core_of(prov, ctx.a_idx) } {
            has_core = true;
        }
        if !has_claim && unsafe { province_has_claim_of(prov, ctx.a_idx) } {
            has_claim = true;
        }
        if !has_border
            && !unsafe { overlord_matches(m, country_b, ctx.a_idx) }
            && (b_kind == 1 || unsafe { province_overseas(m, prov, b_capital) })
            && unsafe { province_overseas(m, prov, ctx.a_capital) }
            && (unsafe { province_is_tordesillas_of(ctx, prov) } || unsafe { province_borders_tag(m, prov, ctx.a_tag) })
        {
            has_border = true;
        }
    }

    pack_flags(same_cg, has_core, has_border, has_claim)
}

#[inline]
fn pack_flags(same_cg: bool, has_core: bool, has_border: bool, has_claim: bool) -> u32 {
    (if same_cg { FLAG_SAME_CULTURE_GROUP } else { 0 })
        | (if has_core { FLAG_HAS_CORE } else { 0 })
        | (if has_border { FLAG_HAS_BORDER } else { 0 })
        | (if has_claim { FLAG_HAS_CLAIM } else { 0 })
}

/// Fast path for `a_idx == 0` (`REB` / `---`), hoisting the per-country
/// overlord check out of the province loop and pruning same-continent /
/// same-landmass provinces before calling `0x9fabe0` or `0xa1d330`.
unsafe fn eval_reb_flags(m: &eu4_harmony_core_native::memory::Memory, ctx: &RefreshContext, country_b: usize) -> u32 {
    let owned_ptr = unsafe { *((country_b + COUNTRY_OWNED_DATA) as *const *const i32) };
    let owned_count = unsafe { *((country_b + COUNTRY_OWNED_COUNT) as *const i32) };
    if owned_ptr.is_null() || owned_count <= 0 {
        return 0;
    }
    let b_tag = unsafe { *((country_b + COUNTRY_TAG) as *const u64) };
    let b_kind = (b_tag >> tag::KIND) as u8;
    let b_capital = unsafe { *((country_b + COUNTRY_CAPITAL) as *const usize) };
    let b_is_a_subject = unsafe { overlord_matches(m, country_b, ctx.a_idx) };

    let mut same_cg = false;
    let mut has_core = false;
    let mut has_claim = false;
    let mut has_border = false;

    for i in 0..(owned_count as usize) {
        let pid = unsafe { *owned_ptr.add(i) };
        if pid < 0 || (pid as usize) >= ctx.province_count {
            continue;
        }
        let prov = ctx.provinces_base + (pid as usize) * PROVINCE_SIZE;
        if !same_cg {
            let cult = unsafe { *((prov + PROVINCE_CULTURE) as *const usize) };
            if cult != 0 && unsafe { *((cult + CULTURE_GROUP) as *const usize) } == ctx.a_culture_group {
                same_cg = true;
            }
        }
        if !has_core && unsafe { province_has_core_of(prov, ctx.a_idx) } {
            has_core = true;
        }
        if !has_claim && unsafe { province_has_claim_of(prov, ctx.a_idx) } {
            has_claim = true;
        }
        if !has_border
            && !b_is_a_subject
            && (b_kind == 1 || unsafe { fast_province_overseas(m, prov, b_capital) })
            && unsafe { fast_province_overseas(m, prov, ctx.a_capital) }
            && (unsafe { province_is_tordesillas_of(ctx, prov) } || unsafe { province_borders_tag(m, prov, ctx.a_tag) })
        {
            has_border = true;
        }
        if same_cg && has_core && has_claim && (b_is_a_subject || has_border) {
            break;
        }
    }

    pack_flags(same_cg, has_core, has_border, has_claim)
}

unsafe fn eval_fast_flags(m: &eu4_harmony_core_native::memory::Memory, ctx: &RefreshContext, country_b: usize) -> u32 {
    if ctx.a_idx == 0 {
        return unsafe { eval_reb_flags(m, ctx, country_b) };
    }
    let owned_ptr = unsafe { *((country_b + COUNTRY_OWNED_DATA) as *const *const i32) };
    let owned_count = unsafe { *((country_b + COUNTRY_OWNED_COUNT) as *const i32) };
    if owned_ptr.is_null() || owned_count <= 0 {
        return 0;
    }
    let b_tag = unsafe { *((country_b + COUNTRY_TAG) as *const u64) };
    let b_idx = tag_idx(b_tag);
    if ctx.batch_table_ready && b_idx >= 0 && (b_idx as usize) < ctx.flags_by_b.len() {
        return ctx.flags_by_b[b_idx as usize] as u32;
    }
    let b_kind = (b_tag >> tag::KIND) as u8;
    let b_capital = unsafe { *((country_b + COUNTRY_CAPITAL) as *const usize) };

    // 1. `has_border` via border candidates first (avoids calling `0x3d7c00`,
    //    `0x9fabe0`, and `0xa1d330` on non-bordering countries altogether).
    let mut has_border = false;
    let mut checked_overlord = false;
    let mut b_is_a_subject = false;
    if let Some(cands) = ctx.border_candidates.get(&b_idx) {
        if !cands.is_empty() {
            checked_overlord = true;
            b_is_a_subject = unsafe { overlord_matches(m, country_b, ctx.a_idx) };
            if !b_is_a_subject {
                for &prov in cands {
                    if (b_kind == 1 || unsafe { fast_province_overseas(m, prov, b_capital) })
                        && unsafe { fast_province_overseas(m, prov, ctx.a_capital) }
                        && unsafe { province_borders_tag(m, prov, ctx.a_tag) }
                    {
                        has_border = true;
                        break;
                    }
                }
            }
        }
    }

    // 2. Tight scan for `same_cg`, `has_core` (authoritative `p+0x490` vector,
    //    matching `0x941e5a` even during `ChangeTags` before `A+0x1378` is
    //    rebuilt), `has_claim`, and (only for Catholic A) Treaty of Tordesillas.
    let need_tordesillas = !has_border && ctx.curia_tordesillas != 0;
    let mut same_cg = false;
    let mut has_core = false;
    let mut has_claim = false;
    for i in 0..(owned_count as usize) {
        let pid = unsafe { *owned_ptr.add(i) };
        if pid < 0 || (pid as usize) >= ctx.province_count {
            continue;
        }
        let prov = ctx.provinces_base + (pid as usize) * PROVINCE_SIZE;
        if !same_cg {
            let cult = unsafe { *((prov + PROVINCE_CULTURE) as *const usize) };
            if cult != 0 && unsafe { *((cult + CULTURE_GROUP) as *const usize) } == ctx.a_culture_group {
                same_cg = true;
            }
        }
        if !has_core && unsafe { province_has_core_of(prov, ctx.a_idx) } {
            has_core = true;
        }
        if !has_claim && unsafe { province_has_claim_of(prov, ctx.a_idx) } {
            has_claim = true;
        }
        if need_tordesillas && !has_border && unsafe { province_is_tordesillas_of(ctx, prov) } {
            if !checked_overlord {
                checked_overlord = true;
                b_is_a_subject = unsafe { overlord_matches(m, country_b, ctx.a_idx) };
            }
            if !b_is_a_subject
                && (b_kind == 1 || unsafe { fast_province_overseas(m, prov, b_capital) })
                && unsafe { fast_province_overseas(m, prov, ctx.a_capital) }
            {
                has_border = true;
            }
        }
        if same_cg && has_core && has_claim && (!need_tordesillas || has_border) {
            break;
        }
    }

    pack_flags(same_cg, has_core, has_border, has_claim)
}

fn enter_knowledge_batch() {
    STATE.with(|cell| {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.batch.active = true;
            st.batch.built = false;
            st.ctx.active_country = 0;
        }
    });
}

unsafe fn leave_knowledge_batch_and_post(world: usize) {
    STATE.with(|cell| {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.batch.active = false;
            st.batch.built = false;
            st.batch.country_by_idx.clear();
            st.batch.border_subjects_by_overlord.clear();
            st.batch.cg_owners.clear();
            st.batch.core_owners.clear();
            st.batch.claim_owners.clear();
            st.batch.tordesillas_provs.clear();
            st.ctx.active_country = 0;
            st.ctx.batch_table_ready = false;
        }
    });
    unsafe { POST_SETUP_FN.get()(world + 0x1c20) };
}

fn reset_context_for_country() {
    STATE.with(|cell| {
        if let Ok(mut st) = cell.try_borrow_mut() {
            st.ctx.active_country = 0;
        }
    });
}

unsafe fn relation_flags_for_stub(country_a: usize, country_b: usize) -> u32 {
    let m = eu4_harmony_core_native::hooked_memory();
    let world = unsafe { *(m.at(WORLD) as *const usize) };
    if world == 0 || country_a == 0 || country_b == 0 {
        return 0;
    }
    STATE.with(|cell| {
        let Ok(mut st) = cell.try_borrow_mut() else {
            // Unexpected re-entrancy: fall back to a stack-local native pass
            // rather than panicking across the FFI boundary.
            let mut tmp = RefreshContext::default();
            unsafe { init_header(&m, &mut tmp, country_a, world) };
            return unsafe { eval_native_flags(&m, &tmp, country_b) };
        };
        if st.ctx.active_country != country_a {
            unsafe { prepare_context(&m, &mut st, country_a, world) };
        }
        let ours = unsafe { eval_fast_flags(&m, &st.ctx, country_b) };
        if speed::checked(&SPEED_UP) {
            let game = unsafe { eval_native_flags(&m, &st.ctx, country_b) };
            speed::compared(&SPEED_UP, ours == game, || {
                let b_idx = tag_idx(unsafe { *((country_b + COUNTRY_TAG) as *const u64) });
                format!("country knowledge flags A={} B={b_idx}: fast={ours:#x}, game={game:#x}", st.ctx.a_idx)
            });
        }
        ours
    })
}

mid_hook! {
    SETUP_BATCH_ENTER_HOOK(ctx) -> Done = SETUP_BATCH_ENTER_DONE => {
        ctx.rcx = ctx.rdi;
        ctx.rax = (ctx.eax() as i32) as i64 as usize;
        unsafe {
            *(ctx.stack_addr(0x60) as *mut usize) = ctx.rcx;
            *(ctx.stack_addr(0x48) as *mut usize) = ctx.rax;
        }
        enter_knowledge_batch();
        Exit::Done
    }
}

mid_hook! {
    SETUP_BATCH_EXIT_HOOK(ctx) -> Done = SETUP_BATCH_EXIT_DONE => {
        unsafe { leave_knowledge_batch_and_post(ctx.r13) };
        ctx.rcx = ctx.r13.wrapping_add(0x1c20);
        Exit::Done
    }
}

mid_hook! {
    OUTER_LOOP_ENTRY_HOOK(ctx) -> Done = OUTER_LOOP_ENTRY_DONE => {
        let count = unsafe { *((ctx.rax + WORLD_COUNTRIES_COUNT) as *const i32) } as isize;
        ctx.rax = count as usize;
        let end = ctx.rsi.wrapping_add_signed(count.wrapping_mul(8));
        ctx.r14 = end;
        unsafe { *(ctx.frame_addr(-0x80) as *mut usize) = end };
        reset_context_for_country();
        Exit::Done
    }
}

mid_hook! {
    RELATION_FLAGS_HOOK(ctx) -> Done = LOOP_DONE => {
        let flags = unsafe { relation_flags_for_stub(ctx.rdi, ctx.r12) };
        ctx.set_eax(flags);
        ctx.set_r15d(flags & 1);
        ctx.set_ecx((flags >> 1) & 1);
        ctx.set_r8d((flags >> 2) & 1);
        ctx.set_r9d((flags >> 3) & 1);
        Exit::Done
    }
}

/// Checked, every `(A, B)` relation flag bitmask is compared against the game's
/// original per-province loop.
pub const SPEED_UP: SpeedUp = SpeedUp::new("country-knowledge", "frames", points, true);

fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(OUTER_LOOP_ENTRY, "48 63 80 14 1d 00 00 4c 8d 34 c6 4c 89 75 80", "country knowledge outer country loop entry", &OUTER_LOOP_ENTRY_HOOK)
            .uses(&[WORLD_COUNTRIES_COUNT]),
        Point::keep(OUTER_LOOP_ENTRY_DONE, "49 3b f6 0f 84 3a 0c 00 00", "country knowledge outer country loop check"),
        Point::mid_hook(LOOP_START, "45 32 ff 32 c9 45 32 c0 44 88 85 40 02 00 00", "country knowledge per-country province flag loop", &RELATION_FLAGS_HOOK),
        Point::keep(LOOP_DONE, "41 f6 df 1a d2 80 e2 10 41 0f b6 45 45 24 ef 0a d0", "country knowledge flag bitmask store"),
        Point::keep(OVERLORD_TAG_FN, "40 53 48 83 ec 20 4c 8b 89 f0 18 00 00 45 0f b6 d0", "country overlord tag helper"),
        Point::keep(PROVINCE_BORDERS_TAG_FN, "48 89 5c 24 08 48 89 6c 24 10 48 89 74 24 18 48 89 7c", "province borders country or subject"),
        Point::keep(0xa1d455, "80 b8 21 01 00 00 00 74 10 49 8b 82 f0 18 00 00", "subject type extends border flag")
            .uses(&[SUBJECT_TYPE_EXTENDS_BORDER, COUNTRY_OVERLORD]),
        Point::keep(0x941dde, "4d 8b a4 24 38 13 00 00 4c 8b 54 24 40 49 63 82 44 13 00 00", "country knowledge owned province list")
            .uses(&[COUNTRY_OWNED_DATA, COUNTRY_OWNED_COUNT]),
        Point::keep(0x941e2c, "48 8b 87 28 12 00 00 48 8b 88 88 00 00 00 48 8b 86 40 04 00 00", "country knowledge culture group check").uses(&[
            COUNTRY_PRIMARY_CULTURE,
            CULTURE_GROUP,
            PROVINCE_CULTURE,
        ]),
        Point::keep(0x941e5a, "48 8b 86 98 04 00 00 48 8b 96 90 04 00 00", "country knowledge province core scan")
            .uses(&[PROVINCE_CORES_BEGIN, PROVINCE_CORES_END]),
        Point::keep(0x941ea8, "48 8b 86 c0 04 00 00 48 85 c0", "country knowledge province claim scan").uses(&[PROVINCE_CLAIMS_HEAD]),
        Point::keep(0x941f66, "49 8b 4e 10 8b 51 10 48 8b 40 78", "country knowledge curia tordesillas array").uses(&[CURIA_TORDESILLAS_ARRAY]),
        Point::mid_hook(
            SETUP_BATCH_ENTER,
            "48 8b cf 48 89 4c 24 60 48 98 48 89 44 24 48",
            "new-game country-init knowledge batch entry",
            &SETUP_BATCH_ENTER_HOOK,
        ),
        Point::keep(SETUP_BATCH_ENTER_DONE, "48 85 c0 0f 8e 39 05 00 00", "new-game country-init loop count check"),
        Point::mid_hook(
            SETUP_BATCH_EXIT,
            "49 8d 8d 20 1c 00 00 e8 cc 19 a4 ff 49 8d 8d 20 1c 00 00",
            "new-game country-init knowledge batch exit",
            &SETUP_BATCH_EXIT_HOOK,
        ),
        Point::keep(SETUP_BATCH_EXIT_DONE, "e8 70 1c a4 ff e8 2b ea ff ff", "after new-game country-init loop"),
        Point::keep(POST_SETUP_1B6300, "40 57 41 54 41 55 41 56 48 83 ec 38 48 8b 05 65", "post country-init helper").recorded(POST_SETUP_FN.slot()),
        Point::keep(0x9fabe4, "48 8b 82 60 05 00 00 48 39 81 60 05 00 00", "province continent check in is_separated").uses(&[PROVINCE_CONTINENT]),
        Point::keep(0x9fabfd, "48 8b 81 40 03 00 00 48 85 c0 74 30 4c 8b 82 40 03 00 00 4d 85 c0 74 24", "province landmass check in is_separated")
            .uses(&[PROVINCE_LANDMASS]),
        Point::keep(0x774481, "80 b8 43 01 00 00 00", "colonial-core subject type flag").uses(&[SUBJECT_TYPE_COLONIAL_CORES]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_packing_works_for_all_bits() {
        assert_eq!(pack_flags(true, false, false, false), FLAG_SAME_CULTURE_GROUP);
        assert_eq!(pack_flags(false, true, false, false), FLAG_HAS_CORE);
        assert_eq!(pack_flags(false, false, true, false), FLAG_HAS_BORDER);
        assert_eq!(pack_flags(false, false, false, true), FLAG_HAS_CLAIM);
        assert_eq!(pack_flags(true, true, true, true), 0x0f);
    }
}
