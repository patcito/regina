//! Every command the old desktop app (0.1.27) ran, defined once, as it listed
//! them. Keys, the palette and the control socket all run these. Only the
//! commands in [`READY`] do something in the Exact app yet: the rest keep their
//! name, arguments and text so a `keys.json` that binds them still loads, and
//! become ready as the workspace, tab and pane model they need lands.

use serde_json::{Value, json};

pub struct Arg {
    pub name: &'static str,
    pub required: bool,
}

pub struct Command {
    pub name: &'static str,
    pub args: &'static [Arg],
    pub about: &'static str,
}

const fn req(name: &'static str) -> Arg {
    Arg { name, required: true }
}

const fn opt(name: &'static str) -> Arg {
    Arg { name, required: false }
}

const fn cmd(name: &'static str, args: &'static [Arg], about: &'static str) -> Command {
    Command { name, args, about }
}

pub const COMMANDS: &[Command] = &[
    // What exists.
    cmd("space.new", &[opt("name"), opt("folder"), opt("tab"), opt("argv"), opt("task"), opt("machine"), opt("focus")],
        "Make a space: its name (default: none, so it's called after where its first terminal is), the folder its terminals start in (default: the focused terminal's), its first tab's name (default: none, so it's called by its number), optionally an agent (argv) and its first message (task), and the machine it lives on (`rgn machine ls`; default the focused space's machine for keys and clicks, this computer for scripts; empty string: this computer; its terminals start in that machine's home unless folder). It is shown at once; focus false keeps the shown space and tab (with no space shown, the new space is shown)."),
    cmd("space.close", &[opt("id"), opt("confirmed")], "Close a space and end its terminals (asks first unless confirmed)."),
    cmd("space.rename", &[opt("id"), opt("name")], "Rename a space (asks the person when no name; an empty name: called after where its first terminal is again)."),
    cmd("space.move", &[req("id"), req("index")], "Move a space to a position (1 = first)."),
    cmd("tab.new", &[opt("name"), opt("space"), opt("folder"), opt("argv"), opt("task"), opt("mod"), opt("props"), opt("focus")],
        "Make a tab in a space (default: the selected one; name default: none, so it's called by its number) with a terminal in folder (default: the focused terminal's), optionally an agent (argv) and its first message (task); or with a mod as its only pane (`mod`, its `props`: a file, a board). It is shown at once; focus false adds it last in its space and keeps the shown space and the target space's selected tab. With no space open, a person's new tab starts a space (as space.new)."),
    cmd("tab.close", &[opt("id"), opt("confirmed")], "Close a tab and end its terminals."),
    cmd("tab.rename", &[opt("id"), opt("name")], "Rename a tab (asks the person when no name; an empty name: called by its number again)."),
    cmd("tab.move", &[opt("id"), opt("index"), opt("by")], "Move a tab (the active one if no id) to a position in its space (1 = first), or `by` places left (-) or right (+), wrapping."),
    cmd("pane.split", &[req("direction"), opt("pane"), opt("argv"), opt("mod"), opt("props")], "Split a pane (default: the focused one) \"right\" or \"down\" with a new terminal, or with a mod (`mod`, its `props`) beside it."),
    cmd("pane.close", &[opt("pane")], "Close a pane and end its terminal."),
    cmd("terminal.open", &[opt("argv"), opt("folder"), opt("place"), opt("name")], "Start a terminal: as a new tab (place \"tab\", default), or \"right\"/\"down\" of the focused pane."),
    cmd("terminal.go_to_folder", &[opt("folder"), opt("place"), opt("space")], "Open a new terminal in a folder on a space's machine (default: the shown space; the person's prompt passes the space it listed): as a new tab in that space (place \"tab\", default), or \"right\"/\"down\" of the focused pane, which must be in that space. Without folder, asks the person for one, listing that machine's folders as they type (remote ones too)."),
    cmd("terminal.download", &[opt("path"), opt("terminal")], "Save a file from a terminal's machine (default: the focused terminal's) into this computer's Downloads folder; a relative path starts at that terminal's folder. Without path, asks the person, offering the selected text when it is a path. A toast says where it landed."),
    cmd("terminal.keep", &[req("terminal"), opt("place")], "Give a running terminal without a pane (a sub-agent) a pane: a new tab, or \"right\"/\"down\"."),
    cmd("terminal.park", &[req("terminal")], "Take a terminal's pane away and disable core keep; it keeps running (a sub-agent shows under its parent again)."),
    cmd("terminal.right_click", &[req("to"), opt("terminal")], "Where right-clicks in a terminal (default: the focused one) go when its program takes the mouse: \"program\" or \"menu\" (Regina's, the default). Shift+right-click is always the menu."),
    cmd("terminal.pin", &[req("terminal"), req("pinned")], "Pin an agent to the top of the agent lists (pinned true) or unpin it (false). Pins are kept with the terminal, so every Regina client shows them, and end with it."),
    cmd("terminal.kill", &[req("terminal")], "End a terminal and its sub-agents. Spare branches whose first sub-agent has a pane or a regina.space label. Core still applies parent-lifetime rules."),
    // What you see.
    cmd("space.select", &[opt("index"), opt("id")], "Show a space (by position or id)."),
    cmd("space.next", &[], "Show the next space. Spaces follow the sidebar's order across hosts: after a host's last space comes the next connected host's first, and after the very last space the first again. A host that is not connected has no spaces and is passed over."),
    cmd("space.prev", &[], "Show the previous space. Spaces follow the sidebar's order across hosts: before a host's first space comes the previous connected host's last, and before the very first space the last again. A host that is not connected has no spaces and is passed over."),
    cmd("tab.select", &[opt("index"), opt("id")], "Show a tab (by position in the space, or id)."),
    cmd("tab.settle", &[opt("id")], "Put a tab away on this screen (default: the shown one): out of the lists, still running. It comes back when shown or when an agent in it needs you."),
    cmd("tab.unsettle", &[opt("id")], "Bring a settled tab back to the lists."),
    cmd("tab.next", &[], "Show the next tab."),
    cmd("tab.prev", &[], "Show the previous tab."),
    cmd("tab.overview", &[opt("open")], "Show every tab of every space as a live picture of its panes, under its space's name; click one (or arrows and Enter) to show it, Escape closes. Calling again closes it; open true or false sets it."),
    cmd("tab.preview", &[opt("id"), opt("at")], "A tab bar's hover preview: once the pointer has rested 400 ms, a live picture of tab id below at ({x, y} in window px, e.g. the tab's bottom left; default: the pointer). No id hides it."),
    cmd("pane.zoom", &[opt("pane")], "Show only this pane of its tab, or all again."),
    cmd("pane.rename", &[opt("pane"), opt("name")], "Name a pane (default: the focused one; asks the person when no name; an empty name: unnamed again)."),
    cmd("pane.focus", &[opt("pane"), opt("terminal")], "Focus a pane (or the pane showing a terminal)."),
    cmd("pane.go", &[req("direction")], "Focus the pane or focusable mod to the \"left\", \"right\", \"up\" or \"down\"."),
    cmd("pane.resize", &[req("direction"), opt("pane"), opt("px")], "Move the border of a pane (default: the focused one) \"left\", \"right\", \"up\" or \"down\" by px (default 40), like dragging the divider."),
    cmd("pane.swap", &[opt("direction"), opt("pane"), opt("target")], "Swap a pane (default: the focused one) with its neighbor in a direction, or with another pane of its tab (target). Give exactly one of direction or target."),
    cmd("pane.float", &[opt("pane"), opt("rect")], "Float a pane (default: the focused one) out of the tiled layout into a window of its own over the tab, on top and focused. rect: [x, y, width, height], fractions of the tab (default: centered, cascading). A pane sharing a floating window gets a window of its own; a tab's only pane floats too. Replies {float, pane}."),
    cmd("pane.dock", &[opt("pane"), opt("float")], "Put a floating window (float, or the window of pane; default: the focused pane's) back into the tiled layout beside the last tiled pane focused, keeping its splits. A pane of a split window docks alone."),
    cmd("pane.move", &[req("target"), req("edge"), opt("pane")], "Move a pane (default: the focused one) beside target, another pane of its tab, at its \"left\", \"right\", \"top\" or \"bottom\": into a floating window, within one, or back to the tiled layout."),
    cmd("float.minimize", &[opt("float")], "Minimize a floating window (float: its id or one of its panes; default: the focused pane's) to the strip along the bottom of the tab."),
    cmd("float.restore", &[opt("float")], "Bring a minimized or hidden floating window back on top, focused (default: the last one put away in the shown tab)."),
    cmd("float.hide", &[opt("float")], "Hide a floating window (default: the focused pane's): out of sight and off the strip until float.show or one of its panes is focused."),
    cmd("float.show", &[opt("float")], "Show a hidden or minimized floating window again, on top (default: the last one put away in the shown tab)."),
    cmd("float.raise", &[opt("float")], "Bring a floating window to the front (default: the focused pane's) and focus it."),
    cmd("float.move", &[req("rect"), opt("float")], "Move and resize a floating window (default: the focused pane's): rect [x, y, width, height], fractions of the tab, kept inside it."),
    cmd("float.close", &[opt("float")], "Close a floating window (default: the focused pane's) and end its terminals."),
    cmd("terminal.peek",&[req("terminal")], "Peek at a running terminal over the tab, with keep-as-tab and close controls."),
    cmd("terminal.show", &[opt("terminal"), opt("pane")], "Show a terminal in a pane for now, in place of its own (no terminal: back)."),
    cmd("terminal.select_all", &[opt("terminal")], "Select a terminal's whole screen and scrollback (default: the focused one), ready to copy. On the alternate screen, select only that screen."),
    cmd("terminal.select", &[opt("terminal"), opt("at"), opt("mode")], "Start a terminal selection (default: the focused one), replacing the old selection. at defaults to \"cursor\" or takes {row, col}: zero-based cells, rows from the top of the history including the active screen. mode is \"cell\" (default), \"word\" or \"line\" (like double/triple click). Mods read the inclusive endpoints from focused().selection or terminals(); selection.end is the moving end."),
    cmd("terminal.adjust_selection", &[opt("terminal"), req("direction")], "Move the selection's moving end: left, right, up, down, page_up, page_down, home, end, line_start or line_end. The view follows the moving end. Fails if there is no selection. Defaults to the focused terminal."),
    cmd("terminal.clear_selection", &[opt("terminal")], "Clear a terminal's selection (default: the focused one)."),
    cmd("terminal.copy", &[], "Copy the focused terminal's selection. With nothing selected, that key goes to the program."),
    cmd("terminal.scroll", &[opt("lines"), opt("pages"), opt("to"), opt("terminal")], "Scroll a terminal's view of its history (default: the focused one). Give exactly one of: lines (a whole number; negative goes up, toward history), pages (a number, fractions allowed; one page is the terminal's rows), to: \"top\" (oldest history) or \"bottom\" (the live screen). This scrolls Regina's view, not the program."),
    cmd("terminal.paste", &[], "Paste into the focused terminal (copied files as if dropped; an image alone as terminal.paste_image pastes it)."),
    cmd("terminal.paste_image", &[], "Ctrl+V: the clipboard's image as a file on the focused terminal's machine, when that's another one; on Windows, paste clipboard text; otherwise Ctrl+V goes to the terminal."),
    cmd("terminal.search", &[], "Search the focused terminal's screen and scrollback; the find bar and query stay with that terminal."),
    cmd("agent.focus", &[req("terminal")], "Show an agent (sub-agents too)."),
    cmd("agent.next", &[], "Show the next agent, in the order the agents list shows them."),
    cmd("agent.prev", &[], "Show the previous agent."),
    cmd("agent.select", &[req("index")], "Show an agent by position (1 = first), in the same navigation order as `agent.next`."),
    cmd("layout.switch", &[opt("name")], "Show a layout (layouts/<name>.json), or the next one."),
    cmd("layout.clone", &[req("name"), opt("as")], "Duplicate a layout as <name>-copy (or as), then show it."),
    cmd("mod.clone", &[req("name"), opt("as")], "Duplicate a mod as <name>-copy (or as)."),
    cmd("layout.set", &[req("layout")], "Replace a personal layout tree; shipped layouts accept only click/look fields (not structure)."),
    cmd("layout.toggle", &[req("id")], "Hide or show a layout node."),
    cmd("layout.show", &[req("id")], "Show a layout node."),
    cmd("layout.hide", &[req("id")], "Hide a layout node."),
    cmd("layout.resize", &[req("id"), opt("px"), opt("weight")], "Size a layout node."),
    cmd("layout.select", &[req("stack"), req("child")], "Show one child of a stack."),
    cmd("layout.reset", &[opt("name")], "Reset a shipped layout and its clicks (the old file is kept aside)."),
    cmd("mod.open", &[req("name")], "Toggle a mod as the overlay its mod.json describes; calling again closes it."),
    cmd("overlay.close", &[opt("id")], "Close an overlay (default: the top dialog or popup)."),
    // The app.
    cmd("app.help", &[], "Toggle the keys dialog."),
    cmd("app.welcome", &[], "Show the welcome again."),
    cmd("app.whats_new", &[], "Show what this release brought (it opens once by itself after an update)."),
    cmd("app.feedback", &[opt("message"), opt("from")], "Draft feedback for the person to review and send (from: person or agent)."),
    cmd("app.palette", &[], "Toggle the command palette: every command by name, with its key; calling again closes it."),
    cmd("app.settings", &[opt("section")], "Open the settings (section: a page of the settings, such as keyboard)."),
    cmd("app.check_updates", &[], "Look for a newer Regina and regina-core now."),
    cmd("app.update_core", &[], "Update regina-core to its latest release of this generation; terminals keep running."),
    cmd("app.reset", &[], "The escape hatch: set the shown layout and keys aside, back to the default screen."),
    cmd("app.theme", &[req("name")], "Use a theme (a preset or themes/<name>.json)."),
    cmd("app.zoom_in", &[], "Make everything bigger."),
    cmd("app.zoom_out", &[], "Make everything smaller."),
    cmd("app.zoom_reset", &[], "Back to normal size."),
    cmd("app.update", &[], "Restart into the update Regina downloaded (your terminals keep running)."),
    cmd("app.quit", &[], "Quit (macOS)."),
    cmd("app.hide", &[], "Hide the app (macOS)."),
    cmd("app.hide_others", &[], "Hide other apps (macOS)."),
    cmd("app.show_all", &[], "Show all apps (macOS)."),
    cmd("window.close", &[], "Close the window (on Linux, quits)."),
    cmd("window.minimize", &[], "Minimize the window."),
    cmd("window.maximize", &[], "Maximize the window, or back."),
];

