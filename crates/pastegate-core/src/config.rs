use std::{fmt, str::FromStr, time::Duration};

use serde::Deserialize;
use toml_edit::{DocumentMut, Item as TomlItem, Value};

use crate::{
    item::{Direction, PerDirection},
    rules::{RawRule, Rule},
};

const DEFAULT_ASK_TIMEOUT: u64 = 30;
const DEFAULT_DELAY: u64 = 10;

/// What happens to a copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    /// It crosses at once.
    Always,
    /// It does not cross.
    Never,
    /// A prompt asks. No answer means no.
    Ask,
    /// It crosses after a set time, unless cancelled or replaced.
    Delay,
    /// It crosses only on a hotkey, a menu item or a command.
    Manual,
}

impl Policy {
    /// The word used in the configuration file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Never => "never",
            Self::Ask => "ask",
            Self::Delay => "delay",
            Self::Manual => "manual",
        }
    }
}

/// A ready-made pair of default policies. A preset does not change the rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Preset {
    /// Incoming always, outgoing never.
    #[default]
    FromIphoneOnly,
    /// Incoming never, outgoing always.
    ToIphoneOnly,
    /// Ask in both directions.
    AskBothWays,
    /// Always in both directions.
    Everything,
    /// Never in both directions.
    Nothing,
}

impl Preset {
    /// Every preset, in menu order.
    pub const ALL: [Self; 5] = [
        Self::FromIphoneOnly,
        Self::ToIphoneOnly,
        Self::AskBothWays,
        Self::Everything,
        Self::Nothing,
    ];

    /// The name shown to the user.
    pub fn name(self) -> &'static str {
        match self {
            Self::FromIphoneOnly => "From iPhone only",
            Self::ToIphoneOnly => "To iPhone only",
            Self::AskBothWays => "Ask both ways",
            Self::Everything => "Everything",
            Self::Nothing => "Nothing",
        }
    }

    /// The default policies it sets.
    pub fn defaults(self) -> PerDirection<Policy> {
        let (incoming, outgoing) = match self {
            Self::FromIphoneOnly => (Policy::Always, Policy::Never),
            Self::ToIphoneOnly => (Policy::Never, Policy::Always),
            Self::AskBothWays => (Policy::Ask, Policy::Ask),
            Self::Everything => (Policy::Always, Policy::Always),
            Self::Nothing => (Policy::Never, Policy::Never),
        };
        PerDirection { incoming, outgoing }
    }
}

/// Why a configuration could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// There is no file.
    Missing,
    /// The file could not be read or written.
    Io(String),
    /// The file is wrong.
    Invalid {
        /// Line in the file, from 1, when it is known.
        line: Option<usize>,
        /// What is wrong.
        message: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("there is no configuration file"),
            Self::Io(message) => write!(f, "cannot access the configuration file: {message}"),
            Self::Invalid {
                line: Some(line),
                message,
            } => write!(f, "line {line}: {message}"),
            Self::Invalid {
                line: None,
                message,
            } => f.write_str(message),
        }
    }
}

impl std::error::Error for ConfigError {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    incoming: Policy,
    outgoing: Policy,
    #[serde(default = "default_ask_timeout")]
    ask_timeout_seconds: u64,
    #[serde(default = "default_delay")]
    delay_seconds: u64,
    #[serde(default)]
    allow_concealed: bool,
    #[serde(default)]
    rules: Vec<RawRule>,
}

fn default_ask_timeout() -> u64 {
    DEFAULT_ASK_TIMEOUT
}

fn default_delay() -> u64 {
    DEFAULT_DELAY
}

/// A configuration that passed validation. There is no way to build one that
/// did not.
#[derive(Debug, Clone)]
pub struct Config {
    pub(crate) defaults: PerDirection<Policy>,
    pub(crate) ask_timeout: Duration,
    pub(crate) delay: Duration,
    pub(crate) allow_concealed: bool,
    pub(crate) rules: Vec<Rule>,
}

impl Config {
    /// The default policy of a direction.
    pub fn default_policy(&self, direction: Direction) -> Policy {
        *self.defaults.get(direction)
    }

    /// How long a prompt waits for an answer.
    pub fn ask_timeout(&self) -> Duration {
        self.ask_timeout
    }

    /// How long `delay` waits.
    pub fn delay(&self) -> Duration {
        self.delay
    }

