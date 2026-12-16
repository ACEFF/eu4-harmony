//! Links a standard Windows `VS_VERSION_INFO` resource into `eu4-harmony.exe`.
use std::env;

fn main() {
    let pkg_version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    eu4_harmony_winres::emit_bin(
        "eu4-harmony",
        &eu4_harmony_winres::VersionInfo::harmony(&pkg_version, "Harmony CLI for Europa Universalis IV", "eu4-harmony.exe"),
    );
}
