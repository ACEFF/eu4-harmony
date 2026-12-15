//! `eu4-harmony workshop`: create, upload, sync localized pages / previews /
//! tags / required items, and inspect any EU4 Steam Workshop mod through the
//! game folder's `steam_api64.dll` and the running desktop Steam client.
use crate::{game_dir, Args, Result};
use eu4_harmony_folders::APP_ID;
use eu4_harmony_manifest::Descriptor;
use eu4_harmony_steam_ugc::{
    create_and_upload, inspect_item, normalize_description, parse_descriptor_tags, sync_page, upload_existing, workshop_item_url, ConsoleObserver,
    CreateRequest, LocalizedText, PageSpec, SteamUgc, SyncPageRequest, UploadRequest, Visibility, STEAM_TITLE_MAX_BYTES,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

const USAGE: &str = "\
eu4-harmony workshop: create, upload, sync pages and inspect EU4 Steam Workshop items

usage:
  eu4-harmony workshop upload [<dir>] [--id <id> | --create] [--config <file>] [--channel <name>] [--note <text>] [--preview <file>] [--visibility public|friends|private|unlisted] [--sync-page] [--game-dir <dir>]
      Uploads a clean EU4 mod folder (containing descriptor.mod) through EU4's
      steam_api64.dll and the signed-in desktop Steam client, without displacing
      its session. Refuses folders with .git/, .eu4-harmony/, eu4-harmony/tests/
      or a descriptor.mod with local path=/archive= (run eu4-harmony package
      first). --create creates a new item (private unless --visibility is given)
      and writes the new id back to --config or descriptor.mod immediately.
      Pass --sync-page to also sync localized titles, descriptions, slides,
      tags and required items declared in --config.
  eu4-harmony workshop sync-page [<dir>] [--id <id>] [--config <file>] [--channel <name>] [--preview <file>] [--visibility public|friends|private|unlisted] [--game-dir <dir>]
      Syncs only the fields explicitly declared in --config (localized titles,
      BBCode descriptions, cover, showcase slides, tags, required items) without
      uploading mod files. Unspecified fields and visibility are left untouched.
  eu4-harmony workshop status [<dir>] [--id <id>] [--config <file>] [--channel <name>] [--game-dir <dir>]
      Read-only query of the signed-in Steam account and live Workshop item
      metadata (owner, titles, visibility, tags, required items, timestamps and
      additional previews).

With no --config, the item id is taken from --id or descriptor.mod's
remote_file_id, and tags/cover/initial title fall back to descriptor.mod.
";

/// Dispatches `eu4-harmony workshop <subcommand> ...`.
pub fn run(raw: &[String]) -> Result<()> {
    let rest = raw.get(1..).unwrap_or_default();
    match raw.first().map(String::as_str) {
        Some("upload") => {
            let args = Args::parse(rest, &["create", "sync-page"], &["id", "config", "channel", "note", "preview", "visibility", "game-dir"])?;
            cmd_upload(&args)
        }
        Some("sync-page") => {
            let args = Args::parse(rest, &[], &["id", "config", "channel", "preview", "visibility", "game-dir"])?;
            cmd_sync_page(&args)
        }
        Some("status") => {
            let args = Args::parse(rest, &[], &["id", "config", "channel", "game-dir"])?;
            cmd_status(&args)
        }
        Some("help" | "-h" | "--help") | None => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown workshop subcommand {other:?}\n\n{USAGE}")),
    }
}

/// Resolved configuration from an optional `workshop.toml` (and optional channel).
#[derive(Clone, Debug, Default)]
struct ResolvedConfig {
    config_path: Option<PathBuf>,
    channel: Option<String>,
    published_file_id: Option<u64>,
    content: Option<PathBuf>,
    cover: Option<PathBuf>,
    title_suffix: Option<String>,
    tags: Option<Vec<String>>,
    required_items: Option<Vec<u64>>,
    slides: Option<Vec<PathBuf>>,
    titles: BTreeMap<String, String>,
    descriptions: BTreeMap<String, PathBuf>,
}

/// Descriptor fields read from `<content_dir>/descriptor.mod`.
#[derive(Clone, Debug, Default)]
struct DescriptorMeta {
    name: Option<String>,
    picture: Option<String>,
    remote_file_id: Option<u64>,
    tags: Vec<String>,
}

fn app_id() -> Result<u32> {
    APP_ID.parse().map_err(|_| format!("invalid APP_ID {APP_ID:?}"))
}

fn cmd_upload(args: &Args) -> Result<()> {
    let creating = args.flag("create");
    let sync_page_flag = args.flag("sync-page");
    let explicit_id = parse_opt_id(args.value("id"))?;
    if creating && explicit_id.is_some() {
        return Err("--create and --id cannot be used together".into());
    }
    let visibility = args.value("visibility").map(Visibility::parse).transpose()?;
    let config = load_config_from_args(args)?;
    let content_dir = resolve_content_dir(args, &config, true)?.ok_or("no mod folder given")?;
    let descriptor = validate_upload_dir(&content_dir)?;

    let existing_id = explicit_id.or(config.published_file_id.filter(|&id| id != 0)).or(descriptor.remote_file_id.filter(|&id| id != 0));
    if creating {
        if let Some(id) = existing_id {
            return Err(format!("Workshop item {id} is already configured; upload without --create"));
        }
    } else if existing_id.is_none() {
        return Err(
            "no Workshop item id found: pass --id <id>, set published_file_id in --config, set remote_file_id in descriptor.mod, or pass --create".into()
        );
    }

    let change_note = args.value("note").map(str::to_string).or_else(|| creating.then(|| "Created.".to_string()));
    let cover = resolve_upload_cover(args.value("preview"), &config, &content_dir, &descriptor)?;
    let page = if sync_page_flag { Some(build_page_spec(&config, cover.as_deref(), Some(&descriptor))?) } else { None };

    let game_dir = game_dir(args)?;
    let app = app_id()?;
    let steam = SteamUgc::connect(&game_dir, app)?;
    println!("connected to Steam client as SteamID {}", steam.steam_id());
    let mut observer = ConsoleObserver::new();

    if creating {
        let report = create_and_upload(
            &steam,
            app,
            &CreateRequest {
                content_dir: &content_dir,
                cover: cover.as_deref(),
                fallback_title: descriptor.name.as_deref().unwrap_or("EU4 Mod"),
                visibility,
                change_note: change_note.as_deref(),
                page: page.as_ref(),
            },
            |new_id| persist_created_id(&config, &content_dir, new_id),
            &mut observer,
        )?;
        println!(
            "created Workshop item {} ({}): {}",
            report.published_file_id,
            Visibility::label(report.visibility as i32),
            workshop_item_url(report.published_file_id)
        );
        return Ok(());
    }

    let id = existing_id.expect("checked above");
    upload_existing(
        &steam,
        app,
        &UploadRequest {
            published_file_id: id,
            content_dir: &content_dir,
            cover: cover.as_deref(),
            visibility,
            change_note: change_note.as_deref(),
            page: page.as_ref(),
        },
        &mut observer,
    )?;
    println!("uploaded Workshop item {id}: {}", workshop_item_url(id));
    Ok(())
}

fn cmd_sync_page(args: &Args) -> Result<()> {
    let explicit_id = parse_opt_id(args.value("id"))?;
    let visibility = args.value("visibility").map(Visibility::parse).transpose()?;
    let config = load_config_from_args(args)?;
    let content_dir = resolve_content_dir(args, &config, false)?;
    let descriptor = content_dir.as_deref().and_then(|dir| read_descriptor_if_present(dir).transpose()).transpose()?;

    let id = explicit_id
        .or(config.published_file_id.filter(|&id| id != 0))
        .or(descriptor.as_ref().and_then(|d| d.remote_file_id).filter(|&id| id != 0))
        .ok_or("no Workshop item id found: pass --id <id>, set published_file_id in --config, or pass a mod folder with remote_file_id")?;

    let cover = resolve_sync_cover(args.value("preview"), &config)?;
    let page = build_page_spec(&config, cover.as_deref(), descriptor.as_ref())?;
    if page.is_empty(visibility) {
        return Err(
            "nothing to sync: pass --config <workshop.toml>, --preview <file>, --visibility <level>, or a mod folder with tags in descriptor.mod".into()
        );
    }

    let game_dir = game_dir(args)?;
    let app = app_id()?;
    let steam = SteamUgc::connect(&game_dir, app)?;
    println!("connected to Steam client as SteamID {}", steam.steam_id());
    let mut observer = ConsoleObserver::new();
    sync_page(&steam, app, &SyncPageRequest { published_file_id: id, visibility, page: &page }, &mut observer)?;

    println!("synced Workshop page for item {id}: {}", workshop_item_url(id));
    Ok(())
}

fn cmd_status(args: &Args) -> Result<()> {
    let explicit_id = parse_opt_id(args.value("id"))?;
    let config = load_config_from_args(args)?;
    let content_dir = resolve_content_dir(args, &config, false)?;
    let descriptor = content_dir.as_deref().and_then(|dir| read_descriptor_if_present(dir).transpose()).transpose()?;

    let id = explicit_id
        .or(config.published_file_id.filter(|&id| id != 0))
        .or(descriptor.as_ref().and_then(|d| d.remote_file_id).filter(|&id| id != 0))
        .ok_or("no Workshop item id found: pass --id <id>, set published_file_id in --config, or pass a mod folder with remote_file_id")?;

    let game_dir = game_dir(args)?;
    let app = app_id()?;
    let steam = SteamUgc::connect(&game_dir, app)?;
    let extra_langs: Vec<String> = config.titles.keys().chain(config.descriptions.keys()).cloned().collect();
    let status = inspect_item(&steam, id, &extra_langs)?;
    print!("{}", status.format(config.channel.as_deref()));
    Ok(())
}

fn parse_opt_id(raw: Option<&str>) -> Result<Option<u64>> {
    match raw {
        Some(v) => {
            let id: u64 = v.trim().parse().map_err(|_| format!("--id expects a numeric Workshop item id; got {v:?}"))?;
            if id == 0 {
                return Err("--id must be non-zero (use --create for a new item)".into());
            }
            Ok(Some(id))
        }
        None => Ok(None),
    }
}

fn load_config_from_args(args: &Args) -> Result<ResolvedConfig> {
    let channel = args.value("channel");
    let Some(path_str) = args.value("config") else {
        if channel.is_some() {
            return Err("--channel requires --config <workshop.toml>".into());
        }
        return Ok(ResolvedConfig::default());
    };
    let path = PathBuf::from(path_str);
    let text = fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let base_dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    parse_workshop_toml(&text, base_dir, Some(path.clone()), channel)
}

const KNOWN_CONFIG_KEYS: &[&str] =
    &["published_file_id", "content", "cover", "title_suffix", "tags", "required_items", "slides", "titles", "descriptions", "channels"];
const KNOWN_CHANNEL_KEYS: &[&str] = &["published_file_id", "content", "cover", "title_suffix", "tags", "required_items", "slides", "titles", "descriptions"];

fn parse_workshop_toml(text: &str, base_dir: &Path, config_path: Option<PathBuf>, channel: Option<&str>) -> Result<ResolvedConfig> {
    let root: toml::Value = toml::from_str(text).map_err(|e| format!("cannot parse workshop config: {e}"))?;
    let table = root.as_table().ok_or("workshop config root must be a TOML table")?;
    for key in table.keys() {
        if !KNOWN_CONFIG_KEYS.contains(&key.as_str()) {
            return Err(format!("unknown key `{key}` in workshop config"));
        }
    }

    let mut resolved = ResolvedConfig { config_path, channel: channel.map(str::to_string), ..Default::default() };
    apply_config_table(table, base_dir, &mut resolved)?;

    let channels = table.get("channels").map(|v| v.as_table().ok_or("`channels` must be a TOML table")).transpose()?;
    if let Some(ch_name) = channel {
        let Some(channels) = channels else {
            return Err(format!("--channel {ch_name:?} requested, but config has no `[channels]` table"));
        };
        let ch_table = channels.get(ch_name).and_then(toml::Value::as_table).ok_or_else(|| {
            let available: Vec<&str> = channels.keys().map(String::as_str).collect();
            format!("unknown channel {ch_name:?} (available: {})", available.join(", "))
        })?;
        for key in ch_table.keys() {
            if !KNOWN_CHANNEL_KEYS.contains(&key.as_str()) {
                return Err(format!("unknown key `{key}` in `[channels.{ch_name}]`"));
            }
        }
        apply_config_table(ch_table, base_dir, &mut resolved)?;
    } else if let Some(channels) = channels {
        if resolved.published_file_id.is_none() && !channels.is_empty() {
            let available: Vec<&str> = channels.keys().map(String::as_str).collect();
            return Err(format!("config defines channels ({}) with no top-level published_file_id; pass --channel <name>", available.join(", ")));
        }
    }

    Ok(resolved)
}

fn apply_config_table(table: &toml::map::Map<String, toml::Value>, base_dir: &Path, out: &mut ResolvedConfig) -> Result<()> {
    if let Some(v) = table.get("published_file_id") {
        let n = v.as_integer().ok_or("`published_file_id` must be a non-negative integer")?;
        let id = u64::try_from(n).map_err(|_| "`published_file_id` must be a non-negative integer")?;
        out.published_file_id = Some(id);
    }
    if let Some(v) = table.get("content") {
        let s = v.as_str().ok_or("`content` must be a path string")?;
        out.content = Some(resolve_rel(base_dir, s));
    }
    if let Some(v) = table.get("cover") {
        let s = v.as_str().ok_or("`cover` must be a path string")?;
        out.cover = Some(resolve_rel(base_dir, s));
    }
    if let Some(v) = table.get("title_suffix") {
        let s = v.as_str().ok_or("`title_suffix` must be a string")?;
        out.title_suffix = Some(s.to_string());
    }
    if let Some(v) = table.get("tags") {
        let arr = v.as_array().ok_or("`tags` must be an array of strings")?;
        let mut tags = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or("every entry in `tags` must be a non-empty string")?;
            tags.push(s.to_string());
        }
        out.tags = Some(tags);
    }
    if let Some(v) = table.get("required_items") {
        let arr = v.as_array().ok_or("`required_items` must be an array of Workshop item ids")?;
        let mut ids = Vec::with_capacity(arr.len());
        for item in arr {
            let id = match item {
                toml::Value::Integer(n) => u64::try_from(*n).ok(),
                toml::Value::String(s) => s.trim().parse::<u64>().ok(),
                _ => None,
            }
            .filter(|&id| id != 0)
            .ok_or("every entry in `required_items` must be a positive Workshop item id")?;
            ids.push(id);
        }
        out.required_items = Some(ids);
    }
    if let Some(v) = table.get("slides") {
        let arr = v.as_array().ok_or("`slides` must be an array of image paths")?;
        let mut slides = Vec::with_capacity(arr.len());
        for item in arr {
            let s = item.as_str().filter(|s| !s.trim().is_empty()).ok_or("every entry in `slides` must be a non-empty path string")?;
            slides.push(resolve_rel(base_dir, s));
        }
        out.slides = Some(slides);
    }
    if let Some(v) = table.get("titles") {
        let map = v.as_table().ok_or("`titles` must be a table mapping Steam language names to strings")?;
        for (lang, val) in map {
            let s = val.as_str().map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| format!("`titles.{lang}` must be a non-empty string"))?;
            out.titles.insert(lang.clone(), s.to_string());
        }
    }
    if let Some(v) = table.get("descriptions") {
        let map = v.as_table().ok_or("`descriptions` must be a table mapping Steam language names to file paths")?;
        for (lang, val) in map {
            let s = val.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| format!("`descriptions.{lang}` must be a non-empty path string"))?;
            out.descriptions.insert(lang.clone(), resolve_rel(base_dir, s));
        }
    }
    Ok(())
}

