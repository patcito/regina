use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

static N: AtomicU32 = AtomicU32::new(0);

/// A scratch home folder, removed when dropped.
struct Home(PathBuf);

impl Home {
    fn new() -> Home {
        let p = std::env::temp_dir().join(format!("rgn-agent-theme-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Home(std::fs::canonicalize(&p).unwrap())
    }
    fn env(&self) -> Env {
        Env { home: self.0.clone(), xdg_config: None, claude_dir: None, codex_home: None, grok_home: None }
    }
    fn put(&self, rel: &str, text: &str) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, text).unwrap();
        p
    }
    fn dir(&self, rel: &str) {
        std::fs::create_dir_all(self.0.join(rel)).unwrap();
    }
    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.0.join(rel)).unwrap()
    }
    fn state(&self) -> PathBuf {
        self.0.join("state.json")
    }
    fn apply(&self, want: Want) -> Vec<Outcome> {
        apply(&self.env(), want, &self.state())
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const LIGHT: Want = Want::Scheme(Scheme::Light);
const DARK: Want = Want::Scheme(Scheme::Dark);

fn of<'a>(out: &'a [Outcome], agent: &str) -> &'a Outcome {
    out.iter().find(|o| o.agent == agent).unwrap()
}

const CLAUDE: &str = "{\n  \"numStartups\": 12,\n  \"theme\": \"dark\",\n  \"projects\": {\n    \"/w\": {\n      \"theme\": \"x\"\n    }\n  }\n}";

#[test]
fn claude_goes_to_auto_once_and_back() {
    let h = Home::new();
    h.dir(".claude");
    h.put(".claude.json", CLAUDE);
    let out = h.apply(LIGHT);
    let o = of(&out, "claude");
    assert_eq!((o.status, o.value.as_deref(), o.live), ("set", Some("auto"), true), "{o:?}");
    assert_eq!(h.read(".claude.json"), CLAUDE.replace("\"theme\": \"dark\"", "\"theme\": \"auto\""), "only the one value changed");
    // Auto follows the terminal: a flip writes nothing.
    assert_eq!(of(&h.apply(DARK), "claude").status, "already");
    assert_eq!(of(&h.apply(Want::Restore), "claude").status, "restored");
    assert_eq!(h.read(".claude.json"), CLAUDE, "byte for byte as before");
    assert_eq!(of(&h.apply(Want::Restore), "claude").status, "unchanged", "nothing left to restore");
}

#[test]
fn claude_without_a_theme_gets_one_and_loses_it_again() {
    let h = Home::new();
    h.dir(".claude");
    let orig = "{\n  \"numStartups\": 1,\n  \"userID\": \"u\"\n}\n";
    h.put(".claude.json", orig);
    assert_eq!(of(&h.apply(DARK), "claude").status, "set");
    assert_eq!(h.read(".claude.json"), "{\n  \"theme\": \"auto\",\n  \"numStartups\": 1,\n  \"userID\": \"u\"\n}\n");
    h.apply(Want::Restore);
    assert_eq!(h.read(".claude.json"), orig);
}

#[test]
fn claude_colour_blind_themes_switch_light_and_dark() {
    let h = Home::new();
    h.dir(".claude");
    h.put(".claude.json", "{\"theme\":\"dark-daltonized\"}");
    let o = h.apply(LIGHT);
    assert_eq!((of(&o, "claude").status, of(&o, "claude").live), ("set", false), "only new sessions");
    assert_eq!(h.read(".claude.json"), "{\"theme\":\"light-daltonized\"}");
    h.apply(DARK);
    assert_eq!(h.read(".claude.json"), "{\"theme\":\"dark-daltonized\"}");
    h.apply(LIGHT);
    h.apply(Want::Restore);
    assert_eq!(h.read(".claude.json"), "{\"theme\":\"dark-daltonized\"}", "the value before the first write");
    h.put(".claude.json", "{\"theme\":\"light-ansi\"}");
    h.apply(DARK);
    assert_eq!(h.read(".claude.json"), "{\"theme\":\"dark-ansi\"}");
}

