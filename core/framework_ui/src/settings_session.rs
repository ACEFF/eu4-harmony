//! Self-contained settings-window session (`SettingsSession`) encapsulating
//! page construction, draft read-back, language preview rebuilds, page-level
//! default resets, Windows dump status controls, and troubleshooting state.
use crate::about_version_badge;
use crate::fonts_page::{FontSystem, FontsPage};
use crate::mods_window;
use crate::widgets::{ButtonStyle, Measure, RowButton, Side, SliderFormat, Widget, Window};
use eu4_harmony_core_base::settings::{self, FrameRateLimit, GameSpeed, Page, Settings, Shows, ZoomCenter};
use eu4_harmony_core_base::troubleshooting::{self, local_dumps};
use eu4_harmony_loc::Language;

/// Where problems with the framework are reported, as the About page names it.
pub(crate) const ISSUES: &str = "https://github.com/KisinTheFlame/eu4-harmony/issues";

/// Interactive widget IDs on the settings window's pages and footer.
pub(crate) const OPEN_ISSUES: &str = "open_issues";
pub(crate) const VIEW_UPDATE_NOTES: &str = "view_update_notes";
pub(crate) const OPEN_LOGS: &str = "open_logs";
pub(crate) const TROUBLESHOOTING: &str = "troubleshooting";
pub(crate) const ENABLE_DUMPS: &str = "enable_windows_dumps";
pub(crate) const DISABLE_DUMPS: &str = "disable_windows_dumps";
pub(crate) const RESET_PAGE: &str = "reset_page";
pub(crate) const SAVE: &str = "save";
pub(crate) const CANCEL: &str = "cancel";

/// Footer slot index holding the status/restart/error notice above the action bar.
pub(crate) const RESTART_LINE: usize = 0;

/// Settings window geometry in GUI units.
pub(crate) const SETTINGS_WIDTH: f32 = 800.0;
pub(crate) const SETTINGS_LIST: f32 = 204.0;

/// Tooltip and footer key for settings that cannot be changed during a game.
pub(crate) const MAIN_MENU_ONLY_KEY: &str = "EU4HARMONY_SETTINGS_MAIN_MENU_ONLY";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DumpAction {
    Enable,
    Disable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DumpStatus {
    NotConfigured,
    Harmony,
    External,
    Pending,
    Cancelled(DumpAction),
    Failed(DumpAction, String),
}

impl DumpStatus {
    pub(crate) fn from_status(result: std::io::Result<local_dumps::Configuration>) -> Self {
        match result {
            Ok(local_dumps::Configuration::NotConfigured) => Self::NotConfigured,
            Ok(local_dumps::Configuration::Harmony) => Self::Harmony,
            Ok(local_dumps::Configuration::External) => Self::External,
            Err(e) if e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_CANCELLED as i32) => Self::Cancelled(DumpAction::Enable),
            Err(e) => Self::Failed(DumpAction::Enable, e.to_string()),
        }
    }

    pub(crate) fn from_op(action: DumpAction, result: std::io::Result<()>) -> Self {
        match result {
            Ok(()) => match action {
                DumpAction::Enable => Self::Harmony,
                DumpAction::Disable => Self::NotConfigured,
            },
            Err(e) if e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_CANCELLED as i32) => Self::Cancelled(action),
            Err(e) => Self::Failed(action, e.to_string()),
        }
    }
}

pub(crate) type PreviewWords<'a> = &'a dyn Fn(Option<Language>, &str, &[(&str, &str)]) -> String;

/// Host-provided wording callbacks used by [`SettingsSession`] to render labels
/// in either the host's current UI language or the session's preview language.
pub(crate) struct SettingsWords<'a> {
    pub(crate) words_with: PreviewWords<'a>,
    pub(crate) words_in: &'a dyn Fn(Language, &str) -> String,
}

/// Host snapshot needed when opening or rebuilding the settings window.
pub(crate) struct SettingsSnapshot<'a> {
    pub(crate) current: &'a Settings,
    pub(crate) troubleshooting: &'a troubleshooting::State,
    pub(crate) has_update_notes: bool,
}

