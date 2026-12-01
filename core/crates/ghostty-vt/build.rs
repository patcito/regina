//! Builds libghostty-vt from the pinned Ghostty submodule with Zig.

use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    // `prebuilt` (the mobile apps) links a library built ahead of time. A Windows
    // target has none of its own: unless GHOSTTY_VT_LIB_DIR names one, it is built
    // from the submodule below, as the desktop app does (Zig finds the MSVC
    // libc on a Windows machine, which a cross-build from Linux does not have).
    let windows_target = std::env::var("TARGET").is_ok_and(|t| t.contains("windows"));
    if std::env::var_os("CARGO_FEATURE_PREBUILT").is_some()
        && !(windows_target && std::env::var_os("GHOSTTY_VT_LIB_DIR").is_none())
    {
        return prebuilt(&manifest);
    }
    let src = manifest
        .join("../../vendor/ghostty")
        .canonicalize()
        .expect("vendor/ghostty missing: run `git submodule update --init --depth 1`");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    for path in ["src", "build.zig", "build.zig.zon", "include"] {
        println!("cargo:rerun-if-changed={}", src.join(path).display());
    }
    let zon = std::fs::read_to_string(src.join("build.zig.zon")).expect("cannot read vendor/ghostty/build.zig.zon");
    let version = zon
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == ".version").then_some(value.trim())
        })
        .and_then(|value| value.strip_prefix('"')?.split_once('"'))
        .map(|(version, _)| version)
        .filter(|version| !version.is_empty())
        .expect("expected .version in vendor/ghostty/build.zig.zon");
    println!("cargo:rustc-env=GHOSTTY_VERSION={version}");
    println!("cargo:rerun-if-env-changed=ZIG");

    let (target, host) = (std::env::var("TARGET").unwrap(), std::env::var("HOST").unwrap());
    let windows = target.contains("windows");
    let mut zig = PathBuf::from(std::env::var("ZIG").unwrap_or_else(|_| "zig".into()));
    // Zig on Windows fails starting its helpers when PATH holds certain links
    // (the folder junctions some installers make): it only
    // needs Windows itself and its own folder.
    let mut clean_path = None;
    if cfg!(windows) {
        zig = which(&zig).unwrap_or_else(|| panic!("{zig:?} not found on PATH (Zig 0.16 required; or set ZIG)"));
        let root = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()));
        clean_path =
            Some(std::env::join_paths([zig.parent().unwrap().to_path_buf(), root.join("System32"), root]).unwrap());
    }
    let mut build = Command::new(&zig);
    // Baseline CPU, never this machine's: rgn is copied to other machines
    // (releases, `rgn machine add`), whose CPUs may lack this one's features.
    build.current_dir(&src).args(["build", "-Demit-lib-vt", "-Doptimize=ReleaseFast", "-Dcpu=baseline"]);
    if let Some(path) = clean_path {
        build.env("PATH", path);
    }
    // Only the static library is linked. Ghostty builds the xcframework whenever
    // it finds xcodebuild, and with only the Command Line Tools installed
    // /usr/bin/xcodebuild exists but fails.
    if target.contains("apple") {
        build.arg("-Demit-xcframework=false");
    }
    // Building for another target than this machine (the static musl Linux
    // release), or for Windows (its libc must be named): Zig must build for it too.
    if target != host || windows {
        build.arg(format!("-Dtarget={}", zig_target(&target)));
    }
    let status = build
        .arg("--prefix")
        .arg(out.join("zig-out"))
        .arg("--cache-dir")
        .arg(out.join("zig-cache"))
        .status()
        .unwrap_or_else(|e| panic!("cannot run {zig:?} (Zig 0.16 required): {e}"));
    assert!(status.success(), "zig build of libghostty-vt failed: {status}");

    // Keep only the static archive in the search path so the linker can't pick
    // the shared one. On Windows (MSVC) the static one has its own name.
    let lib = out.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let name = if windows { "ghostty-vt-static.lib" } else { "libghostty-vt.a" };
    std::fs::copy(out.join("zig-out/lib").join(name), lib.join(name)).unwrap();
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static={}", if windows { "ghostty-vt-static" } else { "ghostty-vt" });
}

