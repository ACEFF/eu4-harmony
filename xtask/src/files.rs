//! The player's files: installed into the game folder as last built, and
//! packed for players.
use crate::{built, built_package, cargo, repo, run, Args, Result};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static RETIRE_SEQ: AtomicU64 = AtomicU64::new(0);

/// The files the release build makes that the game loads: each one's name in
/// the build output, and its path in the game folder. `install` puts these
/// into the game folder. Never include an `.exe` here (ADR
/// the-framework-ships-on-the-workshop).
pub(super) const GAME_FILES: [(&str, &str); 3] = [
    // The proxy, which loads the core into eu4.exe
    // (ADR version-proxy-injection).
    ("version.dll", "version.dll"),
    ("eu4_harmony_core.dll", "eu4-harmony\\eu4_harmony_core.dll"),
    ("eu4_harmony_crash_dumps.dll", "eu4-harmony\\eu4_harmony_crash_dumps.dll"),
];

/// Default fonts and third-party font licenses bundled beside the core: each
/// file's name in `fonts/` and its path in the game folder and packages.
pub(super) const BUNDLED_FONTS: [(&str, &str); 9] = [
    ("simp_chinese_default_body.ttf", "eu4-harmony\\fonts\\simp_chinese_default_body.ttf"),
    ("simp_chinese_default_heading.ttf", "eu4-harmony\\fonts\\simp_chinese_default_heading.ttf"),
    ("simp_chinese_default_map.ttf", "eu4-harmony\\fonts\\simp_chinese_default_map.ttf"),
    ("japanese_default_body.otf", "eu4-harmony\\fonts\\japanese_default_body.otf"),
    ("japanese_default_heading.otf", "eu4-harmony\\fonts\\japanese_default_heading.otf"),
    ("korean_default_body.ttf", "eu4-harmony\\fonts\\korean_default_body.ttf"),
    ("korean_default_heading.ttf", "eu4-harmony\\fonts\\korean_default_heading.ttf"),
    ("LICENSE-SourceHanSerif.txt", "eu4-harmony\\fonts\\LICENSE-SourceHanSerif.txt"),
    ("LICENSE-Godo.txt", "eu4-harmony\\fonts\\LICENSE-Godo.txt"),
];

/// The repository's `fonts/` directory, holding the bundled default fonts.
pub(super) fn fonts_dir() -> PathBuf {
    repo().join("fonts")
}

/// Distributed separately from the framework installation. `install`
/// leaves it out: a developer runs the one in `target\` or the CLI ZIP.
const TOOL: (&str, &str) = ("eu4-harmony.exe", "eu4-harmony.exe");

/// The developer build's options, copied from the repository.
const DEV_OPTIONS: &str = "eu4-harmony\\dev.toml";
/// Where a `version.dll` not ours, found in the game folder, is kept aside.
const KEPT_PROXY: &str = "eu4-harmony\\backup\\version.dll";
/// How our replaced `version.dll` is named while a game still has it loaded:
/// Windows lets a loaded DLL be renamed but not removed, so it waits in the
/// game folder for a later startup or install to remove it.
const OLD_PROXY: &str = eu4_harmony_folders::OLD_PROXY_PREFIX;

/// The packages that build them.
const PLAYER_PACKAGES: [&str; 4] = ["eu4-harmony-proxy", "eu4-harmony-core", "eu4-harmony-crash-dumps", "eu4-harmony-cli"];

/// The Cargo profile the player package is built in: the release build in
/// one unit, which the release build is not (Cargo.toml).
pub const PACKAGE_PROFILE: &str = "player";

/// Whether `path` is our proxy (matching Harmony's `ProductName` or legacy
/// bootstrap export).
fn ours(path: &Path) -> bool {
    eu4_harmony_folders::peer_loaders::is_harmony_proxy_file(path)
}

