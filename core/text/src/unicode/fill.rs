//! Glyphs from system fonts in the game's font pages
//! (ADR game-text-in-system-fonts): every character the game draws. A font
//! draws from one page texture, which the game reads from the page's wrapper at
//! every draw, so the framework gives a page a new texture of its own, where
//! every character is drawn from the system font and the font's own glyphs are
//! replaced. A glyph is drawn into it before its first use: the font's
//! Windows-1252 characters as it loads, the rest the first time they are
//! needed (docs/game/interface/font-textures.md). Interface pages draw white
//! ink (tinted by the game at draw time); map pages draw fixed dark ink and,
//! when `map_outline` is enabled, a fixed outline profile (`outline`).
//!
//! A page starts small and grows as it fills (ADR font-pages-grow): a page
//! three quarters full, or without room for a glyph, gets a texture twice as
//! large at the next frame the main thread presents ([`grow_pages`]), its
//! glyphs copied to where they were. Which glyphs a page holds, which wait
//! and when it grows is kept by [`pages`]; this module gives it Direct3D
//! ([`PageTexture`]) and the game's fonts ([`InGame`]). The game keeps what
//! it lays out with glyphs' places in fractions of the page's size, so every
//! font drawing from the page lays its text out again: its cached text is
//! dropped. A glyph without room until then shows as '?' for that frame in
//! main text, whereas button and tooltip layout (`0x1596660` / `0x159ec30`)
//! grows the page synchronously on the OS main thread (outside an active scene
//! or prepared draw) so cached button textures do not retain '?'. The names on
//! the map keep their glyphs' places too: when a map font's page grows, the
//! map builds them again in a game.
//!
//! The game stretches a font's glyphs by the interface scale, with a linear
//! filter, so an interface font's glyphs are drawn that many times larger and
//! its scale divided to match: they reach the window a texel to a pixel, as
//! sharp as the system font draws them ([`density`]).
//!
//! Fonts with lines taller than 48 pixels are the map's and draw in the map
//! font, inside the fixed map outline when the player keeps it (`outline`);
//! framework fonts ([`framework_fonts`]) in the system font
//! of their own kind, such as the game console's; the rest in the heading
//! font or the body text font, as their names say ([`kind`]). Light text and dark text get glyphs of their
//! own (`tone`): the fonts that load one page may draw in either, as
//! `vic_18` in white and `vic_18_black` in black do, so a page holds a
//! character's glyph in each tone its fonts draw in ([`shown`]). Pages live
//! in video memory,
//! like the game's own textures, which only Direct3D 9Ex keeps across a
//! device reset; on a plain Direct3D 9 device nothing is filled. They are
//! written through small system-memory textures: pages made dynamic and
//! locked a band at a time made Direct3D keep several copies of each, 425 MB
//! for the map's.
use super::costs;
use super::framework_fonts;
use super::glyphs::{self, Glyph};
use super::map_field::{self, Shading};
use super::map_names;
use super::outline::{self, Outline};
use super::pages::{self, CreatedPage, Drawn, Game, LoadHost, LoadOutcome, Made, Shared, Texture};
use eu4_harmony_core_base::settings;
use eu4_harmony_core_fonts::system_font::{Face, SystemFonts};
use eu4_harmony_core_fonts::tone::Tone;
use eu4_harmony_core_native::game_text;
use eu4_harmony_core_native::hooks::Call;
use eu4_harmony_core_native::memory::Memory;
use eu4_harmony_core_native::objects::{BitmapFont, TextureEntry, TextureManager};
use eu4_harmony_core_native::points::Point;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, OnceLock, RwLock};
use windows::core::Interface;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct3D9::*;

/// Releases a texture and frees its wrapper (wrapper).
const DESTROY_TEXTURE: usize = 0x16d80f0;
const MAP_LINE: i32 = 48;

/// A page's texture in video memory, on the game's device, written through
/// a system-memory texture.
pub struct PageTexture {
    device: IDirect3DDevice9,
    texture: IDirect3DTexture9,
    /// The system-memory texture glyphs are written through, and its size.
    staging: Option<(u32, u32, IDirect3DTexture9)>,
    /// The page has mip levels, which the card makes from its first.
    mips: bool,
}

// Pages are made only on a device made multithreaded (see `device`), which
// takes its lock in each call, so any thread that draws text may fill one.
unsafe impl Send for PageTexture {}

impl Texture for PageTexture {
    /// Writes a glyph's pixels through a staging texture kept for the page
    /// and made larger when a glyph needs it.
    fn put(&mut self, x: u32, y: u32, width: u32, height: u32, data: &[u8]) -> eu4_harmony_core_base::Result<()> {
        if !matches!(&self.staging, Some((w, h, _)) if *w >= width && *h >= height) {
            let (w, h) = (width.next_multiple_of(64), height.next_multiple_of(64));
            self.staging = Some((w, h, staging(&self.device, w, h)?));
        }
        let (_, _, staging) = self.staging.as_ref().expect("made above");
        put(&self.device, &self.texture, staging, x, y, width, height, data).map_err(|e| e.to_string())
    }

    /// A new texture, the old one's pixels copied into it on the card.
    fn grown(&self, (width, height): (u32, u32), (to_width, to_height): (u32, u32)) -> eu4_harmony_core_base::Result<Self> {
        let texture = page_texture(&self.device, to_width, to_height, self.mips)?;
        let drawn = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
        unsafe { self.device.StretchRect(&surface(&self.texture)?, &drawn, &surface(&texture)?, &drawn, D3DTEXF_NONE) }
            .map_err(|e| format!("copying the page: {e}"))?;
        Ok(Self { device: self.device.clone(), texture, staging: self.staging.clone(), mips: self.mips })
    }

    fn make_mips(&self) {
        if self.mips {
            unsafe { self.texture.GenerateMipSubLevels() };
        }
    }
}

/// How a page's glyphs are drawn.
struct Look {
    face: Face,
    /// The colour the glyphs are drawn in.
    ink: u32,
    /// The outline drawn around them, by the page, or by the map's shader
    /// when the page holds distance fields.
    outline: Option<Outline>,
    /// The spread of the distance fields the page holds instead of colors,
    /// for the map's names (`map_field`).
    field: Option<u32>,
    /// The em size, in pixels.
    em: f32,
    /// From the top of a line to the baseline, in pixels.
    base: f32,
    /// How many pixels of the page a GUI unit takes (see [`density`]).
    density: f32,
    /// The tones its fonts have drawn in so far, for the log.
    tones: Vec<Tone>,
}

static SYSTEM: LazyLock<Option<SystemFonts>> = LazyLock::new(|| match SystemFonts::new() {
    Ok(fonts) => Some(fonts),
    Err(e) => {
        log!("fonts: DirectWrite initialization failed; falling back to original bitmap fonts: {e}");
        None
    }
});
static PAGES: LazyLock<Shared<PageTexture, Look>> = LazyLock::new(Default::default);

/// Read-mostly snapshot of filled `font -> page_wrapper` membership and the
/// live `IDirect3DDevice9` backing all system font pages. Always updated while
/// holding `PAGES.lock()` (strict lock order: `PAGES` -> `FILLED_STATE`).
/// Holding the read guard across `with_device` / `with_device_of` keeps the
/// COM reference pinned without locking `PAGES` or bumping COM refcounts on
/// the per-frame text hot path.
#[derive(Default)]
struct FilledState {
    device: Option<IDirect3DDevice9>,
    fonts: HashMap<BitmapFont, usize>,
}

// `IDirect3DDevice9` is verified `D3DCREATE_MULTITHREADED` in `device()`.
unsafe impl Send for FilledState {}
unsafe impl Sync for FilledState {}

static FILLED_STATE: LazyLock<RwLock<FilledState>> = LazyLock::new(Default::default);
static CAN_GROW_INLINE: OnceLock<fn() -> bool> = OnceLock::new();

