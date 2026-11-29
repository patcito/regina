//! A terminal's own API: the methods that act on it, the events it emits,
//! and its processes. All derived, never a hand list.

use super::*;

/// Methods that take a `terminal`: read from the method table's params.
pub fn terminal_methods() -> Vec<MethodInfo> {
    let (methods, _) = discover();
    methods
        .iter()
        .filter(|m| m["params"]["properties"].get("terminal").is_some())
        .map(|m| MethodInfo {
            name: m["name"].as_str().unwrap_or_default().into(),
            description: m["description"].as_str().unwrap_or_default().into(),
        })
        .collect()
}

pub(super) async fn terminal_describe(core: Ctx<'_>, p: TerminalParams) -> Result<DescribeResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    let t = record(core, id)?;
    let events = crate::events::TERMINAL_EVENTS
        .iter()
        .map(|(kind, description)| EventInfo { kind: (*kind).into(), description: (*description).into() })
        .collect();
    Ok(DescribeResult { terminal: t.address, kind: "terminal".into(), methods: terminal_methods(), events })
}

pub(super) async fn terminal_process(core: Ctx<'_>, p: TerminalParams) -> Result<ProcessResult, RpcError> {
    let id = resolve(core, &p.terminal)?;
    let t = record(core, id)?;
    if !t.is_live() {
        let exit = ExitInfo { reason: t.reason, exit_code: t.exit_code, signal: t.signal, finished_ms: t.finished_ms };
        return Ok(ProcessResult { child: None, foreground: None, tree: Vec::new(), exit: Some(exit) });
    }
    let Some(pid) = t.pid.map(|p| p as i32) else {
        // Lost, waiting for its new shell: nothing runs in it right now.
        return Ok(ProcessResult { child: None, foreground: None, tree: Vec::new(), exit: None });
    };
    let (child, tree) = tokio::task::spawn_blocking(move || {
        let tree = crate::sweep::tree(pid)
            .into_iter()
            .map(|(pid, ppid)| ProcessNode {
                pid,
                ppid,
                name: crate::foreground::about(pid).map(|f| f.name).unwrap_or_default(),
            })
            .collect();
        (crate::foreground::about(pid), tree)
    })
    .await
    .map_err(|e| RpcError::internal(e.to_string()))?;
    Ok(ProcessResult { child, foreground: t.foreground, tree, exit: None })
}

#[cfg(test)]
mod tests {
    /// Take a `terminal` but are not routed to its machine by address: a put
    /// between cores names a terminal there already; a subscription filters
    /// the mirrored stream here.
    const NOT_ROUTED: &[&str] = &["terminal.put_begin", "events.subscribe"];

    #[test]
    fn every_method_on_a_terminal_is_described_and_routed_to_its_machine() {
        let described: Vec<String> = super::terminal_methods().into_iter().map(|m| m.name).collect();
        let mut routed: Vec<&str> = described.iter().map(String::as_str).filter(|m| !NOT_ROUTED.contains(m)).collect();
        let mut on_a_terminal = crate::remote::ON_A_TERMINAL.to_vec();
        routed.sort();
        on_a_terminal.sort();
        assert_eq!(
            routed, on_a_terminal,
            "a method taking `terminal` must be in remote::ON_A_TERMINAL (or NOT_ROUTED)"
        );
        for m in ["terminal.describe", "terminal.process", "terminal.send", "terminal.keys"] {
            assert!(described.iter().any(|d| d == m), "{m} missing from describe");
        }
        assert!(!described.iter().any(|d| d == "terminal.list" || d == "terminal.run"), "they act on no one terminal");
    }
}
