//! The pages filled fonts draw from, as the framework keeps them (ADR
//! font-pages-grow): which glyphs a page holds and where, which wait for
//! room, when it grows and what follows, and which fonts draw from it. A
//! glyph is drawn the first time it is asked for; one that finds no room
//! waits, asked for again only once the page has grown, which committed pages
//! do at the next frame the main thread presents ([`present_with`]) or
//! synchronously on the main thread during button/tooltip layout
//! ([`Pages::glyph_or_grow`]), while freshly created uncommitted pages may
//! grow immediately during font loading ([`Pages::grow_uncommitted`]). A page grown in a map font leaves
//! the names on the map to be built again, as soon as the main menu / lobby
//! or a game owns the map.
//!
//! A page reaches its texture through [`Texture`] and the game's objects
//! through [`Game`]: `fill` gives them Direct3D and the game's fonts, and the
//! tests a texture in memory, so a page's whole course is tested here.
use super::costs;
use super::glyphs::Glyph;
use eu4_harmony_core_fonts::atlas;
use eu4_harmony_core_fonts::tone::Tone;
use eu4_harmony_core_native::game_text;
use std::collections::{HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard};

/// How much of a UI page may be claimed before it grows: a page that grows
/// before it is full leaves no character without a glyph until then.
const FULL_ENOUGH: f32 = 0.75;
/// Higher speculative growth threshold for large map pages (e.g. `2560×5120`
/// SDF), where growth doubles texture memory (+67 MiB to ~133 MiB with mips)
/// and triggers a full map-name rebuild anyway.
const MAP_FULL_ENOUGH: f32 = 0.90;

/// What is due at the next present: some page is to grow or to make its mip
/// levels, which takes the pages' lock ...
const GROW: u8 = 1;
/// ... and the names on the map are to be built again, which does not.
const NAMES: u8 = 2;

/// The texture a page's glyphs are written into.
pub trait Texture: Sized {
    /// Writes `width` × `height` pixels at (x, y), given as rows of A8R8G8B8
    /// pixels.
    fn put(&mut self, x: u32, y: u32, width: u32, height: u32, data: &[u8]) -> eu4_harmony_core_base::Result<()>;
    /// A texture of `size` (width, height) holding this one's pixels of
    /// `drawn`, its top left, where they are.
    fn grown(&self, drawn: (u32, u32), size: (u32, u32)) -> eu4_harmony_core_base::Result<Self>;
    /// Makes its mip levels again from its first, when it has any: glyphs
    /// were written since they were last made.
    fn make_mips(&self);
}

/// What a page's growth changes in the game.
pub trait Game<T> {
    /// The game's page at `wrapper`, and `fonts`, which draw from it, take
    /// `texture`, of `size`, and lay their text out again.
    fn take(&mut self, wrapper: usize, fonts: &[usize], texture: &T, size: (u32, u32)) -> eu4_harmony_core_base::Result<()>;
    /// Builds the names on the map again from the map fonts' pages as they
    /// are; false, building nothing, outside a game.
    fn build_map_names(&mut self) -> eu4_harmony_core_base::Result<bool>;
    /// Writes Windows-1252 glyphs backfilled after a deferred main-thread
    /// page growth into `font`'s own glyph table and invalidates its cached
    /// text layouts.
    fn update_own_glyphs(&mut self, _font: usize, _glyphs: &[(u8, Glyph)]) -> eu4_harmony_core_base::Result<()> {
        Ok(())
    }
}

/// A glyph drawn for a page: the game's record of it, its place left to the
/// page, and its pixels, rows of A8R8G8B8 as wide as the record.
pub struct Drawn {
    pub glyph: Glyph,
    pub pixels: Vec<u8>,
}

/// The page had no room for a glyph.
#[derive(Debug, PartialEq, Eq)]
pub struct NoRoom;

/// A page as it is made.
pub struct Made<T> {
    pub texture: T,
    /// Its size, (width, height).
    pub size: (u32, u32),
    /// The largest it may grow to; None when it keeps its size.
    pub max: Option<(u32, u32)>,
    /// The first font that drew from it, for the log.
    pub name: String,
    /// Its fonts are the map's, which the names on the map are built from.
    pub map: bool,
}

struct PrefilledOwn {
    prepared: [Option<Glyph>; 256],
    deferred: Vec<(u8, u32)>,
    result: eu4_harmony_core_base::Result<()>,
}

/// Windows-1252 glyphs deferred during loading of a font sharing an already
/// committed system page, backfilled on the main thread once the page grows.
struct PendingOwn {
    font: usize,
    tone: Tone,
    glyphs: Vec<(u8, u32)>,
}

struct Page<T> {
    texture: T,
    /// Its glyphs' places, and its size.
    atlas: atlas::Page,
    max: Option<(u32, u32)>,
    name: String,
    map: bool,
    /// The page is to grow at the next present.
    wants_room: bool,
    /// Glyphs were written since its mip levels were last made.
    mips_stale: bool,
    drawn: HashMap<(u32, Tone), Option<Glyph>>,
    /// Glyphs that found no room, drawn once the page has grown. While a
    /// game loads, the main thread presents no frame for long: the names on
    /// the map ask for thousands meanwhile, each asked for many times.
    waiting: HashSet<(u32, Tone)>,
    /// Own-table Windows-1252 glyphs deferred until main-thread growth completes.
    pending_own: Vec<PendingOwn>,
    /// It has logged that it is full.
    full: bool,
    /// Suppresses repeated upload-failure log spam while a device is lost;
    /// cleared on the next successful glyph upload.
    upload_failed: bool,
    /// Exponential frame backoff after a transient `Texture::grown` failure
    /// (e.g. D3D9 device lost): keeps `wants_room` armed without spinning every
    /// frame or permanently clearing `max`.
    grow_backoff: u16,
    grow_cooldown: u16,
}

const MAX_GROW_BACKOFF_FRAMES: u16 = 300;

enum GrowError {
    /// Texture creation/copy failed transiently (e.g. D3D9 device lost).
    Transient(String),
    /// The game refused to adopt the grown texture (structural mismatch).
    Permanent(String),
}

impl<T: Texture> Page<T> {
    fn size(&self) -> (u32, u32) {
        (self.atlas.width, self.atlas.height)
    }

    /// The size the page grows to next; None when it keeps the one it has.
    fn next_size(&self) -> Option<(u32, u32)> {
        grown(self.size(), self.max?)
    }

    /// Asks for the page to grow at the next present, when it can.
    fn want_room(&mut self) {
        if self.next_size().is_some() {
            self.wants_room = true;
        }
    }

    /// The glyph `key` names, drawn by `draw` the first time it is asked
    /// for; transient upload failures return `Ok(None)` without caching so
    /// runtime lookups retry once the device recovers.
    fn glyph(&mut self, key: (u32, Tone), draw: impl FnOnce() -> Option<Drawn>) -> Result<Option<Glyph>, NoRoom> {
        match self.glyph_strict(key, draw) {
            Ok(glyph) => Ok(glyph),
            Err(DrawError::NoRoom) => Err(NoRoom),
            // Do not cache transient texture upload failures as missing glyphs.
            Err(DrawError::Upload) => Ok(None),
        }
    }

    /// Like [`Self::glyph`], but surfaces [`DrawError::Upload`] so font-load
    /// prefill can abort and roll back cleanly instead of leaving stale `.fnt`
    /// glyph records pointing at a newly swapped system page.
    fn glyph_strict(&mut self, key: (u32, Tone), draw: impl FnOnce() -> Option<Drawn>) -> Result<Option<Glyph>, DrawError> {
        if let Some(found) = self.drawn.get(&key) {
            return Ok(*found);
        }
        if self.waiting.contains(&key) {
            return Err(DrawError::NoRoom);
        }
        match costs::GLYPHS.time(|| self.draw(draw)) {
            Ok(Some(glyph)) => {
                self.drawn.insert(key, Some(glyph));
                Ok(Some(glyph))
            }
            Ok(None) => {
                self.drawn.insert(key, None);
                Ok(None)
            }
            Err(DrawError::NoRoom) => {
                self.waiting.insert(key);
                Err(DrawError::NoRoom)
            }
            Err(DrawError::Upload) => Err(DrawError::Upload),
        }
    }

    /// Draws a glyph into the page; None when `draw` has none.
    fn draw(&mut self, draw: impl FnOnce() -> Option<Drawn>) -> Result<Option<Glyph>, DrawError> {
        // Once a growable map page has already overflowed before the next
        // `Present` (and is not cooling down from a transient growth failure),
        // skip rasterizing and discarding further overflow glyphs until growth.
        if self.map && self.wants_room && self.grow_cooldown == 0 && !self.waiting.is_empty() {
            return Err(DrawError::NoRoom);
        }
        let Some(Drawn { mut glyph, pixels }) = draw() else { return Ok(None) };
        let (width, height) = (glyph.width as u32, glyph.height as u32);
        if width > 0 && height > 0 {
            let Some(placed) = self.atlas.place_reversible(width, height) else {
                self.want_room();
                if !self.wants_room && !std::mem::replace(&mut self.full, true) {
                    let (width, height) = self.size();
                    log!("fill: the {width}x{height} page of font {:?} is full; characters past it show as '?'", self.name);
                }
                return Err(DrawError::NoRoom);
            };
            if let Err(e) = self.texture.put(placed.x, placed.y, width, height, &pixels) {
                self.atlas.undo(placed);
                if !std::mem::replace(&mut self.upload_failed, true) {
                    log!("fill: cannot write a glyph: {e}");
                }
                return Err(DrawError::Upload);
            }
            self.upload_failed = false;
            let threshold = if self.map { MAP_FULL_ENOUGH } else { FULL_ENOUGH };
            if self.atlas.claimed() > threshold {
                self.want_room();
            }
            self.mips_stale = true;
            (glyph.x, glyph.y) = (placed.x as u16, placed.y as u16);
        }
        Ok(Some(glyph))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawError {
    NoRoom,
    Upload,
}

/// The size a page of `size` (width, height) grows to: twice as tall, or
/// twice as wide once it is taller than wide, up to `max`. None when it is
/// as large as it may be.
pub fn grown((width, height): (u32, u32), max: (u32, u32)) -> Option<(u32, u32)> {
    let taller = (width, (height * 2).min(max.1));
    let wider = ((width * 2).min(max.0), height);
    let order = if height <= width { [taller, wider] } else { [wider, taller] };
    order.into_iter().find(|&size| size != (width, height))
}

/// A newly created system page ready to be populated and committed.
pub struct CreatedPage<T, L, C> {
    pub made: Made<T>,
    pub with: L,
    pub commit: C,
}

/// Outcome of loading one font onto its texture wrapper through [`Pages::load_font`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadOutcome {
    /// This font kept the game's original bitmap font and marked the wrapper as original.
    KeptOriginal,
    /// This font kept the original bitmap page already claimed by an earlier font.
    FollowedOriginal,
    /// This font loaded onto a system page (either newly created or shared).
    LoadedSystem,
}

/// Platform and game-memory adapter for loading a font onto a page wrapper.
pub trait LoadHost<T: Texture, L> {
    type Commit;
    type Scale;

