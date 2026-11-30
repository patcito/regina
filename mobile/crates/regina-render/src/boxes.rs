//! Box drawing (U+2500..U+257F) and block elements (U+2580..U+259F) drawn
//! as rectangles that fill the cell exactly, as terminals draw them, rather
//! than from the font: a font's line glyphs stop short of the cell's edges
//! when the cell is taller than the font's box, which breaks every border a
//! TUI draws (tmux panes, htop meters, dialog frames).

/// One rectangle in cell-local pixels, and its alpha (shades are partial).
pub type Rect = (i32, i32, i32, i32, f32);

/// Arm weights of U+2500..U+257F, as `LRUD` (left, right, up, down): 0 none,
/// 1 light, 2 heavy, 3 double. Dashed lines are drawn solid; the diagonals
/// (`-`) are left to the font.
const BOX: [&str; 128] = [
    "1100", "2200", "0011", "0022", "1100", "2200", "0011", "0022", "1100", "2200", "0011", "0022", // 2500-250B
    "0101", "0201", "0102", "0202", "1001", "2001", "1002", "2002", "0110", "0210", "0120", "0220", // 250C-2517
    "1010", "2010", "1020", "2020", "0111", "0211", "0121", "0112", "0122", "0221", "0212", "0222", // 2518-2523
    "1011", "2011", "1021", "1012", "1022", "2021", "2012", "2022", "1101", "2101", "1201", "2201", // 2524-252F
    "1102", "2102", "1202", "2202", "1110", "2110", "1210", "2210", "1120", "2120", "1220", "2220", // 2530-253B
    "1111", "2111", "1211", "2211", "1121", "1112", "1122", "2121", "1221", "2112", "1212", "2221", // 253C-2547
    "2212", "2122", "1222", "2222", "1100", "2200", "0011", "0022", "3300", "0033", "0301", "0103", // 2548-2553
    "0303", "3001", "1003", "3003", "0310", "0130", "0330", "3010", "1030", "3030", "0311", "0133", // 2554-255F
    "0333", "3011", "1033", "3033", "3301", "1103", "3303", "3310", "1130", "3330", "3311", "1133", // 2560-256B
    "3333", "0101", "1001", "1010", "0110", "----", "----", "----", "1000", "0010", "0100", "0001", // 256C-2577
    "2000", "0020", "0200", "0002", "1200", "0012", "2100", "0021", // 2578-257F
];

/// The rectangles that draw `c` in a `w` x `h` cell with strokes `t` thick;
/// `None` for anything else (the font draws it).
pub fn shapes(c: char, w: i32, h: i32, t: i32) -> Option<Vec<Rect>> {
    let u = c as u32;
    match u {
        0x2500..=0x257F => lines(BOX[(u - 0x2500) as usize], w, h, t.max(1)),
        0x2580..=0x259F => Some(blocks(u, w, h)),
        _ => None,
    }
}

fn lines(spec: &str, w: i32, h: i32, t: i32) -> Option<Vec<Rect>> {
    let arms: Vec<u8> = spec.bytes().map(|b| b.wrapping_sub(b'0')).collect();
    if arms.iter().any(|a| *a > 3) {
        return None;
    }
    let (l, r, up, d) = (arms[0], arms[1], arms[2], arms[3]);
    let size = |weight: u8| match weight {
        2 => t * 2 + t / 2,
        _ => t,
    };
    let (cx, cy) = (w / 2, h / 2);
    // How wide the crossing strokes are, so arms meet without gaps.
    let vertical = size(up.max(d));
    let horizontal = size(l.max(r));
    let mut out = Vec::new();
    // A double line is two light lines a stroke apart on either side of the centre.
    let hline = |out: &mut Vec<Rect>, x0: i32, x1: i32, weight: u8| {
        if weight == 3 {
            for dy in [-t - t / 2, t / 2] {
                out.push((x0, cy + dy, x1 - x0, t, 1.0));
            }
        } else {
            let s = size(weight);
            out.push((x0, cy - s / 2, x1 - x0, s, 1.0));
        }
    };
    let vline = |out: &mut Vec<Rect>, y0: i32, y1: i32, weight: u8| {
        if weight == 3 {
            for dx in [-t - t / 2, t / 2] {
                out.push((cx + dx, y0, t, y1 - y0, 1.0));
            }
        } else {
            let s = size(weight);
            out.push((cx - s / 2, y0, s, y1 - y0, 1.0));
        }
    };
    let reach_h = vertical / 2 + if up.max(d) == 3 { t + t / 2 } else { 0 } + 1;
    let reach_v = horizontal / 2 + if l.max(r) == 3 { t + t / 2 } else { 0 } + 1;
    if l > 0 {
        hline(&mut out, 0, if up + d > 0 { cx + reach_h } else if r > 0 { w } else { cx + reach_h }, l);
    }
    if r > 0 && !(l > 0 && l == r && up + d == 0) {
        hline(&mut out, if up + d > 0 { cx - reach_h } else { cx }, w, r);
    }
    if up > 0 {
        vline(&mut out, 0, if l + r > 0 { cy + reach_v } else if d > 0 { h } else { cy + reach_v }, up);
    }
    if d > 0 && !(up > 0 && up == d && l + r == 0) {
        vline(&mut out, if l + r > 0 { cy - reach_v } else { cy }, h, d);
    }
    Some(out)
}

