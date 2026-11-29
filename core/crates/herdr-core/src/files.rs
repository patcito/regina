//! `file.read`, `file.write`, `file.edit`: an agent's hands on files on the
//! machine that has them, whatever harness it runs in.

use crate::api::{Edit, FileAt, FileEditParams, FileReadParams, FileReadResult, FileResult, FileWriteParams};
use crate::rpc::RpcError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Raw bytes one read gives or one write takes (inline in one message).
pub const MAX_BYTES: usize = 8 << 20;
/// Files read whole for read and edit.
const MAX_FILE: u64 = 64 << 20;

pub fn read(p: FileReadParams, from_afar: bool) -> Result<FileReadResult, RpcError> {
    let path = resolve(&p.at, from_afar);
    let text = text_of(&path)?;
    lines(&text, p.offset.unwrap_or(1), p.limit.unwrap_or(usize::MAX), MAX_BYTES)
}

pub fn write(p: FileWriteParams, from_afar: bool) -> Result<FileResult, RpcError> {
    let bytes = crate::put::decode(&p.data).ok_or_else(|| RpcError::invalid_params("data is not base64"))?;
    if bytes.len() > MAX_BYTES {
        return Err(RpcError::invalid_params(format!("at most {} MB per write", MAX_BYTES >> 20)));
    }
    let path = resolve(&p.at, from_afar);
    swap_in(&path, &bytes)
}

pub fn edit(p: FileEditParams, from_afar: bool) -> Result<FileResult, RpcError> {
    let path = resolve(&p.at, from_afar);
    let edited = apply(&text_of(&path)?, &p.edits)?;
    swap_in(&path, edited.as_bytes())
}

/// Relative paths start at `cwd`, as exec's programs do.
fn resolve(at: &FileAt, from_afar: bool) -> PathBuf {
    Path::new(&crate::exec::folder(at.cwd.as_deref(), from_afar)).join(&at.path)
}

fn io(path: &Path, e: std::io::Error) -> RpcError {
    match e.kind() {
        std::io::ErrorKind::NotFound => {
            RpcError::new("not_found", format!("no file {}", path.display()), "check the path, or hc exec ls")
        }
        _ => RpcError::new("io", format!("{}: {e}", path.display()), ""),
    }
}

/// A regular file's text: a pipe or device could block or never end.
fn text_of(path: &Path) -> Result<String, RpcError> {
    use std::io::Read;
    // Checked before opening: opening a pipe already waits for a writer.
    if !std::fs::metadata(path).map_err(|e| io(path, e))?.is_file() {
        return Err(RpcError::invalid_params(format!("{} is not a regular file", path.display())));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| io(path, e))?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io(path, e))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(RpcError::invalid_params(format!("{} is over {} MB", path.display(), MAX_FILE >> 20)));
    }
    String::from_utf8(bytes).map_err(|_| {
        RpcError::new("not_text", format!("{} is not UTF-8 text", path.display()), "for bytes: hc exec cat")
    })
}

/// Lines `first..` of `text`, at most `limit` of them and `max` bytes as
/// JSON (whole lines; a control character takes six), so a reply always
/// fits in a frame.
fn lines(text: &str, first: usize, limit: usize, max: usize) -> Result<FileReadResult, RpcError> {
    let total = text.split_inclusive('\n').count();
    if first == 0 || (first > total && first > 1) {
        return Err(RpcError::invalid_params(format!("offset {first}: the file has {total} lines")));
    }
    let json_len =
        |line: &str| line.len() + 5 * line.bytes().filter(|b| *b < 0x20 || *b == b'"' || *b == b'\\').count();
    let (mut out, mut size) = (String::new(), 0);
    for line in text.split_inclusive('\n').skip(first - 1).take(limit) {
        size += json_len(line);
        if size > max {
            break;
        }
        out.push_str(line);
    }
    let given = out.split_inclusive('\n').count();
    if given == 0 && limit > 0 && first <= total {
        return Err(RpcError::invalid_params(format!("line {first} is over {} MB", max >> 20)));
    }
    Ok(FileReadResult { text: out, first, last: first + given - 1, lines: total })
}

