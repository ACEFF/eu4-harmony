//! High-level Steam Workshop publishing workflows (create, upload, page sync,
//! and status inspection) built over the [`UgcClient`] port.
//!
//! Both `eu4-harmony-cli` and `xtask` delegate all multi-step Steam UGC
//! orchestration here: creating an item and persisting its id before the first
//! upload, checking item ownership, splitting primary and secondary language
//! updates, applying preview and dependency diffs, and reporting Steam legal
//! agreement notices.
use crate::{
    format_preview_line, format_unix_utc, plan_dependency_ops, plan_preview_ops, CreateOutcome, ItemDetails, ItemUpdate, ProgressPrinter, Result,
    SubmitOutcome, UpdateProgress, Visibility, LEGAL_AGREEMENT_URL,
};
use std::{
    collections::BTreeSet,
    fmt::Write as _,
    path::{Path, PathBuf},
};

/// Steam Workshop page URL for `published_file_id`.
pub fn workshop_item_url(published_file_id: u64) -> String {
    format!("https://steamcommunity.com/sharedfiles/filedetails/?id={published_file_id}")
}

/// Port over Steamworks `ISteamUGC` / `ISteamUser` operations so publishing
/// workflows can be driven against [`crate::SteamUgc`] in production and an
/// in-memory fake in tests.
pub trait UgcClient {
    fn steam_id(&self) -> u64;
    fn query_item(&self, published_file_id: u64, language: Option<&str>) -> Result<ItemDetails>;
    fn create_item(&self, app_id: u32) -> Result<CreateOutcome>;
    fn add_dependency(&self, parent_id: u64, child_id: u64) -> Result<()>;
    fn remove_dependency(&self, parent_id: u64, child_id: u64) -> Result<()>;
    fn update_item(&self, app_id: u32, published_file_id: u64, update: &ItemUpdate<'_>, on_progress: &mut dyn FnMut(UpdateProgress)) -> Result<SubmitOutcome>;
}

/// Sink for user-facing progress, status lines, and warnings during publishing.
pub trait PublishObserver {
    fn status(&mut self, line: &str);
    fn warning(&mut self, line: &str);
    fn progress(&mut self, progress: UpdateProgress);
}

/// Default terminal observer that prints status lines to stdout, warnings to
/// stderr, and deduplicated upload progress through [`ProgressPrinter`].
pub struct ConsoleObserver {
    progress: ProgressPrinter,
}

impl Default for ConsoleObserver {
    fn default() -> Self {
        Self::new()
    }
}

impl ConsoleObserver {
    pub fn new() -> Self {
        Self { progress: ProgressPrinter::new() }
    }
}

impl PublishObserver for ConsoleObserver {
    fn status(&mut self, line: &str) {
        println!("{line}");
    }

    fn warning(&mut self, line: &str) {
        eprintln!("{line}");
    }

    fn progress(&mut self, progress: UpdateProgress) {
        self.progress.report(progress);
    }
}

/// One language's validated Workshop title and/or BBCode description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalizedText {
    pub language: String,
    pub title: Option<String>,
    pub description: Option<String>,
}

/// Validated Workshop page metadata and assets to sync alongside or without a
/// content upload. `None` fields are left untouched on Steam.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageSpec {
    pub cover: Option<PathBuf>,
    pub slides: Option<Vec<PathBuf>>,
    pub tags: Option<Vec<String>>,
    pub required_items: Option<Vec<u64>>,
    pub localized: Vec<LocalizedText>,
}

impl PageSpec {
    /// Whether syncing this page requires a `SubmitItemUpdate` call (as opposed
    /// to only dependency mutations or nothing at all).
    pub fn has_item_update(&self, visibility: Option<Visibility>) -> bool {
        !self.localized.is_empty() || self.cover.is_some() || self.slides.is_some() || self.tags.is_some() || visibility.is_some()
    }

    /// Whether neither item metadata nor required-item dependencies are set.
    pub fn is_empty(&self, visibility: Option<Visibility>) -> bool {
        !self.has_item_update(visibility) && self.required_items.is_none()
    }
}

