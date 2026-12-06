//! A project's icon, for the apps' sidebar (`project.icon`, COMPAT A5).
//!
//! The heuristic is prettymux's (`src/gtk/project_icon_cache.c` in
//! github.com/patcito/prettymux, GPL-3.0; this is a fresh implementation in
//! Rust of the same rules, not a copy of its code):
//!
//! 1. **The project's root.** From the folder asked about, walk up to the
//!    nearest folder holding a project marker (`.git`, `package.json`,
//!    `Cargo.toml`, `go.mod`, ...). Without one, the nearest folder that looks
//!    like it holds icons (a `public`, `assets`, `icons`... folder, or a
//!    `favicon.*`, `icon.*`, `logo.*` file), else the folder itself. The home
//!    folder, `/` and the system's top folders (`/tmp`, `/usr`, ...) have no
//!    icon. Unlike prettymux the walk stops below the home folder, so a home
//!    with a `package.json` never makes all of it one project.
//! 2. **The candidates.** First the well-known names (`favicon.ico`,
//!    `favicon.png`, `favicon.svg`, `favicon.webp`, `apple-touch-icon*.png`,
//!    `icon.*`, `logo.*`) in the root and its usual folders (`public`,
//!    `public/icons`, `assets/img`, `static`, ...); an exact `favicon.ico` or
//!    `favicon.png` in the root ends the search. Then a breadth-first walk of
//!    the root (hidden entries and build or dependency folders such as
//!    `node_modules`, `target`, `dist` skipped), at most 6 folders deep and 3
//!    seconds long.
//! 3. **The ranking.** A file must be a `.png`, `.svg`, `.ico` or `.webp` and
//!    either be named like an icon (`favicon*`, `icon*`, `logo*`,
//!    `apple-touch-icon*`) or sit in an icon-ish folder. Lower scores win: the
//!    well-known names in their order, then other icon-like names, then other
//!    pictures; `public/`, `assets/`, `static/`, `icons/`, `img/`, `logo/` in
//!    its path lower it, `dark` or `light` raise it (a theme variant).
//!
//! What this adds for a remote app: nothing is read outside the root (a link
//! that leads out of it is skipped), only regular files are opened, every
//! read is capped, the picture is checked by its bytes and not its name, and
//! what is sent is small: PNG, WebP and SVG files as they are when they are
//! at most [`MAX_ICON_BYTES`], an `.ico`'s best PNG entry, or its best bitmap
//! entry decoded here (bounds-checked) and sent as a small PNG. An SVG that
//! could load anything (scripts, external references, entities) is refused.
//! When the best candidate cannot be sent the next one is tried.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The most an icon sent to an app may weigh (raw bytes, before base64).
pub const MAX_ICON_BYTES: usize = 64 * 1024;
/// The most read of an `.ico` file (its entries are taken out of it).
pub const MAX_ICO_BYTES: u64 = 1024 * 1024;
/// The largest side of a PNG or an `.ico` entry taken.
pub const MAX_SIDE: u32 = 2048;
/// The side an `.ico` bitmap entry is scaled down to (at most).
pub const BITMAP_SIDE: u32 = 64;
/// How long one search may walk the root.
pub const SEARCH_TIME: Duration = Duration::from_secs(3);
/// How many directory entries one search may look at.
pub const SEARCH_ENTRIES: usize = 20_000;
/// The folders below which the walk goes only in icon-ish folders, and its full depth.
const SHALLOW_DEPTH: usize = 3;
const MAX_DEPTH: usize = 6;
/// How many ranked candidates are tried, best first.
const TRIED: usize = 8;

const MARKERS: &[&str] = &[
    ".git", ".hg", ".svn", "package.json", "package-lock.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", "yarn.lock",
    "bun.lock", "bun.lockb", "pyproject.toml", "Cargo.toml", "go.mod", "composer.json", "mix.exs", "deno.json",
    "deno.jsonc",
];

/// The well-known names, best first (their place is their rank).
const NAMES: &[&str] = &[
    "favicon.ico", "favicon.png", "favicon.svg", "favicon.webp", "apple-touch-icon.png",
    "apple-touch-icon-precomposed.png", "icon.svg", "icon.png", "icon.ico", "logo.svg", "logo.png", "logo.ico",
];

