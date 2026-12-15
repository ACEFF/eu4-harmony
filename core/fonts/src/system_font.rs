//! Glyphs from system and bundled fonts (GLOSSARY), drawn with DirectWrite
//! into 8-bit coverage bitmaps, anti-aliased across and down: for every
//! character the game draws (ADR game-text-in-system-fonts). Anti-aliased
//! across only, as DirectWrite's natural mode draws, the slanting strokes of
//! Chinese characters show steps.
//!
//! Font files placed in `fonts/` beside the loaded core DLL are added to a
//! private DirectWrite font collection and checked before Windows' system
//! fonts, so default Chinese fonts work without installing them in Windows.
//!
//! A character goes to the first of the chosen family and the fallback
//! families that has it, in the chosen weight when that family has it, else
//! the weight just below ([`weight_for`]). Weights are only those a family's
//! maker made; none is simulated.
use eu4_harmony_core_base::Result;
use eu4_harmony_loc::Language;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};
use windows::core::{Interface, HSTRING};
use windows::Win32::Graphics::DirectWrite::*;

/// Families tried after the chosen one, in groups: Latin, Greek and Cyrillic
/// letters; Simplified Chinese; Traditional Chinese; Japanese; Korean; the
/// rest of Unicode.
const LETTERS: &[&str] = &["Segoe UI"];
const SIMPLIFIED: &[&str] = &["Microsoft YaHei", "SimSun", "SimSun-ExtB", "SimSun-ExtG", "FZPingXianYaSongS-R-GB"];
const TRADITIONAL: &[&str] = &["Microsoft JhengHei", "MingLiU", "MingLiU-ExtB"];
const JAPANESE: &[&str] = &["Yu Gothic", "Meiryo", "Source Han Serif JP"];
const KOREAN: &[&str] = &["Malgun Gothic", "Godo M"];
const OTHERS: &[&str] = &["Segoe UI Symbol", "Segoe UI Emoji", "Nirmala UI"];

/// The families tried after the chosen one for `language`, in order: its
/// own group first, so that a character Chinese, Japanese and Korean share
/// takes the shape its reader writes it in.
fn fallback(language: Language) -> impl Iterator<Item = &'static str> {
    let own = match language {
        Language::SimpChinese => SIMPLIFIED,
        Language::TradChinese => TRADITIONAL,
        Language::Japanese => JAPANESE,
        Language::Korean => KOREAN,
        _ => LETTERS,
    };
    std::iter::once(own)
        .chain([LETTERS, SIMPLIFIED, TRADITIONAL, JAPANESE, KOREAN, OTHERS].into_iter().filter(move |g| !std::ptr::eq(*g, own)))
        .flatten()
        .copied()
}

pub use eu4_harmony_core_base::settings::{Face, REGULAR};

/// Normalized vertical layout metrics for a font face (in ems), separating the
/// 100% sizing ratio (`em_per_line`), the vertical ink envelope (`ascent`,
/// `descent`), and the optical center (`optical_center`) aligned to the line
/// midpoint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineMetrics {
    /// Em size per pixel of line height at 100% scale.
    pub em_per_line: f32,
    /// Reach above the baseline, in ems.
    pub ascent: f32,
    /// Reach below the baseline, in ems.
    pub descent: f32,
    /// Optical vertical center above the baseline, in ems.
    /// [`scaled_metrics`] aligns this point to the line midpoint (`0.5 * line`).
    pub optical_center: f32,
}

impl LineMetrics {
    /// Uncalibrated line metrics directly from font `ascent` and `descent`
    /// (in ems), where 100% fits `ascent + descent` exactly into the line.
    pub const fn from_ascent_descent(ascent: f32, descent: f32) -> Self {
        Self { em_per_line: 1.0 / (ascent + descent), ascent, descent, optical_center: 0.5 * (ascent - descent) }
    }
}

/// Fallback line metrics when a font's metrics cannot be read.
pub const DEFAULT_LINE_METRICS: LineMetrics = LineMetrics::from_ascent_descent(0.9, 0.25);

/// Maximum vertical padding (in ems) kept above the measured ink ascent or
/// below the measured ink descent when trimming excess `OS/2` win padding.
/// Fonts whose `usWinAscent`/`usWinDescent` already sit within this margin of
/// their ink keep their sizing metrics unchanged; heavily padded fonts have
/// only the excess dead air trimmed.
const MAX_PADDING_EM: f32 = 0.05;
/// Sanity lower bound on measured ink span to guard against corrupt/empty fonts.
const MIN_ENVELOPE_SPAN: f32 = 0.40;
/// Reference em size (in pixels) used when querying glyph ink bounds from DirectWrite.
const OPTICAL_PROBE_EM: f32 = 200.0;

/// Script buckets for measuring the vertical ink envelope in the player's language.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ScriptGroup {
    SimpChinese,
    TradChinese,
    Japanese,
    Korean,
    Cyrillic,
    Latin,
}

/// Whether optical calibration targets UI text boxes or the 3D map font.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum OpticalTarget {
    Ui,
    Map,
}

impl ScriptGroup {
    fn for_language(language: Language) -> Self {
        match language {
            Language::SimpChinese => Self::SimpChinese,
            Language::TradChinese => Self::TradChinese,
            Language::Japanese => Self::Japanese,
            Language::Korean => Self::Korean,
            Language::Russian => Self::Cyrillic,
            _ => Self::Latin,
        }
    }

    /// Upper bound on primary-body ink height as a fraction of line height at
    /// 100%. UI roles cap CJK at `0.84` to rein in tightly packed `usWin = 1.00`
    /// fonts while leaving well-proportioned UI fonts untouched; map fonts cap
    /// CJK at `0.76`, matching the visual ink height of the bundled Simplified
    /// Chinese map font (`FZShengShiKaiShuS-EB-GB`) as the cross-language 100%
    /// reference standard.
    const fn max_body(self, target: OpticalTarget) -> f32 {
        match (self, target) {
            (Self::SimpChinese | Self::TradChinese | Self::Japanese | Self::Korean, OpticalTarget::Ui) => 0.84,
            (Self::SimpChinese | Self::TradChinese | Self::Japanese | Self::Korean, OpticalTarget::Map) => 0.76,
            (Self::Cyrillic | Self::Latin, _) => 0.65,
        }
    }

    /// Representative primary-script glyphs whose average ink height checks
    /// [`Self::max_body`]; if the font lacks all of them (for example a Latin
    /// console font in a CJK language), measurement falls back to Latin.
    const fn primary_sample(self) -> &'static str {
        match self {
            Self::SimpChinese => "永国中汉",
            Self::TradChinese => "永國中華",
            Self::Japanese => "永国漢",
            Self::Korean => "한글가나",
            Self::Cyrillic => "НH",
            Self::Latin => "H",
        }
    }

    /// Lowercase x-height sample used together with [`Self::primary_sample`] to
    /// locate the visual center of bicameral scripts (Latin and Cyrillic).
    /// CJK scripts use the primary ideograph/syllable ink center directly.
    const fn x_height_sample(self) -> Option<&'static str> {
        match self {
            Self::SimpChinese | Self::TradChinese | Self::Japanese | Self::Korean => None,
            Self::Cyrillic => Some("хx"),
            Self::Latin => Some("x"),
        }
    }

    /// Whether 100% vertical alignment should clamp the full envelope
    /// (including Latin descenders `g`/`p`/`y`) inside `[0, line]`.
    /// Bicameral scripts keep descenders unclipped; CJK scripts prioritize
    /// centering the ideograph/syllable body inside the line box.
    const fn clamp_full_envelope(self) -> bool {
        matches!(self, Self::Latin | Self::Cyrillic)
    }

    /// Tallest and deepest glyphs commonly drawn in this script, ensuring
    /// calibrated line metrics never clip accented letters or descenders at 100%.
    const fn envelope_sample(self) -> &'static str {
        match self {
            Self::SimpChinese => "永国中汉Hgpy",
            Self::TradChinese => "永國中華Hgpy",
            Self::Japanese => "永国漢あアHgpy",
            Self::Korean => "한글가나Hgpy",
            Self::Cyrillic => "НЁЙДЦЩУHgpy",
            Self::Latin => "HÉÄÅĞİŁŚpgjqyÇĄĘ",
        }
    }
}

/// Measured ink extents (in ems) for a single probed glyph.
#[derive(Clone, Copy, Debug)]
struct GlyphInk {
    /// Reach above the baseline (`>= 0`), in ems.
    ascent: f32,
    /// Reach below the baseline (`>= 0`), in ems.
    descent: f32,
    /// Exact signed midpoint above the baseline (`-0.5 * (top + bottom) / em`).
    center: f32,
    /// Total ink height (`(bottom - top) / em`), in ems.
    height: f32,
}

/// Measured ink bounds (in ems) used to calibrate a font's 100% size and
/// vertical optical alignment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpticalSample {
    /// Average ink height of primary-script glyphs, in ems.
    pub body_height: f32,
    /// Average ink reach above the baseline for primary-script glyphs, in ems.
    pub body_ascent: f32,
    /// Average ink reach below the baseline for primary-script glyphs, in ems.
    pub body_descent: f32,
    /// Target optical center above the baseline, in ems.
    pub optical_center: f32,
    /// Tallest ink reach above the baseline in the envelope sample, in ems.
    pub env_ascent: f32,
    /// Deepest ink reach below the baseline in the envelope sample, in ems.
    pub env_descent: f32,
    /// Clamp `optical_center` to keep the full envelope inside `[0, line]` at 100%.
    pub clamp_envelope: bool,
}