/// The commands the Exact app runs today. The rest wait for the model they need
/// (spaces, tabs, panes, floats: the workspace PRs; search, scrolling and
/// selection keys: the terminal PRs) and are listed but not run.
pub const READY: &[&str] = &[
    "app.help",
    "app.palette",
    "app.settings",
    "app.theme",
    "app.zoom_in",
    "app.zoom_out",
    "app.zoom_reset",
    "app.reset",
    "terminal.copy",
    "terminal.paste",
    "terminal.paste_image",
    "terminal.download",
    // Find in the terminal, and selection by command.
    "terminal.search",
    "terminal.select_all",
    "terminal.clear_selection",
    "terminal.adjust_selection",
    // Spaces and tabs and the panes of a tab (the host's regina-app document). Closing a pane ends its terminal.
    "pane.close",
    "pane.split",
    "pane.zoom",
    "pane.rename",
    "pane.focus",
    "pane.go",
    "pane.swap",
    "pane.resize",
    "pane.float",
    "pane.dock",
    "float.minimize",
    "float.restore",
    "float.hide",
    "float.show",
    "float.raise",
    "float.close",
    "tab.overview",
    "tab.settle",
    "tab.unsettle",
    "agent.next",
    "layout.switch",
    "layout.clone",
    "layout.set",
    "layout.toggle",
    "layout.show",
    "layout.hide",
    "layout.resize",
    "layout.select",
    "layout.reset",
    "agent.prev",
    "agent.select",
    "space.new",
    "space.close",
    "space.rename",
    "space.select",
    "space.next",
    "space.prev",
    "tab.new",
    "tab.close",
    "tab.rename",
    "tab.select",
    "tab.next",
    "tab.prev",
];

