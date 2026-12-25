//! The work on the clipboard that can take long. One thread does one job at a
//! time, and each job ends with one [`Outcome`].

use std::time::Duration;

use pastegate_macos::{
    Change, Clipboard, Error, Gate, Gates, Marks, Origin, PutBack, ReadOptions, ShareReport,
    Snapshot, Written,
};

use crate::facts;

/// macOS gives up a download after 30 seconds, and it takes no write before
/// that. So a shorter wait would free nothing.
const DOWNLOAD: Duration = Duration::from_secs(31);

/// Something to do on the clipboard.
#[derive(Debug, Clone)]
pub enum Job {
    /// Look at the types of what is there now. Reads no content.
    Look,
    /// Read this copy.
    Read(isize),
    /// Take a remote item off the clipboard.
    TakeOff {
        /// The item.
        arrival: Change,
        /// What was on the clipboard before it. The controller fills it in when
        /// the job starts, because the job before it can still tell.
        earlier: Option<Snapshot>,
        /// Read it first, because it may be delivered later. An item that must
        /// not cross is never downloaded.
        keep: bool,
    },
    /// Share this copy with the other devices.
    Share {
        /// Its change count.
        count: isize,
        /// The marks it had when it was allowed.
        marks: Marks,
    },
    /// Put a held item on the clipboard.
    Deliver {
        /// The change count of its arrival.
        count: isize,
        /// The change count that it may replace. A newer copy stays.
        over: isize,
        /// The item.
        item: Snapshot,
    },
}

/// What a job did.
#[derive(Debug, Clone)]
pub enum Outcome {
    /// What is there.
    Looked(Change),
    /// The content of the copy with this change count.
    Read(isize, Result<Snapshot, Error>),
    /// A remote item left the clipboard, or not.
    TakenOff {
        /// The item.
        arrival: Change,
        /// Its content, if it was read.
        item: Option<Result<Snapshot, Error>>,
        /// What is there instead.
        put_back: Result<PutBack, Error>,
    },
    /// The copy was shared.
    Shared(ShareReport),
    /// The copy got other marks after it was allowed, so it was not shared.
    MarksChanged(Change),
    /// The copy was not shared.
    NotShared(Error),
    /// A file promise cannot be shared, and writing it again would break it.
    Promised,
    /// The held item is on the clipboard, or not.
    Delivered {
        /// The change count of its arrival.
        count: isize,
        /// How it went.
        written: Result<Written, Error>,
    },
}

impl Outcome {
    /// Whether a share or a delivery ended without a write that landed or can
    /// still land.
    pub fn wrote_nothing(&self) -> bool {
        match self {
            Self::Shared(ShareReport { written, .. }) | Self::Delivered { written, .. } => {
                !matches!(written, Ok(_) | Err(Error::WriteStillRunning))
            }
            // The gate did not close after the write.
            Self::NotShared(Error::GateNotConfirmed {
                wanted: Gate::Closed,
                ..
            }) => false,
            Self::NotShared(_) | Self::MarksChanged(_) | Self::Promised => true,
            Self::Looked(_) | Self::Read(..) | Self::TakenOff { .. } => false,
        }
    }
}

/// Does one job. This can take as long as a download.
pub fn perform(job: Job, clipboard: &Clipboard, gates: &Gates) -> Outcome {
    let options = ReadOptions {
        timeout: DOWNLOAD,
        allow_prompt: false,
    };
    match job {
        Job::Look => Outcome::Looked(clipboard.current()),
        Job::Read(count) => Outcome::Read(count, clipboard.snapshot(count, options)),
        Job::TakeOff {
            arrival,
            earlier,
            keep,
        } => {
            let (item, put_back) = if keep {
                match clipboard.hold(&arrival, earlier.as_ref(), options) {
                    Ok(held) => (Some(held.item), held.put_back),
                    // Only a newer copy, because the caller passes remote items.
                    Err(Error::Changed) => (Some(Err(Error::Changed)), Ok(PutBack::NewerCopy)),
                    Err(error) => (Some(Err(error.clone())), Err(error)),
                }
            } else {
                (None, clipboard.discard(&arrival, earlier.as_ref()))
            };
            Outcome::TakenOff {
                arrival,
                item,
                put_back,
            }
        }
        Job::Share { count, marks } => share(clipboard, gates, count, marks, options),
        Job::Deliver { count, over, item } => Outcome::Delivered {
            count,
            written: clipboard.deliver(over, &item),
        },
    }
}

