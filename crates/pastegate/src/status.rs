//! What the menu, the icon and `pastegate status` show. It never holds clipboard
//! contents or a source app.

use pastegate_core::Direction;
use serde::{Deserialize, Serialize};

/// The state of the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// What the app does at the moment.
    pub state: State,
    /// Universal Clipboard as a whole. When it is off, nothing crosses.
    pub universal_clipboard: bool,
    /// Copies from the other devices.
    pub incoming: Side,
    /// Copies to the other devices.
    pub outgoing: Side,
    /// What is wrong now. Each one needs the user.
    pub problems: Vec<String>,
    /// What happened to the last copy, when that is not what the user expects.
    pub notice: Option<String>,
}

/// What the app does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// It decides about each copy.
    Running,
    /// It stops as soon as the last copy is safe.
    Pausing,
    /// Universal Clipboard is as it was found at the start.
    Paused,
    /// It ends as soon as the last copy is safe.
    Quitting,
}

/// One direction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Side {
    /// The default policy. `None` without a valid configuration.
    pub policy: Option<String>,
    /// The end of the timed window, in milliseconds since 1970.
    pub window_ends_ms: Option<u64>,
    /// Whether the policy, a timed window or a rule can let a copy through.
    pub can_cross: bool,
    /// PasteGate closed this direction, but macOS does not confirm it. Then
    /// copies can cross whatever the policy says.
    pub unprotected: bool,
    /// The copy that waits.
    pub waiting: Option<Waiting>,
}

/// A copy that has not crossed yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// Names this copy as long as the app runs. An action on what the user saw
    /// carries it, so that it never does anything to a newer copy.
    pub copy: u64,
    /// What it waits for.
    #[serde(rename = "for")]
    pub wait: Wait,
    /// The kind of content.
    pub kind: String,
    /// The size, when known.
    pub bytes: Option<u64>,
    /// The time left, for a prompt or a delay.
    pub seconds_left: Option<u64>,
}

/// What a copy waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wait {
    /// The answer to the prompt.
    Answer,
    /// The end of the delay.
    Delay,
    /// The menu item or the command.
    Command,
    /// macOS still downloads it.
    Download,
    /// A rule needs a fact that is not known.
    Fact,
    /// It is allowed, and crosses in a moment.
    Transfer,
}

/// The five looks of the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// Copies can cross in at least one direction.
    Open,
    /// Nothing crosses.
    Closed,
    /// A copy waits.
    Waiting,
    /// PasteGate does nothing.
    Paused,
    /// The user has to look.
    Error,
}

impl Status {
    /// One direction.
    pub fn side(&self, direction: Direction) -> &Side {
        match direction {
            Direction::Incoming => &self.incoming,
            Direction::Outgoing => &self.outgoing,
        }
    }

    /// The icon for this state.
    pub fn look(&self) -> Look {
        let sides = [&self.incoming, &self.outgoing];
        if !self.problems.is_empty() {
            Look::Error
        } else if self.state != State::Running {
            Look::Paused
        } else if sides.iter().any(|side| side.waiting.is_some()) {
            Look::Waiting
        } else if self.universal_clipboard && sides.iter().any(|side| side.can_cross) {
            Look::Open
        } else {
            Look::Closed
        }
    }
}

/// `1.5 MB`, as macOS writes it.
pub fn size_text(bytes: u64) -> String {
    #[expect(clippy::cast_precision_loss, reason = "one decimal is shown")]
    let amount = bytes as f64;
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{:.1} KB", amount / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", amount / 1e6),
        _ => format!("{:.1} GB", amount / 1e9),
    }
}

#[cfg(test)]
pub(crate) fn sample() -> Status {
    Status {
        state: State::Running,
        universal_clipboard: true,
        incoming: Side {
            policy: Some("always".into()),
            can_cross: true,
            ..Side::default()
        },
        outgoing: Side {
            policy: Some("never".into()),
            ..Side::default()
        },
        problems: Vec::new(),
        notice: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_has_one_look_for_each_state() {
        let mut status = sample();
        assert_eq!(status.look(), Look::Open);
        status.incoming.can_cross = false;
        assert_eq!(status.look(), Look::Closed);
        // By a rule or a timed window, while the policy still says never.
        status.outgoing.can_cross = true;
        assert_eq!(status.look(), Look::Open);
        status.universal_clipboard = false;
        assert_eq!(status.look(), Look::Closed);
        status.incoming.waiting = Some(Waiting {
            copy: 1,
            wait: Wait::Answer,
            kind: "text".into(),
            bytes: None,
            seconds_left: None,
        });
        assert_eq!(status.look(), Look::Waiting);
        status.state = State::Paused;
        assert_eq!(status.look(), Look::Paused);
        status.problems.push("x".into());
        assert_eq!(status.look(), Look::Error);
    }
}