fn resolve_rel(base_dir: &Path, value: &str) -> PathBuf {
    let p = Path::new(value);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

fn resolve_content_dir(args: &Args, config: &ResolvedConfig, required: bool) -> Result<Option<PathBuf>> {
    if args.positional.len() > 1 {
        return Err("expected at most one mod folder path".into());
    }
    if let Some(p) = args.positional.first() {
        return Ok(Some(PathBuf::from(p)));
    }
    if let Some(ref p) = config.content {
        return Ok(Some(p.clone()));
    }
    let cwd = std::env::current_dir().map_err(|e| format!("cannot read current directory: {e}"))?;
    if cwd.join("descriptor.mod").is_file() {
        return Ok(Some(cwd));
    }
    if required {
        Err("no mod folder given (pass <dir>, set `content` in --config, or run inside a folder with descriptor.mod)".into())
    } else {
        Ok(None)
    }
}

/// Verifies `dir` is a clean EU4 mod folder safe to upload directly to Steam
/// Workshop (no `.git/`, `.eu4-harmony/`, `eu4-harmony/tests/`, or local
/// `path=`/`archive=` in `descriptor.mod`).
fn validate_upload_dir(dir: &Path) -> Result<DescriptorMeta> {
    if !dir.is_dir() {
        return Err(format!("mod folder {} does not exist or is not a directory", dir.display()));
    }
    let descriptor_path = dir.join("descriptor.mod");
    if !descriptor_path.is_file() {
        return Err(format!("{} has no descriptor.mod", dir.display()));
    }
    for forbidden in [".git", ".eu4-harmony", "eu4-harmony/tests"] {
        if dir.join(forbidden).exists() {
            return Err(format!(
                "{} contains `{forbidden}`, which looks like an unpackaged source folder; run `eu4-harmony package` first and upload the packaged folder",
                dir.display()
            ));
        }
    }
    let raw = fs::read_to_string(&descriptor_path).map_err(|e| format!("cannot read {}: {e}", descriptor_path.display()))?;
    if Descriptor::without_location(&raw).trim() != raw.trim() {
        return Err(format!(
            "{} contains local `path=` or `archive=`; run `eu4-harmony package` first to produce a clean upload descriptor",
            descriptor_path.display()
        ));
    }
    parse_descriptor_meta(&raw)
}

fn read_descriptor_if_present(dir: &Path) -> Result<Option<DescriptorMeta>> {
    let path = dir.join("descriptor.mod");
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    parse_descriptor_meta(&raw).map(Some)
}

fn parse_descriptor_meta(text: &str) -> Result<DescriptorMeta> {
    let mut meta = DescriptorMeta { tags: parse_descriptor_tags(text)?, ..Default::default() };
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        let val = value.trim();
        let unquoted = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(val).trim();
        match key {
            "name" if !unquoted.is_empty() => meta.name = Some(unquoted.to_string()),
            "picture" if !unquoted.is_empty() => meta.picture = Some(unquoted.to_string()),
            "remote_file_id" if !unquoted.is_empty() => {
                if let Ok(id) = unquoted.parse::<u64>() {
                    meta.remote_file_id = Some(id);
                }
            }
            _ => {}
        }
    }
    Ok(meta)
}

