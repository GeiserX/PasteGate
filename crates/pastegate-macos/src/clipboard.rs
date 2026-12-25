use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::sel;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardAccessBehavior, NSPasteboardNameGeneral, NSWorkspace,
};
use objc2_foundation::{NSArray, NSString};

use crate::change::{AppId, is_remote, kind_of, marks_of};
use crate::{Change, Error, Origin, Result, Snapshot};

/// Reads and writes that got no answer keep their thread until macOS gives up.
const MAX_WAITING: usize = 4;
const REMEMBERED_WRITES: usize = 64;
/// A write takes milliseconds. But macOS takes none while it downloads a remote
/// item, and a download that hangs ends only after 30 seconds.
const WRITE_TIME: Duration = Duration::from_secs(3);

/// How long the clipboard must stay the same before the outgoing gate opens.
/// Apple's daemon looks at a new copy several times in its first second. If it
/// finds the gate open, it offers the copy, even one made behind a closed gate.
pub const QUIET_TIME: Duration = Duration::from_secs(2);

/// What macOS lets this app do with content another app copied. Types and the
/// change count are always free to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Access {
    /// Reading works without a prompt.
    Allowed,
    /// The user was never asked. Reading may show the first prompt.
    Undecided,
    /// Every read shows a prompt.
    Prompts,
    /// Every read fails.
    Denied,
}

/// How to read content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadOptions {
    /// How long to wait for the content.
    pub timeout: Duration,
    /// Read even in the state [`Access::Prompts`]. The timeout then also covers
    /// the time the user takes to answer.
    pub allow_prompt: bool,
}

impl Default for ReadOptions {
    /// 10 seconds and no prompt.
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            allow_prompt: false,
        }
    }
}

/// A finished write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    /// The change count of the new content.
    pub count: isize,
}

/// A write of this process.
#[derive(Clone, Copy)]
struct OwnWrite {
    count: isize,
    size: u64,
    /// The content got there. Otherwise the write only cleared the clipboard.
    landed: bool,
}

/// A clipboard. Clones share the memory of which changes are their own.
#[derive(Clone)]
pub struct Clipboard {
    name: String,
    /// Taken for every use of the AppKit object except the change count. A read
    /// keeps it for as long as a download takes.
    turn: Arc<Mutex<()>>,
    own: Arc<Mutex<VecDeque<OwnWrite>>>,
    last_access: Arc<Mutex<Access>>,
    /// The last change count and when it was first seen.
    seen: Arc<Mutex<Option<(isize, Instant)>>>,
    waiting_reads: Arc<AtomicUsize>,
    waiting_writes: Arc<AtomicUsize>,
    #[cfg(test)]
    pub(crate) access_for_test: Option<Access>,
    #[cfg(test)]
    pub(crate) write_delay_for_test: Duration,
    #[cfg(test)]
    pub(crate) write_gap_for_test: Duration,
    #[cfg(test)]
    pub(crate) refuse_writes_for_test: bool,
    #[cfg(test)]
    pub(crate) quiet_for_test: Duration,
}