#[test]
fn a_value_the_user_changed_or_chose_is_left_alone() {
    let h = Home::new();
    h.dir(".claude");
    h.put(".claude.json", "{\"theme\":\"dark\"}");
    h.apply(LIGHT);
    // The user picks Dark in /theme after Regina wrote auto.
    h.put(".claude.json", "{\"theme\":\"dark\"}");
    let o = h.apply(LIGHT);
    assert_eq!(of(&o, "claude").status, "kept");
    assert_eq!(h.read(".claude.json"), "{\"theme\":\"dark\"}");
    assert_eq!(of(&h.apply(DARK), "claude").status, "kept", "and stays left alone");
    assert_eq!(of(&h.apply(Want::Restore), "claude").status, "kept");
    assert_eq!(h.read(".claude.json"), "{\"theme\":\"dark\"}");
    // Turned on again, Regina starts over.
    assert_eq!(of(&h.apply(LIGHT), "claude").status, "set");
    // A theme Regina does not know is never touched.
    h.put(".claude.json", "{\"theme\":\"custom:mine\"}");
    h.apply(Want::Restore);
    assert_eq!(of(&h.apply(LIGHT), "claude").status, "kept");
    assert_eq!(h.read(".claude.json"), "{\"theme\":\"custom:mine\"}");
}

const OPENCODE: &str = "{\n  // my setup\n  \"$schema\": \"https://opencode.ai/v2/cli.json\",\n  \"theme\": {\n    \"name\": \"tokyonight\", /* pinned */\n    \"mode\": \"dark\",\n  },\n}\n";

#[test]
fn opencode_dark_or_light_mode_becomes_system_comments_kept() {
    let h = Home::new();
    h.put(".config/opencode/cli.json", OPENCODE);
    let o = h.apply(LIGHT);
    assert_eq!((of(&o, "opencode").status, of(&o, "opencode").live), ("set", true));
    assert_eq!(h.read(".config/opencode/cli.json"), OPENCODE.replace("\"mode\": \"dark\"", "\"mode\": \"system\""));
    h.apply(Want::Restore);
    assert_eq!(h.read(".config/opencode/cli.json"), OPENCODE);
}

#[test]
fn opencode_follows_by_default_and_xdg_is_honoured() {
    let h = Home::new();
    h.dir(".config/opencode");
    let o = h.apply(LIGHT);
    assert_eq!(of(&o, "opencode").status, "follows");
    assert!(!h.0.join(".config/opencode/cli.json").exists(), "no file is made");
    let mut env = h.env();
    env.xdg_config = Some(h.0.join("xdg"));
    h.put("xdg/opencode/cli.json", "{\"theme\":{\"mode\":\"light\"}}");
    apply(&env, DARK, &h.state());
    assert_eq!(h.read("xdg/opencode/cli.json"), "{\"theme\":{\"mode\":\"system\"}}");
}

#[test]
fn agy_gets_adaptive_in_a_file_it_did_not_have() {
    let h = Home::new();
    h.dir(".gemini/antigravity-cli");
    let o = h.apply(DARK);
    assert_eq!((of(&o, "agy").status, of(&o, "agy").value.as_deref()), ("set", Some("adaptive")));
    let f = h.0.join(".gemini/antigravity-cli/settings.json");
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\n  \"colorScheme\": \"adaptive\"\n}\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
    }
    h.apply(Want::Restore);
    assert!(!f.exists(), "the file Regina made is removed");
    // An existing file keeps its other keys and its mode.
    let orig = "{\n  \"model\": \"x\",\n  \"colorScheme\": \"default\"\n}\n";
    h.put(".gemini/antigravity-cli/settings.json", orig);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    h.apply(LIGHT);
    assert_eq!(h.read(".gemini/antigravity-cli/settings.json"), orig.replace("\"default\"", "\"adaptive\""));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o644, "mode kept");
    }
    h.apply(Want::Restore);
    assert_eq!(h.read(".gemini/antigravity-cli/settings.json"), orig);
}

