//! JSON-RPC API handlers for Regina Custom Blocks (`block.*`).

use super::{Ctx, bool_param, need_str, str_param, strings_param, u64_param};
use regina_proto::blocks::BlockParadigm;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};

pub async fn register(ctx: &Ctx, p: &Value) -> RpcResult {
    let url = need_str(p, "url")?;
    ctx.core.blocks.register(&ctx.core, url).await
}

pub async fn unregister(ctx: &Ctx, p: &Value) -> RpcResult {
    let url = need_str(p, "url")?;
    let removed = ctx.core.blocks.unregister(&ctx.core, url);
    Ok(json!({"removed": removed, "url": url}))
}

pub async fn types(ctx: &Ctx) -> RpcResult {
    Ok(json!({"types": ctx.core.blocks.types()}))
}

pub async fn list(ctx: &Ctx) -> RpcResult {
    Ok(json!({"blocks": ctx.core.blocks.list()}))
}

pub async fn new_block(ctx: &Ctx, p: &Value) -> RpcResult {
    let block_type = need_str(p, "type")?;
    let paradigm = match str_param(p, "paradigm")? {
        Some(s) => Some(
            BlockParadigm::parse(s)
                .ok_or_else(|| RpcError::invalid(format!("invalid paradigm {s:?}: expected \"tui\" or \"gui\"")))?,
        ),
        None => None,
    };
    let title = str_param(p, "title")?.map(String::from);
    let params = p.get("params").cloned().unwrap_or_else(|| json!({}));
    ctx.core
        .blocks
        .create(&ctx.core, block_type, paradigm, title, params)
        .await
}

pub async fn get(ctx: &Ctx, p: &Value) -> RpcResult {
    let id = need_str(p, "id")?;
    ctx.core.blocks.get(id)
}

pub async fn draw(ctx: &Ctx, p: &Value) -> RpcResult {
    let id = need_str(p, "id")?;
    let cols = u64_param(p, "cols")?.unwrap_or(80).clamp(20, 400) as u16;
    let rows = u64_param(p, "rows")?.unwrap_or(24).clamp(5, 200) as u16;
    let focused = bool_param(p, "focused")?;
    ctx.core.blocks.draw(&ctx.core, id, cols, rows, focused).await
}

pub async fn render(ctx: &Ctx, p: &Value) -> RpcResult {
    let id = need_str(p, "id")?;
    let width = u64_param(p, "width")?.map(|v| v.min(10000) as u32);
    let height = u64_param(p, "height")?.map(|v| v.min(10000) as u32);
    ctx.core.blocks.render(&ctx.core, id, width, height).await
}

pub async fn key(ctx: &Ctx, p: &Value) -> RpcResult {
    let id = need_str(p, "id")?;
    let k = need_str(p, "key")?;
    let modifiers = strings_param(p, "modifiers")?.unwrap_or_default();
    let text = str_param(p, "text")?.map(String::from);
    ctx.core.blocks.key(&ctx.core, id, k, modifiers, text).await
}

pub async fn input(ctx: &Ctx, p: &Value) -> RpcResult {
    let id = need_str(p, "id")?;
    let text = need_str(p, "text")?;
    ctx.core.blocks.input(&ctx.core, id, text, 0).await
}

pub async fn action(ctx: &Ctx, p: &Value) -> RpcResult {
    let id = need_str(p, "id")?;
    let act = need_str(p, "action")?;
    let payload = p.get("payload").cloned().unwrap_or_else(|| json!({}));
    ctx.core.blocks.action(&ctx.core, id, act, payload).await
}

pub async fn call(ctx: &Ctx, p: &Value) -> RpcResult {
    let id = need_str(p, "id")?;
    let method = need_str(p, "method")?;
    let params = p.get("params").cloned().unwrap_or_else(|| json!({}));
    ctx.core.blocks.call(&ctx.core, id, method, params, 0).await
}

pub async fn paradigm(ctx: &Ctx, p: &Value) -> RpcResult {
    let id = need_str(p, "id")?;
    let raw = need_str(p, "paradigm")?;
    let paradigm = BlockParadigm::parse(raw)
        .ok_or_else(|| RpcError::invalid(format!("invalid paradigm {raw:?}: expected \"tui\" or \"gui\"")))?;
    ctx.core.blocks.set_paradigm(&ctx.core, id, paradigm)
}

pub async fn reload(ctx: &Ctx, p: &Value) -> RpcResult {
    let url = str_param(p, "url")?;
    ctx.core.blocks.reload(&ctx.core, url).await
}

pub async fn close(ctx: &Ctx, p: &Value) -> RpcResult {
    let id = need_str(p, "id")?;
    ctx.core.blocks.close(&ctx.core, id).await
}

pub async fn server_info(ctx: &Ctx) -> RpcResult {
    Ok(ctx.core.blocks.bridge_info())
}
