//! telegram.* (feature `telegram_bridge`, docs/telegram-bridge.md): set up the
//! Telegram bridge of this core. A token can be set or cleared, never read
//! back. Read-only keys never get here (D8); `telegram = false` in
//! config.toml answers `disabled`.

use super::{Ctx, bool_param, need_str, str_param, target};
use crate::telegram::{self as tg, store, text};
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};

fn on(ctx: &Ctx) -> Result<(), RpcError> {
    if !ctx.core.config.telegram {
        return Err(tg::disabled_error());
    }
    Ok(())
}

/// An optional bool param: None when absent.
fn opt_bool(p: &Value, k: &str) -> Result<Option<bool>, RpcError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => bool_param(p, k).map(Some),
    }
}

fn ids(p: &Value, k: &str) -> Result<Option<Vec<i64>>, RpcError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) if a.len() <= 100 => {
            let mut v: Vec<i64> = a.iter().map(|x| x.as_i64().filter(|n| *n > 0).ok_or_else(|| RpcError::invalid(format!("{k} must be a list of Telegram user ids (positive whole numbers)")))).collect::<Result<_, _>>()?;
            v.sort_unstable();
            v.dedup();
            Ok(Some(v))
        }
        Some(_) => Err(RpcError::invalid(format!("{k} must be a list of at most 100 Telegram user ids"))),
    }
}

/// `telegram.status {on?}`.
pub async fn status(ctx: &Ctx) -> RpcResult {
    on(ctx)?;
    Ok(tg::status_view(&ctx.core))
}

/// `telegram.general.set {token?, enabled?, input?, redact_defaults?, redact?, on?}`.
pub async fn general_set(ctx: &Ctx, p: &Value) -> RpcResult {
    on(ctx)?;
    let core = &ctx.core;
    // Everything is checked before anything changes.
    let token = match p.get("token") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(t)) => {
            let t = t.trim().to_string();
            let (id, username) = tg::verify_token(core, &t).await?;
            Some(Some((t, id, username)))
        }
        Some(_) => return Err(RpcError::invalid("token must be a string, or null to clear it")),
    };
    let redact = match super::strings_param(p, "redact")? {
        Some(list) => {
            if list.len() > text::PATTERNS_MAX {
                return Err(RpcError::invalid(format!("at most {} redaction patterns", text::PATTERNS_MAX)));
            }
            for pat in &list {
                text::check_pattern(pat).map_err(|e| RpcError::invalid(format!("redaction pattern {}: {e}", crate::activity::clean(pat, 60))))?;
            }
            Some(list)
        }
        None => None,
    };
    let (enabled, input, defaults) = (opt_bool(p, "enabled")?, opt_bool(p, "input")?, opt_bool(p, "redact_defaults")?);
    {
        let mut i = core.telegram.lock();
        match token {
            Some(Some((t, id, username))) => {
                i.tokens.general = Some(t);
                i.saved.bots.entry(id.to_string()).or_default().username = username;
            }
            Some(None) => i.tokens.general = None,
            None => {}
        }
        if let Some(r) = redact {
            i.saved.redact = r;
        }
        if let Some(e) = enabled {
            i.saved.enabled = e;
        }
        if let Some(x) = input {
            i.saved.input = x;
        }
        if let Some(d) = defaults {
            i.saved.redact_defaults = d;
        }
        i.rebuild_redactor();
        i.dirty = true;
    }
    tg::save_now(core).await?;
    core.telegram.wake.notify_one();
    Ok(tg::status_view(core))
}

/// `telegram.link.get {terminal}`.
pub async fn link_get(ctx: &Ctx, p: &Value) -> RpcResult {
    on(ctx)?;
    let t = target(ctx, p)?;
    Ok(tg::link_view(&ctx.core, &t.addr))
}