/// Wires the predicate checked before button/tooltip layout grows a committed
/// system font page inline on the OS main thread.
pub fn set_can_grow_inline(f: fn() -> bool) {
    let _ = CAN_GROW_INLINE.set(f);
}

fn can_grow_inline() -> bool {
    CAN_GROW_INLINE.get().is_some_and(|f| f())
}

/// The largest page: glyphs' places are read as signed 16-bit numbers.
const LARGEST: u32 = 16384;

/// The texture manager's entry for `font`'s page.
fn page_entry(m: &Memory, font: BitmapFont) -> eu4_harmony_core_base::Result<(TextureManager, TextureEntry)> {
    let index = usize::try_from(font.page_index(m)?).map_err(|_| "font page index out of range")?;
    let ctx = font.context(m)?.ok_or("missing graphics context")?;
    let manager = ctx.texture_manager(m)?.ok_or("missing texture manager")?;
    let entry = manager.entries().get(m, index, eu4_harmony_core_native::containers::MOST)?.ok_or("font page index out of range")?;
    Ok((manager, entry))
}

/// The device, through the manager's renderer: a Direct3D 9Ex one, which
/// keeps pages in video memory across a reset, made multithreaded, since
/// text is drawn, and so glyphs filled in, on more threads than one.
fn device(m: &Memory, manager: TextureManager) -> eu4_harmony_core_base::Result<IDirect3DDevice9> {
    let renderer = manager.renderer(m)?.ok_or("no renderer")?;
    let raw = renderer.device(m)? as *mut c_void;
    let device = unsafe { IDirect3DDevice9::from_raw_borrowed(&raw) }.ok_or("no device")?.clone();
    device.cast::<IDirect3DDevice9Ex>().map_err(|_| "not a Direct3D 9Ex device".to_string())?;
    let mut made = D3DDEVICE_CREATION_PARAMETERS::default();
    unsafe { device.GetCreationParameters(&mut made) }.map_err(|e| format!("device creation parameters: {e}"))?;
    if made.BehaviorFlags & D3DCREATE_MULTITHREADED as u32 == 0 {
        return Err("the device is not multithreaded".into());
    }
    Ok(device)
}

/// A system-memory texture to write a page through.
fn staging(device: &IDirect3DDevice9, width: u32, height: u32) -> eu4_harmony_core_base::Result<IDirect3DTexture9> {
    let mut texture = None;
    unsafe { device.CreateTexture(width, height, 1, 0, D3DFMT_A8R8G8B8, D3DPOOL_SYSTEMMEM, &mut texture, std::ptr::null_mut()) }
        .map_err(|e| format!("staging texture: {e}"))?;
    texture.ok_or_else(|| "no staging texture".to_string())
}

/// Writes `width` × `height` pixels at (x, y) of `page`, given as rows of
/// A8R8G8B8 pixels, through `staging`, a system-memory texture at least that
/// large, from which the device copies them into the page.
#[expect(clippy::too_many_arguments, reason = "the device, the textures, a rectangle and its pixels; a struct would only rename them")]
fn put(
    device: &IDirect3DDevice9,
    page: &IDirect3DTexture9,
    staging: &IDirect3DTexture9,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    data: &[u8],
) -> windows::core::Result<()> {
    if width == 0 || height == 0 {
        return Ok(());
    }
    let row = width as usize * 4;
    let rect = RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 };
    let at = POINT { x: x as i32, y: y as i32 };
    let mut locked = D3DLOCKED_RECT::default();
    unsafe {
        staging.LockRect(0, &mut locked, &rect, 0)?;
        for n in 0..height as usize {
            let line = (locked.pBits as *mut u8).add(n * locked.Pitch as usize);
            std::ptr::copy_nonoverlapping(data.as_ptr().add(n * row), line, row);
        }
        staging.UnlockRect(0)?;
        device.UpdateSurface(&staging.GetSurfaceLevel(0)?, &rect, &page.GetSurfaceLevel(0)?, &at)
    }
}

/// A page texture's pixels.
fn surface(texture: &IDirect3DTexture9) -> eu4_harmony_core_base::Result<IDirect3DSurface9> {
    unsafe { texture.GetSurfaceLevel(0) }.map_err(|e| format!("page surface: {e}"))
}

/// An empty page texture, `width` × `height`: in video memory, and a render
/// target, so that a page that grows can be copied into its next one there;
/// with `mips`, mip levels the card makes from the first.
fn page_texture(device: &IDirect3DDevice9, width: u32, height: u32, mips: bool) -> eu4_harmony_core_base::Result<IDirect3DTexture9> {
    let mut texture = None;
    let (levels, usage) = if mips { (0, D3DUSAGE_RENDERTARGET | D3DUSAGE_AUTOGENMIPMAP) } else { (1, D3DUSAGE_RENDERTARGET) };
    unsafe {
        device
            .CreateTexture(width, height, levels, usage as u32, D3DFMT_A8R8G8B8, D3DPOOL_DEFAULT, &mut texture, std::ptr::null_mut())
            .map_err(|e| format!("page texture: {e}"))?;
        let texture = texture.ok_or("no page texture")?;
        device.ColorFill(&surface(&texture)?, std::ptr::null(), 0).map_err(|e| format!("page pixels: {e}"))?;
        Ok(texture)
    }
}

/// `D3DOK_NOAUTOGEN`: the format is there, but the card makes no mip levels
/// for it.
const NO_AUTOGEN: i32 = 0x0876_086f;

/// Whether the card makes the mip levels of a page that is a render target.
fn makes_mips(device: &IDirect3DDevice9) -> bool {
    let check = || -> windows::core::Result<bool> {
        let mut made = D3DDEVICE_CREATION_PARAMETERS::default();
        let mut mode = D3DDISPLAYMODE::default();
        unsafe {
            device.GetCreationParameters(&mut made)?;
            device.GetDisplayMode(0, &mut mode)?;
            let d3d = device.GetDirect3D()?;
            // Through the table: the success it answers with when it makes
            // none is still a success to the wrapper.
            let usage = (D3DUSAGE_RENDERTARGET | D3DUSAGE_AUTOGENMIPMAP) as u32;
            let answer =
                (d3d.vtable().CheckDeviceFormat)(d3d.as_raw(), made.AdapterOrdinal, made.DeviceType, mode.Format, usage, D3DRTYPE_TEXTURE, D3DFMT_A8R8G8B8);
            Ok(answer.is_ok() && answer.0 != NO_AUTOGEN)
        }
    };
    check().unwrap_or(false)
}

/// Bounded scratch buffer reused across map SDF glyph draws so `map_field`
/// does not allocate per glyph. Only accessed under `PAGES.lock()` and released
/// on `release_d3d9()` or after an unusually large glyph.
static FIELD_SCRATCH: std::sync::Mutex<map_field::FieldScratch> = std::sync::Mutex::new(map_field::FieldScratch::new_const());
/// Upper bound on glyph area (`width * height`) retained inside `FIELD_SCRATCH`
/// after a draw so rare oversized glyphs do not hold multi-megabyte buffers.
const MAX_RETAINED_FIELD_PIXELS: usize = 256 * 256;

/// `ink`, with the coverage as alpha, as little-endian A8R8G8B8 bytes.
fn inked_bytes(alpha: &[u8], ink: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(alpha.len() * 4);
    let [b, g, r, _] = ink.to_le_bytes();
    for &a in alpha {
        out.extend_from_slice(&[b, g, r, a]);
    }
    out
}

fn pixels_to_bytes(pixels: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len() * 4);
    for &p in pixels {
        out.extend_from_slice(&p.to_le_bytes());
    }
    out
}