/// All edits, each found exactly once in `text` as it is, or none.
fn apply(text: &str, edits: &[Edit]) -> Result<String, RpcError> {
    if edits.is_empty() {
        return Err(RpcError::invalid_params("no edits"));
    }
    let which = |i: usize| if edits.len() == 1 { "the old text".to_string() } else { format!("edit {}", i + 1) };
    let failed = |message: String, hint: &str| RpcError::new("edit_failed", message, hint);
    let mut spans = Vec::new();
    for (i, e) in edits.iter().enumerate() {
        if e.old.is_empty() {
            return Err(RpcError::invalid_params(format!("{}: old is empty", which(i))));
        }
        match found(text, &e.old) {
            (_, 0) => return Err(failed(format!("{} is not in the file", which(i)), "read it again: exact text")),
            (at, 1) => spans.push((at, at + e.old.len(), i)),
            (_, n) => return Err(failed(format!("{} is in the file {n} times", which(i)), "add lines around it")),
        }
    }
    spans.sort();
    if let Some(w) = spans.windows(2).find(|w| w[1].0 < w[0].1) {
        return Err(failed(format!("edits {} and {} overlap", w[0].2 + 1, w[1].2 + 1), "make them one edit"));
    }
    let mut out = String::with_capacity(text.len());
    let mut done = 0;
    for (start, end, i) in spans {
        out.push_str(&text[done..start]);
        out.push_str(&edits[i].new);
        done = end;
    }
    out.push_str(&text[done..]);
    Ok(out)
}

/// Where `old` first starts in `text`, and how often it is there, overlapping
/// finds too (`aa` is twice in `aaa`).
fn found(text: &str, old: &str) -> (usize, usize) {
    let step = old.chars().next().map_or(1, char::len_utf8);
    let (mut first, mut n, mut from) = (0, 0, 0);
    while let Some(at) = text[from..].find(old) {
        if n == 0 {
            first = from + at;
        }
        n += 1;
        from += at + step;
    }
    (first, n)
}

/// The file a write lands in: through symlinks, even to a target not there yet.
fn through_links(path: &Path) -> PathBuf {
    let mut path = path.to_path_buf();
    for _ in 0..40 {
        match std::fs::read_link(&path) {
            Ok(to) => path = path.parent().map_or(to.clone(), |dir| dir.join(&to)),
            Err(_) => break,
        }
    }
    path
}

/// Writes beside the file and renames it in: a reader sees old or new, never
/// half. Through a symlink to its target; an existing file keeps its mode.
fn swap_in(path: &Path, bytes: &[u8]) -> Result<FileResult, RpcError> {
    let path = through_links(path);
    let dir = path.parent().ok_or_else(|| RpcError::invalid_params("a file, not a folder"))?;
    std::fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
    let name = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let tmp = dir.join(format!(".{name}.{}.hc", crate::platform::random_hex()));
    let mode = std::fs::metadata(&path).ok().map(|m| m.permissions());
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true);
    // Others never see the new content before it has the old file's mode.
    #[cfg(unix)]
    if mode.is_some() {
        std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o600);
    }
    let written = new
        .open(&tmp)
        .and_then(|mut f| std::io::Write::write_all(&mut f, bytes))
        .and_then(|()| mode.map_or(Ok(()), |m| std::fs::set_permissions(&tmp, m)))
        .and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(&path, e));
    }
    Ok(FileResult { path: path.display().to_string(), bytes: bytes.len() })
}

// Bytes in pieces: `file.read_bytes` gives any file a piece at a time, and
// `file.write_bytes` builds one beside its place and swaps it in at the last
// piece. `file.copy` (copy.rs) runs them between machines.

/// Raw bytes one `file.read_bytes` gives or one `file.write_bytes` takes.
pub const MAX_PIECE: usize = 1 << 20;

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct FileReadBytesParams {
    #[serde(flatten)]
    pub at: FileAt,
    /// The first byte to give, from 0.
    #[serde(default)]
    pub offset: u64,
    /// At most this many bytes (default and most: 1 MB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct FileBytesResult {
    /// The bytes, base64.
    pub data: String,
    pub offset: u64,
    /// How many bytes `data` holds.
    pub bytes: usize,
    /// The file's size now.
    pub size: u64,
    /// When it last changed (ms since the epoch; 0 when unknown): a reader in
    /// pieces checks it stays the same.
    pub modified_ms: u64,
    /// Nothing after these bytes.
    pub eof: bool,
}

#[derive(Serialize, Deserialize, JsonSchema)]
pub struct FileWriteBytesParams {
    #[serde(flatten)]
    pub at: FileAt,
    /// The caller's name for this write, 16 to 64 hex characters: its pieces
    /// gather beside the file under it.
    pub transfer: String,
    /// Where these bytes go: exactly the bytes received so far (0 starts over).
    #[serde(default)]
    pub offset: u64,
    /// The bytes, base64; at most 1 MB raw.
    #[serde(default)]
    pub data: String,
    /// The last piece: the file is swapped in whole.
    #[serde(default)]
    pub last: bool,
    /// Give it up: what came is removed.
    #[serde(default)]
    pub abort: bool,
}

