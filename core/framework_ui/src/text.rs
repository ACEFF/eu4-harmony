//! The framework UI's text: characters from a system font, drawn once each
//! into one coverage page, measured by their advances and wrapped where
//! Unicode line breaking allows. Widgets measure in GUI units; glyphs are
//! drawn at the size in pixels the game's GUI scale gives them, in the tone
//! of light text, which is all the framework UI draws (`fonts::tone`).
use super::widgets::{Measure, Rect};
use eu4_harmony_core_base::settings::{self, Settings};
use eu4_harmony_core_fonts::atlas::Page;
use eu4_harmony_core_fonts::system_font::{Face, SystemFonts, DEFAULT_LINE_METRICS};
use eu4_harmony_core_fonts::tone::Tone;
use eu4_harmony_loc::Language;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

pub const PAGE: u32 = 1024;

#[derive(Clone, Copy)]
struct Placed {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    left: i32,
    top: i32,
    advance: f32,
}

/// One glyph to draw: where on screen, and where on the page (in pixels).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quad {
    pub screen: Rect,
    pub page: Rect,
}

struct Cache {
    /// A glyph that did not fit on the page is kept with its advance alone,
    /// and draws nothing until the page starts over. `None` uses `UiFont`'s
    /// default face; `Some(face)` renders a specific font family/weight (for
    /// font dropdown rows and live previews).
    glyphs: HashMap<(Option<Face>, char, u32), Option<Placed>>,
    page: Page,
    /// Coverage, `PAGE * PAGE` bytes.
    pixels: Vec<u8>,
    /// Pixels changed since the page was last uploaded.
    dirty: bool,
    /// A glyph did not fit since this was last taken.
    overflowed: bool,
    /// Cached wrapped paragraphs keyed by `(text, size_bits, width_bits,
    /// scale_bits)` so per-frame drawing and mouse-move hit-testing do not
    /// re-open ICU break iterators on every call.
    wraps: HashMap<(String, u32, u32, u32), Vec<String>>,
    /// Cached optical centers per explicit override face for the current
    /// language, avoiding per-frame allocations and mutex locks on `SystemFonts`.
    optical_centers: HashMap<Face, f32>,
    /// The log said once that a frame needed more glyphs than the page holds.
    told: bool,
}

pub struct UiFont {
    fonts: SystemFonts,
    face: RefCell<Face>,
    default_optical_center: Cell<f32>,
    language: Cell<Language>,
    cache: RefCell<Cache>,
    /// Pixels per GUI unit.
    scale: Cell<f32>,
}

impl UiFont {
    #[cfg(test)]
    pub fn new(face: &Face) -> eu4_harmony_core_base::Result<Self> {
        let fonts = SystemFonts::new()?;
        Ok(Self::from_parts(fonts, face, eu4_harmony_core_base::lang::ui()))
    }

    /// Creates a UI font matching `settings` (its language and configured body
    /// face), opening `SystemFonts` once.
    pub fn for_settings(settings: &Settings) -> eu4_harmony_core_base::Result<Self> {
        let fonts = SystemFonts::new()?;
        let face = settings.ui_face(|family| fonts.has_family(family));
        Ok(Self::from_parts(fonts, &face, settings.language()))
    }

    fn query_optical_center(fonts: &SystemFonts, face: &Face, language: Language) -> f32 {
        fonts.optical_line_metrics(face, language).unwrap_or(DEFAULT_LINE_METRICS).optical_center
    }

    fn from_parts(fonts: SystemFonts, face: &Face, language: Language) -> Self {
        let face = if fonts.has_family(&face.family) { face.clone() } else { Face::new(settings::LAST_RESORT, face.weight) };
        let default_optical_center = Self::query_optical_center(&fonts, &face, language);
        Self {
            fonts,
            face: RefCell::new(face),
            default_optical_center: Cell::new(default_optical_center),
            language: Cell::new(language),
            cache: RefCell::new(Cache {
                glyphs: HashMap::new(),
                page: Page::new(PAGE, PAGE),
                pixels: vec![0; (PAGE * PAGE) as usize],
                dirty: true,
                overflowed: false,
                wraps: HashMap::new(),
                optical_centers: HashMap::new(),
                told: false,
            }),
            scale: Cell::new(1.0),
        }
    }

