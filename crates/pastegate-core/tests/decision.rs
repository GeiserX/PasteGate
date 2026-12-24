//! The order of decision, the rules, and each policy in each direction.

mod common;

use common::*;
use pastegate_core::*;

const DEFAULTS: [&str; 5] = ["always", "never", "ask", "delay", "manual"];

fn both(policy: &str) -> String {
    format!("incoming = \"{policy}\"\noutgoing = \"{policy}\"\n")
}

/// Every step of the order, each against all the steps below it.
#[test]
fn decision_order() {
    let block = "[[rules]]\nkind = \"text\"\npolicy = \"never\"\n";
    let pass = "[[rules]]\nkind = \"text\"\npolicy = \"always\"\n";
    let miss = "[[rules]]\nkind = \"image\"\npolicy = \"never\"\n";
    let open = "allow_concealed = true\n";
    let marked = Marking::Concealed;
    let plain = Marking::Unmarked;

    // name, default, settings and rules, mark, window open, expected
    let table = [
        (
            "default always",
            "always",
            String::new(),
            plain,
            false,
            Outcome::Allow,
        ),
        (
            "default never",
            "never",
            String::new(),
            plain,
            false,
            Outcome::Block(Reason::Default),
        ),
        (
            "window beats default",
            "never",
            String::new(),
            plain,
            true,
            Outcome::Allow,
        ),
        (
            "rule beats default",
            "always",
            block.into(),
            plain,
            false,
            Outcome::Block(Reason::Rule(0)),
        ),
        (
            "rule beats window",
            "always",
            block.into(),
            plain,
            true,
            Outcome::Block(Reason::Rule(0)),
        ),
        (
            "rule can open",
            "never",
            pass.into(),
            plain,
            false,
            Outcome::Allow,
        ),
        (
            "first rule wins",
            "never",
            format!("{pass}{block}"),
            plain,
            false,
            Outcome::Allow,
        ),
        (
            "first rule wins, reversed",
            "always",
            format!("{block}{pass}"),
            plain,
            false,
            Outcome::Block(Reason::Rule(0)),
        ),
        (
            "a miss goes on",
            "always",
            format!("{miss}{block}"),
            plain,
            false,
            Outcome::Block(Reason::Rule(1)),
        ),
        (
            "only a miss, then window",
            "never",
            miss.into(),
            plain,
            true,
            Outcome::Allow,
        ),
        (
            "only a miss, then default",
            "never",
            miss.into(),
            plain,
            false,
            Outcome::Block(Reason::Default),
        ),
        (
            "mark beats everything",
            "always",
            pass.into(),
            marked,
            true,
            Outcome::Block(Reason::Protected),
        ),
        (
            "transient too",
            "always",
            pass.into(),
            Marking::Transient,
            true,
            Outcome::Block(Reason::Protected),
        ),
        (
            "unknown mark waits",
            "always",
            pass.into(),
            Marking::Unknown,
            true,
            Outcome::Hold(Hold::NeedsFact(Fact::Marking)),
        ),
        (
            "protection off",
            "always",
            open.into(),
            marked,
            false,
            Outcome::Allow,
        ),
        (
            "protection off, rule still counts",
            "always",
            format!("{open}{block}"),
            marked,
            true,
            Outcome::Block(Reason::Rule(0)),
        ),
        (
            "protection off, default still counts",
            "never",
            open.into(),
            Marking::Unknown,
            false,
            Outcome::Block(Reason::Default),
        ),
    ];
    for (name, default, rest, marking, window, expected) in table {
        for direction in Direction::ALL {
            let mut rig = Rig::new(&format!("{}{rest}", both(default)));
            if window {
                rig.open(0, direction, 5);
            }
            let item = Item {
                marking,
                ..text("a")
            };
            let (id, effects) = rig.copy(1, direction, item.clone());
            assert_eq!(outcome(&effects, id), expected, "{name}, {direction:?}");

            // Step 1: a pause comes before all of it.
            rig.send(2, Event::Pause);
            let effects = rig.send(3, Event::Copied { direction, item });
            assert_eq!(effects, [], "{name}, {direction:?}, paused");
        }
    }
}

