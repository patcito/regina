//! `server.whoami`: who the answering core runs as, and the way there.

use super::*;

pub(super) async fn server_whoami(core: Ctx<'_>, p: WhoamiParams) -> Result<WhoamiResult, RpcError> {
    let Some(on) = p.on else { return Ok(here_and_who(core).await) };
    let (m, hop) = {
        let st = core.lock();
        let m = st
            .machines
            .iter()
            .find(|m| m.name == on)
            .cloned()
            .ok_or_else(|| crate::machines::unknown(&st.machines, &on))?;
        let kind = crate::remote::transport(&st, &m);
        (m, kind.map(String::from))
    };
    let answer = crate::remote::forward(core, &m, "server.whoami", json!({})).await;
    // A line may have come up during the call: ask how it runs now.
    let kind = hop.or_else(|| crate::remote::transport(&core.lock(), &m).map(String::from)).unwrap_or_default();
    let quic = kind == "quic";
    let mut hop = Hop {
        machine: Some(m.name.clone()),
        target: (!quic).then(|| m.target.clone()),
        addr: m.quic_addr.clone().filter(|_| quic),
        cert_sha256: m.quic_cert_sha256.clone().filter(|_| quic),
        session: m.session.clone(),
        kind,
        tailnet: None,
    };
    // Over ssh or QUIC the other end has an address: ask the tailnet who it is.
    hop.tailnet = tailnet(hop.addr.as_deref().or(hop.target.as_deref().filter(|_| !m.via))).await;
    let mut r: WhoamiResult = match answer {
        Ok(v) => serde_json::from_value(v).map_err(|e| RpcError::internal(format!("{on}'s answer: {e}")))?,
        // A core from before whoami: what it told us when it was dialed.
        Err(e) if e.kind == "needs_update" => WhoamiResult {
            core: CoreInfo { id: m.id.clone(), name: m.host.clone() },
            user: Account::default(),
            host: None,
            pid: None,
            version: m.version.clone(),
            session: None,
            route: Vec::new(),
        },
        Err(e) => return Err(e),
    };
    // Our own steps first; the answer names the step it saw (its peer), last.
    r.route.retain(|h| h.kind != "peer");
    let mut route = here_and_who(core).await.route;
    route.push(hop);
    r.route = route;
    Ok(r)
}

/// Who the end at `address` (an ssh target or `host:port`) is on the tailnet.
async fn tailnet(address: Option<&str>) -> Option<Tailnet> {
    let host = crate::tailnet::host(address?)?.to_string();
    let found = tokio::task::spawn_blocking(move || crate::tailnet::whois(&host)).await.ok()??;
    serde_json::from_value(found).ok()
}

/// [`here`], with the tailnet identity of a direct network client.
async fn here_and_who(core: Ctx<'_>) -> WhoamiResult {
    let mut r = here(core);
    if let Some(first) = r.route.first_mut().filter(|h| h.kind != "local") {
        first.tailnet = tailnet(first.addr.as_deref()).await;
    }
    r
}

/// This core's own facts, and how the caller reached it.
fn here(core: Ctx<'_>) -> WhoamiResult {
    let (name, uid) = crate::platform::user();
    // A direct network client: by its connection, or (plain mode, before any frames) the task.
    let arrived = core
        .conn
        .and_then(|conn| conn.arrived.get().cloned())
        .or_else(|| crate::server::ARRIVED.try_with(Clone::clone).ok());
    let hop = match (core.conn.and_then(|conn| crate::remote::peer_name(core, conn)), arrived) {
        (Some(peer), arrived) => {
            Hop { kind: "peer".into(), machine: Some(peer), addr: arrived.map(|a| a.1), ..Hop::default() }
        }
        (None, Some((kind, from))) => Hop { kind, addr: Some(from), ..Hop::default() },
        (None, None) => {
            Hop { kind: "local".into(), addr: Some(core.paths.socket.display().to_string()), ..Hop::default() }
        }
    };
    WhoamiResult {
        core: core.info.clone(),
        user: Account { name, uid },
        host: Some(crate::platform::hostname()),
        pid: Some(std::process::id()),
        version: version(),
        session: core.paths.state.file_name().map(|s| s.to_string_lossy().into_owned()),
        route: vec![hop],
    }
}
