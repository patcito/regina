//! Copy pieces live beside the destination for an atomic final rename.
//! Only staging files recorded in this core's private state can be collected.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

pub(super) const IDLE: Duration = Duration::from_secs(600);
pub(super) static WRITES: Mutex<()> = Mutex::new(());

#[derive(serde::Deserialize, serde::Serialize)]
pub(super) struct Stage {
    pub(super) target: PathBuf,
    pub(super) part: PathBuf,
}

pub(super) fn record(state: &Path, transfer: &str) -> PathBuf {
    state.join("file-copies").join(transfer)
}

pub(super) fn start(record: &Path, target: &Path) -> io::Result<(Stage, File)> {
    let records = record.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let dir = target.parent().ok_or(io::ErrorKind::InvalidInput)?;
    crate::platform::private_dir(records)?;
    let stage = Stage {
        target: target.to_owned(),
        part: dir.join(format!(".hc-copy-{}{}", crate::platform::random_hex(), crate::platform::random_hex())),
    };
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if target.exists() {
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    }
    let file = options.open(&stage.part)?;
    if let Err(error) = crate::paths::write_atomic(record, &serde_json::to_vec(&stage)?) {
        let _ = fs::remove_file(&stage.part);
        return Err(error);
    }
    Ok((stage, file))
}

pub(super) fn load(record: &Path) -> io::Result<Option<Stage>> {
    let Some(stage): Option<Stage> = crate::paths::read_state(record)? else { return Ok(None) };
    let valid_name = stage
        .part
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".hc-copy-"))
        .is_some_and(crate::put::valid_handle);
    if !valid_name || !stage.target.is_absolute() || stage.part.parent() != stage.target.parent() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid copy staging record"));
    }
    Ok(Some(stage))
}

pub(super) fn remove(record: &Path, stage: &Stage) -> io::Result<()> {
    remove_file(&stage.part)?;
    remove_file(record)
}

fn remove_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// On restart all previous writes were interrupted. During normal operation,
/// collect only writes that stopped receiving chunks and leave live ones alone.
pub(crate) fn sweep(state: &Path, cutoff: Option<SystemTime>) {
    let _guard = WRITES.lock().unwrap_or_else(|p| p.into_inner());
    for entry in fs::read_dir(state.join("file-copies")).into_iter().flatten().flatten() {
        if !entry.file_name().to_str().is_some_and(crate::put::valid_handle) {
            continue;
        }
        let record = entry.path();
        let Ok(Some(stage)) = load(&record) else { continue };
        if let Some(cutoff) = cutoff
            && fs::symlink_metadata(&stage.part).and_then(|m| m.modified()).is_ok_and(|t| t > cutoff)
        {
            continue;
        }
        let _ = remove(&record, &stage);
    }
}
