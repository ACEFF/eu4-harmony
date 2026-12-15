//! The names on the map drawn from distance fields
//! (docs/game/interface/map-name-shader.md).
//! The map draws its names with a shader of its own, `gfx/FX/mapname.shader`,
//! which magnifies its font's page with a linear filter, so at the closest
//! zoom each texel of the page is spread over three or four pixels and the
//! names blur (research/map-name-shader.md). So the map font's page holds, for
//! each glyph, the signed distance from its ink's edge, and the shader,
//! changed as the game reads it, draws the ink from it, anti-aliased over one
//! pixel of the screen at any zoom, and the fixed map outline when enabled,
//! by its distance from the ink (`outline`).
//!
//! The page is made when the font loads, before the map's setup reads the
//! shader; it holds distances only when the shader as the game will read it
//! has the line the change replaces, and the shader is changed only when the
//! page holds them.
use super::distance;
use super::outline::Outline;
use eu4_harmony_core_fonts::system_font::Bitmap;
use eu4_harmony_core_native::physfs;
use eu4_harmony_core_native::points::Point;
use eu4_harmony_core_native::splice::{Addition, Plan};
use std::fmt::Write;
use std::sync::Mutex;

/// The font the map draws its names in: it asks for it by this name (0x10a36a2)
/// and keeps it at `map+0x4d0`. Nothing else draws in it.
pub const MAP_FONT: &[u8] = b"tahoma_60";
/// The map names' shader, as the map asks for it (with `.lua` for `.shader`).
const SHADER: &str = "gfx/FX/mapname.shader";
/// The pixel shader's read of the page, which the change replaces.
const SAMPLE: &str = "tex2D( DiffuseTexture, v.vTexCoord )";
/// What it becomes: [`decoder`]'s function.
const DECODED: &str = "Eu4HarmonyMapName( v.vTexCoord )";

/// The least distance a field holds on each side of the edge, in texels:
/// enough for the ink's anti-aliasing at the page's own size and for two mip
/// levels below it, where the glyphs' boxes still keep them apart.
const LEAST_SPREAD: u32 = 4;

/// How far from the edge a page's fields reach, in texels, on each side: past
/// the outline's reach, where its opacity is 0, or [`LEAST_SPREAD`].
pub fn spread(outline: Option<&Outline>) -> u32 {
    outline.map_or(LEAST_SPREAD, |o| o.reach() + 2).max(LEAST_SPREAD)
}

/// Reusable scratch buffers for [`field_bytes_with`], keeping SDF generation
/// allocation-free across consecutive map glyphs.
#[derive(Default)]
pub struct FieldScratch {
    coverage: Vec<u8>,
    edges: Vec<bool>,
    dist: distance::Scratch,
}

impl FieldScratch {
    pub const fn new_const() -> Self {
        Self { coverage: Vec::new(), edges: Vec::new(), dist: distance::Scratch::new() }
    }

    /// Releases all retained buffers (called on teardown or after an unusually
    /// large glyph so framework heap stays bounded).
    pub fn release(&mut self) {
        self.coverage = Vec::new();
        self.edges = Vec::new();
        self.dist.release();
    }
}