const ICON_DIRS: &[&str] = &["public", "assets", "asset", "static", "img", "image", "images", "icon", "icons", "logo", "logos"];

const SKIPPED_DIRS: &[&str] = &[
    ".git", ".hg", ".svn", "node_modules", "vendor", "dist", "build", ".next", ".nuxt", ".cache", ".turbo", ".yarn",
    ".pnpm-store", "coverage", "target", "tmp", "temp", ".venv", "venv", "__pycache__",
];

const QUICK_DIRS: &[&str] = &[
    "", "public", "public/icons", "public/img", "public/images", "assets", "assets/icons", "assets/img",
    "assets/images", "static", "icons", "img", "images", "logo", "logos",
];

/// Folders that are nobody's project. Compared after canonicalize, so macOS's
/// real paths are listed too: `/tmp`, `/var` and `/etc` are links into `/private`.
const NOT_PROJECTS: &[&str] = &[
    "/", "/tmp", "/var/tmp", "/etc", "/usr", "/var", "/opt", "/dev", "/mnt", "/media", "/srv", "/home",
    "/private", "/private/tmp", "/private/var", "/private/var/tmp", "/private/etc", "/Users", "/Volumes",
];

/// An icon as sent: its media type and bytes, and the file it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Icon {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    pub path: PathBuf,
}

fn in_list(name: &str, list: &[&str]) -> bool {
    list.iter().any(|l| l.eq_ignore_ascii_case(name))
}

fn not_a_project(dir: &Path, home: &Path) -> bool {
    dir == home || NOT_PROJECTS.iter().any(|p| dir == Path::new(p))
}

fn has_marker(dir: &Path) -> bool {
    MARKERS.iter().any(|m| std::fs::symlink_metadata(dir.join(m)).is_ok())
}

fn has_icon_hint(dir: &Path) -> bool {
    ICON_DIRS.iter().any(|d| dir.join(d).is_dir()) || NAMES.iter().any(|n| regular(&dir.join(n)))
}

fn regular(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}

/// The project root of `cwd` (rule 1), or `None` for a folder that is nobody's project.
pub fn root_for(cwd: &Path, home: &Path) -> Option<PathBuf> {
    let dir = std::fs::canonicalize(cwd).ok()?;
    let dir = if dir.is_dir() { dir } else { dir.parent()?.to_path_buf() };
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    if not_a_project(&dir, &home) {
        return None;
    }
    let mut hint = None;
    let mut at = dir.as_path();
    loop {
        if has_marker(at) {
            return Some(at.to_path_buf());
        }
        if hint.is_none() && has_icon_hint(at) {
            hint = Some(at.to_path_buf());
        }
        match at.parent() {
            // Never the home folder or a system folder, and never above the home folder.
            Some(up) if !not_a_project(up, &home) && !(dir.starts_with(&home) && !up.starts_with(&home)) => at = up,
            _ => break,
        }
    }
    Some(hint.unwrap_or(dir))
}

fn picture_ext(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".png", ".svg", ".ico", ".webp"].iter().any(|e| lower.ends_with(e))
}

fn icon_like(name: &str) -> bool {
    if in_list(name, NAMES) {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    ["favicon", "icon", "logo", "apple-touch-icon"].iter().any(|p| lower.starts_with(p))
}

fn name_rank(name: &str) -> i32 {
    match NAMES.iter().position(|n| n.eq_ignore_ascii_case(name)) {
        Some(i) => i as i32 * 10,
        None if icon_like(name) => 140,
        None => 220,
    }
}

/// How much the folders in a path (relative to the root, `/`-separated) say "icon".
fn place_rank(rel: &str) -> i32 {
    let lower = format!("/{}", rel.to_ascii_lowercase());
    let has = |s: &str| lower.contains(s);
    let mut rank = 0;
    if has("/public/") {
        rank -= 35;
    }
    if has("/assets/") {
        rank -= 28;
    }
    if has("/static/") {
        rank -= 20;
    }
    if has("/icons/") || has("/icon/") {
        rank -= 18;
    }
    if has("/img/") || has("/images/") {
        rank -= 14;
    }
    if has("/logo/") || has("/logos/") {
        rank -= 10;
    }
    if has("dark") || has("light") {
        rank += 8;
    }
    rank
}

/// A candidate's score (lower is better), or `None` when it is not one (rule 3).
pub fn score(rel: &str) -> Option<i32> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if !picture_ext(name) {
        return None;
    }
    let place = place_rank(rel);
    if !icon_like(name) && place >= 0 {
        return None;
    }
    Some(name_rank(name) + place)
}

