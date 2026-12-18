//! Text on whole pixels. The game places text in GUI units, which the
//! interface scale stretches to pixels, so at a scale above 1 a glyph's
//! corners fall between pixels, and the text effect's linear filter spreads
//! each texel over two. Its own correction, an origin of (-0.5, 0.5) GUI
//! units, is Direct3D 9's half pixel only at a scale of 1
//! (docs/game/interface/font-textures.md). A glyph drawn a texel to a pixel, as
//! `fill` draws system glyphs, is moved here so that its edges fall on pixel
//! edges and it is whole texels wide and tall:
//!
//! - in main text (0x15988e0), which draws straight to the screen;
//! - in button and tooltip text (0x1596660), which draws into a texture of
//!   its own and snaps each glyph to whole GUI units, cutting a glyph down or
//!   stretching it by up to one: the exact corners are kept instead, and
//!   snapped to the texture's pixels.
//!
//! Where the pixels are comes from the device: the projection in the first
//! four vertex shader constants and the viewport, as the text effect uses
//! them.
//!
//! The texture button and tooltip text is drawn into is then shown at the
//! element's place, in whole GUI units and with the same half pixel, and over
//! the text's size in GUI units, which the texture rounds up to whole pixels
//! (0x1551840): a texture made a texel to a pixel, and not a power of two, is
//! moved to pixel edges and shown at its own size.
use super::buttons;
use super::fill;
use super::glyphs::Glyph;
use eu4_harmony_core_native::objects::{BitmapFont, TextTexture};
use eu4_harmony_core_native::points::Point;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};
use windows::core::Interface;
use windows::Win32::Graphics::Direct3D9::{IDirect3DDevice9, IDirect3DTexture9, D3DSURFACE_DESC, D3DVIEWPORT9};

/// Main text, once a call, where the origin is set: `mov rax, -1`.
const MAIN_TEXT_BEGIN: usize = 0x159a1ea;
const MAIN_TEXT_BEGUN: usize = 0x159a1f1;
/// Main text, once a glyph's corners are known: `movsx eax, word [rdx];
/// movd xmm0, [r14+0x978]`.
const MAIN_TEXT_QUAD: usize = 0x159a954;
const MAIN_TEXT_QUAD_DONE: usize = 0x159a960;
/// Button text (`0x1596660`), once per call right after the render target,
/// viewport, and text projection constants are bound and right before the glyph
/// loop: `mov [rbp-0x18], rax; mov edx, esi; mov [rbp-0x10], edx`.
const BUTTON_TEXT_BEGIN: usize = 0x1597c48;
const BUTTON_TEXT_BEGUN: usize = 0x1597c51;
/// Button text, where the glyph's bottom is cut to whole GUI units:
/// `cvttss2si eax, xmm1; movd xmm2, eax`.
const BUTTON_QUAD: usize = 0x159858c;
const BUTTON_QUAD_DONE: usize = 0x1598594;
/// A text texture shown, before its matrix goes to the constants: `mov r9d,
/// -1; lea r8, [rbp-0x40]`.
const TEXTURE_SHOWN: usize = 0x1551a73;
const TEXTURE_SHOWN_DONE: usize = 0x1551a7d;

/// How GUI units become pixels: x in pixels is `ax * x + bx`, y is
/// `ay * y + by`; GUI y grows upward, so `ay` is negative.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Transform {
    ax: f32,
    bx: f32,
    ay: f32,
    by: f32,
}

impl Transform {
    /// Whether `m` is an axis-aligned 2D orthographic projection matrix.
    fn is_plain_2d(m: &[f32; 16]) -> bool {
        m[1] == 0.0 && m[4] == 0.0 && m[8] == 0.0 && m[9] == 0.0 && m[3] == 0.0 && m[7] == 0.0 && m[11] == 0.0 && m[15] == 1.0
    }

