//! The project icon detector against fixture folders made on the spot.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

static N: AtomicUsize = AtomicUsize::new(0);

/// A fresh folder standing in for a home, removed when dropped.
struct Fixture {
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let n = N.fetch_add(1, Ordering::Relaxed);
        let home = std::env::temp_dir().join(format!("rgn-icon-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        Fixture { home: std::fs::canonicalize(&home).unwrap() }
    }

    fn put(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let p = self.home.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, bytes).unwrap();
        p
    }

    fn dir(&self, rel: &str) -> PathBuf {
        let p = self.home.join(rel);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn detect(&self, rel: &str) -> Option<(PathBuf, Option<Icon>)> {
        detect(&self.home.join(rel), &self.home, SEARCH_TIME)
    }

    /// The file the detected icon came from, relative to the home.
    fn picked(&self, rel: &str) -> Option<String> {
        let (_, icon) = self.detect(rel)?;
        Some(icon?.path.strip_prefix(&self.home).unwrap().to_string_lossy().into_owned())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn png(w: u32, h: u32) -> Vec<u8> {
    encode_png(w, h, &vec![0x80; (w * h * 4) as usize])
}

const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><defs><linearGradient id="g"/></defs><rect width="16" height="16" fill="url(#g)"/></svg>"##;

/// A one-entry `.ico` holding a bitmap of `side` pixels at `bpp` bits.
fn ico_bitmap(side: u8, bpp: u16) -> Vec<u8> {
    let w = if side == 0 { 256 } else { u32::from(side) };
    let colours = if bpp <= 8 { 1usize << bpp } else { 0 };
    let stride = (w as usize * bpp as usize).div_ceil(32) * 4;
    let mask_stride = (w as usize).div_ceil(32) * 4;
    let mut dib = Vec::new();
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(w as i32).to_le_bytes());
    dib.extend_from_slice(&(2 * w as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&bpp.to_le_bytes());
    dib.extend_from_slice(&[0u8; 24]);
    for i in 0..colours {
        dib.extend_from_slice(&[i as u8, 0x40, 0xc0, 0]);
    }
    // Pixels: every row the same colour (palette 1 / blue-ish), bottom row first.
    for _ in 0..w {
        let mut row = vec![0u8; stride];
        match bpp {
            32 => row[..w as usize * 4].copy_from_slice(&[0xc0, 0x40, 0x10, 0xff].repeat(w as usize)),
            24 => row[..w as usize * 3].copy_from_slice(&[0xc0, 0x40, 0x10].repeat(w as usize)),
            8 => row.iter_mut().take(w as usize).for_each(|p| *p = 1),
            _ => {}
        }
        dib.extend_from_slice(&row);
    }
    dib.extend(std::iter::repeat_n(0u8, mask_stride * w as usize));
    let mut out = vec![0, 0, 1, 0, 1, 0];
    out.extend_from_slice(&[side, side, 0, 0, 1, 0]);
    out.extend_from_slice(&bpp.to_le_bytes());
    out.extend_from_slice(&(dib.len() as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes());
    out.extend_from_slice(&dib);
    out
}

/// A two-entry `.ico`: a 16-pixel bitmap and a 48-pixel PNG.
fn ico_with_png() -> Vec<u8> {
    let small = ico_bitmap(16, 32);
    let bmp = &small[22..];
    let p = png(48, 48);
    let mut out = vec![0, 0, 1, 0, 2, 0];
    let first = 6 + 32;
    out.extend_from_slice(&[16, 16, 0, 0, 1, 0, 32, 0]);
    out.extend_from_slice(&(bmp.len() as u32).to_le_bytes());
    out.extend_from_slice(&(first as u32).to_le_bytes());
    out.extend_from_slice(&[48, 48, 0, 0, 1, 0, 32, 0]);
    out.extend_from_slice(&(p.len() as u32).to_le_bytes());
    out.extend_from_slice(&((first + bmp.len()) as u32).to_le_bytes());
    out.extend_from_slice(bmp);
    out.extend_from_slice(&p);
    out
}

#[test]
fn the_root_is_the_nearest_folder_with_a_project_marker() {
    let f = Fixture::new();
    f.put("web/package.json", b"{}");
    f.dir("web/src/components");
    assert_eq!(root_for(&f.home.join("web/src/components"), &f.home), Some(f.home.join("web")));
    f.dir("api/.git");
    f.dir("api/cmd/server");
    assert_eq!(root_for(&f.home.join("api/cmd/server"), &f.home), Some(f.home.join("api")));
    // A file asked about stands for its folder.
    f.put("api/cmd/server/main.go", b"package main");
    assert_eq!(root_for(&f.home.join("api/cmd/server/main.go"), &f.home), Some(f.home.join("api")));
}

#[test]
fn without_a_marker_the_root_is_a_folder_that_looks_like_it_holds_icons_else_the_folder_itself() {
    let f = Fixture::new();
    f.dir("site/public");
    f.dir("site/pages/blog");
    assert_eq!(root_for(&f.home.join("site/pages/blog"), &f.home), Some(f.home.join("site")));
    f.dir("notes/2026");
    assert_eq!(root_for(&f.home.join("notes/2026"), &f.home), Some(f.home.join("notes/2026")));
}

#[test]
fn the_home_folder_and_system_folders_have_no_icon_and_the_walk_never_climbs_past_home() {
    let f = Fixture::new();
    assert_eq!(root_for(&f.home, &f.home), None);
    assert_eq!(root_for(Path::new("/"), &f.home), None);
    assert_eq!(root_for(Path::new("/tmp"), &f.home), None);
    assert_eq!(root_for(Path::new("/usr"), &f.home), None);
    assert_eq!(f.detect(""), None);
    // A marker in the home folder does not make all of it one project.
    f.put("package.json", b"{}");
    f.put("favicon.ico", &ico_bitmap(16, 32));
    f.dir("scratch/deep");
    assert_eq!(root_for(&f.home.join("scratch/deep"), &f.home), Some(f.home.join("scratch/deep")));
    assert_eq!(f.picked("scratch/deep"), None);
    // A folder that does not exist has no root.
    assert_eq!(root_for(&f.home.join("missing"), &f.home), None);
}

#[test]
fn the_well_known_names_win_in_their_order() {
    let f = Fixture::new();
    f.dir("app/.git");
    f.put("app/logo.png", &png(32, 32));
    f.put("app/icon.svg", SVG);
    assert_eq!(f.picked("app").as_deref(), Some("app/icon.svg"));
    f.put("app/favicon.png", &png(32, 32));
    assert_eq!(f.picked("app").as_deref(), Some("app/favicon.png"));
    f.put("app/favicon.ico", &ico_bitmap(32, 32));
    assert_eq!(f.picked("app").as_deref(), Some("app/favicon.ico"));
}

#[test]
fn icon_folders_rank_before_the_root_and_public_before_assets() {
    let f = Fixture::new();
    f.put("app/Cargo.toml", b"[package]");
    f.put("app/logo.svg", SVG);
    f.put("app/assets/logo.svg", SVG);
    assert_eq!(f.picked("app").as_deref(), Some("app/assets/logo.svg"));
    f.put("app/public/logo.svg", SVG);
    assert_eq!(f.picked("app").as_deref(), Some("app/public/logo.svg"));
}

#[test]
fn the_walk_finds_deeper_icons_skips_build_and_dependency_folders_and_hidden_ones() {
    let f = Fixture::new();
    f.put("mono/go.mod", b"module x");
    f.put("mono/node_modules/pkg/favicon.png", &png(16, 16));
    f.put("mono/target/doc/logo.png", &png(16, 16));
    f.put("mono/.hidden/favicon.png", &png(16, 16));
    assert_eq!(f.picked("mono"), None);
    f.put("mono/apps/web/src/brand-logo.png", &png(16, 16));
    // Not icon-like by name, not in an icon folder: no.
    assert_eq!(f.picked("mono"), None);
    f.put("mono/apps/web/src/images/brand.png", &png(16, 16));
    assert_eq!(f.picked("mono").as_deref(), Some("mono/apps/web/src/images/brand.png"));
    f.put("mono/apps/web/static/logo-mark.svg", SVG);
    assert_eq!(f.picked("mono").as_deref(), Some("mono/apps/web/static/logo-mark.svg"));
}

#[test]
fn a_theme_variant_ranks_after_the_plain_picture() {
    assert!(score("assets/logo-dark.svg").unwrap() > score("assets/logo.svg").unwrap());
    assert!(score("public/favicon.ico").unwrap() < score("favicon.ico").unwrap());
    assert_eq!(score("README.md"), None);
    assert_eq!(score("src/photo.png"), None);
    assert!(score("images/photo.png").is_some());
}

#[test]
fn nothing_outside_the_root_is_read_through_a_link() {
    let f = Fixture::new();
    f.put("outside/favicon.png", &png(16, 16));
    f.dir("proj/.git");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(f.home.join("outside/favicon.png"), f.home.join("proj/favicon.png")).unwrap();
        std::os::unix::fs::symlink(f.home.join("outside"), f.home.join("proj/public")).unwrap();
        assert_eq!(f.picked("proj"), None);
        // Nor through a link earlier in the path: `public/icons` is `outside/icons`.
        f.put("outside/icons/favicon.png", &png(16, 16));
        assert_eq!(f.picked("proj"), None);
        // A link that stays inside is fine.
        f.put("proj/brand/mark.svg", SVG);
        std::os::unix::fs::symlink(f.home.join("proj/brand/mark.svg"), f.home.join("proj/logo.svg")).unwrap();
        assert_eq!(f.picked("proj").as_deref(), Some("proj/logo.svg"));
    }
}

#[test]
fn a_candidate_that_cannot_be_sent_gives_way_to_the_next() {
    let f = Fixture::new();
    f.dir("big/.git");
    // Too big to send as it is.
    f.put("big/favicon.png", &vec![0u8; MAX_ICON_BYTES + 1]);
    // Not a picture at all, whatever its name.
    f.put("big/favicon.svg", b"#!/bin/sh\necho hi\n");
    f.put("big/logo.svg", SVG);
    assert_eq!(f.picked("big").as_deref(), Some("big/logo.svg"));
    // A FIFO named like an icon is never opened for reading.
    #[cfg(unix)]
    {
        let fifo = f.home.join("big/favicon.webp");
        let c = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(f.picked("big").as_deref(), Some("big/logo.svg"));
    }
}

#[test]
fn pngs_are_checked_by_their_header() {
    let p = png(32, 32);
    assert_eq!(png_size(&p), Some((32, 32)));
    assert_eq!(picture(&p).map(|x| x.0), Some("image/png"));
    let mut huge = p.clone();
    huge[16..20].copy_from_slice(&100_000u32.to_be_bytes());
    assert_eq!(png_size(&huge), None);
    assert_eq!(picture(&huge), None);
    assert_eq!(picture(&p[..10]), None);
}

#[test]
fn webp_goes_as_it_is_when_small() {
    // VP8 (lossy): frame tag, start code, 14-bit width and height.
    let mut w = b"RIFF\x20\0\0\0WEBPVP8 \x14\0\0\0\0\0\0\x9d\x01\x2a".to_vec();
    w.extend_from_slice(&[32, 0, 32, 0]);
    w.extend_from_slice(&[0u8; 10]);
    assert_eq!(webp_size(&w), Some((32, 32)));
    assert_eq!(picture(&w).map(|x| x.0), Some("image/webp"));
    // VP8L (lossless): signature, then width-1 and height-1 in 14 bits each.
    let mut l = b"RIFF\x20\0\0\0WEBPVP8L\x10\0\0\0\x2f".to_vec();
    l.extend_from_slice(&(63u32 | (15 << 14)).to_le_bytes());
    l.extend_from_slice(&[0u8; 10]);
    assert_eq!(webp_size(&l), Some((64, 16)));
    // VP8X (extended): canvas width-1 and height-1 in 24 bits each.
    let mut x = b"RIFF\x20\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0".to_vec();
    x.extend_from_slice(&[127, 0, 0, 127, 0, 0]);
    assert_eq!(webp_size(&x), Some((128, 128)));
    // A small file that declares a huge canvas (the app would decode all of it), or none: refused.
    let mut bomb = x.clone();
    bomb[24..30].copy_from_slice(&[0xff, 0x3f, 0, 0xff, 0x3f, 0]);
    assert_eq!(webp_size(&bomb), None);
    assert_eq!(picture(&bomb), None);
    let mut zero = w.clone();
    zero[26..30].copy_from_slice(&[0, 0, 0, 0]);
    assert_eq!(picture(&zero), None);
    assert_eq!(picture(&b"RIFF\x20\0\0\0WEBPVP8 "[..]), None);
}

#[test]
fn an_ico_gives_its_png_entry_or_its_bitmap_as_a_small_png() {
    let (mime, bytes) = picture(&ico_with_png()).unwrap();
    assert_eq!(mime, "image/png");
    assert_eq!(png_size(&bytes), Some((48, 48)), "the 48-pixel PNG entry is closer to 64 than the 16-pixel bitmap");
    for bpp in [32, 24, 8, 4, 1] {
        let (mime, bytes) = picture(&ico_bitmap(32, bpp)).unwrap_or_else(|| panic!("{bpp}-bit entry"));
        assert_eq!(mime, "image/png");
        assert_eq!(png_size(&bytes), Some((32, 32)), "{bpp}-bit entry");
    }
    // 32-bit with its own alpha: kept; the colour channels come out in RGBA order.
    let (_, _, rgba) = dib(&ico_bitmap(16, 32)[22..]).unwrap();
    assert_eq!(&rgba[..4], &[0x10, 0x40, 0xc0, 0xff]);
    // A big bitmap is scaled down.
    let (_, bytes) = picture(&ico_bitmap(0, 32)).unwrap();
    assert_eq!(png_size(&bytes), Some((BITMAP_SIDE, BITMAP_SIDE)));
}

#[test]
fn a_broken_ico_is_refused_without_reading_past_its_end() {
    let good = ico_bitmap(32, 32);
    for cut in [6, 10, 22, 40, 100, good.len() - 1] {
        assert_eq!(picture(&good[..cut]).map(|x| x.0), None, "cut at {cut}");
    }
    // An entry that points past the end of the file.
    let mut bad = good.clone();
    bad[18..22].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(picture(&bad), None);
    // A header with an absurd size, a compressed bitmap, a zero count.
    let mut wide = good.clone();
    wide[26..30].copy_from_slice(&100_000i32.to_le_bytes());
    assert_eq!(picture(&wide), None);
    let mut rle = good.clone();
    rle[38..42].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(picture(&rle), None);
    assert_eq!(picture(&[0, 0, 1, 0, 0, 0]), None);
}

#[test]
fn an_svg_that_could_run_or_load_something_is_refused() {
    assert!(safe_svg(SVG));
    assert!(safe_svg(b"\xef\xbb\xbf  <?xml version=\"1.0\"?><svg><use href=\"#a\"/></svg>"));
    assert!(safe_svg(b"<svg><image href=\"data:image/png;base64,AAAA\"/></svg>"));
    for bad in [
        &b"<svg><script>alert(1)</script></svg>"[..],
        b"<svg onload=\"x()\"></svg>",
        b"<svg><rect\nonclick = 'x'/></svg>",
        b"<!DOCTYPE svg [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><svg>&x;</svg>",
        b"<svg><image href=\"https://example.com/a.png\"/></svg>",
        b"<svg><image xlink:href=\"file:///etc/passwd\"/></svg>",
        b"<svg><use href='other.svg#a'/></svg>",
        b"<svg><rect fill=\"url(https://x/y)\"/></svg>",
        b"<svg><style>@import url(x.css);</style></svg>",
        b"<svg><foreignObject><p>x</p></foreignObject></svg>",
        b"<svg><a href=\"javascript:x()\"/></svg>",
        b"<svg><image><animate attributeName=\"href\" values=\"https://x/a.png\"/></image></svg>",
        b"<svg><image><set attributeName=\"href\" to=\"https://x/a.png\"/></image></svg>",
        b"<svg><style>rect{fill:u\\72l(https://x/y)}</style></svg>",
        b"<svg><rect style=\"fill:&#117;rl(https://x/y)\"/></svg>",
        b"not an svg",
        b"<html><body/></html>",
        b"<svg>\xff\xfe</svg>",
    ] {
        assert!(!safe_svg(bad), "{}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn the_png_encoder_writes_a_valid_stream() {
    let p = encode_png(3, 2, &[255; 24]);
    assert!(p.starts_with(PNG_SIG));
    assert_eq!(png_size(&p), Some((3, 2)));
    // IHDR's CRC is the one every decoder checks.
    let ihdr = &p[12..29];
    assert_eq!(&p[29..33], &crc32(&[ihdr]).to_be_bytes());
    assert_eq!(crc32(&[b"IEND"]), 0xae42_6082);
    // A picture bigger than one stored block still ends with the final one.
    let big = encode_png(200, 100, &vec![7; 200 * 100 * 4]);
    assert!(big.ends_with(&[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82]));
}

#[test]
fn shrink_keeps_the_aspect_and_averages() {
    let (w, h, px) = shrink(128, 64, &[200; 128 * 64 * 4], 64);
    assert_eq!((w, h), (64, 32));
    assert!(px.iter().all(|b| *b == 200));
    let (w, h, _) = shrink(16, 16, &[0; 16 * 16 * 4], 64);
    assert_eq!((w, h), (16, 16));
}

#[test]
fn a_huge_tree_is_cut_off_by_the_entry_budget() {
    let f = Fixture::new();
    f.dir("wide/.git");
    for i in 0..50 {
        f.dir(&format!("wide/d{i:02}"));
    }
    f.put("wide/d49/images/x.png", &png(8, 8));
    let started = Instant::now();
    let found = candidates(&f.home.join("wide"), Duration::from_millis(0));
    assert!(found.is_empty(), "a spent deadline walks nothing: {found:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(f.picked("wide").as_deref(), Some("wide/d49/images/x.png"));
}

/// The parsers of file bytes, fed noise and mangled real pictures: none panics (a panic aborts
/// the core), and whatever they accept is small.
#[test]
fn hostile_bytes_never_panic() {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    };
    let seeds = [ico_bitmap(32, 32), ico_bitmap(16, 8), ico_bitmap(32, 1), ico_with_png(), png(8, 8), SVG.to_vec()];
    for round in 0..4000 {
        let mut b = seeds[round % seeds.len()].clone();
        for _ in 0..(next() % 8) {
            let i = (next() as usize) % b.len();
            b[i] = next() as u8;
        }
        if round % 7 == 0 {
            b.truncate((next() as usize) % (b.len() + 1));
        }
        if let Some((_, out)) = picture(&b) {
            assert!(out.len() <= MAX_ICON_BYTES, "round {round}");
        }
        let _ = dib(&b);
        let _ = safe_svg(&b);
    }
}
