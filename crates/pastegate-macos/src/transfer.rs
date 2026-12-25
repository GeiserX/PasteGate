use std::thread;
use std::time::Duration;

use crate::{
    Change, Clipboard, Direction, Error, Gate, Gates, Origin, ReadOptions, Result, Sharing,
    Snapshot, Written,
};

/// How long the outgoing gate stays open to share one item.
pub const SHARE_TIME: Duration = Duration::from_millis(300);

/// What [`Clipboard::share`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareReport {
    /// The shared content on the clipboard, or why it was not shared.
    /// [`Error::Changed`] means a new copy came first.
    pub written: Result<Written>,
    /// A copy that somebody made while the gate was open.
    pub exposed: Option<Exposed>,
}

/// A copy that could cross without approval, because it was made while the
/// outgoing gate was open for another item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exposed {
    /// The copy. [`Clipboard::withdraw`] has written it again, so a [`Watcher`]
    /// may report only our own write. Decide about the copy from this value.
    ///
    /// [`Watcher`]: crate::Watcher
    pub change: Change,
    /// Whether it was taken back.
    pub withdrawn: Result<Withdrawal>,
}

/// How a shared item was taken back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Withdrawal {
    /// The same content was written again behind the closed gate.
    Rewritten {
        /// The new write.
        written: Written,
        /// What the clipboard lost by that, for example a file promise.
        losses: Vec<crate::Loss>,
    },
    /// A newer copy behind the closed gate already took its place.
    Replaced,
}

/// What [`Clipboard::hold`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// The incoming content, or why it could not be read. If it could not, it
    /// is gone, and the other device has to copy it again.
    pub item: Result<Snapshot>,
    /// What is on the clipboard now. [`Error::WriteStillRunning`] means that
    /// macOS still downloads the item. It can be pasted until that ends, at most
    /// 30 seconds, and then the earlier clipboard comes back without a new call.
    /// After any other error the item stays on the clipboard until the next
    /// write, also after [`Error::WriteNotStarted`].
    pub put_back: Result<PutBack>,
}

/// What took the place of a held item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutBack {
    /// The earlier clipboard, or nothing if there was none.
    Earlier(Written),
    /// A newer copy, which was left alone.
    NewerCopy,
}

impl Clipboard {
    /// Shares one item with the other devices and closes the outgoing gate
    /// again, whatever happens. This takes [`SHARE_TIME`], and before that up to
    /// [`QUIET_TIME`].
    ///
    /// `expected` is the change count of the copy that `snapshot` was read from.
    ///
    /// What this guarantees about every other copy:
    ///
    /// - The gate opens only when the copy `expected` has been on the clipboard
    ///   for [`QUIET_TIME`], so the daemon no longer looks at it or at an earlier
    ///   one. If another copy is there or comes during the wait, the gate stays
    ///   closed and the report says [`Error::Changed`]. Nothing was exposed.
    /// - A copy made while the gate is open can cross. It is written again
    ///   behind the closed gate, which takes it back, and it is reported in
    ///   [`ShareReport::exposed`]. A device that read it in between keeps it.
    /// - One gap stays: a copy made in the few microseconds between the last
    ///   check and our write is lost, and it is not reported.
    ///
    /// macOS changes its offer at most once a second. A share that follows
    /// another change sooner than that can be lost without an error.
    ///
    /// Only the end of the process, such as SIGKILL, can leave the gate open.
    /// So close it at every start.
    ///
    /// [`QUIET_TIME`]: crate::QUIET_TIME
    pub fn share(
        &self,
        gates: &Gates,
        expected: isize,
        snapshot: &Snapshot,
        options: ReadOptions,
    ) -> Result<ShareReport> {
        self.share_while(gates, expected, snapshot, options, |written| {
            if written.is_ok() {
                thread::sleep(SHARE_TIME);
            }
        })
    }