/// Calibrates `raw` (`usWinAscent`/`usWinDescent`) for both 100% sizing and
/// vertical optical centering:
/// 1. Trims excess vertical padding beyond `(env_ascent, env_descent) + MAX_PADDING_EM`
///    (lifts heavily padded fonts that otherwise look too small).
/// 2. Caps `em_per_line` when `body_height / (ascent + descent)` exceeds `max_body`
///    (reigns in tightly packed `usWin = 1.00` fonts that otherwise crowd lines).
/// 3. Sets `optical_center` from the measured primary-glyph ink center so text
///    sits centered inside the line box instead of floating high above Latin
///    descender dead space, clamped to keep the relevant bounds inside `[0, line]`.
pub fn calibrate_line_metrics(raw: LineMetrics, sample: OpticalSample, max_body: f32) -> Option<LineMetrics> {
    let span = sample.env_ascent + sample.env_descent;
    if !raw.ascent.is_finite()
        || !raw.descent.is_finite()
        || raw.ascent < 0.0
        || raw.descent < 0.0
        || !max_body.is_finite()
        || max_body <= 0.0
        || !sample.body_height.is_finite()
        || !sample.body_ascent.is_finite()
        || !sample.body_descent.is_finite()
        || !sample.optical_center.is_finite()
        || !sample.env_ascent.is_finite()
        || !sample.env_descent.is_finite()
        || sample.body_height < 0.25
        || sample.body_ascent < 0.0
        || sample.body_descent < 0.0
        || sample.env_ascent < 0.0
        || sample.env_descent < 0.0
        || span < MIN_ENVELOPE_SPAN
    {
        return None;
    }
    let ascent = raw.ascent.min(sample.env_ascent + MAX_PADDING_EM);
    let descent = raw.descent.min(sample.env_descent + MAX_PADDING_EM);
    let trimmed_span = ascent + descent;
    if !trimmed_span.is_finite() || trimmed_span <= 0.0 {
        return None;
    }
    let em_per_line = (1.0 / trimmed_span).min(max_body / sample.body_height);
    let half_line_em = 0.5 / em_per_line;
    let (guard_ascent, guard_descent) = if sample.clamp_envelope { (sample.env_ascent, sample.env_descent) } else { (sample.body_ascent, sample.body_descent) };
    let min_center = guard_ascent - half_line_em;
    let max_center = half_line_em - guard_descent;
    let optical_center = if min_center <= max_center { sample.optical_center.clamp(min_center, max_center) } else { 0.5 * (min_center + max_center) };
    Some(LineMetrics { em_per_line, ascent, descent, optical_center })
}

/// The em size and baseline (in pixels from the line top) that fit a font into
/// a scaled line box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScaledMetrics {
    pub em: f32,
    pub baseline: f32,
}

/// The em size and baseline (in pixels from the line top) that fit a font with
/// `line_metrics` into a line of `line` pixels, scaled by `scale` (`1.0` at 100%).
///
/// The font's `optical_center` stays aligned to the line midpoint (`0.5 * line`),
/// so uncalibrated metrics reproduce `em = line / (ascent + descent), baseline = em * ascent`
/// at `scale == 1.0`, and optically calibrated or scaled fonts stay visually
/// centered around the line midpoint.
pub fn scaled_metrics(line_metrics: Option<LineMetrics>, line: f32, scale: f32) -> ScaledMetrics {
    let m = line_metrics.unwrap_or(DEFAULT_LINE_METRICS);
    let em = line * m.em_per_line * scale;
    let baseline = 0.5 * line + em * m.optical_center;
    ScaledMetrics { em, baseline }
}

/// Of a family's weights, lightest first, the index of the one that draws
/// `wanted`: that weight, else the heaviest one lighter than it, else the
/// lightest.
fn weight_for(have: &[u16], wanted: u16) -> Option<usize> {
    have.iter().rposition(|&w| w <= wanted).or((!have.is_empty()).then_some(0))
}

fn weight_index_for(have: &[Weight], wanted: u16) -> Option<usize> {
    have.iter().rposition(|w| w.weight <= wanted).or((!have.is_empty()).then_some(0))
}

/// `face` as a family with the weights `have`, lightest first, draws it: in
/// the weight [`weight_for`] picks; None when it has none.
pub fn drawn_in(have: &[u16], face: &Face) -> Option<Face> {
    weight_for(have, face.weight).map(|i| Face::new(face.family.clone(), have[i]))
}

/// DirectWrite's names for its weights.
const NAMES: &[(u16, &str)] = &[
    (100, "Thin"),
    (200, "ExtraLight"),
    (300, "Light"),
    (350, "SemiLight"),
    (400, "Regular"),
    (500, "Medium"),
    (600, "SemiBold"),
    (700, "Bold"),
    (800, "ExtraBold"),
    (900, "Black"),
    (950, "ExtraBlack"),
];

/// The standard DirectWrite weight bucket nearest `weight`
/// (`100, 200, 300, 350, 400, 500, 600, 700, 800, 900, 950`).
pub fn weight_bucket(weight: u16) -> u16 {
    NAMES.iter().min_by_key(|(w, _)| w.abs_diff(weight)).map_or(REGULAR, |&(w, _)| w)
}

/// The name of the standard weight nearest `weight`: for a weight whose font
/// gives it no English name, or that no installed font has.
pub fn weight_name(weight: u16) -> &'static str {
    NAMES.iter().min_by_key(|(w, _)| w.abs_diff(weight)).map_or("Regular", |(_, name)| name)
}

/// The framework localisation key for the standard weight bucket nearest `weight`.
pub fn weight_key(weight: u16) -> &'static str {
    match weight_bucket(weight) {
        100 => "EU4HARMONY_WEIGHT_100",
        200 => "EU4HARMONY_WEIGHT_200",
        300 => "EU4HARMONY_WEIGHT_300",
        350 => "EU4HARMONY_WEIGHT_350",
        500 => "EU4HARMONY_WEIGHT_500",
        600 => "EU4HARMONY_WEIGHT_600",
        700 => "EU4HARMONY_WEIGHT_700",
        800 => "EU4HARMONY_WEIGHT_800",
        900 => "EU4HARMONY_WEIGHT_900",
        950 => "EU4HARMONY_WEIGHT_950",
        _ => "EU4HARMONY_WEIGHT_400",
    }
}

/// One glyph's coverage, positioned against the pen on the baseline.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bitmap {
    pub width: u32,
    pub height: u32,
    /// From the pen to the bitmap's left edge, in pixels.
    pub left: i32,
    /// From the baseline to the bitmap's top edge, in pixels; negative is up.
    pub top: i32,
    /// How far the pen moves, in pixels.
    pub advance: f32,
    /// Row-major coverage, 0..=255, `width * height` bytes.
    pub alpha: Vec<u8>,
}

/// One of a family's weights.
struct Weight {
    weight: u16,
    /// What the font calls it in English.
    name: String,
    font: IDWriteFont,
    /// Lazily created font face and design metrics, reused across every glyph
    /// rasterization instead of calling `CreateFontFace` + `GetMetrics` per glyph.
    /// Stores only `Ok` results so transient failures are not permanently latched.
    face: OnceLock<(IDWriteFontFace, DWRITE_FONT_METRICS)>,
}

impl Weight {
    fn font_face(&self) -> Result<(IDWriteFontFace, DWRITE_FONT_METRICS)> {
        if let Some(cached) = self.face.get() {
            return Ok(cached.clone());
        }
        let created = unsafe {
            let face = self.font.CreateFontFace().map_err(|e| format!("font face: {e}"))?;
            let mut design = DWRITE_FONT_METRICS::default();
            face.GetMetrics(&mut design);
            if design.designUnitsPerEm == 0 {
                return Err("font has zero designUnitsPerEm".into());
            }
            (face, design)
        };
        Ok(self.face.get_or_init(|| created).clone())
    }
}

/// Cache key for optically calibrated line metrics.
type OpticalKey = (String, u16, ScriptGroup, OpticalTarget);

pub struct SystemFonts {
    factory: IDWriteFactory2,
    collection: IDWriteFontCollection,
    /// Private collection built from font files in `fonts/` beside the core,
    /// when any are present.
    bundled: Option<IDWriteFontCollection>,
    /// Each family's weights, lightest first; None when it is not available.
    families: Mutex<HashMap<String, Option<Vec<Weight>>>>,
    /// Cached optical line metrics keyed by `(family, weight, script group, target)`.
    optical: Mutex<HashMap<OpticalKey, Option<LineMetrics>>>,
}

/// Logs bundled font loading once per process instead of every time the
/// settings window queries available fonts.
static LOGGED_BUNDLED: Once = Once::new();

/// Whether `path` has a font file extension DirectWrite's font set builder
/// understands.
fn is_font_file(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"))
}

/// Font files directly inside `dir`, sorted by path for deterministic loading.
fn font_files_in(dir: &Path, log_load: bool) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            if log_load {
                log!("fonts: cannot read bundled font directory {}: {e}", dir.display());
            }
            return Vec::new();
        }
    };
    let mut files: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).filter(|path| path.is_file() && is_font_file(path)).collect();
    files.sort();
    files
}