/// The ink color (0x00RRGGBB) and optional outline for a system page of `kind`.
/// Interface pages use white ink so the game can tint them by `font+0x58`;
/// map pages use fixed dark ink and, when `map_outline` is enabled, the fixed
/// map outline regardless of what bitmap page any mod loaded.
fn page_style(kind: Kind, map_outline: bool) -> (u32, Option<Outline>) {
    if kind == Kind::Map {
        (outline::MAP_INK, map_outline.then(Outline::map_default))
    } else {
        (0x00ff_ffff, None)
    }
}

/// The game's record for `bitmap` drawn at (`x`, `y`) of the page, on lines
/// whose baseline is `base` pixels down.
fn record(bitmap: &eu4_harmony_core_fonts::system_font::Bitmap, (x, y): (u32, u32), base: f32) -> Glyph {
    Glyph {
        x: x as u16,
        y: y as u16,
        width: bitmap.width as u16,
        height: bitmap.height as u16,
        x_offset: bitmap.left as i16,
        y_offset: (base + bitmap.top as f32).round() as i16,
        advance: bitmap.advance.round() as i16,
        kerned: 0,
        page: 0,
    }
}

/// `scalar`'s glyph as the page draws it; None when no system font has the
/// character.
fn draw(look: &Look, scalar: u32, tone: Tone) -> Option<Drawn> {
    let fonts = SYSTEM.as_ref()?;
    let Some(face) = fonts.face_for(&look.face, scalar) else {
        log_once!("fonts: no system font in fallback chain for {:?} has U+{scalar:04X}", look.face.family);
        return None;
    };
    let mut bitmap = match fonts.rasterize(&face, scalar, look.em) {
        Ok(bitmap) => bitmap,
        Err(e) => {
            log_once!("fonts: DirectWrite rasterize failed for {:?} U+{scalar:04X} (em={}): {e}", face.family, look.em);
            return None;
        }
    };
    tone.apply(&mut bitmap.alpha);
    let drawn = bitmap.width > 0 && bitmap.height > 0;
    let (bitmap, pixels) = match (look.field, &look.outline) {
        (Some(spread), _) if drawn => {
            let mut scratch = FIELD_SCRATCH.lock().unwrap_or_else(|e| e.into_inner());
            let (out_bitmap, bytes) = map_field::field_bytes_with(&bitmap, spread, &mut scratch);
            if (out_bitmap.width as usize) * (out_bitmap.height as usize) > MAX_RETAINED_FIELD_PIXELS {
                scratch.release();
            }
            (out_bitmap, bytes)
        }
        (None, Some(outline)) if drawn => {
            let (out_bitmap, argb) = outline.around(&bitmap, look.ink);
            (out_bitmap, pixels_to_bytes(&argb))
        }
        _ => {
            let bytes = inked_bytes(&bitmap.alpha, look.ink);
            (bitmap, bytes)
        }
    };
    Some(Drawn { glyph: record(&bitmap, (0, 0), look.base), pixels })
}

/// The glyph a filled `font` draws for `scalar`, which its own table does not
/// hold: drawn into its page the first time. Null when the font is not filled
/// or no system font has the character.
pub fn glyph(font: usize, scalar: u32) -> *const Glyph {
    let glyph = PAGES.lock().glyph(font, scalar, draw);
    match glyph {
        // The page keeps what it drew for every font that draws from it; the
        // font gets the record the game reads in its glyph table, where the
        // next lookup finds it first.
        Some(g) => {
            glyphs::insert(font, scalar, g);
            glyphs::get(font, scalar)
        }
        None => std::ptr::null(),
    }
}

/// Like [`glyph`], but when called on the OS main thread outside an active
/// D3D9 scene or prepared/L1 draw pass during button/tooltip layout
/// (`0x1596660` / `0x159ec30`), grows `font`'s page synchronously on overflow
/// instead of deferring growth to the next `Present` and baking `?` into the
/// cached button texture. Off-main-thread callers (such as any un-deferred
/// simulation call) and nested-scene callers fall back to non-growing
/// [`glyph`].
pub fn glyph_growing(font: usize, scalar: u32) -> *const Glyph {
    if eu4_harmony_core_base::thread_id() != eu4_harmony_core_base::main_thread() || !can_grow_inline() {
        return glyph(font, scalar);
    }
    let m = eu4_harmony_core_native::hooked_memory();
    let found = PAGES.lock().glyph_or_grow(font, scalar, &mut InGame { m: &m }, draw);
    match found {
        Some(g) => {
            glyphs::insert(font, scalar, g);
            glyphs::get(font, scalar)
        }
        None => std::ptr::null(),
    }
}

/// Borrows the live Direct3D 9 device backing filled font pages without locking
/// `PAGES` or bumping COM reference counts. Returns `None` when `font` is not
/// filled or no device is active.
pub fn with_device_of<R>(font: BitmapFont, f: impl FnOnce(&IDirect3DDevice9) -> R) -> Option<R> {
    let state = FILLED_STATE.read().unwrap_or_else(|e| e.into_inner());
    if !state.fonts.contains_key(&font) {
        return None;
    }
    Some(f(state.device.as_ref()?))
}

/// Borrows the cached Direct3D 9 device backing system font pages without
/// calling `IDirect3DTexture9::GetDevice` (`AddRef`/`Release`).
pub fn with_device<R>(f: impl FnOnce(&IDirect3DDevice9) -> R) -> Option<R> {
    let state = FILLED_STATE.read().unwrap_or_else(|e| e.into_inner());
    Some(f(state.device.as_ref()?))
}

/// The em size and baseline that fit `face` to a line of `line` pixels,
/// scaled by `scale`. UI roles use optically calibrated 100% metrics measured
/// for `language`; map fonts use [`SystemFonts::map_optical_line_metrics`],
/// which preserves the bundled Simplified Chinese map font uncalibrated as the
/// 100% reference standard and aligns other map fonts to it.
fn metrics(
    fonts: &SystemFonts,
    face: &Face,
    kind: Kind,
    language: eu4_harmony_loc::Language,
    line: f32,
    scale: f32,
) -> eu4_harmony_core_fonts::system_font::ScaledMetrics {
    let m = if kind == Kind::Map { fonts.map_optical_line_metrics(face, language) } else { fonts.optical_line_metrics(face, language) };
    eu4_harmony_core_fonts::system_font::scaled_metrics(m, line, scale)
}

/// Whether a font with lines `line` pixels tall is one of the map's.
fn draws_the_map(line: i32) -> bool {
    line > MAP_LINE
}

/// What a font draws, which picks the system font family it draws in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Body,
    Heading,
    Map,
    /// The game console's text, in the framework font made for it.
    Console,
}

/// The game's fonts for headings, by their names in `interface/core.gfx`:
/// its fonts with lines of 20 GUI units or more, below the map's.
const HEADINGS: &[&[u8]] = &[
    b"standard_22",
    b"mapfont_small",
    b"AnimatedMapText",
    b"chat_largefont",
    b"Main_24",
    b"Main_24_black",
    b"pie_headline_20",
    b"vic_22",
    b"vic_22_black",
    b"vic_22s",
    b"vic_29",
    b"vic_29_black",
    b"vic_29s",
    b"vic_36",
    b"vic_36_black",
    b"vic_36s",
];

/// The game's fonts for body text, in `interface/core.gfx` and
/// `interface/chatfonts.gfx`: its fonts with lines of 18 GUI units or less.
const BODY: &[&[u8]] = &[
    b"ToolTip_Font",
    b"ToolTip_Font_Big",
    b"standard_18",
    b"messagelog",
    b"Main_16",
    b"Main_16_white_bold",
    b"Main_16_black",
    b"Main_16_plain",
    b"Main_14",
    b"Main_14_plain",
    b"Main_14_grey",
    b"Main_14_black",
    b"Main_14_red",
    b"Main_14_bold",
    b"Main_14_orange",
    b"Main_14_eu",
    b"garamond_14",
    b"garamond_14_bold",
    b"garamond_14_bold_orange",
    b"ledger",
    b"ledger_headline",
    b"vic_18",
    b"vic_18_black",
    b"vic_18s",
    b"vic_18_grey",
    b"Arial12",
    b"FPS_Font",
    b"null_font",
    b"standard_font",
    b"chat_input_font",
];