fn share(
    clipboard: &Clipboard,
    gates: &Gates,
    count: isize,
    marks: Marks,
    options: ReadOptions,
) -> Outcome {
    let content = match clipboard.snapshot(count, options) {
        Ok(content) => content,
        Err(error) => return Outcome::NotShared(error),
    };
    // An app can add a mark a moment after the content.
    if content.marks() != marks {
        let change = clipboard.current();
        return if change.count == count && change.origin == Origin::Local {
            Outcome::MarksChanged(change)
        } else {
            Outcome::NotShared(Error::Changed)
        };
    }
    if !facts::can_replace(&content) {
        return Outcome::Promised;
    }
    match clipboard.share(gates, count, &content, options) {
        Ok(report) => Outcome::Shared(report),
        Err(error) => Outcome::NotShared(error),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;
    use pastegate_macos::{Direction, Item};

    use super::*;

    /// A private clipboard, and gates in settings that nothing reads.
    struct Setup {
        ours: Clipboard,
        other_app: Clipboard,
        gates: Gates,
        name: String,
        _turn: File,
    }

    impl Setup {
        fn new(test: &str) -> Self {
            let turn = File::create(std::env::temp_dir().join("pastegate-app-test.lock")).unwrap();
            turn.lock().unwrap();
            let name = format!(
                "io.github.geiserx.pastegate.test.app.{}.{test}",
                std::process::id()
            );
            let gates = Gates::with_domains(
                "io.github.geiserx.pastegate.test.app-gates",
                "io.github.geiserx.pastegate.test.app-journal",
            );
            gates.set(Direction::Outgoing, Gate::Closed).unwrap();
            Self {
                ours: Clipboard::named(&name),
                other_app: Clipboard::named(&name),
                gates,
                name,
                _turn: turn,
            }
        }

        fn copy(&self, types: &[(&str, &str)]) -> Change {
            let item = types
                .iter()
                .fold(Item::new(), |item, (name, data)| item.with(name, *data));
            self.other_app.write(&Snapshot::new(vec![item])).unwrap();
            self.ours.current()
        }

        fn text(&self) -> Option<String> {
            let now = self
                .ours
                .snapshot(self.ours.count(), ReadOptions::default());
            now.unwrap().text().map(str::to_owned)
        }

        fn run(&self, job: Job) -> Outcome {
            perform(job, &self.ours, &self.gates)
        }
    }

    impl Drop for Setup {
        fn drop(&mut self) {
            self.gates.reset(Direction::Outgoing).unwrap();
            let pasteboard = NSPasteboard::pasteboardWithName(&NSString::from_str(&self.name));
            // SAFETY: the method takes nothing and returns nothing.
            let () = unsafe { objc2::msg_send![&*pasteboard, releaseGlobally] };
        }
    }

    const TEXT: &str = "public.utf8-plain-text";
    const REMOTE: &str = "com.apple.is-remote-clipboard";

    #[test]
    fn a_share_ends_with_a_closed_gate_and_the_same_content() {
        let setup = Setup::new("share");
        let copy = setup.copy(&[(TEXT, "one")]);
        let done = setup.run(Job::Share {
            count: copy.count,
            marks: copy.marks,
        });
        let Outcome::Shared(report) = done else {
            panic!("{done:?}");
        };
        assert!(report.written.is_ok());
        assert_eq!(report.exposed, None);
        assert_eq!(setup.gates.gate(Direction::Outgoing), Gate::Closed);
        assert_eq!(setup.text().as_deref(), Some("one"));
    }

    #[test]
    fn a_mark_that_comes_late_stops_the_share() {
        let setup = Setup::new("marks");
        let copy = setup.copy(&[(TEXT, "secret"), ("org.nspasteboard.ConcealedType", "")]);
        let done = setup.run(Job::Share {
            count: copy.count,
            marks: Marks::default(),
        });
        assert!(matches!(done, Outcome::MarksChanged(change) if change.marks.concealed));
        assert_eq!(setup.ours.count(), copy.count, "nothing was written");
    }

    #[test]
    fn a_newer_copy_and_a_file_promise_are_not_shared() {
        let setup = Setup::new("newer");
        let old = setup.copy(&[(TEXT, "one")]);
        setup.copy(&[(TEXT, "two")]);
        let marks = Marks::default();
        let count = old.count;
        let done = setup.run(Job::Share { count, marks });
        assert!(matches!(done, Outcome::NotShared(Error::Changed)));

        let promise = setup.copy(&[("com.apple.pasteboard.promised-file-url", "x")]);
        let count = promise.count;
        let done = setup.run(Job::Share { count, marks });
        assert!(matches!(done, Outcome::Promised), "{done:?}");
        assert_eq!(setup.ours.count(), count, "nothing was written");
    }

    #[test]
    fn a_remote_item_leaves_the_clipboard_and_comes_back_when_delivered() {
        let setup = Setup::new("off");
        let earlier = Snapshot::new(vec![Item::new().with(TEXT, "earlier")]);
        let arrival = setup.copy(&[(TEXT, "incoming"), (REMOTE, "")]);
        let count = arrival.count;
        let done = setup.run(Job::TakeOff {
            arrival,
            earlier: Some(earlier),
            keep: true,
        });
        let Outcome::TakenOff {
            item: Some(Ok(item)),
            put_back: Ok(PutBack::Earlier(_)),
            ..
        } = done
        else {
            panic!("{done:?}");
        };
        assert_eq!(setup.text().as_deref(), Some("earlier"));
        let over = setup.ours.count();
        let deliver = Job::Deliver { count, over, item };
        setup.run(deliver.clone());
        assert_eq!(setup.text().as_deref(), Some("incoming"));

        // A copy that came after the approval stays.
        setup.copy(&[(TEXT, "newer")]);
        let done = setup.run(deliver);
        assert!(
            matches!(
                done,
                Outcome::Delivered {
                    written: Err(Error::Changed),
                    ..
                }
            ),
            "{done:?}"
        );
        assert_eq!(setup.text().as_deref(), Some("newer"));

        let arrival = setup.copy(&[(TEXT, "never"), (REMOTE, "")]);
        let done = setup.run(Job::TakeOff {
            arrival,
            earlier: None,
            keep: false,
        });
        assert!(matches!(done, Outcome::TakenOff { item: None, .. }));
        assert_eq!(setup.text(), None);
    }
}
