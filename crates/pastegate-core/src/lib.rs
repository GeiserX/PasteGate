//! The part of PasteGate that decides. It makes no macOS calls and reads no
//! clock: the caller passes events with a time to [`Engine::handle`] and
//! performs the [`Effect`]s it gets back.
//!
//! The only input and output is in [`ConfigFile`] and [`StateFile`], which the
//! engine itself never uses.
//!
//! No `Debug` output or error in this crate contains clipboard contents.

mod config;
mod engine;
mod files;
mod item;
mod rules;
mod time;

pub use config::{Config, ConfigDoc, ConfigError, Policy, Preset};
pub use engine::{Effect, Engine, Event, Hold, Reason};
pub use files::{ConfigFile, StateFile};
pub use item::{AppId, ClipText, Direction, Fact, Item, ItemId, Kind, Marking, PerDirection};
pub use time::{BootId, Mono, Now, Wall, Window, WindowLength};