const GROK: &str = "# my grok\nmodel = \"grok-4\"\n\n[ui]\n# picked in /theme\ntheme = \"groknight\"   # dark\nauto_light_theme = \"one-light\"\n";

#[test]
fn grok_switches_its_theme_with_its_own_light_pick() {
    let h = Home::new();
    h.put(".grok/config.toml", GROK);
    let o = h.apply(LIGHT);
    assert_eq!((of(&o, "grok").status, of(&o, "grok").live), ("set", false), "{o:?}");
    assert_eq!(h.read(".grok/config.toml"), GROK.replace("theme = \"groknight\"", "theme = \"one-light\""));
    h.apply(DARK);
    assert_eq!(h.read(".grok/config.toml"), GROK, "dark: Grok's default dark theme");
    h.apply(LIGHT);
    h.apply(Want::Restore);
    assert_eq!(h.read(".grok/config.toml"), GROK);
}

#[test]
fn grok_without_a_theme_gets_a_top_level_line_after_its_comments() {
    let h = Home::new();
    let orig = "# a comment\n\nmodel = \"x\"\n\n[ui]\ncompact_mode = true\n";
    h.put(".grok/config.toml", orig);
    h.apply(LIGHT);
    assert_eq!(h.read(".grok/config.toml"), "# a comment\n\ntheme = \"grokday\"\nmodel = \"x\"\n\n[ui]\ncompact_mode = true\n");
    h.apply(Want::Restore);
    assert_eq!(h.read(".grok/config.toml"), orig);
    // A named theme of the user's is left alone.
    let named = "theme = \"tokyonight\"\n";
    h.put(".grok/config.toml", named);
    assert_eq!(of(&h.apply(LIGHT), "grok").status, "kept");
    assert_eq!(h.read(".grok/config.toml"), named);
}

#[test]
fn codex_is_never_written() {
    let h = Home::new();
    h.dir(".codex");
    assert_eq!(of(&h.apply(LIGHT), "codex").status, "follows");
    let pinned = "model = \"o\"\n[tui]\ntheme = \"dracula\"\n";
    h.put(".codex/config.toml", pinned);
    let o = h.apply(LIGHT);
    assert_eq!((of(&o, "codex").status, of(&o, "codex").value.as_deref()), ("kept", Some("dracula")));
    assert_eq!(h.read(".codex/config.toml"), pinned);
}

#[test]
fn agents_that_are_not_installed_get_no_files() {
    let h = Home::new();
    let o = h.apply(LIGHT);
    assert!(o.iter().all(|o| o.status == "absent" && o.file.is_none()), "{o:?}");
    let names: Vec<_> = std::fs::read_dir(&h.0).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert!(names.is_empty(), "nothing written, not even the state file: {names:?}");
    // A ~/.claude.json left without ~/.claude is no install either.
    h.put(".claude.json", "{\"theme\":\"dark\"}");
    assert_eq!(of(&h.apply(LIGHT), "claude").status, "absent");
    assert_eq!(h.read(".claude.json"), "{\"theme\":\"dark\"}");
}

#[cfg(unix)]
#[test]
fn links_out_of_home_are_left_and_links_inside_are_followed() {
    let h = Home::new();
    let outside = Home::new();
    h.dir(".claude");
    let far = outside.put("claude.json", "{\"theme\":\"dark\"}");
    std::os::unix::fs::symlink(&far, h.0.join(".claude.json")).unwrap();
    assert_eq!(of(&h.apply(LIGHT), "claude").status, "kept");
    assert_eq!(outside.read("claude.json"), "{\"theme\":\"dark\"}");
    std::fs::remove_file(h.0.join(".claude.json")).unwrap();
    let near = h.put("dotfiles/claude.json", "{\"theme\":\"dark\"}");
    std::os::unix::fs::symlink(&near, h.0.join(".claude.json")).unwrap();
    assert_eq!(of(&h.apply(LIGHT), "claude").status, "set");
    assert!(std::fs::symlink_metadata(h.0.join(".claude.json")).unwrap().file_type().is_symlink(), "the link stays a link");
    assert_eq!(h.read("dotfiles/claude.json"), "{\"theme\":\"auto\"}");
}

