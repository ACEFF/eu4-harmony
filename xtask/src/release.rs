//! A release's source, version and change note, checked before packaging or
//! publishing. Stable versions publish from `release/X.Y.x`; tags select an
//! immutable source already merged into that release branch (or `master` for
//! retired historical lines), so branch tips may advance without changing that
//! selection.
use crate::{repo, Args, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path, process::Command};

/// Framework UI language ids required in `core/release_notes.json` for every
/// release after `1.0.1`.
const RELEASE_NOTES_LANGUAGES: [&str; 8] = ["english", "french", "german", "spanish", "simp_chinese", "trad_chinese", "japanese", "korean"];

#[derive(Deserialize)]
struct ReleaseNotesFile {
    #[serde(default)]
    releases: Vec<ReleaseNotesEntry>,
}

#[derive(Deserialize)]
struct ReleaseNotesEntry {
    version: String,
    #[serde(default)]
    languages: BTreeMap<String, LocalizedReleaseNotes>,
}

#[derive(Deserialize)]
struct LocalizedReleaseNotes {
    summary: String,
    highlights: Vec<ReleaseHighlight>,
}

#[derive(Deserialize)]
struct ReleaseHighlight {
    title: String,
    detail: String,
}

#[derive(Debug, Serialize)]
pub struct Release {
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codename: Option<String>,
    pub tag: String,
    pub commit: String,
    pub notes: String,
    pub framework_asset: String,
    pub cli_asset: String,
}

pub fn artifact_names(version: &str) -> (String, String) {
    (format!("eu4-harmony-{version}-windows-x64.zip"), format!("eu4-harmony-cli-{version}-windows-x64.zip"))
}

/// Parses a canonical decimal version/branch component without leading zeros.
fn parse_decimal_part(part: &str) -> Option<u64> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
        return None;
    }
    part.parse::<u64>().ok()
}