fn resolve_upload_cover(cli_preview: Option<&str>, config: &ResolvedConfig, content_dir: &Path, descriptor: &DescriptorMeta) -> Result<Option<PathBuf>> {
    if let Some(p) = cli_preview {
        let path = PathBuf::from(p);
        return require_existing_file(path, "--preview");
    }
    if let Some(ref path) = config.cover {
        return require_existing_file(path.clone(), "cover");
    }
    if let Some(ref pic) = descriptor.picture {
        let p = content_dir.join(pic);
        if p.is_file() {
            return Ok(Some(p));
        }
    }
    let default_thumb = content_dir.join("thumbnail.png");
    if default_thumb.is_file() {
        return Ok(Some(default_thumb));
    }
    Ok(None)
}

fn resolve_sync_cover(cli_preview: Option<&str>, config: &ResolvedConfig) -> Result<Option<PathBuf>> {
    if let Some(p) = cli_preview {
        return require_existing_file(PathBuf::from(p), "--preview");
    }
    if let Some(ref path) = config.cover {
        return require_existing_file(path.clone(), "cover");
    }
    Ok(None)
}

fn require_existing_file(path: PathBuf, label: &str) -> Result<Option<PathBuf>> {
    if !path.is_file() {
        return Err(format!("{label} file {} does not exist", path.display()));
    }
    Ok(Some(path))
}