#[test]
fn a_file_that_does_not_parse_is_not_touched() {
    let h = Home::new();
    h.dir(".claude");
    h.put(".claude.json", "{\"theme\": \"dark\",");
    assert_eq!(of(&h.apply(LIGHT), "claude").status, "error");
    assert_eq!(h.read(".claude.json"), "{\"theme\": \"dark\",");
    h.put(".grok/config.toml", "theme = \"dark\"\n[ui\n");
    assert_eq!(of(&h.apply(LIGHT), "grok").status, "error");
    assert_eq!(h.read(".grok/config.toml"), "theme = \"dark\"\n[ui\n");
}

#[test]
fn json_edits_keep_everything_else() {
    use edit::*;
    // Replace in place, nested, with escapes in other strings.
    let t = r#"{"a": "x\"}", "theme": {"mode": "dark"}, "z": [1, {"mode": "q"}]}"#;
    assert_eq!(json_set(t, false, &["theme", "mode"], "system").unwrap(), t.replace("\"dark\"", "\"system\""));
    // Insert into an empty object and into a one-line object.
    assert_eq!(json_set("{}", false, &["theme"], "auto").unwrap(), "{\"theme\": \"auto\"}");
    assert_eq!(json_set("{\"a\": 1}", false, &["theme"], "auto").unwrap(), "{\"theme\": \"auto\", \"a\": 1}");
    // Remove first, middle, last and only members.
    let three = "{\n  \"a\": 1,\n  \"theme\": \"t\",\n  \"b\": 2\n}";
    assert_eq!(json_remove(three, false, &["a"]).unwrap(), "{\n  \"theme\": \"t\",\n  \"b\": 2\n}");
    assert_eq!(json_remove(three, false, &["theme"]).unwrap(), "{\n  \"a\": 1,\n  \"b\": 2\n}");
    assert_eq!(json_remove(three, false, &["b"]).unwrap(), "{\n  \"a\": 1,\n  \"theme\": \"t\"\n}");
    assert_eq!(json_remove("{\"theme\": \"t\"}", false, &["theme"]).unwrap(), "{}");
    // A missing parent cannot take a nested key; a non-object file reads as an error.
    assert!(json_set("{\"a\": 1}", false, &["theme", "mode"], "system").is_none());
    assert!(Json::new("[1]", false).string_at(&["theme"]).is_err());
    assert!(Json::new("{\"theme\": 3}", false).string_at(&["theme"]).is_err());
    // JSONC: comments that look like keys and a trailing comma.
    let c = "{\n  // \"mode\": \"dark\"\n  \"theme\": { /* \"mode\": \"x\" */ \"mode\": \"light\", },\n}";
    assert_eq!(json_set(c, true, &["theme", "mode"], "system").unwrap(), c.replace("\"light\"", "\"system\""));
    assert!(Json::new(c, false).string_at(&["theme", "mode"]).is_err(), "plain JSON refuses comments");
}

#[test]
fn toml_edits_keep_everything_else() {
    use edit::*;
    // Both places set: both change; a string containing `theme =` elsewhere is not a theme line.
    let t = "note = '''\ntheme = \"no\"\n'''\ntheme = 'dark'\n[ui]\ntheme = \"dark\" # x\n";
    assert_eq!(toml_set(t, "grokday").unwrap(), "note = '''\ntheme = \"no\"\n'''\ntheme = \"grokday\"\n[ui]\ntheme = \"grokday\" # x\n");
    // An inline table it cannot edit line by line is refused, not guessed.
    assert!(toml_set("ui = { theme = \"dark\" }\n", "grokday").is_none());
    assert_eq!(toml_set("", "groknight").unwrap(), "theme = \"groknight\"\n");
    assert_eq!(toml_remove_top("x = 1\ntheme = \"a\"\ny = 2\n").unwrap(), "x = 1\ny = 2\n");
}

