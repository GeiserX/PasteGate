use std::time::Duration;

use crate::{
    config::{Config, ConfigError, Policy},
    item::{AppId, Direction, Fact, Item, ItemId, Kind, Marking, PerDirection},
    rules::Match,
    time::{BootId, Mono, Now, RunningWindow, Window, WindowLength, next_serial},
};

/// Something that happened.
#[derive(Debug, Clone)]
pub enum Event {
    /// Someone copied something: on this Mac for `Outgoing`, on another device
    /// for `Incoming`. The effects carry the id the item got. A copy that
    /// PasteGate itself put on the clipboard is not an event.
    Copied {
        /// Which way it wants to travel.
        direction: Direction,
        /// What is known so far.
        item: Item,
    },
    /// What was already on the clipboard when [`Effect::Enforce`] came. Nobody
    /// knows when it was copied, so no timed window covers it. Everything else
    /// is as for `Copied`.
    Found {
        /// Which way it wants to travel.
        direction: Direction,
        /// What is known so far.
        item: Item,
    },
    /// More is known about an item that is held.
    Described {
        /// The item.
        id: ItemId,
        /// The new facts. Unknown fields keep the earlier fact.
        item: Item,
    },
    /// The user said yes to the prompt.
    Approve(ItemId),
    /// The user said no to the prompt, or cancelled any other wait.
    Reject(ItemId),
    /// The user pressed the hotkey or the menu item, or ran the command.
    Share(Direction),
    /// The time from [`Effect::WakeAt`] came, the Mac woke up, or the system
    /// clock changed. An extra tick is harmless.
    Tick,
    /// The user paused PasteGate.
    Pause,
    /// The user resumed PasteGate.
    Resume,
    /// The user opened a timed window. It replaces an earlier one.
    OpenWindow {
        /// The direction to open.
        direction: Direction,
        /// For how long.
        length: WindowLength,
    },
    /// The user ended a timed window early.
    CloseWindow(Direction),
    /// The configuration file was read again.
    ConfigLoaded(Result<Config, ConfigError>),
}

/// Something the caller must do, in the given order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Let the item cross. Sent at most once for an item, and then nothing more.
    Allow {
        /// The item.
        id: ItemId,
        /// Its direction.
        direction: Direction,
    },
    /// The item does not cross. Drop whatever is kept for it. Sent at most once
    /// for an item, and then nothing more.
    Block {
        /// The item.
        id: ItemId,
        /// Its direction.
        direction: Direction,
        /// Why.
        reason: Reason,
    },
    /// Keep the item back until an `Allow` or a `Block`. Can come again for the
    /// same item with another [`Hold`].
    Hold {
        /// The item.
        id: ItemId,
        /// Its direction.
        direction: Direction,
        /// What it waits for.
        hold: Hold,
    },
    /// Ask the user about an item.
    ShowPrompt {
        /// The item.
        id: ItemId,
        /// Its direction.
        direction: Direction,
        /// Its kind, when known.
        kind: Option<Kind>,
        /// Its size in bytes, when known.
        size: Option<u64>,
        /// Its source app, when known.
        app: Option<AppId>,
        /// When the answer becomes no.
        deadline: Mono,
    },
    /// Remove the prompt of an item. It is answered, late or replaced.
    ClosePrompt(ItemId),
    /// Send [`Event::Tick`] at this time. Replaces the earlier request.
    WakeAt(Mono),
    /// No wake-up is needed any more.
    CancelWake,
    /// Start to control Universal Clipboard, after a start or a resume.
    /// Report what is on the clipboard now as [`Event::Found`].
    Enforce,
    /// Stop, and put Universal Clipboard back as it was found at start.
    Suspend,
    /// Store the windows and show them. Pass them to [`Engine::start`] later.
    WindowsChanged(PerDirection<Option<Window>>),
    /// The configuration was not accepted. The last valid one stays.
    ShowConfigError(ConfigError),
    /// A valid configuration replaced one that was not accepted.
    ClearConfigError,
}

/// What a held item waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hold {
    /// The decision depends on a fact that is not known. Send
    /// [`Event::Described`]. Without it, the item never crosses.
    NeedsFact(Fact),
    /// The answer to a prompt.
    Ask,
    /// The end of the delay.
    Delay,
    /// [`Event::Share`].
    Manual,
}