/// Lines a font of a name the game does not have needs to draw headings.
const HEADING_LINE: i32 = 20;

/// What the font named `name`, with lines `line` pixels tall, draws. A mod
/// that gives the game's fonts other files keeps their names, which the
/// interface asks for them by, while their lines change: the Chinese language
/// mod draws `vic_22`'s headings on 18-pixel lines, as tall as `vic_18`'s body
/// text in the game. So the name says what the font draws, and only a name
/// the game does not have goes by the line.
fn kind(name: &[u8], line: i32) -> Kind {
    if let Some(font) = framework_fonts::named(name) {
        font.kind
    } else if draws_the_map(line) {
        Kind::Map
    } else if HEADINGS.contains(&name) {
        Kind::Heading
    } else if BODY.contains(&name) || line < HEADING_LINE {
        Kind::Body
    } else {
        Kind::Heading
    }
}

/// The most pixels of a page a GUI unit takes.
const MOST_DENSE: f32 = 4.0;

/// How many pixels of its page a GUI unit of `font` takes: the interface
/// scale the font loads at, when it is above 1 (up to [`MOST_DENSE`]). The
/// game draws a font's glyphs that many times larger than their pixels, with
/// a linear filter, which blurs them; drawn that much larger, and with the
/// font's scale divided by as much ([`dense_line`]), they reach the window a
/// texel to a pixel.
fn density(m: &Memory, font: BitmapFont) -> f32 {
    let scale = font.context(m).ok().flatten().and_then(|context| context.interface_scale(m).ok());
    match scale {
        Some(s) if s > 1.0 && s.is_finite() => s.min(MOST_DENSE),
        _ => 1.0,
    }
}

/// The line height and scale for a font of lines `line` GUI units tall whose
/// glyphs are `density` times their size in GUI units: the game takes a line
/// as `(line height * scale) as i32` GUI units, so the line height grows to
/// at least `line * density` and keeps that.
fn dense_line(line: i32, density: f32) -> Option<(i32, f32)> {
    let scale = 1.0 / density;
    let least = (line as f32 * density).ceil() as i32;
    (least..least + 2).find(|&l| (l as f32 * scale) as i32 == line).map(|l| (l, scale))
}

/// Makes `font` draw from glyphs `density` times their size in GUI units.
/// Only once: a font whose scale is no longer the 1.0 it was made with keeps
/// Computes the scaled `(line_height, scale)` pair for `font` at `density`
/// without mutating game memory, so a failure rolls back before any texture swap.
fn plan_font_scale(m: &Memory, font: BitmapFont, density: f32) -> eu4_harmony_core_base::Result<Option<(i32, f32)>> {
    if density == 1.0 || font.scale(m)?.to_bits() != 1.0f32.to_bits() {
        return Ok(None);
    }
    let line = font.line_height(m)?;
    let (line, scale) = dense_line(line, density).ok_or_else(|| format!("no line height draws {line} GUI units at {density}"))?;
    Ok(Some((line, scale)))
}

fn apply_font_scale(font: BitmapFont, plan: Option<(i32, f32)>) {
    if let Some((line, scale)) = plan {
        unsafe {
            font.set_line_height_raw(line);
            font.set_scale_raw(scale);
        }
    }
}

/// How wide and tall the square page of a font that keeps its page's size
/// is: sized to its `line` in GUI units, and `growth` times as wide and tall,
/// so that it holds as many glyphs `growth` times as large (drawn denser, or
/// inside an outline), up to the device's largest texture, `max` (width,
/// height).
fn page_side(line: i32, growth: f32, max: (u32, u32)) -> u32 {
    let side: u32 = match line {
        ..=24 => 1024,
        25..=48 => 2048,
        _ => 4096,
    };
    ((side as f32 * growth / 256.0).ceil() as u32 * 256).min(max.0).min(max.1)
}

/// How wide and tall a page that grows starts: a quarter of the `side` it
/// would keep, which it reaches after two steps ([`grown`]).
fn first_side(side: u32) -> u32 {
    (side / 2).next_multiple_of(256).min(side)
}

/// How wide and tall a page starts. Growable pages normally start at a quarter
/// of their target square (`first_side × first_side`), except CJK map pages
/// which always load >1,000 unique glyphs on startup: starting those at
/// `first_side × min(first_side * 2, max_h)` avoids a guaranteed startup
/// `StretchRect` growth, a transient +33.6 MiB peak, and a full startup
/// `rebuild_map_names` pass.
fn initial_page_size(side: u32, max: Option<(u32, u32)>, map: bool, language: eu4_harmony_loc::Language) -> (u32, u32) {
    let Some((_, max_h)) = max else {
        return (side, side);
    };
    let first = first_side(side);
    let cjk = matches!(
        language,
        eu4_harmony_loc::Language::SimpChinese
            | eu4_harmony_loc::Language::TradChinese
            | eu4_harmony_loc::Language::Japanese
            | eu4_harmony_loc::Language::Korean
    );
    if map && cjk {
        (first, (first * 2).min(max_h))
    } else {
        (first, first)
    }
}

/// The color, 0xRRGGBB, text of a font of `kind` shows in, drawn from a page
/// whose ink is `ink` with the font's `color` (0xAARRGGBB, 0 when its `.gfx`
/// files give none): the page's ink tinted with it, as the game draws
/// interface text. The map draws its names in the page's own colors.
fn shown(ink: u32, color: u32, kind: Kind) -> u32 {
    if kind == Kind::Map || color == 0 {
        return ink & 0x00ff_ffff;
    }
    let channel = |shift: u32| ((ink >> shift & 0xff) * (color >> shift & 0xff) / 255) << shift;
    channel(16) | channel(8) | channel(0)
}

fn role(kind: Kind) -> settings::Role {
    match kind {
        Kind::Body => settings::Role::Body,
        Kind::Heading => settings::Role::Heading,
        Kind::Map => settings::Role::Map,
        Kind::Console => settings::Role::Console,
    }
}

/// The system font and weight fonts of `kind` draw in: `Some(face)` when a
/// system font draws them, `None` when the game's original bitmap fonts keep
/// drawing them.
fn chosen_face(kind: Kind) -> Option<Face> {
    match settings::current().font(role(kind), |family| SYSTEM.as_ref().is_some_and(|fonts| fonts.has_family(family))) {
        settings::DrawnFont::System(face) => Some(face),
        settings::DrawnFont::GameOriginal => None,
    }
}