    /// Sets how many pixels a GUI unit takes.
    pub fn set_scale(&self, scale: f32) {
        self.scale.set(scale);
    }

    /// Language currently cached for fallback glyph selection.
    pub fn language(&self) -> Language {
        self.language.get()
    }

    /// Updates the language used for fallback glyph selection (and the default
    /// UI body face when `custom_body` is absent or uninstalled), clearing the
    /// private glyph cache when the language changes.
    pub fn set_language(&self, language: Language, custom_body: Option<&Face>) {
        if self.language.get() == language {
            return;
        }
        self.language.set(language);
        let ui_settings = Settings { language: Some(language), body_font: custom_body.cloned(), ..Settings::default() };
        let next = ui_settings.ui_face(|family| self.fonts.has_family(family));
        let next = if self.fonts.has_family(&next.family) { next } else { Face::new(settings::LAST_RESORT, next.weight) };
        self.default_optical_center.set(Self::query_optical_center(&self.fonts, &next, language));
        *self.face.borrow_mut() = next;
        let mut cache = self.cache.borrow_mut();
        cache.glyphs.clear();
        cache.wraps.clear();
        cache.optical_centers.clear();
        cache.page = Page::new(PAGE, PAGE);
        cache.pixels.fill(0);
        cache.dirty = true;
        cache.overflowed = false;
        cache.told = false;
    }

    fn optical_center_for(&self, face: Option<&Face>) -> f32 {
        match face {
            None => self.default_optical_center.get(),
            Some(face) => {
                if let Some(&center) = self.cache.borrow().optical_centers.get(face) {
                    return center;
                }
                let center = Self::query_optical_center(&self.fonts, face, self.language.get());
                self.cache.borrow_mut().optical_centers.insert(face.clone(), center);
                center
            }
        }
    }

    /// The glyph for `c` in `face` (or the UI's default face when `None`) at `size` pixels.
    fn glyph(&self, face: Option<&Face>, c: char, size: f32) -> Option<Placed> {
        let key = (face.cloned(), c, size.to_bits());
        if let Some(found) = self.cache.borrow().glyphs.get(&key) {
            return *found;
        }
        let placed = self.draw(face, c, size);
        self.cache.borrow_mut().glyphs.insert(key, placed);
        placed
    }

    fn draw(&self, requested: Option<&Face>, c: char, size: f32) -> Option<Placed> {
        let default = self.face.borrow().clone();
        let target = requested.unwrap_or(&default);
        let face = match self.fonts.face_for_language(target, c as u32, self.language.get()) {
            Some(face) => face,
            None => {
                log_once!("framework UI: no font in fallback chain for {:?} has U+{:04X}", target.family, c as u32);
                return None;
            }
        };
        let mut bitmap = match self.fonts.rasterize(&face, c as u32, size) {
            Ok(bitmap) => bitmap,
            Err(e) => {
                log_once!("framework UI: DirectWrite rasterize failed for {:?} U+{:04X} (size={size}): {e}", face.family, c as u32);
                return None;
            }
        };
        Tone::Light.apply(&mut bitmap.alpha);
        let mut cache = self.cache.borrow_mut();
        // A full page starts over only between layouts ([`Self::layout_frame`]):
        // text laid out before would point at glyphs no longer there.
        let Some(spot) = cache.page.place(bitmap.width.max(1), bitmap.height.max(1)) else {
            cache.overflowed = true;
            return Some(Placed { x: 0, y: 0, w: 0, h: 0, left: bitmap.left, top: bitmap.top, advance: bitmap.advance });
        };
        for row in 0..bitmap.height {
            let from = (row * bitmap.width) as usize;
            let to = ((spot.1 + row) * PAGE + spot.0) as usize;
            cache.pixels[to..to + bitmap.width as usize].copy_from_slice(&bitmap.alpha[from..from + bitmap.width as usize]);
        }
        cache.dirty = true;
        Some(Placed { x: spot.0, y: spot.1, w: bitmap.width, h: bitmap.height, left: bitmap.left, top: bitmap.top, advance: bitmap.advance })
    }