/// The `prebuilt` feature: link mobile/libs/<target>/lib/libghostty-vt.a, which
/// scripts/build-mobile-libs.sh cross-compiles from shared/vendor/ghostty, and
/// compile nothing. GHOSTTY_VT_LIB_DIR names another directory holding the
/// archive. The version is the one in that tree's build.zig.zon.
fn prebuilt(manifest: &std::path::Path) {
    println!("cargo:rerun-if-env-changed=GHOSTTY_VT_LIB_DIR");
    let target = std::env::var("TARGET").unwrap();
    let mobile = manifest.join("../../../mobile");
    let dir = match std::env::var_os("GHOSTTY_VT_LIB_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let name = match target.as_str() {
                "aarch64-linux-android" => "android-arm64",
                "x86_64-linux-android" => "android-x86_64",
                "aarch64-apple-ios" => "ios-arm64",
                "aarch64-apple-ios-sim" => "ios-sim-arm64",
                "aarch64-apple-darwin" => "macos-arm64",
                "x86_64-apple-darwin" => "macos-x86_64",
                "x86_64-unknown-linux-gnu" | "aarch64-unknown-linux-gnu" => "host",
                other => panic!("ghostty-vt (prebuilt): no mobile/libs directory for {other}; set GHOSTTY_VT_LIB_DIR"),
            };
            mobile.join("libs").join(name).join("lib")
        }
    };
    // A Windows archive (GHOSTTY_VT_LIB_DIR) is Zig's static library, named as on Windows.
    let windows = target.contains("windows");
    let (file, link) = if windows { ("ghostty-vt-static.lib", "ghostty-vt-static") } else { ("libghostty-vt.a", "ghostty-vt") };
    let archive = dir.join(file);
    println!("cargo:rerun-if-changed={}", archive.display());
    assert!(
        archive.is_file(),
        "ghostty-vt (prebuilt): {} is missing; build it with scripts/build-mobile-libs.sh (mobile/README.md)",
        archive.display()
    );
    let zon = manifest.join("../../../shared/vendor/ghostty/build.zig.zon");
    let version = std::fs::read_to_string(&zon)
        .ok()
        .and_then(|zon| {
            zon.lines().find_map(|line| {
                let (key, value) = line.split_once('=')?;
                (key.trim() == ".version").then(|| value.trim().trim_matches(|c| c == '"' || c == ',').to_string())
            })
        })
        .unwrap_or_else(|| "prebuilt".into());
    println!("cargo:rustc-env=GHOSTTY_VERSION={version}");
    println!("cargo:rustc-link-search=native={}", dir.display());
    println!("cargo:rustc-link-lib=static={link}");
}

/// Cargo's target triple as Zig names it: `x86_64-unknown-linux-musl` ->
/// `x86_64-linux-musl`, `aarch64-apple-darwin` -> `aarch64-macos`,
/// `x86_64-pc-windows-msvc` -> `x86_64-windows-msvc`.
fn zig_target(triple: &str) -> String {
    let arch = triple.split('-').next().unwrap_or("native");
    let os = if triple.contains("apple") {
        "macos"
    } else if triple.contains("windows") {
        "windows"
    } else {
        "linux"
    };
    let abi = ["musl", "gnu", "msvc"].into_iter().find(|abi| triple.ends_with(abi));
    abi.map_or(format!("{arch}-{os}"), |abi| format!("{arch}-{os}-{abi}"))
}

/// A program's full path, as the shell would find it.
fn which(program: &PathBuf) -> Option<PathBuf> {
    if program.components().count() > 1 {
        return Some(program.clone());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .flat_map(|dir| [dir.join(program), dir.join(program).with_extension("exe")])
        .find(|p| p.is_file())
}