/// An empty page for `font`, which draws `kind` in `face`. Returns any
/// deferred [`Shading`] for the map shader so callers only activate SDF shader
/// decoding once the page is committed to the game's texture wrapper.
fn make_page(
    m: &Memory,
    font: BitmapFont,
    device: &IDirect3DDevice9,
    kind: Kind,
    face: Face,
) -> eu4_harmony_core_base::Result<(Made<PageTexture>, Look, Option<Shading>)> {
    let fonts = SYSTEM.as_ref().ok_or("no system fonts")?;
    let line = font.line_height(m)?.max(1);
    let current = settings::current();
    let map = kind == Kind::Map;
    let (ink, outline) = page_style(kind, current.map_outline);
    let name = String::from_utf8_lossy(&font.name().read(m).unwrap_or_default()).into_owned();
    // The map's own font holds distance fields when the map's shader can
    // draw from them.
    let field = (map && name.as_bytes() == map_field::MAP_FONT)
        .then(|| {
            map_field::shader_decodes()
                .inspect_err(|e| log!("fill: the map font's page holds colors, as the map names' shader cannot draw from distances: {e}"))
        })
        .and_then(Result::ok)
        .map(|()| map_field::spread(outline.as_ref()));
    // The map's names are drawn on the map, which the interface scale does
    // not stretch. Map size scaling (`map_size`) is applied to the map name
    // meshes in `map_names.rs` so the distance-field page keeps full resolution
    // and proportional outline thickness across all sizes.
    let density = if map { 1.0 } else { density(m, font) };
    let size_scale = if map { 1.0 } else { current.font_scale(role(kind)) };
    let scaled = metrics(fonts, &face, kind, current.language(), line as f32 * density, size_scale);
    let mut caps = D3DCAPS9::default();
    unsafe { device.GetDeviceCaps(&mut caps) }.map_err(|e| format!("device caps: {e}"))?;
    let reach = field.unwrap_or_else(|| outline.as_ref().map_or(0, |o| o.reach()));
    let growth = (line as f32 * density * size_scale.max(1.0) + 2.0 * reach as f32) / line as f32;
    let max = (caps.MaxTextureWidth.min(LARGEST), caps.MaxTextureHeight.min(LARGEST));
    let side = page_side(line, growth, max);
    // A page grows by copying it into its next one, a texture to a texture.
    let max = (caps.DevCaps2 & D3DDEVCAPS2_CAN_STRETCHRECT_FROM_TEXTURES as u32 != 0).then_some(max);
    let (width, height) = initial_page_size(side, max, map, current.language());
    let mips = field.is_some() && makes_mips(device);
    let creating = eu4_harmony_core_base::heap::Change::begin();
    let texture = page_texture(device, width, height, mips)?;
    log!("fill: {width}x{height} page texture: creating it {}", creating.end());
    let shading = field.map(|spread| Shading { spread, ink, outline });
    let texture = PageTexture { device: device.clone(), texture, staging: None, mips };
    let look = Look { face, ink, outline, field, em: scaled.em, base: scaled.baseline, density, tones: Vec::new() };
    Ok((Made { texture, size: (width, height), max, name, map }, look, shading))
}

fn is_invisible_slot(c: char) -> bool {
    c.is_control() || matches!(c, '\u{00a0}' | '\u{00ad}')
}

fn write_own_glyph(m: &Memory, font: BitmapFont, byte: u8, glyph: Glyph) -> eu4_harmony_core_base::Result<()> {
    let mut record = font.own_glyphs().get(m, byte as usize)?;
    if record == 0 {
        record = eu4_harmony_core_native::game_heap::new(m, std::mem::size_of::<Glyph>())?;
        if record == 0 {
            log_once!("fonts: game_heap::new returned null while committing own glyph 0x{byte:02x}");
            return Ok(());
        }
        font.own_glyphs().set(m, byte as usize, record)?;
    }
    unsafe { *(record as *mut Glyph) = glyph };
    Ok(())
}

/// Writes `prepared` system glyphs into `font`'s `OWN_GLYPHS` table. Any
/// pre-existing `.fnt` record whose Windows-1252 character had no system glyph
/// (for example under Proton/Wine without system fallback fonts) is overwritten
/// with `?` (or cleared for control/NBSP/SHY slots) so stale bitmap UV
/// coordinates can never sample random pixels from the new system page.
///
/// When `b'?'` itself was deferred onto a full shared page, any pre-existing
/// non-invisible slot that lacks a system glyph is also appended to `deferred`
/// as `(byte, '?' as u32)` so it receives the real `?` glyph after growth
/// instead of staying permanently blank.
fn commit_own_glyphs(m: &Memory, font: BitmapFont, prepared: &[Option<Glyph>; 256], deferred: &mut Vec<(u8, u32)>) -> eu4_harmony_core_base::Result<()> {
    let fallback = prepared[b'?' as usize].unwrap_or_default();
    let fallback_deferred = prepared[b'?' as usize].is_none() && deferred.iter().any(|&(b, _)| b == b'?');
    for byte in 0x00u8..0x20 {
        let record = font.own_glyphs().get(m, byte as usize)?;
        if record != 0 {
            let existing = unsafe { *(record as *const Glyph) };
            if existing.width != 0 || existing.height != 0 {
                unsafe { *(record as *mut Glyph) = Glyph::default() };
            }
        }
    }
    for byte in 0x20u8..=0xff {
        if let Some(glyph) = prepared[byte as usize] {
            write_own_glyph(m, font, byte, glyph)?;
        } else {
            let record = font.own_glyphs().get(m, byte as usize)?;
            if record != 0 {
                let (c, _) = game_text::char_at(&[byte]);
                if is_invisible_slot(c) {
                    let existing = unsafe { *(record as *const Glyph) };
                    if existing.width != 0 || existing.height != 0 {
                        unsafe { *(record as *mut Glyph) = Glyph::default() };
                    }
                } else {
                    unsafe { *(record as *mut Glyph) = fallback };
                    if fallback_deferred && !deferred.iter().any(|&(b, _)| b == byte) {
                        deferred.push((byte, '?' as u32));
                    }
                }
            }
        }
    }
    Ok(())
}

/// The font method that loads its page, then parses its `.fnt` (font).
const LOAD: usize = 0x15953c0;
/// Frees a font's own glyph table as the font goes (the table).
const DESTROY_TABLE: usize = 0x1594360;

struct PageCommit {
    face: Face,
    em: f32,
    base: f32,
    density: f32,
    ink: u32,
    grows: String,
    holds: String,
    outline: String,
    shading: Option<Shading>,
}

/// Direct3D/game-memory adapter driving [`pages::Pages::load_font`].
struct FillHost<'a> {
    m: &'a Memory,
    font: BitmapFont,
    manager: TextureManager,
    entry: TextureEntry,
    wrapper: usize,
    name: &'a str,
    kind: Kind,
    wanted: Option<Face>,
    shown_color: u32,
}