/// The ranked candidates.
#[derive(Default)]
struct Ranked {
    /// (score, order found, path).
    list: Vec<(i32, usize, PathBuf)>,
    seen: usize,
}

impl Ranked {
    fn consider(&mut self, root: &Path, path: &Path) {
        let Ok(rel) = path.strip_prefix(root) else { return };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let Some(s) = score(&rel) else { return };
        if self.list.iter().any(|(_, _, p)| p == path) {
            return;
        }
        self.seen += 1;
        self.list.push((s, self.seen, path.to_path_buf()));
        self.list.sort();
        self.list.truncate(TRIED);
    }

    fn best(&self) -> Option<i32> {
        self.list.first().map(|c| c.0)
    }
}

/// A file inside `root` that is a regular file. Every component is resolved, not only the last:
/// `public/icons/favicon.png` with `public` a link out of the root is outside it.
fn inside_file(root: &Path, path: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|real| real.starts_with(root) && std::fs::symlink_metadata(&real).is_ok_and(|m| m.is_file()))
}

/// The root's candidates, best first (rule 2), within `time`.
pub fn candidates(root: &Path, time: Duration) -> Vec<PathBuf> {
    let deadline = Instant::now() + time;
    let mut ranked = Ranked::default();
    for d in QUICK_DIRS {
        let dir = if d.is_empty() { root.to_path_buf() } else { root.join(d) };
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        for n in NAMES {
            let f = dir.join(n);
            if inside_file(root, &f) {
                ranked.consider(root, &f);
            }
        }
    }
    if ranked.best().is_some_and(|b| b <= 10) {
        return ranked.list.into_iter().map(|c| c.2).collect();
    }
    // (folder, depth, inside an icon-ish folder). The root counts as one, as prettymux's does.
    let mut queue: VecDeque<(PathBuf, usize, bool)> = VecDeque::from([(root.to_path_buf(), 0, true)]);
    let mut looked = 0usize;
    'walk: while let Some((dir, depth, iconish)) = queue.pop_front() {
        if Instant::now() > deadline {
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<(String, std::fs::FileType)> = Vec::new();
        for e in rd.flatten() {
            looked += 1;
            if looked > SEARCH_ENTRIES || Instant::now() > deadline {
                break 'walk;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            if let Ok(ft) = e.file_type() {
                entries.push((name, ft));
            }
        }
        // The same answer whatever order the file system lists them in.
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, ft) in entries {
            let path = dir.join(&name);
            let child_iconish = iconish || in_list(&name, ICON_DIRS);
            if ft.is_dir() {
                if in_list(&name, SKIPPED_DIRS) {
                    continue;
                }
                if (depth < SHALLOW_DEPTH || child_iconish) && depth < MAX_DEPTH {
                    queue.push_back((path, depth + 1, child_iconish));
                }
            } else if (iconish || depth <= 1 || icon_like(&name)) && inside_file(root, &path) {
                ranked.consider(root, &path);
            }
        }
    }
    ranked.list.into_iter().map(|c| c.2).collect()
}

/// The icon for `cwd`: the root and what to show (rules 1-3, then the first candidate that can be sent).
pub fn detect(cwd: &Path, home: &Path, time: Duration) -> Option<(PathBuf, Option<Icon>)> {
    let root = root_for(cwd, home)?;
    // Read where the file really is, and only if that is still inside the root.
    let icon = candidates(&root, time).into_iter().find_map(|p| {
        let real = std::fs::canonicalize(&p).ok().filter(|r| r.starts_with(&root))?;
        load(&real).map(|i| Icon { path: p, ..i })
    });
    Some((root, icon))
}

// ---- reading a picture ----------------------------------------------------------------------