    /// From a projection, the constants `c0` to `c3` as 16 floats, and the
    /// viewport: None for anything but a plain 2D projection.
    fn new(m: &[f32; 16], viewport: &D3DVIEWPORT9) -> Option<Self> {
        let plain = Self::is_plain_2d(m);
        let (w, h) = (viewport.Width as f32, viewport.Height as f32);
        let t = Transform {
            ax: m[0] * w / 2.0,
            bx: (m[12] + 1.0) * w / 2.0 + viewport.X as f32,
            ay: -m[5] * h / 2.0,
            by: (1.0 - m[13]) * h / 2.0 + viewport.Y as f32,
        };
        (plain && t.ax > 0.0 && t.ay < 0.0).then_some(t)
    }

    fn of(device: &IDirect3DDevice9) -> Option<Self> {
        let (mut m, mut viewport) = ([0f32; 16], D3DVIEWPORT9::default());
        unsafe {
            if let Err(e) = device.GetVertexShaderConstantF(0, m.as_mut_ptr(), 4) {
                log_once!("text pixels: GetVertexShaderConstantF failed, text snapping skipped: {e}");
                return None;
            }
            if let Err(e) = device.GetViewport(&mut viewport) {
                log_once!("text pixels: GetViewport failed, text snapping skipped: {e}");
                return None;
            }
        }
        Self::new(&m, &viewport)
    }

    /// Puts `self` into `m`, a plain 2D projection with `viewport`.
    fn write(self, m: &mut [f32; 16], viewport: &D3DVIEWPORT9) {
        let (w, h) = (viewport.Width as f32, viewport.Height as f32);
        m[0] = self.ax * 2.0 / w;
        m[12] = (self.bx - viewport.X as f32) * 2.0 / w - 1.0;
        m[5] = -self.ay * 2.0 / h;
        m[13] = 1.0 - (self.by - viewport.Y as f32) * 2.0 / h;
    }
}

/// A glyph's corners in GUI units, before the origin is added.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Quad {
    left: f32,
    right: f32,
    bottom: f32,
    top: f32,
}

/// `exact`, `width` by `height` texels, moved so that with `origin` added
/// its edges fall on pixel edges and it is as many pixels wide and tall:
/// None when `t` does not draw it a texel to a pixel. In Direct3D 9 pixel
/// `k` is centred on `k`, so its edges are at `k - 0.5` and `k + 0.5`.
///
/// A glyph goes to the pixel its own density puts it at, as many texels a
/// GUI unit as it has: a text texture rounds its size up to whole pixels,
/// so its projection can take a GUI unit as a little more, and glyphs
/// placed by it would drift apart along a line.
fn snap(t: Transform, origin: (f32, f32), exact: Quad, width: u16, height: u16) -> Option<Quad> {
    let (width, height) = (width as f32, height as f32);
    let (across, down) = (exact.right - exact.left, exact.top - exact.bottom);
    let near = |pixels: f32, texels: f32| (pixels - texels).abs() <= 0.5 + texels * 0.015;
    if width < 1.0 || height < 1.0 || !near(t.ax * across, width) || !near(-t.ay * down, height) {
        return None;
    }
    let (ox, oy) = origin;
    let left = ((width / across) * (exact.left + ox) + t.bx + 0.5).round();
    let top = (-(height / down) * (exact.top + oy) + t.by + 0.5).round();
    let x = |edge: f32| (edge - 0.5 - t.bx) / t.ax - ox;
    let y = |edge: f32| (edge - 0.5 - t.by) / t.ay - oy;
    Some(Quad { left: x(left), right: x(left + width), bottom: y(top + height), top: y(top) })
}

/// A text texture of `texels` that `t` shows over a mesh of `size` GUI units,
/// from `corner` (the texture's bottom left) to `extent` from it: `t`
/// changed so that the texture's edges fall on pixel edges and it is shown
/// a texel to a pixel. None when the mesh is cut or turned (`extent` is not
/// `size`), or when `t` does not show the texture about a texel to a pixel:
/// the texture is the size in pixels rounded up.
fn show(t: Transform, corner: (f32, f32), extent: (f32, f32), size: [i32; 2], texels: [u32; 2]) -> Option<Transform> {
    let (width, height) = (size[0] as f32, size[1] as f32);
    let (across, down) = (texels[0] as f32, texels[1] as f32);
    let rounded_up = |pixels: f32, texels: f32| texels >= pixels - 0.01 && texels < pixels + 1.01;
    if width < 1.0 || height < 1.0 || extent != (width, height) || !rounded_up(t.ax * width, across) || !rounded_up(-t.ay * height, down) {
        return None;
    }
    let (ax, ay) = (across / width, -down / height);
    let left = (t.ax * corner.0 + t.bx + 0.5).round() - 0.5;
    let bottom = (t.ay * corner.1 + t.by + 0.5).round() - 0.5;
    Some(Transform { ax, bx: left - ax * corner.0, ay, by: bottom - ay * corner.1 })
}