    /// The glyphs of one line of text whose visual box of height `size` starts
    /// at `(x, y)` in GUI units; the quads are in pixels, vertically centered
    /// around `y + 0.5 * size` by the face's optical ink center.
    fn layout(&self, face: Option<&Face>, text: &str, size: f32, x: f32, y: f32) -> Vec<Quad> {
        let scale = self.scale.get();
        let size = (size * scale).round();
        let optical_center = self.optical_center_for(face);
        let baseline = (y * scale).round() + (size * (0.5 + optical_center)).round();
        let mut pen = (x * scale).round();
        let mut out = Vec::new();
        for c in text.chars() {
            let Some(g) = self.glyph(face, c, size) else { continue };
            if g.w > 0 && g.h > 0 {
                out.push(Quad {
                    screen: Rect { x: (pen + g.left as f32).round(), y: baseline + g.top as f32, w: g.w as f32, h: g.h as f32 },
                    page: Rect { x: g.x as f32, y: g.y as f32, w: g.w as f32, h: g.h as f32 },
                });
            }
            pen += g.advance;
        }
        out
    }

    /// The glyphs of each of a frame's texts, `(face, text, size, x, y)` as for
    /// [`Self::layout`], all on the page as it is uploaded after. When a
    /// glyph did not fit, the page starts over and the frame's text is laid
    /// out again, onto a page that holds this frame's glyphs alone. A frame
    /// that needs more than the page holds goes without those that do not
    /// fit; frames after it find them so and draw without them, rather than
    /// start the page over each frame, until a new glyph does not fit.
    pub fn layout_frame(&self, texts: &[(Option<&Face>, &str, f32, f32, f32)]) -> Vec<Vec<Quad>> {
        let lay_out = || texts.iter().map(|&(face, text, size, x, y)| self.layout(face, text, size, x, y)).collect::<Vec<_>>();
        let quads = lay_out();
        if !self.take_overflowed() {
            return quads;
        }
        {
            let mut cache = self.cache.borrow_mut();
            cache.glyphs.clear();
            cache.page = Page::new(PAGE, PAGE);
            cache.pixels.fill(0);
            cache.dirty = true;
        }
        let quads = lay_out();
        if self.take_overflowed() && !std::mem::replace(&mut self.cache.borrow_mut().told, true) {
            log!("framework UI: a frame needs more glyphs than the text page holds; those that do not fit are left out");
        }
        quads
    }

    fn take_overflowed(&self) -> bool {
        std::mem::take(&mut self.cache.borrow_mut().overflowed)
    }

    /// The whole page has to go up again, to a texture made anew.
    pub fn mark_dirty(&self) {
        self.cache.borrow_mut().dirty = true;
    }

    /// The page's coverage, if it changed since the last call.
    pub fn take_page(&self) -> Option<Vec<u8>> {
        let mut cache = self.cache.borrow_mut();
        std::mem::take(&mut cache.dirty).then(|| cache.pixels.clone())
    }

    /// Borrows the current glyph coverage page (`PAGE * PAGE` bytes) without copying.
    pub fn with_page<R>(&self, f: impl FnOnce(&[u8]) -> R) -> R {
        let cache = self.cache.borrow();
        f(&cache.pixels)
    }
}

impl Measure for UiFont {
    fn width(&self, text: &str, size: f32) -> f32 {
        self.width_with(None, text, size)
    }

    fn width_with(&self, face: Option<&Face>, text: &str, size: f32) -> f32 {
        let scale = self.scale.get();
        let pixels = (size * scale).round();
        text.chars().filter_map(|c| self.glyph(face, c, pixels)).map(|g| g.advance).sum::<f32>() / scale
    }