/// Computes `bitmap`'s signed distance field directly into `out_bytes`
/// (A8R8G8B8, white RGB with SDF alpha) using reusable `scratch` buffers.
///
/// Matches [`field`] (within 1 ULP for non-power-of-two `spread` via reciprocal
/// scaling) while avoiding intermediate `Vec<u32>` allocations, integer
/// modulo/division in edge detection, and `sqrt()` on pixels past `spread + 0.5`
/// where the clamped output is already 0 or 255.
pub fn field_bytes_with(bitmap: &Bitmap, spread: u32, scratch: &mut FieldScratch) -> (Bitmap, Vec<u8>) {
    let (width, height) = (bitmap.width + 2 * spread, bitmap.height + 2 * spread);
    let (w, h) = (width as usize, height as usize);
    let len = w * h;
    scratch.coverage.clear();
    scratch.coverage.resize(len, 0);
    let pad = spread as usize;
    let bw = bitmap.width as usize;
    for y in 0..bitmap.height as usize {
        let from = y * bw;
        let to = (y + pad) * w + pad;
        scratch.coverage[to..to + bw].copy_from_slice(&bitmap.alpha[from..from + bw]);
    }

    scratch.edges.clear();
    scratch.edges.resize(len, false);
    let cov = &scratch.coverage;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let i = row + x;
            let c = cov[i];
            if (1..=254).contains(&c) {
                scratch.edges[i] = true;
                continue;
            }
            let opposite = 255 - c;
            let touches = (x > 0 && cov[i - 1] == opposite)
                || (x + 1 < w && cov[i + 1] == opposite)
                || (y > 0 && cov[i - w] == opposite)
                || (y + 1 < h && cov[i + w] == opposite);
            scratch.edges[i] = touches;
        }
    }

    let (sq, idx) = distance::nearest_squared_with(&scratch.edges, width, height, &mut scratch.dist);
    let mut alpha = vec![0u8; len];
    let mut bytes = vec![0xffu8; len * 4];
    let inv_range = 1.0 / (2 * spread) as f32;
    // Since `0.5 - cov[edge] / 255.0` lies in `[-0.5, 0.5]`, any pixel with
    // `d >= spread + 0.5` clamps strictly to 255 (inside ink) or 0 (outside),
    // so `sqrt()` is unnecessary for the outer ~75% of the padded glyph box.
    let clamp_dist = spread as f32 + 0.5;
    let clamp_sq = clamp_dist * clamp_dist;
    for i in 0..len {
        let inside = cov[i] >= 0x80;
        let d_sq = sq[i];
        let a = if d_sq >= clamp_sq {
            if inside {
                255
            } else {
                0
            }
        } else {
            let d = d_sq.sqrt();
            let signed = if inside { -d } else { d } + 0.5 - cov[idx[i]] as f32 / 255.0;
            ((0.5 - signed * inv_range).clamp(0.0, 1.0) * 255.0).round() as u8
        };
        alpha[i] = a;
        bytes[i * 4 + 3] = a;
    }

    let spread_i = spread as i32;
    (Bitmap { width, height, left: bitmap.left - spread_i, top: bitmap.top - spread_i, advance: bitmap.advance, alpha }, bytes)
}

/// The field of a glyph whose coverage is `bitmap`: a bitmap larger by
/// `spread` on every side, whose alpha is 0.5 on the ink's edge, falling to 0
/// `spread` texels outside it and rising to 1 as far inside, and its pixels as
/// 0xAARRGGBB, white. The edge is found to a fraction of a texel from the
/// coverage: it runs through the pixels the ink covers in part, at a place
/// their coverage gives, and between whole ink and none where they touch.
#[cfg(test)]
pub fn field(bitmap: &Bitmap, spread: u32) -> (Bitmap, Vec<u32>) {
    let mut scratch = FieldScratch::default();
    let (out, bytes) = field_bytes_with(bitmap, spread, &mut scratch);
    let pixels = bytes.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    (out, pixels)
}

/// How the map's shader draws the names from the fields.
#[derive(Clone, Debug, PartialEq)]
pub struct Shading {
    /// The fields' spread, in texels ([`spread`]).
    pub spread: u32,
    /// The ink's color, 0xRRGGBB.
    pub ink: u32,
    /// The outline around it, if any.
    pub outline: Option<Outline>,
}

/// The shading of the map font's page, once it holds fields.
static SHADING: Mutex<Option<Shading>> = Mutex::new(None);

/// The map font's page holds fields, to be drawn so.
pub fn shade(shading: Shading) {
    *SHADING.lock().unwrap_or_else(|e| e.into_inner()) = Some(shading);
}

/// A color, 0xRRGGBB, as an HLSL `float3`.
fn float3(color: u32) -> String {
    let channel = |shift: u32| (color >> shift & 0xff) as f32 / 255.0;
    format!("float3( {:.4}f, {:.4}f, {:.4}f )", channel(16), channel(8), channel(0))
}

