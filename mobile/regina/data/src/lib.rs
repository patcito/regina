//! Regina's data source: what app.contract's sources answer.
//!
//! `proofOfLife(cols, rows)` runs regina_vt::PROOF_OF_LIFE through
//! libghostty-vt (linked statically by the regina-vt crate) and answers the
//! grid as lines of styled runs, which the terminal route draws. `sampleHost()`
//! is a fixed list of sessions for the screens' design work.
//!
//! The network (`net.rs`, shapes in net.contract) answers the live sources:
//! paired hosts and their sessions (`reginaNet`), live terminals
//! (`reginaScreen`) and the mutations that pair, type, resize, create and
//! close, over regina-client (QUIC with the TLS-over-TCP fallback).
//!
//! `sampleHost` is baked into the plan at build time. `proofOfLife` must not
//! be: Exact's bake boots the app on the build machine and compiles every
//! answer it gets into the plan (contract/cli `bake_with_warnings`), and a
//! baked value is never asked again on the device. A baked grid would be the
//! build machine's libghostty-vt (mobile/libs/host), drawn by a phone that
//! never calls its own. So off a phone the source answers `DeferredAtBake`
//! (the bake leaves it pending and compiles nothing for it), and on Android
//! and iOS it runs the libghostty-vt linked into that binary at boot.

use exact_runner::{Answer, DataError, DataSource, Native, Store, Value};

pub mod net;

#[allow(dead_code, clippy::all)]
mod shapes {
    include!(concat!(env!("OUT_DIR"), "/shapes.rs"));
}
use shapes::{ContractValue, Host, Line, Screen, Session, Span, TermFrame, Workspace};

/// The app's data source.
#[derive(Default)]
pub struct Regina {
    native: Native,
    /// Started at the first network answer, on the device (see `answer`).
    net: Option<net::Net>,
}

fn number(args: &[Value], i: usize, source: &str) -> Result<u16, DataError> {
    args.get(i)
        .and_then(Value::as_number)
        .filter(|n| n.fract() == 0.0 && (1.0..=500.0).contains(n))
        .map(|n| n as u16)
        .ok_or_else(|| DataError::BadArguments(source.into()))
}

/// The proof-of-life grid as the view's `Screen` record.
pub fn screen(cols: u16, rows: u16) -> Result<Screen, regina_vt::Error> {
    Ok(grid_screen(&regina_vt::proof_of_life(cols, rows)?, "libghostty-vt"))
}

/// A libghostty-vt grid as the view's `Screen` record: styled runs per row.
pub fn grid_screen(grid: &regina_vt::Grid, engine: &str) -> Screen {
    let lines = (0..grid.rows)
        .map(|row| Line {
            row: row as f64,
            spans: grid
                .runs(row)
                .into_iter()
                .map(|r| Span {
                    col: r.col as f64,
                    text: r.text,
                    fg: r.fg.hex(),
                    bg: r.bg.hex(),
                    bold: r.bold,
                    underline: r.underline,
                })
                .collect(),
        })
        .collect();
    let (cursor_col, cursor_row) = grid.cursor.map_or((-1.0, -1.0), |(c, r)| (c as f64, r as f64));
    Screen {
        engine: engine.into(),
        cols: grid.cols as f64,
        rows: grid.rows as f64,
        background: grid.bg.hex(),
        cursor_col,
        cursor_row,
        lines,
    }
}

fn session(id: &str, title: &str, cwd: &str, status: &str, ago: &str) -> Session {
    Session { id: id.into(), title: title.into(), cwd: cwd.into(), status: status.into(), ago: ago.into() }
}

/// A fixed host until phase 1 pairs with a real herdr-core.
pub fn sample_host() -> Host {
    Host {
        name: "Sample host".into(),
        workspaces: vec![
            Workspace {
                name: "regina".into(),
                sessions: vec![
                    session("1", "shell", "~/regina", "Running", "now"),
                    session("2", "cargo test", "~/regina/core", "Done", "12m"),
                ],
            },
            Workspace { name: "dotfiles".into(), sessions: vec![session("3", "nvim", "~/dotfiles", "Idle", "1h")] },
        ],
    }
}

