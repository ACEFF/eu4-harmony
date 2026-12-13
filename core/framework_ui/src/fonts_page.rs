//! The settings window's language and fonts page: the player language, and
//! for each font role the system font families offered, localized weights,
//! and a live preview box rendered in the selected font and preview language.
//!
//! Changing the language immediately refreshes all four font lists and preview
//! samples. Unchosen roles follow the new language's defaults; custom fonts
//! that cover the new language are preserved, while custom fonts lacking its
//! glyphs reset to the new language default.
use super::widgets::{FontSizeSlider, Widget, Window, TEXT_SIZE};
use eu4_harmony_core_base::settings::{self, DrawnFont, Role, Settings, DEFAULT_FONT_SIZE, FONT_SIZE_STEP};
use eu4_harmony_core_fonts::system_font::{self, Face, SystemFonts, REGULAR};
use eu4_harmony_loc::Language;

/// Placeholder shown in a disabled weight drop-down and preview strip while
/// the role uses the game's original bitmap font.
const NO_WEIGHT: &str = "—";

/// What, if anything, occupies index 0 of a role's font drop-down list.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TopOption {
    None,
    /// Bundled default Chinese font (Simplified Chinese, body/heading/map).
    BundledDefault,
    /// Game's original bitmap font (vanilla languages, body/heading/map).
    GameOriginal,
}

/// What the page asks of the system's fonts.
pub trait FontSystem {
    /// The weights `family` comes in, lightest first, each with its English
    /// name; none when it is not installed.
    fn weights(&self, family: &str) -> Vec<(u16, String)>;

    /// Installed families that have every character of `text`, as (English
    /// name, name in `language`), sorted by the latter.
    fn families_with(&self, text: &str, language: Language) -> Vec<(String, String)>;

    /// Whether `family` is installed.
    fn has_family(&self, family: &str) -> bool {
        !self.weights(family).is_empty()
    }

    /// `face` as it is drawn: in the weight of its family that draws it;
    /// None when the family is not installed.
    fn drawn(&self, face: &Face) -> Option<Face> {
        let have: Vec<u16> = self.weights(&face.family).into_iter().map(|(w, _)| w).collect();
        system_font::drawn_in(&have, face)
    }

    /// Uncalibrated line metrics for `face`, straight from its font metrics.
    fn line_metrics(&self, _face: &Face) -> Option<system_font::LineMetrics> {
        None
    }

    /// Optically calibrated 100% line metrics for `face` in `language`, used
    /// so live previews match the game's `fill::metrics` sizing.
    fn optical_line_metrics(&self, face: &Face, _language: Language) -> Option<system_font::LineMetrics> {
        self.line_metrics(face)
    }

    /// Optically calibrated 100% line metrics for map fonts (`Role::Map`) in
    /// `language`, matching `fill::metrics`.
    fn map_optical_line_metrics(&self, face: &Face, _language: Language) -> Option<system_font::LineMetrics> {
        self.line_metrics(face)
    }
}

impl FontSystem for SystemFonts {
    fn weights(&self, family: &str) -> Vec<(u16, String)> {
        SystemFonts::weights(self, family)
    }

    fn families_with(&self, text: &str, language: Language) -> Vec<(String, String)> {
        SystemFonts::families_with(self, text, language)
    }

    fn has_family(&self, family: &str) -> bool {
        SystemFonts::has_family(self, family)
    }

    fn line_metrics(&self, face: &Face) -> Option<system_font::LineMetrics> {
        SystemFonts::line_metrics(self, face)
    }

    fn optical_line_metrics(&self, face: &Face, language: Language) -> Option<system_font::LineMetrics> {
        SystemFonts::optical_line_metrics(self, face, language)
    }

    fn map_optical_line_metrics(&self, face: &Face, language: Language) -> Option<system_font::LineMetrics> {
        SystemFonts::map_optical_line_metrics(self, face, language)
    }
}

/// The system fonts when they could be reached; with none, each role offers
/// the face it shows, and that face's weight.
impl<F: FontSystem> FontSystem for Option<F> {
    fn weights(&self, family: &str) -> Vec<(u16, String)> {
        self.as_ref().map(|f| f.weights(family)).unwrap_or_default()
    }

    fn families_with(&self, text: &str, language: Language) -> Vec<(String, String)> {
        self.as_ref().map(|f| f.families_with(text, language)).unwrap_or_default()
    }

    fn has_family(&self, family: &str) -> bool {
        self.as_ref().is_some_and(|f| f.has_family(family))
    }

    fn line_metrics(&self, face: &Face) -> Option<system_font::LineMetrics> {
        self.as_ref().and_then(|f| f.line_metrics(face))
    }

    fn optical_line_metrics(&self, face: &Face, language: Language) -> Option<system_font::LineMetrics> {
        self.as_ref().and_then(|f| f.optical_line_metrics(face, language))
    }

    fn map_optical_line_metrics(&self, face: &Face, language: Language) -> Option<system_font::LineMetrics> {
        self.as_ref().and_then(|f| f.map_optical_line_metrics(face, language))
    }
}

/// A font role's widget IDs: (family dropdown, weight dropdown, preview box).
fn ids(role: Role) -> (&'static str, &'static str, &'static str) {
    match role {
        Role::Body => ("body", "body_weight", "preview_body"),
        Role::Heading => ("heading", "heading_weight", "preview_heading"),
        Role::Map => ("map", "map_weight", "preview_map"),
        Role::Console => ("console", "console_weight", "preview_console"),
    }
}

/// The widget ID of a font role's size slider.
fn size_id(role: Role) -> &'static str {
    match role {
        Role::Body => "body_size",
        Role::Heading => "heading_size",
        Role::Map => "map_size",
        Role::Console => "console_size",
    }
}

/// The keys of the words over a font role's drop-down lists and preview sample,
/// and the representative in-game line height (in GUI units) used to render a
/// WYSIWYG preview matching `fill.rs`.
fn labels(role: Role) -> (&'static str, &'static str, &'static str, f32) {
    match role {
        Role::Body => ("EU4HARMONY_SETTINGS_BODY_FONT", "EU4HARMONY_SETTINGS_BODY_WEIGHT", "EU4HARMONY_PREVIEW_BODY", 18.0),
        Role::Heading => ("EU4HARMONY_SETTINGS_HEADING_FONT", "EU4HARMONY_SETTINGS_HEADING_WEIGHT", "EU4HARMONY_PREVIEW_HEADING", 22.0),
        Role::Map => ("EU4HARMONY_SETTINGS_MAP_FONT", "EU4HARMONY_SETTINGS_MAP_WEIGHT", "EU4HARMONY_PREVIEW_MAP", 20.0),
        Role::Console => ("EU4HARMONY_SETTINGS_CONSOLE_FONT", "EU4HARMONY_SETTINGS_CONSOLE_WEIGHT", "EU4HARMONY_PREVIEW_CONSOLE", 14.0),
    }
}

