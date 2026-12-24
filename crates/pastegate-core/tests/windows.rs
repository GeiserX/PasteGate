//! Timed windows, restarts and clock jumps.

mod common;

use common::*;
use pastegate_core::*;

const MINUTE: u64 = 60_000;
const CLOSED: &str = "incoming = \"never\"\noutgoing = \"never\"\n";

fn now(wall_ms: i64, mono_ms: u64) -> Now {
    Now {
        wall: Wall(BASE.checked_add_signed(wall_ms).unwrap()),
        mono: Mono(mono_ms),
    }
}

fn crosses(engine: &mut Engine, now: Now, direction: Direction) -> bool {
    let effects = engine.handle(
        now,
        Event::Copied {
            direction,
            item: text("a"),
        },
    );
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Allow { .. }))
}

fn any_allowed(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Allow { .. }))
}

/// Ten minutes, opened at time zero.
fn opened(direction: Direction) -> Rig {
    let mut rig = Rig::new(CLOSED);
    rig.open(0, direction, 10);
    rig
}

fn restart(windows: PerDirection<Option<Window>>, now: Now) -> Rig {
    Rig::restore(CLOSED.parse(), windows, now)
}

#[test]
fn a_window_opens_one_direction_until_its_end() {
    for direction in Direction::ALL {
        let mut rig = Rig::new(CLOSED);
        let effects = rig.open(0, direction, 10);
        let stored = rig.engine.windows();
        assert_eq!(
            effects,
            [
                Effect::WindowsChanged(stored),
                Effect::WakeAt(Mono(10 * MINUTE))
            ]
        );
        for tested in Direction::ALL {
            assert_eq!(
                crosses(&mut rig.engine, at(10 * MINUTE - 1), tested),
                tested == direction
            );
        }
        assert_eq!(
            rig.send(10 * MINUTE, Event::Tick),
            [Effect::WindowsChanged(PerDirection::default())]
        );
        assert!(!crosses(&mut rig.engine, at(10 * MINUTE), direction));
    }
}

#[test]
fn a_late_tick_does_not_extend_a_window() {
    let mut rig = opened(Direction::Outgoing);
    assert!(!crosses(
        &mut rig.engine,
        at(10 * MINUTE),
        Direction::Outgoing
    ));
}

#[test]
fn a_window_can_be_closed_early_or_replaced() {
    let direction = Direction::Outgoing;
    let mut rig = opened(direction);
    assert_eq!(
        rig.send(1, Event::CloseWindow(direction)),
        [
            Effect::WindowsChanged(PerDirection::default()),
            Effect::CancelWake
        ]
    );
    assert_eq!(rig.send(2, Event::CloseWindow(direction)), []);
    assert!(!crosses(&mut rig.engine, at(3), direction));

    rig.open(4, direction, 10);
    rig.open(5, direction, 1);
    assert!(!crosses(&mut rig.engine, at(5 + MINUTE), direction));
}

#[test]
fn a_window_does_not_cover_an_item_copied_before_it() {
    let direction = Direction::Outgoing;
    let toml = "incoming = \"never\"\noutgoing = \"never\"\n[[rules]]\nmin_bytes = 10\npolicy = \"never\"\n";
    let unsized_item = Item {
        size: None,
        ..text("a")
    };
    for window_first in [true, false] {
        let mut rig = Rig::new(toml);
        if window_first {
            rig.open(0, direction, 10);
        }
        let (id, _) = rig.copy(1, direction, unsized_item.clone());
        if !window_first {
            rig.open(2, direction, 10);
        }
        let effects = rig.send(
            3,
            Event::Described {
                id,
                item: text("a"),
            },
        );
        assert_eq!(allowed(&effects, id), window_first);
    }

    // Nor does a second window cover an item from the first one.
    let mut rig = Rig::new(toml);
    rig.open(0, direction, 10);
    let (id, _) = rig.copy(1, direction, unsized_item);
    rig.send(2, Event::CloseWindow(direction));
    rig.open(3, direction, 10);
    let effects = rig.send(
        4,
        Event::Described {
            id,
            item: text("a"),
        },
    );
    assert_eq!(blocked(&effects, id), Some(Reason::Default));

    let mut rig = Rig::new("incoming = \"never\"\noutgoing = \"manual\"\n");
    let (id, _) = rig.copy(0, direction, text("a"));
    let effects = rig.open(1, direction, 10);
    assert!(!allowed(&effects, id));
}

#[test]
fn a_window_survives_a_restart_and_keeps_its_end() {
    let stored = opened(Direction::Incoming).engine.windows();
    let mut rig = restart(stored, at(4 * MINUTE));
    assert_eq!(rig.engine.windows(), stored);
    assert_eq!(
        rig.start,
        [Effect::Enforce, Effect::WakeAt(Mono(10 * MINUTE))]
    );
    assert!(crosses(
        &mut rig.engine,
        at(10 * MINUTE - 1),
        Direction::Incoming
    ));
    assert!(!crosses(
        &mut rig.engine,
        at(10 * MINUTE),
        Direction::Incoming
    ));
}

