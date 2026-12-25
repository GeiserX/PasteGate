//! What the menu says, without AppKit.

use pastegate_core::{Direction, Policy, Preset};

use crate::cli::{describe_waiting, minutes_left};
use crate::command::{Command, POLICIES};
use crate::status::{Look, Side, State, Status, Wait};

/// One line of the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// Text that does nothing.
    Text(String),
    /// Something to choose.
    Item {
        /// What it says.
        title: String,
        /// What it does.
        action: Action,
        /// Whether it is the current choice.
        checked: bool,
    },
    /// A submenu.
    More(String, Vec<Entry>),
    /// A line between groups.
    Line,
}

/// What a menu item does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Tell the controller.
    Do(Command),
    /// Ask for the minutes of a timed window.
    CustomWindow(Direction),
    /// Open the settings window.
    Settings,
    /// Quit.
    Quit,
}

const WIDTH: usize = 56;

/// The whole menu for a state.
pub fn entries(status: &Status) -> Vec<Entry> {
    let mut all = Vec::new();
    let headline = match status.state {
        State::Running => None,
        State::Pausing => Some("Pausing. The last copy has to be safe first."),
        State::Paused => Some("Paused. macOS shares copies as if PasteGate was not here."),
        State::Quitting => Some("Quitting. The last copy has to be safe first."),
    };
    if let Some(text) = headline {
        all.extend(lines(text));
    }
    if !status.universal_clipboard {
        all.extend(lines(
            "Universal Clipboard is off on this Mac, so nothing crosses.",
        ));
    }
    for problem in &status.problems {
        // Not grey, because the user has to read it. The settings show more.
        for line in lines(&format!("⚠︎ {problem}")) {
            if let Entry::Text(title) = line {
                all.push(Entry::Item {
                    title,
                    action: Action::Settings,
                    checked: false,
                });
            }
        }
    }
    if let Some(notice) = &status.notice {
        all.extend(lines(notice));
    }
    if !all.is_empty() {
        all.push(Entry::Line);
    }

    for direction in Direction::ALL {
        let side = status.side(direction);
        all.push(Entry::More(
            title(direction, side),
            choices(direction, side),
        ));
        if let Some(waiting) = &side.waiting {
            all.push(Entry::Text(format!(
                "    {}",
                capital(&describe_waiting(waiting))
            )));
            // An open menu keeps its text, and a new copy can come meanwhile. The
            // click is about the copy that the user saw.
            let copy = Some(waiting.copy);
            if waiting.wait == Wait::Command {
                all.push(match direction {
                    Direction::Incoming => item("    Accept Now", Command::Accept { copy }),
                    Direction::Outgoing => item("    Share Now", Command::Share { copy }),
                });
            }
            let cancel = Command::Cancel {
                direction: Some(direction),
                copy,
            };
            all.push(item("    Cancel", cancel));
        }
    }

    all.push(Entry::Line);
    all.push(Entry::More("Preset".to_owned(), presets(status)));
    all.push(if status.state == State::Running {
        item("Pause", Command::Pause)
    } else {
        item("Resume", Command::Resume)
    });
    all.push(Entry::Line);
    all.push(Entry::Item {
        title: "Settings…".to_owned(),
        action: Action::Settings,
        checked: false,
    });
    all.push(Entry::Item {
        title: "Quit PasteGate".to_owned(),
        action: Action::Quit,
        checked: false,
    });
    all
}

/// The symbol for the icon, and what a screen reader says.
pub fn icon(look: Look) -> (&'static str, &'static str) {
    match look {
        Look::Open => ("doc.on.clipboard", "PasteGate: copies can cross"),
        Look::Closed => ("lock.fill", "PasteGate: nothing crosses"),
        Look::Waiting => ("hourglass", "PasteGate: a copy waits"),
        Look::Paused => ("pause.circle", "PasteGate is paused"),
        Look::Error => (
            "exclamationmark.triangle.fill",
            "PasteGate needs your attention",
        ),
    }
}

/// How the user interface calls a direction.
pub fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Incoming => "To this Mac",
        Direction::Outgoing => "From this Mac",
    }
}

/// How the user interface calls a policy.
pub fn policy_name(policy: Policy) -> &'static str {
    match policy {
        Policy::Always => "Always",
        Policy::Never => "Never",
        Policy::Ask => "Ask",
        Policy::Delay => "After a delay",
        Policy::Manual => "Only by hand",
    }
}

fn title(direction: Direction, side: &Side) -> String {
    let name = direction_name(direction);
    if side.unprotected {
        return format!("{name}: NOT protected");
    }
    if let Some(ends) = side.window_ends_ms {
        return format!("{name}: Open for {} min more", minutes_left(ends));
    }
    let policy = POLICIES
        .into_iter()
        .find(|policy| Some(policy.as_str()) == side.policy.as_deref());
    format!("{name}: {}", policy.map_or("Closed", policy_name))
}

