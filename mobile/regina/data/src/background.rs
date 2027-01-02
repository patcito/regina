//! A theme's background image: a picture the person picked, drawn behind the text of every terminal in
//! that theme (the GPU canvas's `bg` input).
//!
//! The setting keeps the picked file's path (the view's `themeBgs`). This module reads that one file and
//! nothing else, checks it (a PNG or a JPEG, the formats Exact's own image code decodes; at most
//! [`MAX_FILE`] bytes and [`MAX_PIXELS`] pixels), scales it down to fit [`MAX_SIDE`] and writes its pixels
//! once, as plain RGBA, to `backgrounds/` in the app's folder. The canvas reads that copy once and keeps it
//! on the GPU, so drawing text never decodes anything. A file changed since (its size or its time) is read
//! again; one that is gone keeps showing its last copy until the setting changes.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// The largest file read (bytes): a wallpaper is a few MB.
pub const MAX_FILE: u64 = 32 * 1024 * 1024;
/// The most pixels decoded (a 64-megapixel photo).
pub const MAX_PIXELS: u64 = 64_000_000;
/// The longest side kept: a 4K screen's width.
pub const MAX_SIDE: u32 = 3840;
/// The first bytes of a prepared copy: `RGBA`, then the width and the height as little-endian u32, then
/// the pixels, row by row, straight (not premultiplied) alpha.
pub const MAGIC: &[u8; 4] = b"RGBA";

/// What a file was when it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
}

type Memo = HashMap<PathBuf, (Stamp, Result<PathBuf, String>)>;

fn memo() -> std::sync::MutexGuard<'static, Memo> {
    static M: OnceLock<Mutex<Memo>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new())).lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The path as the person typed it: `~/` is the home folder; anything else must be absolute.
pub fn resolve(path: &str) -> Result<PathBuf, String> {
    let p = path.trim();
    if p.is_empty() {
        return Err("No file given.".into());
    }
    // The setting keeps the path in a `theme|path|opacity|fit|copy` entry: a `|` in it would cut the entry.
    if p.contains('|') {
        return Err("A path with | in it cannot be kept: rename the file or its folder.".into());
    }
    let p = match p.strip_prefix("~/") {
        Some(rest) => PathBuf::from(std::env::var_os("HOME").ok_or("No home folder to find ~ in.")?).join(rest),
        None => PathBuf::from(p),
    };
    if !p.is_absolute() {
        return Err("Give the file's full path (it starts with / or ~/).".into());
    }
    Ok(p)
}

/// The prepared copy of the image at `path` (written once, read again when the file changed), or why it
/// cannot be shown. `dir` is where copies go (the app folder's `backgrounds/`).
pub fn prepare(path: &str, dir: &Path) -> Result<PathBuf, String> {
    let p = resolve(path)?;
    let meta = std::fs::metadata(&p).map_err(|e| format!("Cannot read {}: {}", p.display(), plain(&e)))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file.", p.display()));
    }
    let stamp = Stamp { len: meta.len(), modified: meta.modified().ok() };
    if let Some((s, r)) = memo().get(&p) {
        if *s == stamp {
            return r.clone();
        }
    }
    let r = read_and_write(&p, &stamp, dir);
    memo().insert(p, (stamp, r.clone()));
    r
}

/// The prepared copy for `path` if it can be had, else none (the terminal draws no picture). A file that is
/// gone keeps its last good copy.
pub fn cached(path: &str, dir: &Path) -> Option<PathBuf> {
    match prepare(path, dir) {
        Ok(p) => Some(p),
        Err(_) => {
            let p = resolve(path).ok()?;
            memo().get(&p).and_then(|(_, r)| r.clone().ok()).filter(|c| c.exists())
        }
    }
}

/// Whether `copy` is a copy this module wrote: `<dir>/<16 hex digits>.rgba` and nothing else (no other folder, no
/// `..`). Only such a file is drawn from a kept setting, and only such a file is ever deleted.
pub fn is_own_copy(copy: &Path, dir: &Path) -> bool {
    copy.parent() == Some(dir)
        && copy
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.len() == 21 && n.ends_with(".rgba") && n[..16].bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The copies a kept entry (`theme|path|opacity|fit|copy`) draws: the one made when it was picked, and the one made
/// since of its file (when that changed). Only the module's own copies.
fn copies_of(entry: &str, dir: &Path) -> Vec<PathBuf> {
    let mut parts = entry.split('|').skip(1);
    let path = parts.next().unwrap_or_default();
    let copy = parts.nth(2).unwrap_or_default();
    let mut out: Vec<PathBuf> = Vec::new();
    if !copy.is_empty() {
        out.push(PathBuf::from(copy));
    }
    if let Ok(p) = resolve(path) {
        if let Some((_, Ok(c))) = memo().get(&p) {
            out.push(c.clone());
        }
    }
    out.retain(|c| is_own_copy(c, dir));
    out
}

/// Deletes the copies `old` drew that `new` draws no more (a picture removed, or replaced by another): each is up to
/// 3840 x 3840 RGBA, about 59 MB, and they were kept for ever. Returns how many went.
pub fn forget(old: &[String], new: &[String], dir: &Path) -> usize {
    let keep: Vec<PathBuf> = new.iter().flat_map(|e| copies_of(e, dir)).collect();
    let mut gone = 0;
    for c in old.iter().flat_map(|e| copies_of(e, dir)) {
        if !keep.contains(&c) && std::fs::remove_file(&c).is_ok() {
            gone += 1;
        }
    }
    gone
}

fn plain(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => "no such file".into(),
        std::io::ErrorKind::PermissionDenied => "permission denied".into(),
        _ => e.to_string(),
    }
}