fn record(glyph: usize) -> Glyph {
    unsafe { std::ptr::read_unaligned(glyph as *const Glyph) }
}

thread_local! {
    /// Main text's pixels for the call drawing on this thread, None when
    /// its font is not filled.
    static MAIN: Cell<Option<Transform>> = const { Cell::new(None) };
    /// Button/tooltip text's pixels for the active `0x1596660` call on this
    /// thread, hoisted out of the per-glyph `BUTTON_QUAD_HOOK`.
    static BUTTON: Cell<Option<Transform>> = const { Cell::new(None) };
}

/// Main text with `font` begins.
fn main_text_begins(font: Option<BitmapFont>) {
    MAIN.set(font.and_then(|f| fill::with_device_of(f, Transform::of)).flatten());
}

/// Button/tooltip text with `font` begins: captures the render target's
/// viewport and projection once before the glyph loop (and before any inline
/// icon draw can overwrite vertex-shader constants).
fn button_text_begins(font: Option<BitmapFont>) {
    BUTTON.set(font.and_then(|f| fill::with_device_of(f, Transform::of)).flatten());
}

/// Main text's glyph `glyph`: its corners, `left` and `bottom` and the
/// `right` and `top` after them, snapped in place; the origin at `origin`.
unsafe fn main_text_quad(glyph: usize, left: *mut f32, bottom: *mut f32, right_top: *mut [f32; 2], origin: *const [f32; 3]) {
    let Some(t) = MAIN.get() else { return };
    let g = record(glyph);
    let (o, [right, top]) = unsafe { (*origin, *right_top) };
    let exact = Quad { left: unsafe { *left }, right, bottom: unsafe { *bottom }, top };
    if let Some(q) = snap(t, (o[0], o[1]), exact, g.width, g.height) {
        unsafe {
            (*left, *bottom, *right_top) = (q.left, q.bottom, [q.right, q.top]);
        }
    }
}

mid_hook! {
    /// Replaces `movsx eax, word [rdx]; movd xmm0, [r14+0x978]`, with the glyph
    /// in `rdx`, its left in `xmm4` (and the game's `[rsp+0x50]`), its right in
    /// `xmm14`, its bottom in `xmm2` (and `[rsp+0x70]`) and its top in `xmm15`;
    /// the origin at the game's `[rbp-0x20]`.
    MAIN_TEXT_QUAD_HOOK(ctx) -> Done = MAIN_TEXT_QUAD_DONE => {
        let mut left = ctx.xmm_f32(4);
        let mut bottom = ctx.xmm_f32(2);
        let mut right_top = [ctx.xmm_f32(14), ctx.xmm_f32(15)];
        unsafe { main_text_quad(ctx.rdx, &mut left, &mut bottom, &mut right_top, ctx.frame_addr(-0x20) as *const [f32; 3]) };
        ctx.set_xmm_f32(4, left);
        ctx.set_xmm_f32(2, bottom);
        ctx.set_xmm_f32(14, right_top[0]);
        ctx.set_xmm_f32(15, right_top[1]);
        unsafe {
            *(ctx.stack_addr(0x50) as *mut f32) = left;
            *(ctx.stack_addr(0x70) as *mut f32) = bottom;
        }
        ctx.set_eax(unsafe { *(ctx.rdx as *const i16) } as i32 as u32);
        let page_width = BitmapFont::from_addr(ctx.r14).and_then(|font| unsafe { font.page_size().get_raw(0) }).unwrap_or(0);
        ctx.xmm[0] = [0; 16];
        ctx.xmm[0][..4].copy_from_slice(&page_width.to_le_bytes());
        Exit::Done
    }
}