const PNG_SIG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// Reads at most `cap` bytes of a regular file (`None` past it: the file is not taken).
fn read_capped(path: &Path, cap: u64) -> Option<Vec<u8>> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A link put in its place since it was checked is not followed.
        o.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let f = o.open(path).ok()?;
    let md = f.metadata().ok()?;
    if !md.is_file() || md.len() > cap {
        return None;
    }
    let mut buf = Vec::with_capacity(md.len() as usize);
    f.take(cap + 1).read_to_end(&mut buf).ok()?;
    (buf.len() as u64 <= cap).then_some(buf)
}

/// A file as an icon to send, checked by its bytes.
pub fn load(path: &Path) -> Option<Icon> {
    let bytes = read_capped(path, MAX_ICO_BYTES)?;
    let (mime, bytes) = picture(&bytes)?;
    Some(Icon { mime, bytes, path: path.to_path_buf() })
}

/// What a file's bytes can be sent as.
pub fn picture(bytes: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    if bytes.starts_with(PNG_SIG) {
        return (bytes.len() <= MAX_ICON_BYTES && png_size(bytes).is_some()).then(|| ("image/png", bytes.to_vec()));
    }
    if bytes.len() >= 6 && bytes[..4] == [0, 0, 1, 0] {
        return ico(bytes).map(|b| ("image/png", b));
    }
    if bytes.len() >= 16 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return (bytes.len() <= MAX_ICON_BYTES && webp_size(bytes).is_some()).then(|| ("image/webp", bytes.to_vec()));
    }
    if bytes.len() <= MAX_ICON_BYTES && safe_svg(bytes) {
        return Some(("image/svg+xml", bytes.to_vec()));
    }
    None
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

/// A PNG's width and height from its IHDR, when it has one of a sane size.
pub fn png_size(b: &[u8]) -> Option<(u32, u32)> {
    if !b.starts_with(PNG_SIG) || b.get(12..16)? != b"IHDR" {
        return None;
    }
    let (w, h) = (be32(b, 16)?, be32(b, 20)?);
    ((1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h)).then_some((w, h))
}

/// A WebP's canvas size from its first chunk (`VP8 `, `VP8L` or `VP8X`), when it is a sane one:
/// a few kilobytes can declare a 16383-pixel square, which the app would decode.
pub fn webp_size(b: &[u8]) -> Option<(u32, u32)> {
    if b.get(..4)? != b"RIFF" || b.get(8..12)? != b"WEBP" {
        return None;
    }
    let le24 = |at: usize| Some(u32::from_le_bytes([*b.get(at)?, *b.get(at + 1)?, *b.get(at + 2)?, 0]));
    let (w, h) = match b.get(12..16)? {
        b"VP8X" => (le24(24)? + 1, le24(27)? + 1),
        b"VP8L" if *b.get(20)? == 0x2f => {
            let bits = le32(b, 21)?;
            ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
        }
        b"VP8 " if b.get(23..26)? == [0x9d, 0x01, 0x2a] => {
            (u32::from(le16(b, 26)? & 0x3fff), u32::from(le16(b, 28)? & 0x3fff))
        }
        _ => return None,
    };
    ((1..=MAX_SIDE).contains(&w) && (1..=MAX_SIDE).contains(&h)).then_some((w, h))
}