/// The HLSL function that draws a name's pixel from the page's field: the ink
/// anti-aliased over one pixel of the screen, over the outline at its
/// opacity, interpolated between whole texels of distance from the ink as
/// `outline` draws it; its colors not premultiplied, as the page's were.
fn decoder(shading: &Shading) -> String {
    let mut band = String::new();
    if let Some(outline) = &shading.outline {
        // Each whole texel's opacity, spread linearly to the next.
        band.push_str("\t\t\tfloat t = max( vDistance + 0.5f, 1.0f );\n");
        for (i, &a) in outline.alpha().iter().enumerate() {
            let _ = writeln!(band, "\t\t\tvBand += {:.4}f * saturate( 1.0f - abs( t - {}.0f ) );", a as f32 / 255.0, i + 1);
        }
    }
    let color = shading.outline.as_ref().map_or(0, |o| o.color);
    format!(
        "
		// EU4 Harmony: the font page holds each glyph's distance from its ink's
		// edge, 0.5 on the edge and {spread} texels from it at 0 and 1.
		float4 Eu4HarmonyMapName( float2 vUV )
		{{
			float vDistance = ( 0.5f - tex2D( DiffuseTexture, vUV ).a ) * {range}.0f;
			float vPixel = max( length( float2( ddx( vDistance ), ddy( vDistance ) ) ), 0.0001f );
			float vInk = saturate( 0.5f - vDistance / vPixel );
			float vBand = 0.0f;
{band}			float vAlpha = vInk + vBand * ( 1.0f - vInk );
			float3 vColor = ( {ink} * vInk + {color} * ( vBand * ( 1.0f - vInk ) ) ) / max( vAlpha, 0.0001f );
			return float4( vColor, vAlpha );
		}}
",
        spread = shading.spread,
        range = 2 * shading.spread,
        ink = float3(shading.ink),
        color = float3(color),
    )
}

/// The map names' shader `text` drawing from fields: the decoder put at the
/// start of the pixel shader's code, and the page's read through it. An error
/// when the text has not the one read it changes.
fn decoded(text: &str, shading: &Shading) -> eu4_harmony_core_base::Result<String> {
    let at = text.find(SAMPLE).ok_or("the pixel shader does not read the page as the game's does")?;
    if text[at + SAMPLE.len()..].contains(SAMPLE) {
        return Err("the pixel shader reads the page more than once".into());
    }
    let code = text[..at].rfind("[[").ok_or("the page is read outside a shader's code")? + 2;
    Ok(format!("{}{}{}{}", &text[..code], decoder(shading), &text[code..at], DECODED) + &text[at + SAMPLE.len()..])
}

/// Whether the map names' shader, as the game will read it, can draw from
/// fields; why not otherwise.
pub fn shader_decodes() -> eu4_harmony_core_base::Result<()> {
    let text = String::from_utf8(physfs::read(SHADER)?).map_err(|_| format!("{SHADER} is not UTF-8"))?;
    decoded(&text, &Shading { spread: LEAST_SPREAD, ink: 0, outline: None }).map(|_| ())
}

/// The change to the shader's text: none until the map font's page holds
/// fields.
fn edit(text: &str) -> eu4_harmony_core_base::Result<String> {
    match &*SHADING.lock().unwrap_or_else(|e| e.into_inner()) {
        Some(shading) => decoded(text, shading),
        None => Ok(text.to_string()),
    }
}

pub fn plan(plan: &mut Plan) {
    plan.add(&physfs::normalize(SHADER), Addition::Edit { what: "the map names' shader", edit });
}

