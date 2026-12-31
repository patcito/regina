//! Writes app.contract's shapes into OUT_DIR/shapes.rs, so a field added to the
//! view is a compile error here rather than a record built one position off.
//!
//! Also bakes the release version into the binary as `REGINA_APP_VERSION`
//! (read by `setup::app_version` for the update notice).

fn main() {
    let app_contract = std::path::Path::new("../app.contract");
    let graph = contract::source_graph(app_contract);
    for src in &graph.sources {
        println!("cargo:rerun-if-changed={}", src.path.display());
    }
    println!("cargo:rerun-if-changed=../app.contract");
    println!("cargo:rerun-if-changed=../terminal.contract");
    println!("cargo:rerun-if-changed=../app.json");
    let (plan, call_records) = contract::compile_path_for_rust(app_contract)
        .unwrap_or_else(|errs| panic!("compile app.contract for rust shapes:\n{}", contract::format_compile_errors(&errs)));
    let shapes = contract::rust(&plan, &call_records).expect("generate rust shapes");
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out_dir.join("shapes.rs"), shapes).expect("write shapes.rs");

    println!("cargo:rerun-if-env-changed=REGINA_APP_VERSION");
    let manifest = std::path::Path::new("../../../server/Cargo.toml");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let version = std::env::var("REGINA_APP_VERSION")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .or_else(|| std::fs::read_to_string(manifest).ok().and_then(|t| manifest_version(&t)));
    if let Some(v) = version {
        println!("cargo:rustc-env=REGINA_APP_VERSION={v}");
    }
    git_sha();
}

/// The commit the app is built from, as `REGINA_GIT_SHA` (the device log's
/// first line names it). A `REGINA_GIT_SHA` in the environment wins; a build
/// outside a git checkout bakes nothing (the line says `unknown`).
fn git_sha() {
    println!("cargo:rerun-if-env-changed=REGINA_GIT_SHA");
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let sha = std::env::var("REGINA_GIT_SHA").ok().filter(|s| !s.trim().is_empty()).or_else(|| {
        let sha = git(&["rev-parse", "--short=10", "HEAD"])?;
        let dirty = git(&["status", "--porcelain", "--untracked-files=no"]).is_some();
        Some(if dirty { format!("{sha}-dirty") } else { sha })
    });
    for path in ["HEAD", "packed-refs"] {
        if let Some(p) = git(&["rev-parse", "--git-path", path]) {
            println!("cargo:rerun-if-changed={p}");
        }
    }
    if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"]).and_then(|r| git(&["rev-parse", "--git-path", &r])) {
        println!("cargo:rerun-if-changed={r}");
    }
    if let Some(sha) = sha {
        println!("cargo:rustc-env=REGINA_GIT_SHA={sha}");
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
