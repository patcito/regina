//! The "update available" check for the Arch/AUR installs (and the others):
//! it asks GitHub for the newest release and says whether it is newer than the
//! one running. It installs nothing: the person updates with their package
//! manager, and [`install_hint`] says how.
//!
//! Pure except for [`fetch_latest`], the one `curl` call.

use std::process::{Command, Stdio};

/// The releases API, unless `REGINA_RELEASES_API` or the caller says otherwise.
pub const LATEST_URL: &str = "https://api.github.com/repos/patcito/regina/releases/latest";

/// The newest release as the release page lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// `v0.1.32`, as GitHub tags it.
    pub tag: String,
    /// The tag without its leading `v`: `0.1.32`.
    pub version: String,
    /// The release page.
    pub url: String,
    /// The release notes.
    pub notes: String,
}

/// The newest release in GitHub's `releases/latest` JSON. None when it is a
/// draft or a pre-release (not for people), or is not a release at all.
pub fn parse_latest(json: &str) -> Option<Release> {
    let release: serde_json::Value = serde_json::from_str(json).ok()?;
    let flag = |name: &str| release.get(name).and_then(serde_json::Value::as_bool).unwrap_or(false);
    if flag("draft") || flag("prerelease") {
        return None;
    }
    let tag = release.get("tag_name").and_then(serde_json::Value::as_str)?.trim().to_owned();
    if tag.is_empty() {
        return None;
    }
    let text = |name: &str| release.get(name).and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
    let version = tag.strip_prefix('v').unwrap_or(&tag).to_owned();
    Some(Release { tag, version, url: text("html_url"), notes: text("body") })
}

/// The numbered parts of a release: no leading `v`, no `-suffix` (`0.1.32-dev`
/// is `0.1.32`). None for anything that is not a dotted version.
fn numbers(version: &str) -> Option<Vec<u64>> {
    let version = version.trim();
    let core = version.strip_prefix('v').unwrap_or(version);
    let core = core.split('-').next().unwrap_or_default();
    let parts: Vec<u64> = core.split('.').map(|part| part.parse().ok()).collect::<Option<_>>()?;
    (!parts.is_empty()).then_some(parts)
}

/// Whether `latest` is a newer release than `current`. A pre-release of the
/// same number is not newer (`0.1.32-dev` is `0.1.32` here), and a version that
/// is not dotted numbers (`garbage`) is never newer.
pub fn is_newer(current: &str, latest: &str) -> bool {
    let (Some(current), Some(latest)) = (numbers(current), numbers(latest)) else { return false };
    let part = |parts: &[u64], at: usize| parts.get(at).copied().unwrap_or(0);
    for at in 0..current.len().max(latest.len()) {
        match part(&latest, at).cmp(&part(&current, at)) {
            std::cmp::Ordering::Greater => return true,
            std::cmp::Ordering::Less => return false,
            std::cmp::Ordering::Equal => {}
        }
    }
    false
}

/// How people on `os` get the newer release: their package manager, or the
/// release page.
pub fn install_hint(os: &str) -> String {
    match os.trim().to_ascii_lowercase().as_str() {
        "linux" => "yay -Syu regina-app regina-core (or your AUR helper)".into(),
        "macos" => "brew upgrade regina".into(),
        "windows" => "download the new installer from the release page".into(),
        _ => "see the release page".into(),
    }
}

/// The API to ask: `REGINA_RELEASES_API` when it is set (a test server, a
/// mirror), else `api`, else [`LATEST_URL`].
fn endpoint(api: &str) -> String {
    if let Some(url) = std::env::var_os("REGINA_RELEASES_API") {
        let url = url.to_string_lossy().trim().to_owned();
        if !url.is_empty() {
            return url;
        }
    }
    let api = api.trim();
    if api.is_empty() { LATEST_URL.into() } else { api.into() }
}

/// The newest release `curl` reads from `api`. Ok(None): the answer is not a
/// release for people (a draft, a pre-release). Err: why it could not be asked.
pub fn fetch_latest(api: &str) -> Result<Option<Release>, String> {
    let out = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "10",
            "-H",
            "Accept: application/vnd.github+json",
            "-H",
            "User-Agent: regina-app",
        ])
        .arg(endpoint(api))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if err.is_empty() { "the release check failed".into() } else { err });
    }
    Ok(parse_latest(&String::from_utf8_lossy(&out.stdout)))
}

