//! The `pastegate` command, and the start of the app.

use std::io::IsTerminal;
use std::process::ExitCode;

use pastegate_core::{Direction, Policy, Preset};
use pastegate_macos::{self as macos, Clipboard, Gate, Gates, ResetOutcome, Sharing};

use crate::command::{Command, POLICIES, direction_word, preset_word};
use crate::paths::Paths;
use crate::rules;
use crate::runner::{block_signals, wait_until_quiet};
use crate::status::{Side, State, Status, Wait, size_text};
use crate::{clock, socket, ui};

const HELP: &str = "\
Usage: pastegate COMMAND

  status [--json]                       show both directions
  set incoming|outgoing POLICY          always, never, ask, delay or manual
  preset NAME                           from-iphone, to-iphone, ask, everything
                                        or nothing
  open [incoming|outgoing] MINUTES      let everything through for a time
  close [incoming|outgoing]             end that time now
  share                                 send the copy that waits (manual)
  accept                                let the copy in that waits (manual)
  cancel [incoming|outgoing]            drop the copy that waits
  pause, resume                         switch PasteGate off and on
  reset                                 put the settings of macOS back
  check                                 test what can be tested on this Mac
  app                                   run the menu bar app in this terminal

All but reset, check and app need the running app.";

const DAEMON: &str =
    "/System/Library/PrivateFrameworks/UserActivity.framework/Agents/useractivityd";
const KEYS: [&str; 2] = [
    "UASharedPboardRemoteAvailableTimeout",
    "UASharedPboardLocalAdvertisementTime",
];

const LIMITS: &str = "\
Limits
  - This check stores settings and reads them back. It does not prove that macOS
    obeys them. To see that, copy something on each device and paste it on the
    other one.
  - An incoming copy under ask, delay, manual or a rule can be pasted for a
    moment before it is held, and until its download ends (30 seconds at most).
  - A copy made in the third of a second while another one is shared can reach
    the other devices. PasteGate takes it back at once.
  - If PasteGate is killed during a share, the outgoing gate stays open until the
    next start or reset.";

#[derive(Debug, PartialEq, Eq)]
enum Request {
    App,
    Help,
    Send(Command),
    Json,
    Reset,
    Check,
}

/// The whole program.
pub fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map(String::as_str).collect();
    // macOS starts an app without arguments and without a terminal.
    if words.is_empty() && !std::io::stdin().is_terminal() {
        return app();
    }
    match parse(&words) {
        Ok(Request::App) => app(),
        Ok(Request::Help) => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        Ok(Request::Send(command)) => send(command, false),
        Ok(Request::Json) => send(Command::Status, true),
        Ok(Request::Reset) => with_paths(|paths| reset(&paths)),
        Ok(Request::Check) => with_paths(|paths| check(&paths)),
        Err(error) => {
            eprintln!("pastegate: {error}\n\n{HELP}");
            ExitCode::from(2)
        }
    }
}

fn parse(words: &[&str]) -> Result<Request, String> {
    let command = match words {
        [] | ["help" | "--help" | "-h"] => return Ok(Request::Help),
        ["app"] => return Ok(Request::App),
        ["status", "--json"] => return Ok(Request::Json),
        ["reset"] => return Ok(Request::Reset),
        ["check"] => return Ok(Request::Check),
        ["status"] => Command::Status,
        ["set", way, policy] => Command::Set {
            direction: direction(way)?,
            policy: POLICIES
                .into_iter()
                .find(|known: &Policy| known.as_str() == *policy)
                .ok_or(format!("unknown policy: {policy}"))?,
        },
        ["preset", name] => Command::Preset {
            number: Preset::ALL
                .iter()
                .position(|preset| preset_word(*preset) == *name)
                .ok_or(format!("unknown preset: {name}"))?,
        },
        ["open", time] => Command::Open {
            direction: None,
            minutes: minutes(time)?,
        },
        ["open", way, time] => Command::Open {
            direction: Some(direction(way)?),
            minutes: minutes(time)?,
        },
        ["close"] => Command::End { direction: None },
        ["close", way] => Command::End {
            direction: Some(direction(way)?),
        },
        ["share"] => Command::Share,
        ["accept"] => Command::Accept,
        ["cancel"] => Command::Cancel { direction: None },
        ["cancel", way] => Command::Cancel {
            direction: Some(direction(way)?),
        },
        ["pause"] => Command::Pause,
        ["resume"] => Command::Resume,
        _ => return Err(format!("not a command: {}", words.join(" "))),
    };
    Ok(Request::Send(command))
}

