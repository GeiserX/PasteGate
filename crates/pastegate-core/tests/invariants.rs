//! Random event sequences against the promises that must always hold.

mod common;

use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use common::*;
use pastegate_core::*;
use proptest::{collection::vec, prelude::*, sample::select};

/// An event without the ids, which exist only while the sequence runs.
#[derive(Debug, Clone)]
enum Step {
    Copy(Direction, Item),
    Find(Direction, Item),
    /// About the nth-last item: 0 is the newest.
    Describe(usize, Item),
    Approve(usize),
    Reject(usize),
    Share(Direction),
    Tick,
    Pause,
    Resume,
    Open(Direction, u64),
    Close(Direction),
    Config(usize),
}

const CONFIGS: [&str; 7] = [
    "incoming = \"ask\"\noutgoing = \"delay\"\n",
    "incoming = \"manual\"\noutgoing = \"ask\"\n",
    "incoming = \"always\"\noutgoing = \"never\"\n",
    "incoming = \"delay\"\noutgoing = \"manual\"\nallow_concealed = true\n",
    "incoming = \"ask\"\noutgoing = \"ask\"\n[[rules]]\npattern = 'secret'\npolicy = \"always\"\n",
    "incoming = \"always\"\noutgoing = \"always\"\n[[rules]]\nmin_bytes = 5\npolicy = \"delay\"\n",
    "not valid",
];

type Loaded = Result<Config, ConfigError>;

/// Parsed once, because every case uses them.
static LOADED: LazyLock<Vec<Loaded>> =
    LazyLock::new(|| CONFIGS.iter().map(|text| text.parse()).collect());

fn direction() -> impl Strategy<Value = Direction> {
    select(&Direction::ALL[..])
}

fn item() -> impl Strategy<Value = Item> {
    (
        select(vec![
            Marking::Unmarked,
            Marking::Unmarked,
            Marking::Unmarked,
            Marking::Unknown,
            Marking::Concealed,
        ]),
        select(vec![None, Some(Kind::Text), Some(Kind::Image)]),
        select(vec![None, Some(1), Some(100)]),
        any::<bool>(),
    )
        .prop_map(|(marking, kind, size, has_text)| Item {
            marking,
            kind,
            size,
            text: has_text.then(|| ClipText::new(SECRET)),
            app: has_text.then(|| AppId::new(SECRET)),
        })
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => (direction(), item()).prop_map(|(direction, item)| Step::Copy(direction, item)),
        1 => (direction(), item()).prop_map(|(direction, item)| Step::Find(direction, item)),
        3 => (0..4usize, item()).prop_map(|(back, item)| Step::Describe(back, item)),
        4 => (0..4usize).prop_map(Step::Approve),
        1 => (0..4usize).prop_map(Step::Reject),
        3 => direction().prop_map(Step::Share),
        3 => Just(Step::Tick),
        1 => Just(Step::Pause),
        2 => Just(Step::Resume),
        1 => (direction(), 1..30u64).prop_map(|(direction, minutes)| Step::Open(direction, minutes)),
        1 => direction().prop_map(Step::Close),
        1 => (0..CONFIGS.len()).prop_map(Step::Config),
    ]
}

/// Steps, each with the steady time that passed and a jump of the wall clock.
fn steps() -> impl Strategy<Value = Vec<(u64, i64, Step)>> {
    let jump = prop_oneof![9 => Just(0i64), 1 => -7_200_000..7_200_000i64];
    vec((prop_oneof![0..500u64, 0..40_000u64], jump, step()), 1..60)
}

struct Run {
    engine: Engine,
    now: Now,
    ids: Vec<ItemId>,
}

impl Run {
    fn new(config: Loaded) -> Self {
        let engine = Engine::start(config, PerDirection::default(), at(0), BOOT).0;
        Self {
            engine,
            now: at(0),
            ids: Vec::new(),
        }
    }