/// The newest release, when it is newer than `current`. None: up to date (or
/// nothing for people to install).
pub fn check(current: &str, api: &str) -> Result<Option<Release>, String> {
    Ok(fetch_latest(api)?.filter(|release| is_newer(current, &release.version)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = r#"{
        "tag_name": "v0.1.32",
        "html_url": "https://github.com/patcito/regina/releases/tag/v0.1.32",
        "body": "pane titles, and a fix for the switcher",
        "draft": false,
        "prerelease": false,
        "assets": [{"name": "regina-app-0.1.32.tar.gz"}]
    }"#;

    #[test]
    fn a_release_is_its_tag_version_page_and_notes() {
        let release = parse_latest(RELEASE).expect("a release");
        assert_eq!(release.tag, "v0.1.32");
        assert_eq!(release.version, "0.1.32");
        assert_eq!(release.url, "https://github.com/patcito/regina/releases/tag/v0.1.32");
        assert_eq!(release.notes, "pane titles, and a fix for the switcher");
        // A tag without the `v`, a release without notes.
        let plain = parse_latest(r#"{"tag_name":"0.2.0","html_url":"https://example/0.2.0"}"#).unwrap();
        assert_eq!((plain.version.as_str(), plain.notes.as_str()), ("0.2.0", ""));
    }

    #[test]
    fn drafts_and_prereleases_are_not_for_people() {
        for hidden in [
            r#"{"tag_name":"v0.2.0","html_url":"https://example","draft":true}"#,
            r#"{"tag_name":"v0.2.0","html_url":"https://example","prerelease":true}"#,
            r#"{"tag_name":"v0.2.0","prerelease":true,"draft":false}"#,
        ] {
            assert_eq!(parse_latest(hidden), None, "{hidden}");
        }
        // Not a release, and not JSON at all.
        for garbage in
            ["", "{}", r#"{"html_url":"https://example"}"#, r#"{"tag_name":""}"#, "<html>rate limited</html>"]
        {
            assert_eq!(parse_latest(garbage), None, "{garbage}");
        }
    }

    #[test]
    fn a_release_is_newer_only_when_its_numbers_are() {
        let newer = [
            ("0.1.31", "0.1.32"),
            ("0.1.99", "0.2.0"),
            ("0.1.31", "v0.1.32"),
            ("v0.1.31", "0.1.32"),
            ("0.1.31", "0.1.32-dev"),
            ("0.1.32", "0.1.33-beta.2"),
            ("0.1", "0.1.1"),
            ("0.1.9", "0.2"),
        ];
        for (current, latest) in newer {
            assert!(is_newer(current, latest), "{current} -> {latest}");
        }
        let same = [
            ("0.1.31", "0.1.31"),
            ("0.1.31", "v0.1.31"),
            ("v0.1.32", "0.1.32-dev"),
            ("0.1.32-dev", "0.1.32"),
            ("0.1.32", "0.1.32"),
            ("0.1.32", "0.1.32-1"),
            ("0.1", "0.1.0"),
        ];
        for (current, latest) in same {
            assert!(!is_newer(current, latest), "{current} -> {latest}");
        }
        let older = [("0.1.32", "0.1.31"), ("0.2.0", "0.1.99"), ("0.1.32", "v0.1.31")];
        for (current, latest) in older {
            assert!(!is_newer(current, latest), "{current} -> {latest}");
        }
        let garbage =
            [("garbage", "0.1.32"), ("0.1.32", "garbage"), ("0.1.32", ""), ("", "0.1.32"), ("0.1.x", "0.1.33")];
        for (current, latest) in garbage {
            assert!(!is_newer(current, latest), "{current:?} -> {latest:?}");
        }
    }

    #[test]
    fn the_hint_names_the_package_manager() {
        assert_eq!(install_hint("linux"), "yay -Syu regina-app regina-core (or your AUR helper)");
        assert_eq!(install_hint("macos"), "brew upgrade regina");
        assert_eq!(install_hint("windows"), "download the new installer from the release page");
        assert_eq!(install_hint("freebsd"), "see the release page");
        assert_eq!(install_hint(""), "see the release page");
    }

    /// Answers one request with `body`, then stops. Returns the handle and the
    /// url to ask.
    fn serve_once(body: &str) -> (std::thread::JoinHandle<()>, String) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let url = format!("http://{}/releases/latest", listener.local_addr().unwrap());
        let body = body.to_owned();
        let handle = std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let mut request = [0u8; 2048];
            let _ = stream.read(&mut request);
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
            let _ = stream.flush();
        });
        (handle, url)
    }

    fn curl_present() -> bool {
        Command::new("curl").arg("--version").stdin(Stdio::null()).output().is_ok_and(|out| out.status.success())
    }

    #[test]
    fn check_asks_the_api_and_answers_only_a_newer_release() {
        if !curl_present() {
            return;
        }
        for (current, expected) in [("0.1.31", Some("0.1.32")), ("0.1.32", None), ("v0.2.0", None)] {
            let (server, url) = serve_once(RELEASE);
            let release = check(current, &url).unwrap_or_else(|e| panic!("{current}: {e}"));
            assert_eq!(release.map(|release| release.version), expected.map(str::to_owned), "{current}");
            server.join().unwrap();
        }
    }

    #[test]
    fn a_failed_check_says_why() {
        if !curl_present() {
            return;
        }
        // Nothing listens there: curl fails, and its reason comes back.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/releases/latest", listener.local_addr().unwrap());
        drop(listener);
        let err = check("0.1.31", &url).unwrap_err();
        assert!(err.contains("curl"), "{err}");
        // A port that is not there at all.
        assert!(fetch_latest("file:///nonexistent/release.json").is_err());
    }
}
