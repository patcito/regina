//! What the proof-of-life string does not cover: attributes it never sets,
//! the default colours, and bytes a remote program (or a broken link) can send
//! that are not well-formed VT. The grid must keep its shape whatever comes in.

use regina_vt::{Grid, Terminal};

fn invariant(g: &Grid) {
    assert_eq!(g.cells.len(), g.cols as usize * g.rows as usize, "rows * cols cells");
    if let Some((x, y)) = g.cursor {
        assert!(x < g.cols && y < g.rows, "cursor ({x},{y}) inside {}x{}", g.cols, g.rows);
    }
    for row in 0..g.rows {
        let covered: u32 = g.runs(row).iter().map(|r| r.cols as u32).sum();
        assert_eq!(covered, g.cols as u32, "runs cover row {row}");
    }
}

#[test]
fn italic_is_read_from_the_style() {
    let mut t = Terminal::new(10, 2).unwrap();
    t.write(b"\x1b[3mi\x1b[0mn");
    let g = t.snapshot().unwrap();
    assert!(g.cell(0, 0).unwrap().italic);
    assert!(!g.cell(0, 0).unwrap().bold);
    assert!(!g.cell(1, 0).unwrap().italic);
}

#[test]
fn default_foreground_and_background_are_not_swapped() {
    let g = Terminal::new(4, 1).unwrap().snapshot().unwrap();
    let luma = |c: regina_vt::Rgb| 299 * c.r as u32 + 587 * c.g as u32 + 114 * c.b as u32;
    assert!(luma(g.fg) > luma(g.bg), "light text on a dark background: fg {} bg {}", g.fg.hex(), g.bg.hex());
}

#[test]
fn malformed_input_keeps_the_grid_whole() {
    let mut t = Terminal::new(20, 5).unwrap();
    let inputs: &[&[u8]] = &[
        b"\xff\xfe\xc3\x28 invalid utf-8 \xe2\x82",
        b"\x1b[99999;99999H far away",
        b"\x1b[38;2;999;-1;300mbad rgb\x1b[0m",
        b"\x1b[",
        b"\x1b]0;unterminated title",
        b"\x1b[?1049h alt screen \x1b[?1049l",
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} zwj family".as_bytes(),
        b"\x1b[5;20H\xe4\xb8\xad wide at the last column",
        &[0u8; 64],
    ];
    for bytes in inputs {
        t.write(bytes);
        invariant(&t.snapshot().unwrap());
    }
    // Byte at a time, as a slow link delivers it.
    for b in b"\x1b[1;31mred\x1b[0m\r\n" {
        t.write(std::slice::from_ref(b));
    }
    let g = t.snapshot().unwrap();
    invariant(&g);
    assert!((0..g.rows).any(|r| g.row_text(r).contains("red")));
}

#[test]
fn an_empty_write_is_harmless() {
    let mut t = Terminal::new(3, 1).unwrap();
    t.write(b"");
    assert_eq!(t.snapshot().unwrap().row_text(0), "");
}

#[test]
fn a_terminal_moves_between_threads() {
    let mut t = Terminal::new(8, 1).unwrap();
    t.write(b"one");
    let t = std::thread::spawn(move || {
        let mut t = t;
        t.write(b" two");
        t
    })
    .join()
    .unwrap();
    let mut t = t;
    assert_eq!(t.snapshot().unwrap().row_text(0), "one two");
}

#[test]
fn a_hidden_cursor_is_none() {
    let mut t = Terminal::new(10, 2).unwrap();
    t.write(b"ab\x1b[?25l");
    assert_eq!(t.snapshot().unwrap().cursor, None, "DECTCEM off hides the cursor");
    t.write(b"\x1b[?25h");
    assert_eq!(t.snapshot().unwrap().cursor, Some((2, 0)));
}