    fn event(&self, step: Step) -> Option<Event> {
        let nth = |back: usize| self.ids.iter().rev().nth(back).copied();
        Some(match step {
            Step::Copy(direction, item) => Event::Copied { direction, item },
            Step::Find(direction, item) => Event::Found { direction, item },
            Step::Describe(back, item) => Event::Described {
                id: nth(back)?,
                item,
            },
            Step::Approve(back) => Event::Approve(nth(back)?),
            Step::Reject(back) => Event::Reject(nth(back)?),
            Step::Share(direction) => Event::Share(direction),
            Step::Tick => Event::Tick,
            Step::Pause => Event::Pause,
            Step::Resume => Event::Resume,
            Step::Open(direction, minutes) => Event::OpenWindow {
                direction,
                length: WindowLength::from_minutes(minutes)?,
            },
            Step::Close(direction) => Event::CloseWindow(direction),
            Step::Config(index) => Event::ConfigLoaded(LOADED[index].clone()),
        })
    }

    /// The effects with the place of each item in place of its id, because two
    /// engines never give the same id.
    fn shape(&self, effects: &[Effect]) -> String {
        let shown = format!("{effects:?}");
        self.ids
            .iter()
            .enumerate()
            .fold(shown, |shown, (place, id)| {
                shown.replace(&format!("{id:?}"), &format!("item {place}"))
            })
    }

    fn take(&mut self, (passed, jump, step): (u64, i64, Step)) -> Vec<Effect> {
        self.now.mono.0 += passed;
        self.now.wall.0 = (self.now.wall.0 + passed).saturating_add_signed(jump);
        let Some(event) = self.event(step) else {
            return Vec::new();
        };
        let effects = self.engine.handle(self.now, event);
        for id in effects.iter().filter_map(item_of) {
            if !self.ids.contains(&id) {
                self.ids.push(id);
            }
        }
        effects
    }
}

fn direction_allowed(effects: &[Effect], wanted: Direction) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Allow { direction, .. } if *direction == wanted))
}

/// A configuration that the tests can change piece by piece.
#[derive(Debug, Clone, PartialEq)]
struct Spec {
    defaults: PerDirection<&'static str>,
    allow_concealed: bool,
    delay: u64,
    /// Direction, other conditions, policy.
    rules: Vec<(Option<Direction>, &'static str, &'static str)>,
}

impl Spec {
    fn load(&self) -> Loaded {
        let mut text = format!(
            "incoming = \"{}\"\noutgoing = \"{}\"\nallow_concealed = {}\ndelay_seconds = {}\n",
            self.defaults.incoming, self.defaults.outgoing, self.allow_concealed, self.delay
        );
        for (direction, conditions, policy) in &self.rules {
            text += "[[rules]]\n";
            if let Some(direction) = direction {
                text += &format!(
                    "direction = \"{}\"\n",
                    format!("{direction:?}").to_lowercase()
                );
            }
            text += &format!("{conditions}\npolicy = \"{policy}\"\n");
        }
        text.parse()
    }

    /// Everything that can decide a copy in this direction.
    fn deciding(&self, direction: Direction) -> impl PartialEq + use<> {
        let rules: Vec<_> = self
            .rules
            .iter()
            .filter(|(wanted, ..)| wanted.is_none_or(|wanted| wanted == direction))
            .map(|(_, conditions, policy)| (*conditions, *policy))
            .collect();
        (*self.defaults.get(direction), self.allow_concealed, rules)
    }
}

fn policy() -> impl Strategy<Value = &'static str> {
    select(vec!["always", "never", "ask", "delay", "manual"])
}

fn rule() -> impl Strategy<Value = (Option<Direction>, &'static str, &'static str)> {
    let conditions = select(vec![
        "kind = 'text'",
        "kind = 'image'",
        "min_bytes = 50",
        "max_bytes = 50",
        "pattern = 'secret'",
        "pattern = 'other'",
        "kind = 'link'\npattern = 'secret'",
        "pattern = 'secret'\nmin_bytes = 50",
    ]);
    (
        select(vec![
            None,
            Some(Direction::Incoming),
            Some(Direction::Outgoing),
        ]),
        conditions,
        policy(),
    )
}