fn blocks(u: u32, w: i32, h: i32) -> Vec<Rect> {
    let eighth_h = |n: i32| (h * n + 4) / 8;
    let eighth_w = |n: i32| (w * n + 4) / 8;
    let (hw, hh) = (w / 2, h / 2);
    let quad = |ul: bool, ur: bool, ll: bool, lr: bool| {
        let mut v = Vec::new();
        if ul {
            v.push((0, 0, hw, hh, 1.0));
        }
        if ur {
            v.push((hw, 0, w - hw, hh, 1.0));
        }
        if ll {
            v.push((0, hh, hw, h - hh, 1.0));
        }
        if lr {
            v.push((hw, hh, w - hw, h - hh, 1.0));
        }
        v
    };
    match u {
        0x2580 => vec![(0, 0, w, hh, 1.0)],
        0x2581..=0x2587 => {
            let n = eighth_h((u - 0x2580) as i32);
            vec![(0, h - n, w, n, 1.0)]
        }
        0x2588 => vec![(0, 0, w, h, 1.0)],
        0x2589..=0x258F => vec![(0, 0, eighth_w((0x2590 - u) as i32), h, 1.0)],
        0x2590 => vec![(hw, 0, w - hw, h, 1.0)],
        0x2591 => vec![(0, 0, w, h, 0.25)],
        0x2592 => vec![(0, 0, w, h, 0.5)],
        0x2593 => vec![(0, 0, w, h, 0.75)],
        0x2594 => vec![(0, 0, w, eighth_h(1), 1.0)],
        0x2595 => vec![(w - eighth_w(1), 0, eighth_w(1), h, 1.0)],
        0x2596 => quad(false, false, true, false),
        0x2597 => quad(false, false, false, true),
        0x2598 => quad(true, false, false, false),
        0x2599 => quad(true, false, true, true),
        0x259A => quad(true, false, false, true),
        0x259B => quad(true, true, true, false),
        0x259C => quad(true, true, false, true),
        0x259D => quad(false, true, false, false),
        0x259E => quad(false, true, true, false),
        _ => quad(false, true, true, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cell as a coverage map.
    fn paint(c: char, w: i32, h: i32) -> Vec<Vec<f32>> {
        let mut px = vec![vec![0.0; w as usize]; h as usize];
        for (x, y, rw, rh, a) in shapes(c, w, h, 2).unwrap() {
            for yy in y.max(0)..(y + rh).min(h) {
                for xx in x.max(0)..(x + rw).min(w) {
                    px[yy as usize][xx as usize] = a;
                }
            }
        }
        px
    }

    #[test]
    fn lines_reach_the_cells_edges_and_meet_in_the_middle() {
        let (w, h) = (10, 20);
        let p = paint('─', w, h);
        assert!(p[10][0] > 0.0 && p[10][9] > 0.0, "a horizontal line spans the cell");
        assert!(p[0].iter().all(|v| *v == 0.0));
        let p = paint('│', w, h);
        assert!(p[0][5] > 0.0 && p[19][5] > 0.0);
        let p = paint('┌', w, h);
        assert!(p[10][9] > 0.0 && p[19][5] > 0.0, "right and down arms");
        assert_eq!(p[10][0], 0.0, "no left arm");
        assert_eq!(p[0][5], 0.0, "no up arm");
        assert!(p[10][5] > 0.0, "they meet");
        let p = paint('┼', w, h);
        assert!(p[10][0] > 0.0 && p[10][9] > 0.0 && p[0][5] > 0.0 && p[19][5] > 0.0);
        // Heavy is thicker than light.
        let light = paint('─', w, h).iter().filter(|r| r[0] > 0.0).count();
        let heavy = paint('━', w, h).iter().filter(|r| r[0] > 0.0).count();
        assert!(heavy > light);
        // Double: two lines with a gap.
        let col: Vec<bool> = paint('═', w, h).iter().map(|r| r[0] > 0.0).collect();
        let runs = col.windows(2).filter(|p| p[0] != p[1]).count();
        assert_eq!(runs, 4, "two separate strokes: {col:?}");
        assert!(shapes('╱', w, h, 2).is_none(), "diagonals are the font's");
        assert!(shapes('a', w, h, 2).is_none());
    }

    #[test]
    fn blocks_fill_exactly_their_part() {
        let (w, h) = (8, 16);
        let filled = |c| paint(c, w, h).iter().flatten().filter(|v| **v > 0.0).count();
        assert_eq!(filled('█'), 128);
        assert_eq!(filled('▀'), 64);
        assert_eq!(filled('▄'), 64);
        assert_eq!(filled('▌'), 64);
        assert_eq!(filled('▐'), 64);
        assert_eq!(filled('▁'), 16);
        assert_eq!(filled('▏'), 16);
        assert_eq!(filled('▚'), 64);
        assert_eq!(filled('▟'), 96);
        assert_eq!(paint('▒', w, h)[0][0], 0.5);
        let p = paint('▀', w, h);
        assert!(p[0][0] > 0.0 && p[7][7] > 0.0 && p[8][0] == 0.0);
    }

    #[test]
    fn every_box_entry_is_well_formed() {
        for (i, spec) in BOX.iter().enumerate() {
            let c = char::from_u32(0x2500 + i as u32).unwrap();
            assert_eq!(spec.len(), 4, "{c}");
            if !spec.contains('-') {
                assert!(!shapes(c, 9, 18, 2).unwrap().is_empty(), "{c} draws something");
            }
        }
    }
}