pub fn install(args: &Args) -> Result<()> {
    let root = args.game_dir()?;
    if !root.join("eu4.exe").is_file() {
        return Err(format!("no eu4.exe in {}", root.display()));
    }
    // The player's game, which loads every file installed here, is closed
    // while installing: the user sees to that. The test games load only
    // version.dll from here (docs/dev-tools.md#test-games), which is replaced
    // only when it differs and moved aside while loaded.
    remove_old_proxies(&root);

    if args.flag("uninstall") {
        let harmony = root.join("eu4-harmony");
        eu4_harmony_folders::windows_crash_callback::forget(&harmony)?;
        uninstall_in(&root)?;
        println!("logs, reports and extension save data stay in the user folder's eu4-harmony\\");
        return Ok(());
    }

    install_built(&root)
}

/// Removes Harmony's installed files from `root` (`version.dll` if ours, any
/// `version.dll.harmony` backup if ours, and `eu4-harmony\`), leaving any other
/// loader's active or backed-up files untouched.
fn uninstall_in(root: &Path) -> Result<()> {
    let harmony = root.join("eu4-harmony");
    let proxy = root.join("version.dll");
    let harmony_backup = root.join(eu4_harmony_folders::peer_loaders::HARMONY_BACKUP_NAME);
    let legacy_backup = root.join(KEPT_PROXY);
    if ours(&proxy) {
        retire(&proxy, root)?;
        println!("removed {}", proxy.display());
    } else if proxy.exists() {
        println!("left {} alone: not ours", proxy.display());
    }
    if ours(&harmony_backup) {
        retire(&harmony_backup, root)?;
        println!("removed {}", harmony_backup.display());
    } else if harmony_backup.exists() {
        println!("left {} alone: not ours", harmony_backup.display());
    }
    if legacy_backup.exists() {
        if proxy.exists() {
            return Err(format!("cannot restore {}: {} still exists", legacy_backup.display(), proxy.display()));
        }
        rename(&legacy_backup, &proxy)?;
        println!("restored the backed-up version.dll to {}", proxy.display());
    }
    // Everything else under eu4-harmony\ is ours: the core, dev.toml, a
    // command line tool installed before, and the logs the proxy, and the core when it
    // cannot find the user folder, write there.
    if harmony.exists() {
        fs::remove_dir_all(&harmony).map_err(|e| format!("cannot remove {}: {e}", harmony.display()))?;
        println!("removed {}", harmony.display());
    }
    Ok(())
}

/// Builds the player's packages, with the core's `feature` for a developer
/// build. Only they are built, so that this command's own program, which
/// runs, is not built again.
pub fn build(feature: Option<&str>) -> Result<()> {
    build_in("release", feature, None)
}

/// Builds the player's packages in the Cargo profile `profile`, with the
/// core's `feature` if there is one and optional short Git `commit` hash
/// embedded only for packaged builds.
fn build_in(profile: &str, feature: Option<&str>, commit: Option<&str>) -> Result<()> {
    let mut build = cargo();
    build.args(["build", "--profile", profile, "--locked"]);
    for package in PLAYER_PACKAGES {
        build.args(["-p", package]);
    }
    if let Some(feature) = feature {
        build.args(["--features", feature]);
    }
    if let Some(commit) = commit.map(str::trim).filter(|s| !s.is_empty()) {
        build.env("EU4_HARMONY_BUILD_COMMIT", commit);
    }
    run(build, &format!("cargo build --profile {profile}"))
}

/// Copies the files as last built into the game folder `root`.
fn install_built(root: &Path) -> Result<()> {
    let installed = install_from(&built(), &fonts_dir(), &repo().join("dev.toml"), root)?;
    println!("installed:");
    installed.iter().for_each(|path| println!("  {}", path.display()));
    Ok(())
}