/// Parses a canonical three-part `X.Y.Z` release version without prefix or prerelease.
fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version.split('.');
    let major = parse_decimal_part(parts.next()?)?;
    let minor = parse_decimal_part(parts.next()?)?;
    let patch = parse_decimal_part(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// The release branch that publishes `version` (`X.Y.Z` -> `release/X.Y.x`).
pub fn release_branch(version: &str) -> Result<String> {
    let (major, minor, _) = parse_version(version).ok_or_else(|| format!("{version:?} is not a canonical X.Y.Z release version"))?;
    Ok(format!("release/{major}.{minor}.x"))
}

/// Parses a canonical `release/<major>.<minor>.x` branch name.
fn parse_release_branch(branch: &str) -> Option<(u64, u64)> {
    let body = branch.strip_prefix("release/")?.strip_suffix(".x")?;
    let (major, minor) = body.split_once('.')?;
    Some((parse_decimal_part(major)?, parse_decimal_part(minor)?))
}

/// Three canonical decimal components, without a prefix or a prerelease.
fn version_number(version: &str) -> bool {
    parse_version(version).is_some()
}

/// Validates `core/release_notes.json` for releases after `1.0.1`.
fn check_release_notes(root: &Path, version: &str) -> Result<()> {
    if parse_version(version).is_none_or(|v| v <= (1, 0, 1)) {
        return Ok(());
    }
    let text = read(root, "core/release_notes.json")?;
    let parsed: ReleaseNotesFile = serde_json::from_str(&text).map_err(|e| format!("core/release_notes.json: {e}"))?;
    let Some(first) = parsed.releases.first() else {
        return Err(format!("core/release_notes.json has no releases entry matching workspace version {version}"));
    };
    if first.version != version {
        return Err(format!("core/release_notes.json newest release {:?} does not match workspace version {version}", first.version));
    }
    let mut previous: Option<(u64, u64, u64)> = None;
    for entry in &parsed.releases {
        let Some(ver) = parse_version(&entry.version) else {
            return Err(format!("core/release_notes.json: {:?} is not a canonical X.Y.Z version", entry.version));
        };
        if let Some(prev) = previous {
            if prev <= ver {
                return Err(format!("core/release_notes.json: releases must be strictly descending (found {:?} after {prev:?})", entry.version));
            }
        }
        previous = Some(ver);
        for lang in RELEASE_NOTES_LANGUAGES {
            let Some(notes) = entry.languages.get(lang) else {
                return Err(format!("core/release_notes.json: {} is missing language {lang:?}", entry.version));
            };
            if notes.summary.trim().is_empty() {
                return Err(format!("core/release_notes.json: {} {lang} summary is empty", entry.version));
            }
            if notes.highlights.is_empty() {
                return Err(format!("core/release_notes.json: {} {lang} has no highlights", entry.version));
            }
            for (idx, item) in notes.highlights.iter().enumerate() {
                if item.title.trim().is_empty() || item.detail.trim().is_empty() {
                    return Err(format!("core/release_notes.json: {} {lang} highlight {idx} has an empty title or detail", entry.version));
                }
            }
            if matches!(lang, "simp_chinese" | "trad_chinese") {
                for field in std::iter::once(notes.summary.as_str()).chain(notes.highlights.iter().flat_map(|h| [h.title.as_str(), h.detail.as_str()])) {
                    if field.chars().any(|c| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’')) {
                        return Err(format!("core/release_notes.json: {} {lang} must use corner brackets 「」/『』 instead of quotes", entry.version));
                    }
                }
            }
        }
    }
    Ok(())
}

/// The version's own change note, never another version's prefix.
pub fn changelog_section(text: &str, version: &str) -> Option<String> {
    let mut lines = text.lines().skip_while(|line| {
        let Some(rest) = line.strip_prefix("## ") else { return true };
        let rest = rest.trim().trim_start_matches('[');
        !rest.strip_prefix(version).is_some_and(|after| after.is_empty() || after.starts_with([']', ' ', '\t']))
    });
    lines.next()?;
    let body = lines.take_while(|line| !line.starts_with("## ")).collect::<Vec<_>>().join("\n").trim().to_string();
    (!body.is_empty()).then_some(body)
}

fn read(root: &Path, name: &str) -> Result<String> {
    fs::read_to_string(root.join(name)).map_err(|e| format!("cannot read {name}: {e}"))
}

fn metadata(root: &Path) -> Result<Release> {
    let manifest: toml::Value = toml::from_str(&read(root, "Cargo.toml")?).map_err(|e| format!("Cargo.toml: {e}"))?;
    let version = manifest
        .get("workspace")
        .and_then(|v| v.get("package"))
        .and_then(|v| v.get("version"))
        .and_then(toml::Value::as_str)
        .ok_or("Cargo.toml has no workspace.package.version")?;
    if !version_number(version) {
        return Err(format!("{version:?} is not a canonical X.Y.Z release version"));
    }
    let codename = match manifest.get("workspace").and_then(|v| v.get("metadata")).and_then(|v| v.get("harmony")).and_then(|v| v.get("codename")) {
        Some(value) => {
            let text = value
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.contains(['\n', '\r']))
                .ok_or("Cargo.toml [workspace.metadata.harmony].codename must be a nonempty single-line string")?;
            Some(text.to_string())
        }
        None => None,
    };
    let lock: toml::Value = toml::from_str(&read(root, "Cargo.lock")?).map_err(|e| format!("Cargo.lock: {e}"))?;
    let packages = lock.get("package").and_then(toml::Value::as_array).ok_or("Cargo.lock has no packages")?;
    let mut internal = 0;
    for package in packages.iter().filter(|p| p.get("source").is_none()) {
        internal += 1;
        if package.get("version").and_then(toml::Value::as_str) != Some(version) {
            return Err(format!("Cargo.lock: internal package {:?} is not version {version}", package.get("name").and_then(toml::Value::as_str)));
        }
    }
    if internal == 0 {
        return Err("Cargo.lock has no internal packages".into());
    }
    let notes = changelog_section(&read(root, "CHANGELOG.md")?, version).ok_or_else(|| format!("CHANGELOG.md has no nonempty section for {version}"))?;
    check_release_notes(root, version)?;
    let (framework_asset, cli_asset) = artifact_names(version);
    Ok(Release { version: version.into(), codename, tag: format!("v{version}"), commit: String::new(), notes, framework_asset, cli_asset })
}

pub fn git(root: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git").current_dir(root).args(args).output().map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        return Err(format!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().into())
}

