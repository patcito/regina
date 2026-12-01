//! Regina mobile's app state, independent of the UI toolkit: the `Backend`
//! seam that mirrors regina-client, a mock backend, the real-client adapter,
//! pairing and validation, settings, terminal themes, and [`core::AppCore`],
//! which the Exact data crate (mobile/regina/data) answers the screens from.

pub mod backend;
pub mod commands;
pub mod keymap;
pub mod settings_file;
pub mod core;
pub mod keys;
pub mod layout;
pub mod layout_sync;
pub mod legacy;
pub mod mock;
pub mod panes;
pub mod model;
pub mod pairing;
pub mod real;
pub mod screen;
pub mod settings;
pub mod themes;

pub use backend::{Attached, Backend, BackendError, BackendEvent, LayoutState, NewIn, Op, ServerInfo, TermStream};
pub use core::{AppCore, ImportReport, LegacyHost};
pub use model::{AppKind, ConnectionState, HostConfig, Status, TerminalKey};