impl fmt::Debug for Clipboard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Clipboard")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Clipboard {
    /// The clipboard that copy and paste use.
    pub fn general() -> Self {
        // SAFETY: a constant that AppKit sets up when it loads.
        Self::named(&unsafe { NSPasteboardNameGeneral }.to_string())
    }

    /// A private clipboard, for tests. Universal Clipboard ignores it.
    pub fn named(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            turn: turn_of(name),
            own: Arc::default(),
            last_access: Arc::new(Mutex::new(Access::Undecided)),
            seen: Arc::default(),
            waiting_reads: Arc::default(),
            waiting_writes: Arc::default(),
            #[cfg(test)]
            access_for_test: None,
            #[cfg(test)]
            write_delay_for_test: Duration::ZERO,
            #[cfg(test)]
            write_gap_for_test: Duration::ZERO,
            #[cfg(test)]
            refuse_writes_for_test: false,
            #[cfg(test)]
            quiet_for_test: Duration::ZERO,
        }
    }

    /// The change count. Every new copy raises it. This never waits.
    pub fn count(&self) -> isize {
        let count = autoreleasepool(|_| self.pasteboard().changeCount());
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        if seen.is_none_or(|(last, _)| last != count) {
            *seen = Some((count, Instant::now()));
        }
        count
    }

    /// Waits until the copy `expected` is at least [`QUIET_TIME`] old. Another
    /// copy ends the wait with [`Error::Changed`]. The age counts from the first
    /// time that this clipboard or a clone of it saw the copy, so with a
    /// [`Watcher`](crate::Watcher) there is often nothing left to wait for.
    pub(crate) fn wait_until_quiet(&self, expected: isize) -> Result<()> {
        #[cfg(not(test))]
        let quiet = QUIET_TIME;
        #[cfg(test)]
        let quiet = self.quiet_for_test;
        loop {
            if self.count() != expected {
                return Err(Error::Changed);
            }
            let seen = *self.seen.lock().unwrap_or_else(PoisonError::into_inner);
            let age = match seen {
                Some((count, since)) if count == expected => since.elapsed(),
                // Another thread saw a newer copy.
                _ => return Err(Error::Changed),
            };
            if age >= quiet {
                return Ok(());
            }
            thread::sleep((quiet - age).min(Duration::from_millis(20)));
        }
    }

    /// What macOS lets this app read. This never waits: while another thread
    /// reads, it is the answer from before, and before the first answer it is
    /// [`Access::Undecided`]. So it is for showing only. A read asks again itself.
    pub fn access(&self) -> Access {
        let mut last = lock(&self.last_access);
        let _turn = match self.turn.try_lock() {
            Ok(turn) => turn,
            Err(TryLockError::Poisoned(turn)) => turn.into_inner(),
            Err(TryLockError::WouldBlock) => return *last,
        };
        *last = self.ask_access();
        *last
    }

    /// Asks macOS. The caller has the turn.
    fn ask_access(&self) -> Access {
        #[cfg(test)]
        if let Some(access) = self.access_for_test {
            return access;
        }
        autoreleasepool(|_| {
            let pasteboard = self.pasteboard();
            // The question exists since macOS 15.4. Before that, all may read.
            if !pasteboard.respondsToSelector(sel!(accessBehavior)) {
                return Access::Allowed;
            }
            match pasteboard.accessBehavior() {
                NSPasteboardAccessBehavior::AlwaysAllow => Access::Allowed,
                NSPasteboardAccessBehavior::Ask => Access::Prompts,
                NSPasteboardAccessBehavior::AlwaysDeny => Access::Denied,
                _ => Access::Undecided,
            }
        })
    }

    /// Whether a write still runs, also one that ended with
    /// [`Error::WriteStillRunning`]. When this is false, no write of this
    /// clipboard or its clones comes later, and [`Clipboard::count`] knows them
    /// all.
    pub fn is_writing(&self) -> bool {
        self.waiting_writes.load(Ordering::Acquire) > 0
    }

    /// Reads the types of what is on the clipboard now and classifies it. This
    /// reads no content. Each remote arrival needs this once, or macOS ignores
    /// the next ones. It waits while another thread reads or writes.
    pub fn current(&self) -> Change {
        autoreleasepool(|_| {
            let turn = lock(&self.turn);
            let pasteboard = self.pasteboard();
            let read_types = || -> Vec<String> {
                pasteboard
                    .types()
                    .map(|types| types.iter().map(|t| t.to_string()).collect())
                    .unwrap_or_default()
            };
            let (count, types, own_write, before) = loop {
                let count = pasteboard.changeCount();
                let mut types = read_types();
                // Asked after the types, because reading them can be slow and a
                // write of ours holds this lock. So the types can come from the
                // middle of that write. It is complete now, so read them again.
                let own_write = self.own().iter().copied().find(|own| own.count == count);
                if own_write.is_some() {
                    types = read_types();
                }
                if pasteboard.changeCount() == count {
                    let before = self
                        .own()
                        .iter()
                        .copied()
                        .find(|own| own.count == count - 1);
                    break (count, types, own_write, before);
                }
            };
            drop(turn);
            let origin = match own_write {
                Some(_) => Origin::Own,
                None if is_remote(&types) => Origin::Remote,
                None => Origin::Local,
            };
            Change {
                count,
                origin,
                kind: kind_of(&types),
                marks: marks_of(&types),
                size: own_write.map(|own| own.size),
                source_app: (origin == Origin::Local).then(app_in_front).flatten(),
                types,
                after_own: before.is_some_and(|own| own.landed),
                after_clear: before.is_some_and(|own| !own.landed),
            }
        })
    }

    /// Reads all items with all their types. `count` says which copy to read,
    /// and any other one gives [`Error::Changed`].
    pub fn snapshot(&self, count: isize, options: ReadOptions) -> Result<Snapshot> {
        let clipboard = self.clone();
        with_timeout(&self.waiting_reads, options.timeout, move || {
            let _turn = lock(&clipboard.turn);
            // Asked with the turn, because an older answer could be wrong, and
            // then the read shows a prompt that the caller did not allow.
            match clipboard.ask_access() {
                Access::Denied => return Err(Error::AccessDenied),
                Access::Prompts if !options.allow_prompt => return Err(Error::WouldPrompt),
                _ => {}
            }
            let pasteboard = clipboard.pasteboard();
            if pasteboard.changeCount() != count {
                return Err(Error::Changed);
            }
            let snapshot = Snapshot::read(&pasteboard);
            // A copy that came during the read leaves holes in the snapshot.
            if pasteboard.changeCount() != count {
                return Err(Error::Changed);
            }
            snapshot
        })
    }

    /// Replaces the clipboard with a snapshot.
    ///
    /// While macOS downloads a remote item, it takes no write. After 3 seconds
    /// this gives [`Error::WriteStillRunning`], and the write ends later.
    /// [`Error::WriteNotStarted`] means that nothing will be written.
    pub fn write(&self, snapshot: &Snapshot) -> Result<Written> {
        self.write_over(None, snapshot)
    }

    /// Like [`Clipboard::write`], but only over the copy `expected`. macOS
    /// cannot check and write in one step, and no app can lock the clipboard. So
    /// every write has a gap. That is a few microseconds, unless macOS makes the
    /// write wait:
    ///
    /// - A copy made between the check and the clearing is lost, and our content
    ///   is there.
    /// - A copy made between the clearing and the content stays, because macOS
    ///   refuses the content of a write that is no longer the last one. The
    ///   answer is [`Error::Changed`], and what was there before is gone, which
    ///   [`Change::after_clear`] tells. One more check before the content would
    ///   only repeat what macOS does.
    pub(crate) fn write_over(
        &self,
        expected: Option<isize>,
        snapshot: &Snapshot,
    ) -> Result<Written> {
        let clipboard = self.clone();
        let snapshot = snapshot.clone();
        with_timeout(&self.waiting_writes, WRITE_TIME, move || {
            clipboard.write_now(expected, &snapshot)
        })
        .map_err(|error| match error {
            Error::TimedOut(_) => Error::WriteStillRunning,
            Error::TooManyReads => Error::WriteNotStarted,
            other => other,
        })
    }

    fn write_now(&self, expected: Option<isize>, snapshot: &Snapshot) -> Result<Written> {
        // Before the lock, because in the tests the other app is in this process.
        // A real one never waits for our lock.
        #[cfg(test)]
        thread::sleep(self.write_delay_for_test);
        // A watcher waits here, so it cannot see the write before it is ours.
        let _turn = lock(&self.turn);
        let mut own = self.own();
        let objects: Vec<_> = snapshot
            .to_pasteboard_items()?
            .into_iter()
            .map(ProtocolObject::from_retained)
            .collect();
        let pasteboard = self.pasteboard();
        if expected.is_some_and(|expected| pasteboard.changeCount() != expected) {
            return Err(Error::Changed);
        }
        let count = pasteboard.clearContents();
        #[cfg(test)]
        thread::sleep(self.write_gap_for_test);
        let write = || pasteboard.writeObjects(&NSArray::from_retained_slice(&objects));
        #[cfg(test)]
        let write = || !self.refuse_writes_for_test && write();
        let written = if objects.is_empty() || write() {
            Ok(Written { count })
        } else if pasteboard.changeCount() != count {
            Err(Error::Changed)
        } else {
            Err(Error::WriteRefused)
        };
        let landed = written.is_ok();
        if own.len() == REMEMBERED_WRITES {
            own.pop_front();
        }
        own.push_back(OwnWrite {
            count,
            size: if landed { snapshot.size() } else { 0 },
            landed,
        });
        written
    }

    fn own(&self) -> MutexGuard<'_, VecDeque<OwnWrite>> {
        lock(&self.own)
    }

    /// AppKit keeps one object per name. It is looked up in every thread, and
    /// never sent to one.
    pub(crate) fn pasteboard(&self) -> Retained<NSPasteboard> {
        NSPasteboard::pasteboardWithName(&NSString::from_str(&self.name))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// AppKit has one object per clipboard in the whole process, and two threads in
/// it at once end the process. So every [`Clipboard`] with this name shares one
/// lock.
fn turn_of(name: &str) -> Arc<Mutex<()>> {
    static TURNS: Mutex<BTreeMap<String, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    Arc::clone(lock(&TURNS).entry(name.to_owned()).or_default())
}

/// Runs `work` on a thread of its own. After the timeout the thread stays
/// behind until macOS answers, and its result is thrown away.
fn with_timeout<T: Send + 'static>(
    places: &Arc<AtomicUsize>,
    timeout: Duration,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let place = Place::take(places)?;
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("pastegate-clipboard".to_owned())
        .spawn(move || {
            let _place = place;
            let result = autoreleasepool(|_| work());
            // The caller may be gone after a timeout.
            let _ = sender.send(result);
        })
        .map_err(|_| Error::TooManyReads)?;
    match receiver.recv_timeout(timeout) {
        Ok(result) => result,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::TimedOut(timeout)),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Error::Unreadable),
    }
}

