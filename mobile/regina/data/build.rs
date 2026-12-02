//! Writes app.contract's shapes into OUT_DIR/shapes.rs, so a field added to the
//! view is a compile error here rather than a record built one position off.
//!
//! Also bakes the release version into the binary as `REGINA_APP_VERSION`
//! (read by `setup::app_version` for the update notice). Exact runs cargo with
//! an environment of its own, so a variable set by the packaging script never
//! reached this crate (the binary of a package-linux build carried no version):
//! the build reads it where it already lives instead, the core's version that
//! `scripts/bump-version.sh` writes (the same number as the PKGBUILD pkgver). A
//! `REGINA_APP_VERSION` in the environment still wins. A checkout without the
//! core (a source tarball of the app alone) bakes nothing: the notice then asks
//! the package manager, or stays silent.

fn main() {
    contract::build_rust(std::path::Path::new("../app.contract")).expect("contract rust");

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