impl LoadHost<PageTexture, Look> for FillHost<'_> {
    type Commit = PageCommit;
    type Scale = Option<(i32, f32)>;

    fn wants_system(&self) -> bool {
        self.wanted.is_some()
    }

    fn on_shared_system(&mut self, look: &Look, wanted_system: bool) {
        if !wanted_system {
            log!("fill: font {:?} ({:?}) draws from a system page in {} instead of the game's original font", self.name, self.kind, look.face);
        } else if self.wanted.as_ref().is_some_and(|face| *face != look.face) {
            log!("fill: font {:?} ({:?}) draws from a page in {}", self.name, self.kind, look.face);
        }
    }

    fn create_page(&mut self) -> eu4_harmony_core_base::Result<CreatedPage<PageTexture, Look, PageCommit>> {
        let face = self.wanted.clone().expect("create_page requires a chosen system face");
        let (made, look, shading) = device(self.m, self.manager).and_then(|dev| costs::PAGES.time(|| make_page(self.m, self.font, &dev, self.kind, face)))?;
        let outline = look.outline.as_ref().map_or("none".to_string(), |o| format!("{:06x}, {} px", o.color, o.reach()));
        let grows = made.max.map_or("keeps its size".to_string(), |(w, h)| format!("grows up to {w}x{h}"));
        let holds = match (look.field, made.texture.mips) {
            (Some(spread), true) => format!("distance fields of spread {spread}, with mip levels"),
            (Some(spread), false) => format!("distance fields of spread {spread}, without mip levels: the card makes none"),
            (None, _) => "colors".to_string(),
        };
        let commit = PageCommit { face: look.face.clone(), em: look.em, base: look.base, density: look.density, ink: look.ink, grows, holds, outline, shading };
        Ok(CreatedPage { made, with: look, commit })
    }

    fn tone_for(&mut self, look: &Look) -> eu4_harmony_core_base::Result<Tone> {
        let color = shown(look.ink, self.font.color(self.m)?, self.kind);
        self.shown_color = color;
        Ok(Tone::of(color))
    }

    fn plan_scale(&mut self, look: &Look) -> eu4_harmony_core_base::Result<Self::Scale> {
        plan_font_scale(self.m, self.font, look.density)
    }

    fn draw(&mut self, look: &Look, scalar: u32, tone: Tone) -> Option<Drawn> {
        draw(look, scalar, tone)
    }

    fn commit_page(&mut self, texture: &PageTexture, (width, height): (u32, u32), commit: PageCommit) -> eu4_harmony_core_base::Result<()> {
        // All Windows-1252 glyphs are now uploaded on the new page; commit
        // the texture wrapper swap, activate map SDF shading if applicable,
        // and release the original bitmap texture.
        let old = self.m.ptr(self.wrapper)? as *mut c_void;
        let new_tex = texture.texture.clone().into_raw();
        unsafe { *(self.wrapper as *mut *mut c_void) = new_tex };
        if let Err(e) = self.entry.dimensions().write_array(self.m, [width, height]) {
            log!("fill: updating texture entry dimensions failed: {e}");
        }
        if let Some(shading) = commit.shading {
            map_field::shade(shading);
        }
        if !old.is_null() {
            unsafe { drop(IDirect3DTexture9::from_raw(old)) };
        }
        log!(
            "fill: system page {width}x{height} ({}, holding {}) for font {:?} ({:?}) in {} at {:.1} px (baseline {:.0}), {:.2} px a GUI unit, ink {:06x}, outline {}",
            commit.grows,
            commit.holds,
            self.name,
            self.kind,
            commit.face,
            commit.em,
            commit.base,
            commit.density,
            commit.ink,
            commit.outline,
        );
        Ok(())
    }

    fn finish_font(
        &mut self,
        look: &mut Look,
        tone: Tone,
        (width, height): (u32, u32),
        scale_plan: Option<Self::Scale>,
        prepared: &[Option<Glyph>; 256],
        deferred: &mut Vec<(u8, u32)>,
    ) {
        if !look.tones.contains(&tone) {
            look.tones.push(tone);
            log!(
                "fill: font {:?} ({:?}) is the first to draw {tone:?} text, in {:06x}, from the page in {} at {:.1} px",
                self.name,
                self.kind,
                self.shown_color,
                look.face,
                look.em
            );
        }
        if let Err(e) = self.font.page_size().write_array(self.m, [width, height]) {
            log!("fill: updating font page size failed: {e}");
        }
        if let Some(plan) = scale_plan {
            apply_font_scale(self.font, plan);
        }
        if let Err(e) = commit_own_glyphs(self.m, self.font, prepared, deferred) {
            log!("fill: committing Windows-1252 glyphs for font {:?} ({:?}) failed (page stays live): {e}", self.name, self.kind);
        }
        if !deferred.is_empty() {
            log!("fill: font {:?} ({:?}) deferred {} Windows-1252 glyphs until the shared page grows on the main thread", self.name, self.kind, deferred.len());
        }
    }
}

/// `font` has loaded: gives it a page of system glyphs. Returns whether the
/// font now draws every character from the system font, so that the glyphs
/// its file brought no longer apply.
fn loaded(font: BitmapFont) -> bool {
    let font_addr = font.addr();
    let m = eu4_harmony_core_native::hooked_memory();
    let result = (|| -> eu4_harmony_core_base::Result<bool> {
        let (manager, entry) = page_entry(&m, font)?;
        let wrapper = entry.wrapper(&m)?;
        if wrapper == 0 || m.ptr(wrapper)? == 0 {
            log_once!("fonts: font {font_addr:#x} has null texture wrapper ({wrapper:#x}); keeping original bitmap page");
            return Ok(false);
        }
        // A name that cannot be read goes by the line.
        let name = match font.name().read(&m) {
            Ok(name) => name,
            Err(e) => {
                log_once!("fonts: cannot read font {font_addr:#x} name, classifying by line height: {e}");
                Vec::new()
            }
        };
        let kind = kind(&name, font.line_height(&m)?);
        let framework_font = framework_fonts::named(&name);
        let name = String::from_utf8_lossy(&name);
        let mut host = FillHost { m: &m, font, manager, entry, wrapper, name: &name, kind, wanted: chosen_face(kind), shown_color: 0 };
        {
            let mut pages = PAGES.lock();
            match pages.load_font(font_addr, wrapper, &mut host)? {
                LoadOutcome::KeptOriginal => {
                    log!("fill: font {name:?} ({kind:?}) keeps the game's original bitmap font");
                    return Ok(false);
                }
                LoadOutcome::FollowedOriginal => {
                    log!("fill: font {name:?} ({kind:?}) keeps the game's original page shared with an earlier font");
                    return Ok(false);
                }
                LoadOutcome::LoadedSystem => {
                    let mut state = FILLED_STATE.write().unwrap_or_else(|e| e.into_inner());
                    if state.device.is_none() {
                        state.device = pages.texture_of(font_addr).map(|t| t.device.clone());
                    }
                    state.fonts.insert(font, wrapper);
                }
            }
        }
        if kind == Kind::Map && name.as_bytes() == map_field::MAP_FONT {
            let map_scale = settings::current().font_scale(settings::Role::Map);
            map_names::set_scale(map_scale);
            if (map_scale - 1.0).abs() > f32::EPSILON {
                log!("fill: map name scale set to {:.0}%", map_scale * 100.0);
            }
        }
        if let Some(framework_font) = framework_font {
            framework_fonts::drawn(framework_font);
        }
        Ok(true)
    })();
    result.unwrap_or_else(|e| {
        log!("fill: font page left as it is: {e}");
        false
    })
}

/// The game's side of a page that grows.
struct InGame<'a> {
    m: &'a Memory,
}