    /// Whether every copy in `direction` gets the same decision under both
    /// configurations. The two times do not count, because they do not decide.
    /// Neither do the rules for the other direction.
    pub(crate) fn decides_like(&self, other: &Self, direction: Direction) -> bool {
        let rules = |config: &Self| -> Vec<Rule> {
            let concerned = config.rules.iter().filter(|rule| rule.concerns(direction));
            concerned.cloned().collect()
        };
        let (left, right) = (rules(self), rules(other));
        self.allow_concealed == other.allow_concealed
            && self.default_policy(direction) == other.default_policy(direction)
            && left.len() == right.len()
            && left.iter().zip(&right).all(|(a, b)| a.decides_like(b))
    }

    /// Whether the protection of concealed and transient content is off.
    pub fn allow_concealed(&self) -> bool {
        self.allow_concealed
    }
}

impl From<Preset> for Config {
    fn from(preset: Preset) -> Self {
        Self {
            defaults: preset.defaults(),
            ask_timeout: Duration::from_secs(DEFAULT_ASK_TIMEOUT),
            delay: Duration::from_secs(DEFAULT_DELAY),
            allow_concealed: false,
            rules: Vec::new(),
        }
    }
}

impl FromStr for Config {
    type Err = ConfigError;

    fn from_str(text: &str) -> Result<Self, ConfigError> {
        let raw: RawConfig = toml_edit::de::from_str(text)
            .map_err(|error| invalid(text, error.span(), error.message()))?;
        for (key, seconds) in [
            ("ask_timeout_seconds", raw.ask_timeout_seconds),
            ("delay_seconds", raw.delay_seconds),
        ] {
            if !(1..=3600).contains(&seconds) {
                return Err(ConfigError::Invalid {
                    line: None,
                    message: format!("`{key}` must be from 1 to 3600"),
                });
            }
        }
        let rules = raw
            .rules
            .into_iter()
            .enumerate()
            .map(|(index, rule)| {
                rule.check().map_err(|message| ConfigError::Invalid {
                    line: None,
                    message: format!("rule {}: {message}", index + 1),
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            defaults: PerDirection {
                incoming: raw.incoming,
                outgoing: raw.outgoing,
            },
            ask_timeout: Duration::from_secs(raw.ask_timeout_seconds),
            delay: Duration::from_secs(raw.delay_seconds),
            allow_concealed: raw.allow_concealed,
            rules,
        })
    }
}

/// The text of a configuration file, for changes that keep the user's comments
/// and layout.
#[derive(Debug, Clone)]
pub struct ConfigDoc(DocumentMut);

impl ConfigDoc {
    pub(crate) fn parse(text: &str) -> Result<Self, ConfigError> {
        text.parse()
            .map(Self)
            .map_err(|error: toml_edit::TomlError| invalid(text, error.span(), error.message()))
    }

    /// The file for a first run.
    pub(crate) fn new(preset: Preset) -> Self {
        let mut doc = Self(DocumentMut::new());
        doc.apply_preset(preset);
        doc
    }

    /// Sets the default policy of a direction.
    pub fn set_default(&mut self, direction: Direction, policy: Policy) {
        let key = match direction {
            Direction::Incoming => "incoming",
            Direction::Outgoing => "outgoing",
        };
        self.set(key, policy.as_str());
    }

    /// Sets both default policies and leaves the rules alone.
    pub fn apply_preset(&mut self, preset: Preset) {
        for direction in Direction::ALL {
            self.set_default(direction, *preset.defaults().get(direction));
        }
    }

    /// The whole document, for settings without a method here, such as rules.
    /// [`ConfigFile::edit`](crate::ConfigFile::edit) validates the result.
    pub fn document_mut(&mut self) -> &mut DocumentMut {
        &mut self.0
    }

    fn set(&mut self, key: &str, value: impl Into<Value>) {
        let mut value = value.into();
        if let Some(old) = self.0.get(key).and_then(TomlItem::as_value) {
            // The comment behind a value belongs to the value.
            *value.decor_mut() = old.decor().clone();
        }
        self.0[key] = TomlItem::Value(value);
    }
}

impl fmt::Display for ConfigDoc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

fn invalid(text: &str, span: Option<std::ops::Range<usize>>, message: &str) -> ConfigError {
    ConfigError::Invalid {
        line: span
            .and_then(|span| text.get(..span.start))
            .map(|before| before.matches('\n').count() + 1),
        message: message.trim_end().to_owned(),
    }
}
