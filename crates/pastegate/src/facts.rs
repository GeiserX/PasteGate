//! From what macOS says about a copy to what the engine wants to know. A fact
//! that macOS did not say stays unknown.

use pastegate_core::{AppId, ClipText, Direction, Item, Kind, Marking};
use pastegate_macos::{self as macos, Change, Loss, Marks, Snapshot};

/// The gate of a direction.
pub fn gate_of(direction: Direction) -> macos::Direction {
    match direction {
        Direction::Incoming => macos::Direction::Incoming,
        Direction::Outgoing => macos::Direction::Outgoing,
    }
}

/// What the types alone say.
pub fn of_change(change: &Change) -> Item {
    Item {
        marking: marking(change.marks),
        kind: Some(kind(change.kind)),
        size: None,
        text: None,
        app: change
            .source_app
            .as_ref()
            .map(|app| AppId::new(app.as_str())),
    }
}

/// What the content says.
pub fn of_snapshot(snapshot: &Snapshot) -> Item {
    // A type that gave no data has a size that nobody knows.
    let complete = snapshot.losses().is_empty();
    Item {
        marking: marking(snapshot.marks()),
        kind: Some(kind(snapshot.kind())),
        size: complete.then(|| snapshot.size()),
        text: snapshot.text().map(ClipText::new),
        app: None,
    }
}

/// Whether the snapshot can take the place of the copy it was read from. A file
/// promise works only while the copy of its app is on the clipboard.
pub fn can_replace(snapshot: &Snapshot) -> bool {
    !snapshot
        .losses()
        .iter()
        .any(|loss| matches!(loss, Loss::FilePromise { .. }))
}

fn marking(marks: Marks) -> Marking {
    if marks.concealed {
        Marking::Concealed
    } else if marks.transient {
        Marking::Transient
    } else {
        Marking::Unmarked
    }
}

fn kind(kind: macos::Kind) -> Kind {
    match kind {
        macos::Kind::Text => Kind::Text,
        macos::Kind::Link => Kind::Link,
        macos::Kind::Image => Kind::Image,
        macos::Kind::File => Kind::File,
        macos::Kind::Other => Kind::Other,
    }
}