#[test]
fn each_direction_has_its_own_policy() {
    for incoming in DEFAULTS {
        for outgoing in DEFAULTS {
            let toml = format!("incoming = \"{incoming}\"\noutgoing = \"{outgoing}\"\n");
            for (direction, policy) in [
                (Direction::Incoming, incoming),
                (Direction::Outgoing, outgoing),
            ] {
                let (id, effects) = Rig::new(&toml).copy(0, direction, text("a"));
                let expected = match policy {
                    "always" => Outcome::Allow,
                    "never" => Outcome::Block(Reason::Default),
                    "ask" => Outcome::Hold(Hold::Ask),
                    "delay" => Outcome::Hold(Hold::Delay),
                    _ => Outcome::Hold(Hold::Manual),
                };
                assert_eq!(outcome(&effects, id), expected, "{toml}{direction:?}");
            }
        }
    }
}

#[test]
fn always_releases_at_once() {
    for direction in Direction::ALL {
        let (id, effects) = Rig::new(&both("always")).copy(0, direction, text("a"));
        assert_eq!(effects, [Effect::Allow { id, direction }]);
    }
}

#[test]
fn never_ignores_every_yes() {
    for direction in Direction::ALL {
        let mut rig = Rig::new(&both("never"));
        let (id, _) = rig.copy(0, direction, text("a"));
        for event in [
            Event::Approve(id),
            Event::Share(direction),
            Event::Described {
                id,
                item: text("a"),
            },
            Event::Tick,
        ] {
            assert_eq!(rig.send(1_000_000, event), []);
        }
    }
}

#[test]
fn ask_shows_a_prompt_and_obeys_the_answer() {
    for direction in Direction::ALL {
        for (answer_yes, ms) in [(true, 29_999), (false, 29_999)] {
            let mut rig = Rig::new(&both("ask"));
            let (id, effects) = rig.copy(0, direction, text("a"));
            assert_eq!(
                effects,
                [
                    Effect::Hold {
                        id,
                        direction,
                        hold: Hold::Ask
                    },
                    Effect::ShowPrompt {
                        id,
                        direction,
                        kind: Some(Kind::Text),
                        size: Some(1),
                        app: Some(AppId::new("com.example.editor")),
                        deadline: Mono(30_000),
                    },
                    Effect::WakeAt(Mono(30_000)),
                ]
            );
            assert_eq!(
                rig.send(1, Event::Share(direction)),
                [],
                "the hotkey is not an answer"
            );
            let (event, end) = if answer_yes {
                (Event::Approve(id), Effect::Allow { id, direction })
            } else {
                (
                    Event::Reject(id),
                    Effect::Block {
                        id,
                        direction,
                        reason: Reason::Rejected,
                    },
                )
            };
            assert_eq!(
                rig.send(ms, event),
                [Effect::ClosePrompt(id), end, Effect::CancelWake]
            );
        }
    }
}

#[test]
fn ask_without_an_answer_means_no() {
    for direction in Direction::ALL {
        let mut rig = Rig::new(&both("ask"));
        let (id, _) = rig.copy(0, direction, text("a"));
        let end = [
            Effect::ClosePrompt(id),
            Effect::Block {
                id,
                direction,
                reason: Reason::TimedOut,
            },
        ];
        assert_eq!(rig.send(30_000, Event::Tick), end);

        // The tick may come late, so a late "yes" itself must find the timeout.
        let mut rig = Rig::new(&both("ask"));
        let (id, _) = rig.copy(0, direction, text("a"));
        let effects = rig.send(30_000, Event::Approve(id));
        assert_eq!(effects[0], Effect::ClosePrompt(id));
        assert_eq!(blocked(&effects, id), Some(Reason::TimedOut));
        assert_eq!(effects[2..], [Effect::CancelWake]);
    }
}

#[test]
fn delay_releases_when_the_time_is_over() {
    for direction in Direction::ALL {
        let mut rig = Rig::new(&both("delay"));
        let (id, effects) = rig.copy(0, direction, text("a"));
        assert_eq!(
            effects,
            [
                Effect::Hold {
                    id,
                    direction,
                    hold: Hold::Delay
                },
                Effect::WakeAt(Mono(10_000)),
            ]
        );
        assert_eq!(rig.send(9_998, Event::Approve(id)), []);
        assert_eq!(
            rig.send(9_999, Event::Tick),
            [Effect::WakeAt(Mono(10_000))],
            "an early tick asks for the wake-up again"
        );
        assert_eq!(
            rig.send(10_000, Event::Tick),
            [Effect::Allow { id, direction }]
        );
    }
}