/// Parameters for opening a new [`SettingsSession`].
pub(crate) struct OpenSettings<F: FontSystem> {
    pub(crate) next: Settings,
    pub(crate) fonts: FontsPage<F>,
    pub(crate) display_hz: u32,
    pub(crate) dumps: DumpStatus,
    pub(crate) in_game: bool,
    pub(crate) initial_page: Option<Page>,
    pub(crate) screen: (f32, f32),
}

/// Active settings editing session owning the window, draft/baseline snapshots,
/// font-page controller, live language preview, and dump status.
pub(crate) struct SettingsSession<F: FontSystem> {
    window: Window,
    opened_next: Settings,
    opened_draft: Settings,
    fonts: FontsPage<F>,
    preview_language: Option<Language>,
    display_hz: u32,
    dumps_status: DumpStatus,
    in_game: bool,
}

impl<F: FontSystem> SettingsSession<F> {
    pub(crate) fn open(params: OpenSettings<F>, snapshot: &SettingsSnapshot<'_>, words: &SettingsWords<'_>, measure: &dyn Measure) -> Self {
        let mut session = Self {
            window: Window::new(String::new(), Vec::new(), SETTINGS_WIDTH),
            opened_draft: params.next.clone(),
            opened_next: params.next,
            fonts: params.fonts,
            preview_language: None,
            display_hz: params.display_hz,
            dumps_status: params.dumps,
            in_game: params.in_game,
        };
        let mut window = session.build_window(&session.opened_next, params.initial_page, snapshot, words);
        window.center(measure, params.screen.0, params.screen.1);
        session.opened_draft = session.chosen_from(&window);
        session.window = window;
        session
    }

    pub(crate) fn window(&self) -> &Window {
        &self.window
    }

    pub(crate) fn window_mut(&mut self) -> &mut Window {
        &mut self.window
    }

    pub(crate) fn in_game(&self) -> bool {
        self.in_game
    }

    pub(crate) fn preview_language(&self) -> Option<Language> {
        self.preview_language
    }

    pub(crate) fn active_page(&self) -> Option<Page> {
        self.window.side.as_ref().and_then(|s| Page::ALL.get(s.selected).copied())
    }

    pub(crate) fn chosen(&self) -> Settings {
        self.chosen_from(&self.window)
    }

    pub(crate) fn is_dirty(&self) -> bool {
        self.chosen() != self.opened_draft
    }

    fn chosen_from(&self, window: &Window) -> Settings {
        chosen_settings(window, &self.opened_next, &self.fonts, self.display_hz, self.in_game)
    }

    fn build_window(&self, draft: &Settings, initial_page: Option<Page>, snapshot: &SettingsSnapshot<'_>, words: &SettingsWords<'_>) -> Window {
        let preview = self.preview_language;
        let ww = |key: &str, args: &[(&str, &str)]| (words.words_with)(preview, key, args);
        let w = |key: &str| (words.words_with)(preview, key, &[]);
        let pages = Page::ALL
            .into_iter()
            .map(|page| match page {
                Page::LanguageFonts => {
                    let widgets = self.fonts.widgets(draft, &w, words.words_in);
                    if self.in_game {
                        disable_main_menu_only(widgets)
                    } else {
                        widgets
                    }
                }
                Page::Advanced => advanced_page(draft, self.display_hz, &self.dumps_status, self.in_game, &w, &ww),
                Page::About => about_page(snapshot.troubleshooting, snapshot.has_update_notes, &w, &ww),
                _ => settings_page(page, draft, &self.opened_next, self.display_hz, self.in_game, &ww),
            })
            .collect();
        let footer = vec![
            Widget::Label(String::new()),
            Widget::ButtonRow(vec![
                RowButton { id: RESET_PAGE, label: w("EU4HARMONY_SETTINGS_RESET_PAGE"), style: ButtonStyle::Ghost, enabled: true, align_right: false },
                RowButton { id: CANCEL, label: w("EU4HARMONY_SETTINGS_CANCEL"), style: ButtonStyle::Normal, enabled: true, align_right: true },
                RowButton { id: SAVE, label: w("EU4HARMONY_SETTINGS_SAVE"), style: ButtonStyle::Primary, enabled: true, align_right: true },
            ]),
        ];
        let side = Side::new("pages", Page::ALL.iter().map(|page| w(page.title())).collect(), SETTINGS_LIST);
        let mut window = Window::new(w("EU4HARMONY_SETTINGS_TITLE"), Vec::new(), SETTINGS_WIDTH).with_side(side).with_pages(pages).with_footer(footer);
        self.fonts.apply_option_faces(&mut window);
        if let Some(target) = initial_page {
            if let Some(index) = Page::ALL.iter().position(|&p| p == target) {
                window.select_page(index);
            }
        } else if self.in_game {
            if let Some(first_editable) = Page::ALL.iter().position(|p| p.editable_in_game()) {
                window.select_page(first_editable);
            }
        }
        let resettable = page_resettable(&window, self.in_game);
        window.set_row_button_enabled(RESET_PAGE, resettable);
        window.footer_mut()[RESTART_LINE] = footer_notice(&window, snapshot.current, &self.opened_next, &self.fonts, self.display_hz, self.in_game, &w);
        window
    }