/// Whether the Exact app runs `name` yet.
pub fn ready(name: &str) -> bool {
    READY.contains(&name)
}

/// A command's text cut to what a palette row shows: up to its first full stop, colon or
/// bracket (`Make a space: its name ...` is `Make a space`), at most 90 characters.
pub fn summary(c: &Command) -> &'static str {
    // Its own text opens with a name, not a sentence.
    if c.name == "app.reset" {
        return "Set keys.json aside and restore the default keys";
    }
    let about = c.about;
    let cut = [". ", ": ", " ("].iter().filter_map(|p| about.find(p)).filter(|&i| i >= 8).min();
    let short = match cut {
        Some(i) => &about[..i],
        None => about.trim_end_matches('.'),
    };
    if short.len() <= 90 {
        return short;
    }
    // A very long single sentence: to the last space within the limit.
    let end = short.char_indices().map(|(i, _)| i).take_while(|&i| i <= 90).filter(|&i| short[..i].ends_with(' ')).last();
    short[..end.unwrap_or(90)].trim_end()
}

pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// A key's `name:value` shorthand: the value fills the first argument (a
/// number fills `index` when there is one).
pub fn shorthand(c: &Command, value: &str) -> Value {
    let index = value.parse::<u64>().ok().filter(|_| c.args.iter().any(|a| a.name == "index"));
    match (index, c.args.first()) {
        (Some(i), _) => json!({ "index": i }),
        (None, Some(a)) => json!({ a.name: value }),
        (None, None) => Value::Null,
    }
}