/// Why an item does not cross.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    /// The source app marked it as concealed or transient.
    Protected,
    /// There is no valid configuration yet. Timed windows do not help either,
    /// because the rules that limit them are not known.
    NoConfig,
    /// A rule says `never`. The number is its place in the file, from 0.
    Rule(usize),
    /// The default policy says `never`.
    Default,
    /// Nobody answered the prompt in time.
    TimedOut,
    /// The user said no or cancelled.
    Rejected,
    /// A newer copy in the same direction replaced it.
    Replaced,
    /// The configuration changed in a way that can change the decision.
    ConfigChanged,
    /// PasteGate was paused.
    Paused,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Allow,
    Block(Reason),
    Hold(Hold),
}

/// A copy with everything that was settled when it was made. What comes later, a
/// window or a new time in the configuration, does not apply to it.
#[derive(Debug, Clone)]
struct Tracked {
    id: ItemId,
    item: Item,
    /// The serial of the window that covers it.
    window: Option<u64>,
    ask_timeout: Duration,
    delay: Duration,
}

#[derive(Debug)]
struct Held {
    copy: Tracked,
    hold: Hold,
    deadline: Option<Mono>,
}

/// The decision state machine. It cannot be cloned, because two copies could
/// both release the item that waits:
///
/// ```compile_fail
/// fn needs_clone<T: Clone>() {}
/// needs_clone::<pastegate_core::Engine>();
/// ```
#[derive(Debug)]
pub struct Engine {
    config: Option<Config>,
    config_rejected: bool,
    paused: bool,
    boot: BootId,
    windows: PerDirection<Option<RunningWindow>>,
    held: PerDirection<Option<Held>>,
    last_mono: Mono,
    wake: Option<Mono>,
}

impl Engine {
    /// Starts, never paused, with the configuration that was read and the
    /// windows that were stored. Until there is a valid configuration, nothing
    /// crosses. A stored window goes on only in the same `boot`, because only
    /// there `now.mono` shows how much of its time has passed. One impossible
    /// window drops both.
    pub fn start(
        config: Result<Config, ConfigError>,
        stored: PerDirection<Option<Window>>,
        now: Now,
        boot: BootId,
    ) -> (Self, Vec<Effect>) {
        let mut effects = vec![Effect::Enforce];
        let config_rejected = config.is_err();
        let config = config
            .map_err(|error| effects.push(Effect::ShowConfigError(error)))
            .ok();
        let windows = if stored.is_possible() {
            stored.map(|window| window.and_then(|it| RunningWindow::restore(it, now, boot)))
        } else {
            PerDirection::default()
        };
        let mut engine = Self {
            config,
            config_rejected,
            paused: false,
            boot,
            windows,
            held: PerDirection::default(),
            last_mono: now.mono,
            wake: None,
        };
        if engine.windows() != stored {
            effects.push(Effect::WindowsChanged(engine.windows()));
        }
        engine.plan_wake(now, &mut effects);
        (engine, effects)
    }

    /// The configuration in use. `None` until a valid one was read.
    pub fn config(&self) -> Option<&Config> {
        self.config.as_ref()
    }

    /// Whether PasteGate is paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// The timed windows as of the last event.
    pub fn windows(&self) -> PerDirection<Option<Window>> {
        self.windows
            .map(|window| window.map(|running| running.window))
    }

    /// Takes one event and returns what to do.
    ///
    /// Everything that ends a permission by time is done before the event, and
    /// a delay that is due releases its item after it. So a late "yes" loses
    /// against the timeout, and a "no" wins against a delay that ends at the
    /// same moment.
    pub fn handle(&mut self, mut now: Now, event: Event) -> Vec<Effect> {
        now.mono = now.mono.max(self.last_mono);
        self.last_mono = now.mono;
        let mut effects = Vec::new();

        self.end_windows(now, &mut effects);
        self.time_out_prompts(now, &mut effects);
        if matches!(event, Event::Tick) {
            // The timer of the caller is used up, so ask for the next one again.
            self.wake = None;
        }
        self.apply_event(now, event, &mut effects);
        self.release_delayed(now, &mut effects);
        self.plan_wake(now, &mut effects);
        effects
    }

