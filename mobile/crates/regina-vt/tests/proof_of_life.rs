//! Feeds the proof-of-life VT string through the real libghostty-vt (the host
//! build in mobile/libs/host) and checks the grid cell by cell.

use regina_vt::{Rgb, Terminal, Width, proof_of_life};

#[test]
fn text_lands_where_the_bytes_put_it() {
    let g = proof_of_life(40, 8).expect("terminal");
    assert_eq!((g.cols, g.rows, g.cells.len()), (40, 8, 320));
    assert_eq!(g.row_text(0), "regina mobile vt");
    assert_eq!(g.row_text(1), "true colour  bg");
    assert_eq!(g.row_text(2), "wide: 中文 ok 🚀");
    // CUP 4;3 moved the cursor back over "xxxxxxxx" and overwrote columns 3..7.
    assert_eq!(g.row_text(3), "xxmovedx");
    assert_eq!(g.row_text(4), "bold underline");
    assert_eq!(g.row_text(5), "");
}

#[test]
fn colours_resolve_per_cell() {
    let g = proof_of_life(40, 8).unwrap();
    let r = g.cell(0, 0).unwrap();
    assert!(r.bold, "SGR 1 on 'regina'");
    assert!(r.fg.is_some(), "SGR 32 gives an explicit foreground");
    assert_eq!(g.cell(7, 0).unwrap().fg, None, "SGR 0 back to the default");
    assert!(!g.cell(7, 0).unwrap().bold);
    // 256-colour 208 is the xterm orange #ff8700.
    assert_eq!(g.cell(14, 0).unwrap().fg, Some(Rgb { r: 0xff, g: 0x87, b: 0x00 }));
    // True colour is passed through untouched.
    assert_eq!(g.cell(0, 1).unwrap().fg, Some(Rgb { r: 80, g: 160, b: 255 }));
    // SGR 41: a background on " bg ", none before it.
    assert!(g.cell(12, 1).unwrap().bg.is_some());
    assert_eq!(g.cell(11, 1).unwrap().bg, None);
    assert!(g.cell(5, 4).unwrap().underline);
    assert!(g.cell(0, 4).unwrap().bold);
}

#[test]
fn wide_characters_take_two_columns() {
    let g = proof_of_life(40, 8).unwrap();
    let zhong = g.cell(6, 2).unwrap();
    assert_eq!((zhong.text.as_str(), zhong.width), ("中", Width::Wide));
    assert_eq!(g.cell(7, 2).unwrap().width, Width::SpacerTail);
    assert_eq!(g.cell(8, 2).unwrap().text, "文");
    let runs = g.runs(2);
    let covered: u16 = runs.iter().map(|r| r.cols).sum();
    assert_eq!(covered, 40, "runs cover every column, spacer tails included");
}

#[test]
fn cursor_ends_where_the_last_cup_put_it() {
    let g = proof_of_life(40, 8).unwrap();
    // CSI 6;10 H is 1-based: column 10, row 6.
    assert_eq!(g.cursor, Some((9, 5)));
}

#[test]
fn runs_merge_equal_looks() {
    let g = proof_of_life(40, 8).unwrap();
    let runs = g.runs(0);
    assert_eq!(runs[0].text, "regina");
    assert!(runs[0].bold);
    assert_eq!(runs[0].fg.hex().len(), 7);
    assert_eq!(runs[1].text, " mobile ");
    assert_eq!(runs[1].fg, g.fg);
    assert_eq!(runs[2].text, "vt");
}

#[test]
fn writes_accumulate_and_snapshots_repeat() {
    let mut t = Terminal::new(10, 2).unwrap();
    t.write(b"ab");
    t.write(b"\x1b[31mc");
    let a = t.snapshot().unwrap();
    let b = t.snapshot().unwrap();
    assert_eq!(a, b);
    assert_eq!(a.row_text(0), "abc");
    assert!(a.cell(2, 0).unwrap().fg.is_some());
}
