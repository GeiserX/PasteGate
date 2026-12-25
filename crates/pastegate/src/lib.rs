//! The PasteGate app: it connects the decisions of `pastegate-core` to the
//! clipboard and gates of `pastegate-macos`, and shows them in the menu bar.
//!
//! # Threads
//!
//! - The main thread shows the menu, the prompts and the settings. It waits for
//!   nothing.
//! - The control thread owns the [`controller::Controller`], which decides what
//!   to do next. It waits for nothing either.
//! - The clipboard thread does one [`jobs::Job`] at a time. Only this one can be
//!   stuck, for as long as macOS downloads a remote item.
//!
//! # Privacy
//!
//! Log lines hold the kind, the size and the decision, and nothing else.
#![cfg(target_os = "macos")]

pub mod cli;
pub mod clock;
pub mod command;
pub mod controller;
pub mod facts;
pub mod jobs;
pub mod paths;
pub mod rules;
pub mod runner;
pub mod socket;
pub mod status;
pub mod ui;