/// Resolves which remote branch `HEAD` must belong to.
///
/// When `--branch` is given explicitly (for example from `release.yml`), only
/// `master` (preparation without `--tag`) or `release/X.Y.x` is accepted, and
/// a tagged check must match the version's `release/X.Y.x` branch. When omitted
/// (local `release-check` or `workshop-upload`), prefers `origin/release/X.Y.x`
/// when that branch exists and falls back to `origin/master` for retired or
/// historical release lines.
fn resolve_target_branch(root: &Path, version: &str, tag: Option<&str>, branch: Option<&str>) -> Result<String> {
    let expected = release_branch(version)?;
    match branch {
        Some("master") => {
            if let Some(tag) = tag {
                return Err(format!("tagged release {tag} must be checked against {expected}, not master"));
            }
            Ok("master".to_string())
        }
        Some(name) if parse_release_branch(name).is_some() => {
            if let Some(tag) = tag {
                if name != expected {
                    return Err(format!("tagged release {tag} belongs on {expected}, not {name}"));
                }
            }
            Ok(name.to_string())
        }
        Some(other) => Err(format!("release branch {other:?} must be \"master\" or \"release/X.Y.x\"")),
        None => {
            let remote_head = git(root, &["ls-remote", "--heads", "origin", &format!("refs/heads/{expected}")])?;
            if remote_head.is_empty() {
                Ok("master".to_string())
            } else {
                Ok(expected)
            }
        }
    }
}

/// The exact source a release may use. Without a tag, checks before the
/// publication job creates it; preparation also needs clean, merged source.
pub fn check(root: &Path, tag: Option<&str>, branch: Option<&str>) -> Result<Release> {
    check_with_branch(root, tag, branch).map(|(release, _)| release)
}

fn check_with_branch(root: &Path, tag: Option<&str>, branch: Option<&str>) -> Result<(Release, String)> {
    let mut release = metadata(root)?;
    if tag.is_some_and(|tag| tag != release.tag) {
        return Err(format!("tag {:?} does not match workspace version {} (expected {})", tag.unwrap(), release.version, release.tag));
    }
    if !git(root, &["status", "--porcelain"])?.is_empty() {
        return Err("release source has uncommitted or untracked changes".into());
    }
    let target_branch = resolve_target_branch(root, &release.version, tag, branch)?;
    let remote_ref = format!("refs/remotes/origin/{target_branch}");
    let refspec = format!("+refs/heads/{target_branch}:{remote_ref}");
    git(root, &["fetch", "--quiet", "origin", &refspec])?;
    release.commit = git(root, &["rev-parse", "HEAD"])?;
    let status = Command::new("git")
        .current_dir(root)
        .args(["merge-base", "--is-ancestor", &release.commit, &remote_ref])
        .status()
        .map_err(|e| format!("cannot check {target_branch} ancestry: {e}"))?;
    if !status.success() {
        return Err(format!("release source is not a commit merged into origin/{target_branch}"));
    }
    if let Some(tag) = tag {
        let local = git(root, &["rev-parse", "--verify", &format!("refs/tags/{tag}^{{commit}}")])?;
        if local != release.commit {
            return Err(format!("{tag} does not point to the checked-out source"));
        }
        let plain = format!("refs/tags/{tag}");
        let peeled = format!("{plain}^{{}}");
        let remote = git(root, &["ls-remote", "--tags", "origin", &plain, &peeled])?;
        let refs: Vec<_> = remote.lines().filter_map(|line| line.split_once('\t')).collect();
        let target = refs.iter().find(|(_, name)| *name == peeled).or_else(|| refs.iter().find(|(_, name)| *name == plain)).map(|(sha, _)| *sha);
        if target != Some(release.commit.as_str()) {
            return Err(format!("origin's {tag} is missing or does not point to the checked-out source"));
        }
    }
    Ok((release, target_branch))
}