fn build_page_spec(config: &ResolvedConfig, cover: Option<&Path>, descriptor: Option<&DescriptorMeta>) -> Result<PageSpec> {
    let mut languages: Vec<String> =
        config.titles.keys().chain(config.descriptions.keys()).cloned().collect::<std::collections::BTreeSet<_>>().into_iter().collect();
    if let Some(pos) = languages.iter().position(|l| l == "english") {
        let en = languages.remove(pos);
        languages.insert(0, en);
    }

    let suffix = config.title_suffix.as_deref().unwrap_or("");
    let mut localized = Vec::with_capacity(languages.len());
    for lang in languages {
        let title = match config.titles.get(&lang) {
            Some(raw) => {
                let full = if !suffix.is_empty() && !raw.ends_with(suffix) { format!("{raw}{suffix}") } else { raw.clone() };
                if full.len() > STEAM_TITLE_MAX_BYTES {
                    return Err(format!("Workshop title for `{lang}` is {} UTF-8 bytes (limit {STEAM_TITLE_MAX_BYTES}): {full:?}", full.len()));
                }
                Some(full)
            }
            None => None,
        };
        let description = match config.descriptions.get(&lang) {
            Some(path) => {
                let raw = fs::read_to_string(path).map_err(|e| format!("cannot read description for `{lang}` at {}: {e}", path.display()))?;
                Some(normalize_description(&raw, &path.display().to_string())?)
            }
            None => None,
        };
        localized.push(LocalizedText { language: lang, title, description });
    }

    let slides = match config.slides {
        Some(ref list) => {
            for slide in list {
                if !slide.is_file() {
                    return Err(format!("showcase slide {} does not exist", slide.display()));
                }
            }
            Some(list.clone())
        }
        None => None,
    };

    let tags = match config.tags {
        Some(ref explicit) => Some(explicit.clone()),
        None => descriptor.filter(|d| !d.tags.is_empty()).map(|d| d.tags.clone()),
    };

    Ok(PageSpec { cover: cover.map(Path::to_path_buf), slides, tags, required_items: config.required_items.clone(), localized })
}