/// The delay is over but the tick did not come yet. Each of these still wins.
#[test]
fn a_no_beats_a_delay_that_is_due() {
    type Case = (fn(ItemId, Direction) -> Event, Reason);
    let cases: [Case; 4] = [
        (|id, _| Event::Reject(id), Reason::Rejected),
        (
            |_, direction| Event::Copied {
                direction,
                item: text("b"),
            },
            Reason::Replaced,
        ),
        (|_, _| Event::Pause, Reason::Paused),
        (
            |_, _| Event::ConfigLoaded(both("never").parse()),
            Reason::Default,
        ),
    ];
    for direction in Direction::ALL {
        for (event, reason) in &cases {
            let mut rig = Rig::new(&both("delay"));
            let (id, _) = rig.copy(0, direction, text("a"));
            let effects = rig.send(10_000, event(id, direction));
            assert_eq!(outcome(&effects, id), Outcome::Block(*reason));
        }
    }
}

#[test]
fn manual_waits_for_the_share_and_shares_once() {
    for direction in Direction::ALL {
        let mut rig = Rig::new(&both("manual"));
        let (id, effects) = rig.copy(0, direction, text("a"));
        assert_eq!(
            effects,
            [Effect::Hold {
                id,
                direction,
                hold: Hold::Manual
            }]
        );
        assert_eq!(rig.send(1, Event::Approve(id)), []);
        assert_eq!(rig.send(86_400_000, Event::Tick), []);
        let other = if direction == Direction::Incoming {
            Direction::Outgoing
        } else {
            Direction::Incoming
        };
        assert_eq!(rig.send(86_400_001, Event::Share(other)), []);
        assert_eq!(
            rig.send(86_400_002, Event::Share(direction)),
            [Effect::Allow { id, direction }]
        );
        assert_eq!(rig.send(86_400_003, Event::Share(direction)), []);
    }
}

#[test]
fn a_new_copy_replaces_the_held_one_in_its_direction_only() {
    let mut rig = Rig::new(&both("ask"));
    let (incoming, _) = rig.copy(0, Direction::Incoming, text("a"));
    let (old, _) = rig.copy(1, Direction::Outgoing, text("b"));
    let (new, effects) = rig.copy(2, Direction::Outgoing, text("c"));
    assert_eq!(
        effects[..2],
        [
            Effect::ClosePrompt(old),
            Effect::Block {
                id: old,
                direction: Direction::Outgoing,
                reason: Reason::Replaced
            },
        ]
    );
    assert_eq!(rig.send(3, Event::Approve(old)), [], "a late answer");
    assert!(allowed(&rig.send(4, Event::Approve(new)), new));
    assert!(allowed(&rig.send(5, Event::Approve(incoming)), incoming));
}