pub fn points() -> Vec<Point> {
    vec![
        // The map's setup builds the name as a string, 9 bytes from 0x1d57b78,
        // and keeps the font it finds at `map+0x4d0` (0x10a36d6).
        Point::keep(0x10a36a2usize, "48 c7 44 24 50 09 00 00 00 f2 0f 10 05 c5 44 cb 00", "the map asks for its font by name"),
        Point::keep(0x1d57b78usize, "74 61 68 6f 6d 61 5f 36 30 00", "the map font's name"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The game's `gfx/FX/mapname.shader`, its pixel shader.
    const PIXEL_SHADER: &str = "PixelShader =
{
	MainCode PixelShader
	[[
		float4 main( VS_OUTPUT v ) : PDX_COLOR
		{
			float4 vSample = tex2D( DiffuseTexture, v.vTexCoord );
			vSample.a *= vTargetOpacity_Fade.x * vTargetOpacity_Fade.y;
			return vSample;
		}
	]]
}
";

    fn value(field: &Bitmap, x: u32, y: u32) -> u8 {
        field.alpha[(y * field.width + x) as usize]
    }

    #[test]
    fn a_field_is_half_on_the_edge() {
        // A block of ink in a 16×16 glyph, rows and columns 2 to 13, its
        // right column covered by half.
        let mut alpha = vec![0u8; 256];
        for y in 2..14 {
            for x in 2..14 {
                alpha[y * 16 + x] = if x == 13 { 128 } else { 255 };
            }
        }
        let bitmap = Bitmap { width: 16, height: 16, left: 1, top: -15, advance: 17.0, alpha };
        let (field, pixels) = field(&bitmap, 4);
        assert_eq!((field.width, field.height, field.left, field.top, field.advance), (24, 24, -3, -19, 17.0));
        // Spread 4: a texel of distance is 1/8 of the range, about 32.
        let at = |x: u32| value(&field, 4 + x, 4 + 8);
        // The edge through the middle of the half-covered column.
        assert_eq!(at(13), 128);
        assert!(at(14).abs_diff(96) <= 1, "{}", at(14));
        // On the left, the edge between whole ink and none, half a texel
        // from either.
        assert!(at(1).abs_diff(112) <= 1, "{}", at(1));
        assert!(at(2).abs_diff(143) <= 1, "{}", at(2));
        // Five texels in and more, past the spread: 1.
        assert_eq!(at(8), 255);
        // Far outside: 0.
        assert_eq!(value(&field, 0, 0), 0);
        assert_eq!(pixels[0], 0x00ff_ffff);
        assert_eq!(pixels[(12 * 24 + 12) as usize], 0xffff_ffff);
    }

    #[test]
    fn the_spread_reaches_past_the_outline() {
        assert_eq!(spread(None), 4);
        let outline = Outline::new(0x80_8080, &[0x40, 0x20, 0x10, 0x08]);
        assert_eq!(outline.reach(), 4);
        assert_eq!(spread(Some(&outline)), 6);
        assert_eq!(spread(Some(&Outline::map_default())), 8);
    }

    #[test]
    fn the_shader_reads_the_page_through_the_decoder() {
        let shading = Shading { spread: 8, ink: 0x100c10, outline: None };
        let text = decoded(PIXEL_SHADER, &shading).unwrap();
        assert!(text.contains("float4 vSample = Eu4HarmonyMapName( v.vTexCoord );"), "{text}");
        assert!(!text.contains(SAMPLE));
        // The decoder before `main`, inside the shader's code.
        let (code, decoder, main) = (text.find("[[").unwrap(), text.find("float4 Eu4HarmonyMapName").unwrap(), text.find("float4 main").unwrap());
        assert!(code < decoder && decoder < main);
        assert!(text.contains("* 16.0f;") && text.contains("float3( 0.0627f, 0.0471f, 0.0627f )"));
        assert!(!text.contains("vBand +="));
        // A shader that reads the page otherwise, or twice, is left alone.
        assert!(decoded(&PIXEL_SHADER.replace(SAMPLE, "tex2D( DiffuseTexture, vUV )"), &shading).is_err());
        assert!(decoded(&format!("{PIXEL_SHADER}{PIXEL_SHADER}"), &shading).is_err());
    }

    #[test]
    fn the_outline_falls_off_as_its_page_draws_it() {
        let outline = Outline::map_default();
        let text = decoder(&Shading { spread: spread(Some(&outline)), ink: super::super::outline::MAP_INK, outline: Some(outline) });
        assert!(text.contains("vBand += 0.7451f * saturate( 1.0f - abs( t - 1.0f ) );"), "{text}");
        assert!(text.contains("vBand += 0.5529f * saturate( 1.0f - abs( t - 2.0f ) );"), "{text}");
        assert!(text.contains("float3( 0.5137f, 0.5098f, 0.5137f )"), "{text}");
    }
}
