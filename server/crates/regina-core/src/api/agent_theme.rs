//! agent.theme (COMPAT A6): the coding agents of this machine follow the light or dark theme the apps
//! draw their terminals in ([`crate::agent_theme`], docs/agent-theme.md). The app calls it on the core
//! where the agents run (`on` routes it there), never edits a far machine's files itself.

use super::{Ctx, bool_param, str_param};
use crate::agent_theme::{Env, Scheme, Want, apply};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};

/// `agent.theme {scheme: "light"|"dark"}` or `{restore: true}` → `{agents: [{agent, file, status, value,
/// live, note}]}`, one entry per agent Regina knows, in a fixed order.
pub async fn theme(ctx: &Ctx, p: &Value) -> RpcResult {
    let restore = bool_param(p, "restore")?;
    let want = match (str_param(p, "scheme")?, restore) {
        (Some(s), false) => Want::Scheme(Scheme::parse(s).ok_or_else(|| RpcError::invalid("scheme must be light or dark"))?),
        (None, true) => Want::Restore,
        _ => return Err(RpcError::invalid("give scheme (light or dark), or restore: true")),
    };
    let state = ctx.core.paths.file("agent-theme.json");
    let env = Env::from_process();
    let agents = tokio::task::spawn_blocking(move || apply(&env, want, &state))
        .await
        .map_err(|_| RpcError::internal("the agents' theme change failed"))?;
    Ok(json!({"agents": agents}))
}