    fn share_while(
        &self,
        gates: &Gates,
        start: isize,
        snapshot: &Snapshot,
        options: ReadOptions,
        wait: impl FnOnce(&Result<Written>),
    ) -> Result<ShareReport> {
        if gates.sharing() == Sharing::Disabled {
            return Err(Error::SharingDisabled);
        }
        if let Err(error) = self.wait_until_quiet(start) {
            return Ok(ShareReport {
                written: Err(error),
                exposed: None,
            });
        }
        let open = OpenGate::open(gates)?;
        // Only over the clipboard from before the gate opened. A newer copy is
        // the user's, and it is exposed.
        let written = self.write_over(Some(start), snapshot);
        wait(&written);
        let ours = written.as_ref().map_or(start, |written| written.count);
        // Looked at before the gate closes, and again after it, because a copy
        // made between the two was exposed as well.
        let before = self.count();
        open.close()?;
        let replaced = before != ours || self.count() != ours;

        // After a refused write the clipboard can be ours and empty.
        let change = replaced.then(|| self.current());
        let exposed = change
            // What arrived from another device is not ours to take back. What
            // PasteGate wrote itself is this share or an approved delivery,
            // which landed late. It goes only over the count that it expects, so
            // a copy of the user is never under it.
            .filter(|change| change.origin == Origin::Local && !change.types.is_empty())
            .map(|change| Exposed {
                withdrawn: self.withdraw_copy(gates, change.count, options),
                change,
            });
        Ok(ShareReport { written, exposed })
    }

    /// Takes back the item on the clipboard, so the other devices can no longer
    /// paste it. The outgoing gate must be closed. A device that pasted it
    /// already keeps it.
    pub fn withdraw(&self, gates: &Gates, options: ReadOptions) -> Result<Withdrawal> {
        self.withdraw_copy(gates, self.count(), options)
    }

    fn withdraw_copy(
        &self,
        gates: &Gates,
        count: isize,
        options: ReadOptions,
    ) -> Result<Withdrawal> {
        if gates.gate(Direction::Outgoing) == Gate::Open {
            return Err(Error::OutgoingGateOpen);
        }
        let rewritten = self.snapshot(count, options).and_then(|snapshot| {
            let written = self.write_over(Some(count), &snapshot)?;
            Ok(Withdrawal::Rewritten {
                written,
                losses: snapshot.losses().to_vec(),
            })
        });
        match rewritten {
            Err(Error::Changed) => Ok(Withdrawal::Replaced),
            other => other,
        }
    }

    /// Takes an incoming item off the clipboard and keeps it in memory. The
    /// item can be pasted until its download ends. macOS cannot stop a download,
    /// so a timeout ends this call but not always the download, see
    /// [`Held::put_back`].
    ///
    /// `earlier` is the clipboard from before the arrival, which the caller has
    /// to keep. Without it the clipboard ends up empty. The item leaves the
    /// clipboard even when it cannot be read. While the outgoing gate is open,
    /// macOS offers what is put back to the other devices again.
    ///
    /// An error means the clipboard was not touched.
    pub fn hold(
        &self,
        arrival: &Change,
        earlier: Option<&Snapshot>,
        options: ReadOptions,
    ) -> Result<Held> {
        if arrival.origin != Origin::Remote {
            return Err(Error::NotRemote);
        }
        if self.count() != arrival.count {
            return Err(Error::Changed);
        }
        let item = self.snapshot(arrival.count, options);
        let put_back = self.discard(arrival, earlier);
        Ok(Held { item, put_back })
    }

    /// Takes an incoming item off the clipboard without reading it, for an item
    /// that must not cross. `earlier` is as for [`Clipboard::hold`].
    ///
    /// The gap of [`Clipboard::share`] is here as well. A copy made in the few
    /// microseconds between the last check and our write is lost, and it is not
    /// reported. One made in the middle of our write stays, and then `earlier`
    /// is not put back. [`Change::after_clear`] of that copy tells it.
    pub fn discard(&self, arrival: &Change, earlier: Option<&Snapshot>) -> Result<PutBack> {
        if arrival.origin != Origin::Remote {
            return Err(Error::NotRemote);
        }
        let nothing = Snapshot::new(Vec::new());
        match self.write_over(Some(arrival.count), earlier.unwrap_or(&nothing)) {
            Ok(written) => Ok(PutBack::Earlier(written)),
            Err(Error::Changed) => Ok(PutBack::NewerCopy),
            Err(error) => Err(error),
        }
    }

    /// Puts a held item on the clipboard. It replaces only the copy `expected`,
    /// so a newer one stays, and the answer is [`Error::Changed`]. While the
    /// outgoing gate is open, macOS may offer it to the other devices.
    pub fn deliver(&self, expected: isize, item: &Snapshot) -> Result<Written> {
        self.write_over(Some(expected), item)
    }
}