fn direction(word: &str) -> Result<Direction, String> {
    Direction::ALL
        .into_iter()
        .find(|direction| direction_word(*direction) == word)
        .ok_or(format!("neither incoming nor outgoing: {word}"))
}

fn minutes(word: &str) -> Result<u64, String> {
    word.parse()
        .ok()
        .filter(|minutes| (1..=24 * 60).contains(minutes))
        .ok_or(format!("not a number of minutes from 1 to 1440: {word}"))
}

fn fail(error: impl std::fmt::Display) -> ExitCode {
    eprintln!("pastegate: {error}");
    ExitCode::FAILURE
}

fn with_paths(work: impl FnOnce(Paths) -> ExitCode) -> ExitCode {
    match Paths::of_user() {
        Ok(paths) => work(paths),
        Err(error) => fail(error),
    }
}

fn app() -> ExitCode {
    with_paths(|paths| match ui::run(paths) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => fail(error),
    })
}

fn send(command: Command, json: bool) -> ExitCode {
    with_paths(|paths| match socket::ask(&paths.socket(), command) {
        Ok(Some(answer)) => {
            if !answer.ok {
                return fail(answer.message);
            }
            match (&answer.status, command) {
                (Some(status), Command::Status) if json => {
                    println!("{}", serde_json::json!(status));
                }
                (Some(status), Command::Status) => print!("{}", describe(status)),
                _ => println!("{}", answer.message),
            }
            ExitCode::SUCCESS
        }
        Ok(None) => {
            eprintln!("pastegate: PasteGate is not running");
            ExitCode::from(3)
        }
        Err(error) => fail(error),
    })
}

/// The answer to `pastegate status`.
pub fn describe(status: &Status) -> String {
    let mut text = match status.state {
        State::Running => "PasteGate is running\n",
        State::Pausing => "PasteGate is pausing\n",
        State::Paused => "PasteGate is paused, and macOS decides alone\n",
        State::Quitting => "PasteGate is quitting\n",
    }
    .to_owned();
    if !status.universal_clipboard {
        text += "Universal Clipboard is off on this Mac, so nothing crosses\n";
    }
    for direction in Direction::ALL {
        let side = status.side(direction);
        text += &format!("{}: {}\n", direction_word(direction), describe_side(side));
    }
    for problem in &status.problems {
        text += &format!("problem: {problem}\n");
    }
    if let Some(notice) = &status.notice {
        text += &format!("last copy: {notice}\n");
    }
    text
}

fn describe_side(side: &Side) -> String {
    let mut text = side
        .policy
        .clone()
        .unwrap_or_else(|| "closed, because there is no valid configuration".to_owned());
    if let Some(ends) = side.window_ends_ms {
        text += &format!(", open for {} min more", minutes_left(ends));
    }
    if let Some(waiting) = &side.waiting {
        text += &format!("; {}", describe_waiting(waiting));
    }
    text
}

/// Whole minutes until this time, rounded up.
pub fn minutes_left(ends_ms: u64) -> u64 {
    ends_ms.saturating_sub(clock::now().wall.0).div_ceil(60_000)
}