impl Game<PageTexture> for InGame<'_> {
    /// The game's page and every font drawing from it take the grown
    /// texture; and those fonts drop the text they keep laid out, which holds
    /// glyphs' places in fractions of the page's old size.
    fn take(&mut self, wrapper: usize, fonts: &[usize], texture: &PageTexture, (width, height): (u32, u32)) -> eu4_harmony_core_base::Result<()> {
        let m = self.m;
        let &first = fonts.first().ok_or("no font draws from the page")?;
        let first_font = BitmapFont::from_addr(first).ok_or("null font")?;
        let (_, entry) = page_entry(m, first_font)?;
        if entry.wrapper(m)? != wrapper {
            return Err("the font's page is not in its entry".into());
        }
        let old = m.ptr(wrapper)? as *mut c_void;
        unsafe { *(wrapper as *mut *mut c_void) = texture.texture.clone().into_raw() };
        if let Err(e) = entry.dimensions().write_array(m, [width, height]) {
            log!("fill: updating texture entry dimensions failed: {e}");
        }
        for &font_addr in fonts {
            if let Some(font) = BitmapFont::from_addr(font_addr) {
                let _ = font.page_size().write_array(m, [width, height]);
                // A text whose slot has no key is laid out again.
                unsafe { std::ptr::write_bytes(font.text_keys().addr() as *mut i32, 0, BitmapFont::TEXT_SLOTS) };
            }
        }
        if !old.is_null() {
            unsafe { drop(IDirect3DTexture9::from_raw(old)) };
        }
        Ok(())
    }

    fn build_map_names(&mut self) -> eu4_harmony_core_base::Result<bool> {
        rebuild_map_names(self.m)
    }

    fn update_own_glyphs(&mut self, font: usize, glyphs: &[(u8, Glyph)]) -> eu4_harmony_core_base::Result<()> {
        let font_obj = BitmapFont::from_addr(font).ok_or("null font")?;
        let mut wrote_any = false;
        let mut result = Ok(());
        for &(byte, glyph) in glyphs {
            match write_own_glyph(self.m, font_obj, byte, glyph) {
                Ok(()) => wrote_any = true,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        if wrote_any {
            unsafe {
                std::ptr::write_bytes(font_obj.text_keys().addr() as *mut i32, 0, BitmapFont::TEXT_SLOTS);
            }
        }
        result
    }
}

/// The names on the map are built again from the map's fonts' pages as they
/// are now, while either the main menu / lobby or a game owns the map; returns
/// whether they were.
fn rebuild_map_names(m: &Memory) -> eu4_harmony_core_base::Result<bool> {
    use eu4_harmony_core_native::objects::{campaign, gui, GraphicalMap, World};
    let Some(world) = World::current(m)? else {
        return Ok(false);
    };
    let Some(idler) = world.map_manager(m)? else {
        return Ok(false);
    };
    let vtable = idler.vtable(m)?;
    if vtable != m.at(campaign::classes::MAP_MANAGER) && vtable != m.at(gui::classes::MAIN_MENU) {
        return Ok(false);
    }
    let Some(app) = idler.application(m)? else {
        return Ok(false);
    };
    let Some(map) = app.map(m)? else {
        return Ok(false);
    };
    if map.names_font(m)?.is_none() {
        return Ok(false);
    }
    let building = std::time::Instant::now();
    GraphicalMap::REBUILD_NAMES.call(m, [map.addr()])?;
    log!("fill: the names on the map built again in {:.1?}", building.elapsed());
    Ok(true)
}

/// Every page asks for room (the test switch `grow-pages`).
#[cfg(feature = "dev")]
pub fn want_room_everywhere() {
    PAGES.lock().want_room_everywhere();
}

/// Pages that asked for room grow, at the frame the main thread presents
/// ([`pages::present_with`]).
pub fn grow_pages() {
    let m = eu4_harmony_core_native::hooked_memory();
    pages::present_with(&PAGES, &mut InGame { m: &m }, draw);
}

/// Finishes any deferred shared-page growth and Windows-1252 own-glyph
/// backfills on the main thread before post-loading UI construction renders
/// cached button textures.
pub fn drain_pending_own_pages() {
    let m = eu4_harmony_core_native::hooked_memory();
    pages::drain_pending_own_with(&PAGES, &mut InGame { m: &m }, draw);
}

fn destroy_before(call: &mut Call) {
    let wrapper = call.arg(0);
    super::pixels::texture_destroyed(wrapper);
    let mut pages = PAGES.lock();
    if pages.destroyed(wrapper) {
        let mut state = FILLED_STATE.write().unwrap_or_else(|e| e.into_inner());
        state.fonts.retain(|_, w| *w != wrapper);
        if pages.is_empty() {
            state.device = None;
        }
    }
}

/// Drops any font pages and Direct3D 9 COM references still held at shutdown,
/// before the game releases its Direct3D 9 device. Returns how many leftover
/// pages were cleared.
pub fn release_d3d9() -> usize {
    let cleared = PAGES.clear_with(|| {
        let mut state = FILLED_STATE.write().unwrap_or_else(|e| e.into_inner());
        state.fonts.clear();
        state.device = None;
    });
    super::pixels::clear_caches();
    FIELD_SCRATCH.lock().unwrap_or_else(|e| e.into_inner()).release();
    cleared
}

/// The font is being destroyed.
fn forget(font: BitmapFont) {
    let mut pages = PAGES.lock();
    pages.forget(font.addr());
    FILLED_STATE.write().unwrap_or_else(|e| e.into_inner()).fonts.remove(&font);
}

fn font_load_after(call: &mut Call) {
    // A load that faulted left no font to fill in or seal.
    if call.faulted() {
        return;
    }
    let Some(font) = BitmapFont::from_addr(call.arg(0)) else {
        return;
    };
    // The font's file has been parsed: its glyphs above 0xFF are all in.
    glyphs::seal(font.addr());
    if loaded(font) {
        glyphs::clear(font.addr());
    }
}

fn font_table_destroy_before(call: &mut Call) {
    // The function frees the font's own table, which it is given.
    let Some(font) = call.arg(0).checked_sub(BitmapFont::OWN_GLYPHS).and_then(BitmapFont::from_addr) else {
        return;
    };
    glyphs::forget(font.addr());
    forget(font);
}

pub fn points() -> Vec<Point> {
    vec![
        Point::observe(LOAD, "48 89 5c 24 08 57 48 81 ec 80 00 00 00 48 8b f9", "font load", 1, None, Some(font_load_after)),
        Point::observe(DESTROY_TABLE, "48 89 5c 24 08 48 89 74 24 10 57 48 83 ec 20 48", "font table destructor", 1, Some(font_table_destroy_before), None),
        Point::observe(DESTROY_TEXTURE, "40 53 48 83 ec 20 48 8b d9 ff 15 51 91 8f 00 48", "texture destruction", 1, Some(destroy_before), None),
        // The `.fnt` loader allocates its 16-byte glyph records with it.
        Point::keep(0x1595cadusize, "b9 10 00 00 00 e8 1d d6 49 00", "glyph record allocation"),
    ]
}

#[cfg(test)]
mod tests {
    use super::{dense_line, draws_the_map, first_side, kind, outline, page_side, page_style, record, shown, Kind, Outline, BODY, HEADINGS};
    use eu4_harmony_core_fonts::system_font::Bitmap;
    use eu4_harmony_core_fonts::tone::Tone;

    #[test]
    fn a_font_draws_what_its_name_says() {
        // The game's own files.
        assert_eq!(kind(b"vic_18", 18), Kind::Body);
        assert_eq!(kind(b"vic_22", 22), Kind::Heading);
        assert_eq!(kind(b"tahoma_60", 100), Kind::Map);
        // The Chinese language mod's: headings on lines as tall as the
        // game's body text, and the map's on shorter ones.
        assert_eq!(kind(b"vic_22", 18), Kind::Heading);
        assert_eq!(kind(b"standard_18", 16), Kind::Body);
        assert_eq!(kind(b"tahoma_60", 88), Kind::Map);
        // A name the game does not have goes by the line.
        assert_eq!(kind(b"my_mod_font", 18), Kind::Body);
        assert_eq!(kind(b"my_mod_font", 20), Kind::Heading);
        assert_eq!(kind(b"", 14), Kind::Body);
        assert_eq!(kind(b"eu4harmony_console", 14), Kind::Console);
        assert_eq!(kind(b"Arial12", 14), Kind::Body);
        assert!(HEADINGS.iter().all(|name| !BODY.contains(name)));
    }

    #[test]
    fn text_shows_in_its_page_tinted_with_its_font() {
        // `vic_18` and `vic_18_black` on one white page.
        assert_eq!(shown(0xffffff, 0xffffffff, Kind::Body), 0xffffff);
        assert_eq!(shown(0xffffff, 0xff000000, Kind::Body), 0x000000);
        assert_eq!(shown(0xffffff, 0xffffbb00, Kind::Body), 0xffbb00);
        assert_eq!(Tone::of(shown(0xffffff, 0xffffffff, Kind::Body)), Tone::Light);
        assert_eq!(Tone::of(shown(0xffffff, 0xff000000, Kind::Heading)), Tone::Dark);
        // A grey page, each channel multiplied by the font's.
        assert_eq!(shown(0x808080, 0xff80ff00, Kind::Body), 0x408000);
        // A font whose files give no color keeps its page's.
        assert_eq!(shown(0xffffff, 0, Kind::Body), 0xffffff);
        // The map draws its page's colors: the Chinese language mod's ink, not
        // `tahoma_60`'s `0xff333333`.
        assert_eq!(shown(0x100c10, 0xff333333, Kind::Map), 0x100c10);
        assert_eq!(Tone::of(shown(0x100c10, 0xff333333, Kind::Map)), Tone::Dark);
    }

    #[test]
    fn a_denser_font_keeps_its_line_in_gui_units() {
        for line in 8..=48 {
            for density in [1.0f32, 1.1, 1.25, 1.5, 1.75, 2.0, 3.0, 4.0] {
                let (height, scale) = dense_line(line, density).unwrap();
                assert_eq!((height as f32 * scale) as i32, line, "{line} at {density}");
                assert!(height as f32 >= line as f32 * density, "{line} at {density}: {height}");
            }
        }
        assert_eq!(dense_line(18, 1.5), Some((27, 1.0 / 1.5)));
        assert_eq!(dense_line(18, 1.0), Some((18, 1.0)));
    }

    #[test]
    fn pages_are_sized_to_the_line() {
        let max = (16384, 16384);
        assert_eq!(page_side(18, 1.0, max), 1024);
        assert_eq!(page_side(48, 1.0, max), 2048);
        assert_eq!(page_side(72, 1.0, max), 4096);
        // Glyphs drawn 1.5 times as large: as many fit on a page 1.5 times
        // as wide and tall, which the device's largest texture caps.
        assert_eq!(page_side(18, 1.5, max), 1536);
        assert_eq!(page_side(48, 1.25, max), 2560);
        assert_eq!(page_side(18, 1.5, (8192, 1280)), 1280);
        // A map font's glyphs inside a 6-pixel outline, on 88-pixel lines.
        assert_eq!(page_side(88, 100.0 / 88.0, max), 4864);
        assert!(!draws_the_map(48) && draws_the_map(49));
    }

    #[test]
    fn a_page_starts_at_a_quarter_of_the_side_it_would_keep() {
        assert_eq!(first_side(1536), 768);
        assert_eq!(first_side(1024), 512);
        assert_eq!(first_side(256), 256);
    }

    #[test]
    fn a_glyph_is_recorded_where_it_was_drawn() {
        let bitmap = Bitmap { width: 12, height: 14, left: 1, top: -11, advance: 13.6, alpha: Vec::new() };
        let glyph = record(&bitmap, (40, 8), 13.4);
        assert_eq!((glyph.x, glyph.y, glyph.width, glyph.height), (40, 8, 12, 14));
        assert_eq!((glyph.x_offset, glyph.y_offset, glyph.advance), (1, 2, 14));
    }

    #[test]
    fn page_style_uses_fixed_map_ink_and_outline() {
        assert_eq!(page_style(Kind::Map, true), (outline::MAP_INK, Some(Outline::map_default())));
        assert_eq!(page_style(Kind::Map, false), (outline::MAP_INK, None));
        for role in [Kind::Body, Kind::Heading, Kind::Console] {
            assert_eq!(page_style(role, true), (0x00ff_ffff, None));
            assert_eq!(page_style(role, false), (0x00ff_ffff, None));
        }
    }

    #[test]
    fn commit_own_glyphs_replaces_stale_records_for_missing_and_control_bytes() {
        use super::{commit_own_glyphs, BitmapFont, Glyph};
        use eu4_harmony_core_native::test_image::Object;

        let m = eu4_harmony_core_native::memory::Memory { base: 0 };

        let mut q_record = Glyph { x: 99, y: 88, width: 7, height: 11, advance: 8, ..Glyph::default() };
        let mut missing_record = Glyph { x: 500, y: 400, width: 12, height: 14, advance: 12, ..Glyph::default() };
        let mut control_record = Glyph { x: 300, y: 200, width: 6, height: 9, advance: 6, ..Glyph::default() };
        let mut low_control_bmp = Glyph { x: 120, y: 80, width: 5, height: 7, advance: 5, ..Glyph::default() };
        let mut tab_record = Glyph { x: 0, y: 0, width: 0, height: 0, advance: 32, ..Glyph::default() };
        let mut nbsp_zero = Glyph { x: 0, y: 0, width: 0, height: 0, advance: 6, ..Glyph::default() };
        let mut shy_bmp = Glyph { x: 40, y: 50, width: 4, height: 8, advance: 4, ..Glyph::default() };

        let mut font = Object::new(BitmapFont::OWN_GLYPHS + 256 * 8);
        font = font
            .u64(BitmapFont::OWN_GLYPHS + b'?' as usize * 8, (&mut q_record as *mut Glyph) as usize as u64)
            .u64(BitmapFont::OWN_GLYPHS + 0x8a * 8, (&mut missing_record as *mut Glyph) as usize as u64)
            .u64(BitmapFont::OWN_GLYPHS + 0x7f * 8, (&mut control_record as *mut Glyph) as usize as u64)
            .u64(BitmapFont::OWN_GLYPHS + 0x0d * 8, (&mut low_control_bmp as *mut Glyph) as usize as u64)
            .u64(BitmapFont::OWN_GLYPHS + 0x09 * 8, (&mut tab_record as *mut Glyph) as usize as u64)
            .u64(BitmapFont::OWN_GLYPHS + 0xa0 * 8, (&mut nbsp_zero as *mut Glyph) as usize as u64)
            .u64(BitmapFont::OWN_GLYPHS + 0xad * 8, (&mut shy_bmp as *mut Glyph) as usize as u64);

        let system_q = Glyph { x: 10, y: 20, width: 8, height: 12, advance: 9, ..Glyph::default() };
        let mut prepared = [None; 256];
        prepared[b'?' as usize] = Some(system_q);

        let font_handle = BitmapFont::from_addr(font.at()).unwrap();
        let mut deferred = Vec::new();
        commit_own_glyphs(&m, font_handle, &prepared, &mut deferred).unwrap();
        assert!(deferred.is_empty());

        assert_eq!(q_record, system_q);
        assert_eq!(missing_record, system_q, "missing printable Win-1252 glyph must fall back to '?' instead of keeping stale .fnt UV");
        assert_eq!(control_record, Glyph::default(), "pre-existing C1 control slot must be cleared");
        assert_eq!(low_control_bmp, Glyph::default(), "pre-existing 0x00..0x20 bitmap control slot must be cleared");
        assert_eq!(tab_record.advance, 32, "zero-size tab advance must be preserved");
        assert_eq!(nbsp_zero.advance, 6, "zero-size NBSP must not be overwritten with visible '?'");
        assert_eq!(shy_bmp, Glyph::default(), "bitmap SHY must be cleared instead of overwritten with visible '?'");

        // When `b'?'` itself was deferred on a full shared page, any missing
        // visible pre-existing slot must also be queued for '?' backfill.
        let prepared_without_q = [None; 256];
        let mut deferred_with_q = vec![(b'?', '?' as u32)];
        commit_own_glyphs(&m, font_handle, &prepared_without_q, &mut deferred_with_q).unwrap();
        assert!(deferred_with_q.contains(&(0x8a, '?' as u32)));
        assert!(!deferred_with_q.iter().any(|&(b, _)| b == 0xa0 || b == 0xad || b == 0x7f));
    }

    #[test]
    fn cjk_map_pages_start_tall_enough_to_avoid_startup_growth() {
        use super::initial_page_size;
        use eu4_harmony_loc::Language;
        // Map page for CJK starts at 2560x5120 instead of 2560x2560.
        assert_eq!(initial_page_size(4864, Some((16384, 16384)), true, Language::SimpChinese), (2560, 5120));
        assert_eq!(initial_page_size(4864, Some((16384, 16384)), true, Language::Japanese), (2560, 5120));
        // Respects smaller max texture height.
        assert_eq!(initial_page_size(4864, Some((4096, 4096)), true, Language::SimpChinese), (2560, 4096));
        // Non-CJK map pages and UI pages keep quarter-square initial size.
        assert_eq!(initial_page_size(4864, Some((16384, 16384)), true, Language::English), (2560, 2560));
        assert_eq!(initial_page_size(1024, Some((16384, 16384)), false, Language::SimpChinese), (512, 512));
        // Non-growable pages keep target square.
        assert_eq!(initial_page_size(4864, None, true, Language::SimpChinese), (4864, 4864));
    }
}
