//! Regina mobile's terminal: one attached terminal of a regina-core, from the
//! bytes its attach stream delivers to the [`Frame`](regina_frame::Frame)
//! the canvas draws, and from the person's keys, taps and pastes back to the
//! bytes the program asked for.
//!
//! - [`TerminalSession`]: the VT model (libghostty-vt, through `regina-vt`
//!   and the shared `ghostty-vt` binding), the attach stream's frames, input
//!   sequencing, echo prediction (`regina-echo`, the desktop's own), deferred
//!   history, scrollback, selection and the frame.
//! - [`link`]: what the session needs from the connection (`regina-client`).
//! - [`keys`]: key names to libghostty keys, the accessory bar.
//! - [`field`]: the soft keyboard and input-method composition.
//! - [`selection`], [`history`], [`urls`], [`paths`] (file paths the core confirmed, as links).

pub mod field;
pub mod history;
pub mod keys;
pub mod link;
pub mod paths;
pub mod search;
pub mod selection;
mod session;
pub mod trace;
pub mod urls;

pub use link::{Link, LinkDown, RecordingLink, Sent, StreamEvent};
pub use regina_echo::PredictionMode;
pub use regina_frame;
pub use serde_json;
pub use session::{BuiltHistory, CLEAR_HOLD, Changed, HistoryJob, MAX_HOLD, MAX_KEYBOARD_PASTE, MAX_SELECTION_TEXT, Settings, TYPING_PAUSE, TerminalSession, Work};