    /// Handles a choice bar or drop-down selection (including live language
    /// preview rebuilds and font page cascades), then refreshes the footer.
    pub(crate) fn chose(&mut self, id: &str, index: usize, snapshot: &SettingsSnapshot<'_>, words: &SettingsWords<'_>, measure: &dyn Measure) {
        if !self.in_game && id == "language" {
            if let Some(&new_lang) = Language::ALL.get(index) {
                if new_lang != self.fonts.language() {
                    let active_page = self.active_page();
                    let mut draft = self.chosen();
                    let w = |key: &str| (words.words_in)(new_lang, key);
                    self.preview_language = Some(new_lang);
                    self.fonts.chose(&mut self.window, id, index, &w, words.words_in);
                    draft.language = Some(new_lang);
                    let mut rebuilt = self.build_window(&draft, active_page, snapshot, words);
                    rebuilt.restore_view_from(&self.window, measure);
                    self.window = rebuilt;
                    return;
                }
            }
        }
        let preview = self.preview_language;
        let w = |key: &str| (words.words_with)(preview, key, &[]);
        if !self.in_game {
            self.fonts.chose(&mut self.window, id, index, &w, words.words_in);
        }
        let resettable = page_resettable(&self.window, self.in_game);
        self.window.set_row_button_enabled(RESET_PAGE, resettable);
        self.refresh_footer(snapshot.current, words);
    }

    pub(crate) fn switched(&mut self, id: &str, on: bool, current: &Settings, words: &SettingsWords<'_>) {
        if id == "map_outline" {
            self.fonts.set_map_outline(&mut self.window, on);
        }
        self.refresh_footer(current, words);
    }

    pub(crate) fn slid(&mut self, id: &str, value: u32, current: &Settings, words: &SettingsWords<'_>) {
        if !self.in_game {
            self.fonts.set_size(&mut self.window, id, value);
        }
        self.refresh_footer(current, words);
    }

    pub(crate) fn refresh_footer(&mut self, current: &Settings, words: &SettingsWords<'_>) {
        let preview = self.preview_language;
        let w = |key: &str| (words.words_with)(preview, key, &[]);
        self.window.footer_mut()[RESTART_LINE] = footer_notice(&self.window, current, &self.opened_next, &self.fonts, self.display_hz, self.in_game, &w);
    }

    /// Resets only the currently active page to its defaults, clearing any
    /// manual non-preset baseline values on that page so `read_back` returns
    /// exact defaults.
    pub(crate) fn reset_active_page(&mut self, current: &Settings, words: &SettingsWords<'_>) {
        if !page_resettable(&self.window, self.in_game) {
            return;
        }
        let Some(index) = self.window.side.as_ref().map(|s| s.selected) else { return };
        let Some(&page) = Page::ALL.get(index) else { return };
        let preview = self.preview_language;
        let w = |key: &str| (words.words_with)(preview, key, &[]);
        let ww = |key: &str, args: &[(&str, &str)]| (words.words_with)(preview, key, args);
        let defaults = Settings::default();
        let mut shown = if self.in_game { self.opened_next.clone() } else { defaults.clone() };
        for setting in settings::SETTINGS.iter().filter(|s| s.page == page && (!self.in_game || s.editable_in_game())) {
            setting.copy(&defaults, &mut self.opened_next);
            setting.copy(&defaults, &mut shown);
        }
        match page {
            Page::LanguageFonts => {
                self.fonts.reset_defaults(&mut self.window, &w, words.words_in);
            }
            Page::Advanced => {
                let widgets = advanced_page(&shown, self.display_hz, &self.dumps_status, self.in_game, &w, &ww);
                replace_page(&mut self.window, index, widgets);
            }
            Page::About => {}
            _ => {
                let widgets = settings_page(page, &shown, &self.opened_next, self.display_hz, self.in_game, &ww);
                replace_page(&mut self.window, index, widgets);
            }
        }
        self.refresh_footer(current, words);
    }