/// Builds a private DirectWrite font collection from every readable font file
/// in `dir`; None when `dir` has none or DirectWrite lacks `IDWriteFactory5`.
fn load_bundled(factory: &IDWriteFactory2, dir: &Path, log_load: bool) -> Option<IDWriteFontCollection> {
    let files = font_files_in(dir, log_load);
    if files.is_empty() {
        return None;
    }
    unsafe {
        let factory5: IDWriteFactory5 = match factory.cast() {
            Ok(f) => f,
            Err(e) => {
                if log_load {
                    log!("fonts: DirectWrite lacks IDWriteFactory5; skipping bundled fonts in {}: {e}", dir.display());
                }
                return None;
            }
        };
        let builder = match factory5.CreateFontSetBuilder() {
            Ok(b) => b,
            Err(e) => {
                if log_load {
                    log!("fonts: CreateFontSetBuilder failed; skipping bundled fonts: {e}");
                }
                return None;
            }
        };
        let mut added = 0usize;
        for path in &files {
            let wide = HSTRING::from(path.as_os_str());
            match factory5.CreateFontFileReference(&wide, None).and_then(|file| builder.AddFontFile(&file)) {
                Ok(()) => added += 1,
                Err(e) if log_load => log!("fonts: skipping {}: {e}", path.display()),
                Err(_) => {}
            }
        }
        if added == 0 {
            return None;
        }
        let set = match builder.CreateFontSet() {
            Ok(s) => s,
            Err(e) => {
                if log_load {
                    log!("fonts: CreateFontSet failed for bundled fonts: {e}");
                }
                return None;
            }
        };
        let collection = match factory5.CreateFontCollectionFromFontSet(&set) {
            Ok(c) => c,
            Err(e) => {
                if log_load {
                    log!("fonts: CreateFontCollectionFromFontSet failed for bundled fonts: {e}");
                }
                return None;
            }
        };
        if log_load {
            log!("fonts: loaded {added} bundled font file(s) from {}", dir.display());
        }
        match collection.cast() {
            Ok(c) => Some(c),
            Err(e) => {
                if log_load {
                    log!("fonts: failed to cast bundled font collection: {e}");
                }
                None
            }
        }
    }
}

/// The weights of `family` in `collection`: its faces as wide and as upright
/// as its regular one, as their maker made them.
fn load_from(collection: &IDWriteFontCollection, family: &str) -> Option<Vec<Weight>> {
    unsafe {
        let (mut index, mut exists) = (0u32, false.into());
        collection.FindFamilyName(&HSTRING::from(family), &mut index, &mut exists).ok()?;
        if !exists.as_bool() {
            return None;
        }
        let family = collection.GetFontFamily(index).ok()?;
        let regular = family.GetFirstMatchingFont(DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL).ok()?;
        let (stretch, style) = (regular.GetStretch(), regular.GetStyle());
        let mut weights: Vec<Weight> = Vec::new();
        for i in 0..family.GetFontCount() {
            let Ok(font) = family.GetFont(i) else { continue };
            if font.GetStretch() != stretch || font.GetStyle() != style || font.GetSimulations() != DWRITE_FONT_SIMULATIONS_NONE {
                continue;
            }
            let weight = font.GetWeight().0.clamp(1, 999) as u16;
            if weights.iter().any(|w| w.weight == weight) {
                continue;
            }
            let name = font.GetFaceNames().ok().and_then(|names| localized(&names, "en-us")).unwrap_or_else(|| weight_name(weight).to_string());
            weights.push(Weight { weight, name, font, face: OnceLock::new() });
        }
        weights.sort_by_key(|w| w.weight);
        (!weights.is_empty()).then_some(weights)
    }
}

/// Appends families from `collection` that have every character of `text`,
/// skipping any English family name already in `seen`.
fn collect_families_with(collection: &IDWriteFontCollection, text: &str, language: Language, seen: &mut HashSet<String>, out: &mut Vec<(String, String)>) {
    unsafe {
        for i in 0..collection.GetFontFamilyCount() {
            let Ok(family) = collection.GetFontFamily(i) else { continue };
            let Ok(names) = family.GetFamilyNames() else { continue };
            let Some(english) = localized(&names, "en-us") else { continue };
            if english.starts_with('@') || seen.contains(&english) {
                continue;
            }
            let Ok(regular) = family.GetFirstMatchingFont(DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL) else { continue };
            let (stretch, style) = (regular.GetStretch(), regular.GetStyle());
            // Match `load_from`: only offer families that have at least one
            // real (non-simulated) face in their regular stretch/style.
            let mut candidate = None;
            for j in 0..family.GetFontCount() {
                let Ok(font) = family.GetFont(j) else { continue };
                if font.GetStretch() == stretch && font.GetStyle() == style && font.GetSimulations() == DWRITE_FONT_SIMULATIONS_NONE {
                    candidate = Some(font);
                    break;
                }
            }
            let Some(font) = candidate else { continue };
            let has = text.chars().all(|c| font.HasCharacter(c as u32).is_ok_and(|h| h.as_bool()));
            if has {
                let shown = localized(&names, language.locale()).unwrap_or_else(|| english.clone());
                seen.insert(english.clone());
                out.push((english, shown));
            }
        }
    }
}

