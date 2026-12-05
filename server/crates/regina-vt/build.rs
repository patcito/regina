//! Exposes the pinned Ghostty version (shared/vendor/ghostty) as GHOSTTY_VERSION.

fn main() {
    let manifest = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let zon = manifest.join("../../../shared/vendor/ghostty/build.zig.zon");
    println!("cargo:rerun-if-changed={}", zon.display());
    let text = std::fs::read_to_string(&zon).unwrap_or_default();
    let version = text
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == ".version").then(|| v.trim().trim_end_matches(',').trim_matches('"').to_string())
        })
        .unwrap_or_else(|| "0.0.0".into());
    println!("cargo:rustc-env=GHOSTTY_VERSION={version}");
}