    fn wrap(&self, text: &str, size: f32, width: f32) -> Vec<String> {
        let key = (text.to_owned(), size.to_bits(), width.to_bits(), self.scale.get().to_bits());
        if let Some(cached) = self.cache.borrow().wraps.get(&key) {
            return cached.clone();
        }
        let mut lines = Vec::new();
        for paragraph in text.split('\n') {
            let breaks: Vec<usize> = match eu4_harmony_core_base::icu::load().and_then(|icu| icu.line_breaks(paragraph)) {
                Ok(b) => b.into_iter().map(|b| b.offset).collect(),
                Err(e) => {
                    log_once!("framework UI: ICU line breaking failed, leaving paragraph unwrapped: {e}");
                    vec![paragraph.len()]
                }
            };
            let fits = |from: usize, to: usize| self.width(paragraph[from..to].trim_end(), size) <= width;
            let before = lines.len();
            // `fit` is the furthest break the current line can end at.
            let (mut start, mut fit) = (0, 0);
            for &end in &breaks {
                if fits(start, end) {
                    fit = end;
                    continue;
                }
                if fit > start {
                    lines.push(paragraph[start..fit].trim_end().to_string());
                    start = fit;
                }
                if fits(start, end) {
                    fit = end;
                } else {
                    // A single piece wider than the line stands on its own.
                    lines.push(paragraph[start..end].trim_end().to_string());
                    (start, fit) = (end, end);
                }
            }
            if start < paragraph.len() || lines.len() == before {
                lines.push(paragraph[start..].trim_end().to_string());
            }
        }
        let mut cache = self.cache.borrow_mut();
        if cache.wraps.len() >= 512 {
            cache.wraps.clear();
        }
        cache.wraps.insert(key, lines.clone());
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_wraps_between_characters_and_english_at_spaces() {
        if !eu4_harmony_core_fonts::system_font::chinese_installed() {
            return;
        }
        let font = UiFont::new(&Face::regular("Microsoft YaHei")).unwrap();
        let one = font.width("中", 16.0);
        assert!((12.0..=20.0).contains(&one), "{one}");
        let lines = font.wrap("中文字体的显示效果和以前一样", 16.0, one * 5.5);
        assert!(lines.len() >= 3, "{lines:?}");
        assert!(lines.iter().all(|l| font.width(l, 16.0) <= one * 5.5 + 0.5), "{lines:?}");
        assert_eq!(lines.concat(), "中文字体的显示效果和以前一样");
        let words = font.wrap("one two three four", 16.0, font.width("three four", 16.0) + 1.0);
        assert_eq!(words, ["one two", "three four"]);
        assert_eq!(font.wrap("a\n\nb", 16.0, 100.0), ["a", "", "b"]);
    }

    #[test]
    fn the_framework_ui_draws_light_text_only() {
        use super::super::widgets::TEXT;
        assert_eq!(Tone::of(TEXT), Tone::Light);
    }

    #[test]
    fn layout_places_glyphs_left_to_right_and_fills_the_page() {
        if !eu4_harmony_core_fonts::system_font::chinese_installed() {
            return;
        }
        let yahei = Face::regular("Microsoft YaHei");
        let font = UiFont::new(&yahei).unwrap();
        font.set_language(Language::SimpChinese, Some(&yahei));
        let quads = font.layout(None, "汉字", 18.0, 100.0, 50.0);
        assert_eq!(quads.len(), 2);
        assert!(quads[1].screen.x > quads[0].screen.x);
        assert!(quads.iter().all(|q| {
            let mid = q.screen.y + 0.5 * q.screen.h;
            (mid - (50.0 + 9.0)).abs() <= 1.5
        }));
        let page = font.take_page().expect("new glyphs dirty the page");
        let q = quads[0].page;
        let covered = (0..q.h as u32)
            .flat_map(|r| (0..q.w as u32).map(move |c| (r, c)))
            .filter(|&(r, c)| page[((q.y as u32 + r) * PAGE + q.x as u32 + c) as usize] > 0)
            .count();
        assert!(covered > 20);
        assert!(font.take_page().is_none());

        // Non-1.0 GUI scales and explicit face overrides keep glyphs centered in their scaled box.
        for scale in [1.25f32, 1.5, 2.0] {
            font.set_scale(scale);
            let scaled = font.layout(Some(&yahei), "永国", 16.0, 40.0, 20.0);
            let target_mid = (20.0 * scale).round() + 0.5 * (16.0 * scale).round();
            assert!(scaled.iter().all(|q| ((q.screen.y + 0.5 * q.screen.h) - target_mid).abs() <= 1.5), "scale={scale}: {scaled:?}");
        }
    }

    #[test]
    fn layout_centers_latin_text_across_scales() {
        let Ok(fonts) = SystemFonts::new() else { return };
        if !fonts.has_family("Segoe UI") {
            return;
        }
        let ui = Face::regular("Segoe UI");
        let font = UiFont::from_parts(fonts, &ui, Language::English);
        for scale in [1.0f32, 1.5, 2.0] {
            font.set_scale(scale);
            let quads = font.layout(None, "Hx", 16.0, 10.0, 30.0);
            assert_eq!(quads.len(), 2);
            let avg_mid = 0.5 * ((quads[0].screen.y + 0.5 * quads[0].screen.h) + (quads[1].screen.y + 0.5 * quads[1].screen.h));
            let target_mid = (30.0 * scale).round() + 0.5 * (16.0 * scale).round();
            assert!((avg_mid - target_mid).abs() <= 1.5, "scale={scale}: avg_mid={avg_mid} target={target_mid}");
        }
    }

    /// Whether every quad of a frame, of characters all different, draws a
    /// glyph of its own from `page`: none overlaps another, and each covers
    /// some of it.
    fn each_draws_its_own(quads: &[Quad], page: &[u8]) -> bool {
        let apart = |a: &Rect, b: &Rect| a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y;
        let covers = |q: &Rect| (0..q.h as u32).any(|r| (0..q.w as u32).any(|c| page[((q.y as u32 + r) * PAGE + q.x as u32 + c) as usize] > 0));
        quads.iter().enumerate().all(|(i, a)| covers(&a.page) && quads[i + 1..].iter().all(|b| apart(&a.page, &b.page)))
    }

    #[test]
    fn a_frame_draws_from_the_page_it_uploads_when_the_page_fills() {
        if !eu4_harmony_core_fonts::system_font::chinese_installed() {
            return;
        }
        let font = UiFont::new(&Face::regular("Microsoft YaHei")).unwrap();
        // Characters this large fill the page with about a hundred.
        let text = |from: u32, n: u32| (from..from + n).filter_map(char::from_u32).collect::<String>();
        let frame = |texts: &[String]| font.layout_frame(&texts.iter().map(|t| (None, t.as_str(), 100.0, 0.0, 0.0)).collect::<Vec<_>>()).concat();
        let first = [text(0x4e00, 60)];
        frame(&first);
        font.take_page().expect("the first frame's glyphs");
        // The second frame's glyphs do not fit beside the first's.
        let second = [text(0x4e00 + 60, 30), text(0x4e00 + 90, 30)];
        let quads = frame(&second);
        assert_eq!(quads.len(), 60);
        assert!(each_draws_its_own(&quads, &font.take_page().expect("the second frame's glyphs")));
        // A frame with more than the page holds draws what fits, and the
        // next frame like it finds the page as it is.
        let third = [text(0x4e00 + 120, 50), text(0x4e00 + 170, 50), text(0x4e00 + 220, 50)];
        let quads = frame(&third);
        assert!((1..150).contains(&quads.len()), "{}", quads.len());
        assert!(each_draws_its_own(&quads, &font.take_page().expect("the third frame's glyphs")));
        assert_eq!(frame(&third), quads);
        assert!(font.take_page().is_none(), "the page started over again");
    }

    #[test]
    fn set_language_resets_the_cache_only_when_the_language_changes() {
        let Ok(font) = UiFont::new(&Face::regular(settings::LAST_RESORT)) else { return };
        font.set_language(Language::English, None);
        let _ = font.layout(None, "A", 16.0, 0.0, 0.0);
        assert!(font.take_page().is_some());
        assert!(font.take_page().is_none());

        // Setting the same language is a no-op and keeps the cache clean.
        font.set_language(Language::English, None);
        assert!(font.take_page().is_none());

        // Switching language updates the language and marks the page dirty.
        font.set_language(Language::Japanese, None);
        assert!(font.take_page().is_some());
        assert!(font.take_page().is_none());
    }
}
