//! Links the prebuilt libghostty-vt static library from mobile/libs/<target>/lib,
//! which scripts/build-mobile-libs.sh produces. Nothing is compiled here: the
//! mobile toolchains (Exact's iOS and Android builds) only have to link a `.a`.
//!
//! REGINA_GHOSTTY_VT_LIB_DIR overrides the directory (it must hold
//! libghostty-vt.a). A target this crate has no library name for (wasm32, a web
//! host) builds without the library and `Terminal::new` returns
//! `Error::Unavailable`, so an app that also has a web host still compiles.

use std::path::PathBuf;

/// The mobile/libs directory name for a Rust target triple.
fn lib_name(target: &str) -> Option<&'static str> {
    Some(match target {
        "aarch64-linux-android" => "android-arm64",
        "x86_64-linux-android" => "android-x86_64",
        "aarch64-apple-ios" => "ios-arm64",
        "aarch64-apple-ios-sim" => "ios-sim-arm64",
        // The build machine: Exact bakes `query` answers at build time and the
        // tests run here. scripts/build-mobile-libs.sh --target host builds it.
        "x86_64-unknown-linux-gnu" | "aarch64-unknown-linux-gnu" => "host",
        _ => return None,
    })
}

fn main() {
    println!("cargo:rustc-check-cfg=cfg(regina_vt_linked)");
    println!("cargo:rerun-if-env-changed=REGINA_GHOSTTY_VT_LIB_DIR");
    let target = std::env::var("TARGET").expect("TARGET");
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));

    let dir = match std::env::var_os("REGINA_GHOSTTY_VT_LIB_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => match lib_name(&target) {
            Some(name) => manifest.join("../../libs").join(name).join("lib"),
            None => {
                println!(
                    "cargo:warning=regina-vt: no libghostty-vt for {target}; Terminal::new will return Error::Unavailable"
                );
                return;
            }
        },
    };
    let archive = dir.join("libghostty-vt.a");
    println!("cargo:rerun-if-changed={}", archive.display());
    if !archive.is_file() {
        let hint = lib_name(&target).unwrap_or("<target>");
        panic!(
            "regina-vt: {} is missing. Build it with scripts/build-mobile-libs.sh --target {hint} \
             (see mobile/README.md), or set REGINA_GHOSTTY_VT_LIB_DIR.",
            archive.display()
        );
    }
    // Only the static archive is linked; the .so/.dylib beside it are for
    // nothing but ad-hoc host checks, so they never reach an app.
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");
    println!("cargo:rustc-cfg=regina_vt_linked");
}
