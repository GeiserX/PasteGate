use std::fmt;

use serde::Deserialize;

/// Which way a copy travels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// From another device to this Mac.
    Incoming,
    /// From this Mac to the other devices.
    Outgoing,
}

impl Direction {
    /// Both directions.
    pub const ALL: [Self; 2] = [Self::Incoming, Self::Outgoing];
}

/// One value for each direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PerDirection<T> {
    /// The value for [`Direction::Incoming`].
    pub incoming: T,
    /// The value for [`Direction::Outgoing`].
    pub outgoing: T,
}

impl<T> PerDirection<T> {
    /// The value for `direction`.
    pub fn get(&self, direction: Direction) -> &T {
        match direction {
            Direction::Incoming => &self.incoming,
            Direction::Outgoing => &self.outgoing,
        }
    }

    pub(crate) fn get_mut(&mut self, direction: Direction) -> &mut T {
        match direction {
            Direction::Incoming => &mut self.incoming,
            Direction::Outgoing => &mut self.outgoing,
        }
    }

    pub(crate) fn map<U>(&self, mut f: impl FnMut(&T) -> U) -> PerDirection<U> {
        PerDirection {
            incoming: f(&self.incoming),
            outgoing: f(&self.outgoing),
        }
    }
}

/// The generation of an item. The engine gives every copy a new, higher one,
/// and never uses one twice in a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ItemId(pub(crate) u64);

impl ItemId {
    /// The number alone, for example to name the item to another process.
    pub fn number(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// What kind of content an item holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Plain or styled text.
    Text,
    /// A URL.
    Link,
    /// A picture.
    Image,
    /// One or more files.
    File,
    /// Known to be none of the above.
    Other,
}

/// Whether the source app marked the content as concealed or transient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Marking {
    /// Not known yet. The item waits.
    #[default]
    Unknown,
    /// The content types are known and none of them is such a mark.
    Unmarked,
    /// Marked as concealed, for example by a password manager.
    Concealed,
    /// Marked as transient.
    Transient,
}

/// Clipboard text. `Debug` hides it.
#[derive(Clone, PartialEq, Eq)]
pub struct ClipText(String);

impl ClipText {
    /// Wraps the text.
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ClipText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ClipText(hidden)")
    }
}

/// The bundle id of the app a copy came from. `Debug` hides it, because logs
/// hold only the kind, the size and the decision.
#[derive(Clone, PartialEq, Eq)]
pub struct AppId(String);

impl AppId {
    /// Wraps the bundle id.
    pub fn new(bundle_id: impl Into<String>) -> Self {
        Self(bundle_id.into())
    }

    /// The bundle id.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for AppId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AppId(hidden)")
    }
}

/// What is known about a copy. `None` means "not known yet", never "absent".
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Item {
    /// Concealed or transient mark.
    pub marking: Marking,
    /// Content kind.
    pub kind: Option<Kind>,
    /// Size in bytes.
    pub size: Option<u64>,
    /// The text, for a text or a link.
    pub text: Option<ClipText>,
    /// The source app. Rules use it for outgoing copies only.
    pub app: Option<AppId>,
}

impl Item {
    /// Adds newer facts. A fact that is known never becomes unknown, and a
    /// concealed or transient mark never goes away.
    pub(crate) fn learn(&mut self, newer: Self) {
        if matches!(self.marking, Marking::Unknown | Marking::Unmarked)
            && newer.marking != Marking::Unknown
        {
            self.marking = newer.marking;
        }
        self.kind = newer.kind.or(self.kind);
        self.size = newer.size.or(self.size);
        self.text = newer.text.or_else(|| self.text.take());
        self.app = newer.app.or_else(|| self.app.take());
    }
}

/// Something about an item that the decision needs and that is not known yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fact {
    /// [`Item::marking`]
    Marking,
    /// [`Item::kind`]
    Kind,
    /// [`Item::size`]
    Size,
    /// [`Item::text`]
    Text,
    /// [`Item::app`]
    App,
}
