//! Links a standard Windows `VS_VERSION_INFO` resource into `eu4_harmony_crash_dumps.dll`.
use std::env;

fn main() {
    let pkg_version = env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    eu4_harmony_winres::emit_cdylib(&eu4_harmony_winres::VersionInfo::harmony(
        &pkg_version,
        "Harmony Crash Dump Handler for Europa Universalis IV",
        "eu4_harmony_crash_dumps.dll",
    ));
}