#[test]
fn rule_conditions() {
    let item = |kind, size| Item {
        kind: Some(kind),
        size: Some(size),
        ..text("order 1234")
    };
    // rule, item, direction, matches
    let table = [
        (
            "kind = \"link\"",
            item(Kind::Link, 1),
            Direction::Incoming,
            true,
        ),
        (
            "kind = \"link\"",
            item(Kind::Text, 1),
            Direction::Incoming,
            false,
        ),
        (
            "direction = \"incoming\"",
            item(Kind::Text, 1),
            Direction::Incoming,
            true,
        ),
        (
            "direction = \"incoming\"",
            item(Kind::Text, 1),
            Direction::Outgoing,
            false,
        ),
        (
            "min_bytes = 10",
            item(Kind::File, 10),
            Direction::Outgoing,
            true,
        ),
        (
            "min_bytes = 10",
            item(Kind::File, 9),
            Direction::Outgoing,
            false,
        ),
        (
            "max_bytes = 10",
            item(Kind::File, 10),
            Direction::Outgoing,
            true,
        ),
        (
            "max_bytes = 10",
            item(Kind::File, 11),
            Direction::Outgoing,
            false,
        ),
        (
            "pattern = '\\d{4}'",
            item(Kind::Text, 1),
            Direction::Incoming,
            true,
        ),
        (
            "pattern = '^\\d{4}'",
            item(Kind::Text, 1),
            Direction::Incoming,
            false,
        ),
        (
            "pattern = '\\d{4}'",
            item(Kind::Image, 1),
            Direction::Incoming,
            false,
        ),
        (
            "direction = \"outgoing\"\napp = \"COM.example.Editor\"",
            item(Kind::Text, 1),
            Direction::Outgoing,
            true,
        ),
        (
            "direction = \"outgoing\"\napp = \"com.example\"",
            item(Kind::Text, 1),
            Direction::Outgoing,
            false,
        ),
        (
            "kind = \"text\"\nmin_bytes = 10",
            item(Kind::Text, 9),
            Direction::Outgoing,
            false,
        ),
        (
            "kind = \"text\"\nmin_bytes = 10",
            item(Kind::Text, 10),
            Direction::Outgoing,
            true,
        ),
    ];
    for (rule, item, direction, matches) in table {
        let mut rig = Rig::new(&format!(
            "{}[[rules]]\n{rule}\npolicy = \"never\"\n",
            both("always")
        ));
        let (id, effects) = rig.copy(0, direction, item);
        let expected = if matches {
            Outcome::Block(Reason::Rule(0))
        } else {
            Outcome::Allow
        };
        assert_eq!(outcome(&effects, id), expected, "{rule}");
    }
}

/// A rule that needs an unknown fact holds the item. No later rule, window or
/// default decides in its place.
#[test]
fn an_unknown_fact_holds_the_item() {
    let nothing = Item {
        marking: Marking::Unmarked,
        ..Item::default()
    };
    let image = Item {
        kind: Some(Kind::Image),
        ..nothing.clone()
    };
    let table = [
        (
            "min_bytes = 10",
            &nothing,
            Outcome::Hold(Hold::NeedsFact(Fact::Size)),
        ),
        (
            "kind = \"text\"",
            &nothing,
            Outcome::Hold(Hold::NeedsFact(Fact::Kind)),
        ),
        (
            "pattern = 'x'",
            &nothing,
            Outcome::Hold(Hold::NeedsFact(Fact::Text)),
        ),
        (
            "direction = \"outgoing\"\napp = \"a.b\"",
            &nothing,
            Outcome::Hold(Hold::NeedsFact(Fact::App)),
        ),
        // A known fact that does not fit settles the rule.
        ("pattern = 'x'", &image, Outcome::Allow),
        ("kind = \"text\"\nmin_bytes = 10", &image, Outcome::Allow),
        (
            "direction = \"incoming\"\nmin_bytes = 10",
            &nothing,
            Outcome::Allow,
        ),
    ];
    for (rule, item, expected) in table {
        for policy in DEFAULTS {
            let mut rig = Rig::new(&format!(
                "{}[[rules]]\n{rule}\npolicy = \"{policy}\"\n[[rules]]\ndirection = \"outgoing\"\npolicy = \"always\"\n",
                both("always")
            ));
            rig.open(0, Direction::Outgoing, 60);
            let (id, effects) = rig.copy(1, Direction::Outgoing, item.clone());
            assert_eq!(outcome(&effects, id), expected, "{rule} {policy}");
            if expected != Outcome::Allow {
                for event in [
                    Event::Approve(id),
                    Event::Share(Direction::Outgoing),
                    Event::Tick,
                ] {
                    assert_eq!(outcome(&rig.send(3_000_000, event), id), Outcome::Nothing);
                }
            }
        }
    }
}