mid_hook! {
    /// Replaces `mov rax, -1` once main text has set its origin; the font is in
    /// `r14`.
    MAIN_TEXT_BEGIN_HOOK(ctx) -> Begun = MAIN_TEXT_BEGUN => {
        main_text_begins(BitmapFont::from_addr(ctx.r14));
        ctx.rax = usize::MAX;
        Exit::Begun
    }
}

mid_hook! {
    /// Replaces `mov [rbp-0x18], rax; mov edx, esi; mov [rbp-0x10], edx` once
    /// button/tooltip text (`0x1596660`) has bound its render target and
    /// projection constants; the font is in `rdi`.
    BUTTON_TEXT_BEGIN_HOOK(ctx) -> Begun = BUTTON_TEXT_BEGUN => {
        unsafe { *(ctx.frame_addr(-0x18) as *mut usize) = ctx.rax };
        let edx = ctx.rsi as u32;
        ctx.set_edx(edx);
        unsafe { *(ctx.frame_addr(-0x10) as *mut u32) = edx };
        button_text_begins(BitmapFont::from_addr(ctx.rdi));
        Exit::Begun
    }
}

/// Button text's glyph `glyph`, at pen `pen` with the font's `scale`, its
/// bottom `bottom` exact, its origin (`ox`, `oy`): the corners its vertices
/// take, as floats, where the game cut them to whole GUI units. `ints` holds
/// the game's left and right (`r10d`, `r11d`) and `top` its top (the game's
/// `[rbp+0x2c]`); all three are replaced by their floats' bits, and the
/// bottom's bits are returned.
#[expect(clippy::too_many_arguments, reason = "mirrors the button-text quad hook inputs")]
unsafe fn button_quad(glyph: usize, ints: *mut [u64; 2], top: *mut i32, bottom: u32, pen: u32, scale: u32, ox: u32, oy: u32) -> u32 {
    let (bottom, pen, scale) = (f32::from_bits(bottom), f32::from_bits(pen), f32::from_bits(scale));
    let g = record(glyph);
    let left = pen + g.x_offset as f32 * scale;
    let exact = Quad { left, right: left + g.width as f32 * scale, bottom, top: bottom + g.height as f32 * scale };
    let snapped = BUTTON.get().and_then(|t| snap(t, (f32::from_bits(ox), f32::from_bits(oy)), exact, g.width, g.height));
    // Without pixels to snap to, the game's own whole units.
    let q = snapped.unwrap_or(Quad { left: exact.left.trunc(), right: exact.right.trunc(), bottom: exact.bottom.trunc(), top: exact.top.trunc() });
    unsafe {
        *ints = [q.left.to_bits() as u64, q.right.to_bits() as u64];
        *top = q.top.to_bits() as i32;
    }
    q.bottom.to_bits()
}

mid_hook! {
    /// Replaces `cvttss2si eax, xmm1; movd xmm2, eax`: the glyph's exact bottom
    /// is in `xmm1`, its left and right cut to whole GUI units in `r10d` and
    /// `r11d`, its top in the game's `[rbp+0x2c]`; the glyph in `r8`, the pen
    /// in `xmm10`, the scale in `xmm11`, the origin in `xmm14` and `xmm15`.
    /// The conversions of the four back to floats are written out (see
    /// [`points`]), so floats' bits go where the ints were.
    BUTTON_QUAD_HOOK(ctx) -> Done = BUTTON_QUAD_DONE => {
        let mut ints = [ctx.r10 as u64, ctx.r11 as u64];
        let top = ctx.frame_addr(0x2c) as *mut i32;
        let bottom_bits = unsafe {
            button_quad(
                ctx.r8,
                &mut ints,
                top,
                ctx.xmm_f32(1).to_bits(),
                ctx.xmm_f32(10).to_bits(),
                ctx.xmm_f32(11).to_bits(),
                ctx.xmm_f32(14).to_bits(),
                ctx.xmm_f32(15).to_bits(),
            )
        };
        ctx.r10 = ints[0] as usize;
        ctx.r11 = ints[1] as usize;
        ctx.set_eax(bottom_bits);
        ctx.xmm[2] = [0; 16];
        ctx.xmm[2][..4].copy_from_slice(&bottom_bits.to_le_bytes());
        Exit::Done
    }
}