/// One of the few places for waiting threads, given back on drop.
struct Place(Arc<AtomicUsize>);

impl Place {
    fn take(places: &Arc<AtomicUsize>) -> Result<Self> {
        // Made first, so the count goes down again when there is no room.
        let place = Self(Arc::clone(places));
        if places.fetch_add(1, Ordering::AcqRel) < MAX_WAITING {
            Ok(place)
        } else {
            Err(Error::TooManyReads)
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn app_in_front() -> Option<AppId> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    Some(AppId::new(app.bundleIdentifier()?.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{TestClipboard, text};
    use crate::{Item, Kind, Loss};

    /// AppKit has one object per clipboard and process, and it is not made for
    /// several threads. Without a lock this test ends with a crash.
    #[test]
    fn many_threads_can_use_one_clipboard() {
        let clipboard = TestClipboard::new();
        let writer = clipboard.other_app();
        let end = Instant::now() + Duration::from_secs(2);
        thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    while Instant::now() < end {
                        clipboard.count();
                    }
                });
            }
            for _ in 0..4 {
                scope.spawn(|| {
                    while Instant::now() < end {
                        let change = clipboard.current();
                        clipboard.access();
                        let _ = clipboard.snapshot(change.count, ReadOptions::default());
                    }
                });
            }
            while Instant::now() < end {
                writer.write(&text("one")).unwrap();
            }
        });
    }

    #[test]
    fn origin_kind_size_and_marks() {
        let clipboard = TestClipboard::new();
        clipboard.write(&text("mine")).unwrap();
        let own = clipboard.current();
        assert_eq!((own.origin, own.size), (Origin::Own, Some(4)));
        assert_eq!(own.source_app, None);

        let secret = Item::new()
            .with("public.utf8-plain-text", "s3cret")
            .with("org.nspasteboard.ConcealedType", "");
        let app = clipboard.other_app();
        app.write(&Snapshot::new(vec![secret.clone()])).unwrap();
        let local = clipboard.current();
        assert_eq!((local.origin, local.kind), (Origin::Local, Kind::Text));
        assert_eq!(local.size, None);
        assert!(local.marks.concealed && !local.marks.transient);

        let arrival = secret.with("com.apple.is-remote-clipboard", "");
        app.write(&Snapshot::new(vec![arrival])).unwrap();
        assert_eq!(clipboard.current().origin, Origin::Remote);
    }

    #[test]
    fn every_byte_of_every_type_and_item_comes_back() {
        let clipboard = TestClipboard::new();
        let all_bytes: Vec<u8> = (0..=255).collect();
        let original = Snapshot::new(vec![
            Item::new()
                .with("public.utf8-plain-text", "h\u{e9}llo\0\r\n")
                .with("public.html", "<b>x</b>")
                .with("com.example.binary", all_bytes.clone()),
            Item::new()
                .with("public.png", vec![0x89; 200_000])
                .with("com.example.empty", ""),
        ]);
        clipboard.other_app().write(&original).unwrap();
        let read = clipboard.snapshot(clipboard.count(), ReadOptions::default());
        let read = read.unwrap();
        assert_eq!(read, original);
        assert_eq!(read.size(), original.size());
        clipboard.write(&text("between")).unwrap();
        clipboard.write(&read).unwrap();
        let again = clipboard.snapshot(clipboard.count(), ReadOptions::default());
        assert_eq!(again.unwrap(), original);
        assert_eq!(
            read.items()[0].data("com.example.binary"),
            Some(&*all_bytes)
        );
    }

    #[test]
    fn a_file_promise_is_reported_and_not_read() {
        let clipboard = TestClipboard::new();
        let promise = "com.apple.pasteboard.promised-file-content-type";
        let item = Item::new()
            .with(promise, "public.png")
            .with("com.example.kept", "kept");
        clipboard
            .other_app()
            .write(&Snapshot::new(vec![item]))
            .unwrap();
        let read = clipboard.snapshot(clipboard.count(), ReadOptions::default());
        let read = read.unwrap();
        let name = promise.to_owned();
        assert_eq!(read.losses(), [Loss::FilePromise { item: 0, name }]);
        assert_eq!(read.items()[0].types().count(), 1);
        assert_eq!(read.kind(), Kind::File);
    }

    #[test]
    fn an_outdated_count_is_refused() {
        let clipboard = TestClipboard::new();
        let old = clipboard.write(&text("old")).unwrap().count;
        let new = clipboard.other_app().write(&text("new")).unwrap().count;
        let options = ReadOptions::default();
        assert_eq!(clipboard.snapshot(old, options), Err(Error::Changed));
        assert_eq!(
            clipboard.write_over(Some(old), &text("x")),
            Err(Error::Changed)
        );
        assert_eq!(clipboard.count(), new);
    }

    #[test]
    fn access_decides_before_anything_is_read() {
        let mut clipboard = TestClipboard::new();
        let count = clipboard.write(&text("x")).unwrap().count;
        let quiet = ReadOptions::default();
        let may_ask = ReadOptions {
            allow_prompt: true,
            ..quiet
        };
        clipboard.set_access(Access::Denied);
        assert_eq!(clipboard.snapshot(count, may_ask), Err(Error::AccessDenied));
        clipboard.set_access(Access::Prompts);
        assert_eq!(clipboard.snapshot(count, quiet), Err(Error::WouldPrompt));
        assert!(clipboard.snapshot(count, may_ask).is_ok());
    }

    #[test]
    fn a_read_that_had_to_wait_still_asks_for_access_first() {
        let mut clipboard = TestClipboard::new();
        clipboard.offer_slowly(&[], Duration::from_secs(1));
        let count = clipboard.count();
        let reader = clipboard.other_app();
        clipboard.set_access(Access::Prompts);
        thread::scope(|scope| {
            scope.spawn(|| reader.snapshot(count, ReadOptions::default()).unwrap());
            thread::sleep(Duration::from_millis(200));
            assert_eq!(clipboard.access(), Access::Undecided, "it never waits");
            let read = clipboard.snapshot(count, ReadOptions::default());
            assert_eq!(read, Err(Error::WouldPrompt));
        });
    }

    #[test]
    fn a_slow_read_times_out_and_holds_up_only_the_clipboard() {
        let clipboard = TestClipboard::new();
        clipboard.offer_slowly(&[], Duration::from_secs(2));
        let timeout = Duration::from_millis(50);
        let options = ReadOptions {
            timeout,
            ..ReadOptions::default()
        };
        let start = Instant::now();
        for _ in 0..MAX_WAITING {
            let result = clipboard.snapshot(clipboard.count(), options);
            assert_eq!(result, Err(Error::TimedOut(timeout)));
        }
        let one_more = clipboard.snapshot(clipboard.count(), options);
        assert_eq!(one_more, Err(Error::TooManyReads));
        clipboard.access();
        // Neither the count nor the question about access waits for the read.
        assert!(start.elapsed() < Duration::from_secs(1));
        // A write does, as it does for a download.
        clipboard.write(&text("next")).unwrap();
        assert!(start.elapsed() >= Duration::from_millis(1900));
        assert_eq!(clipboard.current().origin, Origin::Own);
    }

    #[test]
    fn a_change_says_whether_it_came_right_after_our_write() {
        let mut clipboard = TestClipboard::new();
        let app = clipboard.other_app();
        clipboard.write(&text("own")).unwrap();
        app.write(&text("one")).unwrap();
        assert!(clipboard.current().after_own);
        app.write(&text("two")).unwrap();
        assert!(!clipboard.current().after_own);

        clipboard.refuse_writes(true);
        assert_eq!(clipboard.write(&text("own")), Err(Error::WriteRefused));
        let refused = clipboard.current();
        assert_eq!((refused.origin, refused.types), (Origin::Own, vec![]));
        app.write(&text("three")).unwrap();
        let change = clipboard.current();
        assert!(!change.after_own, "nothing of ours was there");
        assert!(change.after_clear);
        clipboard.other_app().write(&text("later")).unwrap();
        assert!(!clipboard.current().after_clear);
    }

    #[test]
    fn a_write_without_bytes_is_still_our_write() {
        let clipboard = TestClipboard::new();
        for content in [text(""), Snapshot::new(Vec::new())] {
            clipboard.write(&content).unwrap();
            clipboard.other_app().write(&text("next")).unwrap();
            let change = clipboard.current();
            assert!(change.after_own && !change.after_clear);
        }
    }

    #[test]
    fn a_write_that_another_app_ends_halfway_is_not_our_write() {
        let mut clipboard = TestClipboard::new();
        clipboard.pause_inside_writes(Duration::from_millis(300));
        // macOS refuses the content of a write that is no longer the last one.
        clipboard.refuse_writes(true);
        let before = clipboard.count();
        let written = thread::scope(|scope| {
            scope.spawn(|| {
                while clipboard.count() == before {
                    thread::sleep(Duration::from_millis(1));
                }
                // Another app does not wait for our lock.
                clipboard.offer_slowly(&[], Duration::ZERO);
            });
            clipboard.write(&text("own"))
        });
        assert_eq!(written, Err(Error::Changed));
        let change = clipboard.current();
        assert_eq!((change.count, change.origin), (before + 2, Origin::Local));
        assert!(!change.after_own, "our content was never there");
        assert!(change.after_clear);
    }

    #[test]
    fn a_write_that_macos_delays_gives_up_and_still_ends() {
        let mut clipboard = TestClipboard::new();
        let app = clipboard.other_app();
        let before = app.count();
        clipboard.delay_writes(WRITE_TIME + Duration::from_millis(500));
        let start = Instant::now();
        let result = clipboard.write(&text("late"));
        assert_eq!(result, Err(Error::WriteStillRunning));
        assert!(start.elapsed() < WRITE_TIME + Duration::from_millis(400));
        assert_eq!(app.count(), before, "not written yet");
        assert!(clipboard.is_writing());
        while app.count() == before {
            assert!(start.elapsed() < WRITE_TIME * 3, "never written");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(clipboard.current().origin, Origin::Own);
        while clipboard.is_writing() {
            assert!(start.elapsed() < WRITE_TIME * 3, "never ended");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_count_never_waits_for_a_write_that_hangs() {
        let mut clipboard = TestClipboard::new();
        clipboard.pause_inside_writes(Duration::from_secs(1));
        let before = clipboard.count();
        thread::scope(|scope| {
            scope.spawn(|| clipboard.write(&text("slow")).unwrap());
            while clipboard.count() == before {
                thread::sleep(Duration::from_millis(5));
            }
            let start = Instant::now();
            clipboard.count();
            assert!(start.elapsed() < Duration::from_millis(500));
            assert!(clipboard.is_writing(), "it still has the lock");
        });
    }

    #[test]
    fn a_write_without_a_free_place_never_starts() {
        let mut clipboard = TestClipboard::new();
        clipboard.delay_writes(Duration::from_millis(300));
        thread::scope(|scope| {
            for _ in 0..MAX_WAITING {
                scope.spawn(|| clipboard.write(&text("waiting")).unwrap());
            }
            thread::sleep(Duration::from_millis(100));
            let refused = clipboard.write(&text("refused"));
            assert_eq!(refused, Err(Error::WriteNotStarted));
        });
        let last = clipboard.snapshot(clipboard.count(), ReadOptions::default());
        assert_eq!(last.unwrap(), text("waiting"));
    }

    #[test]
    fn a_change_seen_in_the_middle_of_our_write_has_the_types_of_the_end() {
        let mut clipboard = TestClipboard::new();
        clipboard.pause_inside_writes(Duration::from_millis(300));
        let before = clipboard.count();
        thread::scope(|scope| {
            scope.spawn(|| clipboard.write(&text("mine")).unwrap());
            while clipboard.count() == before {
                thread::sleep(Duration::from_millis(1));
            }
            let change = clipboard.current();
            assert_eq!((change.origin, change.size), (Origin::Own, Some(4)));
            assert_eq!(change.kind, Kind::Text);
            assert_eq!(change.types[0], "public.utf8-plain-text");
        });
    }

    #[test]
    fn debug_output_hides_content_and_app() {
        let clipboard = TestClipboard::new();
        let written = clipboard.write(&text("s3cret")).unwrap();
        let read = clipboard
            .snapshot(written.count, ReadOptions::default())
            .unwrap();
        let mut change = clipboard.current();
        change.source_app = Some(AppId::new("com.example.secretapp".to_owned()));
        let shown = format!(
            "{:?} {written:?} {read:?} {:?} {change:?}",
            *clipboard,
            read.items()
        );
        assert!(shown.contains("public.utf8-plain-text"));
        // The bytes as a list, too.
        for hidden in ["s3cret", "115, 51", "secretapp"] {
            assert!(!shown.contains(hidden), "{shown}");
        }
    }
}