/// Copies the files the game loads from the build output `out`, the bundled
/// fonts from `fonts`, and the options `options` if there are any, into the
/// game folder `root`, keeping aside a `version.dll` not ours and leaving ours
/// alone when it is as built; the files it installed.
pub fn install_from(out: &Path, fonts: &Path, options: &Path, root: &Path) -> Result<Vec<PathBuf>> {
    let proxy = root.join("version.dll");
    let backup = root.join(KEPT_PROXY);
    for (name, _) in GAME_FILES {
        if !out.join(name).is_file() {
            return Err(format!("missing {}; run cargo build --release", out.join(name).display()));
        }
    }
    for (name, _) in BUNDLED_FONTS {
        if !fonts.join(name).is_file() {
            return Err(format!("missing bundled font {}", fonts.join(name).display()));
        }
    }
    create_dir(&root.join("eu4-harmony").join("fonts"))?;
    if fs::symlink_metadata(&proxy).is_ok() && !ours(&proxy) {
        if let Some((product_name, peer_backup_name)) = eu4_harmony_folders::peer_loaders::backup_target_for_foreign(&proxy) {
            let peer_backup = root.join(&peer_backup_name);
            let mut displaced_peer: Option<PathBuf> = None;
            if fs::symlink_metadata(&peer_backup).is_ok() {
                let same_loader = eu4_harmony_folders::peer_loaders::read_product_name(&peer_backup)
                    .and_then(|n| eu4_harmony_folders::peer_loaders::peer_id(&n))
                    == eu4_harmony_folders::peer_loaders::peer_id(&product_name);
                if !same_loader {
                    return Err(format!("{} already exists with a different ProductName; refusing to overwrite it", peer_backup.display()));
                }
                let temp = unique_old_proxy_path(root);
                rename(&peer_backup, &temp)?;
                displaced_peer = Some(temp);
            }
            if let Err(e) = rename(&proxy, &peer_backup) {
                if let Some(temp) = displaced_peer {
                    let _ = rename(&temp, &peer_backup);
                }
                return Err(e);
            }
            if let Some(temp) = displaced_peer {
                let _ = fs::remove_file(temp);
            }
            println!("moved existing {product_name} version.dll to {}", peer_backup.display());
        } else {
            if fs::symlink_metadata(&backup).is_ok() {
                return Err(format!("both {} and {} exist and neither is ours", proxy.display(), backup.display()));
            }
            create_dir(backup.parent().expect("a file's folder"))?;
            rename(&proxy, &backup)?;
            println!("moved the existing version.dll to {} (kept, never loaded)", backup.display());
        }
    }
    let mut installed = Vec::new();
    for (name, to) in GAME_FILES {
        let from = out.join(name);
        let to = root.join(to);
        // Even the same bytes cannot be written over a loaded DLL.
        if to == proxy && proxy.exists() {
            if fs::read(&from).ok() == fs::read(&proxy).ok() {
                println!("{} is as built, left as it is", proxy.display());
                installed.push(to);
                continue;
            }
            retire(&proxy, root)?;
        }
        copy(&from, &to)?;
        installed.push(to);
    }
    for (name, to) in BUNDLED_FONTS {
        let to = root.join(to);
        copy(&fonts.join(name), &to)?;
        installed.push(to);
    }
    // If Harmony was previously moved aside as version.dll.harmony, retire the
    // stale backup now that the freshly built version.dll is active again.
    let harmony_backup = root.join(eu4_harmony_folders::peer_loaders::HARMONY_BACKUP_NAME);
    if ours(&harmony_backup) {
        retire(&harmony_backup, root)?;
        println!("removed stale {}", harmony_backup.display());
    }
    let obsolete_writer = root.join("eu4-harmony").join("eu4-harmony-dump-writer.exe");
    if obsolete_writer.exists() {
        remove_file(&obsolete_writer)?;
    }
    let obsolete_license = root.join("eu4-harmony").join("fonts").join("LICENSE-HarmonySerifSC.txt");
    if obsolete_license.exists() {
        remove_file(&obsolete_license)?;
    }
    let options_installed = root.join(DEV_OPTIONS);
    if options.is_file() {
        copy(options, &options_installed)?;
        installed.push(options_installed);
    } else if options_installed.exists() {
        remove_file(&options_installed)?;
        println!("removed {}: the repository has no dev.toml", options_installed.display());
    }
    Ok(installed)
}

