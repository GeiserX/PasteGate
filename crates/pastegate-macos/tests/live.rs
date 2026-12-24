//! Live tests between two Macs with the same Apple Account. They use the real
//! clipboards and gates of both, so they run only by hand:
//!
//! ```text
//! cargo build -p pastegate-macos --example probe
//! PASTEGATE_PROBE=target/debug/examples/probe \
//! PASTEGATE_PEER="ssh user@other-mac /path/to/probe" \
//!     cargo test -p pastegate-macos --test live -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Nobody may use either Mac. An idle Mac offers nothing, so run
//! `caffeinate -u -t 300` on both. All tests together share 13 copies, so run
//! them one by one. They
//! also reach the other devices of the account, so they are harmless and marked
//! transient. Both clipboards and gates go back to how they were.
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::thread;
use std::time::Duration;

/// The daemon skips an advert that follows another one too soon.
const BETWEEN_ADVERTS: Duration = Duration::from_secs(8);

struct Probe {
    name: &'static str,
    child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}

impl Probe {
    fn start(name: &'static str, variable: &str) -> Self {
        let command = std::env::var(variable).expect(variable);
        let command: Vec<&str> = command.split_whitespace().collect();
        let mut child = Command::new(command[0])
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("the probe starts");
        Self {
            name,
            input: child.stdin.take(),
            output: BufReader::new(child.stdout.take().expect("piped")),
            child,
        }
    }

    fn send(&mut self, command: &str) {
        writeln!(self.input.as_mut().expect("open"), "{command}").expect("the probe runs");
    }

    fn answer(&mut self, command: &str) -> String {
        let mut line = String::new();
        self.output.read_line(&mut line).expect("an answer");
        println!("{} {command:<28} {}", self.name, line.trim_end());
        line
    }

    fn ask(&mut self, command: &str) -> String {
        self.send(command);
        self.answer(command)
    }

    fn check(&mut self, command: &str, expected: &str) {
        let answer = self.ask(command);
        assert!(answer.contains(expected), "{command}: no {expected:?}");
    }
}

impl Drop for Probe {
    /// The end of the input makes the probe restore everything.
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.child.wait();
    }
}

/// Mac A sends and Mac B receives. B never sends: its own writes would replace
/// the copies of A.
fn two_macs() -> (Probe, Probe) {
    let mut a = Probe::start("A", "PASTEGATE_PROBE");
    let mut b = Probe::start("B", "PASTEGATE_PEER");
    for mac in [&mut a, &mut b] {
        mac.check("status", "sharing: Enabled, incoming: Open, outgoing: Open");
        mac.check("save", "bytes");
    }
    b.ask("gate out closed");
    thread::sleep(BETWEEN_ADVERTS);
    (a, b)
}

#[test]
#[ignore = "needs a second Mac and nobody at either one"]
fn outgoing_gate_share_and_withdraw() {
    let (mut a, mut b) = two_macs();
    a.ask("text pg-open-1");
    b.check("has pg-open-1 8", "yes Remote");

    a.ask("gate out closed");
    a.ask("text pg-closed");
    b.check("has pg-closed 8", "no");
    a.check("share pg-shared-1", "exposed: None");
    b.check("has pg-shared-1 8", "yes Remote");

    // B must not read this one, because it keeps what it has read.
    thread::sleep(BETWEEN_ADVERTS);
    b.send("arrival 8");
    a.check("share pg-shared-2", "exposed: None");
    let arrival = b.answer("arrival 8");
    assert!(arrival.contains("Remote"), "nothing to take back");
    a.check("withdraw", "Rewritten");
    thread::sleep(Duration::from_secs(2));
    b.check("has pg-shared-2 5", "no");
    a.ask("gate out open");
    a.ask("text pg-open-2");
    b.check("has pg-open-2 8", "yes Remote");
}

#[test]
#[ignore = "needs a second Mac and nobody at either one"]
fn incoming_gate() {
    let (mut a, mut b) = two_macs();
    b.ask("gate in closed");
    a.ask("text pg-in-closed");
    b.check("has pg-in-closed 8", "no");
    b.ask("gate in open");
    a.ask("text pg-in-open");
    b.check("has pg-in-open 8", "yes Remote");
}

#[test]
#[ignore = "needs a second Mac and nobody at either one"]
fn hold_and_deliver() {
    let (mut a, mut b) = two_macs();
    b.send("hold 12 5000");
    a.ask("text pg-held");
    let held = b.answer("hold 12 5000");
    assert!(held.contains("item: Ok"), "not held");
    b.check("has pg-held 1", "no");
    b.ask("deliver");
    b.check("has pg-held 1", "yes");

    thread::sleep(BETWEEN_ADVERTS);
    b.send("hold 12 20");
    a.ask("big 1000000");
    let held = b.answer("hold 12 20");
    assert!(held.contains("TimedOut"), "no timeout");
    // macOS takes no write until the download ends, at most 30 seconds later.
    thread::sleep(Duration::from_secs(32));
    b.check("current", "Own");
}

#[test]
#[ignore = "needs a second Mac and nobody at either one"]
fn a_copy_made_during_a_share_is_taken_back() {
    let (mut a, mut b) = two_macs();
    a.ask("gate out closed");
    a.check(
        "interrupt pg-shared-3 pg-private",
        "withdrawn: Ok(Rewritten",
    );
    thread::sleep(Duration::from_secs(2));
    b.check("has pg-private 6", "no");
    a.ask("gate out open");
    a.ask("text pg-open-3");
    b.check("has pg-open-3 8", "yes Remote");
}

#[test]
#[ignore = "needs a second Mac and nobody at either one"]
fn a_copy_made_just_before_a_share_does_not_cross() {
    let (mut a, mut b) = two_macs();
    // The control: opening the gate right after a copy lets it out.
    a.ask("gate out closed");
    thread::sleep(BETWEEN_ADVERTS);
    b.send("has pg-early 8");
    a.send("text pg-early");
    a.send("gate out open");
    a.answer("text pg-early");
    a.answer("gate out open");
    let leaked = b.answer("has pg-early 8");

    a.ask("gate out closed");
    thread::sleep(BETWEEN_ADVERTS);
    b.send("has pg-private 7");
    a.send("text pg-private");
    a.send("share pg-shared-4");
    a.answer("text pg-private");
    let shared = a.answer("share pg-shared-4");
    let crossed = b.answer("has pg-private 7");
    b.check("has pg-shared-4 5", "yes Remote");
    assert!(shared.contains("exposed: None"), "something slipped");
    assert!(crossed.contains("no"), "the private copy crossed");
    assert!(leaked.contains("yes Remote"), "the control did not cross");
}