#[test]
fn facts_that_arrive_later_decide() {
    let toml = format!(
        "{}[[rules]]\npattern = 'secret'\npolicy = \"never\"\n",
        both("always")
    );
    for (content, expected) in [
        ("a secret", Outcome::Block(Reason::Rule(0))),
        ("harmless", Outcome::Allow),
    ] {
        let mut rig = Rig::new(&toml);
        let (id, effects) = rig.copy(0, Direction::Incoming, Item::default());
        assert_eq!(
            outcome(&effects, id),
            Outcome::Hold(Hold::NeedsFact(Fact::Marking))
        );

        let types = Item {
            marking: Marking::Unmarked,
            kind: Some(Kind::Text),
            ..Item::default()
        };
        let effects = rig.send(1, Event::Described { id, item: types });
        assert_eq!(
            outcome(&effects, id),
            Outcome::Hold(Hold::NeedsFact(Fact::Text))
        );

        let content = Item {
            text: Some(ClipText::new(content)),
            ..Item::default()
        };
        let effects = rig.send(2, Event::Described { id, item: content });
        assert_eq!(outcome(&effects, id), expected);
    }
}

#[test]
fn a_mark_found_during_the_prompt_blocks() {
    let mut rig = Rig::new(&both("ask"));
    let (id, _) = rig.copy(0, Direction::Outgoing, text("a"));
    let same = rig.send(
        1,
        Event::Described {
            id,
            item: text("a"),
        },
    );
    assert_eq!(same, [], "nothing new, so the prompt and its deadline stay");

    let marked = Item {
        marking: Marking::Concealed,
        ..Item::default()
    };
    let effects = rig.send(2, Event::Described { id, item: marked });
    assert_eq!(effects[0], Effect::ClosePrompt(id));
    assert_eq!(blocked(&effects, id), Some(Reason::Protected));
}

#[test]
fn a_mark_does_not_go_away() {
    let mut rig = Rig::new("incoming = \"always\"\noutgoing = \"ask\"\nallow_concealed = true\n");
    let marked = Item {
        marking: Marking::Concealed,
        ..text("a")
    };
    let (id, _) = rig.copy(0, Direction::Outgoing, marked);
    rig.send(
        1,
        Event::Described {
            id,
            item: text("a"),
        },
    );
    let effects = rig.send(2, Event::ConfigLoaded(both("ask").parse()));
    assert_eq!(blocked(&effects, id), Some(Reason::Protected));
}

#[test]
fn pause_drops_held_items_and_resume_starts_again() {
    let mut rig = Rig::new(&both("manual"));
    assert_eq!(rig.start, [Effect::Enforce]);
    let direction = Direction::Outgoing;
    let (id, _) = rig.copy(0, direction, text("a"));
    assert_eq!(
        rig.send(1, Event::Pause),
        [
            Effect::Block {
                id,
                direction,
                reason: Reason::Paused
            },
            Effect::Suspend
        ]
    );
    assert!(rig.engine.is_paused());
    assert_eq!(rig.send(2, Event::Pause), []);
    assert_eq!(rig.send(3, Event::Share(direction)), []);
    assert_eq!(rig.send(4, Event::Resume), [Effect::Enforce]);
    assert_eq!(rig.send(5, Event::Resume), []);
    assert_eq!(
        rig.send(6, Event::Share(direction)),
        [],
        "the old item is gone"
    );
    let (new, _) = rig.copy(7, direction, text("b"));
    assert!(new > id);
}

#[test]
fn a_changed_configuration_never_releases_a_held_item() {
    for old in ["ask", "delay", "manual"] {
        for new in DEFAULTS {
            let mut rig = Rig::new(&both(old));
            let (id, _) = rig.copy(0, Direction::Incoming, text("a"));
            let effects = rig.send(1, Event::ConfigLoaded(both(new).parse()));
            let expected = match new {
                _ if new == old => Outcome::Nothing,
                "never" => Outcome::Block(Reason::Default),
                _ => Outcome::Block(Reason::ConfigChanged),
            };
            assert_eq!(outcome(&effects, id), expected, "{old} to {new}");
        }
    }
}

#[test]
fn an_invalid_configuration_keeps_the_last_valid_one() {
    let mut rig = Rig::new("incoming = \"always\"\noutgoing = \"never\"\n");
    let error = "incoming = \"always\"\n".parse::<Config>().unwrap_err();
    assert_eq!(
        rig.send(0, Event::ConfigLoaded(Err(error.clone()))),
        [Effect::ShowConfigError(error)]
    );
    let (id, effects) = rig.copy(1, Direction::Outgoing, text("a"));
    assert_eq!(outcome(&effects, id), Outcome::Block(Reason::Default));
    let (id, effects) = rig.copy(2, Direction::Incoming, text("a"));
    assert_eq!(outcome(&effects, id), Outcome::Allow);
    assert_eq!(
        rig.send(3, Event::ConfigLoaded(both("always").parse())),
        [Effect::ClearConfigError]
    );
}