/// An SVG that draws only itself: UTF-8, an `<svg` element, and nothing that runs or loads
/// anything (scripts, event handlers, entities, foreign objects, references that are not
/// inside the document or an embedded picture).
pub fn safe_svg(b: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(b) else { return false };
    let lower = text.to_ascii_lowercase();
    if !lower.contains("<svg") {
        return false;
    }
    let head = lower.trim_start_matches('\u{feff}').trim_start();
    if !head.starts_with('<') {
        return false;
    }
    // Also refused: animation (`<animate attributeName="href" values="https://...">` sets a
    // reference no `href=` shows), CSS escapes and character references (`u\72l(`, `&#117;rl(`
    // spell `url(` once decoded, which the checks below would not see).
    if [
        "<script", "<!entity", "<!doctype", "<foreignobject", "javascript:", "@import", "<iframe", "<embed", "<object",
        "<animate", "<set", "\\", "&#",
    ]
    .iter()
    .any(|bad| lower.contains(bad))
    {
        return false;
    }
    // Event handlers (onload=, onclick= ...).
    let bytes = lower.as_bytes();
    for (i, w) in bytes.windows(2).enumerate() {
        if w == b"on" && i > 0 && (bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'/') {
            let rest = &bytes[i + 2..];
            let n = rest.iter().take_while(|c| c.is_ascii_alphabetic()).count();
            if n > 0 && rest[n..].iter().find(|c| !c.is_ascii_whitespace()) == Some(&b'=') {
                return false;
            }
        }
    }
    // Every reference stays in the document (`#id`) or is an embedded picture.
    let local = |v: &str| {
        let v = v.trim_start_matches(|c: char| c == '"' || c == '\'' || c.is_ascii_whitespace());
        v.starts_with('#') || v.starts_with("data:image/png") || v.starts_with("data:image/jpeg") || v.starts_with("data:image/webp") || v.starts_with("data:image/gif")
    };
    for key in ["href", "src"] {
        let mut from = 0;
        while let Some(i) = lower[from..].find(key) {
            let at = from + i + key.len();
            from = at;
            let rest = lower[at..].trim_start();
            if let Some(v) = rest.strip_prefix('=')
                && !local(v)
            {
                return false;
            }
        }
    }
    let mut from = 0;
    while let Some(i) = lower[from..].find("url(") {
        let at = from + i + 4;
        from = at;
        if !local(&lower[at..]) {
            return false;
        }
    }
    true
}

/// An `.ico`'s best entry as PNG bytes: the entry closest to 64 pixels (bigger ones before
/// smaller), a PNG entry as it is, a bitmap entry decoded and scaled down to [`BITMAP_SIDE`].
pub fn ico(b: &[u8]) -> Option<Vec<u8>> {
    let count = le16(b, 4)? as usize;
    if count == 0 || count > 256 {
        return None;
    }
    let mut entries = Vec::new();
    for i in 0..count {
        let e = 6 + i * 16;
        let d = b.get(e..e + 16)?;
        let side = |v: u8| if v == 0 { 256 } else { u32::from(v) };
        let w = side(d[0]);
        let (size, offset) = (le32(d, 8)? as usize, le32(d, 12)? as usize);
        let Some(data) = offset.checked_add(size).and_then(|end| b.get(offset..end)) else { continue };
        let fit = if w >= 32 { w.abs_diff(64) } else { 1000 - w };
        entries.push((fit, data));
    }
    entries.sort_by_key(|e| e.0);
    entries.into_iter().find_map(|(_, data)| {
        if data.starts_with(PNG_SIG) {
            (data.len() <= MAX_ICON_BYTES && png_size(data).is_some()).then(|| data.to_vec())
        } else {
            let (pw, ph, rgba) = dib(data)?;
            let (sw, sh, small) = shrink(pw, ph, &rgba, BITMAP_SIDE);
            Some(encode_png(sw, sh, &small))
        }
    })
}