/// What the page offers and tracks for one font role.
struct Lists {
    /// The families offered, by English name, in their drop-down list's order.
    /// Index 0 is empty when [`Self::top`] is [`TopOption::GameOriginal`].
    families: Vec<String>,
    /// The same, as the preview language names them. When [`Self::top`] is not
    /// [`TopOption::None`], index 0's display text comes from localisation.
    names: Vec<String>,
    /// Whether index 0 is a special default entry.
    top: TopOption,
    /// The weights offered for the family selected, in their list's order;
    /// empty while the game's original bitmap font is selected.
    weights: Vec<u16>,
    /// What the role initially showed when the page was made, in its drawn
    /// weight when a system font draws it.
    shown: DrawnFont,
    /// Current state shown in the UI (updated on family/weight/language/reset changes).
    current: DrawnFont,
    /// Current custom override (`None` = follows `language` default).
    custom: Option<Face>,
    /// Whether this role's family/weight has been explicitly changed since the page opened.
    dirty: bool,
    /// Initial font size scale when the page was built, in percent.
    shown_size: u16,
    /// Current font size scale in the UI, in percent (`100` while using `GameOriginal`).
    size: u16,
    /// Whether this role's font size has been explicitly changed since the page opened.
    size_dirty: bool,
}

impl Lists {
    fn option_faces(&self) -> Vec<Option<Face>> {
        self.families.iter().map(|family| (!family.is_empty()).then(|| Face::regular(family.clone()))).collect()
    }

    fn display_options(&self, words: &dyn Fn(&str) -> String) -> Vec<String> {
        let mut options = self.names.clone();
        match self.top {
            TopOption::None => {}
            TopOption::BundledDefault => options[0] = words("EU4HARMONY_SETTINGS_FONT_DEFAULT"),
            TopOption::GameOriginal => options[0] = words("EU4HARMONY_SETTINGS_FONT_GAME_ORIGINAL"),
        }
        options
    }
}

/// The language and fonts page of one opening of the settings window.
pub struct FontsPage<F> {
    fonts: F,
    language: Language,
    map_outline: bool,
    /// By role, in [`Role::ALL`]'s order.
    roles: Vec<Lists>,
}

fn at(role: Role) -> usize {
    Role::ALL.iter().position(|&r| r == role).expect("every role is in Role::ALL")
}

impl<F: FontSystem> FontsPage<F> {
    /// The page showing `next`, the settings the next start runs with, as
    /// `fonts` draw them.
    pub fn new(fonts: F, next: &Settings) -> Self {
        let language = next.language();
        let mut page = Self { fonts, language, map_outline: next.map_outline, roles: Vec::new() };
        page.roles = page.build_roles(language, next, false);
        page
    }

    /// The language currently selected on this page.
    pub fn language(&self) -> Language {
        self.language
    }

    fn build_roles(&self, language: Language, source: &Settings, dirty: bool) -> Vec<Lists> {
        let written_raw = self.fonts.families_with(language.native_name(), language);
        let latin_raw = self.fonts.families_with("A", language);
        self.build_roles_with(language, source, dirty, written_raw, latin_raw)
    }

    fn build_roles_with(
        &self,
        language: Language,
        source: &Settings,
        dirty: bool,
        written_raw: Vec<(String, String)>,
        latin_raw: Vec<(String, String)>,
    ) -> Vec<Lists> {
        let shown: Vec<DrawnFont> = Role::ALL
            .into_iter()
            .map(|role| match source.font(role, |f| self.fonts.has_family(f)) {
                DrawnFont::GameOriginal => DrawnFont::GameOriginal,
                DrawnFont::System(face) => DrawnFont::System(self.fonts.drawn(&face).unwrap_or(face)),
            })
            .collect();
        let offered = |raw: Vec<(String, String)>, roles: &[Role]| {
            let (mut families, mut names): (Vec<String>, Vec<String>) =
                raw.into_iter().filter(|(english, _)| !settings::is_bundled_default_family(english)).unzip();
            for &role in roles {
                let shown_face = match &shown[at(role)] {
                    DrawnFont::System(face) => Some(face),
                    DrawnFont::GameOriginal => None,
                };
                for family in source.chosen(role).into_iter().chain(shown_face).map(|face| &face.family) {
                    if !settings::is_bundled_default_family(family) && !families.contains(family) {
                        families.push(family.clone());
                        names.push(family.clone());
                    }
                }
            }
            (families, names)
        };
        let written = offered(written_raw, &[Role::Body, Role::Heading, Role::Map]);
        let latin = offered(latin_raw, &[Role::Console]);
        Role::ALL
            .into_iter()
            .zip(shown)
            .map(|(role, shown)| {
                let (mut families, mut names) = if role == Role::Console { latin.clone() } else { written.clone() };
                let bundled_family = (language == Language::SimpChinese)
                    .then(|| settings::bundled_default_family(role))
                    .flatten()
                    .filter(|family| self.fonts.has_family(family));
                let top = if let Some(family) = bundled_family {
                    families.insert(0, family.to_string());
                    names.insert(0, String::new());
                    TopOption::BundledDefault
                } else if settings::has_game_original(language, role) {
                    families.insert(0, String::new());
                    names.insert(0, String::new());
                    TopOption::GameOriginal
                } else {
                    TopOption::None
                };
                let weights = match &shown {
                    DrawnFont::GameOriginal => Vec::new(),
                    DrawnFont::System(face) => weight_options(&self.fonts, face, &|k| k.to_string()).0,
                };
                let size = match &shown {
                    DrawnFont::GameOriginal => DEFAULT_FONT_SIZE,
                    DrawnFont::System(_) => source.font_size(role),
                };
                Lists {
                    families,
                    names,
                    top,
                    weights,
                    current: shown.clone(),
                    shown,
                    custom: source.chosen(role).cloned(),
                    dirty,
                    shown_size: size,
                    size,
                    size_dirty: dirty,
                }
            })
            .collect()
    }

    fn lists(&self, role: Role) -> &Lists {
        &self.roles[at(role)]
    }

    /// Associates self-rendering faces with each role's family dropdown in `window`.
    pub fn apply_option_faces(&self, window: &mut Window) {
        for role in Role::ALL {
            let (family_id, _, _) = ids(role);
            window.set_option_faces(family_id, self.lists(role).option_faces());
        }
    }

    /// The page's widgets, showing `next` as [`FontsPage::new`] was given it.
    pub fn widgets(&self, next: &Settings, words: &dyn Fn(&str) -> String, words_in: &dyn Fn(Language, &str) -> String) -> Vec<Widget> {
        let mut out = vec![
            Widget::PageHeader(words("EU4HARMONY_SETTINGS_PAGE_LANGUAGE_FONTS")),
            Widget::Labeled {
                label: words("EU4HARMONY_SETTINGS_LANGUAGE"),
                status: None,
                control: Box::new(Widget::Dropdown {
                    id: "language",
                    options: Language::ALL.iter().map(|l| l.native_name().to_string()).collect(),
                    selected: Language::ALL.iter().position(|&l| l == self.language).unwrap_or(0),
                }),
            },
            Widget::Gap,
        ];
        for role in Role::ALL {
            out.push(self.role_card(role, next, words, words_in));
        }
        out
    }