/// `telegram.link.set {terminal, token?, chat?, output?, screen?, input?, allow?, confirm?, hear_agents?, unaddressed?}`.
pub async fn link_set(ctx: &Ctx, p: &Value) -> RpcResult {
    on(ctx)?;
    let core = &ctx.core;
    let t = target(ctx, p)?;
    let addr = t.addr.clone();
    let token = match p.get("token") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) => {
            let s = s.trim().to_string();
            let (id, username) = tg::verify_token(core, &s).await?;
            Some(Some((s, id, username)))
        }
        Some(_) => return Err(RpcError::invalid("token must be a string (the tab's own bot), or null (use the general one)")),
    };
    let chat = match p.get("chat") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_i64().filter(|c| *c != 0).ok_or_else(|| RpcError::invalid("chat must be a Telegram chat id (a whole number; a group's is negative)"))?),
    };
    let allow = ids(p, "allow")?;
    let unaddressed = match str_param(p, "unaddressed")? {
        None => None,
        Some(u @ ("one" | "all" | "none")) => Some(u.to_string()),
        Some(_) => return Err(RpcError::invalid("unaddressed must be one, all or none")),
    };
    let (output, screen, input, confirm, hear) = (opt_bool(p, "output")?, opt_bool(p, "screen")?, opt_bool(p, "input")?, opt_bool(p, "confirm")?, opt_bool(p, "hear_agents")?);
    {
        let mut i = core.telegram.lock();
        match &token {
            Some(Some((tok, id, username))) => {
                i.tokens.links.insert(addr.clone(), tok.clone());
                i.saved.bots.entry(id.to_string()).or_default().username = username.clone();
            }
            Some(None) => {
                i.tokens.links.remove(&addr);
            }
            None => {}
        }
        let l = i.saved.links.entry(addr.clone()).or_default();
        match token {
            Some(Some(_)) => l.own_token = true,
            Some(None) => l.own_token = false,
            None => {}
        }
        if let Some(c) = chat {
            if l.chat != Some(c) {
                // Message ids and held messages belong to the old chat.
                l.sent.clear();
                l.pending.clear();
            }
            l.chat = Some(c);
        }
        if let Some(v) = output {
            l.output = v;
        }
        if let Some(v) = screen {
            l.screen = v;
        }
        if let Some(v) = input {
            l.input = v;
        }
        if let Some(v) = confirm {
            l.confirm = v;
        }
        if let Some(v) = hear {
            l.hear_agents = v;
        }
        if let Some(a) = allow {
            l.refused.retain(|r| !a.contains(r));
            l.pending.retain(|pd| !a.contains(&pd.user));
            l.allow = a;
        }
        let chat_now = l.chat;
        if let (Some(u), Some(c)) = (unaddressed, chat_now) {
            i.saved.unaddressed.insert(c.to_string(), u);
        }
        i.rebuild_redactor();
        i.dirty = true;
    }
    core.telegram.refresh_linked();
    tg::save_now(core).await?;
    core.telegram.wake.notify_one();
    Ok(tg::link_view(core, &addr))
}

/// `telegram.link.clear {terminal}`.
pub async fn link_clear(ctx: &Ctx, p: &Value) -> RpcResult {
    on(ctx)?;
    let t = target(ctx, p)?;
    let cleared = tg::forget(&ctx.core.telegram, &t.addr);
    tg::save_now(&ctx.core).await?;
    Ok(json!({"cleared": cleared}))
}

fn linked(ctx: &Ctx, addr: &str) -> Result<(), RpcError> {
    if ctx.core.telegram.lock().saved.links.contains_key(addr) {
        Ok(())
    } else {
        Err(RpcError::new("not_found", format!("{addr} is not linked to Telegram")).hint("rgn telegram link <tab> --chat <id>"))
    }
}