pub fn release(args: &Args) -> Result<()> {
    let out = args.value("out").map_or_else(|| repo().join("target").join("dist"), PathBuf::from);
    let out = std::path::absolute(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    // A profile of its own, without features: a developer build or CI's
    // unoptimized release build is never packed. Embed the short commit hash
    // so beta and release logs identify the exact source commit.
    let commit = crate::release::git(&repo(), &["rev-parse", "--short=8", "HEAD"]).ok();
    build_in(PACKAGE_PROFILE, None, commit.as_deref())?;
    let from = built_package();
    pack_from(&from, &fonts_dir(), &out, env!("CARGO_PKG_VERSION"))?;
    if !args.flag("no-workshop") {
        let channel = crate::workshop::Channel::parse(args.value("channel"))?;
        crate::workshop::pack(&from, channel)?;
    }
    Ok(())
}

/// The framework package's source paths paired with their paths inside the
/// archive: built binaries from `from` and bundled fonts from `fonts`.
fn framework_entries(from: &Path, fonts: &Path) -> Vec<(PathBuf, &'static str)> {
    GAME_FILES.into_iter().map(|(name, rel)| (from.join(name), rel)).chain(BUNDLED_FONTS.into_iter().map(|(name, rel)| (fonts.join(name), rel))).collect()
}

/// Packs the two independent products. Check all inputs before replacing
/// either output, and leave release.json from release-check alone.
fn pack_from(from: &Path, fonts: &Path, out: &Path, version: &str) -> Result<()> {
    let framework_files = framework_entries(from, fonts);
    let cli_files = [(from.join(TOOL.0), TOOL.1)];
    for (source, _) in framework_files.iter().chain(&cli_files) {
        if !source.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
            return Err(format!("missing or empty {}", source.display()));
        }
    }
    create_dir(out)?;
    let (framework, cli) = crate::release::artifact_names(version);
    pack_archive(&out.join("framework"), &out.join(framework), &framework_files)?;
    pack_archive(&out.join("cli"), &out.join(cli), &cli_files)
}

fn tar() -> std::process::Command {
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into())).join("System32");
    std::process::Command::new(system.join("tar.exe"))
}

fn pack_archive(folder: &Path, zip: &Path, files: &[(PathBuf, &str)]) -> Result<()> {
    if folder.exists() {
        fs::remove_dir_all(folder).map_err(|e| format!("cannot remove {}: {e}", folder.display()))?;
    }
    if zip.exists() {
        remove_file(zip)?;
    }
    for (source, relative) in files {
        let to = folder.join(relative);
        create_dir(to.parent().expect("a file's folder"))?;
        copy(source, &to)?;
    }
    let mut archive = tar();
    archive.arg("-a").arg("-c").arg("-f").arg(zip).arg("-C").arg(folder);
    // Explicit file names prevent an unrelated file or an old CLI from
    // being included through a recursively archived folder.
    archive.args(files.iter().map(|(_, relative)| *relative));
    run(archive, "tar")?;
    verify_archive(zip, files)?;
    println!("packed: {}", zip.display());
    Ok(())
}