    fn preview_em(&self, role: Role, face: &Face, size_percent: u16) -> f32 {
        let (_, _, _, line) = labels(role);
        let scale = size_percent as f32 / 100.0;
        let metrics =
            if role == Role::Map { self.fonts.map_optical_line_metrics(face, self.language) } else { self.fonts.optical_line_metrics(face, self.language) };
        system_font::scaled_metrics(metrics, line, scale).em
    }

    fn role_card(&self, role: Role, next: &Settings, words: &dyn Fn(&str) -> String, words_in: &dyn Fn(Language, &str) -> String) -> Widget {
        let (family_id, weight_id, preview_id) = ids(role);
        let (family_label, _, preview_key, _) = labels(role);
        let lists = self.lists(role);
        let options = lists.display_options(words);
        let (family_selected, weights, weight_selected, weight_enabled, preview_text, preview_face, preview_size, preview_outline, outline_enabled) =
            match &lists.current {
                DrawnFont::GameOriginal => (0, vec![NO_WEIGHT.to_string()], 0, false, NO_WEIGHT.to_string(), None, TEXT_SIZE, false, false),
                DrawnFont::System(face) => {
                    let (_, weight_names, weight_selected) = weight_options(&self.fonts, face, words);
                    let family_selected = lists.families.iter().position(|f| *f == face.family).unwrap_or(0);
                    let preview_size = self.preview_em(role, face, lists.size);
                    (
                        family_selected,
                        weight_names,
                        weight_selected,
                        true,
                        words_in(self.language, preview_key),
                        Some(face.clone()),
                        preview_size,
                        role == Role::Map && self.map_outline,
                        true,
                    )
                }
            };
        let (min, max) = role.size_bounds();
        let size_slider = Some(Box::new(FontSizeSlider {
            id: size_id(role),
            label: words("EU4HARMONY_SETTINGS_FONT_SIZE"),
            value: lists.size,
            min,
            max,
            step: FONT_SIZE_STEP,
            default: DEFAULT_FONT_SIZE,
            enabled: weight_enabled,
        }));
        let outline_toggle = (role == Role::Map).then(|| ("map_outline", words("EU4HARMONY_SETTINGS_MAP_OUTLINE"), next.map_outline));
        Widget::FontGroup {
            role_label: words(family_label),
            family_id,
            families: options,
            family_selected,
            weight_id,
            weights,
            weight_selected,
            weight_enabled,
            preview_id,
            preview_text,
            preview_face,
            preview_size,
            preview_outline,
            size_slider,
            outline_toggle,
            outline_enabled,
        }
    }

    /// Updates the map preview outline when the `map_outline` toggle changes.
    pub fn set_map_outline(&mut self, window: &mut Window, outline: bool) {
        self.map_outline = outline;
        let show_outline = outline && self.lists(Role::Map).current != DrawnFont::GameOriginal;
        window.set_preview(ids(Role::Map).2, None, None, None, Some(show_outline));
    }

    /// Handles a change to any font role's size slider in `window`.
    pub fn set_size(&mut self, window: &mut Window, id: &str, value: u32) {
        let Some(role) = Role::ALL.into_iter().find(|&role| size_id(role) == id) else { return };
        let idx = at(role);
        let DrawnFont::System(face) = self.roles[idx].current.clone() else { return };
        let (min, max) = role.size_bounds();
        let clamped = u16::try_from(value).unwrap_or(u16::MAX).clamp(min, max);
        self.roles[idx].size = clamped;
        self.roles[idx].size_dirty = true;
        let preview_size = self.preview_em(role, &face, clamped);
        window.set_font_size(id, clamped, true);
        window.set_preview(ids(role).2, None, None, Some(preview_size), None);
    }

    /// Resets the four font roles and map outline to defaults while preserving
    /// the currently selected language.
    pub fn reset_defaults(&mut self, window: &mut Window, words: &dyn Fn(&str) -> String, words_in: &dyn Fn(Language, &str) -> String) {
        self.map_outline = Settings::default().map_outline;
        window.set_toggle("map_outline", self.map_outline);
        let reset = Settings { language: Some(self.language), ..Settings::default() };
        self.roles = self.build_roles(self.language, &reset, true);
        self.sync_window(window, words, words_in);
    }

    /// Pushes all four role dropdowns, option faces, disabled states, and live
    /// previews to `window`.
    fn sync_window(&mut self, window: &mut Window, words: &dyn Fn(&str) -> String, words_in: &dyn Fn(Language, &str) -> String) {
        for role in Role::ALL {
            let (family_id, weight_id, preview_id) = ids(role);
            let (_, _, preview_key, _) = labels(role);
            let lists = &mut self.roles[at(role)];
            let options = lists.display_options(words);
            let faces = lists.option_faces();
            match lists.current.clone() {
                DrawnFont::GameOriginal => {
                    lists.weights.clear();
                    window.set_options(family_id, options, 0);
                    window.set_option_faces(family_id, faces);
                    window.set_options(weight_id, vec![NO_WEIGHT.to_string()], 0);
                    window.set_enabled(weight_id, false);
                    window.set_font_size(size_id(role), DEFAULT_FONT_SIZE, false);
                    window.set_preview(preview_id, Some(NO_WEIGHT.to_string()), Some(None), Some(TEXT_SIZE), Some(false));
                    if role == Role::Map {
                        window.set_enabled("map_outline", false);
                    }
                }
                DrawnFont::System(face) => {
                    let family_selected = lists.families.iter().position(|f| *f == face.family).unwrap_or(0);
                    let (weights, weight_names, weight_selected) = weight_options(&self.fonts, &face, words);
                    let size = lists.size;
                    lists.weights = weights;
                    let metrics = if role == Role::Map {
                        self.fonts.map_optical_line_metrics(&face, self.language)
                    } else {
                        self.fonts.optical_line_metrics(&face, self.language)
                    };
                    let preview_size = system_font::scaled_metrics(metrics, labels(role).3, size as f32 / 100.0).em;
                    window.set_options(family_id, options, family_selected);
                    window.set_option_faces(family_id, faces);
                    window.set_options(weight_id, weight_names, weight_selected);
                    window.set_enabled(weight_id, true);
                    window.set_font_size(size_id(role), size, true);
                    window.set_preview(
                        preview_id,
                        Some(words_in(self.language, preview_key)),
                        Some(Some(face)),
                        Some(preview_size),
                        Some(role == Role::Map && self.map_outline),
                    );
                    if role == Role::Map {
                        window.set_enabled("map_outline", true);
                    }
                }
            }
        }
    }

