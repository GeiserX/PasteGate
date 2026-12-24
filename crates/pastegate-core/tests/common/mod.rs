#![allow(dead_code, reason = "each test file uses a part")]

use pastegate_core::*;

pub const SECRET: &str = "hunter2-clipboard-secret";
pub const BASE: u64 = 1_800_000_000_000;
pub const BOOT: BootId = BootId(0x94e7_239c);

pub fn config(text: &str) -> Config {
    text.parse().expect("valid test configuration")
}

/// Both clocks, `ms` after the start of the test.
pub fn at(ms: u64) -> Now {
    Now {
        wall: Wall(BASE + ms),
        mono: Mono(ms),
    }
}

/// A plain text copy with every fact known.
pub fn text(content: &str) -> Item {
    Item {
        marking: Marking::Unmarked,
        kind: Some(Kind::Text),
        size: Some(content.len() as u64),
        text: Some(ClipText::new(content)),
        app: Some(AppId::new("com.example.editor")),
    }
}

pub struct Rig {
    pub engine: Engine,
    pub start: Vec<Effect>,
}

impl Rig {
    pub fn new(toml: &str) -> Self {
        Self::restore(toml.parse(), PerDirection::default(), at(0))
    }

    pub fn restore(
        config: Result<Config, ConfigError>,
        windows: PerDirection<Option<Window>>,
        now: Now,
    ) -> Self {
        let (engine, start) = Engine::start(config, windows, now, BOOT);
        Self { engine, start }
    }

    pub fn send(&mut self, ms: u64, event: Event) -> Vec<Effect> {
        self.engine.handle(at(ms), event)
    }

    pub fn copy(&mut self, ms: u64, direction: Direction, item: Item) -> (ItemId, Vec<Effect>) {
        let effects = self.send(ms, Event::Copied { direction, item });
        let id = effects
            .iter()
            .filter_map(item_of)
            .max()
            .expect("a copy gets an id");
        (id, effects)
    }

    pub fn open(&mut self, ms: u64, direction: Direction, minutes: u64) -> Vec<Effect> {
        let length = WindowLength::from_minutes(minutes).expect("valid length");
        self.send(ms, Event::OpenWindow { direction, length })
    }
}

pub fn item_of(effect: &Effect) -> Option<ItemId> {
    match effect {
        Effect::Allow { id, .. }
        | Effect::Block { id, .. }
        | Effect::Hold { id, .. }
        | Effect::ShowPrompt { id, .. }
        | Effect::ClosePrompt(id) => Some(*id),
        _ => None,
    }
}

pub fn allowed(effects: &[Effect], id: ItemId) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Allow { id: got, .. } if *got == id))
}

pub fn blocked(effects: &[Effect], id: ItemId) -> Option<Reason> {
    effects.iter().find_map(|effect| match effect {
        Effect::Block {
            id: got, reason, ..
        } if *got == id => Some(*reason),
        _ => None,
    })
}

pub fn held(effects: &[Effect], id: ItemId) -> Option<Hold> {
    effects.iter().find_map(|effect| match effect {
        Effect::Hold { id: got, hold, .. } if *got == id => Some(*hold),
        _ => None,
    })
}

/// The decision about one item, in one value for tables.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Allow,
    Block(Reason),
    Hold(Hold),
    Nothing,
}

pub fn outcome(effects: &[Effect], id: ItemId) -> Outcome {
    if allowed(effects, id) {
        Outcome::Allow
    } else if let Some(reason) = blocked(effects, id) {
        Outcome::Block(reason)
    } else if let Some(hold) = held(effects, id) {
        Outcome::Hold(hold)
    } else {
        Outcome::Nothing
    }
}