/// Reject misspelled arguments before a command can use its current-target default.
/// Null is the argument-free form used by keys and mods.
pub fn validate_args(c: &Command, args: &Value) -> Result<(), String> {
    let valid = if c.args.is_empty() { "none".into() } else { c.args.iter().map(|a| a.name).collect::<Vec<_>>().join(", ") };
    match args {
        Value::Null => Ok(()),
        Value::Object(args) => {
            let unknown: Vec<_> = args.keys().filter(|key| !c.args.iter().any(|a| a.name == key.as_str())).map(String::as_str).collect();
            if !unknown.is_empty() {
                return Err(format!("{}: unknown argument(s): {}; valid arguments: {valid}", c.name, unknown.join(", ")));
            }
            for (key, value) in args {
                if matches!(key.as_str(), "id" | "pane" | "space" | "terminal" | "target") && !value.is_string() && !value.is_null() {
                    return Err(format!("{}: argument {key} must be a string (or null to omit it)", c.name));
                }
            }
            Ok(())
        }
        _ => Err(format!("{}: arguments must be an object; valid arguments: {valid}", c.name)),
    }
}

/// The first required argument that's missing (an empty string counts as missing).
pub fn missing(c: &Command, args: &Value) -> Option<&'static str> {
    c.args.iter().filter(|a| a.required).map(|a| a.name).find(|k| match args.get(k) {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    })
}