/// Inputs for creating a brand-new Workshop item and uploading its initial
/// content (and optional localized page).
#[derive(Debug)]
pub struct CreateRequest<'a> {
    pub content_dir: &'a Path,
    pub cover: Option<&'a Path>,
    pub fallback_title: &'a str,
    pub visibility: Option<Visibility>,
    pub change_note: Option<&'a str>,
    pub page: Option<&'a PageSpec>,
}

/// Outcome of [`create_and_upload`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CreateReport {
    pub published_file_id: u64,
    pub visibility: Visibility,
    pub needs_legal_agreement: bool,
}

/// Inputs for uploading new content (and optional page sync) to an existing
/// Workshop item.
#[derive(Debug)]
pub struct UploadRequest<'a> {
    pub published_file_id: u64,
    pub content_dir: &'a Path,
    pub cover: Option<&'a Path>,
    pub visibility: Option<Visibility>,
    pub change_note: Option<&'a str>,
    pub page: Option<&'a PageSpec>,
}

/// Outcome of [`upload_existing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadReport {
    pub published_file_id: u64,
    pub owner_matches: bool,
    pub needs_legal_agreement: bool,
}

/// Inputs for syncing only Workshop page metadata, assets, and dependencies.
#[derive(Debug)]
pub struct SyncPageRequest<'a> {
    pub published_file_id: u64,
    pub visibility: Option<Visibility>,
    pub page: &'a PageSpec,
}

/// Outcome of [`sync_page`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncPageReport {
    pub published_file_id: u64,
    pub owner_matches: bool,
    pub needs_legal_agreement: bool,
    pub preview_ops_count: usize,
    pub added_dependencies: Vec<u64>,
    pub removed_dependencies: Vec<u64>,
}

/// Live status snapshot returned by [`inspect_item`].
#[derive(Clone, Debug)]
pub struct ItemStatus {
    pub current_user: u64,
    pub details: ItemDetails,
    pub has_extra_languages: bool,
    pub localized_titles: Vec<(String, String)>,
}

impl ItemStatus {
    /// Formats a terminal-ready multi-line summary shared by `cli` and `xtask`.
    pub fn format(&self, channel: Option<&str>) -> String {
        let mut out = String::new();
        if let Some(ch) = channel {
            let _ = writeln!(out, "channel:     {ch}");
        }
        let d = &self.details;
        let _ = writeln!(out, "item id:     {}", d.published_file_id);
        let _ = writeln!(out, "url:         {}", workshop_item_url(d.published_file_id));
        let _ = writeln!(out, "signed in:   {}", self.current_user);
        let owner_note = if d.owner_steam_id == self.current_user { "matches signed-in account" } else { "differs from signed-in account" };
        let _ = writeln!(out, "owner:       {} ({owner_note})", d.owner_steam_id);

        if !self.has_extra_languages {
            let _ = writeln!(out, "title (en):  {}", d.title);
        } else {
            let _ = writeln!(out, "titles:");
            let _ = writeln!(out, "  english:   {}", d.title);
            for (lang, title) in &self.localized_titles {
                let _ = writeln!(out, "  {lang:<10} {title}");
            }
        }
        let _ = writeln!(out, "visibility:  {}", Visibility::label(d.visibility_raw));
        let tags = if d.tags.is_empty() { "(none)".to_string() } else { d.tags.join(", ") };
        let _ = writeln!(out, "tags:        {tags}");
        let required =
            if d.required_items.is_empty() { "(none)".to_string() } else { d.required_items.iter().map(u64::to_string).collect::<Vec<_>>().join(", ") };
        let _ = writeln!(out, "required:    {required}");
        let _ = writeln!(out, "created:     {} ({})", format_unix_utc(d.time_created), d.time_created);
        let _ = writeln!(out, "updated:     {} ({})", format_unix_utc(d.time_updated), d.time_updated);
        let _ = writeln!(out, "description: {} UTF-8 bytes", d.description.len());
        let _ = writeln!(out, "previews:    {} additional", d.additional_previews.len());
        for preview in &d.additional_previews {
            let _ = writeln!(out, "  [{}] {}", preview.index, format_preview_line(preview));
        }
        out
    }
}