fn spec() -> impl Strategy<Value = Spec> {
    (
        policy(),
        policy(),
        any::<bool>(),
        1..9u64,
        vec(rule(), 0..4),
    )
        .prop_map(|(incoming, outgoing, allow_concealed, delay, rules)| Spec {
            defaults: PerDirection { incoming, outgoing },
            allow_concealed,
            delay,
            rules,
        })
}

/// The same configuration with one change, which may do nothing.
fn changed(spec: Spec) -> impl Strategy<Value = Spec> {
    (0..9usize, 0..4usize, rule(), policy()).prop_map(move |(change, place, rule, policy)| {
        let mut spec = spec.clone();
        let place = place.min(spec.rules.len());
        match change {
            0 => spec.defaults.incoming = policy,
            1 => spec.defaults.outgoing = policy,
            2 => spec.allow_concealed ^= true,
            3 => spec.delay += 1,
            4 => spec.rules.insert(place, rule),
            5 => spec.rules.truncate(place),
            6 => spec.rules.reverse(),
            7 => {
                if let Some(old) = spec.rules.get_mut(place) {
                    old.2 = policy;
                }
            }
            _ => {
                if let Some(old) = spec.rules.get_mut(place) {
                    *old = rule;
                }
            }
        }
        spec
    })
}

