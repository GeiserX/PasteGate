use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::{Change, Clipboard};

/// Reports every change of a clipboard from a thread of its own.
///
/// macOS sends no message when the clipboard changes, so the thread compares
/// the change count at each interval. Two copies inside one interval give one
/// report, for the last of them.
#[derive(Debug)]
pub struct Watcher {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Starts to watch. The first report is about what is on the clipboard now.
    ///
    /// `report` runs on the watcher's thread. While it runs, no other change is
    /// seen, so hand slow work to another thread.
    pub fn start(
        clipboard: Clipboard,
        interval: Duration,
        mut report: impl FnMut(Change) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (stop, stopped): (_, Receiver<()>) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("pastegate-watch".to_owned())
            .spawn(move || {
                let mut seen = None;
                loop {
                    if seen != Some(clipboard.count()) {
                        let change = clipboard.current();
                        // Our own write can take the place of a change between
                        // the two calls, so compare what was really read.
                        if seen.replace(change.count) != Some(change.count) {
                            report(change);
                        }
                    }
                    match stopped.recv_timeout(interval) {
                        Err(RecvTimeoutError::Timeout) => {}
                        _ => break,
                    }
                }
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Watcher {
    /// Stops the thread and waits for a report that still runs.
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take()
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Origin;
    use crate::testing::{TestClipboard, text};

    #[test]
    fn each_change_is_reported_once_and_own_writes_are_known() {
        let clipboard = TestClipboard::new();
        clipboard.write(&text("start")).unwrap();
        let (sender, changes) = mpsc::channel();
        let every = Duration::from_millis(5);
        let watcher = Watcher::start((*clipboard).clone(), every, move |change| {
            let _ = sender.send(change);
        })
        .unwrap();
        let next = || changes.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(next().origin, Origin::Own);
        // Many rounds, because an own write seen halfway would look local.
        for _ in 0..50 {
            let own = clipboard.write(&text("own")).unwrap();
            let seen = next();
            assert_eq!((seen.count, seen.origin), (own.count, Origin::Own));
            let local = clipboard.other_app().write(&text("local")).unwrap();
            let mut seen = next();
            // Seen between the clearing and the writing of the other app.
            if seen.count < local.count {
                seen = next();
            }
            assert_eq!((seen.count, seen.origin), (local.count, Origin::Local));
        }
        drop(watcher);
        clipboard.write(&text("after")).unwrap();
        assert!(changes.recv_timeout(Duration::from_millis(50)).is_err());
    }
}
