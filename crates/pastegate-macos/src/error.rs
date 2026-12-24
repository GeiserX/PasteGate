use std::fmt;
use std::time::Duration;

use crate::{Direction, Gate};

/// What went wrong. No variant holds clipboard contents.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The gate was set, but reading it back shows another state. A managed
    /// profile or a value for this host only wins over ours.
    GateNotConfirmed {
        /// The gate.
        direction: Direction,
        /// The state we asked for.
        wanted: Gate,
    },
    /// The settings could not be stored.
    SettingsNotSaved,
    /// Universal Clipboard is switched off on this Mac, so nothing can cross.
    SharingDisabled,
    /// The outgoing gate must be closed for this.
    OutgoingGateOpen,
    /// The user does not let this app read the clipboard.
    AccessDenied,
    /// Reading would show a system prompt, and the caller did not allow one.
    WouldPrompt,
    /// The content did not arrive in time.
    TimedOut(Duration),
    /// Too many earlier reads still wait for their content.
    TooManyReads,
    /// macOS has not taken the write yet, because it still downloads the item
    /// that is on the clipboard. The write goes on and ends later.
    WriteStillRunning,
    /// The write never started, because too many earlier ones still wait for
    /// macOS. The clipboard stays as it is, so call again later.
    WriteNotStarted,
    /// The clipboard changed, so the item is no longer the one asked for.
    Changed,
    /// The change did not come from another device.
    NotRemote,
    /// macOS gave no items.
    Unreadable,
    /// macOS did not take the items.
    WriteRefused,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::GateNotConfirmed { direction, wanted } => write!(
                f,
                "the {direction} gate is not {wanted} after it was set; another setting may override it"
            ),
            Self::SettingsNotSaved => f.write_str("macOS did not save the setting"),
            Self::SharingDisabled => f.write_str("Universal Clipboard is off on this Mac"),
            Self::OutgoingGateOpen => f.write_str("the outgoing gate is open"),
            Self::AccessDenied => f.write_str("the user does not allow reading the clipboard"),
            Self::WouldPrompt => f.write_str("reading the clipboard would show a system prompt"),
            Self::TimedOut(after) => write!(f, "no content after {after:?}"),
            Self::TooManyReads => f.write_str("too many earlier reads are still waiting"),
            Self::WriteStillRunning => f.write_str("macOS has not finished the write yet"),
            Self::WriteNotStarted => {
                f.write_str("the write did not start, too many earlier ones are waiting")
            }
            Self::Changed => f.write_str("the clipboard changed in the meantime"),
            Self::NotRemote => f.write_str("the item did not come from another device"),
            Self::Unreadable => f.write_str("macOS returned no clipboard items"),
            Self::WriteRefused => f.write_str("macOS did not accept the clipboard items"),
        }
    }
}

impl std::error::Error for Error {}