    /// Whether this font prefers a system page over the game's original bitmap page.
    fn wants_system(&self) -> bool;
    /// Called when the font reuses an already-committed system page on its wrapper.
    fn on_shared_system(&mut self, _with: &L, _wanted_system: bool) {}
    /// Allocates a new system page texture, its glyph-drawing look, and any deferred commit state.
    fn create_page(&mut self) -> eu4_harmony_core_base::Result<CreatedPage<T, L, Self::Commit>>;
    /// Resolves the font's rendering tone against the active page's `Look`.
    fn tone_for(&mut self, with: &L) -> eu4_harmony_core_base::Result<Tone>;
    /// Computes any font line-height/scale adjustment without mutating game memory yet.
    fn plan_scale(&mut self, with: &L) -> eu4_harmony_core_base::Result<Self::Scale>;
    /// Draws one Unicode scalar for the active page's `Look` and `tone`.
    fn draw(&mut self, with: &L, scalar: u32, tone: Tone) -> Option<Drawn>;
    /// Swaps a freshly prefilled page texture into the game's texture wrapper and releases the old one.
    fn commit_page(&mut self, texture: &T, size: (u32, u32), commit: Self::Commit) -> eu4_harmony_core_base::Result<()>;
    /// Commits font-side state (`PAGE_SIZE`, scale, own-glyph table) once the
    /// page texture is live, appending any additional deferred `(byte, scalar)`
    /// entries (such as missing slots waiting for `?`).
    ///
    /// Runs past the point of no return (the page texture is already committed),
    /// so implementations log any partial write error and finish cleanly rather
    /// than aborting deferral and glyph-cache cleanup.
    fn finish_font(
        &mut self,
        with: &mut L,
        tone: Tone,
        size: (u32, u32),
        scale: Option<Self::Scale>,
        prepared: &[Option<Glyph>; 256],
        deferred: &mut Vec<(u8, u32)>,
    );
}

/// Every filled page, by the game's page wrapper, with `L`, what its glyphs
/// are drawn with; original bitmap wrappers kept untouched; and the page each
/// filled font draws from, by font.
pub struct Pages<T, L> {
    pages: HashMap<usize, (Page<T>, L)>,
    /// Texture wrappers kept as the game's original bitmap pages, so a later
    /// font sharing one of them does not replace it with a system page underneath.
    original_pages: HashSet<usize>,
    /// The page wrapper each font draws from, and in which tone.
    owners: HashMap<usize, (usize, Tone)>,
    /// What became due at the next present while the lock was held, handed
    /// to [`Shared`] as it is let go.
    due: u8,
}

impl<T, L> Default for Pages<T, L> {
    fn default() -> Self {
        Self { pages: HashMap::new(), original_pages: HashSet::new(), owners: HashMap::new(), due: 0 }
    }
}

impl<T: Texture, L> Pages<T, L> {
    /// Runs the full font-load transaction for `font` on texture `wrapper`
    /// under one lock: decides whether the wrapper stays original or uses a
    /// system page (first font on a wrapper decides), creates and pre-fills
    /// Windows-1252 glyphs with uncommitted growth on fresh pages or deferred
    /// backfill on shared committed pages, rolls back cleanly on fresh-page
    /// failures, and commits both page and font state.
    pub fn load_font(&mut self, font: usize, wrapper: usize, host: &mut impl LoadHost<T, L>) -> eu4_harmony_core_base::Result<LoadOutcome> {
        let has_system = self.pages.contains_key(&wrapper);
        let has_original = self.original_pages.contains(&wrapper);
        let wanted_system = host.wants_system();

        if !has_system {
            if !wanted_system {
                self.original_pages.insert(wrapper);
                return Ok(LoadOutcome::KeptOriginal);
            }
            if has_original {
                return Ok(LoadOutcome::FollowedOriginal);
            }
        }

        let created = if has_system {
            let with = self.with(wrapper).expect("system page exists");
            host.on_shared_system(with, wanted_system);
            None
        } else {
            match host.create_page() {
                Ok(CreatedPage { made, with, commit }) => {
                    self.add(wrapper, made, with);
                    Some(commit)
                }
                Err(e) => {
                    // This font kept the game's original bitmap texture; record
                    // `wrapper` so later fonts sharing it do not replace and
                    // free it underneath this font.
                    self.original_pages.insert(wrapper);
                    return Err(e);
                }
            }
        };

        let is_fresh = created.is_some();
        let tone = match host.tone_for(self.with(wrapper).expect("page exists")) {
            Ok(tone) => tone,
            Err(e) => {
                if is_fresh {
                    self.rollback_fresh_page(wrapper);
                }
                return Err(e);
            }
        };

        let scale_plan = match host.plan_scale(self.with(wrapper).expect("page exists")) {
            Ok(plan) => Some(plan),
            Err(e) => {
                if is_fresh {
                    self.rollback_fresh_page(wrapper);
                    return Err(e);
                }
                log!("fill: font {font:#x} scale plan failed on shared system page: {e}");
                None
            }
        };

        let PrefilledOwn { prepared, mut deferred, result: prefill_result } = self.prefill_own_glyphs(wrapper, tone, !is_fresh, host);
        if let Err(e) = prefill_result {
            if is_fresh {
                self.rollback_fresh_page(wrapper);
                return Err(e);
            }
            // The shared system page is already committed (original bitmap was
            // freed by an earlier font). Keep going so stale `.fnt` UVs are
            // overwritten with whatever glyphs succeeded (or fallback/empty),
            // `PAGE_SIZE` stays synced, and `glyphs::clear(font)` still runs.
            log!("fill: prefilling shared system page for font {font:#x} failed (remaining glyphs will fall back): {e}");
        }

        let size = self.size(wrapper).expect("page exists");
        if let Some(commit) = created {
            let tex_result = {
                let texture = self.texture(wrapper).expect("just made");
                host.commit_page(texture, size, commit)
            };
            if let Err(e) = tex_result {
                self.rollback_fresh_page(wrapper);
                return Err(e);
            }
        }

        self.draws_from(font, wrapper, tone);
        let with = self.with_mut(wrapper).expect("page exists");
        host.finish_font(with, tone, size, scale_plan, &prepared, &mut deferred);
        if !deferred.is_empty() {
            self.defer_own_glyphs(wrapper, font, tone, deferred);
        }
        Ok(LoadOutcome::LoadedSystem)
    }

    fn rollback_fresh_page(&mut self, wrapper: usize) {
        self.destroyed(wrapper);
        self.original_pages.insert(wrapper);
    }

    fn prefill_own_glyphs(&mut self, wrapper: usize, tone: Tone, committed: bool, host: &mut impl LoadHost<T, L>) -> PrefilledOwn {
        let mut prepared = [None; 256];
        let mut deferred = Vec::new();
        for byte in 0x20u8..=0xff {
            let (c, _) = game_text::char_at(&[byte]);
            if c.is_control() {
                continue;
            }
            loop {
                match self.glyph_in_strict(wrapper, c as u32, tone, |with, scalar, tone| host.draw(with, scalar, tone)) {
                    Ok(glyph) => {
                        prepared[byte as usize] = glyph;
                        break;
                    }
                    Err(DrawError::Upload) => {
                        return PrefilledOwn { prepared, deferred, result: Err(format!("uploading glyph for {c:?} (0x{byte:02x}) failed")) };
                    }
                    Err(DrawError::NoRoom) => {
                        if !self.can_grow(wrapper) {
                            return PrefilledOwn { prepared, deferred, result: Err(format!("font page has no room for {c:?} (0x{byte:02x})")) };
                        }
                        if committed {
                            // A committed page is already visible to the main thread:
                            // defer growth and own-glyph backfill to the next
                            // main-thread Present instead of swapping textures or
                            // releasing D3D9 objects from the loading thread.
                            deferred.push((byte, c as u32));
                            break;
                        }
                        if let Err(e) = self.grow_uncommitted(wrapper) {
                            return PrefilledOwn { prepared, deferred, result: Err(e) };
                        }
                    }
                }
            }
        }
        PrefilledOwn { prepared, deferred, result: Ok(()) }
    }

    /// The page the game keeps at `wrapper` is `made`, its glyphs drawn with
    /// `with`.
    fn add(&mut self, wrapper: usize, made: Made<T>, with: L) {
        let Made { texture, size: (width, height), max, name, map } = made;
        let page = Page {
            texture,
            atlas: atlas::Page::new(width, height),
            max,
            name,
            map,
            wants_room: false,
            mips_stale: false,
            drawn: HashMap::new(),
            waiting: HashSet::new(),
            pending_own: Vec::new(),
            full: false,
            upload_failed: false,
            grow_backoff: 0,
            grow_cooldown: 0,
        };
        self.pages.insert(wrapper, (page, with));
    }

    /// What the page at `wrapper` draws its glyphs with.
    fn with(&self, wrapper: usize) -> Option<&L> {
        self.pages.get(&wrapper).map(|(_, with)| with)
    }

    fn with_mut(&mut self, wrapper: usize) -> Option<&mut L> {
        self.pages.get_mut(&wrapper).map(|(_, with)| with)
    }

    fn texture(&self, wrapper: usize) -> Option<&T> {
        self.pages.get(&wrapper).map(|(page, _)| &page.texture)
    }

    /// The texture of the page `font` draws from; None for a font not filled.
    pub fn texture_of(&self, font: usize) -> Option<&T> {
        let (wrapper, _) = self.owner(font)?;
        self.texture(wrapper)
    }

    /// The page's size, (width, height).
    fn size(&self, wrapper: usize) -> Option<(u32, u32)> {
        self.pages.get(&wrapper).map(|(page, _)| page.size())
    }

    /// `font` draws from the page at `wrapper`, in `tone`.
    fn draws_from(&mut self, font: usize, wrapper: usize, tone: Tone) {
        self.owners.insert(font, (wrapper, tone));
    }

    /// The page wrapper `font` draws from, and in which tone.
    fn owner(&self, font: usize) -> Option<(usize, Tone)> {
        self.owners.get(&font).copied()
    }