pub fn run(args: &Args) -> Result<()> {
    let root = repo();
    let (release, branch) = check_with_branch(&root, args.value("tag"), args.value("branch"))?;
    let out = args.value("out").map_or_else(|| root.join("target").join("dist"), Into::into);
    fs::create_dir_all(&out).map_err(|e| format!("cannot make {}: {e}", out.display()))?;
    let json = serde_json::to_string_pretty(&release).map_err(|e| format!("release metadata: {e}"))?;
    fs::write(out.join("release.json"), format!("{json}\n")).map_err(|e| format!("cannot write release.json: {e}"))?;
    println!("checked {} from {} (merged into {branch})", release.tag, release.commit);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    struct Fixture {
        folder: PathBuf,
        root: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let folder = std::env::temp_dir().join(format!("harmony-release-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            fs::create_dir_all(&folder).unwrap();
            let root = folder.join("source");
            fs::create_dir_all(&root).unwrap();
            git(&root, &["init", "-b", "master"]).unwrap();
            git(&root, &["config", "user.email", "release-test@example.invalid"]).unwrap();
            git(&root, &["config", "user.name", "Release test"]).unwrap();
            fs::write(root.join("Cargo.toml"), "[workspace.package]\nversion = \"0.2.0\"\n").unwrap();
            fs::write(root.join("Cargo.lock"), "version = 4\n[[package]]\nname = \"xtask\"\nversion = \"0.2.0\"\n[[package]]\nname = \"external\"\nversion = \"9.0.0\"\nsource = \"registry\"\n").unwrap();
            fs::write(root.join("CHANGELOG.md"), "# Changelog\n\n## 0.2.0\n\n- Ready.\n\n## 0.1.5\n\n- Earlier.\n").unwrap();
            fs::write(root.join(".gitignore"), "target/\n").unwrap();
            git(&root, &["add", "."]).unwrap();
            git(&root, &["commit", "-m", "Prepare the release"]).unwrap();
            let remote = folder.join("origin.git");
            git(&folder, &["init", "--bare", remote.to_str().unwrap()]).unwrap();
            git(&root, &["remote", "add", "origin", remote.to_str().unwrap()]).unwrap();
            git(&root, &["push", "-u", "origin", "master"]).unwrap();
            Self { folder, root }
        }
        fn tag(&self) {
            git(&self.root, &["tag", "-a", "v0.2.0", "-m", "Release 0.2.0"]).unwrap();
            git(&self.root, &["push", "origin", "v0.2.0"]).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            #[expect(
                clippy::permissions_set_readonly_false,
                reason = "These Windows-only tests clear Git's read-only object attribute before deleting their temporary repositories."
            )]
            fn writable(path: &Path) {
                for entry in fs::read_dir(path).unwrap().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        writable(&path);
                    } else {
                        let mut permissions = path.metadata().unwrap().permissions();
                        if permissions.readonly() {
                            permissions.set_readonly(false);
                            fs::set_permissions(path, permissions).unwrap();
                        }
                    }
                }
            }
            writable(&self.folder);
            fs::remove_dir_all(&self.folder).unwrap();
        }
    }

    #[test]
    fn versions_and_change_notes_are_exact() {
        for valid in ["0.2.0", "1.20.345"] {
            assert!(version_number(valid));
        }
        for invalid in ["v0.2.0", "0.2", "0.02.0", "0.2.0-rc.1", "1.0.0-beta.1", "0.2.0.1", "0.2.+0", "0.2. 0"] {
            assert!(!version_number(invalid));
        }
        let notes = "## 0.2.01\nWrong.\n## [0.2.0] (today)\n\n- Right.\n\n## 0.1.5\nEarlier.\n";
        assert_eq!(changelog_section(notes, "0.2.0").as_deref(), Some("- Right."));
        assert!(changelog_section("## 0.2.0\n\n## 0.1.5\nEarlier.", "0.2.0").is_none());
        assert_eq!(changelog_section("## Unreleased\n\n- Draft.\n\n## 0.2.0\n", "Unreleased").as_deref(), Some("- Draft."));
    }

    #[test]
    fn internal_versions_and_the_change_note_must_match() {
        let f = Fixture::new();
        let meta = metadata(&f.root).unwrap();
        assert_eq!(meta.version, "0.2.0");
        assert_eq!(meta.codename, None);
        fs::write(f.root.join("Cargo.toml"), "[workspace.package]\nversion = \"0.2.0\"\n\n[workspace.metadata.harmony]\ncodename = \"Constantinople\"\n")
            .unwrap();
        assert_eq!(metadata(&f.root).unwrap().codename.as_deref(), Some("Constantinople"));
        fs::write(f.root.join("Cargo.toml"), "[workspace.package]\nversion = \"0.2.0\"\n\n[workspace.metadata.harmony]\ncodename = \"   \"\n").unwrap();
        assert!(metadata(&f.root).unwrap_err().contains("codename"));
        fs::write(f.root.join("Cargo.toml"), "[workspace.package]\nversion = \"0.2.0\"\n").unwrap();
        let lock = read(&f.root, "Cargo.lock").unwrap();
        fs::write(f.root.join("Cargo.lock"), lock.replace("version = \"0.2.0\"", "version = \"0.1.5\"")).unwrap();
        assert!(metadata(&f.root).unwrap_err().contains("internal package"));
        fs::write(f.root.join("Cargo.lock"), lock).unwrap();
        fs::write(f.root.join("CHANGELOG.md"), "## 0.1.5\nEarlier.\n").unwrap();
        assert!(metadata(&f.root).unwrap_err().contains("nonempty section"));
    }

    #[test]
    fn preparation_needs_merged_clean_source_but_not_a_tag() {
        let f = Fixture::new();
        assert_eq!(release_branch("0.2.0").unwrap(), "release/0.2.x");
        assert_eq!(parse_release_branch("release/1.4.x"), Some((1, 4)));
        assert_eq!(parse_release_branch("release/1.4.0"), None);
        assert_eq!(parse_release_branch("release/01.4.x"), None);
        assert!(check(&f.root, None, None).is_ok());
        assert!(check(&f.root, None, Some("master")).is_ok());
        assert!(check(&f.root, Some("v0.1.5"), None).unwrap_err().contains("does not match workspace"));
        assert!(check(&f.root, Some("v0.2.0"), None).is_err());
        assert!(check(&f.root, None, Some("feature/foo")).unwrap_err().contains("must be \"master\" or \"release/X.Y.x\""));
        assert!(check(&f.root, Some("v0.2.0"), Some("master")).unwrap_err().contains("must be checked against release/0.2.x"));
        fs::write(f.root.join("untracked.txt"), "pending").unwrap();
        assert!(check(&f.root, None, None).unwrap_err().contains("uncommitted or untracked"));
        fs::remove_file(f.root.join("untracked.txt")).unwrap();
        git(&f.root, &["checkout", "-b", "pending"]).unwrap();
        fs::write(f.root.join("pending.txt"), "pending").unwrap();
        git(&f.root, &["add", "."]).unwrap();
        git(&f.root, &["commit", "-m", "Not merged"]).unwrap();
        assert!(check(&f.root, None, None).unwrap_err().contains("not a commit merged"));
    }

    #[test]
    fn release_branch_is_preferred_when_present_and_survives_advancing() {
        let f = Fixture::new();
        git(&f.root, &["checkout", "-b", "release/0.2.x"]).unwrap();
        fs::write(f.root.join("backport.txt"), "fix").unwrap();
        git(&f.root, &["add", "."]).unwrap();
        git(&f.root, &["commit", "-m", "Backport patch on release branch"]).unwrap();
        git(&f.root, &["push", "-u", "origin", "release/0.2.x"]).unwrap();
        f.tag();

        // Automatically resolves origin/release/0.2.x even though this commit is not on master.
        let (before, branch) = check_with_branch(&f.root, Some("v0.2.0"), None).unwrap();
        assert_eq!(branch, "release/0.2.x");
        assert!(check(&f.root, Some("v0.2.0"), Some("release/0.2.x")).is_ok());
        assert!(check(&f.root, Some("v0.2.0"), Some("release/0.3.x")).unwrap_err().contains("belongs on release/0.2.x"));
        assert!(check(&f.root, None, Some("master")).unwrap_err().contains("origin/master"));

        // Advancing release/0.2.x does not invalidate the tagged commit.
        fs::write(f.root.join("later.txt"), "later").unwrap();
        git(&f.root, &["add", "."]).unwrap();
        git(&f.root, &["commit", "-m", "Continue release line"]).unwrap();
        git(&f.root, &["push", "origin", "release/0.2.x"]).unwrap();
        git(&f.root, &["checkout", "--detach", "v0.2.0"]).unwrap();
        assert_eq!(check(&f.root, Some("v0.2.0"), None).unwrap().commit, before.commit);

        // Removing the remote tag is rejected.
        git(&f.root, &["push", "origin", ":refs/tags/v0.2.0"]).unwrap();
        assert!(check(&f.root, Some("v0.2.0"), None).unwrap_err().contains("origin's v0.2.0 is missing"));
    }

    #[test]
    fn an_annotated_tag_in_a_detached_checkout_falls_back_to_master_when_release_branch_is_retired() {
        let f = Fixture::new();
        f.tag();
        let (before, branch) = check_with_branch(&f.root, Some("v0.2.0"), None).unwrap();
        assert_eq!(branch, "master");
        fs::write(f.root.join("later.txt"), "later").unwrap();
        git(&f.root, &["add", "."]).unwrap();
        git(&f.root, &["commit", "-m", "Continue development"]).unwrap();
        git(&f.root, &["push", "origin", "master"]).unwrap();
        git(&f.root, &["checkout", "--detach", "v0.2.0"]).unwrap();
        assert_eq!(check(&f.root, Some("v0.2.0"), None).unwrap().commit, before.commit);
        git(&f.root, &["push", "origin", ":refs/tags/v0.2.0"]).unwrap();
        assert!(check(&f.root, Some("v0.2.0"), None).unwrap_err().contains("origin's v0.2.0 is missing"));
    }

    #[test]
    fn releases_after_1_0_1_require_matching_eight_language_release_notes() {
        let f = Fixture::new();
        // 1.0.1 is allowed to ship without in-game release notes.
        fs::write(f.root.join("Cargo.toml"), "[workspace.package]\nversion = \"1.0.1\"\n").unwrap();
        fs::write(f.root.join("Cargo.lock"), "version = 4\n[[package]]\nname = \"xtask\"\nversion = \"1.0.1\"\n").unwrap();
        fs::write(f.root.join("CHANGELOG.md"), "# Changelog\n\n## 1.0.1\n\n- Fixes.\n").unwrap();
        assert!(metadata(&f.root).is_ok());

        // 1.0.2 requires core/release_notes.json with matching version and all 8 languages.
        fs::write(f.root.join("Cargo.toml"), "[workspace.package]\nversion = \"1.0.2\"\n").unwrap();
        fs::write(f.root.join("Cargo.lock"), "version = 4\n[[package]]\nname = \"xtask\"\nversion = \"1.0.2\"\n").unwrap();
        fs::write(f.root.join("CHANGELOG.md"), "# Changelog\n\n## 1.0.2\n\n- Fixes.\n").unwrap();
        assert!(metadata(&f.root).unwrap_err().contains("core/release_notes.json"));

        fs::create_dir_all(f.root.join("core")).unwrap();
        fs::write(f.root.join("core").join("release_notes.json"), "{\n  \"releases\": []\n}\n").unwrap();
        assert!(metadata(&f.root).unwrap_err().contains("matching workspace version 1.0.2"));

        let mut langs = serde_json::Map::new();
        for lang in RELEASE_NOTES_LANGUAGES {
            langs.insert(
                lang.to_string(),
                serde_json::json!({
                    "summary": "Summary.",
                    "highlights": [{ "title": "Title", "detail": "Detail." }]
                }),
            );
        }
        let valid = serde_json::json!({
            "releases": [
                { "version": "1.0.2", "languages": langs.clone() },
                { "version": "1.0.1", "languages": langs.clone() }
            ]
        });
        fs::write(f.root.join("core").join("release_notes.json"), serde_json::to_string_pretty(&valid).unwrap()).unwrap();
        assert!(metadata(&f.root).is_ok());

        // Non-descending release order is rejected.
        let unsorted = serde_json::json!({
            "releases": [
                { "version": "1.0.2", "languages": langs.clone() },
                { "version": "1.0.3", "languages": langs.clone() }
            ]
        });
        fs::write(f.root.join("core").join("release_notes.json"), serde_json::to_string_pretty(&unsorted).unwrap()).unwrap();
        assert!(metadata(&f.root).unwrap_err().contains("strictly descending"));

        // Straight quotes in Simplified Chinese are rejected.
        let mut bad = valid.clone();
        bad["releases"][0]["languages"]["simp_chinese"]["summary"] = serde_json::json!("包含\"引号\"的摘要。");
        fs::write(f.root.join("core").join("release_notes.json"), serde_json::to_string_pretty(&bad).unwrap()).unwrap();
        assert!(metadata(&f.root).unwrap_err().contains("corner brackets"));
    }
}