/// Creates a new Workshop item, invokes `persist_id` immediately before any
/// upload starts so a subsequent upload failure cannot lose the new item id,
/// uploads initial content (and optional localized page, showcase slides, and
/// required items), and returns a [`CreateReport`].
pub fn create_and_upload<C: UgcClient, O: PublishObserver>(
    client: &C,
    app_id: u32,
    req: &CreateRequest<'_>,
    persist_id: impl FnOnce(u64) -> Result<()>,
    observer: &mut O,
) -> Result<CreateReport> {
    let created = client.create_item(app_id)?;
    let new_id = created.published_file_id;
    persist_id(new_id)?;

    let mut needs_legal = created.needs_legal_agreement;
    if created.needs_legal_agreement {
        warn_legal_agreement(observer);
    }

    let initial_visibility = req.visibility.unwrap_or(Visibility::Private);
    if let Some(page) = req.page {
        let preview_ops = page.slides.as_deref().map(|s| plan_preview_ops(&[], s)).unwrap_or_default();
        let primary = page.localized.first();
        let primary_title = primary.and_then(|e| e.title.as_deref()).unwrap_or(req.fallback_title);
        observer.status(&format!("uploading initial content ({})...", Visibility::label(initial_visibility as i32)));
        let outcome = client.update_item(
            app_id,
            new_id,
            &ItemUpdate {
                language: primary.map(|e| e.language.as_str()),
                title: Some(primary_title),
                description: primary.and_then(|e| e.description.as_deref()),
                visibility: Some(initial_visibility),
                tags: page.tags.as_deref(),
                content_dir: Some(req.content_dir),
                preview_file: page.cover.as_deref().or(req.cover),
                preview_ops: &preview_ops,
                change_note: req.change_note,
            },
            &mut |p| observer.progress(p),
        )?;
        if outcome.needs_legal_agreement {
            needs_legal = true;
            warn_legal_agreement(observer);
        }
        if page.localized.len() > 1 && sync_secondary_languages(client, app_id, new_id, &page.localized[1..], observer)? {
            needs_legal = true;
        }
        if let Some(ref desired) = page.required_items {
            sync_dependencies(client, new_id, &[], desired, observer)?;
        }
    } else {
        observer.status(&format!("uploading initial content ({})...", Visibility::label(initial_visibility as i32)));
        let outcome = client.update_item(
            app_id,
            new_id,
            &ItemUpdate {
                language: None,
                title: Some(req.fallback_title),
                description: None,
                visibility: Some(initial_visibility),
                tags: None,
                content_dir: Some(req.content_dir),
                preview_file: req.cover,
                preview_ops: &[],
                change_note: req.change_note,
            },
            &mut |p| observer.progress(p),
        )?;
        if outcome.needs_legal_agreement {
            needs_legal = true;
            warn_legal_agreement(observer);
        }
    }

    Ok(CreateReport { published_file_id: new_id, visibility: initial_visibility, needs_legal_agreement: needs_legal })
}

/// Queries an existing Workshop item, checks ownership against the signed-in
/// account, uploads `req.content_dir` (and optional localized page, previews,
/// and required items), and returns an [`UploadReport`].
pub fn upload_existing<C: UgcClient, O: PublishObserver>(client: &C, app_id: u32, req: &UploadRequest<'_>, observer: &mut O) -> Result<UploadReport> {
    let id = req.published_file_id;
    let existing = client.query_item(id, Some("english"))?;
    let owner_matches = report_owner_check(client.steam_id(), &existing, observer);

    let mut needs_legal = false;
    if let Some(page) = req.page {
        let preview_ops = page.slides.as_deref().map(|s| plan_preview_ops(&existing.additional_previews, s)).unwrap_or_default();
        let primary = page.localized.first();
        observer.status(&format!("uploading {} to Workshop item {id} (with page sync)...", req.content_dir.display()));
        let outcome = client.update_item(
            app_id,
            id,
            &ItemUpdate {
                language: primary.map(|e| e.language.as_str()),
                title: primary.and_then(|e| e.title.as_deref()),
                description: primary.and_then(|e| e.description.as_deref()),
                visibility: req.visibility,
                tags: page.tags.as_deref(),
                content_dir: Some(req.content_dir),
                preview_file: page.cover.as_deref().or(req.cover),
                preview_ops: &preview_ops,
                change_note: req.change_note,
            },
            &mut |p| observer.progress(p),
        )?;
        if outcome.needs_legal_agreement {
            needs_legal = true;
            warn_legal_agreement(observer);
        }
        if page.localized.len() > 1 && sync_secondary_languages(client, app_id, id, &page.localized[1..], observer)? {
            needs_legal = true;
        }
        if let Some(ref desired) = page.required_items {
            sync_dependencies(client, id, &existing.required_items, desired, observer)?;
        }
    } else {
        observer.status(&format!("uploading {} to Workshop item {id}...", req.content_dir.display()));
        let outcome = client.update_item(
            app_id,
            id,
            &ItemUpdate {
                language: None,
                title: None,
                description: None,
                visibility: req.visibility,
                tags: None,
                content_dir: Some(req.content_dir),
                preview_file: req.cover,
                preview_ops: &[],
                change_note: req.change_note,
            },
            &mut |p| observer.progress(p),
        )?;
        if outcome.needs_legal_agreement {
            needs_legal = true;
            warn_legal_agreement(observer);
        }
    }

    Ok(UploadReport { published_file_id: id, owner_matches, needs_legal_agreement: needs_legal })
}

