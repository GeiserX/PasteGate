//! The macOS side of PasteGate.
//!
//! - [`Gates`] opens and closes each direction of Universal Clipboard.
//! - [`Clipboard`] reads, classifies and writes the clipboard.
//! - [`Clipboard::share`], [`Clipboard::withdraw`], [`Clipboard::hold`] and
//!   [`Clipboard::deliver`] move one item at a time.
//! - [`Watcher`] reports every change from a thread of its own.
//!
//! The mechanism and its measured limits are in `docs/DESIGN.md`.
//!
//! # Threads
//!
//! Every type here can be used from any thread. Content is always read on a
//! separate thread with a timeout, because the content of a remote item is
//! downloaded at that moment. The call still waits for the result, up to the
//! timeout, so call it from a worker thread and not from the main one.
//!
//! # Privacy
//!
//! `Debug` output and errors hold content types, sizes and counts. They never
//! hold clipboard contents or the source app.
#![cfg(target_os = "macos")]

mod change;
mod clipboard;
mod error;
mod gates;
mod snapshot;
#[cfg(test)]
mod testing;
mod transfer;
mod watch;

pub use change::{AppId, Change, Kind, Marks, Origin};
pub use clipboard::{Access, Clipboard, QUIET_TIME, ReadOptions, Written};
pub use error::Error;
pub use gates::{Direction, Gate, GateStatus, Gates, ResetOutcome, Sharing};
pub use snapshot::{Item, Loss, Snapshot};
pub use transfer::{Exposed, Held, PutBack, SHARE_TIME, ShareReport, Withdrawal};
pub use watch::Watcher;

/// The result of every fallible call in this crate.
pub type Result<T> = std::result::Result<T, Error>;