    /// Handles a selection in `language`, any font family, or any font weight
    /// dropdown in `window`.
    pub fn chose(&mut self, window: &mut Window, id: &str, index: usize, words: &dyn Fn(&str) -> String, words_in: &dyn Fn(Language, &str) -> String) {
        if id == "language" {
            let Some(&new_lang) = Language::ALL.get(index) else { return };
            if new_lang == self.language {
                return;
            }
            self.language = new_lang;
            // Rebuild offered lists for the new language: keep custom fonts
            // that cover the new language; reset unsupported custom fonts to
            // the new language's default. Query DirectWrite once per sample and
            // reuse both lists when rebuilding the role dropdowns.
            let written_raw = self.fonts.families_with(new_lang.native_name(), new_lang);
            let latin_raw = self.fonts.families_with("A", new_lang);
            let supports =
                |raw: &[(String, String)], family: &str| raw.iter().any(|(english, _)| !settings::is_bundled_default_family(english) && english == family);
            let mut next = Settings { language: Some(new_lang), map_outline: self.map_outline, ..Settings::default() };
            let mut dirty_flags = [false; 4];
            let mut size_dirty_flags = [false; 4];
            for role in Role::ALL {
                let idx = at(role);
                let prev = &self.roles[idx];
                let raw = if role == Role::Console { &latin_raw } else { &written_raw };
                if let Some(custom) = &prev.custom {
                    if supports(raw, &custom.family) {
                        *next.chosen_mut(role) = Some(custom.clone());
                        next.set_font_size(role, prev.size);
                        dirty_flags[idx] = prev.dirty;
                        size_dirty_flags[idx] = prev.size_dirty;
                    } else {
                        // Custom font lacks glyphs for the new language: reset to default.
                        *next.chosen_mut(role) = None;
                        dirty_flags[idx] = true;
                        size_dirty_flags[idx] = true;
                    }
                } else {
                    *next.chosen_mut(role) = None;
                    dirty_flags[idx] = prev.dirty;
                    let new_default = settings::default_font(new_lang, role, |f| self.fonts.has_family(f));
                    let same_family = match (&prev.current, &new_default) {
                        (DrawnFont::System(a), DrawnFont::System(b)) => a.family == b.family,
                        (DrawnFont::GameOriginal, DrawnFont::GameOriginal) => true,
                        _ => false,
                    };
                    if same_family {
                        next.set_font_size(role, prev.size);
                        size_dirty_flags[idx] = prev.size_dirty;
                    } else {
                        size_dirty_flags[idx] = true;
                    }
                }
            }
            let mut rebuilt = self.build_roles_with(new_lang, &next, false, written_raw, latin_raw);
            for ((role, dirty), size_dirty) in rebuilt.iter_mut().zip(dirty_flags).zip(size_dirty_flags) {
                role.dirty = dirty;
                role.size_dirty = size_dirty;
            }
            self.roles = rebuilt;
            self.sync_window(window, words, words_in);
            return;
        }
        if let Some(role) = Role::ALL.into_iter().find(|&role| ids(role).0 == id) {
            let (_, weight_id, preview_id) = ids(role);
            let (_, _, preview_key, _) = labels(role);
            let idx = at(role);
            if self.roles[idx].top == TopOption::GameOriginal && index == 0 {
                self.roles[idx].weights.clear();
                self.roles[idx].current = DrawnFont::GameOriginal;
                self.roles[idx].custom = None;
                self.roles[idx].dirty = true;
                self.roles[idx].size = DEFAULT_FONT_SIZE;
                self.roles[idx].size_dirty = true;
                window.set_options(weight_id, vec![NO_WEIGHT.to_string()], 0);
                window.set_enabled(weight_id, false);
                window.set_font_size(size_id(role), DEFAULT_FONT_SIZE, false);
                window.set_preview(preview_id, Some(NO_WEIGHT.to_string()), Some(None), Some(TEXT_SIZE), Some(false));
                if role == Role::Map {
                    window.set_enabled("map_outline", false);
                }
                return;
            }
            let Some(family) = self.roles[idx].families.get(index).cloned() else { return };
            let family_changed = match &self.roles[idx].current {
                DrawnFont::System(cur) => cur.family != family,
                DrawnFont::GameOriginal => true,
            };
            let prev_weight = if self.roles[idx].weights.is_empty() {
                REGULAR
            } else {
                window.selected(weight_id).and_then(|i| self.roles[idx].weights.get(i).copied()).unwrap_or(REGULAR)
            };
            let (weights, names, selected) = weight_options(&self.fonts, &Face::new(family.clone(), prev_weight), words);
            let drawn_weight = weights.get(selected).copied().unwrap_or(prev_weight);
            let face = Face::new(family, drawn_weight);
            window.set_options(weight_id, names, selected);
            window.set_enabled(weight_id, true);
            let is_bundled_default = self.roles[idx].top == TopOption::BundledDefault && index == 0 && drawn_weight == REGULAR;
            self.roles[idx].weights = weights;
            self.roles[idx].current = DrawnFont::System(face.clone());
            self.roles[idx].custom = if is_bundled_default { None } else { Some(face.clone()) };
            self.roles[idx].dirty = true;
            if family_changed {
                self.roles[idx].size = DEFAULT_FONT_SIZE;
                self.roles[idx].size_dirty = true;
            }
            let size = self.roles[idx].size;
            window.set_font_size(size_id(role), size, true);
            let preview_size = self.preview_em(role, &face, size);
            window.set_preview(
                preview_id,
                Some(words_in(self.language, preview_key)),
                Some(Some(face)),
                Some(preview_size),
                Some(role == Role::Map && self.map_outline),
            );
            if role == Role::Map {
                window.set_enabled("map_outline", true);
            }
            return;
        }
        if let Some(role) = Role::ALL.into_iter().find(|&role| ids(role).1 == id) {
            let (family_id, _, preview_id) = ids(role);
            let idx = at(role);
            let DrawnFont::System(cur_face) = &self.roles[idx].current else { return };
            let Some(&weight) = self.roles[idx].weights.get(index) else { return };
            let family_idx = window.selected(family_id).unwrap_or(0);
            let face = Face::new(cur_face.family.clone(), weight);
            let is_bundled_default = self.roles[idx].top == TopOption::BundledDefault && family_idx == 0 && weight == REGULAR;
            self.roles[idx].current = DrawnFont::System(face.clone());
            self.roles[idx].custom = if is_bundled_default { None } else { Some(face.clone()) };
            self.roles[idx].dirty = true;
            let preview_size = self.preview_em(role, &face, self.roles[idx].size);
            window.set_preview(preview_id, None, Some(Some(face)), Some(preview_size), None);
        }
    }