/// `text, 12 bytes, waits for an answer, 20 s left`.
pub fn describe_waiting(waiting: &crate::status::Waiting) -> String {
    let mut text = waiting.kind.clone();
    if let Some(bytes) = waiting.bytes {
        text += &format!(", {}", size_text(bytes));
    }
    text += match waiting.wait {
        Wait::Answer => ", waits for an answer",
        Wait::Delay => ", waits for the end of the delay",
        Wait::Command => ", waits for you",
        Wait::Download => ", macOS still downloads it",
        Wait::Fact => ", held, because a rule needs a fact that is not known",
        Wait::Transfer => ", is on its way",
    };
    if let Some(seconds) = waiting.seconds_left {
        text += &format!(", {seconds} s left");
    }
    text
}

/// Works with the app and without it.
fn reset(paths: &Paths) -> ExitCode {
    match socket::ask(&paths.socket(), Command::Reset) {
        Ok(Some(answer)) if answer.ok => {
            println!("{}", answer.message);
            return ExitCode::SUCCESS;
        }
        Ok(Some(answer)) => return fail(answer.message),
        Ok(None) => {}
        Err(error) => return fail(error),
    }
    // Before the first start there is nothing to lock, and the missing folder
    // tells the app that it is the first start.
    let _lock = if paths.is_first_run() {
        None
    } else {
        match paths.take() {
            Ok(Some(lock)) => Some(lock),
            Ok(None) => return fail("PasteGate is starting or quitting; try again"),
            Err(error) => return fail(error),
        }
    };
    let gates = Gates::new();
    if gates.gate(macos::Direction::Outgoing) == Gate::Closed {
        wait_until_quiet(&Clipboard::general());
    }
    let mut code = ExitCode::SUCCESS;
    for direction in macos::Direction::ALL {
        let done = match gates.reset(direction) {
            Ok(ResetOutcome::NothingToDo) => "nothing to put back".to_owned(),
            Ok(ResetOutcome::Removed) => "the setting is gone, as before PasteGate".to_owned(),
            Ok(ResetOutcome::Restored) => "the earlier setting is back".to_owned(),
            Ok(ResetOutcome::ChangedByOthers) => {
                "something else changed the setting, so it stays".to_owned()
            }
            Err(error) => {
                code = ExitCode::FAILURE;
                error.to_string()
            }
        };
        println!("{direction}: {done}");
    }
    code
}