    pub(crate) fn set_dump_status(&mut self, status: DumpStatus, words: &SettingsWords<'_>) {
        self.dumps_status = status;
        let index = Page::ALL.iter().position(|&p| p == Page::Advanced).expect("Advanced page");
        let preview = self.preview_language;
        let w = |key: &str| (words.words_with)(preview, key, &[]);
        let ww = |key: &str, args: &[(&str, &str)]| (words.words_with)(preview, key, args);
        let draft = self.chosen();
        let widgets = advanced_page(&draft, self.display_hz, &self.dumps_status, self.in_game, &w, &ww);
        replace_page(&mut self.window, index, widgets);
    }

    pub(crate) fn set_troubleshooting(&mut self, state: &troubleshooting::State, words: &SettingsWords<'_>) {
        let preview = self.preview_language;
        let line = troubleshooting_line(state, &|key, args| (words.words_with)(preview, key, args));
        self.window.set_label_after(TROUBLESHOOTING, line);
    }

    pub(crate) fn set_save_error(&mut self, error: &str, words: &SettingsWords<'_>) {
        let line = (words.words_with)(self.preview_language, "EU4HARMONY_SETTINGS_SAVE_FAILED", &[("ERROR", error)]);
        self.window.footer_mut()[RESTART_LINE] = Widget::Label(line);
    }
}

pub(crate) fn main_menu_only_tooltip() -> eu4_harmony_lua::Text {
    eu4_harmony_lua::Text::key(MAIN_MENU_ONLY_KEY.into())
}

fn disable_widget(widget: Widget) -> Widget {
    if matches!(widget, Widget::Gap | Widget::Divider | Widget::PageHeader(_)) {
        widget
    } else {
        widget.with_enabled(false).with_tooltip(main_menu_only_tooltip())
    }
}

fn disable_main_menu_only(widgets: Vec<Widget>) -> Vec<Widget> {
    widgets.into_iter().map(disable_widget).collect()
}

