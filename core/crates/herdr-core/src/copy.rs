//! `file.copy`: a file from here or a machine to here or a machine, in
//! pieces (`file.read_bytes`, `file.write_bytes`) through this core, so any
//! size goes over any line without holding it up. The copy lands whole or
//! not at all.

use crate::api::{Call, FileAt};
use crate::rpc::RpcError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The most one copy carries.
pub const MAX_COPY: u64 = 4 << 30;

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct FileCopyParams {
    /// The file to copy.
    pub from: FileAt,
    /// Where it goes. A path ending in `/` is a folder: the file keeps its name there.
    pub to: FileAt,
}

#[derive(Serialize, JsonSchema)]
pub struct FileCopyResult {
    /// The file written, absolute, on its machine.
    pub path: String,
    pub bytes: u64,
}

/// One call to the side `at` names: here, or over its machine's line.
async fn on(core: &Call<'_>, at: &FileAt, method: &str, mut params: Value) -> Result<Value, RpcError> {
    params["path"] = at.path.clone().into();
    if let Some(cwd) = &at.cwd {
        params["cwd"] = cwd.clone().into();
    }
    if let Some(machine) = &at.on {
        params["on"] = machine.clone().into();
    }
    match crate::remote::route(core, method, &params)? {
        Some((to, params)) => crate::remote::forward_to(core, &to, method, params).await,
        None => here(core.paths.state.clone(), method, params).await,
    }
}

async fn here(state: std::path::PathBuf, method: &str, params: Value) -> Result<Value, RpcError> {
    let method = method.to_string();
    let run = move || {
        match method.as_str() {
            "file.read_bytes" => {
                serde_json::to_value(crate::files::read_bytes(crate::rpc::parse_params(params)?, false)?)
            }
            _ => serde_json::to_value(crate::files::write_bytes(&state, crate::rpc::parse_params(params)?, false)?),
        }
        .map_err(|e| RpcError::internal(e.to_string()))
    };
    tokio::task::spawn_blocking(run).await.map_err(|e| RpcError::internal(e.to_string()))?
}

/// `to`, with the file's name added when it names a folder.
fn target(from: &FileAt, to: &FileAt) -> FileAt {
    let name = from.path.rsplit(['/', '\\']).next().unwrap_or_default();
    let folder = to.path.ends_with('/') || to.path.ends_with('\\') || matches!(to.path.as_str(), "." | "..");
    let path = match folder {
        true if to.path.ends_with(['/', '\\']) => format!("{}{name}", to.path),
        true => format!("{}/{name}", to.path),
        false => to.path.clone(),
    };
    FileAt { path, on: to.on.clone(), cwd: to.cwd.clone() }
}

pub(crate) async fn file_copy(core: &Call<'_>, p: FileCopyParams) -> Result<FileCopyResult, RpcError> {
    let to = target(&p.from, &p.to);
    let first = on(core, &p.from, "file.read_bytes", json!({"offset": 0})).await?;
    let size = first["size"].as_u64().unwrap_or(0);
    if size > MAX_COPY {
        return Err(RpcError::new(
            "too_big",
            format!("{} is {} MB: a copy carries at most {} MB", p.from.path, size >> 20, MAX_COPY >> 20),
            "split it, or rgn exec there",
        ));
    }
    let transfer = format!("{}{}", crate::platform::random_hex(), crate::platform::random_hex());
    let copied = carry(core, &p.from, &to, &transfer, first).await;
    if copied.is_err() {
        let _ = on(core, &to, "file.write_bytes", json!({"transfer": transfer, "abort": true})).await;
    }
    copied
}

async fn carry(
    core: &Call<'_>,
    from: &FileAt,
    to: &FileAt,
    transfer: &str,
    first: Value,
) -> Result<FileCopyResult, RpcError> {
    let (size, modified) = (first["size"].clone(), first["modified_ms"].clone());
    let mut piece = first;
    let mut offset = 0u64;
    loop {
        let eof = piece["eof"] == true;
        let write = json!({"transfer": transfer, "offset": offset, "data": piece["data"], "last": eof});
        let written = on(core, to, "file.write_bytes", write).await?;
        offset += piece["bytes"].as_u64().unwrap_or(0);
        if eof {
            return Ok(FileCopyResult { path: written["path"].as_str().unwrap_or_default().into(), bytes: offset });
        }
        piece = on(core, from, "file.read_bytes", json!({"offset": offset})).await?;
        if piece["size"] != size || piece["modified_ms"] != modified {
            return Err(RpcError::new(
                "changed",
                format!("{} changed while it was copied", from.path),
                "copy it again once it is still",
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(path: &str) -> FileAt {
        FileAt { path: path.into(), on: None, cwd: None }
    }

    #[test]
    fn a_folder_destination_keeps_the_files_name() {
        assert_eq!(target(&at("/srv/app/x.log"), &at("out/")).path, "out/x.log");
        assert_eq!(target(&at("x.log"), &at(".")).path, "./x.log");
        assert_eq!(target(&at("/a/x.log"), &at("/b/y.log")).path, "/b/y.log");
    }
}