#[test]
fn without_a_valid_configuration_nothing_crosses() {
    let mut rig = Rig::restore(Err(ConfigError::Missing), PerDirection::default(), at(0));
    assert_eq!(
        rig.start,
        [
            Effect::Enforce,
            Effect::ShowConfigError(ConfigError::Missing)
        ]
    );
    for direction in Direction::ALL {
        rig.open(0, direction, 5);
        let (id, effects) = rig.copy(1, direction, text("a"));
        assert_eq!(outcome(&effects, id), Outcome::Block(Reason::NoConfig));
    }
}

#[test]
fn debug_output_hides_the_content() {
    let toml = format!(
        "{}[[rules]]\npattern = 'x'\npolicy = \"never\"\n",
        both("ask")
    );
    let mut rig = Rig::new(&toml);
    let item = Item {
        app: Some(AppId::new(SECRET)),
        ..text(SECRET)
    };
    let event = Event::Copied {
        direction: Direction::Outgoing,
        item,
    };
    let shown = format!(
        "{event:?} {:?} {:?}",
        rig.engine.handle(at(0), event.clone()),
        rig.engine
    );
    assert!(shown.contains("ShowPrompt"));
    assert!(!shown.contains(SECRET));
}

/// A waiting copy may not be decided by a configuration that came after it,
/// also when the missing fact arrives later.
#[test]
fn a_changed_configuration_drops_a_copy_that_waits_for_a_fact() {
    let base = "outgoing = \"never\"\n";
    let never = "[[rules]]\nkind = \"text\"\npolicy = \"never\"\n";
    let always = "[[rules]]\nkind = \"text\"\npolicy = \"always\"\n";
    let image = "[[rules]]\nkind = \"image\"\npolicy = \"never\"\n";
    let outgoing = "[[rules]]\ndirection = \"outgoing\"\npolicy = \"always\"\n";
    let file = |incoming: &str, rest: &str| format!("incoming = \"{incoming}\"\n{base}{rest}");
    let unmarked = Item {
        marking: Marking::Unmarked,
        ..Item::default()
    };
    let nothing = Item::default();

    // name, what is known, before, after, does it keep waiting
    let table = [
        (
            "rule policy",
            &unmarked,
            file("never", never),
            file("never", always),
            false,
        ),
        (
            "rule condition",
            &unmarked,
            file("never", image),
            file("never", always),
            false,
        ),
        (
            "default",
            &unmarked,
            file("never", image),
            file("always", image),
            false,
        ),
        (
            "default, mark unknown",
            &nothing,
            file("never", ""),
            file("always", ""),
            false,
        ),
        (
            "rule, mark unknown",
            &nothing,
            file("never", ""),
            file("never", always),
            false,
        ),
        (
            "protection off",
            &nothing,
            file("always", ""),
            file("always", "allow_concealed = true\n"),
            false,
        ),
        (
            "insertion",
            &unmarked,
            file("never", never),
            file("never", &format!("{always}{never}")),
            false,
        ),
        (
            "removal",
            &unmarked,
            file("always", &format!("{image}{never}")),
            file("always", image),
            false,
        ),
        (
            "reorder",
            &unmarked,
            file("never", &format!("{never}{always}")),
            file("never", &format!("{always}{never}")),
            false,
        ),
        (
            "nothing",
            &unmarked,
            file("always", image),
            file("always", image),
            true,
        ),
        (
            "other direction",
            &unmarked,
            file("always", image),
            file("always", &format!("{outgoing}{image}")),
            true,
        ),
        (
            "a rule for both directions now",
            &unmarked,
            file(
                "always",
                &image.replace("]]", "]]\ndirection = \"incoming\""),
            ),
            file("always", image),
            true,
        ),
        (
            "a time",
            &unmarked,
            file("always", image),
            file("always", &format!("delay_seconds = 9\n{image}")),
            true,
        ),
    ];
    for (name, item, before, after, stays) in table {
        let mut rig = Rig::new(&before);
        let (id, effects) = rig.copy(0, Direction::Incoming, item.clone());
        assert!(
            matches!(held(&effects, id), Some(Hold::NeedsFact(_))),
            "{name}"
        );
        let effects = rig.send(1, Event::ConfigLoaded(after.parse()));
        let expected = if stays {
            Outcome::Nothing
        } else {
            Outcome::Block(Reason::ConfigChanged)
        };
        assert_eq!(outcome(&effects, id), expected, "{name}");
        let effects = rig.send(
            2,
            Event::Described {
                id,
                item: text("a"),
            },
        );
        assert_eq!(allowed(&effects, id), stays, "{name}");
    }
}