fn check(paths: &Paths) -> ExitCode {
    let mut good = true;
    let mut say = |result: Option<bool>, what: &str| {
        good &= result != Some(false);
        let word = match result {
            Some(true) => "ok  ",
            Some(false) => "FAIL",
            None => "?   ",
        };
        println!("{word}  {what}");
    };

    let version = clock::sysctl(c"kern.osproductversion").unwrap_or_else(|| "?".to_owned());
    let known = std::fs::read(DAEMON).ok().map(|daemon| {
        KEYS.iter()
            .all(|key| daemon.windows(key.len()).any(|part| part == key.as_bytes()))
    });
    say(
        known,
        &match known {
            Some(true) => format!("macOS {version} knows both settings"),
            Some(false) => format!("macOS {version} does not know the settings, so no gate works"),
            None => format!("macOS {version}: cannot see whether it knows the settings"),
        },
    );

    let gates = Gates::new();
    let on = gates.sharing() == Sharing::Enabled;
    say(
        Some(on),
        if on {
            "Universal Clipboard is not switched off (ClipboardSharingEnabled)"
        } else {
            "Universal Clipboard is switched off (ClipboardSharingEnabled), so nothing crosses"
        },
    );

    if !paths.is_first_run() {
        match rules::load(&paths.config()) {
            Ok(_) => say(Some(true), "the configuration file is valid"),
            Err(error) => say(Some(false), &format!("the configuration file: {error}")),
        }
    }

    match socket::ask(&paths.socket(), Command::Status) {
        Ok(Some(answer)) => check_running(&gates, answer.status, &mut say),
        Ok(None) => check_gates(&gates, paths, &mut say),
        Err(error) => say(Some(false), &format!("the running app: {error}")),
    }
    println!("\n{LIMITS}");
    if good {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// The app owns the settings, so this only reads them.
fn check_running(gates: &Gates, status: Option<Status>, say: &mut impl FnMut(Option<bool>, &str)) {
    let Some(status) = status else {
        return say(Some(false), "the running app does not answer");
    };
    if status.state != State::Running {
        return say(
            None,
            "PasteGate is paused, so both settings are as macOS had them",
        );
    }
    let closed = gates.gate(macos::Direction::Outgoing) == Gate::Closed;
    say(
        Some(closed),
        if closed {
            "the running app set the outgoing gate to closed, and it reads back as closed"
        } else {
            "the outgoing gate reads as open. That is right only during a share; try again"
        },
    );
    for problem in status.problems {
        say(Some(false), &problem);
    }
}

/// Sets each gate for a moment.
fn check_gates(gates: &Gates, paths: &Paths, say: &mut impl FnMut(Option<bool>, &str)) {
    // Ctrl-C in the middle would leave a gate closed.
    block_signals();
    let _lock = if paths.is_first_run() {
        None
    } else {
        match paths.take() {
            Ok(Some(lock)) => Some(lock),
            _ => return say(None, "PasteGate is starting or quitting; try again"),
        }
    };
    println!("      … this takes 3 seconds; copies stay on this Mac meanwhile");
    for direction in macos::Direction::ALL {
        let before = gates.gate(direction);
        let set = gates.set(direction, Gate::Closed);
        if direction == macos::Direction::Outgoing {
            // A copy from just now must not find the gate open again.
            wait_until_quiet(&Clipboard::general());
        }
        let result = set.and_then(|()| gates.reset(direction)).map(|_| {
            let after = gates.gate(direction);
            (after == before, after)
        });
        match result {
            Ok((true, _)) => say(
                Some(true),
                &format!("the {direction} setting can be set, reads back, and is as before"),
            ),
            // After a crash of the app, the reset also repairs what it left.
            Ok((false, after)) => say(
                Some(true),
                &format!(
                    "the {direction} setting can be set and reads back; it was left {before} by an earlier run and is {after} again"
                ),
            ),
            Err(error) => say(Some(false), &format!("the {direction} setting: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::{Waiting, sample};

    #[test]
    fn every_command_is_understood() {
        let sent = |line: &str| {
            let words: Vec<&str> = line.split_whitespace().collect();
            match parse(&words) {
                Ok(Request::Send(command)) => Some(command),
                _ => None,
            }
        };
        let outgoing = Direction::Outgoing;
        for (line, command) in [
            ("status", Command::Status),
            (
                "set outgoing ask",
                Command::Set {
                    direction: outgoing,
                    policy: Policy::Ask,
                },
            ),
            ("preset nothing", Command::Preset { number: 4 }),
            (
                "open 5",
                Command::Open {
                    direction: None,
                    minutes: 5,
                },
            ),
            (
                "open outgoing 1440",
                Command::Open {
                    direction: Some(outgoing),
                    minutes: 1440,
                },
            ),
            ("close", Command::End { direction: None }),
            ("share", Command::Share),
            ("accept", Command::Accept),
            ("cancel", Command::Cancel { direction: None }),
            ("pause", Command::Pause),
            ("resume", Command::Resume),
        ] {
            assert_eq!(sent(line), Some(command), "{line}");
        }
        assert_eq!(parse(&["status", "--json"]), Ok(Request::Json));
        assert_eq!(parse(&["reset"]), Ok(Request::Reset));
        assert_eq!(parse(&["check"]), Ok(Request::Check));
        for wrong in [
            "open 0",
            "open 1441",
            "open x",
            "set both ask",
            "statu",
            "set incoming",
        ] {
            let words: Vec<&str> = wrong.split_whitespace().collect();
            assert!(parse(&words).is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_state_in_words() {
        let mut status = sample();
        status.outgoing.waiting = Some(Waiting {
            wait: Wait::Answer,
            kind: "text".into(),
            bytes: Some(12),
            seconds_left: Some(20),
        });
        assert_eq!(
            describe(&status),
            "PasteGate is running\nincoming: always\noutgoing: never; text, 12 bytes, waits for an answer, 20 s left\n"
        );
    }
}