/// Check the actual archive's file set and bytes, not just the staging
/// folder. This is local validation, not a published checksum deliverable.
fn verify_archive(zip: &Path, files: &[(PathBuf, &str)]) -> Result<()> {
    let listing = tar().arg("-t").arg("-f").arg(zip).output().map_err(|e| format!("cannot list {}: {e}", zip.display()))?;
    if !listing.status.success() {
        return Err(format!("cannot list {}: {}", zip.display(), String::from_utf8_lossy(&listing.stderr).trim()));
    }
    let mut actual: Vec<String> = String::from_utf8_lossy(&listing.stdout).lines().map(|line| line.replace('\\', "/")).collect();
    let mut expected: Vec<String> = files.iter().map(|(_, relative)| relative.replace('\\', "/")).collect();
    actual.sort();
    expected.sort();
    if actual != expected {
        return Err(format!("{} has unexpected contents: {actual:?}, expected {expected:?}", zip.display()));
    }
    for (source, relative) in files {
        let extracted = tar()
            .arg("-x")
            .arg("-O")
            .arg("-f")
            .arg(zip)
            .arg(relative.replace('\\', "/"))
            .output()
            .map_err(|e| format!("cannot check {relative} in {}: {e}", zip.display()))?;
        let original = fs::read(source).map_err(|e| format!("cannot read {}: {e}", source.display()))?;
        if !extracted.status.success() || extracted.stdout != original {
            return Err(format!("{relative} in {} differs from the player build", zip.display()));
        }
    }
    Ok(())
}

fn unique_old_proxy_path(root: &Path) -> PathBuf {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let seq = RETIRE_SEQ.fetch_add(1, Ordering::Relaxed);
    root.join(format!("{OLD_PROXY}{}-{stamp}-{seq}", std::process::id()))
}

/// Removes our `version.dll` at `proxy` from the game folder `root`, or,
/// while a test game has it loaded, moves it aside for a later install.
fn retire(proxy: &Path, root: &Path) -> Result<()> {
    if fs::remove_file(proxy).is_ok() {
        return Ok(());
    }
    let aside = unique_old_proxy_path(root);
    rename(proxy, &aside)?;
    println!("moved {} to {}: a test game has it loaded; a later install removes it", proxy.display(), aside.display());
    Ok(())
}

/// Removes retired and staged `version.dll` files in the game folder `root`
/// that no game has loaded any more.
fn remove_old_proxies(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name.starts_with(OLD_PROXY) || name.starts_with(eu4_harmony_folders::NEW_PROXY_PREFIX)) && fs::remove_file(entry.path()).is_ok() {
            println!("removed {}", entry.path().display());
        }
    }
}

fn create_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))
}

fn copy(from: &Path, to: &Path) -> Result<()> {
    fs::copy(from, to).map(drop).map_err(|e| format!("cannot copy {} to {}: {e}", from.display(), to.display()))
}

fn rename(from: &Path, to: &Path) -> Result<()> {
    fs::rename(from, to).map_err(|e| format!("cannot move {} to {}: {e}", from.display(), to.display()))
}

