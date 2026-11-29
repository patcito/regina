//! `terminal.read`: the screen plus history, as text, ANSI or HTML.

use super::*;

pub(super) async fn terminal_read(core: Ctx<'_>, p: ReadParams) -> Result<ReadResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    core.saw(p.caller.as_deref(), id);
    let styled = p.format != ReadFormat::Text;
    // A full-screen app keeps its history to itself: scroll it to read it.
    let full_screen = core.lock().screens.get(&id).is_some_and(|s| s.alt_screen());
    if full_screen && p.lines > 0 {
        let lines = p.lines.min(FINISHED_LINES);
        let result = match core.stitch(id, lines).await {
            // Stitched pages are compared as text: no styles to give.
            Some((text, complete)) => ReadResult {
                text: render(p.format, text),
                format: p.format,
                complete,
                how: "stitched".into(),
                why: None,
            },
            None => {
                let st = core.lock();
                // The alternate screen has no scrollback: its whole text is the screen.
                let text = match st.screens.get(&id) {
                    Some(s) if styled => s.styled_text().trim_end_matches('\n').to_string(),
                    Some(s) => crate::stitch::text(&s.screen_rows()),
                    None => String::new(),
                };
                let why = st
                    .reg
                    .terminals
                    .get(&id)
                    .and_then(|t| t.status.as_ref())
                    .filter(|s| matches!(s.state.as_str(), "working" | "blocked" | "error"))
                    .map(|s| s.state.clone());
                ReadResult {
                    text: render(p.format, text),
                    format: p.format,
                    complete: false,
                    how: "screen".into(),
                    why,
                }
            }
        };
        core.flush_observed().await?;
        return Ok(result);
    }
    let result = {
        let st = core.lock();
        let t = st.reg.terminals.get(&id).expect("resolved");
        let lines = if t.is_live() { p.lines } else { p.lines.min(FINISHED_LINES) };
        let rows = t.rows as usize;
        let exact = t.screen == "exact";
        let text = screen_text(core, &st, id, styled);
        let mut complete = exact && text.is_some();
        let text = text.unwrap_or_default();
        let all: Vec<&str> = text.trim_end_matches('\n').lines().collect();
        let start = all.len().saturating_sub(rows + lines);
        // Asked for more than is kept, and more was printed than is kept: some is gone.
        let kept = all.len().saturating_sub(rows).min(lines);
        if p.lines > kept && t.printed > (kept + rows) as u64 {
            complete = false;
        }
        if p.lines > 0 && !t.is_live() && t.full_screen {
            complete = false;
        }
        ReadResult {
            text: render(p.format, all[start..].join("\n")),
            format: p.format,
            complete,
            how: if p.lines == 0 { "screen" } else { "history" }.into(),
            why: None,
        }
    };
    core.flush_observed().await?;
    Ok(result)
}

/// The screen and its history of a live or finished terminal, plain or with
/// SGR styles; the same lines either way.
fn screen_text(core: &Core, st: &crate::runtime::State, id: u32, styled: bool) -> Option<String> {
    if !styled {
        return core.screen_text(st, id);
    }
    match st.screens.get(&id) {
        Some(screen) => Some(screen.styled_text()),
        None => std::fs::read(core.snapshot_path(id))
            .ok()
            .and_then(|bytes| ghostty_vt::Terminal::restore(&bytes, core.history_bytes()))
            .map(|s| s.styled_text()),
    }
}

/// Lines from `screen_text` in the format asked for.
fn render(format: ReadFormat, text: String) -> String {
    match format {
        ReadFormat::Text | ReadFormat::Ansi => text,
        ReadFormat::Html => crate::html::from_styled(&text),
    }
}