/// Syncs only Workshop page fields (localized titles/descriptions, cover,
/// showcase slides, tags, visibility, and required items) without uploading mod
/// content.
pub fn sync_page<C: UgcClient, O: PublishObserver>(client: &C, app_id: u32, req: &SyncPageRequest<'_>, observer: &mut O) -> Result<SyncPageReport> {
    let page = req.page;
    let has_item_update = page.has_item_update(req.visibility);
    if !has_item_update && page.required_items.is_none() {
        return Err("nothing to sync: no localized text, cover, slides, tags, visibility, or required items specified".into());
    }

    let id = req.published_file_id;
    let existing = client.query_item(id, Some("english"))?;
    let owner_matches = report_owner_check(client.steam_id(), &existing, observer);

    let mut needs_legal = false;
    let mut preview_ops_count = 0;
    if has_item_update {
        let preview_ops = page.slides.as_deref().map(|s| plan_preview_ops(&existing.additional_previews, s)).unwrap_or_default();
        preview_ops_count = preview_ops.len();
        let primary = page.localized.first();
        observer.status(&format!("syncing page for Workshop item {id} ({} language(s), {} preview op(s))...", page.localized.len(), preview_ops.len()));
        let outcome = client.update_item(
            app_id,
            id,
            &ItemUpdate {
                language: primary.map(|e| e.language.as_str()),
                title: primary.and_then(|e| e.title.as_deref()),
                description: primary.and_then(|e| e.description.as_deref()),
                visibility: req.visibility,
                tags: page.tags.as_deref(),
                content_dir: None,
                preview_file: page.cover.as_deref(),
                preview_ops: &preview_ops,
                change_note: None,
            },
            &mut |p| observer.progress(p),
        )?;
        if outcome.needs_legal_agreement {
            needs_legal = true;
            warn_legal_agreement(observer);
        }
        if page.localized.len() > 1 && sync_secondary_languages(client, app_id, id, &page.localized[1..], observer)? {
            needs_legal = true;
        }
    }

    let (added_dependencies, removed_dependencies) = match page.required_items {
        Some(ref desired) => sync_dependencies(client, id, &existing.required_items, desired, observer)?,
        None => (Vec::new(), Vec::new()),
    };

    Ok(SyncPageReport { published_file_id: id, owner_matches, needs_legal_agreement: needs_legal, preview_ops_count, added_dependencies, removed_dependencies })
}

/// Read-only inspection of a live Workshop item and optional additional
/// localized titles.
pub fn inspect_item<C: UgcClient>(client: &C, published_file_id: u64, extra_languages: &[String]) -> Result<ItemStatus> {
    let current_user = client.steam_id();
    let details = client.query_item(published_file_id, Some("english"))?;

    let mut seen = BTreeSet::new();
    let mut ordered_extra = Vec::new();
    for lang in extra_languages {
        if lang != "english" && seen.insert(lang.as_str()) {
            ordered_extra.push(lang.as_str());
        }
    }
    let has_extra_languages = !ordered_extra.is_empty();
    let mut localized_titles = Vec::with_capacity(ordered_extra.len());
    for lang in ordered_extra {
        if let Ok(loc) = client.query_item(published_file_id, Some(lang)) {
            localized_titles.push((lang.to_string(), loc.title));
        }
    }

    Ok(ItemStatus { current_user, details, has_extra_languages, localized_titles })
}