/// The widgets of the settings in [`settings::SETTINGS`] that `page` shows,
/// in their order there, showing the values `shown` has on a `display_hz`
/// display (with frame-rate choice options anchored to `options_base` so
/// rebuilding preserves choice indices for [`read_back`]); each interactive
/// widget's id is its setting's key. When `in_game` is true, settings that
/// cannot be modified during a session are disabled.
pub(crate) fn setting_widgets(
    page: Page,
    shown: &Settings,
    options_base: &Settings,
    display_hz: u32,
    in_game: bool,
    words_with: mods_window::Words,
) -> Vec<Widget> {
    let words = |key: &str| words_with(key, &[]);
    let mut out = Vec::new();
    for (idx, setting) in settings::SETTINGS.iter().filter(|s| s.page == page).enumerate() {
        if idx > 0 {
            out.push(Widget::Divider);
        }
        let enabled = !in_game || setting.editable_in_game();
        let row = match setting.shows {
            Shows::Toggle { label, field } => Widget::Toggle { id: setting.key, label: words(label), on: (field.get)(shown) },
            Shows::FrameRate { label, unlimited_tooltip, field } => {
                let base_limit = (field.get)(options_base);
                let (choices, initial) = settings::frame_rate_choices(base_limit, display_hz);
                let current_limit = (field.get)(shown);
                let display = if settings::FRAME_RATE_BOUNDS.contains(&display_hz) { display_hz } else { 60 };
                let selected = if current_limit == base_limit {
                    initial
                } else {
                    match current_limit {
                        FrameRateLimit::Display => choices.iter().position(|&c| c == FrameRateLimit::Hz(display)).unwrap_or(initial),
                        FrameRateLimit::Unlimited => choices.len() - 1,
                        FrameRateLimit::Hz(r) => choices.iter().position(|&c| c == FrameRateLimit::Hz(r)).unwrap_or(initial),
                    }
                };
                let options = choices
                    .iter()
                    .map(|choice| match choice {
                        FrameRateLimit::Display => display_hz.to_string(),
                        FrameRateLimit::Hz(r) => r.to_string(),
                        FrameRateLimit::Unlimited => "∞".to_string(),
                    })
                    .collect();
                let tooltips = choices
                    .iter()
                    .map(|choice| match choice {
                        FrameRateLimit::Unlimited if enabled => eu4_harmony_lua::Text::key(unlimited_tooltip.into()),
                        _ => Default::default(),
                    })
                    .collect();
                Widget::Labeled { label: words(label), status: None, control: Box::new(Widget::Choice { id: setting.key, options, tooltips, selected }) }
            }
            Shows::Slider { label, min, max, format, field, .. } => Widget::Labeled {
                label: words(label),
                status: None,
                control: Box::new(Widget::Slider { id: setting.key, min, max, value: (field.get)(shown).clamp(min, max), format: SliderFormat::Fn(format) }),
            },
            Shows::ZoomCenter { label, field } => {
                let options = ZoomCenter::ALL
                    .iter()
                    .map(|choice| match choice {
                        ZoomCenter::Cursor => words("EU4HARMONY_SETTINGS_ZOOM_CENTER_CURSOR"),
                        ZoomCenter::Screen => words("EU4HARMONY_SETTINGS_ZOOM_CENTER_SCREEN"),
                    })
                    .collect();
                Widget::Labeled {
                    label: words(label),
                    status: None,
                    control: Box::new(Widget::Choice { id: setting.key, options, tooltips: Vec::new(), selected: (field.get)(shown).choice_index() }),
                }
            }
            Shows::GameSpeed { label, field } => {
                let current = (field.get)(shown);
                let index = current.slider_index();
                let mut labels: Vec<String> = settings::GAME_SPEED_PRESETS
                    .iter()
                    .map(|&rate| {
                        let text = GameSpeed::format_rate(rate);
                        words_with("EU4HARMONY_SETTINGS_GAME_SPEED_RATE", &[("RATE", &text)])
                    })
                    .collect();
                labels.push(words("EU4HARMONY_SETTINGS_GAME_SPEED_UNLIMITED"));
                if !current.is_preset() {
                    if let Some(rate) = current.rate() {
                        let text = GameSpeed::format_rate(rate);
                        if let Some(slot) = labels.get_mut(index as usize) {
                            *slot = words_with("EU4HARMONY_SETTINGS_GAME_SPEED_RATE", &[("RATE", &text)]);
                        }
                    }
                }
                Widget::Labeled {
                    label: words(label),
                    status: None,
                    control: Box::new(Widget::Slider {
                        id: setting.key,
                        min: 0,
                        max: settings::GAME_SPEED_PRESETS.len() as u32,
                        value: index,
                        format: SliderFormat::Labels(labels),
                    }),
                }
            }
        };
        out.push(if enabled { row } else { disable_widget(row) });
    }
    out
}

/// A page with nothing but settings from [`settings::SETTINGS`].
pub(crate) fn settings_page(
    page: Page,
    shown: &Settings,
    options_base: &Settings,
    display_hz: u32,
    in_game: bool,
    words_with: mods_window::Words,
) -> Vec<Widget> {
    let mut out = vec![Widget::PageHeader(words_with(page.title(), &[]))];
    out.extend(setting_widgets(page, shown, options_base, display_hz, in_game, words_with));
    out
}