fn persist_created_id(config: &ResolvedConfig, content_dir: &Path, new_id: u64) -> Result<()> {
    if let Some(ref cfg_path) = config.config_path {
        let text = fs::read_to_string(cfg_path).map_err(|e| format!("cannot read {}: {e}", cfg_path.display()))?;
        let updated = write_id_in_toml(&text, config.channel.as_deref(), new_id);
        fs::write(cfg_path, updated).map_err(|e| format!("cannot write {}: {e}", cfg_path.display()))?;
        println!("recorded published_file_id = {new_id} in {}", cfg_path.display());
    } else {
        let desc_path = content_dir.join("descriptor.mod");
        let text = fs::read_to_string(&desc_path).map_err(|e| format!("cannot read {}: {e}", desc_path.display()))?;
        let updated = write_remote_file_id_in_descriptor(&text, new_id);
        fs::write(&desc_path, updated).map_err(|e| format!("cannot write {}: {e}", desc_path.display()))?;
        println!("recorded remote_file_id=\"{new_id}\" in {}", desc_path.display());
    }
    Ok(())
}

/// Updates `published_file_id = <id>` either at the top level (`channel == None`)
/// or inside `[channels.<name>]`, preserving comments and formatting.
fn write_id_in_toml(text: &str, channel: Option<&str>, id: u64) -> String {
    let target_header = channel.map(|c| format!("[channels.{c}]"));
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let mut current_section: Option<String> = None;
    let mut target_section_start: Option<usize> = None;
    let mut target_section_end: Option<usize> = None;

    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if target_section_start.is_some() && target_section_end.is_none() {
                target_section_end = Some(idx);
            }
            let header = trimmed.to_string();
            if target_header.as_deref() == Some(header.as_str()) {
                target_section_start = Some(idx);
            }
            current_section = Some(header);
            continue;
        }
        let in_target = current_section == target_header;
        if in_target {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim() == "published_file_id" {
                    lines[idx] = format!("published_file_id = {id}");
                    return lines.join("\n") + "\n";
                }
            }
        }
    }

    match target_header {
        None => {
            // Insert before the first [section] header if any, else append.
            let insert_at = lines.iter().position(|l| l.trim_start().starts_with('[')).unwrap_or(lines.len());
            lines.insert(insert_at, format!("published_file_id = {id}"));
        }
        Some(header) => {
            if let Some(start) = target_section_start {
                let insert_at = target_section_end.unwrap_or(lines.len()).max(start + 1);
                lines.insert(insert_at, format!("published_file_id = {id}"));
            } else {
                if !lines.is_empty() && !lines.last().is_some_and(|l| l.is_empty()) {
                    lines.push(String::new());
                }
                lines.push(header);
                lines.push(format!("published_file_id = {id}"));
            }
        }
    }
    lines.join("\n") + "\n"
}