/// The string of `names` in `locale`.
fn localized(names: &IDWriteLocalizedStrings, locale: &str) -> Option<String> {
    unsafe {
        let (mut index, mut exists) = (0u32, false.into());
        names.FindLocaleName(&HSTRING::from(locale), &mut index, &mut exists).ok()?;
        if !exists.as_bool() {
            return None;
        }
        let len = names.GetStringLength(index).ok()? as usize;
        let mut buf = vec![0u16; len + 1];
        names.GetString(index, &mut buf).ok()?;
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

// DirectWrite's shared factory and its objects are free-threaded.
unsafe impl Send for SystemFonts {}
unsafe impl Sync for SystemFonts {}

impl SystemFonts {
    pub fn new() -> Result<Self> {
        let mut log_load = false;
        LOGGED_BUNDLED.call_once(|| log_load = true);
        let dir = match eu4_harmony_core_base::paths::core_dir() {
            Ok(d) => Some(d.join("fonts")),
            Err(e) => {
                if log_load {
                    log!("fonts: cannot locate core folder for bundled fonts: {e}");
                }
                None
            }
        };
        Self::open(dir.as_deref(), log_load)
    }

    fn open(bundled_dir: Option<&Path>, log_load: bool) -> Result<Self> {
        unsafe {
            let factory: IDWriteFactory2 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).map_err(|e| format!("DWriteCreateFactory: {e}"))?;
            let mut collection = None;
            factory.GetSystemFontCollection(&mut collection, false).map_err(|e| format!("system font collection: {e}"))?;
            let collection = collection.ok_or("no system font collection")?;
            let bundled = bundled_dir.and_then(|dir| load_bundled(&factory, dir, log_load));
            Ok(Self { factory, collection, bundled, families: Mutex::new(HashMap::new()), optical: Mutex::new(HashMap::new()) })
        }
    }

    /// The weights of a bundled or installed family: its faces as wide and as
    /// upright as its regular one, as their maker made them. When a family
    /// exists both bundled and installed on Windows, merges weights from both
    /// (preferring bundled faces for matching weights) so extra system weights
    /// remain available.
    fn load(&self, family: &str) -> Option<Vec<Weight>> {
        let bundled = self.bundled.as_ref().and_then(|collection| load_from(collection, family));
        let system = load_from(&self.collection, family);
        match (bundled, system) {
            (Some(mut weights), Some(sys)) => {
                for w in sys {
                    if !weights.iter().any(|existing| existing.weight == w.weight) {
                        weights.push(w);
                    }
                }
                weights.sort_by_key(|w| w.weight);
                Some(weights)
            }
            (Some(weights), None) | (None, Some(weights)) => Some(weights),
            (None, None) => None,
        }
    }

    /// What `f` makes of `family`'s weights, when it is available.
    fn with_weights<T>(&self, family: &str, f: impl FnOnce(&[Weight]) -> T) -> Option<T> {
        let mut families = self.families.lock().unwrap_or_else(|e| e.into_inner());
        families.entry(family.to_string()).or_insert_with(|| self.load(family)).as_deref().map(f)
    }

    /// The weight of `face`'s family that draws it (see [`weight_for`]).
    fn font(&self, face: &Face) -> Option<IDWriteFont> {
        self.with_weights(&face.family, |weights| {
            let i = weight_index_for(weights, face.weight)?;
            Some(weights[i].font.clone())
        })
        .flatten()
    }

    /// The cached DirectWrite font face and design metrics for `face`.
    fn font_face(&self, face: &Face) -> Result<(IDWriteFontFace, DWRITE_FONT_METRICS)> {
        let weight = self
            .with_weights(&face.family, |weights| {
                let i = weight_index_for(weights, face.weight)?;
                Some(weights[i].font_face())
            })
            .flatten();
        match weight {
            Some(res) => res,
            None => Err(format!("no font family {:?}", face.family)),
        }
    }

    /// Whether `family` is available (bundled or installed in Windows).
    pub fn has_family(&self, family: &str) -> bool {
        self.with_weights(family, |_| ()).is_some()
    }

    /// The weights `family` comes in, lightest first, each with its English
    /// name; none when it is not available.
    pub fn weights(&self, family: &str) -> Vec<(u16, String)> {
        self.with_weights(family, |weights| weights.iter().map(|w| (w.weight, w.name.clone())).collect()).unwrap_or_default()
    }

    /// `face` as it is drawn: in the weight of its family that draws it (see
    /// [`weight_for`]); None when the family is not available.
    pub fn drawn(&self, face: &Face) -> Option<Face> {
        let have: Vec<u16> = self.weights(&face.family).into_iter().map(|(w, _)| w).collect();
        drawn_in(&have, face)
    }

    /// Bundled and installed families that have every character of `text`, as
    /// (English name, name in `language`), sorted by the latter.
    pub fn families_with(&self, text: &str, language: Language) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for collection in self.bundled.iter().chain(std::iter::once(&self.collection)) {
            collect_families_with(collection, text, language, &mut seen, &mut out);
        }
        out.sort_by(|a, b| a.1.cmp(&b.1));
        out
    }

    /// The face that draws `scalar`: `face` when its family has it, else the
    /// first fallback family for `language` that does, in the same weight.
    pub fn face_for_language(&self, face: &Face, scalar: u32, language: Language) -> Option<Face> {
        std::iter::once(face.clone())
            .chain(fallback(language).map(|family| Face::new(family, face.weight)))
            .find(|f| self.font(f).is_some_and(|font| unsafe { font.HasCharacter(scalar).is_ok_and(|has| has.as_bool()) }))
    }

    /// The face that draws `scalar`: `face` when its family has it, else the
    /// first fallback family for the player language that does, in the same
    /// weight.
    pub fn face_for(&self, face: &Face, scalar: u32) -> Option<Face> {
        self.face_for_language(face, scalar, eu4_harmony_core_base::lang::player())
    }

    /// How far `face`'s lines reach above and below the baseline, in ems,
    /// straight from the font's `DWRITE_FONT_METRICS` (`usWinAscent`/`usWinDescent`).
    /// Returns `None` when the font's metrics are missing or degenerate so
    /// callers fall back to `DEFAULT_LINE_METRICS`.
    pub fn line_metrics(&self, face: &Face) -> Option<LineMetrics> {
        let metrics = self.metrics(face)?;
        validated_line_metrics(metrics.ascent, metrics.descent, metrics.designUnitsPerEm)
    }

    /// Calibrated 100% line metrics for `face` in `language`, trimming excess
    /// `usWinAscent`/`usWinDescent` dead air beyond the measured ink envelope
    /// plus [`MAX_PADDING_EM`], setting `optical_center` from the measured
    /// primary-script ink center, and caching per face and script.
    ///
    /// Fonts whose `usWin` metrics already fit closely around their glyphs
    /// (such as Arial, Georgia, or Times New Roman)
    /// keep their `em_per_line` unchanged while centering their glyphs cleanly
    /// inside the line box; heavily padded fonts (such as Microsoft YaHei,
    /// Source Han Serif, Meiryo, LXGW WenKai, or Segoe UI) also have excess
    /// padding trimmed. Bicameral scripts (Latin/Cyrillic) keep accented
    /// letters and descenders unclipped at 100%, while CJK scripts prioritize
    /// centering ideograph/syllable ink inside the line box.
    /// If `face` lacks glyphs for `language`'s script (for example a Latin
    /// console font in a CJK language), measurement falls back to Latin glyphs
    /// and finally to [`Self::line_metrics`].
    pub fn optical_line_metrics(&self, face: &Face, language: Language) -> Option<LineMetrics> {
        self.optical_for(face, language, OpticalTarget::Ui)
    }

    /// Calibrated 100% line metrics for map fonts (`tahoma_60`) in `language`.
    ///
    /// The bundled Simplified Chinese map font (`FZShengShiKaiShuS-EB-GB`) is
    /// kept explicitly uncalibrated as the reference 100% standard; all other
    /// map fonts calibrate against its visual ink proportion (`0.76` for CJK,
    /// `0.65` for Latin/Cyrillic) so switching map fonts across languages stays
    /// consistent at 100%.
    pub fn map_optical_line_metrics(&self, face: &Face, language: Language) -> Option<LineMetrics> {
        if eu4_harmony_core_base::settings::bundled_default_family(eu4_harmony_core_base::settings::Role::Map) == Some(face.family.as_str()) {
            return self.line_metrics(face);
        }
        self.optical_for(face, language, OpticalTarget::Map)
    }

    fn optical_for(&self, face: &Face, language: Language, target: OpticalTarget) -> Option<LineMetrics> {
        let group = ScriptGroup::for_language(language);
        let key = (face.family.clone(), face.weight, group, target);
        if let Some(&cached) = self.optical.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return cached;
        }
        let raw = self.line_metrics(face);
        let measured = raw.and_then(|raw| self.measure_optical(face, raw, group, target)).or(raw);
        self.optical.lock().unwrap_or_else(|e| e.into_inner()).insert(key, measured);
        measured
    }

    fn measure_optical(&self, face: &Face, raw: LineMetrics, group: ScriptGroup, target: OpticalTarget) -> Option<LineMetrics> {
        let font = self.font(face)?;
        let font_face = unsafe { font.CreateFontFace() }.ok()?;
        self.measure_group(&font_face, raw, group, target)
            .or_else(|| (group != ScriptGroup::Latin).then(|| self.measure_group(&font_face, raw, ScriptGroup::Latin, target)).flatten())
    }

    fn measure_group(&self, font_face: &IDWriteFontFace, raw: LineMetrics, group: ScriptGroup, target: OpticalTarget) -> Option<LineMetrics> {
        let mut body_sum = 0.0f32;
        let mut body_ascent_sum = 0.0f32;
        let mut body_descent_sum = 0.0f32;
        let mut primary_center_sum = 0.0f32;
        let mut body_count = 0u32;
        for ch in group.primary_sample().chars() {
            if let Some(ink) = self.glyph_ink_em(font_face, ch) {
                body_sum += ink.height;
                body_ascent_sum += ink.ascent;
                body_descent_sum += ink.descent;
                primary_center_sum += ink.center;
                body_count += 1;
            }
        }
        if body_count == 0 {
            return None;
        }
        let body_height = body_sum / body_count as f32;
        let body_ascent = body_ascent_sum / body_count as f32;
        let body_descent = body_descent_sum / body_count as f32;
        let primary_center = primary_center_sum / body_count as f32;
        let optical_center = match group.x_height_sample() {
            Some(sample) => {
                let mut x_center_sum = 0.0f32;
                let mut x_count = 0u32;
                for ch in sample.chars() {
                    if let Some(ink) = self.glyph_ink_em(font_face, ch) {
                        x_center_sum += ink.center;
                        x_count += 1;
                    }
                }
                if x_count > 0 {
                    0.5 * (primary_center + x_center_sum / x_count as f32)
                } else {
                    primary_center
                }
            }
            None => primary_center,
        };
        let mut max_ascent = 0.0f32;
        let mut max_descent = 0.0f32;
        let mut any_env = false;
        for ch in group.envelope_sample().chars() {
            if let Some(ink) = self.glyph_ink_em(font_face, ch) {
                max_ascent = max_ascent.max(ink.ascent);
                max_descent = max_descent.max(ink.descent);
                any_env = true;
            }
        }
        if !any_env {
            return None;
        }
        calibrate_line_metrics(
            raw,
            OpticalSample {
                body_height,
                body_ascent,
                body_descent,
                optical_center,
                env_ascent: max_ascent,
                env_descent: max_descent,
                clamp_envelope: group.clamp_full_envelope(),
            },
            group.max_body(target),
        )
    }

    /// Measured ink extents in ems for `ch` in `font_face`, or `None` when
    /// `font_face` lacks `ch` or its glyph has no ink.
    fn glyph_ink_em(&self, font_face: &IDWriteFontFace, ch: char) -> Option<GlyphInk> {
        let scalar = ch as u32;
        let mut index = 0u16;
        unsafe { font_face.GetGlyphIndices(&scalar, 1, &mut index) }.ok()?;
        if index == 0 {
            return None;
        }
        let zero = 0.0f32;
        let run = DWRITE_GLYPH_RUN {
            fontFace: std::mem::ManuallyDrop::new(Some(font_face.clone())),
            fontEmSize: OPTICAL_PROBE_EM,
            glyphCount: 1,
            glyphIndices: &index,
            glyphAdvances: &zero,
            glyphOffsets: std::ptr::null(),
            isSideways: false.into(),
            bidiLevel: 0,
        };
        let analysis = unsafe {
            self.factory.CreateGlyphRunAnalysis(
                &run,
                None,
                DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_GRID_FIT_MODE_DEFAULT,
                DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                0.0,
                0.0,
            )
        };
        drop(std::mem::ManuallyDrop::into_inner(run.fontFace));
        let analysis = analysis.ok()?;
        let bounds = unsafe { analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1) }.ok()?;
        if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
            return None;
        }
        let top = i64::from(bounds.top) as f32;
        let bottom = i64::from(bounds.bottom) as f32;
        let ascent = (-top / OPTICAL_PROBE_EM).max(0.0);
        let descent = (bottom / OPTICAL_PROBE_EM).max(0.0);
        let center = -0.5 * (top + bottom) / OPTICAL_PROBE_EM;
        let height = (bottom - top) / OPTICAL_PROBE_EM;
        if !ascent.is_finite() || !descent.is_finite() || !center.is_finite() || !height.is_finite() || height <= 0.0 {
            return None;
        }
        Some(GlyphInk { ascent, descent, center, height })
    }

    fn metrics(&self, face: &Face) -> Option<DWRITE_FONT_METRICS> {
        let font = self.font(face)?;
        let mut metrics = DWRITE_FONT_METRICS::default();
        unsafe { font.GetMetrics(&mut metrics) };
        Some(metrics)
    }

    /// Draws `scalar` in `face` at an em size of `em` pixels.
    pub fn rasterize(&self, face: &Face, scalar: u32, em: f32) -> Result<Bitmap> {
        if !em.is_finite() || em <= 0.0 {
            return Err(format!("invalid font em size: {em}"));
        }
        let (face, design) = self.font_face(face)?;
        unsafe {
            let mut index = 0u16;
            face.GetGlyphIndices(&scalar, 1, &mut index).map_err(|e| format!("glyph index: {e}"))?;
            let mut metrics = DWRITE_GLYPH_METRICS::default();
            face.GetDesignGlyphMetrics(&index, 1, &mut metrics, false).map_err(|e| format!("glyph metrics: {e}"))?;
            let advance = metrics.advanceWidth as f32 * em / design.designUnitsPerEm as f32;
            let zero = 0.0f32;
            let run = DWRITE_GLYPH_RUN {
                fontFace: std::mem::ManuallyDrop::new(Some(face.clone())),
                fontEmSize: em,
                glyphCount: 1,
                glyphIndices: &index,
                glyphAdvances: &zero,
                glyphOffsets: std::ptr::null(),
                isSideways: false.into(),
                bidiLevel: 0,
            };
            let analysis = self.factory.CreateGlyphRunAnalysis(
                &run,
                None,
                DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
                DWRITE_MEASURING_MODE_NATURAL,
                DWRITE_GRID_FIT_MODE_DEFAULT,
                DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                0.0,
                0.0,
            );
            drop(std::mem::ManuallyDrop::into_inner(run.fontFace));
            let analysis = analysis.map_err(|e| format!("glyph run analysis: {e}"))?;
            let bounds = analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_ALIASED_1x1).map_err(|e| format!("texture bounds: {e}"))?;
            let (width, height, len) = alpha_texture_dims(bounds.left, bounds.top, bounds.right, bounds.bottom)?;
            let mut alpha = vec![0u8; len];
            if !alpha.is_empty() {
                analysis.CreateAlphaTexture(DWRITE_TEXTURE_ALIASED_1x1, &bounds, &mut alpha).map_err(|e| format!("alpha texture: {e}"))?;
            }
            Ok(Bitmap { width, height, left: bounds.left, top: bounds.top, advance, alpha })
        }
    }
}