/// The Advanced page: opt-in remote control toggle (main-menu only), log
/// folder shortcut, and Windows crash dump management.
pub(crate) fn advanced_page(
    shown: &Settings,
    display_hz: u32,
    dumps: &DumpStatus,
    in_game: bool,
    words: &dyn Fn(&str) -> String,
    words_with: mods_window::Words,
) -> Vec<Widget> {
    let mut page = vec![Widget::PageHeader(words("EU4HARMONY_SETTINGS_PAGE_ADVANCED"))];
    page.extend(setting_widgets(Page::Advanced, shown, shown, display_hz, in_game, words_with));
    page.push(Widget::Gap);
    page.push(Widget::Divider);
    page.push(Widget::Gap);
    page.push(Widget::Button { id: OPEN_LOGS, label: words("EU4HARMONY_ADVANCED_OPEN_LOGS"), style: ButtonStyle::Normal });
    page.push(Widget::Gap);
    page.push(Widget::Divider);
    page.push(Widget::Gap);
    let enable_button = || Widget::Button { id: ENABLE_DUMPS, label: words("EU4HARMONY_DUMPS_ENABLE"), style: ButtonStyle::Normal };
    let disable_button = || Widget::Button { id: DISABLE_DUMPS, label: words("EU4HARMONY_DUMPS_DISABLE"), style: ButtonStyle::Danger };
    match dumps {
        DumpStatus::NotConfigured => {
            page.push(enable_button());
        }
        DumpStatus::Harmony => {
            page.push(Widget::Label(words("EU4HARMONY_DUMPS_CONFIGURED")));
            page.push(disable_button());
        }
        DumpStatus::External => {
            page.push(Widget::Label(words("EU4HARMONY_DUMPS_EXTERNAL")));
        }
        DumpStatus::Pending => {
            page.push(Widget::Label(words("EU4HARMONY_DUMPS_PENDING")));
        }
        DumpStatus::Cancelled(DumpAction::Enable) => {
            page.push(enable_button());
            page.push(Widget::Label(words("EU4HARMONY_DUMPS_CANCELLED")));
        }
        DumpStatus::Cancelled(DumpAction::Disable) => {
            page.push(Widget::Label(words("EU4HARMONY_DUMPS_CONFIGURED")));
            page.push(disable_button());
            page.push(Widget::Label(words("EU4HARMONY_DUMPS_CANCELLED")));
        }
        DumpStatus::Failed(DumpAction::Enable, e) => {
            page.push(enable_button());
            page.push(Widget::Label(words_with("EU4HARMONY_DUMPS_FAILED", &[("ERROR", e)])));
        }
        DumpStatus::Failed(DumpAction::Disable, e) => {
            page.push(Widget::Label(words("EU4HARMONY_DUMPS_CONFIGURED")));
            page.push(disable_button());
            page.push(Widget::Label(words_with("EU4HARMONY_DUMPS_DISABLE_FAILED", &[("ERROR", e)])));
        }
    }
    page
}

/// The About page: brand hero card with version badge and clickable issue
/// tracker link, optional current-version release notes button, compact
/// troubleshooting export button, and privacy note.
fn about_page(troubleshooting: &troubleshooting::State, has_update_notes: bool, words: &dyn Fn(&str) -> String, words_with: mods_window::Words) -> Vec<Widget> {
    let mut page = vec![
        Widget::PageHeader(words("EU4HARMONY_SETTINGS_PAGE_ABOUT")),
        Widget::AboutHero {
            name: "Harmony".into(),
            version: about_version_badge(words_with),
            link_id: OPEN_ISSUES,
            link_label: words_with("EU4HARMONY_ABOUT_ISSUES", &[("ISSUES", ISSUES)]),
        },
    ];
    if has_update_notes {
        page.push(Widget::Button { id: VIEW_UPDATE_NOTES, label: words("EU4HARMONY_ABOUT_UPDATE_NOTES"), style: ButtonStyle::Normal });
    }
    page.extend([
        Widget::Button { id: TROUBLESHOOTING, label: words("EU4HARMONY_ABOUT_TROUBLESHOOTING"), style: ButtonStyle::Normal },
        Widget::Label(troubleshooting_line(troubleshooting, words_with)),
        Widget::Gap,
        Widget::Label(words("EU4HARMONY_ABOUT_TROUBLESHOOTING_PRIVACY")),
    ]);
    page
}

/// What the troubleshooting files' packing has come to, as the line under
/// its button says it.
pub(crate) fn troubleshooting_line(state: &troubleshooting::State, words_with: mods_window::Words) -> String {
    use troubleshooting::State;
    match state {
        State::Idle => String::new(),
        State::Packing => words_with("EU4HARMONY_ABOUT_PACKING", &[]),
        State::Saved(file) => words_with("EU4HARMONY_ABOUT_SAVED", &[("FILE", file)]),
        State::Failed(why) => words_with("EU4HARMONY_ABOUT_NOT_SAVED", &[("ERROR", why)]),
    }
}