    /// Takes into `chosen`, the settings the page was made from, the
    /// language and the fonts `window` shows. A font left untouched stays as
    /// it was in `chosen`.
    pub fn read_back(&self, window: &Window, chosen: &mut Settings) {
        if let Some(&language) = window.selected("language").and_then(|i| Language::ALL.get(i)) {
            chosen.language = Some(language);
        }
        for role in Role::ALL {
            let (family_id, weight_id, _) = ids(role);
            let lists = self.lists(role);
            if lists.size_dirty || lists.size != lists.shown_size {
                chosen.set_font_size(role, lists.size);
            }
            if lists.dirty {
                *chosen.chosen_mut(role) = lists.custom.clone();
                continue;
            }
            let selected = window.selected(family_id);
            if lists.top == TopOption::GameOriginal && selected == Some(0) {
                if lists.shown != DrawnFont::GameOriginal {
                    *chosen.chosen_mut(role) = None;
                }
                continue;
            }
            let fallback_face = match &lists.current {
                DrawnFont::System(face) => Some(face),
                DrawnFont::GameOriginal => None,
            };
            let Some(family) = selected.and_then(|i| lists.families.get(i)).cloned().or_else(|| fallback_face.map(|f| f.family.clone())) else {
                continue;
            };
            let weight = window.selected(weight_id).and_then(|i| lists.weights.get(i).copied()).unwrap_or_else(|| fallback_face.map_or(REGULAR, |f| f.weight));
            let face = Face::new(family, weight);
            let current = DrawnFont::System(face.clone());
            if current != lists.shown {
                *chosen.chosen_mut(role) = if lists.top == TopOption::BundledDefault && selected == Some(0) && weight == REGULAR { None } else { Some(face) };
            }
        }
    }
}

/// The weights offered for `face`'s family, their localized names, and which
/// of them draws `face`. A family not installed offers the weight chosen for it.
fn weight_options(fonts: &impl FontSystem, face: &Face, words: &dyn Fn(&str) -> String) -> (Vec<u16>, Vec<String>, usize) {
    let offered = fonts.weights(&face.family);
    if offered.is_empty() {
        return (vec![face.weight], vec![words(system_font::weight_key(face.weight))], 0);
    }
    let drawn = fonts.drawn(face).map_or(face.weight, |d| d.weight);
    let selected = offered.iter().position(|(w, _)| *w == drawn).unwrap_or(0);
    let weights: Vec<u16> = offered.iter().map(|(w, _)| *w).collect();
    let raw_labels: Vec<String> = weights.iter().map(|&w| words(system_font::weight_key(w))).collect();
    let names: Vec<String> = weights
        .iter()
        .zip(&raw_labels)
        .map(|(&w, label)| if raw_labels.iter().filter(|l| *l == label).count() > 1 { format!("{label} ({w})") } else { label.clone() })
        .collect();
    (weights, names, selected)
}

/// A fixed table of installed fonts, for tests.
#[cfg(test)]
pub struct Table(pub Vec<(&'static str, &'static [u16], Writes)>);

/// Which text a font in a [`Table`] has the characters of.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Writes {
    Latin,
    Every,
}

#[cfg(test)]
impl FontSystem for Table {
    fn weights(&self, family: &str) -> Vec<(u16, String)> {
        self.0.iter().filter(|(f, ..)| *f == family).flat_map(|(_, weights, _)| weights.iter()).map(|&w| (w, system_font::weight_name(w).to_string())).collect()
    }

    fn families_with(&self, text: &str, _: Language) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> =
            self.0.iter().filter(|(.., writes)| *writes == Writes::Every || text.is_ascii()).map(|(f, ..)| (f.to_string(), f.to_string())).collect();
        out.sort();
        out
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Fonts as a test lays them out. Segoe UI lacks 600, the weight of the
    /// Latin languages' headings.
    pub fn installed() -> Table {
        use Writes::*;
        Table(vec![
            ("Segoe UI", &[300, 400, 700], Every),
            ("Georgia", &[400, 700], Latin),
            ("Consolas", &[400, 700], Latin),
            ("Cascadia Mono", &[200, 300, 400, 600, 700], Latin),
            ("Microsoft YaHei", &[300, 400, 700], Every),
            ("KaiTi", &[400], Every),
            ("Microsoft JhengHei", &[300, 400, 700], Every),
            ("Yu Gothic UI", &[300, 400, 500, 600, 700], Every),
            ("Malgun Gothic", &[300, 400, 700], Every),
            ("Heavy Sans", &[800, 900], Every),
        ])
    }

    fn keys(key: &str) -> String {
        key.to_string()
    }

    fn keys_in(language: Language, key: &str) -> String {
        format!("{}:{key}", language.id())
    }

    /// The page, and a window showing it alone.
    fn opened(next: &Settings) -> (FontsPage<Table>, Window) {
        let page = FontsPage::new(installed(), next);
        let mut window = Window::new("", page.widgets(next, &keys, &keys_in), 600.0);
        page.apply_option_faces(&mut window);
        (page, window)
    }