pub fn read_bytes(p: FileReadBytesParams, from_afar: bool) -> Result<FileBytesResult, RpcError> {
    use std::io::{Read, Seek};
    let path = resolve(&p.at, from_afar);
    let meta = std::fs::metadata(&path).map_err(|e| io(&path, e))?;
    if !meta.is_file() {
        return Err(RpcError::invalid_params(format!("{} is not a regular file", path.display())));
    }
    let limit = p.limit.unwrap_or(MAX_PIECE).min(MAX_PIECE);
    let mut f = std::fs::File::open(&path).map_err(|e| io(&path, e))?;
    f.seek(std::io::SeekFrom::Start(p.offset)).map_err(|e| io(&path, e))?;
    let mut bytes = Vec::new();
    f.take(limit as u64).read_to_end(&mut bytes).map_err(|e| io(&path, e))?;
    let size = meta.len();
    Ok(FileBytesResult {
        data: crate::put::encode(&bytes),
        offset: p.offset,
        bytes: bytes.len(),
        size,
        modified_ms: modified_ms(&meta),
        eof: p.offset + bytes.len() as u64 >= size,
    })
}

fn modified_ms(meta: &std::fs::Metadata) -> u64 {
    let since = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
    since.map_or(0, |d| d.as_millis() as u64)
}

/// Pieces of a write to this file nobody added to for this long were given up:
/// their copy failed where its abort could not reach (a line gone, a core gone).
const STALE: std::time::Duration = std::time::Duration::from_secs(60);