/// Whether the active page in `w` can be reset to defaults right now.
fn page_resettable(w: &Window, in_game: bool) -> bool {
    let Some(page) = w.side.as_ref().and_then(|s| Page::ALL.get(s.selected)).copied() else { return false };
    page != Page::About && (!in_game || page.editable_in_game())
}

/// The line at [`RESTART_LINE`]: in the main menu, says when a change waits
/// for the next start; in a game, says when the viewed page can only be
/// changed from the main menu; empty otherwise so the buttons stay put.
pub(crate) fn footer_notice(
    w: &Window,
    current: &Settings,
    next: &Settings,
    fonts: &FontsPage<impl FontSystem>,
    display_hz: u32,
    in_game: bool,
    words: &dyn Fn(&str) -> String,
) -> Widget {
    if in_game {
        let locked = w.side.as_ref().and_then(|s| Page::ALL.get(s.selected)).is_some_and(|p| !p.editable_in_game());
        return Widget::Label(if locked { words(MAIN_MENU_ONLY_KEY) } else { String::new() });
    }
    let waits = current.waits_for_restart(&chosen_settings(w, next, fonts, display_hz, false));
    Widget::Label(if waits { words("EU4HARMONY_SETTINGS_RESTART") } else { String::new() })
}

/// Takes into `chosen` what the settings window `w` shows of the settings
/// in [`settings::SETTINGS`]; one it does not show (or that is disabled in
/// a game) keeps its value.
pub(crate) fn read_back(w: &Window, next: &Settings, display_hz: u32, in_game: bool, chosen: &mut Settings) {
    for setting in &settings::SETTINGS {
        if in_game && !setting.editable_in_game() {
            continue;
        }
        match setting.shows {
            Shows::Toggle { field, .. } => {
                if let Some(on) = w.is_on(setting.key) {
                    (field.set)(chosen, on);
                }
            }
            Shows::FrameRate { field, .. } => {
                if let Some(index) = w.selected(setting.key) {
                    let before = (field.get)(next);
                    let (choices, initial) = settings::frame_rate_choices(before, display_hz);
                    if index == initial {
                        (field.set)(chosen, before);
                    } else if let Some(&choice) = choices.get(index) {
                        (field.set)(chosen, choice);
                    }
                }
            }
            Shows::Slider { field, .. } => {
                if let Some(value) = w.value(setting.key) {
                    (field.set)(chosen, value);
                }
            }
            Shows::ZoomCenter { field, .. } => {
                if let Some(center) = w.selected(setting.key).and_then(ZoomCenter::from_choice_index) {
                    (field.set)(chosen, center);
                }
            }
            Shows::GameSpeed { field, .. } => {
                if let Some(index) = w.value(setting.key) {
                    let before = (field.get)(next);
                    if index == before.slider_index() {
                        (field.set)(chosen, before);
                    } else {
                        (field.set)(chosen, GameSpeed::from_slider_index(index));
                    }
                }
            }
        }
    }
}

/// The settings the settings window `w` saves: `next`, which it was opened
/// with, as `w` changed it.
pub(crate) fn chosen_settings(w: &Window, next: &Settings, fonts: &FontsPage<impl FontSystem>, display_hz: u32, in_game: bool) -> Settings {
    let mut chosen = next.clone();
    if !in_game {
        fonts.read_back(w, &mut chosen);
    }
    read_back(w, next, display_hz, in_game, &mut chosen);
    chosen
}

/// Replaces the page at `index` in a multi-page window whether it is currently
/// active (`window.body`) or stored in `window.pages`.
fn replace_page(window: &mut Window, index: usize, widgets: Vec<Widget>) {
    if window.side.as_ref().is_some_and(|side| side.selected == index) {
        window.body = widgets;
    } else {
        window.pages[index] = widgets;
    }
}

/// Helper for unit tests verifying the active About version badge format.
#[cfg(test)]
pub(crate) fn test_active_version_badge(words_with: mods_window::Words) -> String {
    crate::active_version_badge(words_with)
}
