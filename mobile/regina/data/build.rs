//! Writes app.contract's shapes into OUT_DIR/shapes.rs, so a field added to the
//! view is a compile error here rather than a record built one position off.
//!
//! Also bakes the release version into the binary as `REGINA_APP_VERSION`
//! (read by `setup::app_version` for the update notice). A `REGINA_APP_VERSION`
//! in the environment wins: package-linux and package-macos export it and it
//! does reach Exact's cargo (checked by behaviour: a binary built with 0.1.99
//! in the environment is up to date against a 0.1.40 release, the notice shows
//! no update). When it is not set (a build by hand, CI, an Arch build) the
//! version is read where it already lives, the core's Cargo.toml that
//! `scripts/bump-version.sh` writes (the PKGBUILD's pkgver), so the notice
//! still knows what it runs. A checkout without the core (a source tarball of
//! the app alone) bakes nothing: the notice then asks the package manager, or
//! stays silent.

fn main() {
    contract::build_rust(std::path::Path::new("../app.contract")).expect("contract rust");
    contract::build_module_rust(std::path::Path::new("../app.contract")).expect("module bindings");

    println!("cargo:rerun-if-env-changed=REGINA_APP_VERSION");
    let manifest = std::path::Path::new("../../../core/crates/herdr-core/Cargo.toml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let version = std::env::var("REGINA_APP_VERSION")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| std::fs::read_to_string(manifest).ok().and_then(|t| manifest_version(&t)));
    if let Some(v) = version {
        println!("cargo:rustc-env=REGINA_APP_VERSION={v}");
    }
}

/// The first `version = "x"` of a Cargo.toml (its `[package]` one comes first).
fn manifest_version(toml: &str) -> Option<String> {
    toml.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("version")?.trim_start().strip_prefix('=')?;
        let v = rest.trim().trim_matches('"').to_string();
        (!v.is_empty() && v.starts_with(|c: char| c.is_ascii_digit())).then_some(v)
    })
}