/// The outgoing gate, open. It closes on drop, so also after an error or a
/// panic.
struct OpenGate<'a> {
    gates: &'a Gates,
    closed: bool,
}

impl<'a> OpenGate<'a> {
    fn open(gates: &'a Gates) -> Result<Self> {
        // Made first, so a gate that opened but was not confirmed closes too.
        let open = Self {
            gates,
            closed: false,
        };
        gates.set(Direction::Outgoing, Gate::Open)?;
        Ok(open)
    }

    fn close(mut self) -> Result<()> {
        gates_closed(self.gates)?;
        self.closed = true;
        Ok(())
    }
}

impl Drop for OpenGate<'_> {
    fn drop(&mut self) {
        if !self.closed {
            // Nobody is left to take the error.
            let _ = gates_closed(self.gates);
        }
    }
}

fn gates_closed(gates: &Gates) -> Result<()> {
    gates.set(Direction::Outgoing, Gate::Closed)
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::process::{Command, Stdio};
    use std::time::Instant;

    use super::*;
    use crate::testing::{TestClipboard, TestGates, text};
    use crate::{Access, Item, Loss};

    const OPTIONS: ReadOptions = ReadOptions {
        timeout: Duration::from_secs(5),
        allow_prompt: false,
    };

    fn content(clipboard: &Clipboard) -> Option<String> {
        let now = clipboard.snapshot(clipboard.count(), OPTIONS).unwrap();
        now.text().map(str::to_owned)
    }

    fn remote(name: &str) -> Snapshot {
        Snapshot::new(vec![
            Item::new()
                .with("public.utf8-plain-text", name)
                .with("com.apple.is-remote-clipboard", ""),
        ])
    }

    #[test]
    fn share_opens_the_gate_only_for_the_item() {
        let (gates, clipboard) = (TestGates::new(), TestClipboard::new());
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        let mut during = None;
        let report = clipboard
            .share_while(&gates, clipboard.count(), &text("one"), OPTIONS, |_| {
                during = Some(gates.gate(Direction::Outgoing));
            })
            .unwrap();
        assert_eq!(during, Some(Gate::Open));
        assert_eq!(gates.gate(Direction::Outgoing), Gate::Closed);
        assert_eq!(report.exposed, None);
        assert_eq!(content(&clipboard).as_deref(), Some("one"));
    }

    #[test]
    fn discard_never_reads_the_item() {
        let mut clipboard = TestClipboard::new();
        clipboard.other_app().write(&remote("incoming")).unwrap();
        let arrival = clipboard.current();
        clipboard.set_access(Access::Denied);
        let put_back = clipboard.discard(&arrival, Some(&text("earlier")));
        clipboard.set_access(Access::Allowed);
        assert!(matches!(put_back, Ok(PutBack::Earlier(_))));
        assert_eq!(content(&clipboard).as_deref(), Some("earlier"));
    }

    /// Another process copies "newer" as soon as the clipboard changes.
    fn copy_after_the_next_change(clipboard: &Clipboard) -> std::process::Child {
        let script = format!(
            r#"ObjC.import("AppKit");
            const board = $.NSPasteboard.pasteboardWithName("{}");
            const before = board.changeCount;
            const ready = $("ready\n").dataUsingEncoding($.NSUTF8StringEncoding);
            $.NSFileHandle.fileHandleWithStandardOutput.writeData(ready);
            for (let i = 0; i < 5000 && board.changeCount == before; i++) delay(0.002);
            board.clearContents;
            board.setStringForType("newer", "public.utf8-plain-text");"#,
            clipboard.pasteboard().name(),
        );
        let mut child = Command::new("osascript")
            .args(["-l", "JavaScript", "-e", &script])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        let output = child.stdout.as_mut().unwrap();
        BufReader::new(output).read_line(&mut ready).unwrap();
        assert_eq!(ready, "ready\n");
        child
    }

    #[test]
    fn a_copy_of_another_process_inside_our_write_stays_as_it_is() {
        let mut clipboard = TestClipboard::new();
        clipboard.other_app().write(&remote("incoming")).unwrap();
        let arrival = clipboard.current();
        let mut other = copy_after_the_next_change(&clipboard);
        clipboard.pause_inside_writes(Duration::from_secs(1));
        // macOS itself refuses our content, because the clipboard is no longer
        // ours. So nothing old goes over the newer copy or next to it.
        let put_back = clipboard.discard(&arrival, Some(&text("earlier")));
        assert!(other.wait().unwrap().success());
        assert_eq!(put_back, Ok(PutBack::NewerCopy));
        assert_eq!(clipboard.count(), arrival.count + 2);
        let now = clipboard.snapshot(clipboard.count(), OPTIONS).unwrap();
        assert_eq!((now.items().len(), now.text()), (1, Some("newer")));
        let change = clipboard.current();
        assert_eq!(change.origin, Origin::Local);
        assert!(change.after_clear && !change.after_own);
    }

    #[test]
    fn share_opens_the_gate_only_over_a_quiet_clipboard() {
        let (gates, mut clipboard) = (TestGates::new(), TestClipboard::new());
        let quiet = Duration::from_millis(400);
        clipboard.quiet_time(quiet);
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        clipboard.other_app().write(&text("private")).unwrap();
        let copied = Instant::now();
        let mut opened = None;
        let share = |opened: &mut Option<Duration>| {
            let count = clipboard.count();
            clipboard.share_while(&gates, count, &text("one"), OPTIONS, |_| {
                *opened = Some(copied.elapsed());
            })
        };
        let report = share(&mut opened).unwrap();
        assert!(report.written.is_ok());
        assert!(opened.unwrap() >= quiet, "opened after {opened:?}");

        // A copy that was seen long enough ago needs no further wait.
        clipboard.count();
        thread::sleep(quiet);
        let start = Instant::now();
        assert!(share(&mut opened).unwrap().written.is_ok());
        assert!(start.elapsed() < quiet / 2, "waited {:?}", start.elapsed());
    }

    #[test]
    fn a_copy_made_before_the_gate_opens_keeps_it_closed() {
        for quiet in [Duration::ZERO, Duration::from_millis(400)] {
            let (gates, mut clipboard) = (TestGates::new(), TestClipboard::new());
            clipboard.quiet_time(quiet);
            gates.set(Direction::Outgoing, Gate::Closed).unwrap();
            let approved = clipboard.write(&text("one")).unwrap().count;
            let user = clipboard.other_app();
            let report = thread::scope(|scope| {
                // Before the share, or in the middle of its wait.
                let copy = scope.spawn(|| {
                    thread::sleep(quiet / 4);
                    user.write(&text("private")).unwrap();
                });
                if quiet.is_zero() {
                    copy.join().unwrap();
                }
                clipboard.share_while(&gates, approved, &text("one"), OPTIONS, |_| {
                    panic!("the gate opened over a copy that nobody approved")
                })
            });
            let report = report.unwrap();
            assert_eq!(report.written, Err(Error::Changed));
            assert_eq!(report.exposed, None);
            assert_eq!(content(&clipboard).as_deref(), Some("private"));
        }
    }

    #[test]
    fn a_copy_made_before_our_write_is_taken_back() {
        let (gates, mut clipboard) = (TestGates::new(), TestClipboard::new());
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        let user = clipboard.other_app();
        clipboard.delay_writes(Duration::from_millis(500));
        let report = thread::scope(|scope| {
            scope.spawn(|| {
                while gates.gate(Direction::Outgoing) == Gate::Closed {
                    thread::sleep(Duration::from_millis(1));
                }
                user.write(&text("private")).unwrap();
            });
            clipboard.share(&gates, clipboard.count(), &text("one"), OPTIONS)
        });
        let report = report.unwrap();
        assert_eq!(report.written, Err(Error::Changed));
        let exposed = report.exposed.expect("the copy was exposed");
        assert_eq!(exposed.change.origin, Origin::Local);
        assert!(matches!(
            exposed.withdrawn,
            Ok(Withdrawal::Rewritten { .. })
        ));
        assert_eq!(content(&clipboard).as_deref(), Some("private"));
        assert_eq!(gates.gate(Direction::Outgoing), Gate::Closed);
    }

    #[test]
    fn share_closes_the_gate_after_a_panic() {
        let (gates, clipboard) = (TestGates::new(), TestClipboard::new());
        let result = catch_unwind(AssertUnwindSafe(|| {
            clipboard.share_while(&gates, clipboard.count(), &text("one"), OPTIONS, |_| {
                panic!("on purpose")
            })
        }));
        assert!(result.is_err());
        assert_eq!(gates.gate(Direction::Outgoing), Gate::Closed);
    }

    #[test]
    fn share_closes_the_gate_after_an_error() {
        let gates = TestGates::new();
        let result: Result<()> = (|| {
            let _open = OpenGate::open(&gates)?;
            assert_eq!(gates.gate(Direction::Outgoing), Gate::Open);
            Err(Error::WriteRefused)
        })();
        assert_eq!(result, Err(Error::WriteRefused));
        assert_eq!(gates.gate(Direction::Outgoing), Gate::Closed);
    }

    #[test]
    fn share_says_when_universal_clipboard_is_off() {
        let (gates, clipboard) = (TestGates::new(), TestClipboard::new());
        gates.switch_sharing_off();
        let before = clipboard.count();
        assert_eq!(
            clipboard.share(&gates, before, &text("one"), OPTIONS),
            Err(Error::SharingDisabled)
        );
        assert_eq!(clipboard.count(), before);
    }

    #[test]
    fn a_copy_made_during_a_share_is_taken_back() {
        let (gates, clipboard) = (TestGates::new(), TestClipboard::new());
        let user = clipboard.other_app();
        let mut user_count = 0;
        let report = clipboard
            .share_while(&gates, clipboard.count(), &text("one"), OPTIONS, |_| {
                user_count = user.write(&text("private")).unwrap().count;
            })
            .unwrap();
        let exposed = report.exposed.expect("the copy was exposed");
        assert_eq!(exposed.change.origin, Origin::Local);
        assert_eq!(exposed.change.count, user_count);
        let Ok(Withdrawal::Rewritten { written, losses }) = exposed.withdrawn else {
            panic!("not taken back: {:?}", exposed.withdrawn);
        };
        assert!(written.count > user_count);
        assert!(losses.is_empty());
        assert_eq!(content(&clipboard).as_deref(), Some("private"));
        assert_eq!(gates.gate(Direction::Outgoing), Gate::Closed);
    }

    #[test]
    fn a_share_that_lands_after_it_gave_up_is_not_exposed() {
        let (gates, mut clipboard) = (TestGates::new(), TestClipboard::new());
        clipboard.delay_writes(Duration::from_millis(3_200));
        let before = clipboard.count();
        let report = clipboard
            .share_while(&gates, before, &text("one"), OPTIONS, |written| {
                assert_eq!(written, &Err(Error::WriteStillRunning));
                let start = Instant::now();
                while clipboard.is_writing() {
                    assert!(start.elapsed() < Duration::from_secs(5));
                    thread::sleep(Duration::from_millis(5));
                }
            })
            .unwrap();
        // It counts one further than the copy that it replaced. The app relies
        // on that to know a late write.
        assert_eq!(clipboard.count(), before + 1);
        assert_eq!(clipboard.current().origin, Origin::Own);
        assert_eq!(report.exposed, None);
        assert_eq!(content(&clipboard).as_deref(), Some("one"));
        assert_eq!(gates.gate(Direction::Outgoing), Gate::Closed);
    }

    #[test]
    fn a_remote_arrival_during_a_share_is_left_alone() {
        let (gates, clipboard) = (TestGates::new(), TestClipboard::new());
        let phone = clipboard.other_app();
        let report = clipboard
            .share_while(&gates, clipboard.count(), &text("one"), OPTIONS, |_| {
                phone.write(&remote("two")).unwrap();
            })
            .unwrap();
        assert_eq!(report.exposed, None);
        assert_eq!(clipboard.current().origin, Origin::Remote);
    }

    #[test]
    fn withdraw_needs_a_closed_gate_and_keeps_the_content() {
        let (gates, clipboard) = (TestGates::new(), TestClipboard::new());
        let first = clipboard.write(&text("one")).unwrap();
        assert_eq!(
            clipboard.withdraw(&gates, OPTIONS),
            Err(Error::OutgoingGateOpen)
        );
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        let Ok(Withdrawal::Rewritten { written, .. }) = clipboard.withdraw(&gates, OPTIONS) else {
            panic!("not taken back");
        };
        assert!(written.count > first.count);
        assert_eq!(content(&clipboard).as_deref(), Some("one"));
    }

    #[test]
    fn hold_puts_the_earlier_copy_back_and_delivers_later() {
        let clipboard = TestClipboard::new();
        let earlier = text("earlier");
        clipboard.other_app().write(&remote("incoming")).unwrap();
        let arrival = clipboard.current();
        let held = clipboard.hold(&arrival, Some(&earlier), OPTIONS).unwrap();
        assert!(matches!(held.put_back, Ok(PutBack::Earlier(_))));
        assert_eq!(content(&clipboard).as_deref(), Some("earlier"));
        assert_eq!(clipboard.current().origin, Origin::Own);
        let item = held.item.unwrap();
        assert_eq!(item, remote("incoming"));
        clipboard.deliver(clipboard.count(), &item).unwrap();
        assert_eq!(content(&clipboard).as_deref(), Some("incoming"));
    }

    #[test]
    fn a_delivery_never_replaces_a_copy_that_came_while_it_waited() {
        let mut clipboard = TestClipboard::new();
        clipboard.write(&text("earlier")).unwrap();
        clipboard.delay_writes(Duration::from_millis(300));
        let expected = clipboard.count();
        thread::scope(|scope| {
            let delivery = scope.spawn(|| clipboard.deliver(expected, &remote("incoming")));
            thread::sleep(Duration::from_millis(100));
            clipboard.other_app().write(&text("newer")).unwrap();
            assert_eq!(delivery.join().unwrap(), Err(Error::Changed));
        });
        assert_eq!(content(&clipboard).as_deref(), Some("newer"));
    }

    #[test]
    fn hold_without_an_earlier_copy_empties_the_clipboard() {
        let clipboard = TestClipboard::new();
        clipboard.other_app().write(&remote("incoming")).unwrap();
        let held = clipboard.hold(&clipboard.current(), None, OPTIONS).unwrap();
        assert!(held.item.is_ok());
        assert!(clipboard.current().types.is_empty());
    }

    #[test]
    fn hold_refuses_local_and_outdated_items() {
        let clipboard = TestClipboard::new();
        let app = clipboard.other_app();
        app.write(&text("local")).unwrap();
        let local = clipboard.current();
        assert_eq!(clipboard.hold(&local, None, OPTIONS), Err(Error::NotRemote));
        app.write(&remote("one")).unwrap();
        let outdated = clipboard.current();
        app.write(&text("newer")).unwrap();
        assert_eq!(
            clipboard.hold(&outdated, None, OPTIONS),
            Err(Error::Changed)
        );
        assert_eq!(content(&clipboard).as_deref(), Some("newer"));
    }

    #[test]
    fn an_item_that_cannot_be_read_still_leaves_the_clipboard() {
        let mut clipboard = TestClipboard::new();
        clipboard.other_app().write(&remote("incoming")).unwrap();
        let arrival = clipboard.current();
        clipboard.set_access(Access::Denied);
        let held = clipboard.hold(&arrival, Some(&text("earlier")), OPTIONS);
        clipboard.set_access(Access::Allowed);
        assert_eq!(held.unwrap().item, Err(Error::AccessDenied));
        assert_eq!(content(&clipboard).as_deref(), Some("earlier"));
    }

    #[test]
    fn a_slow_item_times_out_and_leaves_the_clipboard() {
        let clipboard = TestClipboard::new();
        clipboard.offer_slowly(&["com.apple.is-remote-clipboard"], Duration::from_secs(2));
        let options = ReadOptions {
            timeout: Duration::from_millis(100),
            ..OPTIONS
        };
        let start = Instant::now();
        let held = clipboard
            .hold(&clipboard.current(), Some(&text("earlier")), options)
            .unwrap();
        // The put-back waits for the read that hangs, but not for long.
        assert!(start.elapsed() < Duration::from_secs(3));
        assert_eq!(held.item, Err(Error::TimedOut(options.timeout)));
        assert_eq!(content(&clipboard).as_deref(), Some("earlier"));
        thread::sleep(Duration::from_millis(2200));
        assert_eq!(content(&clipboard).as_deref(), Some("earlier"), "late data");
    }

    #[test]
    fn a_withdrawal_reports_a_lost_file_promise() {
        let (gates, clipboard) = (TestGates::new(), TestClipboard::new());
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        let name = "com.apple.pasteboard.promised-file-url";
        let copy = Item::new()
            .with("public.utf8-plain-text", "x")
            .with(name, "y");
        clipboard
            .other_app()
            .write(&Snapshot::new(vec![copy]))
            .unwrap();
        let Ok(Withdrawal::Rewritten { losses, .. }) = clipboard.withdraw(&gates, OPTIONS) else {
            panic!("not taken back");
        };
        let name = name.to_owned();
        assert_eq!(losses, [Loss::FilePromise { item: 0, name }]);
    }
}