/// Nine of the ten minutes have really passed, but the clock shows one.
#[test]
fn a_clock_set_back_before_a_restart_does_not_extend_a_window() {
    let direction = Direction::Outgoing;
    let stored = opened(direction).engine.windows();
    let mut rig = restart(stored, now(MINUTE as i64, 9 * MINUTE));
    assert!(crosses(
        &mut rig.engine,
        now(2 * MINUTE as i64 - 1, 10 * MINUTE - 1),
        direction
    ));
    assert!(!crosses(
        &mut rig.engine,
        now(2 * MINUTE as i64, 10 * MINUTE),
        direction
    ));

    let mut rig = restart(stored, now(MINUTE as i64, 10 * MINUTE));
    assert!(!crosses(
        &mut rig.engine,
        now(MINUTE as i64, 10 * MINUTE),
        direction
    ));
}

/// After a boot the steady clock says nothing about the time that passed.
#[test]
fn a_window_does_not_survive_a_boot() {
    let direction = Direction::Outgoing;
    let stored = opened(direction).engine.windows();
    let (mut engine, start) = Engine::start(CLOSED.parse(), stored, at(MINUTE), BootId(BOOT.0 + 1));
    assert!(start.contains(&Effect::WindowsChanged(PerDirection::default())));
    assert!(!crosses(&mut engine, at(MINUTE), direction));

    // The same boot, but the steady clock is before the start of the window.
    let mut rig = Rig::new(CLOSED);
    rig.open(MINUTE, direction, 10);
    let stored = rig.engine.windows();
    let mut rig = restart(stored, now(2 * MINUTE as i64, MINUTE - 1));
    assert!(!crosses(
        &mut rig.engine,
        now(2 * MINUTE as i64, MINUTE),
        direction
    ));
}

/// The clock goes back, so the second window gets the times of the first one.
#[test]
fn a_second_window_with_the_same_times_is_another_window() {
    let direction = Direction::Outgoing;
    let mut rig = Rig::new(
        "incoming = \"never\"\noutgoing = \"never\"\n[[rules]]\nmin_bytes = 10\npolicy = \"never\"\n",
    );
    rig.open(0, direction, 10);
    let unsized_item = Item {
        size: None,
        ..text("a")
    };
    let (id, _) = rig.copy(0, direction, unsized_item);
    rig.send(0, Event::CloseWindow(direction));
    rig.open(0, direction, 10);
    let item = text("a");
    let effects = rig.send(0, Event::Described { id, item });
    assert_eq!(blocked(&effects, id), Some(Reason::Default));
}

#[test]
fn the_wake_up_follows_the_clock_that_ends_a_window_first() {
    let mut rig = Rig::new(CLOSED);
    rig.open(0, Direction::Outgoing, 1);
    assert_eq!(
        rig.engine.handle(now(59_000, 1_000), Event::Tick),
        [Effect::WakeAt(Mono(2_000))]
    );
    // The clock goes back: the real length counts again.
    assert_eq!(
        rig.engine.handle(now(-59_000, 1_500), Event::Tick),
        [Effect::WakeAt(Mono(60_000))]
    );
}

/// One impossible window means that the stored state cannot be trusted.
#[test]
fn an_impossible_window_drops_the_other_one_too() {
    let mut rig = opened(Direction::Outgoing);
    rig.open(0, Direction::Incoming, 10);
    let good = rig.engine.windows();
    let window = good.incoming.unwrap();
    for bad in [
        Window {
            ends: Wall(BASE - 1),
            ..window
        },
        Window {
            ends: Wall(BASE + 25 * 60 * MINUTE),
            ..window
        },
        Window {
            deadline: Mono(10 * MINUTE - 1),
            ..window
        },
        // Shorter than any window: no length at all, and just too short.
        Window {
            ends: window.opened,
            ..window
        },
        Window {
            ends: Wall(BASE + MINUTE - 1),
            deadline: Mono(MINUTE - 1),
            ..window
        },
    ] {
        let stored = PerDirection {
            incoming: Some(bad),
            ..good
        };
        let mut rig = restart(stored, at(1));
        assert_eq!(rig.engine.windows(), PerDirection::default());
        assert!(!crosses(&mut rig.engine, at(1), Direction::Outgoing));
    }

    // A window that is only over says nothing about the other one.
    let mut rig = opened(Direction::Outgoing);
    rig.open(0, Direction::Incoming, 1);
    let mut rig = restart(rig.engine.windows(), at(MINUTE));
    assert!(crosses(&mut rig.engine, at(MINUTE), Direction::Outgoing));
}