    fn apply_event(&mut self, now: Now, event: Event, effects: &mut Vec<Effect>) {
        match event {
            Event::Copied { direction, item } => {
                let window = self.window_serial(direction);
                self.arrive(now, direction, item, window, effects);
            }
            Event::Found { direction, item } => self.arrive(now, direction, item, None, effects),
            Event::Described { id, item } => {
                let Some(direction) = self.direction_of(id) else {
                    return;
                };
                let (Some(held), Some(config)) = (self.held.get_mut(direction), &self.config)
                else {
                    return;
                };
                held.copy.item.learn(item);
                let (copy, hold) = (held.copy.clone(), held.hold);
                let verdict = self.decide(config, direction, &copy);
                if verdict != Verdict::Hold(hold) {
                    self.release_hold(direction, effects);
                    self.carry_out(now, direction, copy, verdict, effects);
                }
            }
            Event::Approve(id) => {
                if let Some(direction) = self.direction_of(id)
                    && self.hold_in(direction) == Some(Hold::Ask)
                {
                    self.allow(direction, effects);
                }
            }
            Event::Reject(id) => {
                if let Some(direction) = self.direction_of(id) {
                    self.block(direction, Reason::Rejected, effects);
                }
            }
            Event::Share(direction) => {
                if self.hold_in(direction) == Some(Hold::Manual) {
                    self.allow(direction, effects);
                }
            }
            Event::Tick => {}
            Event::Pause => {
                if !self.paused {
                    self.paused = true;
                    for direction in Direction::ALL {
                        self.block(direction, Reason::Paused, effects);
                    }
                    effects.push(Effect::Suspend);
                }
            }
            Event::Resume => {
                if self.paused {
                    self.paused = false;
                    effects.push(Effect::Enforce);
                }
            }
            Event::OpenWindow { direction, length } => {
                *self.windows.get_mut(direction) =
                    Some(RunningWindow::open(now, self.boot, length));
                effects.push(Effect::WindowsChanged(self.windows()));
            }
            Event::CloseWindow(direction) => {
                if self.windows.get_mut(direction).take().is_some() {
                    effects.push(Effect::WindowsChanged(self.windows()));
                }
            }
            Event::ConfigLoaded(Ok(config)) => {
                if std::mem::take(&mut self.config_rejected) {
                    effects.push(Effect::ClearConfigError);
                }
                self.change_config(config, effects);
            }
            Event::ConfigLoaded(Err(error)) => {
                self.config_rejected = true;
                effects.push(Effect::ShowConfigError(error));
            }
        }
    }

    /// A new item, covered by the window with this serial.
    fn arrive(
        &mut self,
        now: Now,
        direction: Direction,
        item: Item,
        window: Option<u64>,
        effects: &mut Vec<Effect>,
    ) {
        self.block(direction, Reason::Replaced, effects);
        if self.paused {
            return;
        }
        let id = ItemId(next_serial());
        let Some(config) = &self.config else {
            let reason = Reason::NoConfig;
            return effects.push(Effect::Block {
                id,
                direction,
                reason,
            });
        };
        let copy = Tracked {
            id,
            item,
            window,
            ask_timeout: config.ask_timeout,
            delay: config.delay,
        };
        let verdict = self.decide(config, direction, &copy);
        self.carry_out(now, direction, copy, verdict, effects);
    }

    /// The order of decision, after the pause and the missing configuration.
    fn decide(&self, config: &Config, direction: Direction, copy: &Tracked) -> Verdict {
        if !config.allow_concealed {
            match copy.item.marking {
                Marking::Concealed | Marking::Transient => {
                    return Verdict::Block(Reason::Protected);
                }
                Marking::Unknown => return Verdict::Hold(Hold::NeedsFact(Fact::Marking)),
                Marking::Unmarked => {}
            }
        }
        for (index, rule) in config.rules.iter().enumerate() {
            match rule.matches(direction, &copy.item) {
                Match::Yes => return verdict(rule.policy(), Reason::Rule(index)),
                Match::No => {}
                // A later rule must not decide in place of this one.
                Match::Needs(fact) => return Verdict::Hold(Hold::NeedsFact(fact)),
            }
        }
        if copy.window.is_some() && copy.window == self.window_serial(direction) {
            return Verdict::Allow;
        }
        verdict(config.default_policy(direction), Reason::Default)
    }

    /// Acts on a verdict for an item that is not in `held`.
    fn carry_out(
        &mut self,
        now: Now,
        direction: Direction,
        copy: Tracked,
        verdict: Verdict,
        effects: &mut Vec<Effect>,
    ) {
        let id = copy.id;
        let hold = match verdict {
            Verdict::Allow => return effects.push(Effect::Allow { id, direction }),
            Verdict::Block(reason) => {
                return effects.push(Effect::Block {
                    id,
                    direction,
                    reason,
                });
            }
            Verdict::Hold(hold) => hold,
        };
        effects.push(Effect::Hold {
            id,
            direction,
            hold,
        });
        let deadline = match hold {
            Hold::Ask => {
                let deadline = now.mono.after(copy.ask_timeout);
                effects.push(Effect::ShowPrompt {
                    id,
                    direction,
                    kind: copy.item.kind,
                    size: copy.item.size,
                    app: copy.item.app.clone(),
                    deadline,
                });
                Some(deadline)
            }
            Hold::Delay => Some(now.mono.after(copy.delay)),
            Hold::NeedsFact(_) | Hold::Manual => None,
        };
        *self.held.get_mut(direction) = Some(Held {
            copy,
            hold,
            deadline,
        });
    }