    /// The font is destroyed.
    pub fn forget(&mut self, font: usize) {
        if let Some((wrapper, _)) = self.owners.remove(&font) {
            if let Some((page, _)) = self.pages.get_mut(&wrapper) {
                page.pending_own.retain(|pending| pending.font != font);
            }
        }
    }

    /// The game's page at `wrapper` is destroyed, and with it the fonts'
    /// hold on it (and any original-page reservation on the same address).
    /// Returns whether `wrapper` was a filled system page.
    pub fn destroyed(&mut self, wrapper: usize) -> bool {
        let removed = self.pages.remove(&wrapper).is_some();
        if removed {
            self.owners.retain(|_, (w, _)| *w != wrapper);
        }
        self.original_pages.remove(&wrapper);
        removed
    }

    /// Whether no filled system pages remain.
    pub fn is_empty(&self) -> bool {
        self.pages.is_empty()
    }

    /// Drops every remaining font page and owner entry, returning how many
    /// pages were still held (e.g. right before Direct3D 9 shutdown so no COM
    /// device/texture references outlive the session).
    pub fn clear(&mut self) -> usize {
        let count = self.pages.len();
        self.pages.clear();
        self.original_pages.clear();
        self.owners.clear();
        self.due = 0;
        count
    }

    /// The glyph `font` draws for `scalar`, drawn into its page with `draw`
    /// the first time; None for a font not filled, a character `draw` has no
    /// glyph for, or one waiting for room.
    pub fn glyph(&mut self, font: usize, scalar: u32, draw: impl FnOnce(&L, u32, Tone) -> Option<Drawn>) -> Option<Glyph> {
        let (wrapper, tone) = self.owner(font)?;
        self.glyph_in(wrapper, scalar, tone, draw).ok().flatten()
    }

    /// Like [`Self::glyph`], but when `font`'s page has no room (and is not in
    /// transient growth cooldown), synchronously grows that committed page
    /// before retrying. Used by button and tooltip layout (`0x1596660`), which
    /// bakes glyphs into a cached render-target texture before `BeginScene`
    /// and would otherwise retain temporary `?` fallbacks after the next
    /// `Present` grows the page.
    pub fn glyph_or_grow(&mut self, font: usize, scalar: u32, game: &mut impl Game<T>, draw: impl Fn(&L, u32, Tone) -> Option<Drawn>) -> Option<Glyph> {
        const MAX_GROW_STEPS: usize = 4;
        let (wrapper, tone) = self.owner(font)?;
        for step in 0..=MAX_GROW_STEPS {
            match self.glyph_in_strict(wrapper, scalar, tone, &draw) {
                Ok(glyph) => return glyph,
                Err(DrawError::Upload) => return None,
                Err(DrawError::NoRoom) => {
                    if step == MAX_GROW_STEPS {
                        return None;
                    }
                    let ready = self.pages.get(&wrapper).is_some_and(|(page, _)| page.grow_cooldown == 0 && page.next_size().is_some());
                    if !ready {
                        return None;
                    }
                    match self.try_grow_committed(wrapper, game) {
                        Ok(true) => continue,
                        Ok(false) | Err(()) => return None,
                    }
                }
            }
        }
        None
    }

    /// The glyph the page at `wrapper` holds for `scalar` in `tone`, drawn
    /// with `draw` the first time.
    fn glyph_in(&mut self, wrapper: usize, scalar: u32, tone: Tone, draw: impl FnOnce(&L, u32, Tone) -> Option<Drawn>) -> Result<Option<Glyph>, NoRoom> {
        let Some((page, with)) = self.pages.get_mut(&wrapper) else { return Ok(None) };
        let glyph = page.glyph((scalar, tone), || draw(with, scalar, tone));
        if page.wants_room || page.mips_stale {
            self.due |= GROW;
        }
        glyph
    }

    /// Like [`Self::glyph_in`], but preserves [`DrawError::Upload`] so callers
    /// prefilling a loading font can distinguish upload errors from missing
    /// glyphs.
    fn glyph_in_strict(
        &mut self,
        wrapper: usize,
        scalar: u32,
        tone: Tone,
        draw: impl FnOnce(&L, u32, Tone) -> Option<Drawn>,
    ) -> Result<Option<Glyph>, DrawError> {
        let Some((page, with)) = self.pages.get_mut(&wrapper) else { return Ok(None) };
        let glyph = page.glyph_strict((scalar, tone), || draw(with, scalar, tone));
        if page.wants_room || page.mips_stale {
            self.due |= GROW;
        }
        glyph
    }

    /// Whether the page at `wrapper` still has a larger size to grow to.
    fn can_grow(&self, wrapper: usize) -> bool {
        self.pages.get(&wrapper).is_some_and(|(page, _)| page.next_size().is_some())
    }

    /// Grows a freshly created page that has not yet been committed to the
    /// game's texture wrapper or font list.
    fn grow_uncommitted(&mut self, wrapper: usize) -> eu4_harmony_core_base::Result<()> {
        let Some((page, _)) = self.pages.get_mut(&wrapper) else { return Ok(()) };
        page.wants_room = false;
        let Some(size) = page.next_size() else { return Err("font page cannot grow further".into()) };
        let from = page.size();
        let texture = page.texture.grown(from, size)?;
        page.texture = texture;
        page.mips_stale = true;
        page.grow_backoff = 0;
        page.grow_cooldown = 0;
        page.atlas.grow(size.0, size.1);
        page.waiting.clear();
        Ok(())
    }

    /// Registers Windows-1252 glyphs (`(byte, scalar)`) that could not fit while
    /// `font` loaded onto an already-committed page at `wrapper`, scheduling the
    /// page to grow and backfill `font`'s own glyph table on the main thread.
    fn defer_own_glyphs(&mut self, wrapper: usize, font: usize, tone: Tone, glyphs: Vec<(u8, u32)>) {
        if glyphs.is_empty() {
            return;
        }
        let Some((page, _)) = self.pages.get_mut(&wrapper) else { return };
        if page.next_size().is_none() {
            return;
        }
        page.pending_own.push(PendingOwn { font, tone, glyphs });
        page.want_room();
        if page.wants_room {
            self.due |= GROW;
        }
    }

    fn grow_classified(&mut self, wrapper: usize, game: &mut impl Game<T>) -> Result<bool, GrowError> {
        let fonts: Vec<usize> = self.owners.iter().filter(|(_, (w, _))| *w == wrapper).map(|(&font, _)| font).collect();
        let Some((page, _)) = self.pages.get_mut(&wrapper) else { return Ok(false) };
        page.wants_room = false;
        let Some(size) = page.next_size() else { return Ok(false) };
        let from = page.size();
        if fonts.is_empty() {
            return Err(GrowError::Permanent("no font draws from the page".into()));
        }
        let growing = eu4_harmony_core_base::heap::Change::begin();
        let texture = page.texture.grown(from, size).map_err(GrowError::Transient)?;
        game.take(wrapper, &fonts, &texture, size).map_err(GrowError::Permanent)?;
        page.texture = texture;
        page.mips_stale = true;
        page.grow_backoff = 0;
        page.grow_cooldown = 0;
        page.atlas.grow(size.0, size.1);
        page.waiting.clear();
        self.due |= if page.map { GROW | NAMES } else { GROW };
        let ((old_width, old_height), (width, height)) = (from, size);
        log!("fill: the page of font {:?} grew from {old_width}x{old_height} to {width}x{height}, for {} fonts: {}", page.name, fonts.len(), growing.end());
        Ok(true)
    }

    /// Grows committed page `wrapper` by one step and updates its permanent or
    /// transient failure state. Returns `Ok(true)` if the page grew,
    /// `Ok(false)` if it cannot grow further, or `Err(())` after arming
    /// backoff on a transient D3D9 failure.
    fn try_grow_committed(&mut self, wrapper: usize, game: &mut impl Game<T>) -> Result<bool, ()> {
        match costs::GROWN.time(|| self.grow_classified(wrapper, game)) {
            Ok(grew) => Ok(grew),
            Err(GrowError::Permanent(e)) => {
                let (page, _) = self.pages.get_mut(&wrapper).expect("growing");
                log!("fill: the page of font {:?} keeps its size: {e}", page.name);
                page.max = None;
                page.waiting.clear();
                page.pending_own.clear();
                Ok(false)
            }
            Err(GrowError::Transient(e)) => {
                let (page, _) = self.pages.get_mut(&wrapper).expect("growing");
                let first = page.grow_backoff == 0;
                page.grow_backoff = if first { 1 } else { page.grow_backoff.saturating_mul(2).min(MAX_GROW_BACKOFF_FRAMES) };
                page.grow_cooldown = page.grow_backoff;
                // Keep `wants_room` armed so recovery retries automatically
                // without requiring a brand-new uncached character, and
                // clear `waiting` so glyphs are not trapped behind `NoRoom`.
                page.wants_room = true;
                page.waiting.clear();
                self.due |= GROW;
                if first {
                    log!("fill: the page of font {:?} could not grow (will retry): {e}", page.name);
                }
                Err(())
            }
        }
    }

    /// Every page asks for room (the test switch `grow-pages`).
    #[cfg(any(test, feature = "dev"))]
    pub fn want_room_everywhere(&mut self) {
        self.pages.values_mut().for_each(|(page, _)| page.want_room());
        self.due |= GROW;
    }

