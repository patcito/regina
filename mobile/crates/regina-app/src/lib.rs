//! Regina mobile's app state, independent of the UI toolkit: the `Backend`
//! seam that mirrors regina-client, a mock backend, the real-client adapter,
//! pairing and validation, settings, terminal themes, [`core_local`]'s search
//! for the core on this computer and [`app_update`]'s update check, and
//! [`core::AppCore`], which the Exact data crate (mobile/regina/data) answers
//! the screens from.

pub mod agent_theme;
pub mod telegram;
pub mod file_links;
pub mod file_browser;
pub mod attention;
pub mod backend;
pub mod blocks;
pub mod core_hosts;
pub mod core_local;
pub mod app_update;
pub mod commands;
pub mod keymap;
pub mod keyedit;
pub mod settings_file;
pub mod control;
pub mod core;
pub mod diag;
pub mod floats;
pub mod fonts;
pub mod keys;
pub mod layouts;
pub mod layout;
pub mod layout_sync;
pub mod machines;
pub mod legacy;
pub mod mock;
pub mod network;
pub mod panes;
pub mod model;
pub mod notify;
pub mod pairing;
pub mod programs;
pub mod project_icons;
pub mod git;
pub mod exec;
pub mod real;
pub mod screen;
pub mod settings;
pub mod theme_files;
pub mod themes;
pub mod theme_scope;
pub mod chrome;
pub mod transfer;

pub use backend::{Attached, Backend, BackendError, BackendEvent, LayoutState, NewIn, Op, ServerInfo, TermStream};
pub use core::{AppCore, ImportReport, LegacyHost};
pub use model::{AppKind, ConnectionState, HostConfig, Status, TerminalKey};
pub use network::{HeadscalePrefs, NetworkAction, NetworkMode, NetworkPrefs, NetworkStatusSnapshot};