/// Bounded cache of `(wrapper -> (raw IDirect3DTexture9*, [width, height]))`
/// avoiding per-widget `IDirect3DTexture9::GetLevelDesc(0)` COM locks in
/// `TEXTURE_SHOWN_HOOK`. Entries are validated by raw texture pointer (guarding
/// against in-place texture swaps) and invalidated on `DESTROY_TEXTURE`,
/// device reset, and shutdown.
const MAX_CACHED_TEXTURES: usize = 4096;

#[derive(Default)]
struct TextureSizeCache {
    entries: HashMap<usize, (usize, [u32; 2])>,
}

impl TextureSizeCache {
    fn get(&self, wrapper: usize, raw_texture: usize) -> Option<[u32; 2]> {
        let &(cached_raw, dims) = self.entries.get(&wrapper)?;
        (cached_raw == raw_texture).then_some(dims)
    }

    fn insert(&mut self, wrapper: usize, raw_texture: usize, dims: [u32; 2]) {
        if self.entries.len() >= MAX_CACHED_TEXTURES && !self.entries.contains_key(&wrapper) {
            self.entries.clear();
        }
        self.entries.insert(wrapper, (raw_texture, dims));
    }

    fn remove(&mut self, wrapper: usize) {
        self.entries.remove(&wrapper);
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

static TEXTURE_SIZES: LazyLock<Mutex<TextureSizeCache>> = LazyLock::new(Default::default);

/// Invalidates cached texture dimensions when `DESTROY_TEXTURE` (`0x16d80f0`)
/// frees `wrapper`.
pub(super) fn texture_destroyed(wrapper: usize) {
    TEXTURE_SIZES.lock().unwrap_or_else(|e| e.into_inner()).remove(wrapper);
}

/// Clears cached text-texture dimensions on D3D9 device reset or shutdown.
pub(super) fn clear_caches() {
    TEXTURE_SIZES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

unsafe fn texture_dimensions(wrapper: usize, raw: *mut c_void) -> Option<[u32; 2]> {
    let raw_key = raw as usize;
    if let Some(dims) = TEXTURE_SIZES.lock().unwrap_or_else(|e| e.into_inner()).get(wrapper, raw_key) {
        return Some(dims);
    }
    let texture = unsafe { IDirect3DTexture9::from_raw_borrowed(&raw) }?;
    let mut desc = D3DSURFACE_DESC::default();
    if let Err(e) = unsafe { texture.GetLevelDesc(0, &mut desc) } {
        log_once!("text pixels: GetLevelDesc failed in texture_shown: {e}");
        return None;
    }
    let dims = [desc.Width, desc.Height];
    TEXTURE_SIZES.lock().unwrap_or_else(|e| e.into_inner()).insert(wrapper, raw_key, dims);
    Some(dims)
}

unsafe fn current_viewport(raw_texture: *mut c_void) -> Option<D3DVIEWPORT9> {
    if let Some(result) = fill::with_device(|device| {
        let mut viewport = D3DVIEWPORT9::default();
        match unsafe { device.GetViewport(&mut viewport) } {
            Ok(()) => Some(viewport),
            Err(e) => {
                log_once!("text pixels: GetViewport failed in texture_shown: {e}");
                None
            }
        }
    }) {
        return result;
    }
    let texture = unsafe { IDirect3DTexture9::from_raw_borrowed(&raw_texture) }?;
    let device = match unsafe { texture.GetDevice() } {
        Ok(d) => d,
        Err(e) => {
            log_once!("text pixels: GetDevice failed in texture_shown: {e}");
            return None;
        }
    };
    let mut viewport = D3DVIEWPORT9::default();
    if let Err(e) = unsafe { device.GetViewport(&mut viewport) } {
        log_once!("text pixels: GetViewport failed in texture_shown: {e}");
        return None;
    }
    Some(viewport)
}

/// The text texture of `element` is shown with `matrix`, which goes to the
/// vertex shader's constants next.
unsafe fn texture_shown(element: TextTexture, matrix: *mut [f32; 16]) {
    unsafe {
        let wrapper = element.texture_raw();
        // A texture a power of two across shows only the part of it the text
        // takes.
        if wrapper == 0 || buttons::powers_of_two() {
            return;
        }
        // Pure-memory early exits before touching cached state or D3D9:
        // skip degenerate, clipped/rotated, and non-plain-2D text elements.
        let size = element.size().read_array_raw();
        let (width, height) = (size[0] as f32, size[1] as f32);
        if width < 1.0 || height < 1.0 {
            return;
        }
        let [ex, ey] = element.extent().read_array_raw();
        if (ex, ey) != (width, height) {
            return;
        }
        let m = &mut *matrix;
        if !Transform::is_plain_2d(m) {
            return;
        }
        let raw = *(wrapper as *const *mut c_void);
        if raw.is_null() {
            return;
        }
        let Some(texels) = texture_dimensions(wrapper, raw) else { return };
        let Some(viewport) = current_viewport(raw) else { return };
        let Some(t) = Transform::new(m, &viewport) else { return };
        let [cx, cy] = element.corner().read_array_raw();
        if let Some(shown) = show(t, (cx, cy), (ex, ey), size, texels) {
            shown.write(m, &viewport);
        }
    }
}

mid_hook! {
    /// Replaces `mov r9d, -1; lea r8, [rbp-0x40]` as a text texture is shown:
    /// the element is in `rbx`, the matrix at the game's `[rbp-0x40]`.
    TEXTURE_SHOWN_HOOK(ctx) -> Done = TEXTURE_SHOWN_DONE => {
        if let Some(element) = TextTexture::from_addr(ctx.rbx) {
            unsafe { texture_shown(element, ctx.frame_addr(-0x40) as *mut [f32; 16]) };
        }
        ctx.set_r9d(u32::MAX);
        ctx.r8 = ctx.frame_addr(-0x40);
        Exit::Done
    }
}

pub fn points() -> Vec<Point> {
    vec![
        Point::mid_hook(MAIN_TEXT_BEGIN, "48 c7 c0 ff ff ff ff", "text drawing begins", &MAIN_TEXT_BEGIN_HOOK),
        Point::mid_hook(MAIN_TEXT_QUAD, "0f bf 02 66 41 0f 6e 86 78 09 00 00", "text drawing glyph corners", &MAIN_TEXT_QUAD_HOOK)
            .uses(&[BitmapFont::PAGE_SIZE]),
        Point::mid_hook(BUTTON_TEXT_BEGIN, "48 89 45 e8 8b d6 89 55 f0", "button text drawing begins", &BUTTON_TEXT_BEGIN_HOOK),
        Point::mid_hook(BUTTON_QUAD, "f3 0f 2c c1 66 0f 6e d0", "button text glyph corners", &BUTTON_QUAD_HOOK),
        // The four corners go into the vertices as floats already.
        Point::write(0x1598594usize, "0f 5b d2", "button text bottom kept", "0f 1f 00"),
        Point::write(0x159859cusize, "0f 5b c0", "button text left kept", "0f 1f 00"),
        Point::write(0x1598601usize, "0f 5b ff", "button text top kept", "0f 1f 00"),
        Point::write(0x1598643usize, "0f 5b c0", "button text right kept", "0f 1f 00"),
        Point::mid_hook(TEXTURE_SHOWN, "41 b9 ff ff ff ff 4c 8d 45 c0", "text texture matrix", &TEXTURE_SHOWN_HOOK),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn viewport(width: u32, height: u32) -> D3DVIEWPORT9 {
        D3DVIEWPORT9 { X: 0, Y: 0, Width: width, Height: height, MinZ: 0.0, MaxZ: 1.0 }
    }

    /// The interface's projection at 3840x2160 and a scale of `s`, moved by
    /// `(tx, ty)`, as the game sets it.
    fn screen(s: f32, tx: f32, ty: f32) -> Transform {
        let (w, h) = (3840.0 / s, 2160.0 / s);
        let mut m = [0f32; 16];
        (m[0], m[5], m[10], m[12], m[13], m[15]) = (2.0 / w, 2.0 / h, 1.0, tx, ty, 1.0);
        Transform::new(&m, &viewport(3840, 2160)).unwrap()
    }

    fn on_pixel_edges(t: Transform, origin: (f32, f32), q: Quad) {
        let px = |v: f32| t.ax * (v + origin.0) + t.bx + 0.5;
        let py = |v: f32| t.ay * (v + origin.1) + t.by + 0.5;
        for e in [px(q.left), px(q.right), py(q.top), py(q.bottom)] {
            assert!((e - e.round()).abs() < 1e-3, "{e} is no pixel edge in {q:?}");
        }
    }

    #[test]
    fn glyphs_drawn_a_texel_to_a_pixel_land_on_pixel_edges_whole_texels_wide() {
        for (s, tx) in [(1.5f32, 0.56875f32), (1.6, -0.22416669), (1.0, 0.3)] {
            let t = screen(s, tx, -0.1377778);
            // A 22 by 21 glyph at a pen between pixels, as main text has it.
            let exact = Quad { left: 103.3, right: 103.3 + 22.0 / s, bottom: 40.1, top: 40.1 + 21.0 / s };
            let q = snap(t, (-0.5, 0.5), exact, 22, 21).unwrap();
            on_pixel_edges(t, (-0.5, 0.5), q);
            assert!((t.ax * (q.right - q.left) - 22.0).abs() < 1e-3);
            assert!((-t.ay * (q.top - q.bottom) - 21.0).abs() < 1e-3);
            // Moved by less than a pixel.
            assert!((t.ax * (q.left - exact.left)).abs() <= 1.0);
        }
    }

    #[test]
    fn a_text_texture_slightly_denser_than_the_glyphs_still_takes_them_whole() {
        // 149 by 31 GUI units drawn into a texture of 239 by 50 pixels, as a
        // button's text is at 1.6: 1.604 and 1.613 pixels a unit.
        let mut m = [0f32; 16];
        (m[0], m[5], m[10], m[12], m[13], m[15]) = (2.0 / 149.0, 2.0 / 31.0, 1.0, -1.0, -1.0, 1.0);
        let t = Transform::new(&m, &viewport(239, 50)).unwrap();
        let glyph = |pen: f32| Quad { left: pen, right: pen + 13.75, bottom: 9.125, top: 22.25 };
        let (a, b) = (snap(t, (-0.5, 0.5), glyph(46.5), 22, 21).unwrap(), snap(t, (-0.5, 0.5), glyph(46.5 + 13.75 * 20.0), 22, 21).unwrap());
        on_pixel_edges(t, (-0.5, 0.5), a);
        on_pixel_edges(t, (-0.5, 0.5), b);
        assert!((t.ax * (a.right - a.left) - 22.0).abs() < 1e-3);
        // Twenty glyphs on, still 22 pixels a glyph: the texture's slightly
        // larger unit does not spread them.
        assert!((t.ax * (b.left - a.left) - 440.0).abs() < 1e-2, "{}", t.ax * (b.left - a.left));
    }

    #[test]
    fn glyphs_stretched_by_the_interface_scale_are_left_alone() {
        // A bitmap font's 12-pixel glyph at a scale of 1, drawn 1.6 times
        // larger.
        let t = screen(1.6, 0.0, 0.0);
        let exact = Quad { left: 10.0, right: 22.0, bottom: 0.0, top: 14.0 };
        assert_eq!(snap(t, (-0.5, 0.5), exact, 12, 14), None);
    }

    #[test]
    fn only_a_plain_projection_has_pixels() {
        let mut m = [0f32; 16];
        (m[0], m[5], m[10], m[15]) = (0.001, 0.001, 1.0, 1.0);
        assert!(Transform::new(&m, &viewport(100, 100)).is_some());
        m[1] = 0.0005;
        assert_eq!(Transform::new(&m, &viewport(100, 100)), None);
    }

    /// A text texture's matrix at 3840x2160 and a scale of `s`, for an
    /// element at `place` in GUI units, y from the bottom.
    fn placed(s: f32, place: (f32, f32)) -> [f32; 16] {
        let (w, h) = (3840.0 / s, 2160.0 / s);
        let mut m = [0f32; 16];
        (m[0], m[5], m[10], m[12], m[13], m[15]) = (2.0 / w, 2.0 / h, 1.0, 2.0 * place.0 / w - 1.0, 2.0 * place.1 / h - 1.0, 1.0);
        m
    }

    #[test]
    fn a_text_texture_made_a_texel_to_a_pixel_is_shown_on_pixel_edges_at_its_size() {
        // The treasury tooltip at 1.5 and a button's text at 1.6, both at
        // places between pixels; the mesh starts at the half pixel.
        let v = viewport(3840, 2160);
        let corner = (-0.5, 0.5);
        for (s, size, texels, place) in [(1.5f32, [358, 292], [537, 438], (1001.0, 517.0)), (1.6, [149, 31], [239, 50], (931.0, 420.0))] {
            let mut m = placed(s, place);
            let t = Transform::new(&m, &v).unwrap();
            let shown = show(t, corner, (size[0] as f32, size[1] as f32), size, texels).unwrap();
            shown.write(&mut m, &v);
            let back = Transform::new(&m, &v).unwrap();
            for (a, b) in [(back.ax, shown.ax), (back.bx, shown.bx), (back.ay, shown.ay), (back.by, shown.by)] {
                assert!((a - b).abs() < 1e-2, "{back:?} is not {shown:?}");
            }
            let (left, bottom) = (back.ax * corner.0 + back.bx + 0.5, back.ay * corner.1 + back.by + 0.5);
            let (right, top) = (left + back.ax * size[0] as f32, bottom + back.ay * size[1] as f32);
            for e in [left, right, bottom, top] {
                assert!((e - e.round()).abs() < 1e-2, "{e} is no pixel edge");
            }
            assert!((right - left - texels[0] as f32).abs() < 1e-2 && (bottom - top - texels[1] as f32).abs() < 1e-2);
            // Moved by half a pixel at most.
            assert!((left - 0.5 - (t.ax * corner.0 + t.bx)).abs() <= 0.5);
            assert!((bottom - 0.5 - (t.ay * corner.1 + t.by)).abs() <= 0.5);
        }
    }

    #[test]
    fn a_text_texture_stretched_by_the_interface_scale_is_left_alone() {
        // A bitmap font's text, drawn a texel to a GUI unit.
        let t = Transform::new(&placed(1.5, (1001.0, 517.0)), &viewport(3840, 2160)).unwrap();
        assert_eq!(show(t, (-0.5, 0.5), (358.0, 292.0), [358, 292], [358, 292]), None);
    }

    #[test]
    fn a_cut_or_turned_mesh_is_left_alone() {
        let t = Transform::new(&placed(1.5, (1001.0, 517.0)), &viewport(3840, 2160)).unwrap();
        assert!(show(t, (-0.5, 0.5), (358.0, 292.0), [358, 292], [537, 438]).is_some());
        assert_eq!(show(t, (-0.5, 0.5), (356.0, 292.0), [358, 292], [537, 438]), None);
        assert_eq!(show(t, (-0.5, 0.5), (350.1, 300.3), [358, 292], [537, 438]), None);
    }

    #[test]
    fn texture_size_cache_hits_detects_pointer_swap_invalidates_and_bounds_size() {
        let mut cache = TextureSizeCache::default();
        cache.insert(0x1000, 0xaaaa, [239, 50]);
        assert_eq!(cache.get(0x1000, 0xaaaa), Some([239, 50]));
        // Raw texture pointer swapped in place under the same wrapper must miss.
        assert_eq!(cache.get(0x1000, 0xbbbb), None);
        cache.insert(0x1000, 0xbbbb, [300, 60]);
        assert_eq!(cache.get(0x1000, 0xbbbb), Some([300, 60]));
        // Destruction invalidates the wrapper entry.
        cache.remove(0x1000);
        assert_eq!(cache.get(0x1000, 0xbbbb), None);
        // Bounding prevents unbounded growth across long sessions.
        for i in 0..MAX_CACHED_TEXTURES {
            cache.insert(0x2000 + i * 8, 0x10000 + i, [10, 10]);
        }
        assert_eq!(cache.entries.len(), MAX_CACHED_TEXTURES);
        cache.insert(0xdead_beef, 0x9999, [42, 24]);
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.get(0xdead_beef, 0x9999), Some([42, 24]));
        cache.clear();
        assert!(cache.entries.is_empty());
    }
}