fn choices(direction: Direction, side: &Side) -> Vec<Entry> {
    let mut all: Vec<Entry> = POLICIES
        .into_iter()
        .map(|policy| Entry::Item {
            title: policy_name(policy).to_owned(),
            action: Action::Do(Command::Set { direction, policy }),
            checked: side.policy.as_deref() == Some(policy.as_str()),
        })
        .collect();
    all.push(Entry::Line);
    for minutes in [5, 15, 60] {
        let open = Command::Open {
            direction: Some(direction),
            minutes,
        };
        all.push(item(&format!("Open for {minutes} Minutes"), open));
    }
    all.push(Entry::Item {
        title: "Open for…".to_owned(),
        action: Action::CustomWindow(direction),
        checked: false,
    });
    if side.window_ends_ms.is_some() {
        let end = Command::End {
            direction: Some(direction),
        };
        all.push(item("End the Open Time Now", end));
    }
    all
}

fn presets(status: &Status) -> Vec<Entry> {
    let is_set = |preset: Preset| {
        let defaults = preset.defaults();
        Direction::ALL.into_iter().all(|direction| {
            status.side(direction).policy.as_deref() == Some(defaults.get(direction).as_str())
        })
    };
    Preset::ALL
        .into_iter()
        .enumerate()
        .map(|(number, preset)| Entry::Item {
            title: preset.name().to_owned(),
            action: Action::Do(Command::Preset { number }),
            checked: is_set(preset),
        })
        .collect()
}

fn item(title: &str, command: Command) -> Entry {
    Entry::Item {
        title: title.to_owned(),
        action: Action::Do(command),
        checked: false,
    }
}

fn capital(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// A menu does not wrap its text.
fn lines(text: &str) -> Vec<Entry> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("never empty");
        if line.is_empty() {
            line.push_str(word);
        } else if line.chars().count() + word.chars().count() < WIDTH {
            line.push(' ');
            line.push_str(word);
        } else {
            lines.push(word.to_owned());
        }
    }
    lines.into_iter().map(Entry::Text).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::{Waiting, sample};

    fn all_titles(entries: &[Entry]) -> Vec<String> {
        let mut titles = Vec::new();
        for entry in entries {
            match entry {
                Entry::Text(title) | Entry::Item { title, .. } => titles.push(title.clone()),
                Entry::More(title, more) => {
                    titles.push(title.clone());
                    titles.extend(all_titles(more));
                }
                Entry::Line => {}
            }
        }
        titles
    }

    fn has(entries: &[Entry], wanted: Action) -> bool {
        entries.iter().any(|entry| match entry {
            Entry::Item { action, .. } => *action == wanted,
            Entry::More(_, more) => has(more, wanted),
            _ => false,
        })
    }

    #[test]
    fn the_menu_shows_the_policies_and_can_change_them() {
        let menu = entries(&sample());
        let titles = all_titles(&menu);
        assert!(titles.contains(&"To this Mac: Always".to_owned()));
        assert!(titles.contains(&"From this Mac: Never".to_owned()));
        for direction in Direction::ALL {
            for policy in POLICIES {
                assert!(has(&menu, Action::Do(Command::Set { direction, policy })));
            }
            for minutes in [5, 15, 60] {
                let direction = Some(direction);
                assert!(has(&menu, Action::Do(Command::Open { direction, minutes })));
            }
            assert!(has(&menu, Action::CustomWindow(direction)));
        }
        assert!(has(&menu, Action::Do(Command::Pause)));
        assert!(!has(&menu, Action::Do(Command::Resume)));
        assert!(has(&menu, Action::Settings) && has(&menu, Action::Quit));
    }

    #[test]
    fn a_waiting_copy_has_the_actions_that_work_for_it() {
        let mut status = sample();
        let waiting = |wait| {
            Some(Waiting {
                copy: 7,
                wait,
                kind: "text".into(),
                bytes: Some(3),
                seconds_left: None,
            })
        };
        status.outgoing.waiting = waiting(Wait::Command);
        status.incoming.waiting = waiting(Wait::Answer);
        let menu = entries(&status);
        let copy = Some(7);
        assert!(has(&menu, Action::Do(Command::Share { copy })));
        assert!(
            !has(&menu, Action::Do(Command::Accept { copy })),
            "it needs an answer"
        );
        for direction in Direction::ALL {
            let direction = Some(direction);
            assert!(has(&menu, Action::Do(Command::Cancel { direction, copy })));
        }
    }

    #[test]
    fn a_direction_that_macos_keeps_open_never_looks_closed() {
        let mut status = sample();
        let shows = |status: &Status, title: &str| {
            let titles = all_titles(&entries(status));
            titles.iter().any(|have| have == title)
        };
        assert!(shows(&status, "From this Mac: Never"));
        status.outgoing.unprotected = true;
        assert!(shows(&status, "From this Mac: NOT protected"));
        assert!(!shows(&status, "From this Mac: Never"));
    }

    #[test]
    fn a_paused_app_offers_to_resume_and_long_text_is_split() {
        let mut status = sample();
        status.state = State::Paused;
        status.problems.push("word ".repeat(40));
        let menu = entries(&status);
        assert!(has(&menu, Action::Do(Command::Resume)));
        assert!(all_titles(&menu).iter().all(|t| t.chars().count() <= WIDTH));
    }
}