/// Removes given-up pieces beside `name` (`.<name>.<hex>.hc`), so failed
/// copies cannot pile up: a live copy adds a piece far more often than STALE.
fn forget_stale(dir: &Path, name: &str, keep: &Path) {
    let (start, end) = (format!(".{name}."), ".hc");
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().into_owned();
        let hex = file.strip_prefix(&start).and_then(|f| f.strip_suffix(end)).unwrap_or_default();
        let idle = entry.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.elapsed().ok());
        if entry.path() != keep && !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) && idle > Some(STALE) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub fn write_bytes(p: FileWriteBytesParams, from_afar: bool) -> Result<FileResult, RpcError> {
    use std::io::Write;
    if !crate::put::valid_handle(&p.transfer) {
        return Err(RpcError::invalid_params("transfer: 16 to 64 hex characters"));
    }
    let path = through_links(&resolve(&p.at, from_afar));
    let dir = path.parent().ok_or_else(|| RpcError::invalid_params("a file, not a folder"))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let part = dir.join(format!(".{name}.{}.hc", p.transfer));
    if p.abort {
        let _ = std::fs::remove_file(&part);
        return Ok(FileResult { path: path.display().to_string(), bytes: 0 });
    }
    let bytes = crate::put::decode(&p.data).ok_or_else(|| RpcError::invalid_params("data is not base64"))?;
    if bytes.len() > MAX_PIECE {
        return Err(RpcError::invalid_params(format!("at most {} MB per piece", MAX_PIECE >> 20)));
    }
    std::fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
    if p.offset == 0 {
        forget_stale(dir, &name, &part);
    }
    let had = std::fs::metadata(&part).map_or(0, |m| m.len());
    if p.offset != 0 && p.offset != had {
        return Err(RpcError::invalid_params(format!("offset {}: {had} bytes came so far", p.offset)));
    }
    let mode = std::fs::metadata(&path).ok().map(|m| m.permissions());
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create(true);
    if p.offset == 0 {
        open.truncate(true);
    } else {
        open.append(true);
    }
    // Others never see the new content before it has the old file's mode.
    #[cfg(unix)]
    if mode.is_some() {
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    }
    let written = open.open(&part).and_then(|mut f| f.write_all(&bytes));
    let done = written.and_then(|()| match p.last {
        true => {
            mode.map_or(Ok(()), |m| std::fs::set_permissions(&part, m)).and_then(|()| std::fs::rename(&part, &path))
        }
        false => Ok(()),
    });
    if let Err(e) = done {
        let _ = std::fs::remove_file(&part);
        return Err(io(&path, e));
    }
    Ok(FileResult { path: path.display().to_string(), bytes: (p.offset as usize) + bytes.len() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edits(pairs: &[(&str, &str)]) -> Vec<Edit> {
        pairs.iter().map(|(old, new)| Edit { old: old.to_string(), new: new.to_string() }).collect()
    }

    #[test]
    fn edits_each_match_once_in_the_original_and_never_overlap() {
        let text = "a b c\nd b e\n";
        assert_eq!(apply(text, &edits(&[("a", "A"), ("e\n", "E\n")])).unwrap(), "A b c\nd b E\n");
        assert_eq!(apply(text, &edits(&[("a", "b"), ("b c", "x")])).unwrap(), "b x\nd b e\n", "matched as it was");
        assert_eq!(apply("aaa", &edits(&[("aa", "X")])).unwrap_err().message, "the old text is in the file 2 times");
        let kind = |pairs: &[(&str, &str)]| {
            let e = apply(text, &edits(pairs)).unwrap_err();
            (e.kind, e.message)
        };
        assert_eq!(kind(&[("z", "")]), ("edit_failed".into(), "the old text is not in the file".into()));
        assert_eq!(kind(&[("a", "A"), (" b ", "")]), ("edit_failed".into(), "edit 2 is in the file 2 times".into()));
        assert_eq!(kind(&[("a b", ""), ("b c", "")]), ("edit_failed".into(), "edits 1 and 2 overlap".into()));
        assert_eq!(kind(&[("", "x")]).0, "invalid_params");
    }

    #[test]
    fn reads_give_whole_lines_from_an_offset_within_a_byte_cap() {
        let r = lines("1\n2\n3\n4", 2, 2, 100).unwrap();
        assert_eq!((r.text.as_str(), r.first, r.last, r.lines), ("2\n3\n", 2, 3, 4));
        let r = lines("1\n2\n3\n4", 1, usize::MAX, 15).unwrap();
        assert_eq!((r.text.as_str(), r.last), ("1\n2\n", 2), "cut at a line");
        let r = lines("1\n\u{1}\n", 1, usize::MAX, 9).unwrap();
        assert_eq!(r.text, "1\n", "its JSON size counts: \\u0001\\n is 12 bytes");
        assert_eq!(lines("\u{1}\u{1}\n", 1, usize::MAX, 9).err().map(|e| e.kind), Some("invalid_params".into()));
        let r = lines("", 1, usize::MAX, 100).unwrap();
        assert_eq!((r.text.as_str(), r.first, r.last, r.lines), ("", 1, 0, 0));
        assert_eq!(lines("1\n", 3, 1, 100).err().map(|e| e.kind), Some("invalid_params".into()));
    }

    #[test]
    fn writes_in_pieces_land_whole_at_the_last_and_take_only_the_next_offset() {
        let dir = crate::test_tmp().join(format!("hc-bytes-{}", crate::platform::random_hex()));
        let file = dir.join("out.bin");
        let piece = |offset: u64, data: &[u8], last: bool, abort: bool| FileWriteBytesParams {
            at: FileAt { path: file.display().to_string(), on: None, cwd: None },
            transfer: "0123456789abcdef".into(),
            offset,
            data: crate::put::encode(data),
            last,
            abort,
        };
        assert_eq!(write_bytes(piece(0, b"ab", false, false), false).unwrap().bytes, 2);
        assert!(!file.exists(), "nothing lands before the last piece");
        let e = write_bytes(piece(5, b"x", false, false), false).err().unwrap();
        assert_eq!(e.message, "offset 5: 2 bytes came so far");
        write_bytes(piece(2, b"cd", true, false), false).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"abcd");
        write_bytes(piece(0, b"zz", false, false), false).unwrap();
        write_bytes(piece(0, b"", false, true), false).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "abort removed the pieces");
        assert_eq!(std::fs::read(&file).unwrap(), b"abcd", "and left the file as it was");
        let r =
            read_bytes(FileReadBytesParams { at: piece(0, b"", false, false).at, offset: 1, limit: Some(2) }, false);
        let r = r.unwrap();
        assert_eq!((crate::put::decode(&r.data).unwrap(), r.size, r.eof), (b"bc".to_vec(), 4, false));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_new_write_forgets_pieces_of_writes_given_up_beside_it() {
        let dir = crate::test_tmp().join(format!("hc-stale-{}", crate::platform::random_hex()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        let given_up = dir.join(".out.bin.aaaaaaaaaaaaaaaa.hc");
        let live = dir.join(".out.bin.bbbbbbbbbbbbbbbb.hc");
        let other = dir.join(".other.bin.cccccccccccccccc.hc");
        for f in [&given_up, &live, &other] {
            std::fs::write(f, b"piece").unwrap();
        }
        for f in [&given_up, &other] {
            std::fs::File::options().write(true).open(f).unwrap().set_modified(old).unwrap();
        }
        let p = FileWriteBytesParams {
            at: FileAt { path: dir.join("out.bin").display().to_string(), on: None, cwd: None },
            transfer: "0123456789abcdef".into(),
            offset: 0,
            data: crate::put::encode(b"new"),
            last: false,
            abort: false,
        };
        write_bytes(p, false).unwrap();
        assert!(!given_up.exists(), "a write given up a while ago is forgotten");
        assert!(live.exists(), "one still being written is not");
        assert!(other.exists(), "nor another file's");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