#[test]
fn a_restart_drops_a_window_that_is_over_or_makes_no_sense() {
    let direction = Direction::Incoming;
    let good = opened(direction).engine.windows();
    let window = |opened, ends| PerDirection {
        incoming: Some(Window {
            opened: Wall(opened),
            ends: Wall(ends),
            deadline: Mono(ends.saturating_sub(opened)),
            boot: BOOT,
        }),
        outgoing: None,
    };
    for (name, stored, wall_ms) in [
        ("over", good, 10 * MINUTE as i64),
        ("clock before the start", good, -1),
        ("end before start", window(BASE, BASE - 1), 0),
        (
            "longer than any window",
            window(BASE, BASE + 25 * 60 * MINUTE),
            0,
        ),
        ("endless", window(0, u64::MAX), 0),
    ] {
        let mut rig = restart(stored, now(wall_ms, 0));
        assert_eq!(
            rig.start,
            [
                Effect::Enforce,
                Effect::WindowsChanged(PerDirection::default())
            ],
            "{name}"
        );
        assert!(
            !crosses(&mut rig.engine, now(wall_ms, 0), direction),
            "{name}"
        );
    }
}

#[test]
fn a_clock_set_back_does_not_extend_a_window() {
    let direction = Direction::Outgoing;
    let mut rig = opened(direction);
    let hour_back = -60 * MINUTE as i64;
    assert!(crosses(
        &mut rig.engine,
        now(hour_back, 10 * MINUTE - 1),
        direction
    ));
    assert!(!crosses(
        &mut rig.engine,
        now(hour_back, 10 * MINUTE),
        direction
    ));
}

#[test]
fn a_clock_set_forward_ends_a_window_for_good() {
    let direction = Direction::Outgoing;
    let mut rig = opened(direction);
    assert!(!crosses(
        &mut rig.engine,
        now(60 * MINUTE as i64, 1),
        direction
    ));
    assert!(!crosses(&mut rig.engine, now(2, 2), direction));
}

/// Prompts and delays do not follow the wall clock at all.
#[test]
fn a_clock_jump_does_not_move_a_prompt_or_a_delay() {
    for jump in [-600 * MINUTE as i64, 600 * MINUTE as i64] {
        let mut rig = Rig::new("incoming = \"ask\"\noutgoing = \"delay\"\n");
        let (asked, _) = rig.copy(0, Direction::Incoming, text("a"));
        let (delayed, _) = rig.copy(0, Direction::Outgoing, text("a"));
        let early = rig.engine.handle(now(jump, 9_999), Event::Tick);
        assert_eq!(early, [Effect::WakeAt(Mono(10_000))]);
        assert!(allowed(
            &rig.engine.handle(now(jump, 10_000), Event::Tick),
            delayed
        ));
        assert_eq!(
            blocked(&rig.engine.handle(now(jump, 30_000), Event::Tick), asked),
            Some(Reason::TimedOut)
        );
    }
}

#[test]
fn a_steady_clock_that_goes_back_is_held_still() {
    let mut rig = Rig::new("incoming = \"never\"\noutgoing = \"ask\"\n");
    rig.send(1_000, Event::Tick);
    let (_, effects) = rig.copy(0, Direction::Outgoing, text("a"));
    assert!(effects.contains(&Effect::WakeAt(Mono(31_000))));
}

#[test]
fn window_lengths_have_limits() {
    assert_eq!(WindowLength::from_minutes(0), None);
    assert!(WindowLength::from_minutes(1_440).is_some());
    assert_eq!(WindowLength::from_minutes(1_441), None);
    assert_eq!(WindowLength::from_minutes(u64::MAX), None);
}

/// Nobody knows when the content that is there at the start was copied.
#[test]
fn a_window_does_not_cover_what_was_on_the_clipboard_at_the_start() {
    for direction in Direction::ALL {
        let mut rig = restart(opened(direction).engine.windows(), at(MINUTE));
        let item = text("from before the window");
        let effects = rig.send(MINUTE, Event::Found { direction, item });
        assert!(matches!(
            effects[..],
            [Effect::Block {
                reason: Reason::Default,
                ..
            }]
        ));
        assert!(crosses(&mut rig.engine, at(MINUTE + 1), direction));

        // The same after a pause.
        rig.send(MINUTE + 2, Event::Pause);
        rig.send(MINUTE + 3, Event::Resume);
        let item = text("copied during the pause");
        let effects = rig.send(MINUTE + 4, Event::Found { direction, item });
        assert!(!any_allowed(&effects));
    }

    // The default and the rules decide it, as for any other copy.
    let mut rig = Rig::new("incoming = \"always\"\noutgoing = \"never\"\n");
    let direction = Direction::Incoming;
    let item = text("a");
    assert!(any_allowed(&rig.send(0, Event::Found { direction, item })));
}
