use std::fmt;
use std::sync::Arc;

use objc2::rc::Retained;
use objc2_app_kit::{NSPasteboard, NSPasteboardItem};
use objc2_foundation::{NSData, NSString};

use crate::change::{is_file_promise, is_remote, kind_of, marks_of};
use crate::{Error, Kind, Marks, Result};

/// The clipboard at one moment, in memory only. `Debug` hides the content.
#[derive(Clone, PartialEq, Eq)]
pub struct Snapshot {
    // Shared, because each write hands a clone to another thread.
    items: Arc<Vec<Item>>,
    losses: Vec<Loss>,
}

/// One clipboard item. The same content can have several types.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Item {
    types: Vec<(String, Vec<u8>)>,
}

/// Something a [`Snapshot`] could not keep. Writing the snapshot back does not
/// bring it back.
///
/// A snapshot also never keeps who owned the clipboard. An app that promised
/// data for later has delivered it during the read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loss {
    /// A file promise. Only the source app can write the file, and only while
    /// its own copy is on the clipboard. The type is not read, because reading
    /// it can make the app write the file.
    FilePromise {
        /// The position of the item.
        item: usize,
        /// The content type.
        name: String,
    },
    /// The type was announced, but no data came.
    NoData {
        /// The position of the item.
        item: usize,
        /// The content type.
        name: String,
    },
}

impl Item {
    /// An empty item.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the content for one type.
    pub fn with(mut self, name: &str, data: impl Into<Vec<u8>>) -> Self {
        self.types.push((name.to_owned(), data.into()));
        self
    }

    /// The types and the size of each one.
    pub fn types(&self) -> impl Iterator<Item = (&str, usize)> {
        self.types.iter().map(|(name, data)| (&**name, data.len()))
    }

    /// The content for one type.
    pub fn data(&self, name: &str) -> Option<&[u8]> {
        self.types
            .iter()
            .find(|(have, _)| have == name)
            .map(|(_, data)| &**data)
    }
}

impl fmt::Debug for Item {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.types()).finish()
    }
}

impl Snapshot {
    /// A snapshot made from items instead of the clipboard.
    pub fn new(items: Vec<Item>) -> Self {
        Self {
            items: Arc::new(items),
            losses: Vec::new(),
        }
    }

    /// The items in order.
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// What could not be kept. Empty means every byte is here.
    pub fn losses(&self) -> &[Loss] {
        &self.losses
    }

    /// The size in bytes, all types together.
    pub fn size(&self) -> u64 {
        self.items
            .iter()
            .flat_map(Item::types)
            .map(|(_, size)| size as u64)
            .sum()
    }

    /// The kind of content.
    pub fn kind(&self) -> Kind {
        kind_of(&self.type_names())
    }

    /// The marks the source app put on it.
    pub fn marks(&self) -> Marks {
        marks_of(&self.type_names())
    }

    /// Whether it came from another device.
    pub fn is_remote(&self) -> bool {
        is_remote(&self.type_names())
    }

    /// The plain text, for rules that look at it.
    pub fn text(&self) -> Option<&str> {
        self.items
            .iter()
            .find_map(|item| item.data("public.utf8-plain-text"))
            .and_then(|data| std::str::from_utf8(data).ok())
    }

    fn type_names(&self) -> Vec<String> {
        let kept = self.items.iter().flat_map(Item::types);
        let lost = self.losses.iter().map(|loss| match loss {
            Loss::FilePromise { name, .. } | Loss::NoData { name, .. } => name.clone(),
        });
        kept.map(|(name, _)| name.to_owned()).chain(lost).collect()
    }

    /// Reads everything. This can block for as long as a download takes.
    pub(crate) fn read(pasteboard: &NSPasteboard) -> Result<Self> {
        let found = pasteboard.pasteboardItems().ok_or(Error::Unreadable)?;
        let mut items = Vec::new();
        let mut losses = Vec::new();
        for (index, item) in found.iter().enumerate() {
            let mut kept = Item::new();
            for name in item.types().iter() {
                let text = name.to_string();
                if is_file_promise(&text) {
                    losses.push(Loss::FilePromise {
                        item: index,
                        name: text,
                    });
                } else if let Some(data) = item.dataForType(&name) {
                    kept.types.push((text, data.to_vec()));
                } else {
                    losses.push(Loss::NoData {
                        item: index,
                        name: text,
                    });
                }
            }
            items.push(kept);
        }
        Ok(Self {
            items: Arc::new(items),
            losses,
        })
    }

    /// Fresh objects for one write. An item without types is left out, because
    /// macOS refuses it.
    pub(crate) fn to_pasteboard_items(&self) -> Result<Vec<Retained<NSPasteboardItem>>> {
        self.items
            .iter()
            .filter(|item| !item.types.is_empty())
            .map(|item| {
                let object = NSPasteboardItem::new();
                for (name, data) in &item.types {
                    let name = NSString::from_str(name);
                    if !object.setData_forType(&NSData::with_bytes(data), &name) {
                        return Err(Error::WriteRefused);
                    }
                }
                Ok(object)
            })
            .collect()
    }
}

impl fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Snapshot")
            .field("bytes_per_type", &self.items)
            .field("losses", &self.losses)
            .finish()
    }
}