/// Only a phone binary answers the grid: see the crate docs.
const ANSWERS_ON_THIS_TARGET: bool = cfg!(any(target_os = "android", target_os = "ios"));

fn proof_of_life_value(args: &[Value]) -> Result<Value, DataError> {
    let (cols, rows) = (number(args, 0, PROOF_OF_LIFE)?, number(args, 1, PROOF_OF_LIFE)?);
    if !ANSWERS_ON_THIS_TARGET {
        return Err(DataError::DeferredAtBake {
            message: "proofOfLife is answered on the device by its own libghostty-vt, never baked".into(),
            warning: false,
        });
    }
    screen(cols, rows).map(|s| s.to_value()).map_err(|e| DataError::Unavailable(format!("libghostty-vt: {e}")))
}

const PROOF_OF_LIFE: &str = "proofOfLife";
mod terminal;
pub use terminal::{attach as attach_terminal, detach as detach_terminal, ingest as terminal_ingest};

fn text(args: &[Value], i: usize, source: &str) -> Result<String, DataError> {
    args.get(i).and_then(Value::as_str).map(str::to_string).ok_or_else(|| DataError::BadArguments(source.into()))
}

/// A terminal view as the view's `TermFrame` record.
fn term_frame(v: terminal::View, open: Option<String>) -> Value {
    TermFrame {
        frame: v.frame,
        title: v.title,
        selection: v.selection,
        ended: v.ended,
        ctrl: v.ctrl,
        alt: v.alt,
        predicting: v.predicting,
        preview: v.preview,
        generation: v.generation,
        open: open.unwrap_or_default(),
    }
    .to_value()
}

/// The terminal screen's sources (data/src/terminal.rs). Not baked: a
/// terminal is the device's, never the build machine's.
fn terminal_source(source: &str, args: &[Value]) -> Option<Result<Value, DataError>> {
    let unavailable = |e: String| DataError::Unavailable(e);
    Some(match source {
        "terminalFrame" => {
            if !ANSWERS_ON_THIS_TARGET {
                return Some(Err(DataError::DeferredAtBake {
                    message: "a terminal is answered on the device, never baked".into(),
                    warning: false,
                }));
            }
            text(args, 0, source).and_then(|k| terminal::frame(&k).map(|v| term_frame(v, None)).map_err(unavailable))
        }
        "terminalMessage" => (|| {
            let (k, m) = (text(args, 0, source)?, text(args, 1, source)?);
            terminal::message(&k, &m).map(|(v, open)| term_frame(v, open)).map_err(unavailable)
        })(),
        "terminalField" => (|| {
            let (k, v) = (text(args, 0, source)?, text(args, 1, source)?);
            let composing = args.get(2).and_then(Value::as_bool).unwrap_or(false);
            terminal::field(&k, &v, composing).map(|v| term_frame(v, None)).map_err(unavailable)
        })(),
        "terminalAccessory" => (|| {
            let (k, n) = (text(args, 0, source)?, text(args, 1, source)?);
            terminal::accessory(&k, &n).map(|v| term_frame(v, None)).map_err(unavailable)
        })(),
        "terminalKey" => (|| {
            let (k, code, name) = (text(args, 0, source)?, text(args, 1, source)?, text(args, 2, source)?);
            let flag = |i: usize, bit: u16| if args.get(i).and_then(Value::as_bool).unwrap_or(false) { bit } else { 0 };
            let mods = flag(3, 1) | flag(4, 2) | flag(5, 4) | flag(6, 8);
            terminal::key(&k, &code, &name, mods).map(|v| term_frame(v, None)).map_err(unavailable)
        })(),
        "terminalPaste" => (|| {
            let (k, t) = (text(args, 0, source)?, text(args, 1, source)?);
            terminal::paste(&k, &t).map(|v| term_frame(v, None)).map_err(unavailable)
        })(),
        _ => return None,
    })
}