    /// Pages that asked for room grow, a page that cannot keeping its size
    /// from then on, any deferred Windows-1252 own-glyphs backfill into grown
    /// pages, and those written since make their mip levels.
    fn presented(&mut self, game: &mut impl Game<T>, draw: impl Fn(&L, u32, Tone) -> Option<Drawn>) {
        let mut any_deferred = false;
        let mut growing = Vec::new();
        let mut cooling_down = Vec::new();
        for (&wrapper, (page, _)) in &mut self.pages {
            if page.grow_cooldown > 0 {
                page.grow_cooldown -= 1;
                cooling_down.push(wrapper);
                if page.wants_room || !page.pending_own.is_empty() {
                    any_deferred = true;
                }
                continue;
            }
            if page.wants_room {
                growing.push(wrapper);
            }
        }
        for wrapper in growing {
            if self.try_grow_committed(wrapper, game).is_err() {
                any_deferred = true;
            }
        }
        let refill_wrappers: Vec<usize> = self
            .pages
            .iter()
            .filter(|(&wrapper, (page, _))| !cooling_down.contains(&wrapper) && !page.pending_own.is_empty() && !page.wants_room && page.grow_cooldown == 0)
            .map(|(&wrapper, _)| wrapper)
            .collect();
        for wrapper in refill_wrappers {
            let pending_list = {
                let Some((page, _)) = self.pages.get_mut(&wrapper) else { continue };
                std::mem::take(&mut page.pending_own)
            };
            let mut remaining_entries = Vec::new();
            let mut hit_upload_error = false;
            let mut map_updated = false;
            let mut pending_iter = pending_list.into_iter();
            while let Some(mut entry) = pending_iter.next() {
                if self.owners.get(&entry.font).is_none_or(|&(w, _)| w != wrapper) {
                    continue;
                }
                let mut filled = Vec::new();
                let mut remaining_glyphs = Vec::new();
                let mut iter = entry.glyphs.into_iter();
                while let Some((byte, scalar)) = iter.next() {
                    let Some((page, with)) = self.pages.get_mut(&wrapper) else { break };
                    match page.glyph_strict((scalar, entry.tone), || draw(with, scalar, entry.tone)) {
                        Ok(Some(glyph)) => filled.push((byte, glyph)),
                        Ok(None) => {}
                        Err(DrawError::NoRoom) => {
                            if page.next_size().is_some() {
                                page.want_room();
                                remaining_glyphs.push((byte, scalar));
                                remaining_glyphs.extend(iter);
                            }
                            break;
                        }
                        Err(DrawError::Upload) => {
                            remaining_glyphs.push((byte, scalar));
                            remaining_glyphs.extend(iter);
                            hit_upload_error = true;
                            break;
                        }
                    }
                }
                if !filled.is_empty() {
                    if let Err(e) = game.update_own_glyphs(entry.font, &filled) {
                        log!("fill: cannot backfill deferred glyphs for font {:#x}: {e}", entry.font);
                    } else if self.pages.get(&wrapper).is_some_and(|(page, _)| page.map) {
                        map_updated = true;
                    }
                }
                if !remaining_glyphs.is_empty() {
                    entry.glyphs = remaining_glyphs;
                    remaining_entries.push(entry);
                }
                if hit_upload_error {
                    remaining_entries.extend(pending_iter);
                    break;
                }
            }
            if let Some((page, _)) = self.pages.get_mut(&wrapper) {
                if !remaining_entries.is_empty() {
                    page.pending_own = remaining_entries;
                    if hit_upload_error {
                        let first = page.grow_backoff == 0;
                        page.grow_backoff = if first { 1 } else { page.grow_backoff.saturating_mul(2).min(MAX_GROW_BACKOFF_FRAMES) };
                        page.grow_cooldown = page.grow_backoff;
                        any_deferred = true;
                    } else {
                        page.grow_backoff = 0;
                        page.grow_cooldown = 0;
                    }
                } else if !hit_upload_error {
                    page.grow_backoff = 0;
                    page.grow_cooldown = 0;
                }
                if page.wants_room {
                    any_deferred = true;
                }
            }
            if map_updated {
                self.due |= NAMES;
            }
        }
        for (page, _) in self.pages.values_mut().filter(|(page, _)| page.mips_stale) {
            page.mips_stale = false;
            page.texture.make_mips();
        }
        // Done here: the pages grown since were given their mip levels. Re-arm
        // `GROW` while a transiently failed or multi-step page still has work,
        // since `present_with` cleared `GROW` from `Shared.due` before locking.
        if any_deferred {
            self.due |= GROW;
        } else {
            self.due &= !GROW;
        }
    }
}

/// The pages, and what is due at the next present, which is read without
/// taking their lock: a font that loads on another thread holds it while it
/// draws its glyphs, and a frame with nothing to do waits on no font.
pub struct Shared<T, L> {
    pages: Mutex<Pages<T, L>>,
    due: AtomicU8,
}

impl<T, L> Default for Shared<T, L> {
    fn default() -> Self {
        Self { pages: Mutex::new(Pages::default()), due: AtomicU8::new(0) }
    }
}

impl<T: Texture, L> Shared<T, L> {
    pub fn clear_with(&self, f: impl FnOnce()) -> usize {
        let mut pages = self.pages.lock().unwrap_or_else(|e| e.into_inner());
        let count = pages.clear();
        f();
        self.due.store(0, Ordering::Release);
        count
    }
}

impl<T, L> Shared<T, L> {
    pub fn lock(&self) -> Guard<'_, T, L> {
        Guard { pages: self.pages.lock().unwrap_or_else(|e| e.into_inner()), due: &self.due }
    }
}

/// The pages while their lock is held; what became due meanwhile is handed
/// on as it is let go.
pub struct Guard<'a, T, L> {
    pages: MutexGuard<'a, Pages<T, L>>,
    due: &'a AtomicU8,
}

impl<T, L> Deref for Guard<'_, T, L> {
    type Target = Pages<T, L>;

    fn deref(&self) -> &Pages<T, L> {
        &self.pages
    }
}

impl<T, L> DerefMut for Guard<'_, T, L> {
    fn deref_mut(&mut self) -> &mut Pages<T, L> {
        &mut self.pages
    }
}

impl<T, L> Drop for Guard<'_, T, L> {
    fn drop(&mut self) {
        let due = std::mem::take(&mut self.pages.due);
        if due != 0 {
            self.due.fetch_or(due, Ordering::Release);
        }
    }
}

/// What the pages do at the frame the main thread presents: just before it,
/// where the main thread lays out no text, and no text the framework drew a
/// glyph for is kept with only some of its glyphs on a page's new size. Only
/// a frame with a page to grow or to give its mip levels takes the pages'
/// lock. With the pages free, since building the names on the map draws
/// their glyphs, the names are built again once either the main menu / lobby
/// or a game owns the map (including single-player country selection, where
/// the map already renders country names).
pub fn present_with<T: Texture, L>(shared: &Shared<T, L>, game: &mut impl Game<T>, draw: impl Fn(&L, u32, Tone) -> Option<Drawn>) {
    if shared.due.fetch_and(!GROW, Ordering::AcqRel) & GROW != 0 {
        shared.lock().presented(game, draw);
    }
    if shared.due.load(Ordering::Acquire) & NAMES == 0 {
        return;
    }
    let built = match game.build_map_names() {
        Ok(built) => built,
        Err(e) => {
            log!("fill: the names on the map were not built again: {e}");
            true
        }
    };
    if built {
        shared.due.fetch_and(!NAMES, Ordering::Release);
    }
}

/// Runs bounded main-thread growth steps while any page still has deferred
/// Windows-1252 own-glyphs ready (not in transient cooldown), so buttons built
/// immediately after loading finishes never bake temporary `?` fallbacks into
/// their cached textures.
pub fn drain_pending_own_with<T: Texture, L>(shared: &Shared<T, L>, game: &mut impl Game<T>, draw: impl Fn(&L, u32, Tone) -> Option<Drawn>) {
    const MAX_STEPS: usize = 8;
    for _ in 0..MAX_STEPS {
        if shared.due.load(Ordering::Acquire) & GROW == 0 {
            break;
        }
        let has_ready_pending = {
            let guard = shared.lock();
            guard.pages.pages.values().any(|(page, _)| !page.pending_own.is_empty() && page.grow_cooldown == 0)
        };
        if !has_ready_pending {
            break;
        }
        present_with(shared, game, &draw);
    }
}

#[cfg(test)]
pub fn present<T: Texture, L>(shared: &Shared<T, L>, game: &mut impl Game<T>) {
    present_with(shared, game, |_, _, _| None);
}

#[cfg(test)]
mod tests {
    use super::{
        drain_pending_own_with, grown, present, present_with, CreatedPage, DrawError, Drawn, Game, LoadHost, LoadOutcome, Made, Pages, Shared, Texture,
    };
    use crate::unicode::glyphs::Glyph;
    use eu4_harmony_core_fonts::tone::Tone;
    use std::cell::Cell;
    use std::time::Duration;

    /// A page's texture in memory: one byte a pixel, each glyph's first.
    struct Memory {
        width: u32,
        pixels: Vec<u8>,
        mips: Cell<u32>,
        fail_put: bool,
        fail_grow: bool,
    }

    impl Memory {
        fn new((width, height): (u32, u32)) -> Self {
            Self { width, pixels: vec![0; (width * height) as usize], mips: Cell::new(0), fail_put: false, fail_grow: false }
        }

        fn at(&self, x: u32, y: u32) -> u8 {
            self.pixels[(y * self.width + x) as usize]
        }
    }

    impl Texture for Memory {
        fn put(&mut self, x: u32, y: u32, width: u32, height: u32, data: &[u8]) -> eu4_harmony_core_base::Result<()> {
            if self.fail_put {
                return Err("device lost".into());
            }
            for row in 0..height {
                for column in 0..width {
                    self.pixels[((y + row) * self.width + x + column) as usize] = data[((row * width + column) * 4) as usize];
                }
            }
            Ok(())
        }

        fn grown(&self, (width, height): (u32, u32), size: (u32, u32)) -> eu4_harmony_core_base::Result<Self> {
            if self.fail_grow {
                return Err("device lost".into());
            }
            let mut next = Memory::new(size);
            next.fail_put = self.fail_put;
            for y in 0..height {
                for x in 0..width {
                    next.pixels[(y * size.0 + x) as usize] = self.at(x, y);
                }
            }
            Ok(next)
        }

        fn make_mips(&self) {
            self.mips.set(self.mips.get() + 1);
        }
    }

    /// The game's side: what took a grown page, and when the names on the
    /// map were built.
    #[derive(Default)]
    struct World {
        in_game: bool,
        taken: Vec<(usize, Vec<usize>, (u32, u32))>,
        updated_own: Vec<(usize, Vec<(u8, Glyph)>)>,
        refuse: bool,
        names_built: u32,
    }

    impl Game<Memory> for World {
        fn take(&mut self, wrapper: usize, fonts: &[usize], _: &Memory, size: (u32, u32)) -> eu4_harmony_core_base::Result<()> {
            if self.refuse {
                return Err("the font's page is not in its entry".into());
            }
            let mut fonts = fonts.to_vec();
            fonts.sort();
            self.taken.push((wrapper, fonts, size));
            Ok(())
        }

        fn build_map_names(&mut self) -> eu4_harmony_core_base::Result<bool> {
            if self.in_game {
                self.names_built += 1;
            }
            Ok(self.in_game)
        }

        fn update_own_glyphs(&mut self, font: usize, glyphs: &[(u8, Glyph)]) -> eu4_harmony_core_base::Result<()> {
            self.updated_own.push((font, glyphs.to_vec()));
            Ok(())
        }
    }

    const WRAPPER: usize = 0x1000;
    const FONT: usize = 0x2000;