/// Updates or appends `remote_file_id="<id>"` in `descriptor.mod`.
fn write_remote_file_id_in_descriptor(text: &str, id: u64) -> String {
    let mut found = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|line| {
            let trimmed = line.split('#').next().unwrap_or("").trim();
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim() == "remote_file_id" {
                    found = true;
                    return format!("remote_file_id=\"{id}\"");
                }
            }
            line.to_string()
        })
        .collect();
    if !found {
        out.push(format!("remote_file_id=\"{id}\""));
    }
    out.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("eu4h-cli-workshop-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_single_and_multi_channel_workshop_toml() {
        let base = Path::new("D:\\mod");
        let text = r#"
content = "dist/mod"
tags = ["Gameplay", "Utilities"]
required_items = [3837775887]

[titles]
english = "Regional Combat"
schinese = "区域作战"

[descriptions]
english = "workshop/en.bbcode"

[channels.public]
published_file_id = 0
cover = "media/thumb.png"

[channels.beta]
published_file_id = 3837793510
cover = "media/thumb-beta.png"
title_suffix = " (Beta)"
"#;
        // Missing --channel when top-level published_file_id is absent fails clearly.
        assert!(parse_workshop_toml(text, base, None, None).unwrap_err().contains("--channel"));

        let beta = parse_workshop_toml(text, base, None, Some("beta")).unwrap();
        assert_eq!(beta.published_file_id, Some(3837793510));
        assert_eq!(beta.content, Some(base.join("dist/mod")));
        assert_eq!(beta.cover, Some(base.join("media/thumb-beta.png")));
        assert_eq!(beta.title_suffix.as_deref(), Some(" (Beta)"));
        assert_eq!(beta.required_items, Some(vec![3837775887]));
        assert_eq!(beta.tags, Some(vec!["Gameplay".into(), "Utilities".into()]));
        assert_eq!(beta.titles.get("english").map(String::as_str), Some("Regional Combat"));
        assert_eq!(beta.descriptions.get("english"), Some(&base.join("workshop/en.bbcode")));

        // Unknown keys are rejected rather than silently ignored.
        assert!(parse_workshop_toml("required_item = [1]\n", base, None, None).unwrap_err().contains("unknown key"));
    }

    #[test]
    fn rejects_unpackaged_source_folders_and_accepts_clean_mod_folders() {
        let dir = temp_dir("validate");
        fs::write(dir.join("descriptor.mod"), "name=\"Test\"\nversion=\"1.0\"\nsupported_version=\"v1.37.5.0\"\ntags={\n\t\"Gameplay\"\n}\n").unwrap();
        let meta = validate_upload_dir(&dir).unwrap();
        assert_eq!(meta.name.as_deref(), Some("Test"));
        assert_eq!(meta.tags, vec!["Gameplay".to_string()]);

        // Local path= in descriptor.mod is refused.
        fs::write(dir.join("descriptor.mod"), "name=\"Test\"\npath=\"D:/dev/mod\"\n").unwrap();
        assert!(validate_upload_dir(&dir).unwrap_err().contains("path="));

        // .git directory is refused.
        fs::write(dir.join("descriptor.mod"), "name=\"Test\"\n").unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        assert!(validate_upload_dir(&dir).unwrap_err().contains(".git"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn writes_created_ids_back_to_toml_and_descriptor_without_dropping_comments() {
        let toml_text = "# header\npublished_file_id = 0\n\n[channels.beta]\n# beta id\npublished_file_id = 111\n";
        assert_eq!(write_id_in_toml(toml_text, None, 999), "# header\npublished_file_id = 999\n\n[channels.beta]\n# beta id\npublished_file_id = 111\n");
        assert_eq!(write_id_in_toml(toml_text, Some("beta"), 222), "# header\npublished_file_id = 0\n\n[channels.beta]\n# beta id\npublished_file_id = 222\n");

        let desc = "name=\"My Mod\"\nversion=\"1.0\"\n";
        assert_eq!(write_remote_file_id_in_descriptor(desc, 12345), "name=\"My Mod\"\nversion=\"1.0\"\nremote_file_id=\"12345\"\n");
        assert_eq!(write_remote_file_id_in_descriptor("name=\"My Mod\"\nremote_file_id=\"1\"\n", 99), "name=\"My Mod\"\nremote_file_id=\"99\"\n");
    }
}
