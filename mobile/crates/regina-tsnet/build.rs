//! Locates prebuilt libregina_tsnet.a (produced by scripts/build-tsnet-libs.sh)
//! on Unix/mobile targets. On Windows, regina_tsnet.dll is loaded dynamically at
//! runtime via libloading so MSVC and MinGW CRTs never collide.

use std::path::PathBuf;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_regina_tsnet)");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=REGINA_TSNET_LIB_DIR");
    println!("cargo:rerun-if-env-changed=REGINA_TSNET_DISABLE");

    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        return;
    }

    if let Ok(disabled) = std::env::var("REGINA_TSNET_DISABLE") {
        let val = disabled.trim().to_ascii_lowercase();
        if matches!(val.as_str(), "1" | "true" | "yes") {
            return;
        }
    }

    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let target = std::env::var("TARGET").unwrap();

    let lib_dir = match std::env::var_os("REGINA_TSNET_LIB_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => {
            let Some(slice) = target_slice(&target) else {
                return;
            };
            // mobile/crates/regina-tsnet -> mobile/libs/<slice>/lib
            manifest.join("../../libs").join(slice).join("lib")
        }
    };

    let archive = lib_dir.join("libregina_tsnet.a");
    let shared = lib_dir.join("libregina_tsnet.so");

    // Emit rerun-if-changed ONLY for the single library file that actually exists
    // and is linked. Never record absent .a/.so paths in Cargo's .d dep-info, or
    // Exact's staleness checker treats the missing file as changed.
    let (link_kind, linked_path) = if target_os == "android" && shared.is_file() {
        // Go only supports -buildmode=c-shared on GOOS=android (needed for Bionic TLS).
        ("dylib", shared)
    } else if archive.is_file() {
        ("static", archive)
    } else if shared.is_file() {
        ("dylib", shared)
    } else {
        if lib_dir.is_dir()
            && lib_dir
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.contains('.'))
        {
            println!("cargo:rerun-if-changed={}", lib_dir.display());
        }
        return;
    };

    println!("cargo:rerun-if-changed={}", linked_path.display());
    println!("cargo:rustc-cfg=has_regina_tsnet");
    println!("cargo:rustc-link-search=native={}", lib_dir.display());
    println!("cargo:rustc-link-lib={link_kind}=regina_tsnet");

    match target_os.as_str() {
        "linux" => {
            println!("cargo:rustc-link-lib=pthread");
            println!("cargo:rustc-link-lib=dl");
            println!("cargo:rustc-link-lib=resolv");
        }
        "android" => {
            println!("cargo:rustc-link-lib=log");
        }
        "macos" | "ios" => {
            println!("cargo:rustc-link-lib=framework=Security");
            println!("cargo:rustc-link-lib=framework=CoreFoundation");
            println!("cargo:rustc-link-lib=framework=SystemConfiguration");
            println!("cargo:rustc-link-lib=resolv");
        }
        _ => {}
    }
}

fn target_slice(triple: &str) -> Option<&'static str> {
    match triple {
        "aarch64-linux-android" => Some("android-arm64"),
        "x86_64-linux-android" => Some("android-x86_64"),
        "aarch64-apple-ios" => Some("ios-arm64"),
        "aarch64-apple-ios-sim" => Some("ios-sim-arm64"),
        "aarch64-apple-darwin" => Some("macos-arm64"),
        "x86_64-apple-darwin" => Some("macos-x86_64"),
        "x86_64-unknown-linux-gnu" | "x86_64-unknown-linux-musl" => Some("linux-x86_64"),
        "aarch64-unknown-linux-gnu" | "aarch64-unknown-linux-musl" => Some("linux-arm64"),
        _ => None,
    }
}