#[test]
#[cfg(unix)]
fn a_folder_linked_out_of_home_is_not_written_through() {
    let h = Home::new();
    let outside = Home::new();
    outside.put("opencode/cli.json", "{\"theme\":{\"mode\":\"dark\"}}");
    std::fs::create_dir_all(h.0.join(".config")).unwrap();
    std::os::unix::fs::symlink(outside.0.join("opencode"), h.0.join(".config/opencode")).unwrap();
    assert_eq!(of(&h.apply(LIGHT), "opencode").status, "kept");
    assert_eq!(outside.read("opencode/cli.json"), "{\"theme\":{\"mode\":\"dark\"}}");
    // The folder the environment names for the agent counts as its own, wherever it is.
    let mut env = h.env();
    env.xdg_config = Some(outside.0.clone());
    assert_eq!(of(&apply(&env, LIGHT, &h.state()), "opencode").status, "set");
    assert_eq!(outside.read("opencode/cli.json"), "{\"theme\":{\"mode\":\"system\"}}");
}

#[test]
#[cfg(unix)]
fn a_fifo_or_device_in_place_of_a_file_is_never_opened() {
    let h = Home::new();
    h.dir(".claude");
    h.dir(".codex");
    h.dir(".grok");
    for f in [".claude.json", ".codex/config.toml", ".grok/config.toml"] {
        let c = std::ffi::CString::new(h.0.join(f).to_str().unwrap()).unwrap();
        // SAFETY: a valid C string.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    }
    let env = h.env();
    let state = h.state();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(apply(&env, LIGHT, &state)).unwrap());
    let out = rx.recv_timeout(std::time::Duration::from_secs(10)).expect("a FIFO blocked the call");
    assert_eq!(of(&out, "claude").status, "kept");
    assert_eq!(of(&out, "grok").status, "kept");
}

#[test]
fn a_file_the_agent_rewrote_meanwhile_is_not_overwritten() {
    let h = Home::new();
    let p = h.put("cfg.json", "{\"theme\":\"dark\",\"n\":2}");
    let e = write_keeping_mode(&p, Some("{\"theme\":\"dark\",\"n\":1}"), "{\"theme\":\"auto\",\"n\":1}").unwrap_err();
    assert!(e.contains("changed while"), "{e}");
    assert_eq!(h.read("cfg.json"), "{\"theme\":\"dark\",\"n\":2}", "the agent's write wins");
    assert_eq!(std::fs::read_dir(&h.0).unwrap().count(), 1, "no temporary file left");
    // A file made meanwhile where Regina would make one wins too.
    let e = write_keeping_mode(&p, None, "{}").unwrap_err();
    assert!(e.contains("changed while"), "{e}");
    write_keeping_mode(&p, Some("{\"theme\":\"dark\",\"n\":2}"), "{\"theme\":\"auto\",\"n\":2}").unwrap();
    assert_eq!(h.read("cfg.json"), "{\"theme\":\"auto\",\"n\":2}");
}

#[test]
#[cfg(unix)]
fn a_damaged_state_file_is_kept_aside_not_overwritten() {
    let h = Home::new();
    h.dir(".claude");
    h.put(".claude.json", "{\"theme\":\"dark\"}");
    std::fs::write(h.state(), "{\"claude\": {\"file\": ").unwrap();
    h.apply(LIGHT);
    let mut bad = h.state().into_os_string();
    bad.push(".bad");
    assert_eq!(std::fs::read_to_string(bad).unwrap(), "{\"claude\": {\"file\": ");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(h.state()).unwrap().permissions().mode() & 0o777, 0o600, "the new state is the user's only");
}

#[test]
#[cfg(unix)]
fn a_restore_that_fails_is_tried_again() {
    use std::os::unix::fs::PermissionsExt;
    let h = Home::new();
    h.put(".config/opencode/cli.json", OPENCODE);
    h.apply(LIGHT);
    let dir = h.0.join(".config/opencode");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let o = h.apply(Want::Restore);
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(of(&o, "opencode").status, "error", "{o:?}");
    assert_eq!(of(&h.apply(Want::Restore), "opencode").status, "restored");
    assert_eq!(h.read(".config/opencode/cli.json"), OPENCODE);
}