/// The list as data, for `regina-app commands` and mods.
pub fn listing() -> Value {
    Value::Array(
        COMMANDS
            .iter()
            .map(|c| {
                let args: Vec<Value> = c.args.iter().map(|a| json!({ "name": a.name, "required": a.required })).collect();
                json!({ "name": c.name, "args": args, "about": c.about })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_arguments_are_rejected_for_every_command() {
        for c in COMMANDS {
            let error = validate_args(c, &json!({ "typo": "target" })).unwrap_err();
            assert!(error.contains(c.name), "{error}");
            assert!(error.contains("unknown argument(s): typo"), "{error}");
            assert!(error.contains("valid arguments:"), "{error}");
            assert!(validate_args(c, &Value::Null).is_ok());
            assert!(validate_args(c, &json!({})).is_ok());
            assert!(validate_args(c, &json!(["target"])).is_err());
            let args: serde_json::Map<String, Value> = c.args.iter().map(|a| (a.name.into(), json!("target"))).collect();
            assert!(validate_args(c, &Value::Object(args)).is_ok());
        }
        let close = find("space.close").unwrap();
        assert_eq!(validate_args(close, &json!({"space": "X", "confirmed": true})),
            Err("space.close: unknown argument(s): space; valid arguments: id, confirmed".into()));
        assert!(validate_args(close, &json!({"id": "X", "confirmed": true})).is_ok());
    }

    #[test]
    fn malformed_targets_cannot_fall_back_to_the_current_work() {
        for (name, arg) in [("tab.close", "id"), ("pane.close", "pane"), ("space.close", "id"), ("tab.new", "space"), ("terminal.show", "terminal"), ("pane.swap", "pane"), ("pane.swap", "target")] {
            let c = find(name).unwrap();
            for value in [json!(123), json!(false), json!([]), json!({"id": "target"})] {
                let error = validate_args(c, &json!({arg: value})).unwrap_err();
                assert!(error.contains(name) && error.contains(arg), "{error}");
            }
            // Null keeps its existing omitted-argument meaning for optional targets.
            for value in [Value::Null, json!("target")] {
                assert!(validate_args(c, &json!({arg: value})).is_ok());
            }
        }
    }

    #[test]
    fn a_summary_is_short_and_readable_for_every_command() {
        for c in COMMANDS {
            let s = summary(c);
            assert!(s.len() >= 8 && s.len() <= 90, "{}: {s:?}", c.name);
            assert!(!s.ends_with(' ') && !s.contains("  "), "{}: {s:?}", c.name);
        }
        assert_eq!(summary(find("space.new").unwrap()), "Make a space");
        assert_eq!(summary(find("app.palette").unwrap()), "Toggle the command palette");
        assert_eq!(summary(find("app.help").unwrap()), "Toggle the keys dialog");
    }

    #[test]
    fn only_listed_commands_are_ready() {
        for name in READY {
            assert!(find(name).is_some(), "{name} is ready but not a command");
        }
        assert!(ready("app.palette") && ready("pane.split") && ready("pane.float") && ready("float.close") && !ready("pane.move") && !ready("nope"));
        // The terminal PR: find, selection by command and pane names run; the rest of the group does not yet.
        for name in ["terminal.search", "terminal.select_all", "terminal.clear_selection", "terminal.adjust_selection", "pane.rename"] {
            assert!(ready(name), "{name}");
        }
        assert!(!ready("terminal.scroll") && ready("terminal.paste_image") && ready("terminal.download"));
    }

    #[test]
    fn names_are_unique_and_shorthand_fills_the_first_argument() {
        let mut names: Vec<&str> = COMMANDS.iter().map(|c| c.name).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), COMMANDS.len());
        assert_eq!(shorthand(find("tab.select").unwrap(), "3"), json!({ "index": 3 }));
        assert_eq!(shorthand(find("agent.select").unwrap(), "3"), json!({ "index": 3 }));
        assert_eq!(shorthand(find("pane.split").unwrap(), "right"), json!({ "direction": "right" }));
        let move_ = find("space.move").unwrap();
        assert_eq!(missing(move_, &json!({ "id": " ", "index": 1 })), Some("id"));
        assert_eq!(missing(move_, &json!({ "id": "sp1", "index": 1 })), None);
        // Names are optional: none is Regina's automatic one.
        assert_eq!(missing(find("space.new").unwrap(), &json!({})), None);
    }
}
