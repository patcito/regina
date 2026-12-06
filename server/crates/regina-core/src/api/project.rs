//! project.icon (COMPAT A5): the icon of the project a folder is in, for the apps' sidebar.
//! The search ([`crate::project_icon`]) runs on a blocking thread, a few at a time, and its
//! answer is kept a while per folder asked about, so a sidebar that asks again costs nothing.

use super::{Ctx, need_str};
use base64::Engine;
use regina_proto::{RpcError, RpcResult};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
/// How long an answer is kept (per folder asked about).
const KEEP: Duration = Duration::from_secs(120);
/// How many answers are kept.
const KEPT: usize = 512;

/// Searches run at once; a call past them waits its turn.
static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

type Answer = (Option<PathBuf>, Option<crate::project_icon::Icon>);

static KEPT_ANSWERS: Mutex<Option<HashMap<PathBuf, (Instant, Answer)>>> = Mutex::new(None);

fn kept(cwd: &Path) -> Option<Answer> {
    let g = KEPT_ANSWERS.lock().unwrap();
    let (at, a) = g.as_ref()?.get(cwd)?;
    (at.elapsed() < KEEP).then(|| a.clone())
}

fn keep(cwd: PathBuf, a: Answer) {
    let mut g = KEPT_ANSWERS.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    if m.len() >= KEPT {
        m.retain(|_, (at, _)| at.elapsed() < KEEP);
        if m.len() >= KEPT {
            m.clear();
        }
    }
    m.insert(cwd, (Instant::now(), a));
}

/// `project.icon {cwd}` → `{root, icon}`: `root` is the project's folder (null when the folder is
/// nobody's project: the home folder, `/`, a system folder, or a folder that does not exist), `icon`
/// null or `{mime, data, name, bytes}` with `data` base64 of at most 64 KiB.
pub async fn icon(_ctx: &Ctx, p: &Value) -> RpcResult {
    let cwd = need_str(p, "cwd")?;
    if cwd.is_empty() || cwd.len() > 4096 || cwd.contains('\0') {
        return Err(RpcError::invalid("cwd must be a folder's path"));
    }
    let home = crate::paths::home();
    let cwd = match cwd.strip_prefix('~') {
        Some("") => home.clone(),
        Some(rest) if rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(cwd),
    };
    if !cwd.is_absolute() {
        return Err(RpcError::invalid("cwd must be an absolute path"));
    }
    let answer = match kept(&cwd) {
        Some(a) => a,
        None => {
            let _slot = SLOTS.acquire().await.map_err(|_| RpcError::internal("closed"))?;
            let at = cwd.clone();
            let a = tokio::task::spawn_blocking(move || match crate::project_icon::detect(&at, &home, crate::project_icon::SEARCH_TIME) {
                Some((root, icon)) => (Some(root), icon),
                None => (None, None),
            })
            .await
            .map_err(|_| RpcError::internal("the icon search failed"))?;
            keep(cwd, a.clone());
            a
        }
    };
    let (root, icon) = answer;
    Ok(json!({
        "root": root.map(|r| r.to_string_lossy().into_owned()),
        "icon": icon.map(|i| json!({
            "mime": i.mime,
            "data": B64.encode(&i.bytes),
            "name": i.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            "bytes": i.bytes.len(),
        })),
    }))
}
