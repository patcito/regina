//! Regina's data source: what app.contract's sources answer.
//!
//! `proofOfLife(cols, rows)` runs regina_vt::PROOF_OF_LIFE through
//! libghostty-vt (linked statically by the regina-vt crate) and answers the
//! grid as lines of styled runs, which the terminal route draws. `sampleHost()`
//! is a fixed list of sessions until phase 1 reads them from herdr-core.
//!
//! `sampleHost` is baked into the plan at build time. `proofOfLife` must not
//! be: Exact's bake boots the app on the build machine and compiles every
//! answer it gets into the plan (contract/cli `bake_with_warnings`), and a
//! baked value is never asked again on the device. A baked grid would be the
//! build machine's libghostty-vt (mobile/libs/host), drawn by a phone that
//! never calls its own. So off a phone the source answers `DeferredAtBake`
//! (the bake leaves it pending and compiles nothing for it), and on Android
//! and iOS it runs the libghostty-vt linked into that binary at boot.

use exact_runner::{DataError, DataSource, Value};

#[allow(dead_code, clippy::all)]
mod shapes {
    include!(concat!(env!("OUT_DIR"), "/shapes.rs"));
}
use shapes::{ContractValue, Host, Line, Screen, Session, Span, Workspace};

/// The app's data source.
#[derive(Default)]
pub struct Regina;

fn number(args: &[Value], i: usize, source: &str) -> Result<u16, DataError> {
    args.get(i)
        .and_then(Value::as_number)
        .filter(|n| n.fract() == 0.0 && (1.0..=500.0).contains(n))
        .map(|n| n as u16)
        .ok_or_else(|| DataError::BadArguments(source.into()))
}

/// The proof-of-life grid as the view's `Screen` record.
pub fn screen(cols: u16, rows: u16) -> Result<Screen, regina_vt::Error> {
    let grid = regina_vt::proof_of_life(cols, rows)?;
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
    Ok(Screen {
        engine: "libghostty-vt".into(),
        cols: grid.cols as f64,
        rows: grid.rows as f64,
        background: grid.bg.hex(),
        cursor_col,
        cursor_row,
        lines,
    })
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

impl DataSource for Regina {
    fn query(&mut self, source: &str, args: &[Value]) -> Result<Value, DataError> {
        match source {
            PROOF_OF_LIFE => proof_of_life_value(args),
            "sampleHost" => Ok(sample_host().to_value()),
            _ => Err(DataError::UnknownSource(source.into())),
        }
    }
}