/// Plausible `(ascent + descent) / designUnitsPerEm` range for a sane font;
/// metrics outside this band indicate a broken/corrupt font header and fall
/// back to `DEFAULT_LINE_METRICS` so neither `em` nor baseline ratios explode.
const MIN_LINE_HEIGHT_EM: f32 = 0.25;
const MAX_LINE_HEIGHT_EM: f32 = 4.0;

/// Largest single-glyph bitmap dimension accepted from DirectWrite (pixels).
/// Prevents broken/corrupt glyph bounds from allocating oversized buffers.
const MAX_GLYPH_SIDE: u32 = 4096;

fn validated_line_metrics(ascent: u16, descent: u16, design_units_per_em: u16) -> Option<LineMetrics> {
    if design_units_per_em == 0 {
        return None;
    }
    let total = u32::from(ascent) + u32::from(descent);
    if total == 0 {
        return None;
    }
    let em = f32::from(design_units_per_em);
    let ratio = total as f32 / em;
    if !ratio.is_finite() || !(MIN_LINE_HEIGHT_EM..=MAX_LINE_HEIGHT_EM).contains(&ratio) {
        return None;
    }
    Some(LineMetrics::from_ascent_descent(f32::from(ascent) / em, f32::from(descent) / em))
}

fn alpha_texture_dims(left: i32, top: i32, right: i32, bottom: i32) -> Result<(u32, u32, usize)> {
    let raw_w = i64::from(right) - i64::from(left);
    let raw_h = i64::from(bottom) - i64::from(top);
    if raw_w <= 0 || raw_h <= 0 {
        return Ok((0, 0, 0));
    }
    let width = u32::try_from(raw_w).ok().filter(|&w| w <= MAX_GLYPH_SIDE).ok_or_else(|| format!("glyph alpha texture too wide: {raw_w}"))?;
    let height = u32::try_from(raw_h).ok().filter(|&h| h <= MAX_GLYPH_SIDE).ok_or_else(|| format!("glyph alpha texture too tall: {raw_h}"))?;
    let len = (width as usize).checked_mul(height as usize).ok_or_else(|| format!("glyph alpha texture size overflow: {width}x{height}"))?;
    Ok((width, height, len))
}