fn sync_secondary_languages<C: UgcClient, O: PublishObserver>(client: &C, app_id: u32, id: u64, rest: &[LocalizedText], observer: &mut O) -> Result<bool> {
    let mut needs_legal = false;
    for entry in rest {
        observer.status(&format!("syncing {} text...", entry.language));
        let outcome = client.update_item(
            app_id,
            id,
            &ItemUpdate {
                language: Some(&entry.language),
                title: entry.title.as_deref(),
                description: entry.description.as_deref(),
                visibility: None,
                tags: None,
                content_dir: None,
                preview_file: None,
                preview_ops: &[],
                change_note: None,
            },
            &mut |_| {},
        )?;
        if outcome.needs_legal_agreement {
            needs_legal = true;
            warn_legal_agreement(observer);
        }
    }
    Ok(needs_legal)
}

fn sync_dependencies<C: UgcClient, O: PublishObserver>(
    client: &C,
    parent_id: u64,
    existing: &[u64],
    desired: &[u64],
    observer: &mut O,
) -> Result<(Vec<u64>, Vec<u64>)> {
    let (to_add, to_remove) = plan_dependency_ops(existing, desired);
    for child in &to_add {
        observer.status(&format!("adding required Workshop item {child}..."));
        client.add_dependency(parent_id, *child)?;
    }
    for child in &to_remove {
        observer.status(&format!("removing required Workshop item {child}..."));
        client.remove_dependency(parent_id, *child)?;
    }
    if to_add.is_empty() && to_remove.is_empty() {
        observer.status(&format!("required Workshop items already match ({} item(s))", desired.len()));
    }
    Ok((to_add, to_remove))
}

fn report_owner_check<O: PublishObserver>(current_user: u64, details: &ItemDetails, observer: &mut O) -> bool {
    if details.owner_steam_id == current_user {
        observer.status(&format!("verified item {} (owner {current_user}, {})", details.published_file_id, Visibility::label(details.visibility_raw)));
        true
    } else {
        observer.warning(&format!(
            "warning: item {} is owned by SteamID {}, while desktop Steam is signed in as {} (uploads require owner or contributor access)",
            details.published_file_id, details.owner_steam_id, current_user
        ));
        false
    }
}