/// Network answers are the device's: the bake (on the build machine, with no
/// paired host and no secret store) must not compile an empty host list into
/// the plan, where it would never be asked again. `REGINA_NET_ON_HOST=1`
/// lets a desktop development run answer them too.
fn net_answers_here() -> bool {
    ANSWERS_ON_THIS_TARGET || std::env::var_os("REGINA_NET_ON_HOST").is_some_and(|v| v == "1")
}

impl DataSource for Regina {
    fn query(&mut self, source: &str, args: &[Value]) -> Result<Value, DataError> {
        match source {
            PROOF_OF_LIFE => proof_of_life_value(args),
            "sampleHost" => Ok(sample_host().to_value()),
            s if net::SOURCES.contains(&s) => Err(DataError::DeferredAtBake {
                message: format!("{s} is the network's, answered on the device"),
                warning: false,
            }),
            _ => terminal_source(source, args).unwrap_or_else(|| Err(DataError::UnknownSource(source.into()))),
        }
    }

    fn answer(&mut self, store: &mut Store, source: &str, args: &[Value]) -> Result<Answer, DataError> {
        if !net::SOURCES.contains(&source) || !net_answers_here() {
            return self.query(source, args).map(Answer::Now);
        }
        let native = self.native.clone();
        self.net.get_or_insert_with(|| net::Net::new(native)).answer(store, source, args)
    }

    fn grants(&self) -> &str {
        static GRANTS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        GRANTS.get_or_init(net::Net::grants)
    }

    fn native(&self) -> Option<Native> {
        Some(self.native.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deferred(r: Result<Value, DataError>) -> bool {
        matches!(r, Err(DataError::DeferredAtBake { warning: false, .. }))
    }

    /// Both lanes' sources reach their own module through `query`, the only
    /// way the bake (on the build machine) asks them.
    #[test]
    fn every_source_reaches_its_own_module() {
        let mut r = Regina::default();
        assert!(matches!(r.query("sampleHost", &[]), Ok(Value::Record(_))));
        // Off a phone the device's sources defer, never bake: the network's...
        for &s in net::SOURCES {
            assert!(deferred(r.query(s, &[])), "{s}");
        }
        // ...the terminal's resource...
        assert!(deferred(r.query("terminalFrame", &[Value::str("lib-test")])));
        assert!(deferred(r.query(PROOF_OF_LIFE, &[Value::Number(48.0), Value::Number(12.0)])));
        // ...while the terminal's mutations answer here (the local preview).
        let sent = r.query("terminalField", &[Value::str("lib-test"), Value::str("\u{200B}x")]);
        assert!(matches!(sent, Ok(Value::Record(_))), "{sent:?}");
        terminal::detach("lib-test");
        assert!(matches!(r.query("terminalField", &[]), Err(DataError::BadArguments(_))));
        assert!(matches!(r.query("nothing", &[]), Err(DataError::UnknownSource(s)) if s == "nothing"));
        // No source is claimed by both lanes.
        for &s in net::SOURCES {
            assert!(terminal_source(s, &[]).is_none(), "{s}");
        }
    }

    /// The network is started only where it answers: a bake gets the
    /// deferral, and no client thread.
    #[test]
    fn the_bake_starts_no_network() {
        if net_answers_here() {
            return; // REGINA_NET_ON_HOST=1: a development run that answers them
        }
        let mut r = Regina::default();
        let mut store = Store::new(r.grants(), Vec::new());
        assert!(matches!(
            r.answer(&mut store, "reginaNet", &[]),
            Err(DataError::DeferredAtBake { warning: false, .. })
        ));
        assert!(r.net.is_none());
    }
}
