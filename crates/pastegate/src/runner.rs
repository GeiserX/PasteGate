//! The threads around the controller, and the real Mac.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;
use std::{io, mem, process, ptr, thread};

use pastegate_core::Direction;
use pastegate_macos::{
    self as macos, Access, Clipboard, Error, Gate, GateStatus, Gates, ResetOutcome, Watcher,
};

use crate::clock;
use crate::controller::{Controller, Mac, Message, QUIET, Screen};
use crate::facts::gate_of;
use crate::jobs::{Job, perform};
use crate::paths::Paths;

/// An incoming copy that must wait can be pasted until it is seen, so this is
/// short. One look costs a few microseconds.
const LOOK_EVERY: Duration = Duration::from_millis(100);

struct RealMac {
    clipboard: Clipboard,
    gates: Gates,
    jobs: Sender<Job>,
}

impl Mac for RealMac {
    fn count(&self) -> isize {
        self.clipboard.count()
    }
    fn is_writing(&self) -> bool {
        self.clipboard.is_writing()
    }
    fn access(&self) -> Access {
        self.clipboard.access()
    }
    fn gates(&self) -> GateStatus {
        self.gates.status()
    }
    fn set_gate(&self, direction: Direction, gate: Gate) -> Result<(), Error> {
        self.gates.set(gate_of(direction), gate)
    }
    fn reset_gate(&self, direction: Direction) -> Result<(), Error> {
        self.gates.reset(gate_of(direction)).map(drop)
    }
    fn start(&self, job: Job) {
        // The thread ends only with the process.
        let _ = self.jobs.send(job);
    }
}

/// Starts everything except the user interface. Messages go to the sender.
pub fn start(
    paths: Paths,
    first_run: bool,
    screen: impl Screen + Send + 'static,
) -> io::Result<Sender<Message>> {
    let (messages, inbox) = channel();
    let (jobs, job_list) = channel::<Job>();
    let clipboard = Clipboard::general();
    let gates = Gates::new();

    let done = messages.clone();
    let mac = RealMac {
        clipboard: clipboard.clone(),
        gates: gates.clone(),
        jobs,
    };
    or_end("pastegate-clipboard-jobs", {
        let clipboard = clipboard.clone();
        move || {
            for job in job_list {
                let _ = done.send(Message::Done(perform(job, &clipboard, &gates)));
            }
        }
    })?;

    let seen = messages.clone();
    or_end("pastegate-control", move || {
        let controller =
            Controller::start(mac, screen, paths, first_run, clock::now(), clock::boot());
        // Only now, so that the gate is closed before anything else happens.
        let watcher = Watcher::start(clipboard, LOOK_EVERY, move |change| {
            let _ = seen.send(Message::Changed(change));
        });
        let _watcher = watcher.expect("macOS starts a thread");
        control(controller, &inbox);
    })?;
    Ok(messages)
}

fn control(mut controller: Controller<impl Mac, impl Screen>, inbox: &Receiver<Message>) {
    loop {
        // This wait stops while the Mac sleeps. It is short, and the app sends
        // a message after each sleep.
        let wait = clock::until(clock::now().mono, controller.next_call());
        let message = match inbox.recv_timeout(wait) {
            Ok(message) => Some(message),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        controller.handle(clock::now(), message);
    }
}

/// Runs a thread that the app cannot do without. After a panic there is nobody
/// left who decides, so both gates close and the app ends.
fn or_end(name: &str, work: impl FnOnce() + Send + 'static) -> io::Result<()> {
    thread::Builder::new().name(name.to_owned()).spawn(|| {
        if catch_unwind(AssertUnwindSafe(work)).is_err() {
            let gates = Gates::new();
            for direction in macos::Direction::ALL {
                let _ = gates.set(direction, Gate::Closed);
            }
            process::exit(70);
        }
    })?;
    Ok(())
}

/// Makes `kill` and Ctrl-C quit in the same careful way as the menu. Call it
/// before any other thread starts, because each thread inherits what is blocked.
pub fn block_signals() -> libc::sigset_t {
    // SAFETY: a signal set is plain data, `sigemptyset` fills it before use, and
    // all pointers are valid for the calls.
    unsafe {
        let mut signals = mem::zeroed();
        libc::sigemptyset(&mut signals);
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut signals, signal);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, ptr::null_mut());
        signals
    }
}

/// Sends [`Message::Quit`] when a blocked signal comes.
pub fn quit_on_signal(signals: libc::sigset_t, messages: Sender<Message>) -> io::Result<()> {
    thread::Builder::new()
        .name("pastegate-signals".to_owned())
        .spawn(move || {
            let mut signal = 0;
            // SAFETY: both pointers are valid for the call.
            while unsafe { libc::sigwait(&signals, &mut signal) } == 0 {
                let _ = messages.send(Message::Quit);
            }
        })?;
    Ok(())
}

/// Waits until the last copy is too old to leak through a gate that opens. For a
/// process that did not see when it was made. Returns its change count.
pub fn wait_until_quiet(clipboard: &Clipboard) -> isize {
    let mut count = clipboard.count();
    let mut left = QUIET;
    while !left.is_zero() {
        thread::sleep(LOOK_EVERY);
        left = left.saturating_sub(LOOK_EVERY);
        let now = clipboard.count();
        if now != count {
            count = now;
            left = QUIET;
        }
    }
    count
}

/// Puts the outgoing setting back, for a process without the app. `quiet` waits
/// and gives the change count, and `count` gives it at once.
pub fn restore_outgoing(
    gates: &Gates,
    mut quiet: impl FnMut() -> isize,
    count: impl Fn() -> isize,
) -> Result<ResetOutcome, Error> {
    let outgoing = macos::Direction::Outgoing;
    if gates.gate(outgoing) == Gate::Open {
        return gates.reset(outgoing);
    }
    let mut first = None;
    loop {
        let last = quiet();
        let outcome = gates.reset(outgoing)?;
        let first = *first.get_or_insert(outcome);
        if count() == last || gates.gate(outgoing) == Gate::Closed {
            return Ok(first);
        }
        // A copy came at the same moment. Close, and wait again. If this fails,
        // the next round still puts back what it wrote.
        let _ = gates.set(outgoing, Gate::Closed);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[test]
    fn a_copy_at_the_moment_of_the_restore_starts_the_wait_again() {
        let outgoing = macos::Direction::Outgoing;
        let gates = Gates::with_domains(
            "io.github.geiserx.pastegate.test.restore-gates",
            "io.github.geiserx.pastegate.test.restore-journal",
        );
        gates.set(outgoing, Gate::Closed).unwrap();
        // The second count comes from a copy after the first wait.
        let copies = Cell::new(1);
        let waits = RefCell::new(Vec::new());
        let quiet = || {
            waits.borrow_mut().push(gates.gate(outgoing));
            copies.get()
        };
        let count = || {
            if waits.borrow().len() == 1 {
                copies.set(2);
            }
            copies.get()
        };
        let outcome = restore_outgoing(&gates, quiet, count);
        assert_eq!(outcome, Ok(ResetOutcome::Removed));
        assert_eq!(*waits.borrow(), [Gate::Closed, Gate::Closed]);
        assert_eq!(gates.gate(outgoing), Gate::Open);
        assert_eq!(gates.reset(outgoing), Ok(ResetOutcome::NothingToDo));
    }
}