/// An item with every fact, and the same item with some of them missing.
fn partly_known() -> impl Strategy<Value = (Item, Item)> {
    (
        select(vec![
            Marking::Unmarked,
            Marking::Unmarked,
            Marking::Concealed,
            Marking::Transient,
        ]),
        select(vec![
            Kind::Text,
            Kind::Link,
            Kind::Image,
            Kind::File,
            Kind::Other,
        ]),
        select(vec![1u64, 100]),
        select(vec!["a secret", "another"]),
        any::<[bool; 4]>(),
    )
        .prop_map(|(marking, kind, size, content, known)| {
            let full = Item {
                marking,
                kind: Some(kind),
                size: Some(size),
                ..text(content)
            };
            let part = Item {
                marking: if known[0] { marking } else { Marking::Unknown },
                kind: full.kind.filter(|_| known[1]),
                size: full.size.filter(|_| known[2]),
                text: full.text.clone().filter(|_| known[3]),
                app: None,
            };
            (full, part)
        })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 1_000, failure_persistence: None, ..ProptestConfig::default() })]

    /// `never` as the default holds against everything but a rule, a window or
    /// another configuration.
    #[test]
    fn default_never_does_not_release(steps in steps(), closed in direction()) {
        let other = "incoming = \"ask\"\noutgoing = \"ask\"\n";
        let key = if closed == Direction::Incoming { "incoming" } else { "outgoing" };
        let mut run = Run::new(other.replace(&format!("{key} = \"ask\""), &format!("{key} = \"never\"")).parse());
        for step in steps {
            match step.2 {
                Step::Open(direction, _) if direction == closed => continue,
                Step::Config(index) if LOADED[index].is_ok() => continue,
                _ => {}
            }
            prop_assert!(!direction_allowed(&run.take(step), closed));
        }
    }

    /// `never` in a rule holds against a window too.
    #[test]
    fn rule_never_does_not_release(steps in steps(), closed in direction()) {
        let key = format!("{closed:?}").to_lowercase();
        let mut run = Run::new(format!(
            "incoming = \"always\"\noutgoing = \"always\"\nallow_concealed = true\n\
             [[rules]]\ndirection = \"{key}\"\npolicy = \"never\"\n"
        ).parse());
        for step in steps {
            if matches!(step.2, Step::Config(index) if LOADED[index].is_ok()) {
                continue;
            }
            prop_assert!(!direction_allowed(&run.take(step), closed));
        }
    }

    /// An item is released at most once, and an `Allow` or a `Block` is the
    /// last thing said about it. Debug output never shows the content.
    #[test]
    fn released_at_most_once(steps in steps(), config in 0..CONFIGS.len()) {
        let mut run = Run::new(LOADED[config].clone());
        let mut ended = HashSet::new();
        let mut prompts = HashMap::new();
        for step in steps {
            let effects = run.take(step);
            for effect in &effects {
                if let Some(id) = item_of(effect) {
                    prop_assert!(!ended.contains(&id), "{effect:?} after the end");
                    match effect {
                        Effect::Allow { .. } | Effect::Block { .. } => {
                            ended.insert(id);
                            prop_assert_ne!(prompts.get(&id), Some(&true), "prompt left open");
                        }
                        Effect::ShowPrompt { .. } => {
                            prompts.insert(id, true);
                        }
                        Effect::ClosePrompt(_) => {
                            prop_assert_eq!(prompts.insert(id, false), Some(true));
                        }
                        _ => {}
                    }
                }
            }
            let shown = format!("{effects:?}{:?}", run.engine);
            prop_assert!(!shown.contains(SECRET));
        }
    }

    /// An answer about an item that is over gives no effect, and the engine
    /// goes on exactly as if the answer had never come.
    #[test]
    fn a_stale_answer_has_no_effect(
        before in steps(),
        after in steps(),
        config in 0..CONFIGS.len(),
        late in item(),
    ) {
        let mut run = Run::new(LOADED[config].clone());
        let mut undisturbed = Run::new(LOADED[config].clone());
        let mut over = Vec::new();
        // A step without a target moves only the clock. The last tick tells the
        // engine, so that no deadline is open when the late answers come.
        for step in before.into_iter().chain([(0, 0, Step::Tick)]) {
            undisturbed.take(step.clone());
            over.extend(run.take(step).iter().filter_map(|effect| match effect {
                Effect::Allow { id, .. } | Effect::Block { id, .. } => Some(*id),
                _ => None,
            }));
        }
        for id in over {
            for event in [
                Event::Approve(id),
                Event::Reject(id),
                Event::Described { id, item: late.clone() },
            ] {
                prop_assert_eq!(run.engine.handle(run.now, event), []);
            }
        }
        for step in after {
            let (left, right) = (run.take(step.clone()), undisturbed.take(step));
            prop_assert_eq!(run.shape(&left), undisturbed.shape(&right));
        }
    }

    /// A decision made with missing facts is the decision that all the facts
    /// give. Otherwise the item waits, and the facts then decide it.
    #[test]
    fn a_missing_fact_never_decides(
        spec in spec(),
        (full, part) in partly_known(),
        direction in direction(),
        window in any::<bool>(),
    ) {
        let decide = |item: &Item| {
            let mut rig = Rig::restore(spec.load(), PerDirection::default(), at(0));
            if window {
                rig.open(0, direction, 5);
            }
            let (id, effects) = rig.copy(1, direction, item.clone());
            (rig, id, outcome(&effects, id))
        };
        let expected = decide(&full).2;
        let (mut rig, id, got) = decide(&part);
        if matches!(got, Outcome::Hold(Hold::NeedsFact(_))) {
            let effects = rig.send(2, Event::Described { id, item: full });
            prop_assert_eq!(outcome(&effects, id), expected);
        } else {
            prop_assert_eq!(got, expected);
        }
    }

    /// A waiting copy never crosses under a configuration that decides it in
    /// another way than the one it was copied under, whatever comes later.
    #[test]
    fn a_configuration_change_never_releases(
        (before, after) in spec().prop_flat_map(|spec| (Just(spec.clone()), changed(spec))),
        (full, part) in partly_known(),
        direction in direction(),
    ) {
        let mut rig = Rig::restore(before.load(), PerDirection::default(), at(0));
        let (id, effects) = rig.copy(0, direction, part);
        prop_assume!(matches!(outcome(&effects, id), Outcome::Hold(_)));
        let effects = rig.send(1, Event::ConfigLoaded(after.load()));
        if before.deciding(direction) == after.deciding(direction) {
            prop_assert_eq!(effects, []);
        } else {
            prop_assert!(!allowed(&effects, id));
            for event in [
                Event::Described { id, item: full },
                Event::Approve(id),
                Event::Share(direction),
                Event::Tick,
            ] {
                let effects = rig.send(100_000, event);
                prop_assert!(!allowed(&effects, id));
            }
        }
    }
}