fn warn_legal_agreement<O: PublishObserver>(observer: &mut O) {
    observer.warning(&format!("note: Steam requires accepting the Workshop Legal Agreement: {LEGAL_AGREEMENT_URL}"));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AdditionalPreview, PreviewKind, PreviewOp, UpdateStage};
    use std::cell::RefCell;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RecordedUpdate {
        app_id: u32,
        published_file_id: u64,
        language: Option<String>,
        title: Option<String>,
        description: Option<String>,
        visibility: Option<Visibility>,
        tags: Option<Vec<String>>,
        content_dir: Option<PathBuf>,
        preview_file: Option<PathBuf>,
        preview_ops: Vec<PreviewOp>,
        change_note: Option<String>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Call {
        Create { app_id: u32 },
        Query { id: u64, language: Option<String> },
        Update(RecordedUpdate),
        AddDep { parent: u64, child: u64 },
        RemoveDep { parent: u64, child: u64 },
    }

    struct ScriptedQuery {
        id: u64,
        language: Option<String>,
        result: Result<ItemDetails>,
    }

    struct MockUgc {
        steam_id: u64,
        create_result: Result<CreateOutcome>,
        queries: Vec<ScriptedQuery>,
        update_outcomes: RefCell<Vec<Result<SubmitOutcome>>>,
        progress_ticks: Vec<UpdateProgress>,
        calls: RefCell<Vec<Call>>,
    }

    impl MockUgc {
        fn new(steam_id: u64) -> Self {
            Self {
                steam_id,
                create_result: Ok(CreateOutcome { published_file_id: 9001, needs_legal_agreement: false }),
                queries: Vec::new(),
                update_outcomes: RefCell::new(Vec::new()),
                progress_ticks: Vec::new(),
                calls: RefCell::new(Vec::new()),
            }
        }

        fn with_query(mut self, id: u64, language: Option<&str>, result: Result<ItemDetails>) -> Self {
            self.queries.push(ScriptedQuery { id, language: language.map(str::to_string), result });
            self
        }

        fn with_updates(self, outcomes: Vec<Result<SubmitOutcome>>) -> Self {
            *self.update_outcomes.borrow_mut() = outcomes;
            self
        }

        fn calls(&self) -> Vec<Call> {
            self.calls.borrow().clone()
        }
    }

    impl UgcClient for MockUgc {
        fn steam_id(&self) -> u64 {
            self.steam_id
        }

        fn query_item(&self, published_file_id: u64, language: Option<&str>) -> Result<ItemDetails> {
            let lang = language.map(str::to_string);
            self.calls.borrow_mut().push(Call::Query { id: published_file_id, language: lang.clone() });
            self.queries
                .iter()
                .find(|q| q.id == published_file_id && q.language == lang)
                .map(|q| q.result.clone())
                .unwrap_or_else(|| Err(format!("unexpected query ({published_file_id}, {language:?})")))
        }

        fn create_item(&self, app_id: u32) -> Result<CreateOutcome> {
            self.calls.borrow_mut().push(Call::Create { app_id });
            self.create_result.clone()
        }

        fn add_dependency(&self, parent_id: u64, child_id: u64) -> Result<()> {
            self.calls.borrow_mut().push(Call::AddDep { parent: parent_id, child: child_id });
            Ok(())
        }

        fn remove_dependency(&self, parent_id: u64, child_id: u64) -> Result<()> {
            self.calls.borrow_mut().push(Call::RemoveDep { parent: parent_id, child: child_id });
            Ok(())
        }

        fn update_item(
            &self,
            app_id: u32,
            published_file_id: u64,
            update: &ItemUpdate<'_>,
            on_progress: &mut dyn FnMut(UpdateProgress),
        ) -> Result<SubmitOutcome> {
            self.calls.borrow_mut().push(Call::Update(RecordedUpdate {
                app_id,
                published_file_id,
                language: update.language.map(str::to_string),
                title: update.title.map(str::to_string),
                description: update.description.map(str::to_string),
                visibility: update.visibility,
                tags: update.tags.map(<[String]>::to_vec),
                content_dir: update.content_dir.map(Path::to_path_buf),
                preview_file: update.preview_file.map(Path::to_path_buf),
                preview_ops: update.preview_ops.to_vec(),
                change_note: update.change_note.map(str::to_string),
            }));
            for &tick in &self.progress_ticks {
                on_progress(tick);
            }
            let mut outcomes = self.update_outcomes.borrow_mut();
            if outcomes.is_empty() {
                Ok(SubmitOutcome { needs_legal_agreement: false })
            } else {
                outcomes.remove(0)
            }
        }
    }

    #[derive(Default)]
    struct RecordingObserver {
        statuses: Vec<String>,
        warnings: Vec<String>,
        progress: Vec<UpdateProgress>,
    }

    impl PublishObserver for RecordingObserver {
        fn status(&mut self, line: &str) {
            self.statuses.push(line.to_string());
        }

        fn warning(&mut self, line: &str) {
            self.warnings.push(line.to_string());
        }

        fn progress(&mut self, progress: UpdateProgress) {
            self.progress.push(progress);
        }
    }

    fn sample_details(id: u64, owner: u64) -> ItemDetails {
        ItemDetails {
            published_file_id: id,
            title: "Harmony".into(),
            description: "Desc".into(),
            owner_steam_id: owner,
            visibility_raw: Visibility::Public as i32,
            time_created: 1_700_000_000,
            time_updated: 1_796_040_000,
            tags: vec!["Utilities".into()],
            additional_previews: vec![
                AdditionalPreview { index: 0, kind: PreviewKind::Image, url_or_video_id: "u0".into(), original_file_name: "old0.png".into() },
                AdditionalPreview { index: 1, kind: PreviewKind::YouTubeVideo, url_or_video_id: "vid1".into(), original_file_name: String::new() },
                AdditionalPreview { index: 2, kind: PreviewKind::Image, url_or_video_id: "u2".into(), original_file_name: "old2.png".into() },
            ],
            required_items: vec![100, 200],
        }
    }

    #[test]
    fn create_persists_new_id_before_upload_even_when_upload_fails() {
        let mock = MockUgc::new(777).with_updates(vec![Err("network lost".into())]);
        let mut obs = RecordingObserver::default();
        let mut persisted = None;

        let err = create_and_upload(
            &mock,
            236_850,
            &CreateRequest {
                content_dir: Path::new("dist"),
                cover: Some(Path::new("thumb.png")),
                fallback_title: "Harmony",
                visibility: None,
                change_note: Some("Created."),
                page: None,
            },
            |id| {
                persisted = Some(id);
                Ok(())
            },
            &mut obs,
        )
        .unwrap_err();

        assert!(err.contains("network lost"));
        assert_eq!(persisted, Some(9001));
        assert_eq!(mock.calls().len(), 2);
        assert_eq!(mock.calls()[0], Call::Create { app_id: 236_850 });
    }

    #[test]
    fn create_with_page_submits_primary_then_secondary_languages_and_dependencies() {
        let mut mock =
            MockUgc::new(777).with_updates(vec![Ok(SubmitOutcome { needs_legal_agreement: false }), Ok(SubmitOutcome { needs_legal_agreement: true })]);
        mock.progress_ticks.push(UpdateProgress { stage: UpdateStage::UploadingContent, processed: 50, total: 100 });
        let page = PageSpec {
            cover: Some(PathBuf::from("cover.png")),
            slides: Some(vec![PathBuf::from("s1.png"), PathBuf::from("s2.png")]),
            tags: Some(vec!["Gameplay".into()]),
            required_items: Some(vec![555, 666]),
            localized: vec![
                LocalizedText { language: "english".into(), title: Some("Mod EN".into()), description: Some("Desc EN".into()) },
                LocalizedText { language: "schinese".into(), title: Some("模组".into()), description: Some("描述".into()) },
            ],
        };
        let mut obs = RecordingObserver::default();

        let report = create_and_upload(
            &mock,
            236_850,
            &CreateRequest {
                content_dir: Path::new("dist"),
                cover: None,
                fallback_title: "Fallback",
                visibility: Some(Visibility::Unlisted),
                change_note: Some("Init"),
                page: Some(&page),
            },
            |_| Ok(()),
            &mut obs,
        )
        .unwrap();

        assert_eq!(report, CreateReport { published_file_id: 9001, visibility: Visibility::Unlisted, needs_legal_agreement: true });
        assert_eq!(obs.progress.len(), 1);
        assert!(obs.warnings.iter().any(|w| w.contains(LEGAL_AGREEMENT_URL)));

        let calls = mock.calls();
        assert_eq!(calls.len(), 5);
        assert_eq!(calls[0], Call::Create { app_id: 236_850 });
        assert_eq!(
            calls[1],
            Call::Update(RecordedUpdate {
                app_id: 236_850,
                published_file_id: 9001,
                language: Some("english".into()),
                title: Some("Mod EN".into()),
                description: Some("Desc EN".into()),
                visibility: Some(Visibility::Unlisted),
                tags: Some(vec!["Gameplay".into()]),
                content_dir: Some(PathBuf::from("dist")),
                preview_file: Some(PathBuf::from("cover.png")),
                preview_ops: vec![PreviewOp::Add { path: PathBuf::from("s1.png") }, PreviewOp::Add { path: PathBuf::from("s2.png") }],
                change_note: Some("Init".into()),
            })
        );
        assert_eq!(
            calls[2],
            Call::Update(RecordedUpdate {
                app_id: 236_850,
                published_file_id: 9001,
                language: Some("schinese".into()),
                title: Some("模组".into()),
                description: Some("描述".into()),
                visibility: None,
                tags: None,
                content_dir: None,
                preview_file: None,
                preview_ops: vec![],
                change_note: None,
            })
        );
        assert_eq!(calls[3], Call::AddDep { parent: 9001, child: 555 });
        assert_eq!(calls[4], Call::AddDep { parent: 9001, child: 666 });
    }

    #[test]
    fn upload_existing_warns_on_owner_mismatch_and_diffs_previews_and_dependencies() {
        let mock = MockUgc::new(999).with_query(42, Some("english"), Ok(sample_details(42, 111)));
        let page = PageSpec {
            cover: None,
            slides: Some(vec![PathBuf::from("new.png")]),
            tags: Some(vec!["Fixes".into()]),
            required_items: Some(vec![200, 300]),
            localized: vec![LocalizedText { language: "english".into(), title: Some("Title".into()), description: None }],
        };
        let mut obs = RecordingObserver::default();

        let report = upload_existing(
            &mock,
            236_850,
            &UploadRequest {
                published_file_id: 42,
                content_dir: Path::new("packed"),
                cover: Some(Path::new("packed/thumbnail.png")),
                visibility: None,
                change_note: Some("v1.2"),
                page: Some(&page),
            },
            &mut obs,
        )
        .unwrap();

        assert!(!report.owner_matches);
        assert!(obs.warnings.iter().any(|w| w.contains("owned by SteamID 111")));
        let calls = mock.calls();
        assert_eq!(calls[0], Call::Query { id: 42, language: Some("english".into()) });
        assert_eq!(
            calls[1],
            Call::Update(RecordedUpdate {
                app_id: 236_850,
                published_file_id: 42,
                language: Some("english".into()),
                title: Some("Title".into()),
                description: None,
                visibility: None,
                tags: Some(vec!["Fixes".into()]),
                content_dir: Some(PathBuf::from("packed")),
                preview_file: Some(PathBuf::from("packed/thumbnail.png")),
                preview_ops: vec![PreviewOp::Remove { index: 2 }, PreviewOp::Remove { index: 0 }, PreviewOp::Add { path: PathBuf::from("new.png") }],
                change_note: Some("v1.2".into()),
            })
        );
        assert_eq!(calls[2], Call::AddDep { parent: 42, child: 300 });
        assert_eq!(calls[3], Call::RemoveDep { parent: 42, child: 100 });
    }

    #[test]
    fn sync_page_supports_dependency_only_and_rejects_empty_sync() {
        let mock = MockUgc::new(111).with_query(42, Some("english"), Ok(sample_details(42, 111)));
        let mut obs = RecordingObserver::default();

        let err = sync_page(&mock, 236_850, &SyncPageRequest { published_file_id: 42, visibility: None, page: &PageSpec::default() }, &mut obs).unwrap_err();
        assert!(err.contains("nothing to sync"));
        assert!(mock.calls().is_empty());

        let dep_only = PageSpec { required_items: Some(vec![200, 400]), ..Default::default() };
        let report = sync_page(&mock, 236_850, &SyncPageRequest { published_file_id: 42, visibility: None, page: &dep_only }, &mut obs).unwrap();
        assert!(report.owner_matches);
        assert_eq!(report.preview_ops_count, 0);
        assert_eq!(report.added_dependencies, vec![400]);
        assert_eq!(report.removed_dependencies, vec![100]);
        assert_eq!(
            mock.calls(),
            vec![Call::Query { id: 42, language: Some("english".into()) }, Call::AddDep { parent: 42, child: 400 }, Call::RemoveDep { parent: 42, child: 100 }]
        );
    }

    #[test]
    fn inspect_item_formats_single_and_multilanguage_status_tolerating_missing_locales() {
        let mut zh = sample_details(42, 111);
        zh.title = "和鸣".into();
        let mock = MockUgc::new(111).with_query(42, Some("english"), Ok(sample_details(42, 111))).with_query(42, Some("schinese"), Ok(zh)).with_query(
            42,
            Some("japanese"),
            Err("not found".into()),
        );

        let single = inspect_item(&mock, 42, &[]).unwrap().format(None);
        assert!(single.contains("title (en):  Harmony\n"));
        assert!(single.contains("owner:       111 (matches signed-in account)\n"));

        let multi = inspect_item(&mock, 42, &["english".into(), "schinese".into(), "japanese".into(), "schinese".into()]).unwrap().format(Some("beta"));
        assert!(multi.contains("channel:     beta\n"));
        assert!(multi.contains("titles:\n  english:   Harmony\n  schinese   和鸣\n"));
        assert!(multi.contains("required:    100, 200\n"));
        assert!(multi.contains("  [0] image: old0.png\n"));
        assert!(multi.contains("  [1] youtube: vid1\n"));
    }
}
