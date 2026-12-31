//! The system tray (Linux): the icon, its badge and its menu, served from this
//! process by `regina-tray` (a freedesktop StatusNotifierItem with a dbusmenu).
//! Exact's Linux host has no tray API (its status items are on Windows only),
//! so the native side is here, and the view only tells it what to show and
//! takes back what the person chose:
//!
//! - `trayUpdate(on, attention, w0..w5)`: the tray on or off, how many
//!   sessions wait for the person, and the first few of them as `key title`.
//!   Turning it on starts the icon the first time; off takes it away. Answers
//!   at once.
//! - `trayPoll(now)`: the oldest choice not yet settled (`show`, `new`,
//!   `settings`, `open <key>`, `quit`), or none. The view asks every tick.
//! - `trayAck(seq)`: the view has acted on choices up to `seq`.
//!
//! `REGINA_NO_TRAY=1` and the screens' own test run (`REGINA_SETTINGS_FILE=off`)
//! never put an icon on the bus. Other platforms answer the same and do nothing.

use exact_data_seam::{DataError, Value};

use crate::shapes::{ContractValue, Reply, TrayIn};
use crate::{flag, number, text};

pub const SOURCES: &[&str] = &["trayUpdate", "trayPoll", "trayAck"];

/// How many waiting sessions `trayUpdate` takes.
pub const WAITING_ARGS: usize = 6;

pub fn is_source(source: &str) -> bool {
    SOURCES.contains(&source)
}

/// What the bake and a first frame see: no choice.
pub fn placeholder(source: &str) -> Option<Value> {
    (source == "trayPoll").then(|| TrayIn { seq: 0.0, action: String::new(), arg: String::new() }.to_value())
}

fn reply(ok: bool) -> Value {
    Reply { ok, error: String::new(), code: String::new(), id: String::new() }.to_value()
}

/// Whether this run may put an icon on the bus.
fn allowed() -> bool {
    std::env::var_os("REGINA_NO_TRAY").is_none() && std::env::var("REGINA_SETTINGS_FILE").map_or(true, |v| v != "off")
}

pub fn answer(source: &str, args: &[Value]) -> Option<Result<Value, DataError>> {
    Some(Ok(match source {
        "trayUpdate" => {
            let waiting: Vec<(String, String)> = (0..WAITING_ARGS)
                .filter_map(|i| {
                    let s = text(args, 2 + i);
                    let (key, title) = s.split_once(' ')?;
                    Some((key.to_string(), title.trim().to_string()))
                })
                .collect();
            imp::update(flag(args, 0) && allowed(), number(args, 1).max(0.0) as u32, waiting);
            reply(true)
        }
        "trayPoll" => {
            if number(args, 0) == 0.0 {
                return placeholder(source).map(Ok);
            }
            let (seq, action, arg) = imp::peek();
            TrayIn { seq: seq as f64, action, arg }.to_value()
        }
        "trayAck" => {
            imp::ack(number(args, 0).max(0.0) as u64);
            reply(true)
        }
        _ => return None,
    }))
}

#[cfg(target_os = "linux")]
mod imp {
    use regina_tray::{State, Tray, Waiting};
    use std::sync::Mutex;

    static TRAY: Mutex<Option<Tray>> = Mutex::new(None);

    pub fn update(on: bool, attention: u32, waiting: Vec<(String, String)>) {
        let mut slot = TRAY.lock().unwrap();
        if !on {
            // Dropping the tray takes the icon off the bus.
            *slot = None;
            return;
        }
        let tray = slot.get_or_insert_with(Tray::start);
        tray.set(State { attention, waiting: waiting.into_iter().map(|(key, title)| Waiting { key, title }).collect() });
    }

    pub fn peek() -> (u64, String, String) {
        match TRAY.lock().unwrap().as_ref().and_then(|t| t.peek()) {
            Some((seq, action)) => {
                let (name, arg) = action.parts();
                (seq, name.to_string(), arg.to_string())
            }
            None => (0, String::new(), String::new()),
        }
    }

    pub fn ack(seq: u64) {
        if let Some(t) = TRAY.lock().unwrap().as_ref() {
            t.ack(seq);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    pub fn update(_on: bool, _attention: u32, _waiting: Vec<(String, String)>) {}
    pub fn peek() -> (u64, String, String) {
        (0, String::new(), String::new())
    }
    pub fn ack(_seq: u64) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(v: &Value, i: usize) -> &Value {
        match v {
            Value::Record(r) => &r[i],
            other => panic!("not a record: {other:?}"),
        }
    }

    #[test]
    fn the_sources_answer_without_a_tray_and_the_first_frame_sees_no_choice() {
        std::env::set_var("REGINA_NO_TRAY", "1");
        let r = answer("trayUpdate", &[Value::Bool(true), Value::Number(2.0), Value::str("h~a build agent"), Value::str("")]).unwrap().unwrap();
        assert_eq!(at(&r, 0), &Value::Bool(true));
        // Before the first tick the clock is zero: nothing is asked of the tray.
        let first = answer("trayPoll", &[Value::Number(0.0)]).unwrap().unwrap();
        assert_eq!((at(&first, 0), at(&first, 1).as_str()), (&Value::Number(0.0), Some("")));
        let poll = answer("trayPoll", &[Value::Number(1000.0)]).unwrap().unwrap();
        assert_eq!((at(&poll, 0), at(&poll, 1).as_str()), (&Value::Number(0.0), Some("")), "no icon, no choice");
        assert!(answer("trayAck", &[Value::Number(3.0)]).is_some());
        assert!(is_source("trayPoll") && !is_source("settingsFile"));
    }
}