/// A bitmap `.ico` entry (BITMAPINFOHEADER, 1/4/8/24/32 bits, uncompressed, then its AND mask)
/// as RGBA rows, top first. Every read is bounds-checked.
pub fn dib(d: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let header = le32(d, 0)? as usize;
    if !(40..=124).contains(&header) {
        return None;
    }
    let w = i32::from_le_bytes(d.get(4..8)?.try_into().ok()?);
    let h2 = i32::from_le_bytes(d.get(8..12)?.try_into().ok()?);
    let bpp = le16(d, 14)?;
    let compression = le32(d, 16)?;
    if w <= 0 || h2 <= 0 || w > 256 || h2 > 512 || !(compression == 0 || (compression == 3 && bpp == 32)) {
        return None;
    }
    // The height counts the AND mask too.
    let (w, h) = (w as u32, (h2 as u32 / 2).max(1));
    let colours = match bpp {
        1 | 4 | 8 => {
            let used = le32(d, 32)? as usize;
            let full = 1usize << bpp;
            if used == 0 || used > full { full } else { used }
        }
        24 | 32 => 0,
        _ => return None,
    };
    let palette_at = header + if compression == 3 && header == 40 { 12 } else { 0 };
    let palette = d.get(palette_at..palette_at + colours * 4)?;
    let pixels_at = palette_at + colours * 4;
    let stride = (w as usize * bpp as usize).div_ceil(32) * 4;
    let mask_stride = (w as usize).div_ceil(32) * 4;
    let xor = d.get(pixels_at..pixels_at + stride * h as usize)?;
    let mask = d.get(pixels_at + stride * h as usize..pixels_at + stride * h as usize + mask_stride * h as usize);
    let mut out = vec![0u8; (w * h * 4) as usize];
    let mut any_alpha = false;
    for y in 0..h as usize {
        let row = &xor[(h as usize - 1 - y) * stride..][..stride];
        for x in 0..w as usize {
            let (r, g, b, a) = match bpp {
                32 => (row[x * 4 + 2], row[x * 4 + 1], row[x * 4], row[x * 4 + 3]),
                24 => (row[x * 3 + 2], row[x * 3 + 1], row[x * 3], 255),
                _ => {
                    let bits = bpp as usize;
                    let bit = x * bits;
                    let byte = row[bit / 8];
                    let idx = ((byte >> (8 - bits - bit % 8)) & ((1u16 << bits) - 1) as u8) as usize;
                    let c = palette.get(idx * 4..idx * 4 + 4).unwrap_or(&[0, 0, 0, 0]);
                    (c[2], c[1], c[0], 255)
                }
            };
            any_alpha |= bpp == 32 && a != 0;
            let o = (y * w as usize + x) * 4;
            out[o..o + 4].copy_from_slice(&[r, g, b, a]);
        }
    }
    // The AND mask is the transparency, unless a 32-bit entry carries its own alpha.
    if !(bpp == 32 && any_alpha) {
        if let Some(mask) = mask {
            for y in 0..h as usize {
                let row = &mask[(h as usize - 1 - y) * mask_stride..][..mask_stride];
                for x in 0..w as usize {
                    let clear = row[x / 8] >> (7 - x % 8) & 1 == 1;
                    out[(y * w as usize + x) * 4 + 3] = if clear { 0 } else { 255 };
                }
            }
        } else if bpp == 32 {
            out.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
        }
    }
    Some((w, h, out))
}

/// RGBA scaled down (area average) so neither side is over `side`.
pub fn shrink(w: u32, h: u32, rgba: &[u8], side: u32) -> (u32, u32, Vec<u8>) {
    if w <= side && h <= side {
        return (w, h, rgba.to_vec());
    }
    let scale = f64::from(side) / f64::from(w.max(h));
    let (nw, nh) = (((f64::from(w) * scale).round() as u32).max(1), ((f64::from(h) * scale).round() as u32).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1));
            let mut sum = [0u64; 4];
            let mut n = 0u64;
            for sy in y0..y1.min(h) {
                for sx in x0..x1.min(w) {
                    let p = ((sy * w + sx) * 4) as usize;
                    for c in 0..4 {
                        sum[c] += u64::from(rgba[p + c]);
                    }
                    n += 1;
                }
            }
            let o = ((y * nw + x) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (sum[c] / n.max(1)) as u8;
            }
        }
    }
    (nw, nh, out)
}

fn crc32(chunks: &[&[u8]]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *t = c;
    }
    let mut crc = 0xffff_ffffu32;
    for b in chunks.iter().flat_map(|c| c.iter()) {
        crc = table[((crc ^ u32::from(*b)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

/// RGBA rows as a PNG (no filtering, stored deflate blocks: small pictures only).
pub fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((w * h * 4 + h) as usize);
    for row in rgba.chunks_exact((w * 4) as usize) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, b) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let n = b.len() as u16;
        z.extend_from_slice(&n.to_le_bytes());
        z.extend_from_slice(&(!n).to_le_bytes());
        z.extend_from_slice(b);
    }
    let (mut a, mut s) = (1u32, 0u32);
    for b in &raw {
        a = (a + u32::from(*b)) % 65_521;
        s = (s + a) % 65_521;
    }
    z.extend_from_slice(&((s << 16) | a).to_be_bytes());
    let mut out = PNG_SIG.to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        out.extend_from_slice(&crc32(&[kind, data]).to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests;