    /// Pages with one, of `size`, growing up to `max`, which `FONT` draws
    /// from in light text.
    fn pages(size: (u32, u32), max: Option<(u32, u32)>, map: bool) -> Shared<Memory, ()> {
        let shared = Shared::default();
        let mut pages = shared.lock();
        pages.add(WRAPPER, Made { texture: Memory::new(size), size, max, name: "vic_18".into(), map }, ());
        pages.draws_from(FONT, WRAPPER, Tone::Light);
        drop(pages);
        shared
    }

    /// A glyph 15 pixels square, its pixels the character's byte, drawn as
    /// `draws` counts.
    fn square<'a>(draws: &'a Cell<u32>) -> impl Fn(&(), u32, Tone) -> Option<Drawn> + 'a {
        move |_, scalar, _| {
            draws.set(draws.get() + 1);
            Some(Drawn { glyph: Glyph { width: 15, height: 15, advance: 16, ..Glyph::default() }, pixels: vec![scalar as u8; 15 * 15 * 4] })
        }
    }

    fn glyph(pages: &Shared<Memory, ()>, scalar: u32, draws: &Cell<u32>) -> Option<Glyph> {
        pages.lock().glyph(FONT, scalar, square(draws))
    }

    #[test]
    fn a_glyph_is_drawn_once_and_written_where_its_record_says() {
        let pages = pages((64, 64), None, false);
        let draws = Cell::new(0);
        let a = glyph(&pages, 'a' as u32, &draws).unwrap();
        let b = glyph(&pages, 'b' as u32, &draws).unwrap();
        assert_eq!(glyph(&pages, 'a' as u32, &draws), Some(a));
        assert_eq!(draws.get(), 2);
        assert_eq!(((a.x, a.y), (b.x, b.y)), ((0, 0), (16, 0)));
        let pages = pages.lock();
        let texture = pages.texture(WRAPPER).unwrap();
        assert_eq!((texture.at(0, 0), texture.at(16 + 14, 14)), (b'a', b'b'));
    }

    #[test]
    fn a_character_without_a_glyph_is_asked_for_once() {
        let pages = pages((64, 64), None, false);
        let draws = Cell::new(0);
        let none = |_: &(), _, _| {
            draws.set(draws.get() + 1);
            None
        };
        assert_eq!(pages.lock().glyph(FONT, 0x4e00, none), None);
        assert_eq!(pages.lock().glyph(FONT, 0x4e00, none), None);
        assert_eq!(draws.get(), 1);
        // A font that draws from no page gets none, and draws nothing.
        assert_eq!(pages.lock().glyph(FONT + 8, 'a' as u32, none), None);
        assert_eq!(draws.get(), 1);
    }

    #[test]
    fn a_glyph_without_room_waits_and_is_drawn_once_after_the_page_grows() {
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        let draws = Cell::new(0);
        for c in ['a', 'b', 'c', 'd'] {
            assert!(glyph(&pages, c as u32, &draws).is_some());
        }
        // Full: the next glyph waits, asked for many times as a game loads
        // and drawn only once the page has grown.
        for _ in 0..100 {
            assert_eq!(glyph(&pages, 'e' as u32, &draws), None);
        }
        assert_eq!(draws.get(), 5);
        present(&pages, &mut world);
        assert_eq!(world.taken, vec![(WRAPPER, vec![FONT], (32, 64))]);
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 64)));
        let e = glyph(&pages, 'e' as u32, &draws).unwrap();
        assert_eq!(glyph(&pages, 'e' as u32, &draws), Some(e));
        assert_eq!(draws.get(), 6);
        assert_eq!((e.x, e.y), (0, 32));
        // The glyphs drawn before kept their places, and their pixels.
        let pages = pages.lock();
        assert_eq!(pages.texture(WRAPPER).unwrap().at(16, 16), b'd');
    }

    #[test]
    fn a_page_three_quarters_full_grows_at_the_next_present() {
        let pages = pages((64, 64), Some((128, 128)), false);
        let mut world = World::default();
        let draws = Cell::new(0);
        // Twelve of sixteen squares: three quarters, not past them.
        for c in 0..12 {
            glyph(&pages, 'a' as u32 + c, &draws).unwrap();
        }
        present(&pages, &mut world);
        assert!(world.taken.is_empty());
        glyph(&pages, 'z' as u32, &draws).unwrap();
        present(&pages, &mut world);
        assert_eq!(world.taken, vec![(WRAPPER, vec![FONT], (64, 128))]);
        // Once grown, it asks for no more until it fills again.
        present(&pages, &mut world);
        assert_eq!(world.taken.len(), 1);
    }

    #[test]
    fn a_page_that_cannot_grow_stops_asking() {
        // A page that keeps its size never asks.
        let pages = pages((32, 32), None, false);
        let mut world = World::default();
        let draws = Cell::new(0);
        for c in 0..5 {
            glyph(&pages, 'a' as u32 + c, &draws);
        }
        present(&pages, &mut world);
        assert!(world.taken.is_empty());
        // One whose growth fails keeps its size from then on.
        let pages = self::pages((32, 32), Some((64, 64)), false);
        let mut world = World { refuse: true, ..World::default() };
        for c in 0..5 {
            glyph(&pages, 'a' as u32 + c, &draws);
        }
        present(&pages, &mut world);
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 32)));
        world.refuse = false;
        pages.lock().want_room_everywhere();
        assert_eq!(glyph(&pages, 'z' as u32, &draws), None);
        present(&pages, &mut world);
        assert!(world.taken.is_empty());
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 32)));
    }

    #[test]
    fn a_map_page_grown_at_the_main_menu_has_its_names_built_in_the_first_frame_of_a_game() {
        let pages = pages((32, 32), Some((64, 64)), true);
        let mut world = World::default();
        let draws = Cell::new(0);
        for c in 0..5 {
            glyph(&pages, 'a' as u32 + c, &draws);
        }
        // At the main menu: the page grows, the names wait for a game.
        present(&pages, &mut world);
        assert_eq!(world.taken.len(), 1);
        present(&pages, &mut world);
        assert_eq!(world.names_built, 0);
        // The first frame of a game builds them, once.
        world.in_game = true;
        present(&pages, &mut world);
        present(&pages, &mut world);
        assert_eq!(world.names_built, 1);
        // A page of the interface's fonts leaves them as they are.
        let pages = self::pages((32, 32), Some((64, 64)), false);
        for c in 0..5 {
            glyph(&pages, 'a' as u32 + c, &draws);
        }
        present(&pages, &mut world);
        assert_eq!((world.taken.len(), world.names_built), (2, 1));
    }

    /// Whether a present returns while another thread holds the pages' lock,
    /// as a font loading does; the lock is let go after `wait` either way.
    fn presents_while_held(pages: &Shared<Memory, ()>, world: &mut World, wait: Duration) -> bool {
        let held = pages.lock();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                present(pages, world);
                done.send(()).ok();
            });
            let returned = finished.recv_timeout(wait).is_ok();
            drop(held);
            returned
        })
    }

    #[test]
    fn a_present_with_nothing_to_do_does_not_wait_on_the_pages() {
        let pages = pages((32, 32), Some((64, 64)), true);
        let mut world = World::default();
        let draws = Cell::new(0);
        glyph(&pages, 'a' as u32, &draws);
        // The glyph's mip levels are due: that present takes the lock.
        present(&pages, &mut world);
        assert!(presents_while_held(&pages, &mut world, Duration::from_secs(5)));
        // A page that wants room waits for the font holding the lock.
        for c in 0..5 {
            glyph(&pages, 'b' as u32 + c, &draws);
        }
        assert!(!presents_while_held(&pages, &mut world, Duration::from_millis(200)));
        assert_eq!(world.taken.len(), 1);
        // Names due at the main menu are looked at every frame, without the
        // lock.
        assert!(presents_while_held(&pages, &mut world, Duration::from_secs(5)));
        assert_eq!(world.names_built, 0);
    }

    #[test]
    fn mip_levels_are_made_once_after_glyphs_are_written() {
        let pages = pages((64, 64), None, false);
        let mut world = World::default();
        let draws = Cell::new(0);
        glyph(&pages, 'a' as u32, &draws);
        glyph(&pages, 'b' as u32, &draws);
        present(&pages, &mut world);
        present(&pages, &mut world);
        assert_eq!(pages.lock().texture(WRAPPER).unwrap().mips.get(), 1);
        // A glyph already drawn writes nothing.
        glyph(&pages, 'a' as u32, &draws);
        present(&pages, &mut world);
        assert_eq!(pages.lock().texture(WRAPPER).unwrap().mips.get(), 1);
    }

    #[test]
    fn a_page_grows_for_every_font_that_draws_from_it_and_goes_with_its_texture() {
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        let draws = Cell::new(0);
        pages.lock().draws_from(FONT + 8, WRAPPER, Tone::Dark);
        pages.lock().draws_from(FONT + 16, WRAPPER, Tone::Light);
        pages.lock().forget(FONT + 16);
        // Light and dark glyphs of one character are glyphs of their own.
        let light = glyph(&pages, 'a' as u32, &draws).unwrap();
        let dark = pages.lock().glyph(FONT + 8, 'a' as u32, square(&draws)).unwrap();
        assert_ne!((light.x, light.y), (dark.x, dark.y));
        pages.lock().want_room_everywhere();
        present(&pages, &mut world);
        assert_eq!(world.taken, vec![(WRAPPER, vec![FONT, FONT + 8], (32, 64))]);
        // The game destroyed the page: its fonts draw from nothing.
        pages.lock().destroyed(WRAPPER);
        assert_eq!(pages.lock().owner(FONT), None);
        assert_eq!(glyph(&pages, 'b' as u32, &draws), None);
    }

    #[test]
    fn deferred_own_glyphs_backfill_across_main_thread_growth_and_respect_forget_and_destroy() {
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        let draws = Cell::new(0);
        // Fill all 4 slots in the committed 32x32 page.
        {
            let mut guard = pages.lock();
            for c in 0..4u32 {
                guard.glyph_in(WRAPPER, 'a' as u32 + c, Tone::Light, square(&draws)).unwrap();
            }
            // Second font shares the committed page and defers 6 glyphs (needs
            // two growth steps: 32x32 -> 32x64 (4 more slots) -> 64x64).
            let second = FONT + 8;
            let third = FONT + 16;
            guard.draws_from(second, WRAPPER, Tone::Dark);
            guard.draws_from(third, WRAPPER, Tone::Dark);
            assert_eq!(guard.glyph_in_strict(WRAPPER, 'e' as u32, Tone::Dark, square(&draws)), Err(DrawError::NoRoom));
            guard.defer_own_glyphs(
                WRAPPER,
                second,
                Tone::Dark,
                vec![(b'e', 'e' as u32), (b'f', 'f' as u32), (b'g', 'g' as u32), (b'h', 'h' as u32), (b'i', 'i' as u32), (b'j', 'j' as u32)],
            );
            guard.defer_own_glyphs(WRAPPER, third, Tone::Dark, vec![(b'z', 'z' as u32)]);
            // Forgetting `third` before present drops its deferred backfill.
            guard.forget(third);
        }

        // First present grows 32x32 -> 32x64 and backfills the first 4 glyphs;
        // the remaining 2 stay pending and keep GROW armed for the next frame.
        present_with(&pages, &mut world, square(&draws));
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 64)));
        assert_eq!(world.updated_own.len(), 1);
        assert_eq!(world.updated_own[0].0, FONT + 8);
        assert_eq!(world.updated_own[0].1.iter().map(|&(b, _)| b).collect::<Vec<_>>(), vec![b'e', b'f', b'g', b'h']);

        // Second present grows 32x64 -> 64x64 and backfills the last 2 glyphs.
        present_with(&pages, &mut world, square(&draws));
        assert_eq!(pages.lock().size(WRAPPER), Some((64, 64)));
        assert_eq!(world.updated_own.len(), 2);
        assert_eq!(world.updated_own[1].1.iter().map(|&(b, _)| b).collect::<Vec<_>>(), vec![b'i', b'j']);
        assert!(pages.lock().pages.pages[&WRAPPER].0.pending_own.is_empty());

        // Destroying the wrapper clears any remaining pending entries cleanly.
        {
            let mut guard = pages.lock();
            guard.destroyed(WRAPPER);
            assert_eq!(guard.owner(FONT + 8), None);
        }
    }

    #[test]
    fn a_page_starts_at_a_quarter_and_doubles() {
        let max = (16384, 16384);
        // Taller first, then wider, until it is as large as it may be.
        assert_eq!(grown((768, 768), max), Some((768, 1536)));
        assert_eq!(grown((768, 1536), max), Some((1536, 1536)));
        assert_eq!(grown((16384, 8192), max), Some((16384, 16384)));
        assert_eq!(grown((16384, 16384), max), None);
        // Up to the device's largest, then the other way.
        assert_eq!(grown((768, 768), (8192, 1000)), Some((768, 1000)));
        assert_eq!(grown((768, 1000), (8192, 1000)), Some((1536, 1000)));
        assert_eq!(grown((8192, 1000), (8192, 1000)), None);
    }

    #[test]
    fn transient_upload_and_grow_failures_neither_leak_atlas_nor_permanently_lock_growth() {
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        let draws = Cell::new(0);

        // Simulate transient device loss during 100 repeated glyph queries:
        // atlas space must roll back every time so all 4 slots remain usable.
        pages.lock().pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_put = true;
        for _ in 0..100 {
            assert_eq!(glyph(&pages, 'a' as u32, &draws), None);
        }
        assert_eq!(pages.lock().pages.pages[&WRAPPER].0.atlas.claimed(), 0.0);
        assert!(!pages.lock().pages.pages[&WRAPPER].0.wants_room);

        // Recover upload; all 4 slots still fit starting at (0, 0).
        pages.lock().pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_put = false;
        let first = glyph(&pages, 'a' as u32, &draws).unwrap();
        assert_eq!((first.x, first.y), (0, 0));
        for c in 1..4 {
            assert!(glyph(&pages, 'a' as u32 + c, &draws).is_some());
        }

        // A transient grow failure must NOT permanently clear `max` or trap 'e'
        // in `waiting` — once the device recovers, subsequent presents retry
        // automatically without any external trigger.
        pages.lock().pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_grow = true;
        assert_eq!(glyph(&pages, 'e' as u32, &draws), None);
        present(&pages, &mut world);
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 32)));
        assert!(pages.lock().pages.pages[&WRAPPER].0.max.is_some());

        // Recover texture allocation: after the 1-frame backoff ticks down,
        // `present` automatically retries growth and 'e' draws cleanly.
        pages.lock().pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_grow = false;
        present(&pages, &mut world);
        present(&pages, &mut world);
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 64)));
        assert!(glyph(&pages, 'e' as u32, &draws).is_some());
    }

    #[test]
    fn strict_glyph_reports_upload_failure_and_uncommitted_page_grows_without_owners() {
        let mut p: Pages<Memory, ()> = Pages::default();
        p.add(WRAPPER, Made { texture: Memory::new((32, 32)), size: (32, 32), max: Some((64, 64)), name: "f".into(), map: false }, ());
        let draws = Cell::new(0);

        // Upload failure surfaces as DrawError::Upload in strict mode without caching None.
        p.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_put = true;
        assert_eq!(p.glyph_in_strict(WRAPPER, 'a' as u32, Tone::Light, square(&draws)), Err(DrawError::Upload));
        p.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_put = false;

        // Fill all 4 16x16 slots in the 32x32 uncommitted page (no owners registered yet).
        for c in 0..4u32 {
            assert!(p.glyph_in_strict(WRAPPER, 'a' as u32 + c, Tone::Light, square(&draws)).unwrap().is_some());
        }
        assert_eq!(p.glyph_in_strict(WRAPPER, 'e' as u32, Tone::Light, square(&draws)), Err(DrawError::NoRoom));
        assert!(p.can_grow(WRAPPER));
        p.grow_uncommitted(WRAPPER).unwrap();
        assert_eq!(p.size(WRAPPER), Some((32, 64)));
        assert!(p.glyph_in_strict(WRAPPER, 'e' as u32, Tone::Light, square(&draws)).unwrap().is_some());
    }

    #[test]
    fn deferred_own_glyphs_retry_after_transient_grow_and_upload_failures() {
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        let draws = Cell::new(0);
        {
            let mut guard = pages.lock();
            for c in 0..4u32 {
                assert!(guard.glyph_in(WRAPPER, 'a' as u32 + c, Tone::Light, square(&draws)).unwrap().is_some());
            }
            guard.defer_own_glyphs(WRAPPER, FONT, Tone::Light, vec![(b'e', 'e' as u32)]);
            guard.pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_grow = true;
        }
        // Transient grow failure arms backoff and preserves pending own-glyphs.
        present_with(&pages, &mut world, square(&draws));
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 32)));
        assert!(world.updated_own.is_empty());
        assert!(!pages.lock().pages.pages[&WRAPPER].0.pending_own.is_empty());

        // Recover growth, but simulate transient upload failure during backfill.
        {
            let mut guard = pages.lock();
            let tex = &mut guard.pages.pages.get_mut(&WRAPPER).unwrap().0.texture;
            tex.fail_grow = false;
            tex.fail_put = true;
        }
        // Frame 1 ticks down the grow cooldown from 1 -> 0 without growing yet.
        present_with(&pages, &mut world, square(&draws));
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 32)));
        // Frame 2 grows 32x32 -> 32x64, then hits `DrawError::Upload` during backfill,
        // arming a 1-frame backoff while keeping 'e' pending.
        present_with(&pages, &mut world, square(&draws));
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 64)));
        assert!(world.updated_own.is_empty());
        assert_eq!(pages.lock().pages.pages[&WRAPPER].0.grow_backoff, 1);
        assert_eq!(pages.lock().pages.pages[&WRAPPER].0.grow_cooldown, 1);

        // Recover upload: Frame 3 must observe the full 1-frame backoff before
        // retrying backfill; Frame 4 backfills 'e', resets `grow_backoff` to 0,
        // and clears `GROW`.
        pages.lock().pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_put = false;
        present_with(&pages, &mut world, square(&draws));
        assert!(world.updated_own.is_empty(), "backfill must wait the full 1-frame cooldown");
        present_with(&pages, &mut world, square(&draws));
        assert_eq!(world.updated_own.len(), 1);
        assert_eq!(world.updated_own[0].1[0].0, b'e');
        assert_eq!(pages.lock().pages.pages[&WRAPPER].0.grow_backoff, 0);
        assert_eq!(pages.lock().pages.pages[&WRAPPER].0.grow_cooldown, 0);
        assert_eq!(pages.due.load(std::sync::atomic::Ordering::Acquire) & super::GROW, 0);
    }

    #[test]
    fn drain_pending_own_completes_multi_step_growth_in_one_call_and_stops_on_cooldown() {
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        let draws = Cell::new(0);
        {
            let mut guard = pages.lock();
            for c in 0..4u32 {
                guard.glyph_in(WRAPPER, 'a' as u32 + c, Tone::Light, square(&draws)).unwrap();
            }
            // 6 deferred glyphs require two growth steps (32x32 -> 32x64 -> 64x64).
            guard.defer_own_glyphs(
                WRAPPER,
                FONT,
                Tone::Dark,
                vec![(b'e', 'e' as u32), (b'f', 'f' as u32), (b'g', 'g' as u32), (b'h', 'h' as u32), (b'i', 'i' as u32), (b'j', 'j' as u32)],
            );
        }
        drain_pending_own_with(&pages, &mut world, square(&draws));
        assert_eq!(pages.lock().size(WRAPPER), Some((64, 64)));
        assert_eq!(world.updated_own.iter().map(|(_, g)| g.len()).sum::<usize>(), 6);
        assert!(pages.lock().pages.pages[&WRAPPER].0.pending_own.is_empty());
        assert_eq!(pages.due.load(std::sync::atomic::Ordering::Acquire) & super::GROW, 0);
    }

    struct FakeLoadHost {
        wants_system: bool,
        tone: Tone,
        initial_size: (u32, u32),
        max_size: Option<(u32, u32)>,
        glyph_side: u16,
        fail_create: bool,
        fail_tone: bool,
        fail_scale: bool,
        fail_upload: bool,
        fail_grow: bool,
        fail_commit: bool,
        extra_defer_byte: Option<u8>,
        shared_calls: Vec<bool>,
        committed_sizes: Vec<(u32, u32)>,
        finished_sizes: Vec<(u32, u32)>,
        finished_scales: Vec<Option<i32>>,
        prepared_counts: Vec<usize>,
        deferred_counts: Vec<usize>,
    }

    impl FakeLoadHost {
        fn system(initial_size: (u32, u32), max_size: Option<(u32, u32)>) -> Self {
            Self {
                wants_system: true,
                tone: Tone::Light,
                initial_size,
                max_size,
                glyph_side: 4,
                fail_create: false,
                fail_tone: false,
                fail_scale: false,
                fail_upload: false,
                fail_grow: false,
                fail_commit: false,
                extra_defer_byte: None,
                shared_calls: Vec::new(),
                committed_sizes: Vec::new(),
                finished_sizes: Vec::new(),
                finished_scales: Vec::new(),
                prepared_counts: Vec::new(),
                deferred_counts: Vec::new(),
            }
        }

        fn original() -> Self {
            Self { wants_system: false, ..Self::system((64, 64), Some((128, 128))) }
        }
    }

    impl LoadHost<Memory, ()> for FakeLoadHost {
        type Commit = ();
        type Scale = i32;

        fn wants_system(&self) -> bool {
            self.wants_system
        }

        fn on_shared_system(&mut self, _with: &(), wanted_system: bool) {
            self.shared_calls.push(wanted_system);
        }

        fn create_page(&mut self) -> eu4_harmony_core_base::Result<CreatedPage<Memory, (), ()>> {
            if self.fail_create {
                return Err("device unavailable".into());
            }
            let mut texture = Memory::new(self.initial_size);
            texture.fail_put = self.fail_upload;
            texture.fail_grow = self.fail_grow;
            Ok(CreatedPage { made: Made { texture, size: self.initial_size, max: self.max_size, name: "test".into(), map: false }, with: (), commit: () })
        }

        fn tone_for(&mut self, _with: &()) -> eu4_harmony_core_base::Result<Tone> {
            if self.fail_tone {
                return Err("font color unreadable".into());
            }
            Ok(self.tone)
        }

        fn plan_scale(&mut self, _with: &()) -> eu4_harmony_core_base::Result<i32> {
            if self.fail_scale {
                return Err("bad line height".into());
            }
            Ok(18)
        }

        fn draw(&mut self, _with: &(), scalar: u32, _tone: Tone) -> Option<Drawn> {
            if self.extra_defer_byte.is_some_and(|b| eu4_harmony_core_native::game_text::char_at(&[b]).0 as u32 == scalar) {
                return None;
            }
            let side = self.glyph_side;
            let pixels = vec![(scalar & 0xff) as u8; (side as usize) * (side as usize) * 4];
            Some(Drawn { glyph: Glyph { width: side, height: side, advance: side as i16, ..Glyph::default() }, pixels })
        }

        fn commit_page(&mut self, _texture: &Memory, size: (u32, u32), _commit: ()) -> eu4_harmony_core_base::Result<()> {
            if self.fail_commit {
                return Err("wrapper read fault".into());
            }
            self.committed_sizes.push(size);
            Ok(())
        }

        fn finish_font(
            &mut self,
            _with: &mut (),
            _tone: Tone,
            size: (u32, u32),
            scale: Option<i32>,
            prepared: &[Option<Glyph>; 256],
            deferred: &mut Vec<(u8, u32)>,
        ) {
            if let Some(missing_byte) = self.extra_defer_byte {
                if prepared[b'?' as usize].is_none() && deferred.iter().any(|&(b, _)| b == b'?') && !deferred.iter().any(|&(b, _)| b == missing_byte) {
                    deferred.push((missing_byte, '?' as u32));
                }
            }
            self.finished_sizes.push(size);
            self.finished_scales.push(scale);
            self.prepared_counts.push(prepared.iter().filter(|g| g.is_some()).count());
            self.deferred_counts.push(deferred.len());
        }
    }

    #[test]
    fn load_font_shared_wrapper_follows_first_font_and_resets_on_destroy() {
        let mut pages = Pages::<Memory, ()>::default();
        let mut orig = FakeLoadHost::original();
        assert_eq!(pages.load_font(1, WRAPPER, &mut orig).unwrap(), LoadOutcome::KeptOriginal);
        let mut sys = FakeLoadHost::system((128, 128), Some((256, 256)));
        assert_eq!(pages.load_font(2, WRAPPER, &mut sys).unwrap(), LoadOutcome::FollowedOriginal);
        assert!(sys.committed_sizes.is_empty());

        // Destroying the original wrapper allows a reused wrapper address to become a system page.
        pages.destroyed(WRAPPER);
        assert_eq!(pages.load_font(3, WRAPPER, &mut sys).unwrap(), LoadOutcome::LoadedSystem);
        assert_eq!(sys.committed_sizes, [(128, 128)]);

        // A later font preferring original follows the committed system page.
        let mut orig2 = FakeLoadHost::original();
        assert_eq!(pages.load_font(4, WRAPPER, &mut orig2).unwrap(), LoadOutcome::LoadedSystem);
        assert_eq!(orig2.shared_calls, [false]);
        assert!(orig2.committed_sizes.is_empty());
        assert_eq!(orig2.finished_sizes, [(128, 128)]);
    }

    #[test]
    fn load_font_grows_fresh_uncommitted_page_and_defers_overflow_on_shared_committed_page() {
        let shared = Shared::<Memory, ()>::default();
        // ~219 printable Win-1252 glyphs at 8x8 (+1 px atlas gutter) need ~17,700 px²
        // (> 128x128 = 16,384, <= 128x256 = 32,768), so a fresh 64x64 page grows uncommitted to 128x256.
        let mut first = FakeLoadHost::system((64, 64), Some((512, 512)));
        first.glyph_side = 8;
        assert_eq!(shared.lock().load_font(1, WRAPPER, &mut first).unwrap(), LoadOutcome::LoadedSystem);
        assert_eq!(first.committed_sizes, [(128, 256)], "fresh page must grow uncommitted before committing once");
        assert_eq!(first.deferred_counts, [0]);

        // Fill the committed 128x256 page until no more 8x8 glyphs fit (simulating
        // CJK glyphs already drawn before a second font loads on the shared wrapper).
        let mut scalar = 0x4e00u32;
        while shared
            .lock()
            .glyph(1, scalar, |_, s, _| Some(Drawn { glyph: Glyph { width: 8, height: 8, advance: 8, ..Glyph::default() }, pixels: vec![s as u8; 8 * 8 * 4] }))
            .is_some()
        {
            scalar += 1;
        }

        // Second font in Dark tone shares the full committed 128x256 page,
        // so Win-1252 glyphs (including '?' and an extra missing slot) defer to main-thread growth.
        let mut second = FakeLoadHost::system((64, 64), Some((512, 512)));
        second.tone = Tone::Dark;
        second.glyph_side = 8;
        second.extra_defer_byte = Some(0x8a);
        assert_eq!(shared.lock().load_font(2, WRAPPER, &mut second).unwrap(), LoadOutcome::LoadedSystem);
        assert!(second.committed_sizes.is_empty(), "shared page must not swap textures on the loading thread");
        assert_eq!(second.finished_sizes, [(128, 256)]);
        assert!(second.deferred_counts[0] > 0);
        let expected_backfill = second.deferred_counts[0];

        let mut world = World::default();
        drain_pending_own_with(&shared, &mut world, |_, scalar, _| {
            Some(Drawn { glyph: Glyph { width: 8, height: 8, advance: (scalar & 0x7f) as i16, ..Glyph::default() }, pixels: vec![scalar as u8; 8 * 8 * 4] })
        });
        let font2_updates: Vec<(u8, Glyph)> = world.updated_own.iter().filter(|(f, _)| *f == 2).flat_map(|(_, g)| g.iter().copied()).collect();
        assert_eq!(font2_updates.len(), expected_backfill);
        let q_glyph = font2_updates.iter().find(|&&(b, _)| b == b'?').expect("deferred '?' must be backfilled").1;
        let missing_updates: Vec<Glyph> = font2_updates.iter().filter(|&&(b, _)| b == 0x8a).map(|&(_, g)| g).collect();
        assert_eq!(missing_updates, vec![q_glyph], "missing Win-1252 slot 0x8a must be backfilled once with '?' glyph");
        assert!(shared.lock().pages.pages[&WRAPPER].0.pending_own.is_empty());
    }

    #[test]
    fn load_font_rolls_back_fresh_failures_to_original_but_keeps_shared_pages_live() {
        for (idx, mut host) in [
            {
                let mut h = FakeLoadHost::system((128, 128), None);
                h.fail_create = true;
                h
            },
            {
                let mut h = FakeLoadHost::system((128, 128), None);
                h.fail_tone = true;
                h
            },
            {
                let mut h = FakeLoadHost::system((128, 128), None);
                h.fail_scale = true;
                h
            },
            {
                let mut h = FakeLoadHost::system((128, 128), None);
                h.fail_upload = true;
                h
            },
            {
                // Fresh non-growable page too small for all Win-1252 glyphs fails during prefill.
                let mut h = FakeLoadHost::system((64, 64), None);
                h.glyph_side = 8;
                h
            },
            {
                // Fresh growable page whose uncommitted texture growth fails during prefill.
                let mut h = FakeLoadHost::system((64, 64), Some((128, 256)));
                h.glyph_side = 8;
                h.fail_grow = true;
                h
            },
            {
                let mut h = FakeLoadHost::system((128, 128), None);
                h.fail_commit = true;
                h
            },
        ]
        .into_iter()
        .enumerate()
        {
            let mut pages = Pages::<Memory, ()>::default();
            let wrapper = WRAPPER + idx * 0x10;
            assert!(pages.load_font(10 + idx, wrapper, &mut host).is_err(), "case {idx} must fail");
            assert!(pages.with(wrapper).is_none(), "case {idx} must roll back fresh page");
            let mut follower = FakeLoadHost::system((128, 128), None);
            assert_eq!(
                pages.load_font(20 + idx, wrapper, &mut follower).unwrap(),
                LoadOutcome::FollowedOriginal,
                "case {idx} must mark wrapper original so later fonts do not replace the bitmap underneath"
            );
        }

        // On an already-committed shared page, a scale-plan or upload failure logs and keeps going
        // so finish_font still runs to clear stale .fnt UVs.
        let mut pages = Pages::<Memory, ()>::default();
        let mut first = FakeLoadHost::system((128, 128), Some((256, 256)));
        assert_eq!(pages.load_font(1, WRAPPER, &mut first).unwrap(), LoadOutcome::LoadedSystem);

        pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_put = true;
        let mut second = FakeLoadHost::system((128, 128), Some((256, 256)));
        second.tone = Tone::Dark;
        second.fail_scale = true;
        assert_eq!(pages.load_font(2, WRAPPER, &mut second).unwrap(), LoadOutcome::LoadedSystem);
        assert_eq!(second.finished_sizes, [(128, 128)]);
        assert_eq!(second.finished_scales, [None]);
        assert_eq!(pages.owner(2), Some((WRAPPER, Tone::Dark)));
    }

    #[test]
    fn clear_drops_remaining_pages_and_owners() {
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut guard = pages.lock();
        assert_eq!(guard.owner(FONT), Some((WRAPPER, Tone::Light)));
        assert_eq!(guard.clear(), 1);
        assert_eq!(guard.owner(FONT), None);
        assert_eq!(guard.clear(), 0);
    }

    #[test]
    fn overflowed_map_page_skips_rasterizing_further_glyphs_until_growth() {
        let pages = pages((48, 16), Some((48, 64)), true);
        let drawn_calls = Cell::new(0u32);
        let draw_glyph = square(&drawn_calls);
        // Fill 48x16 with three 15x15 glyphs (16x16 each with 1px padding).
        assert!(pages.lock().glyph(FONT, 'A' as u32, &draw_glyph).is_some());
        assert!(pages.lock().glyph(FONT, 'B' as u32, &draw_glyph).is_some());
        assert!(pages.lock().glyph(FONT, 'C' as u32, &draw_glyph).is_some());
        assert_eq!(drawn_calls.get(), 3);
        // First overflow discovers NoRoom and marks wants_room + waiting.
        assert!(pages.lock().glyph(FONT, 'D' as u32, &draw_glyph).is_none());
        assert_eq!(drawn_calls.get(), 4);
        // Subsequent distinct glyphs before Present skip calling draw_glyph entirely.
        assert!(pages.lock().glyph(FONT, 'E' as u32, &draw_glyph).is_none());
        assert!(pages.lock().glyph(FONT, 'F' as u32, &draw_glyph).is_none());
        assert_eq!(drawn_calls.get(), 4, "further overflowed map glyphs must not rasterize and discard");
        // After Present grows 48x16 -> 48x32, all three deferred glyphs draw cleanly.
        let mut world = World { in_game: true, ..Default::default() };
        present_with(&pages, &mut world, |_, _, _| None);
        assert_eq!(world.names_built, 1);
        assert!(pages.lock().glyph(FONT, 'D' as u32, &draw_glyph).is_some());
        assert!(pages.lock().glyph(FONT, 'E' as u32, &draw_glyph).is_some());
        assert!(pages.lock().glyph(FONT, 'F' as u32, &draw_glyph).is_some());
        assert_eq!(drawn_calls.get(), 7);
    }

    #[test]
    fn glyph_or_grow_grows_overflowed_page_inline_including_waiting_glyphs() {
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        let draws = Cell::new(0);
        // Fill all 4 16x16 slots on the 32x32 page (e.g. from main text in the same frame).
        for c in ['a', 'b', 'c', 'd'] {
            assert!(glyph(&pages, c as u32, &draws).is_some());
        }
        // Main text asks for 'e' before Present: hits NoRoom and records 'e' in `waiting`.
        assert_eq!(glyph(&pages, 'e' as u32, &draws), None);
        // Button text now asks for 'e' and a brand-new 'f' in the same frame before Present:
        // `glyph_or_grow` synchronously grows 32x32 -> 32x64, clears `waiting`, and returns real glyphs.
        let e = pages.lock().glyph_or_grow(FONT, 'e' as u32, &mut world, square(&draws)).unwrap();
        let f = pages.lock().glyph_or_grow(FONT, 'f' as u32, &mut world, square(&draws)).unwrap();
        assert_eq!((e.x, e.y), (0, 32));
        assert_eq!((f.x, f.y), (16, 32));
        assert_eq!(world.taken, vec![(WRAPPER, vec![FONT], (32, 64))]);
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 64)));
        // Preserved earlier glyphs and pixels.
        assert_eq!(pages.lock().texture(WRAPPER).unwrap().at(16, 16), b'd');
        // Subsequent Present must NOT double-grow the page, only finalize mips cleanly.
        present(&pages, &mut world);
        assert_eq!(world.taken.len(), 1);
        assert_eq!(pages.lock().texture(WRAPPER).unwrap().mips.get(), 1);
    }

    #[test]
    fn glyph_or_grow_handles_transient_permanent_upload_and_missing_failures() {
        // 1. Transient growth failure arms cooldown and avoids spinning until recovery.
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        let draws = Cell::new(0);
        for c in 0..4u32 {
            assert!(glyph(&pages, 'a' as u32 + c, &draws).is_some());
        }
        pages.lock().pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_grow = true;
        assert_eq!(pages.lock().glyph_or_grow(FONT, 'e' as u32, &mut world, square(&draws)), None);
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 32)));
        assert_eq!(pages.lock().pages.pages[&WRAPPER].0.grow_cooldown, 1);
        // Calling again while in cooldown returns None without escalating backoff.
        assert_eq!(pages.lock().glyph_or_grow(FONT, 'e' as u32, &mut world, square(&draws)), None);
        assert_eq!(pages.lock().pages.pages[&WRAPPER].0.grow_backoff, 1);

        // Recover and tick down cooldown via Present; next Present grows and 'e' succeeds.
        pages.lock().pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_grow = false;
        present(&pages, &mut world);
        present(&pages, &mut world);
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 64)));
        assert!(pages.lock().glyph_or_grow(FONT, 'e' as u32, &mut world, square(&draws)).is_some());

        // 2. Permanent growth failure clears `max` and stops growing.
        let pages = self::pages((32, 32), Some((64, 64)), false);
        let mut world = World { refuse: true, ..World::default() };
        for c in 0..4u32 {
            assert!(glyph(&pages, 'a' as u32 + c, &draws).is_some());
        }
        assert_eq!(pages.lock().glyph_or_grow(FONT, 'e' as u32, &mut world, square(&draws)), None);
        assert_eq!(pages.lock().pages.pages[&WRAPPER].0.max, None);

        // 3. Upload failure and missing glyph return None without growing.
        let pages = self::pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        pages.lock().pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_put = true;
        assert_eq!(pages.lock().glyph_or_grow(FONT, 'a' as u32, &mut world, square(&draws)), None);
        assert!(world.taken.is_empty());
        pages.lock().pages.pages.get_mut(&WRAPPER).unwrap().0.texture.fail_put = false;
        assert_eq!(pages.lock().glyph_or_grow(FONT, 'a' as u32, &mut world, |_, _, _| None), None);
        assert!(world.taken.is_empty());
    }

    #[test]
    fn glyph_or_grow_performs_multi_step_growth_for_oversized_glyph_and_defers_map_names() {
        let pages = pages((16, 16), Some((64, 64)), true);
        let mut world = World { in_game: true, ..World::default() };
        // A 31x31 glyph (32x32 with 1px padding) needs two doublings: 16x16 -> 16x32 -> 32x32.
        let big = |_: &(), scalar: u32, _| {
            Some(Drawn { glyph: Glyph { width: 31, height: 31, advance: 32, ..Glyph::default() }, pixels: vec![scalar as u8; 31 * 31 * 4] })
        };
        let g = pages.lock().glyph_or_grow(FONT, 'X' as u32, &mut world, big).unwrap();
        assert_eq!((g.x, g.y, g.width, g.height), (0, 0, 31, 31));
        assert_eq!(pages.lock().size(WRAPPER), Some((32, 32)));
        assert_eq!(world.taken.len(), 2);
        // Map-name rebuild stays deferred until Present rather than running inline during layout.
        assert_eq!(world.names_built, 0);
        present(&pages, &mut world);
        assert_eq!(world.names_built, 1);
    }

    #[test]
    fn glyph_or_grow_respects_max_grow_steps_without_wasted_extra_growth() {
        // 4 doublings from 16x16 reach 64x64 (16x32 -> 32x32 -> 32x64 -> 64x64).
        // A 63x63 glyph (64x64 with 1px padding) fits after exactly 4 doublings.
        let pages = pages((16, 16), Some((256, 256)), false);
        let mut world = World::default();
        let fits_at_4 = |_: &(), scalar: u32, _| {
            Some(Drawn { glyph: Glyph { width: 63, height: 63, advance: 64, ..Glyph::default() }, pixels: vec![scalar as u8; 63 * 63 * 4] })
        };
        let g = pages.lock().glyph_or_grow(FONT, 'A' as u32, &mut world, fits_at_4).unwrap();
        assert_eq!((g.width, g.height), (63, 63));
        assert_eq!(world.taken.len(), 4);
        assert_eq!(pages.lock().size(WRAPPER), Some((64, 64)));

        // A 127x127 glyph (128x128 with 1px padding) needs 6 doublings (> MAX_GROW_STEPS=4):
        // must stop after exactly 4 growths (never perform a wasted 5th unretried growth).
        let pages = self::pages((16, 16), Some((256, 256)), false);
        let mut world = World::default();
        let too_big = |_: &(), scalar: u32, _| {
            Some(Drawn { glyph: Glyph { width: 127, height: 127, advance: 128, ..Glyph::default() }, pixels: vec![scalar as u8; 127 * 127 * 4] })
        };
        assert_eq!(pages.lock().glyph_or_grow(FONT, 'B' as u32, &mut world, too_big), None);
        assert_eq!(world.taken.len(), 4);
        assert_eq!(pages.lock().size(WRAPPER), Some((64, 64)));
    }

    #[test]
    fn glyph_or_grow_preserves_pending_own_backfill_and_ignores_unknown_fonts() {
        let pages = pages((32, 32), Some((64, 64)), false);
        let mut world = World::default();
        let draws = Cell::new(0);
        let second = FONT + 8;
        {
            let mut guard = pages.lock();
            for c in 0..4u32 {
                assert!(guard.glyph_in(WRAPPER, 'a' as u32 + c, Tone::Light, square(&draws)).unwrap().is_some());
            }
            guard.draws_from(second, WRAPPER, Tone::Dark);
            guard.defer_own_glyphs(WRAPPER, second, Tone::Dark, vec![(b'z', 'z' as u32)]);
            // Unknown / non-filled font returns None without invoking draw or game.take.
            let before_draws = draws.get();
            assert_eq!(guard.glyph_or_grow(FONT + 0x100, 'q' as u32, &mut world, square(&draws)), None);
            assert_eq!(draws.get(), before_draws);
            assert!(world.taken.is_empty());
        }
        // Inline growth expands 32x32 -> 32x64 for the button glyph, while leaving
        // GROW armed so the next Present backfills `pending_own` without double-growing.
        assert!(pages.lock().glyph_or_grow(FONT, 'e' as u32, &mut world, square(&draws)).is_some());
        assert_eq!(world.taken.len(), 1);
        assert!(world.updated_own.is_empty());
        present_with(&pages, &mut world, square(&draws));
        assert_eq!(world.taken.len(), 1, "Present must not double-grow after inline growth");
        assert_eq!(world.updated_own.len(), 1);
        assert_eq!(world.updated_own[0].0, second);
        assert_eq!(world.updated_own[0].1[0].0, b'z');
    }
}