/// For tests: whether this machine has a font that draws Chinese. Some
/// Windows images, a build server's among them, have none, and the tests that
/// draw Chinese then have nothing to draw with; it says so.
#[cfg(any(test, feature = "testing"))]
pub fn chinese_installed() -> bool {
    let found = SystemFonts::new().is_ok_and(|fonts| !fonts.families_with("永", Language::English).is_empty());
    if !found {
        eprintln!("no installed font draws Chinese; skipped");
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_player_language_falls_back_to_its_own_fonts_first() {
        let order = |language| fallback(language).collect::<Vec<_>>();
        assert_eq!(order(Language::English)[..2], ["Segoe UI", "Microsoft YaHei"]);
        assert_eq!(order(Language::SimpChinese)[..2], ["Microsoft YaHei", "SimSun"]);
        assert_eq!(order(Language::Japanese)[..3], ["Yu Gothic", "Meiryo", "Source Han Serif JP"]);
        assert_eq!(order(Language::Korean)[..2], ["Malgun Gothic", "Godo M"]);
        // Every family once, whatever the language.
        for language in Language::ALL {
            let mut families = order(language);
            families.sort();
            families.dedup();
            assert_eq!(families.len(), order(Language::English).len(), "{language:?}");
        }
    }

    #[test]
    fn draws_a_chinese_character_with_grey_edges() {
        if !chinese_installed() {
            return;
        }
        let fonts = SystemFonts::new().unwrap();
        // Diagonal and curved strokes, so the edges are partly covered.
        let face = fonts.face_for(&Face::regular("Microsoft YaHei"), '永' as u32).unwrap();
        let glyph = fonts.rasterize(&face, '永' as u32, 18.0).unwrap();
        assert!(glyph.width > 8 && glyph.width <= 20 && glyph.height > 8 && glyph.height <= 22, "{glyph:?}");
        assert!(glyph.top < 0, "the glyph sits above the baseline: {}", glyph.top);
        assert!((15.0..=20.0).contains(&glyph.advance), "{}", glyph.advance);
        let levels: std::collections::BTreeSet<u8> = glyph.alpha.iter().copied().collect();
        assert!(levels.len() > 8, "anti-aliased, not two-level: {levels:?}");
    }

    #[test]
    fn grey_edges_run_down_as_well_as_across() {
        if !chinese_installed() {
            return;
        }
        let fonts = SystemFonts::new().unwrap();
        // A horizontal stroke: anti-aliased across only, it is one row of
        // solid ink.
        let face = fonts.face_for(&Face::regular("Microsoft YaHei"), '一' as u32).unwrap();
        let glyph = fonts.rasterize(&face, '一' as u32, 20.1).unwrap();
        let middle: Vec<u8> = (0..glyph.height).map(|y| glyph.alpha[(y * glyph.width + glyph.width / 2) as usize]).collect();
        assert!(middle.iter().any(|a| (32..224).contains(a)), "{middle:?}");
    }

    #[test]
    fn falls_back_for_a_character_the_family_lacks() {
        if !chinese_installed() {
            return;
        }
        let fonts = SystemFonts::new().unwrap();
        // Arial has no ideographs; the family that draws them is asked for
        // the same weight.
        let face = fonts.face_for(&Face::new("Arial", 700), '中' as u32).unwrap();
        assert_ne!(face.family, "Arial");
        assert_eq!(face.weight, 700);
        assert!(!fonts.has_family("No Such Family Anywhere"));
        assert!(fonts.weights("No Such Family Anywhere").is_empty());
        assert_eq!(fonts.drawn(&Face::regular("No Such Family Anywhere")), None);
    }

    /// How much ink `scalar` takes, drawn in `face`.
    fn ink(fonts: &SystemFonts, face: &Face, scalar: char) -> u32 {
        fonts.rasterize(face, scalar as u32, 24.0).unwrap().alpha.iter().map(|&a| a as u32).sum()
    }

    #[test]
    fn draws_the_weights_a_family_comes_in() {
        let fonts = SystemFonts::new().unwrap();
        if !fonts.has_family("Microsoft YaHei") {
            eprintln!("Microsoft YaHei is not installed; skipped");
            return;
        }
        let weights = fonts.weights("Microsoft YaHei");
        let names: Vec<&str> = weights.iter().map(|(_, name)| name.as_str()).collect();
        assert!(names.contains(&"Regular") && names.contains(&"Bold"), "{weights:?}");
        assert!(weights.windows(2).all(|w| w[0].0 < w[1].0), "lightest first: {weights:?}");
        let (regular, bold) = (ink(&fonts, &Face::regular("Microsoft YaHei"), '永'), ink(&fonts, &Face::new("Microsoft YaHei", 700), '永'));
        assert!(bold > regular * 6 / 5, "bold {bold}, regular {regular}");
        // It has no SemiBold: that draws as Regular, the weight below.
        assert_eq!(fonts.drawn(&Face::new("Microsoft YaHei", 600)), Some(Face::regular("Microsoft YaHei")));
        assert_eq!(ink(&fonts, &Face::new("Microsoft YaHei", 600), '永'), regular);
    }

    #[test]
    fn a_weight_a_family_lacks_draws_in_the_one_below() {
        let have = [290, 400, 700];
        assert_eq!(weight_for(&have, 400), Some(1));
        assert_eq!(weight_for(&have, 600), Some(1));
        assert_eq!(weight_for(&have, 900), Some(2));
        assert_eq!(weight_for(&have, 300), Some(0));
        // Nothing lighter: the lightest.
        assert_eq!(weight_for(&have, 100), Some(0));
        assert_eq!(weight_for(&[500, 700], 400), Some(0));
        assert_eq!(weight_for(&[], 400), None);
    }

    #[test]
    fn a_weight_without_an_english_name_takes_the_nearest_standard_one() {
        assert_eq!(weight_name(400), "Regular");
        assert_eq!(weight_name(290), "Light");
        assert_eq!(weight_name(350), "SemiLight");
        assert_eq!(weight_name(999), "ExtraBlack");
        assert_eq!(weight_bucket(290), 300);
        assert_eq!(weight_key(100), "EU4HARMONY_WEIGHT_100");
        assert_eq!(weight_key(350), "EU4HARMONY_WEIGHT_350");
        assert_eq!(weight_key(400), "EU4HARMONY_WEIGHT_400");
        assert_eq!(weight_key(700), "EU4HARMONY_WEIGHT_700");
        assert_eq!(weight_key(999), "EU4HARMONY_WEIGHT_950");
        assert_eq!(Face::new("KaiTi", 700).to_string(), "\"KaiTi\" 700");
    }

    #[test]
    fn loads_the_three_bundled_chinese_fonts_and_deduplicates_them() {
        use eu4_harmony_core_base::settings::{default_face, Role};
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("fonts");
        let fonts = SystemFonts::open(Some(&dir), false).unwrap();
        let bundled = fonts.bundled.as_ref().expect("bundled font collection loaded from repo fonts/");
        let expected = [
            (Role::Body, "FZPingXianYaSongS-R-GB", "方正屏显雅宋简体"),
            (Role::Heading, "FZYaSongS-B-GB", "方正粗雅宋简体"),
            (Role::Map, "FZShengShiKaiShuS-EB-GB", "方正盛世楷书简体_大"),
        ];
        let mut bundled_families = Vec::new();
        let mut seen = HashSet::new();
        collect_families_with(bundled, Language::SimpChinese.native_name(), Language::SimpChinese, &mut seen, &mut bundled_families);
        for (role, english, chinese) in expected {
            assert!(load_from(bundled, english).is_some(), "{english} is loaded in the bundled collection");
            assert!(bundled_families.contains(&(english.to_string(), chinese.to_string())), "{english} ({chinese}) missing from {bundled_families:?}");
            assert_eq!(default_face(Language::SimpChinese, role, |f| fonts.has_family(f)), Face::regular(english));
            let glyph = fonts.rasterize(&Face::regular(english), '永' as u32, 20.0).unwrap();
            assert!(glyph.width > 8 && glyph.height > 8 && glyph.alpha.iter().any(|&a| a > 0), "{english}: {glyph:?}");
        }
        // Combined family listing offers each bundled family once even when Windows also has it installed.
        let offered = fonts.families_with(Language::SimpChinese.native_name(), Language::SimpChinese);
        for (_, english, chinese) in expected {
            assert_eq!(offered.iter().filter(|(e, _)| e == english).count(), 1, "{english} appears once");
            assert!(offered.contains(&(english.to_string(), chinese.to_string())), "{english} shown as {chinese}");
        }

        // Bundled Japanese (Source Han Serif JP, Regular + SemiBold) and Korean (Godo M / Godo B) defaults.
        assert_eq!(default_face(Language::Japanese, Role::Body, |f| fonts.has_family(f)), Face::new("Source Han Serif JP", 400));
        assert_eq!(default_face(Language::Japanese, Role::Heading, |f| fonts.has_family(f)), Face::new("Source Han Serif JP", 600));
        assert_eq!(default_face(Language::Japanese, Role::Map, |f| fonts.has_family(f)), Face::new("Source Han Serif JP", 600));
        let jp_weights: Vec<u16> = fonts.weights("Source Han Serif JP").into_iter().map(|(w, _)| w).collect();
        assert!(jp_weights.contains(&400) && jp_weights.contains(&600), "Source Han Serif JP weights: {jp_weights:?}");
        let jp_offered = fonts.families_with(Language::Japanese.native_name(), Language::Japanese);
        assert!(jp_offered.iter().any(|(e, _)| e == "Source Han Serif JP"), "Source Han Serif JP missing from {jp_offered:?}");

        assert_eq!(default_face(Language::Korean, Role::Body, |f| fonts.has_family(f)), Face::regular("Godo M"));
        assert_eq!(default_face(Language::Korean, Role::Heading, |f| fonts.has_family(f)), Face::regular("Godo B"));
        assert_eq!(default_face(Language::Korean, Role::Map, |f| fonts.has_family(f)), Face::regular("Godo B"));
        let ko_offered = fonts.families_with(Language::Korean.native_name(), Language::Korean);
        assert!(ko_offered.iter().any(|(e, _)| e == "Godo M") && ko_offered.iter().any(|(e, _)| e == "Godo B"), "Godo missing from {ko_offered:?}");
    }

    #[test]
    fn missing_empty_or_corrupt_bundled_fonts_do_not_break_system_fonts() {
        let scratch = std::env::temp_dir().join(format!("eu4h-bundled-fonts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        // Missing directory: no bundled collection, system fonts still work.
        let missing = SystemFonts::open(Some(&scratch), false).unwrap();
        assert!(missing.bundled.is_none());
        // Empty directory: no bundled collection.
        std::fs::create_dir_all(&scratch).unwrap();
        assert!(SystemFonts::open(Some(&scratch), false).unwrap().bundled.is_none());
        // Corrupt file alone: skipped without failing SystemFonts::open.
        std::fs::write(scratch.join("broken.ttf"), b"not a font").unwrap();
        assert!(SystemFonts::open(Some(&scratch), false).unwrap().bundled.is_none());
        // Corrupt file beside a real bundled font: the valid font still loads.
        let real = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("fonts").join("simp_chinese_default_body.ttf");
        std::fs::copy(&real, scratch.join("simp_chinese_default_body.ttf")).unwrap();
        let mixed = SystemFonts::open(Some(&scratch), false).unwrap();
        let bundled = mixed.bundled.as_ref().expect("valid font loads beside a corrupt one");
        assert!(load_from(bundled, "FZPingXianYaSongS-R-GB").is_some());
        drop(mixed);
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn the_default_for_latin_headings_is_a_weight_segoe_ui_has() {
        use eu4_harmony_core_base::settings::{default_face, Role};
        let Ok(fonts) = SystemFonts::new() else { return };
        if !fonts.has_family("Segoe UI") {
            eprintln!("Segoe UI is not installed; skipped");
            return;
        }
        let heading = default_face(Language::Polish, Role::Heading, |f| fonts.has_family(f));
        assert_eq!(fonts.drawn(&heading), Some(heading));
    }

    #[test]
    fn scaled_metrics_preserves_unscaled_layout_and_centers_scaled_lines() {
        // At 100%, uncalibrated metrics match `em = line / (ascent + descent), baseline = em * ascent`.
        let m = scaled_metrics(Some(LineMetrics::from_ascent_descent(0.89, 0.27)), 18.0, 1.0);
        assert!((m.em - 18.0 / 1.16).abs() < 1e-5);
        assert!((m.baseline - m.em * 0.89).abs() < 1e-5);

        // Scaling up or down shifts the baseline symmetrically around the line center.
        let big = scaled_metrics(Some(LineMetrics::from_ascent_descent(1.0, 0.2)), 18.0, 1.2);
        assert!((big.em - 18.0).abs() < 1e-5);
        let top_big = big.baseline - big.em * 1.0;
        let bottom_big = big.baseline + big.em * 0.2;
        assert!((top_big - (-1.8)).abs() < 1e-4 && (bottom_big - 19.8).abs() < 1e-4);

        let small = scaled_metrics(Some(LineMetrics::from_ascent_descent(1.0, 0.2)), 18.0, 0.8);
        assert!((small.em - 12.0).abs() < 1e-5);
        let top_small = small.baseline - small.em * 1.0;
        let bottom_small = small.baseline + small.em * 0.2;
        assert!((top_small - 1.8).abs() < 1e-4 && (bottom_small - 16.2).abs() < 1e-4);

        // Well-proportioned metrics inside the deadband keep `em_per_line`,
        // `ascent`, and `descent` unchanged while centering `optical_center`.
        let fitted = LineMetrics::from_ascent_descent(0.89, 0.27);
        let fitted_sample = OpticalSample {
            body_height: 0.93,
            body_ascent: 0.85,
            body_descent: 0.10,
            optical_center: 0.375,
            env_ascent: 0.85,
            env_descent: 0.27,
            clamp_envelope: false,
        };
        let fitted_cal = calibrate_line_metrics(fitted, fitted_sample, 0.84).unwrap();
        assert_eq!((fitted_cal.em_per_line, fitted_cal.ascent, fitted_cal.descent), (fitted.em_per_line, fitted.ascent, fitted.descent));
        assert!((fitted_cal.optical_center - 0.375).abs() < 1e-5);

        // Heavily padded metrics trim excess dead air above/below ink.
        let padded = LineMetrics::from_ascent_descent(1.15, 0.35);
        let padded_sample = OpticalSample {
            body_height: 0.92,
            body_ascent: 0.84,
            body_descent: 0.10,
            optical_center: 0.37,
            env_ascent: 0.84,
            env_descent: 0.26,
            clamp_envelope: false,
        };
        let trimmed = calibrate_line_metrics(padded, padded_sample, 0.84).unwrap();
        assert!((trimmed.ascent - (0.84 + MAX_PADDING_EM)).abs() < 1e-5);
        assert!((trimmed.descent - (0.26 + MAX_PADDING_EM)).abs() < 1e-5);
        assert!((trimmed.optical_center - 0.37).abs() < 1e-5);

        // Tightly packed metrics (usWin = 1.00, body > 84% of line) are reigned in to max_body.
        let tight = LineMetrics::from_ascent_descent(0.86, 0.14);
        let tight_sample = OpticalSample {
            body_height: 0.91,
            body_ascent: 0.83,
            body_descent: 0.10,
            optical_center: 0.365,
            env_ascent: 0.83,
            env_descent: 0.13,
            clamp_envelope: false,
        };
        let calmed = calibrate_line_metrics(tight, tight_sample, 0.84).unwrap();
        assert!((calmed.em_per_line - 0.84 / 0.91).abs() < 1e-5);
        assert!(calmed.em_per_line < tight.em_per_line);

        // Envelope clamping keeps Latin/Cyrillic descenders inside [0, line] at 100%.
        let latin_sample = OpticalSample {
            body_height: 0.70,
            body_ascent: 0.70,
            body_descent: 0.0,
            optical_center: 0.40,
            env_ascent: 0.80,
            env_descent: 0.25,
            clamp_envelope: true,
        };
        let latin_cal = calibrate_line_metrics(LineMetrics::from_ascent_descent(1.08, 0.26), latin_sample, 0.65).unwrap();
        let latin_scaled = scaled_metrics(Some(latin_cal), 18.0, 1.0);
        assert!(latin_scaled.baseline + latin_scaled.em * latin_sample.env_descent <= 18.0 + 1e-4);
        assert!(latin_scaled.baseline - latin_scaled.em * latin_sample.env_ascent >= -1e-4);

        // When the full envelope exceeds the line height (min_center > max_center),
        // fall back to centering the envelope itself symmetrically.
        let overflow_sample = OpticalSample {
            body_height: 0.50,
            body_ascent: 0.50,
            body_descent: 0.0,
            optical_center: 0.30,
            env_ascent: 0.90,
            env_descent: 0.30,
            clamp_envelope: true,
        };
        let overflow_cal = calibrate_line_metrics(LineMetrics::from_ascent_descent(0.75, 0.25), overflow_sample, 0.65).unwrap();
        assert!((overflow_cal.optical_center - 0.5 * (0.90 - 0.30)).abs() < 1e-5);

        // Reject degenerate ink measurements, raw metrics, and max_body.
        assert!(calibrate_line_metrics(padded, OpticalSample { body_height: 0.1, ..padded_sample }, 0.84).is_none());
        assert!(calibrate_line_metrics(padded, OpticalSample { env_ascent: 0.1, env_descent: 0.1, ..padded_sample }, 0.84).is_none());
        assert!(calibrate_line_metrics(padded, OpticalSample { body_ascent: -0.1, ..padded_sample }, 0.84).is_none());
        assert!(calibrate_line_metrics(padded, OpticalSample { optical_center: f32::NAN, ..padded_sample }, 0.84).is_none());
        assert!(calibrate_line_metrics(LineMetrics::from_ascent_descent(f32::NAN, 0.2), padded_sample, 0.84).is_none());
        assert!(calibrate_line_metrics(padded, padded_sample, 0.0).is_none());
        assert!(calibrate_line_metrics(padded, padded_sample, f32::NAN).is_none());

        // Missing metrics fall back to DEFAULT_LINE_METRICS.
        let fallback_em = scaled_metrics(None, 23.0, 1.0).em;
        assert!((fallback_em - 20.0).abs() < 1e-5);
    }

    #[test]
    fn optical_line_metrics_normalizes_padded_and_tight_fonts_without_clipping() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("fonts");
        let fonts = SystemFonts::open(Some(&dir), false).unwrap();

        // Bundled Source Han Serif JP has large usWin padding (1.44); trimming excess padding
        // lifts it close to ~15.4 px em in an 18 px line without clipping.
        let jp_face = Face::regular("Source Han Serif JP");
        let jp_raw_m = fonts.line_metrics(&jp_face).expect("raw JP metrics");
        let jp_raw = scaled_metrics(Some(jp_raw_m), 18.0, 1.0).em;
        let jp_opt_m = fonts.optical_line_metrics(&jp_face, Language::Japanese).expect("optical JP metrics");
        let jp_opt = scaled_metrics(Some(jp_opt_m), 18.0, 1.0);
        assert!(jp_opt.em > jp_raw + 2.0, "trimmed ({:.2}) should lift padded JP font above raw ({jp_raw:.2})", jp_opt.em);
        assert!(jp_opt_m.ascent < jp_raw_m.ascent && jp_opt.baseline > jp_opt.em * jp_opt_m.ascent);

        // Bundled Simplified Chinese defaults keep their calibrated em size close to
        // their raw OS/2 metrics while centering Hanzi ink around `0.5 * line`.
        for family in ["FZPingXianYaSongS-R-GB", "FZYaSongS-B-GB"] {
            let zh_face = Face::regular(family);
            let raw = fonts.line_metrics(&zh_face).expect("raw ZH metrics");
            let opt = fonts.optical_line_metrics(&zh_face, Language::SimpChinese).expect("optical ZH metrics");
            let raw_em = scaled_metrics(Some(raw), 18.0, 1.0).em;
            let opt_em = scaled_metrics(Some(opt), 18.0, 1.0).em;
            assert!(
                (opt_em - raw_em).abs() <= 1.0 && (14.5..=16.5).contains(&opt_em),
                "{family}: optical em ({opt_em:.2}) should stay close to raw ({raw_em:.2}); opt={opt:?} raw={raw:?}"
            );
            assert!(
                opt.optical_center > raw.optical_center + 0.03,
                "{family}: optical_center ({:.3}) should exceed raw ({:.3}), shifting baseline down",
                opt.optical_center,
                raw.optical_center
            );
        }

        // Real rasterized ink center of CJK fonts sits within 0.85 px of `line / 2`
        // across line sizes and scale settings.
        for (family, language, sample) in [
            ("FZPingXianYaSongS-R-GB", Language::SimpChinese, "永国中汉"),
            ("FZYaSongS-B-GB", Language::SimpChinese, "永国中汉"),
            ("Source Han Serif JP", Language::Japanese, "永国漢"),
            ("Godo M", Language::Korean, "한글가나"),
        ] {
            let face = Face::regular(family);
            let opt = fonts.optical_line_metrics(&face, language).expect("optical metrics");
            for (line, scale) in [(14.0f32, 1.0f32), (18.0, 1.0), (22.0, 1.0), (18.0, 0.8), (18.0, 1.2)] {
                let s = scaled_metrics(Some(opt), line, scale);
                let mut center_sum = 0.0f32;
                let mut count = 0u32;
                for ch in sample.chars() {
                    let bmp = fonts.rasterize(&face, ch as u32, s.em).expect("rasterize");
                    let top = (s.baseline + bmp.top as f32).round();
                    let bot = top + bmp.height as f32;
                    center_sum += 0.5 * (top + bot);
                    count += 1;
                }
                let avg_center = center_sum / count as f32;
                assert!((avg_center - 0.5 * line).abs() <= 0.85, "{family} @ line={line} scale={scale}: avg ink center {avg_center:.2} vs {:.2}", 0.5 * line);
            }
        }

        // A Latin-only font (Consolas) in a CJK language falls back to Latin ink measurement cleanly.
        if fonts.has_family("Consolas") {
            let con = Face::regular("Consolas");
            let con_zh = fonts.optical_line_metrics(&con, Language::SimpChinese).expect("Consolas optical metrics");
            let con_en = fonts.optical_line_metrics(&con, Language::English).expect("Consolas EN metrics");
            assert_eq!(con_zh, con_en);
        }

        // Tightly packed CJK fonts (SimHei / SimSun at usWin = 1.00) are reigned in from 18 px.
        if fonts.has_family("SimHei") {
            let hei = Face::regular("SimHei");
            let hei_raw = scaled_metrics(fonts.line_metrics(&hei), 18.0, 1.0).em;
            let hei_cal = scaled_metrics(fonts.optical_line_metrics(&hei, Language::SimpChinese), 18.0, 1.0).em;
            assert!(hei_cal < hei_raw - 0.8, "SimHei calibrated ({hei_cal:.2}) < raw ({hei_raw:.2})");
        }

        // Segoe UI in English gets lifted from padded ~13.5 px while keeping accented caps
        // and descenders unclipped and optically centered.
        if fonts.has_family("Segoe UI") {
            let ui = Face::regular("Segoe UI");
            let ui_raw = scaled_metrics(fonts.line_metrics(&ui), 18.0, 1.0).em;
            let ui_opt_m = fonts.optical_line_metrics(&ui, Language::English).expect("Segoe UI optical metrics");
            let ui_opt = scaled_metrics(Some(ui_opt_m), 18.0, 1.0);
            assert!(ui_opt.em > ui_raw + 0.8, "Segoe UI trimmed ({:.2}) > raw ({ui_raw:.2})", ui_opt.em);
            let h_bmp = fonts.rasterize(&ui, 'H' as u32, ui_opt.em).expect("H");
            let x_bmp = fonts.rasterize(&ui, 'x' as u32, ui_opt.em).expect("x");
            let h_mid = (ui_opt.baseline + h_bmp.top as f32).round() + 0.5 * h_bmp.height as f32;
            let x_mid = (ui_opt.baseline + x_bmp.top as f32).round() + 0.5 * x_bmp.height as f32;
            let visual_mid = 0.5 * (h_mid + x_mid);
            assert!((visual_mid - 9.0).abs() <= 1.0, "Segoe UI visual center {visual_mid:.2} near 9.0");

            // Cyrillic (`Language::Russian`) centers Н/х around `line / 2` as well.
            let ru_opt_m = fonts.optical_line_metrics(&ui, Language::Russian).expect("Segoe UI RU metrics");
            let ru_opt = scaled_metrics(Some(ru_opt_m), 18.0, 1.0);
            let cyr_h = fonts.rasterize(&ui, 'Н' as u32, ru_opt.em).expect("Н");
            let cyr_x = fonts.rasterize(&ui, 'х' as u32, ru_opt.em).expect("х");
            let cyr_mid = 0.5
                * (((ru_opt.baseline + cyr_h.top as f32).round() + 0.5 * cyr_h.height as f32)
                    + ((ru_opt.baseline + cyr_x.top as f32).round() + 0.5 * cyr_x.height as f32));
            assert!((cyr_mid - 9.0).abs() <= 1.0, "Segoe UI Cyrillic visual center {cyr_mid:.2} near 9.0");
        }

        // Traditional Chinese (Microsoft JhengHei when installed) centers CJK ink around `line / 2`.
        if fonts.has_family("Microsoft JhengHei") {
            let tc = Face::regular("Microsoft JhengHei");
            let tc_opt = scaled_metrics(fonts.optical_line_metrics(&tc, Language::TradChinese), 18.0, 1.0);
            let mut sum = 0.0f32;
            for ch in "永國中華".chars() {
                let bmp = fonts.rasterize(&tc, ch as u32, tc_opt.em).expect("TC glyph");
                sum += (tc_opt.baseline + bmp.top as f32).round() + 0.5 * bmp.height as f32;
            }
            let avg = sum / 4.0;
            assert!((avg - 9.0).abs() <= 0.85, "Microsoft JhengHei TC ink center {avg:.2} near 9.0");
        }
    }

    #[test]
    fn map_optical_line_metrics_preserves_bundled_simp_chinese_and_calibrates_others() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("fonts");
        let fonts = SystemFonts::open(Some(&dir), false).unwrap();

        // Bundled Simplified Chinese map font is explicitly preserved uncalibrated
        // as the 100% reference standard.
        let zh_map = Face::regular("FZShengShiKaiShuS-EB-GB");
        assert_eq!(fonts.map_optical_line_metrics(&zh_map, Language::SimpChinese), fonts.line_metrics(&zh_map));

        // Bundled Korean map font (`Godo B`) calibrates cleanly to the 0.76 ink cap
        // rather than inflating above its raw size, and keeps its UI and Map cache
        // entries distinct on the same `SystemFonts` instance.
        let ko_map = Face::regular("Godo B");
        let ko_raw = scaled_metrics(fonts.line_metrics(&ko_map), 100.0, 1.0).em;
        let ko_ui = fonts.optical_line_metrics(&ko_map, Language::Korean).expect("Godo B UI metrics");
        let ko_map_m = fonts.map_optical_line_metrics(&ko_map, Language::Korean).expect("Godo B map metrics");
        let ko_opt = scaled_metrics(Some(ko_map_m), 100.0, 1.0).em;
        assert!(ko_map_m.em_per_line < ko_ui.em_per_line, "Map ({:?}) must stay distinct from UI ({:?})", ko_map_m, ko_ui);
        assert!(ko_opt <= ko_raw, "Godo B calibrated ({ko_opt:.2}) should not exceed raw ({ko_raw:.2})");
        assert!(ko_opt > 75.0, "Godo B calibrated ({ko_opt:.2}) stays near the reference standard");

        // Bundled Japanese map font (`Source Han Serif JP` 600) lifts from its
        // heavily padded raw em (~69.6 px) up toward the 0.76 reference standard,
        // while staying below its 0.84 UI target on the same `SystemFonts` cache.
        let jp_map = Face::new("Source Han Serif JP", 600);
        let jp_raw = scaled_metrics(fonts.line_metrics(&jp_map), 100.0, 1.0).em;
        let jp_ui = fonts.optical_line_metrics(&jp_map, Language::Japanese).expect("JP 600 UI metrics");
        let jp_map_m = fonts.map_optical_line_metrics(&jp_map, Language::Japanese).expect("JP 600 map metrics");
        let jp_opt = scaled_metrics(Some(jp_map_m), 100.0, 1.0).em;
        assert!(jp_map_m.em_per_line < jp_ui.em_per_line, "JP Map ({:?}) must stay distinct from UI ({:?})", jp_map_m, jp_ui);
        assert!(jp_opt > jp_raw + 8.0, "Source Han Serif JP map calibrated ({jp_opt:.2}) > raw ({jp_raw:.2})");

        // Georgia (Latin map default) keeps its `em_per_line`, `ascent`, and
        // `descent` unchanged while calibrating `optical_center`.
        if fonts.has_family("Georgia") {
            let en_map = Face::regular("Georgia");
            let raw = fonts.line_metrics(&en_map).expect("raw Georgia metrics");
            let opt = fonts.map_optical_line_metrics(&en_map, Language::English).expect("optical Georgia metrics");
            assert_eq!((opt.em_per_line, opt.ascent, opt.descent), (raw.em_per_line, raw.ascent, raw.descent));
        }
    }

    #[test]
    fn alpha_texture_dims_handles_empty_valid_overflow_and_oversized_bounds() {
        assert_eq!(alpha_texture_dims(0, 0, 0, 0).unwrap(), (0, 0, 0));
        assert_eq!(alpha_texture_dims(10, 5, 10, 20).unwrap(), (0, 0, 0));
        assert_eq!(alpha_texture_dims(10, 20, 5, 15).unwrap(), (0, 0, 0));
        assert_eq!(alpha_texture_dims(-4, -12, 12, 4).unwrap(), (16, 16, 256));
        assert_eq!(
            alpha_texture_dims(0, 0, MAX_GLYPH_SIDE as i32, MAX_GLYPH_SIDE as i32).unwrap(),
            (MAX_GLYPH_SIDE, MAX_GLYPH_SIDE, (MAX_GLYPH_SIDE as usize) * (MAX_GLYPH_SIDE as usize))
        );
        assert!(alpha_texture_dims(0, 0, MAX_GLYPH_SIDE as i32 + 1, 10).is_err());
        assert!(alpha_texture_dims(0, 0, 10, MAX_GLYPH_SIDE as i32 + 1).is_err());
        // Full i32 span must not overflow subtraction or panic.
        assert!(alpha_texture_dims(i32::MIN, 0, i32::MAX, 16).is_err());
        assert!(alpha_texture_dims(0, i32::MIN, 16, i32::MAX).is_err());
    }

    #[test]
    fn validated_line_metrics_rejects_degenerate_font_headers() {
        assert_eq!(validated_line_metrics(800, 200, 0), None);
        assert_eq!(validated_line_metrics(0, 0, 1000), None);
        // Tiny ascent+descent ratio (< 0.25) would blow up em_per_line.
        assert_eq!(validated_line_metrics(1, 0, 2048), None);
        // Huge ascent+descent ratio (> 4.0) would collapse em_per_line.
        assert_eq!(validated_line_metrics(5000, 5000, 1000), None);
        let normal = validated_line_metrics(880, 120, 1000).expect("normal metrics");
        assert!((normal.em_per_line - 1.0).abs() < 1e-6);
        assert!((normal.ascent - 0.88).abs() < 1e-6);
    }
}