    /// Puts a new configuration in use. An item that waits, for a fact or for the
    /// user, was held under the old one. It keeps waiting only when nothing that
    /// can decide it changed. Otherwise a later fact would decide it under rules
    /// that came after the copy.
    fn change_config(&mut self, new: Config, effects: &mut Vec<Effect>) {
        for direction in Direction::ALL {
            let Some(held) = self.held.get(direction) else {
                continue;
            };
            let same = |old: &Config| old.decides_like(&new, direction);
            if self.config.as_ref().is_some_and(same) {
                continue;
            }
            let reason = match self.decide(&new, direction, &held.copy) {
                Verdict::Block(reason) => reason,
                Verdict::Allow | Verdict::Hold(_) => Reason::ConfigChanged,
            };
            self.block(direction, reason, effects);
        }
        self.config = Some(new);
    }

    fn end_windows(&mut self, now: Now, effects: &mut Vec<Effect>) {
        let before = self.windows();
        for direction in Direction::ALL {
            let window = self.windows.get_mut(direction);
            *window = window.filter(|window| !window.is_over(now));
        }
        if self.windows() != before {
            effects.push(Effect::WindowsChanged(self.windows()));
        }
    }

    fn time_out_prompts(&mut self, now: Now, effects: &mut Vec<Effect>) {
        for direction in Direction::ALL {
            if self.is_due(direction, Hold::Ask, now) {
                self.block(direction, Reason::TimedOut, effects);
            }
        }
    }

    fn release_delayed(&mut self, now: Now, effects: &mut Vec<Effect>) {
        for direction in Direction::ALL {
            if self.is_due(direction, Hold::Delay, now) {
                self.allow(direction, effects);
            }
        }
    }

    fn is_due(&self, direction: Direction, hold: Hold, now: Now) -> bool {
        self.held.get(direction).as_ref().is_some_and(|held| {
            held.hold == hold && held.deadline.is_some_and(|deadline| now.mono >= deadline)
        })
    }

    fn direction_of(&self, id: ItemId) -> Option<Direction> {
        Direction::ALL
            .into_iter()
            .find(|&direction| matches!(self.held.get(direction), Some(held) if held.copy.id == id))
    }

    fn window_serial(&self, direction: Direction) -> Option<u64> {
        self.windows.get(direction).map(|window| window.serial)
    }

    fn hold_in(&self, direction: Direction) -> Option<Hold> {
        self.held.get(direction).as_ref().map(|held| held.hold)
    }

    /// Takes the item out of `held`, which is what makes later answers stale.
    fn release_hold(&mut self, direction: Direction, effects: &mut Vec<Effect>) -> Option<ItemId> {
        let held = self.held.get_mut(direction).take()?;
        if held.hold == Hold::Ask {
            effects.push(Effect::ClosePrompt(held.copy.id));
        }
        Some(held.copy.id)
    }

    fn allow(&mut self, direction: Direction, effects: &mut Vec<Effect>) {
        if let Some(id) = self.release_hold(direction, effects) {
            effects.push(Effect::Allow { id, direction });
        }
    }

    fn block(&mut self, direction: Direction, reason: Reason, effects: &mut Vec<Effect>) {
        if let Some(id) = self.release_hold(direction, effects) {
            effects.push(Effect::Block {
                id,
                direction,
                reason,
            });
        }
    }

    fn plan_wake(&mut self, now: Now, effects: &mut Vec<Effect>) {
        let next = Direction::ALL
            .into_iter()
            .flat_map(|direction| {
                [
                    self.held
                        .get(direction)
                        .as_ref()
                        .and_then(|held| held.deadline),
                    self.windows
                        .get(direction)
                        .map(|window| window.wake_at(now)),
                ]
            })
            .flatten()
            .min();
        if next != self.wake {
            effects.push(next.map_or(Effect::CancelWake, Effect::WakeAt));
            self.wake = next;
        }
    }
}

fn verdict(policy: Policy, reason: Reason) -> Verdict {
    match policy {
        Policy::Always => Verdict::Allow,
        Policy::Never => Verdict::Block(reason),
        Policy::Ask => Verdict::Hold(Hold::Ask),
        Policy::Delay => Verdict::Hold(Hold::Delay),
        Policy::Manual => Verdict::Hold(Hold::Manual),
    }
}