fn read_and_write(p: &Path, stamp: &Stamp, dir: &Path) -> Result<PathBuf, String> {
    if stamp.len > MAX_FILE {
        return Err(format!("{} is {} MB: the most is {} MB.", p.display(), stamp.len / (1024 * 1024), MAX_FILE / (1024 * 1024)));
    }
    let bytes = std::fs::read(p).map_err(|e| format!("Cannot read {}: {}", p.display(), plain(&e)))?;
    let (w, h, rgba) = decode(&bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    write_copy(w, h, &rgba, dir, key(p, stamp))
}

/// A picked file's bytes (Exact's copy of it, read through its storage): checked, decoded and written as
/// [`prepare`] does, its copy named after its bytes.
pub fn prepare_bytes(bytes: &[u8], dir: &Path) -> Result<PathBuf, String> {
    if bytes.len() as u64 > MAX_FILE {
        return Err(format!("The picture is {} MB: the most is {} MB.", bytes.len() / (1024 * 1024), MAX_FILE / (1024 * 1024)));
    }
    let (w, h, rgba) = decode(bytes).map_err(|e| format!("The picked file is {e}"))?;
    write_copy(w, h, &rgba, dir, fnv(&[bytes]))
}

fn write_copy(w: u32, h: u32, rgba: &[u8], dir: &Path, id: u64) -> Result<PathBuf, String> {
    let (w, h, rgba) = fit(w, h, rgba, MAX_SIDE);
    std::fs::create_dir_all(dir).map_err(|e| format!("Cannot write {}: {e}", dir.display()))?;
    let out = dir.join(format!("{id:016x}.rgba"));
    let mut data = Vec::with_capacity(12 + rgba.len());
    data.extend_from_slice(MAGIC);
    data.extend_from_slice(&w.to_le_bytes());
    data.extend_from_slice(&h.to_le_bytes());
    data.extend_from_slice(&rgba);
    // Written beside it first, then renamed: the canvas never reads half a copy.
    let tmp = out.with_extension("tmp");
    std::fs::write(&tmp, &data).and_then(|()| std::fs::rename(&tmp, &out)).map_err(|e| format!("Cannot write {}: {e}", out.display()))?;
    Ok(out)
}

/// FNV-1a of the path, its size and its time: a changed file is a new copy (and a new texture).
fn key(p: &Path, stamp: &Stamp) -> u64 {
    let t = stamp.modified.and_then(|m| m.duration_since(SystemTime::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    fnv(&[p.as_os_str().as_encoded_bytes(), &stamp.len.to_le_bytes(), &t.to_le_bytes()])
}

fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for x in parts.iter().flat_map(|b| b.iter()) {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// A PNG or a JPEG as RGBA8.
pub fn decode(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        decode_png(bytes)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        decode_jpeg(bytes)
    } else {
        Err("not a PNG or JPEG image.".into())
    }
}

fn too_big(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("the image is empty.".into());
    }
    if w as u64 * h as u64 > MAX_PIXELS {
        return Err(format!("the image is {w}x{h}: the most is {} megapixels.", MAX_PIXELS / 1_000_000));
    }
    Ok(())
}

fn decode_png(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut d = png::Decoder::new(Cursor::new(bytes));
    d.set_transformations(png::Transformations::normalize_to_color8());
    let mut r = d.read_info().map_err(|e| format!("not a readable PNG ({e})."))?;
    let (w, h) = (r.info().width, r.info().height);
    too_big(w, h)?;
    let mut buf = vec![0; r.output_buffer_size().ok_or("not a readable PNG.")?];
    let info = r.next_frame(&mut buf).map_err(|e| format!("not a readable PNG ({e})."))?;
    let buf = &buf[..info.buffer_size()];
    let px = (w * h) as usize;
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf.to_vec(),
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => return Err("not a readable PNG (an unexpanded palette).".into()),
    };
    if rgba.len() != px * 4 {
        return Err("not a readable PNG (short pixel data).".into());
    }
    Ok((w, h, rgba))
}

fn decode_jpeg(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA).set_max_width(1 << 16).set_max_height(1 << 16);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(Cursor::new(bytes), opts);
    d.decode_headers().map_err(|e| format!("not a readable JPEG ({e:?})."))?;
    let (w, h) = d.dimensions().map(|(w, h)| (w as u32, h as u32)).ok_or("not a readable JPEG.")?;
    too_big(w, h)?;
    let px = d.decode().map_err(|e| format!("not a readable JPEG ({e:?})."))?;
    if px.len() != (w * h * 4) as usize {
        return Err("not a readable JPEG (short pixel data).".into());
    }
    Ok((w, h, px))
}

