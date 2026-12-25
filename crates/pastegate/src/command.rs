//! What the user can ask for, in the menu, in the settings or with the command.

use pastegate_core::{Direction, Policy, Preset};
use serde::{Deserialize, Serialize, Serializer};

/// One request. Sent to the running app as one line of JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
pub enum Command {
    /// Only the state.
    Status,
    /// Sets a default policy.
    Set {
        /// For this direction.
        #[serde(serialize_with = "write_direction")]
        direction: Direction,
        /// The policy.
        #[serde(serialize_with = "write_policy")]
        policy: Policy,
    },
    /// Sets both default policies.
    Preset {
        /// Its place in [`Preset::ALL`].
        number: usize,
    },
    /// Opens a timed window.
    Open {
        /// For this direction, or for both.
        #[serde(serialize_with = "write_directions")]
        direction: Option<Direction>,
        /// How long.
        minutes: u64,
    },
    /// Ends a timed window early.
    End {
        /// For this direction, or for both.
        #[serde(serialize_with = "write_directions")]
        direction: Option<Direction>,
    },
    /// Shares the outgoing copy that waits under `manual`.
    Share {
        /// Only this copy, see [`Waiting::copy`](crate::status::Waiting::copy).
        /// `None` means the one that waits.
        #[serde(default)]
        copy: Option<u64>,
    },
    /// Lets the incoming copy in that waits under `manual`.
    Accept {
        /// As for `Share`.
        #[serde(default)]
        copy: Option<u64>,
    },
    /// Drops a copy that waits.
    Cancel {
        /// In this direction, or in both.
        #[serde(serialize_with = "write_directions")]
        direction: Option<Direction>,
        /// As for `Share`.
        #[serde(default)]
        copy: Option<u64>,
    },
    /// Stops, and puts Universal Clipboard back as it was found.
    Pause,
    /// Starts again.
    Resume,
    /// Like `Pause`, but the answer comes when the settings are back.
    Reset,
}

/// The word for a direction.
pub fn direction_word(direction: Direction) -> &'static str {
    match direction {
        Direction::Incoming => "incoming",
        Direction::Outgoing => "outgoing",
    }
}

/// Every policy, in menu order.
pub const POLICIES: [Policy; 5] = [
    Policy::Always,
    Policy::Never,
    Policy::Ask,
    Policy::Delay,
    Policy::Manual,
];

/// The word for a preset in the command.
pub fn preset_word(preset: Preset) -> &'static str {
    match preset {
        Preset::FromIphoneOnly => "from-iphone",
        Preset::ToIphoneOnly => "to-iphone",
        Preset::AskBothWays => "ask",
        Preset::Everything => "everything",
        Preset::Nothing => "nothing",
    }
}

fn write_direction<S: Serializer>(value: &Direction, to: S) -> Result<S::Ok, S::Error> {
    to.serialize_str(direction_word(*value))
}

fn write_directions<S: Serializer>(value: &Option<Direction>, to: S) -> Result<S::Ok, S::Error> {
    value.map(direction_word).serialize(to)
}

fn write_policy<S: Serializer>(value: &Policy, to: S) -> Result<S::Ok, S::Error> {
    to.serialize_str(value.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_survives_the_socket() {
        let mut all = vec![
            Command::Status,
            Command::Preset { number: 2 },
            Command::Open {
                direction: Some(Direction::Outgoing),
                minutes: 5,
            },
            Command::End { direction: None },
            Command::Share { copy: None },
            Command::Share { copy: Some(7) },
            Command::Accept { copy: Some(7) },
            Command::Cancel {
                direction: None,
                copy: None,
            },
            Command::Pause,
            Command::Resume,
            Command::Reset,
        ];
        for direction in Direction::ALL {
            all.extend(POLICIES.map(|policy| Command::Set { direction, policy }));
        }
        for command in all {
            let line = serde_json::to_string(&command).unwrap();
            assert_eq!(serde_json::from_str::<Command>(&line).unwrap(), command);
        }
        assert!(serde_json::from_str::<Command>(r#"{"command":"other"}"#).is_err());
    }
}
