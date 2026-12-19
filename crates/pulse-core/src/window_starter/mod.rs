// Ported from upstream Sources/Pulse/Usage/WindowPrimer.swift and Providers/WindowStarter.swift.
//! The window starter sends "hi" when an opted-in account has a due or idle usage window.
//! Off by default and behind the pane's risk confirmation; see `docs`' `window-starter.md` upstream.
//!
//! `primer` decides when (pure, tested), `starter` sends (the provider's own command-line tool).
//! The timer that joins them runs in the Tauri app (`src-tauri/src/window_starter_ipc.rs`).

pub mod primer;
pub mod starter;

pub use primer::{eligible, is_due, kept, Action, Primer, Run, GRACE_SECONDS, PROVIDERS};
pub use starter::Outcome;