/// The image scaled down (an average of each box of source pixels) so neither side passes `max`.
pub fn fit(w: u32, h: u32, rgba: &[u8], max: u32) -> (u32, u32, Vec<u8>) {
    if w <= max && h <= max {
        return (w, h, rgba.to_vec());
    }
    let s = max as f64 / w.max(h) as f64;
    let (nw, nh) = (((w as f64 * s).round() as u32).max(1), ((h as f64 * s).round() as u32).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        let (y0, y1) = ((y as u64 * h as u64 / nh as u64) as u32, (((y + 1) as u64 * h as u64).div_ceil(nh as u64)) as u32);
        for x in 0..nw {
            let (x0, x1) = ((x as u64 * w as u64 / nw as u64) as u32, (((x + 1) as u64 * w as u64).div_ceil(nw as u64)) as u32);
            let mut acc = [0u64; 4];
            let mut n = 0u64;
            for sy in y0..y1.min(h) {
                for sx in x0..x1.min(w) {
                    let i = ((sy * w + sx) * 4) as usize;
                    for c in 0..4 {
                        acc[c] += rgba[i + c] as u64;
                    }
                    n += 1;
                }
            }
            let o = ((y * nw + x) * 4) as usize;
            for c in 0..4 {
                out[o + c] = (acc[c] / n.max(1)) as u8;
            }
        }
    }
    (nw, nh, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut e = png::Encoder::new(&mut out, w, h);
            e.set_color(png::ColorType::Rgb);
            e.set_depth(png::BitDepth::Eight);
            let mut wr = e.write_header().unwrap();
            let data: Vec<u8> = (0..w * h).flat_map(|i| [(i % 256) as u8, 128, 255]).collect();
            wr.write_image_data(&data).unwrap();
        }
        out
    }

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("regina-bg-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_png_is_decoded_once_written_as_rgba_and_read_again_when_it_changes() {
        let d = scratch("png");
        let img = d.join("a.png");
        std::fs::write(&img, png_bytes(8, 4)).unwrap();
        let out = prepare(img.to_str().unwrap(), &d.join("backgrounds")).unwrap();
        let data = std::fs::read(&out).unwrap();
        assert_eq!(&data[..4], MAGIC);
        assert_eq!(u32::from_le_bytes(data[4..8].try_into().unwrap()), 8);
        assert_eq!(u32::from_le_bytes(data[8..12].try_into().unwrap()), 4);
        assert_eq!(data.len(), 12 + 8 * 4 * 4);
        assert_eq!(&data[12..16], &[0, 128, 255, 255]);
        // The same file again: the same copy, not decoded again.
        assert_eq!(prepare(img.to_str().unwrap(), &d.join("backgrounds")).unwrap(), out);
        std::fs::write(&img, png_bytes(4, 4)).unwrap();
        let again = prepare(img.to_str().unwrap(), &d.join("backgrounds")).unwrap();
        assert_ne!(again, out, "a changed file is a new copy");
        // Gone: the last copy still shows.
        std::fs::remove_file(&img).unwrap();
        assert!(prepare(img.to_str().unwrap(), &d.join("backgrounds")).is_err());
        assert_eq!(cached(img.to_str().unwrap(), &d.join("backgrounds")), Some(again));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn what_is_not_an_image_or_too_big_is_refused_with_a_reason() {
        let d = scratch("bad");
        let txt = d.join("notes.png");
        std::fs::write(&txt, b"hello").unwrap();
        assert!(prepare(txt.to_str().unwrap(), &d).unwrap_err().contains("not a PNG or JPEG"));
        // A header that claims 20000x20000 pixels is refused before anything is decoded.
        let mut huge = png_bytes(1, 1);
        huge[16..20].copy_from_slice(&20000u32.to_be_bytes());
        huge[20..24].copy_from_slice(&20000u32.to_be_bytes());
        let crc = png_crc(&huge[12..29]);
        huge[29..33].copy_from_slice(&crc.to_be_bytes());
        let big = d.join("huge.png");
        std::fs::write(&big, &huge).unwrap();
        let e = prepare(big.to_str().unwrap(), &d).unwrap_err();
        assert!(e.contains("megapixels"), "{e}");
        assert!(prepare(d.join("missing.png").to_str().unwrap(), &d).unwrap_err().contains("no such file"));
        assert!(prepare("relative/a.png", &d).unwrap_err().contains("full path"));
        assert!(prepare(d.to_str().unwrap(), &d).unwrap_err().contains("not a file"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_fixtures_decode_a_jpeg_a_png_and_refuse_the_rest() {
        let f = |n: &str| std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(n)).unwrap();
        let (w, h, px) = decode(&f("background.jpg")).unwrap();
        assert_eq!((w, h, px.len()), (96, 64, 96 * 64 * 4));
        let (w, h, _) = decode(&f("background.png")).unwrap();
        assert_eq!((w, h), (96, 64));
        assert!(decode(&f("not-an-image.png")).unwrap_err().contains("not a PNG or JPEG"));
        assert!(decode(&f("huge.png")).unwrap_err().contains("megapixels"));
    }

    #[test]
    fn a_large_picture_is_scaled_to_fit_by_averaging() {
        let rgba: Vec<u8> = (0..4 * 2).flat_map(|i| if i % 2 == 0 { [0, 0, 0, 255] } else { [255, 255, 255, 255] }).collect();
        let (w, h, px) = fit(4, 2, &rgba, 2);
        assert_eq!((w, h), (2, 1));
        assert!(px.chunks(4).all(|c| (120..=135).contains(&c[0])), "{px:?}");
    }

    #[test]
    fn only_the_modules_own_copies_are_drawn_from_a_setting_or_deleted() {
        let dir = Path::new("/home/u/.config/regina/backgrounds");
        assert!(is_own_copy(&dir.join("0123456789abcdef.rgba"), dir));
        // A kept setting naming a path that merely starts with the folder was drawn (and is now never deleted).
        assert!(!is_own_copy(&dir.join("../../../../etc/passwd"), dir));
        assert!(!is_own_copy(&dir.join("../backgrounds/0123456789abcdef.rgba"), dir));
        assert!(!is_own_copy(&dir.join("sub/0123456789abcdef.rgba"), dir));
        assert!(!is_own_copy(&dir.join("notes.rgba"), dir));
        assert!(!is_own_copy(&dir.join("0123456789abcdef.png"), dir));
        assert!(!is_own_copy(Path::new("/tmp/0123456789abcdef.rgba"), dir));
    }

    #[test]
    fn a_removed_or_replaced_picture_has_its_copy_deleted_and_nothing_else() {
        let d = scratch("forget");
        let dir = d.join("backgrounds");
        let (a, b) = (d.join("a.png"), d.join("b.png"));
        std::fs::write(&a, png_bytes(3, 2)).unwrap();
        std::fs::write(&b, png_bytes(2, 3)).unwrap();
        let ca = prepare(a.to_str().unwrap(), &dir).unwrap();
        let cb = prepare_bytes(&png_bytes(5, 5), &dir).unwrap();
        let outside = d.join("0123456789abcdef.rgba");
        std::fs::write(&outside, b"RGBA").unwrap();
        let e = |theme: &str, path: &Path, copy: &Path| format!("{theme}|{}|0.3|cover|{}", path.display(), copy.display());
        let old = vec![e("nord", &a, &ca), e("paper", &b, &cb), e("x", &d.join("gone.png"), &outside)];
        // Nothing changed: nothing goes.
        assert_eq!(forget(&old, &old, &dir), 0);
        assert!(ca.exists() && cb.exists());
        // nord's picture removed, paper's kept, x's "copy" outside the folder never touched.
        let new = vec![old[1].clone()];
        assert_eq!(forget(&old, &new, &dir), 1);
        assert!(!ca.exists(), "the removed picture's copy is deleted");
        assert!(cb.exists(), "a picture still set keeps its copy");
        assert!(outside.exists(), "a file that is not the module's copy is never deleted");
        // Replaced: paper's copy goes when paper points at another picture.
        let cc = prepare_bytes(&png_bytes(6, 6), &dir).unwrap();
        assert_eq!(forget(&new, &[e("paper", &b, &cc)], &dir), 1);
        assert!(!cb.exists() && cc.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_path_with_the_settings_separator_is_refused() {
        assert!(resolve("/home/u/a|b.png").unwrap_err().contains("|"));
    }

    fn png_crc(b: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &x in b {
            c ^= x as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }
}