/// `telegram.link.mute {terminal, kind, muted}`.
pub async fn link_mute(ctx: &Ctx, p: &Value) -> RpcResult {
    on(ctx)?;
    let t = target(ctx, p)?;
    linked(ctx, &t.addr)?;
    let kind = need_str(p, "kind")?;
    if !store::KINDS.contains(&kind) {
        return Err(RpcError::invalid(format!("kind must be one of {}", store::KINDS.join(", "))));
    }
    let muted = match p.get("muted") {
        None | Some(Value::Null) => true,
        Some(_) => bool_param(p, "muted")?,
    };
    tg::with_link(&ctx.core.telegram, &t.addr, |l| {
        l.muted.retain(|k| k != kind);
        if muted {
            l.muted.push(kind.to_string());
        }
    });
    tg::save_now(&ctx.core).await?;
    Ok(tg::link_view(&ctx.core, &t.addr))
}

/// `telegram.link.approve {terminal, user, allow}`: allow a sender (and type
/// what they wrote, when it is less than 10 minutes old) or refuse them.
pub async fn link_approve(ctx: &Ctx, p: &Value) -> RpcResult {
    on(ctx)?;
    let t = target(ctx, p)?;
    linked(ctx, &t.addr)?;
    let user = p.get("user").and_then(Value::as_i64).filter(|u| *u > 0).ok_or_else(|| RpcError::invalid("user must be a Telegram user id"))?;
    let allow = match p.get("allow") {
        None | Some(Value::Null) => true,
        Some(_) => bool_param(p, "allow")?,
    };
    let now = crate::store::now_ms();
    let held = tg::with_link(&ctx.core.telegram, &t.addr, |l| {
        l.expire(now);
        let held: Vec<String> = l.pending.iter().filter(|pd| pd.user == user).map(|pd| pd.text.clone()).collect();
        l.pending.retain(|pd| pd.user != user);
        if allow {
            l.refused.retain(|r| *r != user);
            if !l.allow.contains(&user) {
                l.allow.push(user);
            }
        } else {
            l.allow.retain(|a| *a != user);
            if !l.refused.contains(&user) {
                l.refused.push(user);
            }
        }
        held
    });
    tg::save_now(&ctx.core).await?;
    if allow {
        for text in held {
            tg::poll::type_into(&ctx.core, &t.addr, text, tg::poll::Who::Person);
        }
    }
    Ok(tg::link_view(&ctx.core, &t.addr))
}

/// `telegram.link.test {terminal}`: one message to the chat, now.
pub async fn link_test(ctx: &Ctx, p: &Value) -> RpcResult {
    on(ctx)?;
    let core = &ctx.core;
    let t = target(ctx, p)?;
    linked(ctx, &t.addr)?;
    let (token, chat, enabled, redactor) = {
        let i = core.telegram.lock();
        let l = &i.saved.links[&t.addr];
        (i.tokens.for_link(&t.addr, l).map(String::from), l.chat, i.saved.enabled, i.redactor.clone())
    };
    if !enabled {
        return Err(RpcError::new("disabled", "the Telegram bridge is turned off in Settings > General > Telegram"));
    }
    let token = token.ok_or_else(|| RpcError::new("needs_token", "no bot token for this tab").hint("set the tab's own, or the general one in Settings > General > Telegram"))?;
    let chat = chat.ok_or_else(|| RpcError::new("needs_chat", "no chat id for this tab"))?;
    let tab = tg::tab_name(core, &t.addr);
    let line = text::quiet_mentions(&redactor.apply(&format!("🔗 Regina: {tab} on {} is linked to this chat.", core.ident.name)));
    let r = core
        .telegram
        .api()
        .call(&token, "sendMessage", &json!({"chat_id": chat, "text": line}), std::time::Duration::from_secs(20))
        .await
        .map_err(|e| RpcError::new("telegram", format!("the test message was not sent: {}", e.reason())))?;
    if let Some(id) = r["message_id"].as_i64() {
        tg::with_link(&core.telegram, &t.addr, |l| l.remember_sent(chat, id, "notice"));
    }
    Ok(json!({"sent": true}))
}