/// The same for a copy that waits for the user: a new rule may not decide it
/// when a later fact changes what is known.
#[test]
fn a_new_rule_does_not_release_a_copy_that_waits_for_the_user() {
    for policy in ["ask", "manual"] {
        let mut rig = Rig::new(&both(policy));
        let (id, _) = rig.copy(0, Direction::Incoming, text("a"));
        let after = format!(
            "{}[[rules]]\nkind = \"link\"\npolicy = \"always\"\n",
            both(policy)
        );
        rig.send(1, Event::ConfigLoaded(after.parse()));
        let item = Item {
            kind: Some(Kind::Link),
            ..text("a")
        };
        let effects = rig.send(2, Event::Described { id, item });
        assert!(!allowed(&effects, id), "{policy}");
    }
}

#[test]
fn a_pattern_needs_a_known_kind() {
    let toml = format!(
        "{}[[rules]]\npattern = '1234'\npolicy = \"always\"\n",
        both("never")
    );
    let unknown = |content| Item {
        kind: None,
        ..text(content)
    };
    let direction = Direction::Incoming;

    let mut rig = Rig::new(&toml);
    let (id, effects) = rig.copy(0, direction, unknown("1234"));
    assert_eq!(
        outcome(&effects, id),
        Outcome::Hold(Hold::NeedsFact(Fact::Kind))
    );
    let item = Item {
        kind: Some(Kind::Image),
        ..Item::default()
    };
    let effects = rig.send(1, Event::Described { id, item });
    assert_eq!(outcome(&effects, id), Outcome::Block(Reason::Default));

    // Text that does not fit settles the rule, whatever the kind is.
    let (id, effects) = rig.copy(2, direction, unknown("12"));
    assert_eq!(outcome(&effects, id), Outcome::Block(Reason::Default));
}

#[test]
fn ids_are_unique_in_the_process() {
    let mut first = Rig::new(&both("manual"));
    let mut second = Rig::new(&both("manual"));
    let mut seen = std::collections::HashSet::new();
    for rig in [&mut first, &mut second] {
        assert!(seen.insert(rig.copy(0, Direction::Incoming, text("a")).0));
    }
}

/// The times of the configuration that was in use when the copy was made count,
/// also when the missing fact arrives after a change.
#[test]
fn a_copy_that_waits_for_a_fact_keeps_its_times() {
    for (policy, key) in [("delay", "delay_seconds"), ("ask", "ask_timeout_seconds")] {
        for (old, new) in [(10, 1), (1, 10)] {
            let file = |seconds: u64| format!("{}{key} = {seconds}\n", both(policy));
            let mut rig = Rig::new(&file(old));
            let (id, _) = rig.copy(0, Direction::Incoming, Item::default());
            let effects = rig.send(1, Event::ConfigLoaded(file(new).parse()));
            assert_eq!(effects, []);
            let effects = rig.send(
                500,
                Event::Described {
                    id,
                    item: text("a"),
                },
            );
            let due = Mono(500 + old * 1_000);
            assert!(
                effects.contains(&Effect::WakeAt(due)),
                "{policy}: {effects:?}"
            );

            // The next copy gets the new time.
            let (_, effects) = rig.copy(600, Direction::Incoming, text("b"));
            let due = Mono(600 + new * 1_000);
            assert!(
                effects.contains(&Effect::WakeAt(due)),
                "{policy}: {effects:?}"
            );
        }
    }
}