fn remove_file(path: &Path) -> Result<()> {
    fs::remove_file(path).map_err(|e| format!("cannot remove {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::FreeLibrary,
        System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_AS_IMAGE_RESOURCE},
    };

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("eu4h-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A build output whose proxy is Windows' own `version.dll` with
    /// `extra` and our mark after its image, so that it loads and is ours.
    fn build_output(dir: &Path, extra: &[u8]) {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("version.dll");
        let mut proxy = fs::read(system).unwrap();
        proxy.extend_from_slice(extra);
        proxy.extend_from_slice(b"eu4_harmony_bootstrap");
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("version.dll"), proxy).unwrap();
        fs::write(dir.join("eu4_harmony_core.dll"), extra).unwrap();
        fs::write(dir.join("eu4_harmony_crash_dumps.dll"), extra).unwrap();
        fs::write(dir.join("eu4-harmony.exe"), extra).unwrap();
    }

    /// The game folder's `version.dll` mapped as a loaded DLL is, as a test
    /// game holds it.
    fn load(path: &Path) -> *mut std::ffi::c_void {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_AS_IMAGE_RESOURCE) };
        assert!(!module.is_null(), "cannot load {}", path.display());
        module
    }

    fn bundled_fonts(dir: &Path, tag: &[u8]) {
        fs::create_dir_all(dir).unwrap();
        for (name, _) in BUNDLED_FONTS {
            let mut bytes = tag.to_vec();
            bytes.extend_from_slice(name.as_bytes());
            fs::write(dir.join(name), bytes).unwrap();
        }
    }

    #[test]
    fn packages_keep_framework_and_cli_separate_and_preserve_release_metadata() {
        let dir = scratch("packages");
        let from = dir.join("build");
        let fonts = dir.join("fonts");
        let out = dir.join("dist");
        build_output(&from, b"release bytes");
        bundled_fonts(&fonts, b"font:");
        create_dir(&out.join("framework")).unwrap();
        fs::write(out.join("framework").join("dev.toml"), "obsolete").unwrap();
        fs::write(out.join("release.json"), "metadata").unwrap();
        pack_from(&from, &fonts, &out, "0.2.0").unwrap();
        assert!(!out.join("framework").join("dev.toml").exists());
        assert!(!out.join("framework").join("eu4-harmony.exe").exists());
        assert!(!out.join("framework").join("eu4-harmony").join("eu4-harmony.exe").exists());
        assert!(!out.join("cli").join("version.dll").exists());
        assert!(!out.join("cli").join("eu4-harmony").exists());
        assert_eq!(fs::read(out.join("cli").join("eu4-harmony.exe")).unwrap(), b"release bytes");
        assert_eq!(fs::read_to_string(out.join("release.json")).unwrap(), "metadata");
        let (framework, cli) = crate::release::artifact_names("0.2.0");
        let fw_entries = framework_entries(&from, &fonts);
        assert!(
            fw_entries.iter().all(|(_, rel)| !rel.to_ascii_lowercase().ends_with(".exe")),
            "the framework package and Workshop item must hold no executable"
        );
        let cli_entries = [(from.join(TOOL.0), TOOL.1)];
        verify_archive(&out.join(&framework), &fw_entries).unwrap();
        verify_archive(&out.join(&cli), &cli_entries).unwrap();
        fs::write(from.join("eu4-harmony.exe"), b"changed").unwrap();
        assert!(verify_archive(&out.join(cli), &cli_entries).unwrap_err().contains("differs from"));
        fs::remove_file(from.join("eu4-harmony.exe")).unwrap();
        assert!(pack_from(&from, &fonts, &out, "0.2.0").unwrap_err().contains("missing or empty"));
        assert!(out.join(&framework).is_file(), "missing input does not delete a previous package");
        fs::write(from.join("eu4-harmony.exe"), b"release bytes").unwrap();
        fs::remove_file(fonts.join(BUNDLED_FONTS[0].0)).unwrap();
        assert!(pack_from(&from, &fonts, &out, "0.2.0").unwrap_err().contains("missing or empty"));
        fs::remove_dir_all(dir).unwrap();
    }

    /// While a test game has the proxy loaded, an install of the same proxy
    /// leaves it alone, one of another moves it aside, and a later install
    /// removes it once no game has it.
    #[test]
    fn installs_beside_a_loaded_proxy() {
        let dir = scratch("loaded");
        let (first, second, fonts, root) = (dir.join("first"), dir.join("second"), dir.join("fonts"), dir.join("game"));
        build_output(&first, b"first");
        build_output(&second, b"second");
        bundled_fonts(&fonts, b"ttf:");
        fs::create_dir_all(root.join("eu4-harmony").join("fonts")).unwrap();
        let obsolete_license = root.join("eu4-harmony").join("fonts").join("LICENSE-HarmonySerifSC.txt");
        fs::write(&obsolete_license, b"obsolete").unwrap();
        let options = dir.join("no-dev.toml");
        install_from(&first, &fonts, &options, &root).unwrap();
        assert!(!obsolete_license.exists(), "obsolete HarmonySerifSC license is removed on install");
        for (name, to) in BUNDLED_FONTS {
            assert_eq!(fs::read(root.join(to)).unwrap(), fs::read(fonts.join(name)).unwrap());
        }

        let module = load(&root.join("version.dll"));
        assert!(fs::remove_file(root.join("version.dll")).is_err(), "a loaded DLL cannot be removed");
        install_from(&first, &fonts, &options, &root).unwrap();
        install_from(&second, &fonts, &options, &root).unwrap();
        assert_eq!(fs::read(root.join("version.dll")).unwrap(), fs::read(second.join("version.dll")).unwrap());
        assert_eq!(fs::read(root.join("eu4-harmony").join("eu4_harmony_core.dll")).unwrap(), b"second");
        let old = || fs::read_dir(&root).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(OLD_PROXY)).count();
        assert_eq!(old(), 1, "the loaded proxy waits aside");
        remove_old_proxies(&root);
        assert_eq!(old(), 1, "it stays while loaded");

        unsafe { FreeLibrary(module) };
        remove_old_proxies(&root);
        assert_eq!(old(), 0, "a later install removes it");
        assert!(!root.join(KEPT_PROXY).exists(), "our own proxy is not kept as a foreign one");
        assert!(!root.join(TOOL.1).exists(), "the command line tool is not installed");
        let _ = fs::remove_dir_all(dir);
    }

    /// Patches the UTF-16LE `ProductName` inside a copy of System32's
    /// `version.dll` for testing peer-loader coexistence during install/uninstall.
    fn peer_dll(product_name: &str, tag: &[u8]) -> Vec<u8> {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("version.dll");
        let mut bytes = fs::read(&system).unwrap();
        let original = eu4_harmony_folders::peer_loaders::read_product_name(&system).unwrap();
        let orig_u16: Vec<u16> = original.encode_utf16().collect();
        let orig_bytes: Vec<u8> = orig_u16.iter().flat_map(|u| u.to_le_bytes()).collect();
        let new_u16: Vec<u16> = product_name.encode_utf16().collect();
        let pos = bytes.windows(orig_bytes.len()).position(|w| w == orig_bytes.as_slice()).unwrap();
        for i in 0..orig_u16.len() {
            let unit = new_u16.get(i).copied().unwrap_or(0);
            bytes[pos + i * 2..pos + i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        bytes.extend_from_slice(tag);
        bytes
    }

    #[test]
    fn install_renames_peer_loader_by_product_name_and_uninstall_cleans_only_harmony() {
        let dir = scratch("peer-coexist");
        let (out, fonts, root) = (dir.join("out"), dir.join("fonts"), dir.join("game"));
        build_output(&out, b"harmony");
        bundled_fonts(&fonts, b"ttf:");
        fs::create_dir_all(&root).unwrap();
        let options = dir.join("no-dev.toml");

        // Pre-existing peer loader with ProductName "Alpha" is renamed to version.dll.alpha.
        let alpha_v1 = peer_dll("Alpha", b"v1");
        fs::write(root.join("version.dll"), &alpha_v1).unwrap();
        install_from(&out, &fonts, &options, &root).unwrap();
        assert_eq!(fs::read(root.join("version.dll.alpha")).unwrap(), alpha_v1);
        assert!(ours(&root.join("version.dll")));
        assert!(!root.join(KEPT_PROXY).exists());

        // Switching back to Alpha v2 and re-installing replaces the older version.dll.alpha.
        let alpha_v2 = peer_dll("Alpha", b"v2");
        fs::write(root.join("version.dll"), &alpha_v2).unwrap();
        install_from(&out, &fonts, &options, &root).unwrap();
        assert_eq!(fs::read(root.join("version.dll.alpha")).unwrap(), alpha_v2);

        // When Alpha is active and Harmony is renamed to version.dll.harmony,
        // uninstall removes Harmony's backup and folder while leaving Alpha intact.
        let peer = eu4_harmony_folders::peer_loaders::discover(&root).pop().unwrap();
        eu4_harmony_folders::peer_loaders::swap_to_peer(&root, &peer).unwrap();
        assert!(root.join("version.dll.harmony").is_file());
        uninstall_in(&root).unwrap();
        assert!(!root.join("version.dll.harmony").exists());
        assert!(!root.join("eu4-harmony").exists());
        assert_eq!(fs::read(root.join("version.dll")).unwrap(), alpha_v2);
        let _ = fs::remove_dir_all(dir);
    }
}
