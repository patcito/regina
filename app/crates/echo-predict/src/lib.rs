//! Local echo prediction for remote terminals, and the sequenced input it
//! reconciles against, shared by the desktop app and the Regina mobile app.
//!
//! [`Predictor`] (module `predict`, re-exported here) is the whole state
//! machine; its rules are in that module's documentation. [`input`] numbers
//! outgoing input for the core's `INPUT_SEQ` frames and buffers it across a
//! reconnect. Neither depends on a UI toolkit or a terminal library: the
//! caller passes the terminal's state in ([`PredictContext`], a `cell_at`
//! reader) and draws the [`Overlay`] it gets back.

mod predict;
pub use predict::*;

pub mod input;

pub mod recorded;

/// The tests' terminal: libghostty-vt through the desktop's `ghostty-sys`.
#[cfg(test)]
mod vt;