    /// The options of the drop-down list `id`.
    fn options(window: &Window, id: &str) -> Vec<String> {
        window
            .body
            .iter()
            .find_map(|widget| {
                let inner = match widget {
                    Widget::Managed { element, .. } => element.as_ref(),
                    other => other,
                };
                match inner {
                    Widget::Dropdown { id: i, options, .. } if *i == id => Some(options.clone()),
                    Widget::Labeled { control, .. } => match control.as_ref() {
                        Widget::Dropdown { id: i, options, .. } if *i == id => Some(options.clone()),
                        _ => None,
                    },
                    Widget::FontGroup { family_id, families, weight_id, weights, .. } => {
                        if *family_id == id {
                            Some(families.clone())
                        } else if *weight_id == id {
                            Some(weights.clone())
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            })
            .unwrap_or_default()
    }

    fn preview(window: &Window, id: &str) -> (String, Option<Face>, bool) {
        window
            .body
            .iter()
            .find_map(|widget| match widget {
                Widget::FontGroup { preview_id: i, preview_text: text, preview_face: face, preview_outline: outline, .. } if *i == id => {
                    Some((text.clone(), face.clone(), *outline))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing preview {id}"))
    }

    /// Selects the option `name` of the drop-down list `id`.
    fn select(window: &mut Window, id: &str, name: &str) -> usize {
        let options = options(window, id);
        let index = options.iter().position(|o| o == name).unwrap_or_else(|| panic!("{id} offers no {name}: {options:?}"));
        window.set_options(id, options, index);
        index
    }

    #[test]
    fn a_family_chosen_keeps_its_weight_or_takes_the_one_below() {
        let polish = Settings { language: Some(Language::Polish), ..Settings::default() };
        let (mut page, mut window) = opened(&polish);
        let bold = select(&mut window, "body_weight", "EU4HARMONY_WEIGHT_700");
        page.chose(&mut window, "body_weight", bold, &keys, &keys_in);
        let georgia = select(&mut window, "body", "Georgia");
        page.chose(&mut window, "body", georgia, &keys, &keys_in);
        assert_eq!(options(&window, "body_weight"), ["EU4HARMONY_WEIGHT_400", "EU4HARMONY_WEIGHT_700"]);
        assert_eq!(window.selected("body_weight"), Some(1));
        assert_eq!(preview(&window, "preview_body").1, Some(Face::new("Georgia", 700)));
        let kaiti = select(&mut window, "body", "KaiTi");
        page.chose(&mut window, "body", kaiti, &keys, &keys_in);
        assert_eq!((options(&window, "body_weight"), window.selected("body_weight")), (vec!["EU4HARMONY_WEIGHT_400".to_string()], Some(0)));
        let heavy = select(&mut window, "body", "Heavy Sans");
        page.chose(&mut window, "body", heavy, &keys, &keys_in);
        assert_eq!(
            (options(&window, "body_weight"), window.selected("body_weight")),
            (vec!["EU4HARMONY_WEIGHT_800".to_string(), "EU4HARMONY_WEIGHT_900".to_string()], Some(0))
        );
        let mut chosen = polish.clone();
        page.read_back(&window, &mut chosen);
        assert_eq!(chosen.body_font, Some(Face::new("Heavy Sans", 800)));
        assert_eq!((chosen.heading_font, chosen.map_font, chosen.console_font), (None, None, None));
        // Selecting the same language leaves the weight list untouched.
        let pl_idx = Language::ALL.iter().position(|&l| l == Language::Polish).unwrap();
        page.chose(&mut window, "language", pl_idx, &keys, &keys_in);
        assert_eq!(options(&window, "body_weight"), ["EU4HARMONY_WEIGHT_800", "EU4HARMONY_WEIGHT_900"]);
    }

    #[test]
    fn switching_language_refreshes_font_lists_keeps_supported_custom_and_resets_unsupported() {
        let english = Settings {
            language: Some(Language::English),
            // Georgia is Latin-only; Microsoft YaHei writes Every language.
            body_font: Some(Face::new("Georgia", 700)),
            heading_font: Some(Face::new("Microsoft YaHei", 700)),
            ..Settings::default()
        };
        let (mut page, mut window) = opened_with(installed_with_bundled(), &english);
        assert!(options(&window, "body").contains(&"Georgia".to_string()));
        assert_eq!(window.is_enabled("map_weight"), Some(false));
        assert_eq!(window.is_enabled("map_outline"), Some(false));
        let zh_idx = Language::ALL.iter().position(|&l| l == Language::SimpChinese).unwrap();
        window.set_options("language", Language::ALL.iter().map(|l| l.native_name().to_string()).collect(), zh_idx);
        page.chose(&mut window, "language", zh_idx, &keys, &keys_in);
        // Body list now hides Latin-only Georgia and puts Default at top; Georgia reset to default.
        assert!(!options(&window, "body").contains(&"Georgia".to_string()));
        assert_eq!(options(&window, "body").first().map(String::as_str), Some("EU4HARMONY_SETTINGS_FONT_DEFAULT"));
        assert_eq!(window.selected("body"), Some(0));
        // Map moved from English Game original to Chinese Default, enabling weight and outline.
        assert_eq!(window.is_enabled("map_weight"), Some(true));
        assert_eq!(window.is_enabled("map_outline"), Some(true));
        // Heading custom font (Microsoft YaHei 700) covers Chinese and is preserved.
        assert_eq!(options(&window, "heading")[window.selected("heading").unwrap()], "Microsoft YaHei");
        assert_eq!(preview(&window, "preview_heading").1, Some(Face::new("Microsoft YaHei", 700)));
        assert_eq!(preview(&window, "preview_body").0, "simp_chinese:EU4HARMONY_PREVIEW_BODY");
        let mut saved = english.clone();
        page.read_back(&window, &mut saved);
        assert_eq!(saved.language, Some(Language::SimpChinese));
        assert_eq!(saved.body_font, None);
        assert_eq!(saved.heading_font, Some(Face::new("Microsoft YaHei", 700)));

        // Switching back to English restores Game original for unchosen roles
        // and disables weight and map outline again.
        let en_idx = Language::ALL.iter().position(|&l| l == Language::English).unwrap();
        window.set_options("language", Language::ALL.iter().map(|l| l.native_name().to_string()).collect(), en_idx);
        page.chose(&mut window, "language", en_idx, &keys, &keys_in);
        assert_eq!(options(&window, "body").first().map(String::as_str), Some("EU4HARMONY_SETTINGS_FONT_GAME_ORIGINAL"));
        assert_eq!(window.selected("body"), Some(0));
        assert_eq!(window.is_enabled("body_weight"), Some(false));
        assert_eq!(window.is_enabled("map_weight"), Some(false));
        assert_eq!(window.is_enabled("map_outline"), Some(false));
        assert_eq!(preview(&window, "preview_body"), (NO_WEIGHT.to_string(), None, false));
    }

    #[test]
    fn reset_defaults_keeps_language_and_resets_fonts_and_map_outline() {
        let custom = Settings { language: Some(Language::Japanese), body_font: Some(Face::new("Heavy Sans", 900)), map_outline: false, ..Settings::default() };
        let (mut page, mut window) = opened(&custom);
        assert!(!preview(&window, "preview_map").2);
        page.reset_defaults(&mut window, &keys, &keys_in);
        assert!(preview(&window, "preview_map").2);
        assert_eq!(window.is_on("map_outline"), Some(true));
        let mut saved = custom.clone();
        page.read_back(&window, &mut saved);
        assert_eq!(saved.language, Some(Language::Japanese));
        assert_eq!(saved.body_font, None);

        // Resetting defaults in English returns body/heading/map to Game original.
        let custom_en = Settings {
            language: Some(Language::English),
            body_font: Some(Face::new("Segoe UI", 700)),
            map_font: Some(Face::regular("Georgia")),
            map_outline: false,
            ..Settings::default()
        };
        let (mut page, mut window) = opened(&custom_en);
        assert_eq!(window.is_enabled("map_weight"), Some(true));
        assert_eq!(window.is_enabled("map_outline"), Some(true));
        page.reset_defaults(&mut window, &keys, &keys_in);
        assert_eq!(window.selected("body"), Some(0));
        assert_eq!(window.selected("map"), Some(0));
        assert_eq!(window.is_enabled("body_weight"), Some(false));
        assert_eq!(window.is_enabled("map_weight"), Some(false));
        assert_eq!(window.is_enabled("map_outline"), Some(false));
        assert_eq!(window.is_on("map_outline"), Some(true));
        assert_eq!(preview(&window, "preview_map"), (NO_WEIGHT.to_string(), None, false));
        let mut saved = custom_en.clone();
        page.read_back(&window, &mut saved);
        assert_eq!(saved.language, Some(Language::English));
        assert_eq!((saved.body_font, saved.map_font), (None, None));
    }

    #[test]
    fn a_heading_left_lighter_than_its_default_follows_the_language() {
        // Polish headings ask for Segoe UI 600, which the table lacks: the
        // page shows its regular.
        let polish = Settings { language: Some(Language::Polish), ..Settings::default() };
        let (page, window) = opened(&polish);
        assert_eq!(options(&window, "heading_weight")[window.selected("heading_weight").unwrap()], "EU4HARMONY_WEIGHT_400");
        let mut chosen = polish.clone();
        page.read_back(&window, &mut chosen);
        assert_eq!(chosen, polish);
    }

    #[test]
    fn vanilla_languages_offer_and_default_to_game_original_with_disabled_controls() {
        for language in [Language::English, Language::French, Language::German, Language::Spanish] {
            let settings = Settings { language: Some(language), ..Settings::default() };
            let (mut page, mut window) = opened(&settings);
            for (id, weight_id, preview_id) in
                [("body", "body_weight", "preview_body"), ("heading", "heading_weight", "preview_heading"), ("map", "map_weight", "preview_map")]
            {
                let list = options(&window, id);
                assert_eq!(list.first().map(String::as_str), Some("EU4HARMONY_SETTINGS_FONT_GAME_ORIGINAL"), "{language:?} {id}");
                assert_eq!(window.selected(id), Some(0));
                assert_eq!(options(&window, weight_id), [NO_WEIGHT]);
                assert_eq!(window.is_enabled(weight_id), Some(false));
                assert_eq!(preview(&window, preview_id), (NO_WEIGHT.to_string(), None, false));
            }
            assert_eq!(window.is_enabled("map_outline"), Some(false));
            assert_eq!(window.is_enabled("body_size"), Some(false));
            assert_eq!(window.is_enabled("heading_size"), Some(false));
            assert_eq!(window.is_enabled("map_size"), Some(false));
            // Console stays a system font without Game original.
            assert!(!options(&window, "console").contains(&"EU4HARMONY_SETTINGS_FONT_GAME_ORIGINAL".to_string()));
            assert_eq!(window.is_enabled("console_weight"), Some(true));
            assert_eq!(window.is_enabled("console_size"), Some(true));
            // Saving unchanged keeps all fonts following the language.
            let mut unchanged = settings.clone();
            page.read_back(&window, &mut unchanged);
            assert_eq!(unchanged, settings);

            // Switching map from Game original to a system font enables weight
            // (defaulting to Regular), live preview, map_size, and map_outline;
            // switching back disables them again.
            let segoe = select(&mut window, "map", "Segoe UI");
            page.chose(&mut window, "map", segoe, &keys, &keys_in);
            assert_eq!(window.is_enabled("map_weight"), Some(true));
            assert_eq!(window.is_enabled("map_size"), Some(true));
            assert_eq!(window.is_enabled("map_outline"), Some(true));
            assert_eq!(
                (options(&window, "map_weight"), window.selected("map_weight")),
                (vec!["EU4HARMONY_WEIGHT_300".to_string(), "EU4HARMONY_WEIGHT_400".to_string(), "EU4HARMONY_WEIGHT_700".to_string()], Some(1))
            );
            assert_eq!(preview(&window, "preview_map"), (format!("{}:EU4HARMONY_PREVIEW_MAP", language.id()), Some(Face::regular("Segoe UI")), true));
            let mut with_system = settings.clone();
            page.read_back(&window, &mut with_system);
            assert_eq!(with_system.map_font, Some(Face::regular("Segoe UI")));

            let original = select(&mut window, "map", "EU4HARMONY_SETTINGS_FONT_GAME_ORIGINAL");
            assert_eq!(original, 0);
            page.chose(&mut window, "map", original, &keys, &keys_in);
            assert_eq!(window.is_enabled("map_weight"), Some(false));
            assert_eq!(window.is_enabled("map_size"), Some(false));
            assert_eq!(window.is_enabled("map_outline"), Some(false));
            assert_eq!(options(&window, "map_weight"), [NO_WEIGHT]);
            assert_eq!(preview(&window, "preview_map"), (NO_WEIGHT.to_string(), None, false));

            let mut back_to_original = Settings { map_font: Some(Face::regular("Segoe UI")), map_size: 70, ..settings.clone() };
            let (mut page_from_system, mut window_from_system) = opened(&back_to_original);
            assert_eq!(window_from_system.is_enabled("map_weight"), Some(true));
            assert_eq!(window_from_system.is_enabled("map_size"), Some(true));
            assert_eq!(window_from_system.value("map_size"), Some(70));
            assert_eq!(window_from_system.is_enabled("map_outline"), Some(true));
            let original = select(&mut window_from_system, "map", "EU4HARMONY_SETTINGS_FONT_GAME_ORIGINAL");
            page_from_system.chose(&mut window_from_system, "map", original, &keys, &keys_in);
            assert_eq!(window_from_system.is_enabled("map_weight"), Some(false));
            assert_eq!(window_from_system.is_enabled("map_size"), Some(false));
            assert_eq!(window_from_system.value("map_size"), Some(100));
            assert_eq!(window_from_system.is_enabled("map_outline"), Some(false));
            page_from_system.read_back(&window_from_system, &mut back_to_original);
            assert_eq!((back_to_original.map_font, back_to_original.map_size), (None, 100));
        }

        // Non-vanilla languages never offer Game original.
        for language in [
            Language::SimpChinese,
            Language::TradChinese,
            Language::Russian,
            Language::Polish,
            Language::BrazPor,
            Language::Japanese,
            Language::Korean,
            Language::Turkish,
        ] {
            let settings = Settings { language: Some(language), ..Settings::default() };
            let (_, window) = opened(&settings);
            for id in ["body", "heading", "map", "console"] {
                assert!(!options(&window, id).contains(&"EU4HARMONY_SETTINGS_FONT_GAME_ORIGINAL".to_string()), "{language:?} {id}");
            }
            assert_eq!(window.is_enabled("map_outline"), Some(true));
        }

        // A missing chosen font in English falls back to Game original in the
        // UI, yet leaving it untouched preserves the saved setting.
        let gone = Settings { language: Some(Language::English), map_font: Some(Face::new("Gone", 700)), ..Settings::default() };
        let (page, window) = opened(&gone);
        assert!(options(&window, "map").contains(&"Gone".to_string()));
        assert_eq!(window.selected("map"), Some(0));
        assert_eq!(window.is_enabled("map_weight"), Some(false));
        assert_eq!(window.is_enabled("map_outline"), Some(false));
        let mut kept = gone.clone();
        page.read_back(&window, &mut kept);
        assert_eq!(kept, gone);
    }

    #[test]
    fn a_font_offered_is_one_that_writes_the_language() {
        let chinese = Settings { language: Some(Language::SimpChinese), ..Settings::default() };
        let (_, window) = opened(&chinese);
        assert!(!options(&window, "body").contains(&"Georgia".to_string()));
        assert!(options(&window, "console").contains(&"Georgia".to_string()));
        let gone = Settings { map_font: Some(Face::new("Gone", 700)), ..chinese };
        let (_, window) = opened(&gone);
        assert!(options(&window, "map").contains(&"Gone".to_string()));
        assert_eq!(options(&window, "map")[window.selected("map").unwrap()], "KaiTi");
    }

    fn installed_with_bundled() -> Table {
        let mut table = installed().0;
        table.extend([
            ("FZPingXianYaSongS-R-GB", &[400][..], Writes::Every),
            ("FZYaSongS-B-GB", &[400][..], Writes::Every),
            ("FZShengShiKaiShuS-EB-GB", &[400][..], Writes::Every),
        ]);
        Table(table)
    }

    fn opened_with(table: Table, next: &Settings) -> (FontsPage<Table>, Window) {
        let page = FontsPage::new(table, next);
        let mut window = Window::new("", page.widgets(next, &keys, &keys_in), 600.0);
        page.apply_option_faces(&mut window);
        (page, window)
    }

    #[test]
    fn bundled_chinese_defaults_hide_real_names_and_offer_top_default_only_in_simplified_chinese() {
        let real_names = ["FZPingXianYaSongS-R-GB", "FZYaSongS-B-GB", "FZShengShiKaiShuS-EB-GB"];
        let chinese = Settings { language: Some(Language::SimpChinese), ..Settings::default() };
        let (page, window) = opened_with(installed_with_bundled(), &chinese);
        for id in ["body", "heading", "map", "console"] {
            let list = options(&window, id);
            for real in real_names {
                assert!(!list.contains(&real.to_string()), "{id} must not expose {real}: {list:?}");
            }
        }
        for id in ["body", "heading", "map"] {
            let list = options(&window, id);
            assert_eq!(list.first().map(String::as_str), Some("EU4HARMONY_SETTINGS_FONT_DEFAULT"), "{id}: {list:?}");
            assert_eq!(window.selected(id), Some(0), "{id} starts on Default");
        }
        assert!(!options(&window, "console").contains(&"EU4HARMONY_SETTINGS_FONT_DEFAULT".to_string()));
        let mut unchanged = chinese.clone();
        page.read_back(&window, &mut unchanged);
        assert_eq!(unchanged, chinese);

        let custom = Settings { body_font: Some(Face::new("Microsoft YaHei", 700)), ..chinese.clone() };
        let (mut page, mut window) = opened_with(installed_with_bundled(), &custom);
        assert_eq!(options(&window, "body")[window.selected("body").unwrap()], "Microsoft YaHei");
        let default_index = select(&mut window, "body", "EU4HARMONY_SETTINGS_FONT_DEFAULT");
        assert_eq!(default_index, 0);
        page.chose(&mut window, "body", default_index, &keys, &keys_in);
        assert_eq!((options(&window, "body_weight"), window.selected("body_weight")), (vec!["EU4HARMONY_WEIGHT_400".to_string()], Some(0)));
        let mut saved = custom.clone();
        page.read_back(&window, &mut saved);
        assert_eq!(saved.body_font, None);

        for language in [Language::English, Language::TradChinese, Language::Japanese] {
            let settings = Settings { language: Some(language), ..Settings::default() };
            let (_, window) = opened_with(installed_with_bundled(), &settings);
            for id in ["body", "heading", "map", "console"] {
                let list = options(&window, id);
                assert!(!list.contains(&"EU4HARMONY_SETTINGS_FONT_DEFAULT".to_string()), "{language:?} {id}: {list:?}");
                for real in real_names {
                    assert!(!list.contains(&real.to_string()), "{language:?} {id} exposes {real}: {list:?}");
                }
            }
        }
    }

    #[test]
    fn size_stepper_updates_preview_resets_on_family_switch_and_round_trips() {
        let polish = Settings { language: Some(Language::Polish), body_size: 115, ..Settings::default() };
        let (mut page, mut window) = opened(&polish);
        assert_eq!(window.value("body_size"), Some(115));
        assert_eq!(window.value("heading_size"), Some(100));
        assert_eq!(window.value("map_size"), Some(100));
        assert_eq!(window.value("console_size"), Some(100));
        let preview_size = |w: &Window, id: &str| {
            w.body
                .iter()
                .find_map(|widget| match widget {
                    Widget::FontGroup { preview_id, preview_size, .. } if *preview_id == id => Some(*preview_size),
                    _ => None,
                })
                .unwrap()
        };
        let initial_em = preview_size(&window, "preview_body");
        let initial_map_em = preview_size(&window, "preview_map");
        page.set_size(&mut window, "body_size", 125);
        page.set_size(&mut window, "map_size", 65);
        assert_eq!(window.value("body_size"), Some(125));
        assert_eq!(window.value("map_size"), Some(65));
        assert!(preview_size(&window, "preview_body") > initial_em);
        assert!(preview_size(&window, "preview_map") < initial_map_em);
        let mut saved = polish.clone();
        page.read_back(&window, &mut saved);
        assert_eq!(saved.body_size, 125);
        assert_eq!(saved.map_size, 65);
        assert_eq!(saved.body_font, None);

        // Map size clamps to its wider 50..=150 range.
        page.set_size(&mut window, "map_size", 145);
        assert_eq!(window.value("map_size"), Some(145));
        assert!(preview_size(&window, "preview_map") > initial_map_em);
        page.set_size(&mut window, "map_size", 200);
        assert_eq!(window.value("map_size"), Some(150));
        page.set_size(&mut window, "map_size", 10);
        assert_eq!(window.value("map_size"), Some(50));

        // Changing weight keeps size; changing family resets size to 100%.
        let bold = select(&mut window, "body_weight", "EU4HARMONY_WEIGHT_700");
        page.chose(&mut window, "body_weight", bold, &keys, &keys_in);
        assert_eq!(window.value("body_size"), Some(125));
        let georgia = select(&mut window, "body", "Georgia");
        page.chose(&mut window, "body", georgia, &keys, &keys_in);
        assert_eq!(window.value("body_size"), Some(100));
        page.read_back(&window, &mut saved);
        assert_eq!(saved.body_size, 100);
        assert_eq!(saved.body_font, Some(Face::new("Georgia", 700)));

        // Reset defaults returns all sizes to 100%.
        page.set_size(&mut window, "body_size", 120);
        page.set_size(&mut window, "map_size", 70);
        page.set_size(&mut window, "console_size", 90);
        page.reset_defaults(&mut window, &keys, &keys_in);
        assert_eq!((window.value("body_size"), window.value("map_size"), window.value("console_size")), (Some(100), Some(100), Some(100)));
        page.read_back(&window, &mut saved);
        assert_eq!((saved.body_size, saved.map_size, saved.console_size), (100, 100, 100));
    }
}
