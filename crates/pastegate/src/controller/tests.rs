//! The controller with a made-up Mac: a clipboard, Apple's daemon, a phone and a
//! clock that only the test moves.
//!
//! The daemon here is stricter than the real one. It looks at a new copy at every
//! moment for 2 seconds, and what it sees while the outgoing gate is open counts
//! as leaked.

use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::rc::Rc;
use std::sync::mpsc;

use pastegate_core::Wall;
use pastegate_macos::{self as macos, Exposed, Item as Content, Written};

use super::*;
use crate::command::POLICIES;
use crate::ui::menu::{self, Action, Entry};

const STEP: u64 = 10;
const LOOKS_FOR: u64 = 2000;
const CHANGES_OFFER_EVERY: u64 = 1000;
const BOOT: BootId = BootId(1);
const TEXT: &str = "public.utf8-plain-text";
const REMOTE: &str = "com.apple.is-remote-clipboard";
const CONCEALED: &str = "org.nspasteboard.ConcealedType";

struct World {
    ms: u64,
    count: isize,
    origin: Origin,
    after_own: bool,
    after_clear: bool,
    content: Snapshot,
    changed_at: u64,
    changed_before: u64,
    app: Option<&'static str>,
    gates: PerDirection<Gate>,
    found: PerDirection<Gate>,
    gate_fails: bool,
    /// Another setting keeps the outgoing gate open, whatever PasteGate writes.
    overridden: bool,
    reset_fails: Option<Direction>,
    access: Access,
    download: u64,
    busy: Option<(Job, u64)>,
    /// When it is written, over which copy, and what. A newer copy ends it.
    late_write: Option<(u64, isize, Snapshot)>,
    /// macOS makes the write of the next put-back wait this long.
    put_back_waits: Option<u64>,
    /// The same for the write of the next share. Its job gives up after 3 s.
    share_waits: Option<u64>,
    /// The same for the write of the next delivery.
    late_delivery: Option<u64>,
    /// The late write lands right after the next question of the controller
    /// about the count or the writes.
    lands_after_a_question: bool,
    /// Too many earlier writes wait, so no new one starts.
    writes_full: bool,
    /// How the write of the running share ended, if it did not have to wait.
    shared: Option<Result<Written, Error>>,
    /// Another app copies in the few microseconds between the last check of the
    /// next write and the write itself.
    copy_in_the_gap: bool,
    /// Another device or app copies between the two steps of the next write, so
    /// after it was cleared and before the content came.
    copy_inside_the_write: Option<(Origin, Snapshot)>,
    /// macOS clears the clipboard for the next write, and then refuses it.
    refuses: bool,
    was_refused: bool,
    /// How taking back an exposed copy ends, if not with a new write.
    withdrawal: Option<Result<Withdrawal, Error>>,
    /// A share never ends, because the write in it hangs.
    share_hangs: bool,
    /// macOS makes the write of a delivery wait this long.
    delivery_waits: u64,
    waiting_delivery: Option<(u64, isize, Snapshot)>,
    /// The job of a delivery ends this long after its write.
    delivery: u64,
    delivered: Option<Result<Written, Error>>,
    /// The end of a job is reported this late, so the watcher can report the
    /// write of the job first.
    done_waits: u64,
    ended: Option<(Outcome, u64)>,
    /// The write that takes an exposed copy back waits this long.
    withdrawal_waits: Option<u64>,
    /// What the daemon saw while the outgoing gate was open.
    seen: BTreeSet<String>,
    /// What the phone really got. The daemon loses offers that come too soon.
    on_phone: BTreeSet<String>,
    downloads: usize,
    reads: usize,
    news: VecDeque<Message>,
    reported: isize,
    /// What the user has to find there: the last copy made here or let in.
    expected: Expected,
    prompts: Vec<Prompt>,
    open_prompts: BTreeSet<ItemId>,
    status: Option<Status>,
    settings: Settings,
    finished: bool,
}

type Shared = Rc<RefCell<World>>;

#[derive(Debug, Default)]
struct Expected {
    name: String,
    /// PasteGate has the content.
    is_known: bool,
    /// The policy lets arrivals in, or did so for a while.
    is_open: bool,
    /// Then the last arrival can still be there.
    can_stay: Option<String>,
    /// Copies that were made while the outgoing gate was open.
    exposed: BTreeSet<String>,
    /// What PasteGate wrote while it was open. An arrival can end the offer.
    offered: BTreeSet<String>,
    last_arrival: u64,
    log: Vec<String>,
}

fn text(name: &str) -> Snapshot {
    Snapshot::new(vec![Content::new().with(TEXT, name)])
}

fn marked(name: &str, mark: &str) -> Snapshot {
    Snapshot::new(vec![Content::new().with(TEXT, name).with(mark, "")])
}

impl World {
    fn new() -> Shared {
        Rc::new(RefCell::new(Self {
            ms: 1_000_000,
            count: 7,
            origin: Origin::Local,
            after_own: false,
            after_clear: false,
            content: Snapshot::new(Vec::new()),
            changed_at: 0,
            changed_before: 0,
            app: None,
            gates: PerDirection {
                incoming: Gate::Open,
                outgoing: Gate::Open,
            },
            found: PerDirection {
                incoming: Gate::Open,
                outgoing: Gate::Open,
            },
            gate_fails: false,
            overridden: false,
            reset_fails: None,
            access: Access::Allowed,
            download: 50,
            busy: None,
            late_write: None,
            put_back_waits: None,
            share_waits: None,
            late_delivery: None,
            lands_after_a_question: false,
            writes_full: false,
            shared: None,
            copy_in_the_gap: false,
            copy_inside_the_write: None,
            refuses: false,
            was_refused: false,
            withdrawal: None,
            share_hangs: false,
            delivery_waits: 0,
            waiting_delivery: None,
            delivery: 0,
            delivered: None,
            done_waits: 0,
            ended: None,
            withdrawal_waits: None,
            seen: BTreeSet::new(),
            on_phone: BTreeSet::new(),
            downloads: 0,
            reads: 0,
            news: VecDeque::new(),
            reported: 0,
            expected: Expected::default(),
            prompts: Vec::new(),
            open_prompts: BTreeSet::new(),
            status: None,
            settings: Settings::default(),
            finished: false,
        }))
    }

    fn put(&mut self, origin: Origin, content: Snapshot) -> isize {
        self.count += 1;
        let was_refused = std::mem::take(&mut self.was_refused);
        self.after_own = self.origin == Origin::Own && !was_refused;
        self.after_clear = self.origin == Origin::Own && was_refused;
        self.origin = origin;
        self.content = content;
        self.expect();
        self.changed_before = std::mem::replace(&mut self.changed_at, self.ms);
        self.count
    }

    /// Notes what a new copy means for the user.
    fn expect(&mut self) {
        let name = self.content.text().unwrap_or_default().to_owned();
        let line = format!("{} #{} {:?} {name:?}", self.ms, self.count, self.origin);
        self.expected.log.push(line);
        match self.origin {
            Origin::Remote => {
                self.expected.is_known &= !self.expected.is_open;
                self.expected.can_stay = Some(name);
                self.expected.last_arrival = self.ms;
                return;
            }
            Origin::Own if name.is_empty() => return,
            Origin::Own if self.gates.outgoing == Gate::Open => {
                self.expected.offered.insert(name.clone());
            }
            // Our write takes its place at once.
            Origin::Local if name == "lost" => return,
            Origin::Local if self.gates.outgoing == Gate::Open => {
                self.expected.exposed.insert(name.clone());
            }
            _ => {}
        }
        self.expected.can_stay = None;
        if self.expected.name != name {
            self.expected.is_known = self.origin == Origin::Own;
            self.expected.name = name;
        }
    }

    /// PasteGate writes over the copy that it expects.
    fn write(&mut self, content: Snapshot) -> Result<Written, Error> {
        let is_raced = std::mem::take(&mut self.copy_in_the_gap);
        if is_raced {
            self.put(Origin::Local, text("lost"));
        }
        // From another device only through an open gate.
        let is_open = self.gates.incoming == Gate::Open;
        let inside = self.copy_inside_the_write.take();
        if let Some((origin, copy)) = inside.filter(|(from, _)| is_open || *from != Origin::Remote)
        {
            self.put(Origin::Own, Snapshot::new(Vec::new()));
            self.was_refused = true;
            self.put(origin, copy);
            // Two copies in one write: the lost one was the last of the user.
            self.expected.is_known &= !(is_raced && origin == Origin::Remote);
            return Err(Error::Changed);
        }
        if std::mem::take(&mut self.refuses) {
            self.put(Origin::Own, Snapshot::new(Vec::new()));
            self.was_refused = true;
            self.expected.is_known = false;
            return Err(Error::WriteRefused);
        }
        let count = self.put(Origin::Own, content);
        Ok(Written { count })
    }

    fn current(&self) -> Change {
        let types = self.content.items().iter().flat_map(Content::types);
        Change {
            count: self.count,
            origin: self.origin,
            kind: self.content.kind(),
            marks: self.content.marks(),
            size: None,
            source_app: match self.origin {
                Origin::Local => self.app.map(macos::AppId::new),
                _ => None,
            },
            types: types.map(|(name, _)| name.to_owned()).collect(),
            after_own: self.after_own,
            after_clear: self.after_clear,
        }
    }

    fn step(&mut self) {
        self.ms += STEP;
        if self.gates.outgoing == Gate::Open
            && self.origin != Origin::Remote
            && self.ms - self.changed_at <= LOOKS_FOR
            && let Some(name) = self.content.text()
        {
            self.seen.insert(name.to_owned());
            if self.changed_at - self.changed_before >= CHANGES_OFFER_EVERY {
                self.on_phone.insert(name.to_owned());
            }
        }
        self.deliver();
        if let Some((job, end)) = self.busy.take() {
            if self.ms >= end {
                self.ended = Some((self.finish(job), self.ms + self.done_waits));
            } else {
                self.busy = Some((job, end));
            }
        }
        if let Some((outcome, _)) = self.ended.take_if(|(_, at)| self.ms >= *at) {
            self.news.push_back(Message::Done(outcome));
        }
        if self
            .late_write
            .as_ref()
            .is_some_and(|(at, ..)| self.ms >= *at)
        {
            self.land();
        }
        if self.ms.is_multiple_of(100) && self.reported != self.count {
            self.reported = self.count;
            self.news.push_back(Message::Changed(self.current()));
        }
    }

    /// The late write ends. Over a newer copy it writes nothing.
    fn land(&mut self) {
        if let Some((_, over, content)) = self.late_write.take()
            && over == self.count
        {
            let _ = self.write(content);
        }
    }

    /// The controller asked something, and has its answer.
    fn asked(&mut self) {
        if std::mem::take(&mut self.lands_after_a_question) {
            self.land();
        }
    }

    /// The first part of a job.
    fn begin(&mut self, job: Job) {
        assert!(self.busy.is_none() && self.ended.is_none(), "two jobs");
        let end = match &job {
            Job::Share { count, marks }
                if self.count == *count && self.content.marks() == *marks =>
            {
                // The real share would wait for the rest, and nobody could
                // cancel it meanwhile.
                assert!(self.ms - self.changed_at >= LOOKS_FOR, "started too early");
                self.gates.outgoing = Gate::Open;
                let content = self.content.clone();
                if self.share_hangs {
                    // The job closes the gate, and then it waits for the lock
                    // that the write still has.
                    self.gates.outgoing = Gate::Closed;
                    u64::MAX
                } else if let Some(wait) = self.share_waits {
                    self.late_write = Some((self.ms + wait, self.count, content));
                    self.ms + 3_000
                } else {
                    self.shared = Some(self.write(content));
                    self.ms + 300
                }
            }
            Job::Read(_) => {
                self.reads += 1;
                self.ms
            }
            Job::TakeOff { keep: true, .. } => {
                self.downloads += 1;
                self.ms + self.download.min(34_000)
            }
            Job::Deliver { item, over, .. } if self.late_delivery.is_some() => {
                let wait = self.late_delivery.take().expect("some");
                self.late_write = Some((self.ms + wait, *over, item.clone()));
                self.delivered = Some(Err(Error::WriteStillRunning));
                self.ms + 3_000
            }
            Job::Deliver { item, over, .. } => {
                self.waiting_delivery = Some((self.ms + self.delivery_waits, *over, item.clone()));
                self.deliver();
                self.ms + self.delivery_waits + self.delivery
            }
            _ => self.ms,
        };
        self.busy = Some((job, end));
    }

    fn deliver(&mut self) {
        let waiting = self.waiting_delivery.take_if(|(at, ..)| self.ms >= *at);
        if let Some((_, over, item)) = waiting {
            self.delivered = Some(if self.writes_full {
                Err(Error::WriteNotStarted)
            } else if self.count != over {
                Err(Error::Changed)
            } else {
                self.write(item)
            });
        }
    }

    fn finish(&mut self, job: Job) -> Outcome {
        match job {
            Job::Look => Outcome::Looked(self.current()),
            Job::Read(count) if self.access != Access::Allowed => {
                Outcome::Read(count, Err(Error::AccessDenied))
            }
            Job::Read(count) if count != self.count => Outcome::Read(count, Err(Error::Changed)),
            Job::Read(count) => {
                self.expected.is_known |= self.content.text() == Some(&self.expected.name);
                Outcome::Read(count, Ok(self.content.clone()))
            }
            Job::TakeOff {
                arrival,
                earlier,
                keep,
            } => {
                let count = arrival.count;
                let earlier = earlier.unwrap_or_else(|| Snapshot::new(Vec::new()));
                if self.count != count {
                    return Outcome::TakenOff {
                        arrival,
                        item: keep.then_some(Err(Error::Changed)),
                        put_back: Ok(PutBack::NewerCopy),
                    };
                }
                if keep && self.download > 34_000 {
                    self.late_write = Some((self.ms + self.download - 34_000, count, earlier));
                    return Outcome::TakenOff {
                        arrival,
                        item: Some(Err(Error::TimedOut(Duration::from_secs(31)))),
                        put_back: Err(Error::WriteStillRunning),
                    };
                }
                let item = keep.then(|| Ok(self.content.clone()));
                if let Some(wait) = self.put_back_waits.take() {
                    self.late_write = Some((self.ms + wait, count, earlier));
                    return Outcome::TakenOff {
                        arrival,
                        item,
                        put_back: Err(Error::WriteStillRunning),
                    };
                }
                if self.writes_full {
                    return Outcome::TakenOff {
                        arrival,
                        item,
                        put_back: Err(Error::WriteNotStarted),
                    };
                }
                let put_back = self.write(earlier).map(PutBack::Earlier);
                Outcome::TakenOff {
                    arrival,
                    item,
                    put_back,
                }
            }
            Job::Share { count, marks } => {
                if self.gates.outgoing == Gate::Closed {
                    // It never opened.
                    return if self.count == count && self.content.marks() != marks {
                        Outcome::MarksChanged(self.current())
                    } else {
                        Outcome::NotShared(Error::Changed)
                    };
                }
                if self.overridden {
                    return Outcome::NotShared(Error::GateNotConfirmed {
                        direction: macos::Direction::Outgoing,
                        wanted: Gate::Closed,
                    });
                }
                self.gates.outgoing = Gate::Closed;
                // What a phone sent, or what PasteGate wrote, is not exposed.
                self.share_waits = None;
                let waited = Err(Error::WriteStillRunning);
                let written = self.shared.take().unwrap_or(waited);
                let ours = written.as_ref().map_or(count, |written| written.count);
                let is_exposed = self.count != ours && self.origin == Origin::Local;
                let exposed = is_exposed.then(|| {
                    let change = self.current();
                    let withdrawn = self.withdrawal.take().unwrap_or_else(|| {
                        let content = self.content.clone();
                        if let Some(wait) = self.withdrawal_waits.take() {
                            self.late_write = Some((self.ms + wait, self.count, content));
                            return Err(Error::WriteStillRunning);
                        }
                        let count = self.put(Origin::Own, content);
                        Ok(Withdrawal::Rewritten {
                            written: Written { count },
                            losses: Vec::new(),
                        })
                    });
                    Exposed { change, withdrawn }
                });
                Outcome::Shared(ShareReport { written, exposed })
            }
            Job::Deliver { count, .. } => Outcome::Delivered {
                count,
                written: self.delivered.take().expect("begun"),
            },
        }
    }
}

struct FakeMac(Shared);

impl Mac for FakeMac {
    fn count(&self) -> isize {
        let mut world = self.0.borrow_mut();
        let count = world.count;
        world.asked();
        count
    }
    fn is_writing(&self) -> bool {
        let mut world = self.0.borrow_mut();
        let is_writing = world.late_write.is_some() || (world.share_hangs && world.busy.is_some());
        world.asked();
        is_writing
    }
    fn access(&self) -> Access {
        self.0.borrow().access
    }
    fn gates(&self) -> GateStatus {
        let world = self.0.borrow();
        GateStatus {
            sharing: Sharing::Enabled,
            incoming: world.gates.incoming,
            outgoing: world.gates.outgoing,
        }
    }
    fn set_gate(&self, direction: Direction, gate: Gate) -> Result<(), Error> {
        let mut world = self.0.borrow_mut();
        if world.gate_fails {
            return Err(Error::GateNotConfirmed {
                direction: gate_of(direction),
                wanted: gate,
            });
        }
        if world.overridden && direction == Direction::Outgoing {
            world.gates.outgoing = Gate::Open;
            if gate == Gate::Closed {
                return Err(Error::GateNotConfirmed {
                    direction: gate_of(direction),
                    wanted: gate,
                });
            }
            return Ok(());
        }
        *slot(&mut world.gates, direction) = gate;
        Ok(())
    }
    fn reset_gate(&self, direction: Direction) -> Result<(), Error> {
        let mut world = self.0.borrow_mut();
        if world.reset_fails == Some(direction) {
            return Err(Error::SettingsNotSaved);
        }
        let found = *world.found.get(direction);
        *slot(&mut world.gates, direction) = found;
        Ok(())
    }
    fn start(&self, job: Job) {
        self.0.borrow_mut().begin(job);
    }
}

struct FakeScreen(Shared);

impl Screen for FakeScreen {
    fn show(&mut self, status: Status, settings: Settings) {
        let mut world = self.0.borrow_mut();
        world.status = Some(status);
        world.settings = settings;
    }
    fn prompt(&mut self, prompt: Prompt) {
        let mut world = self.0.borrow_mut();
        world.open_prompts.insert(prompt.id);
        world.prompts.push(prompt);
    }
    fn close_prompt(&mut self, id: ItemId) {
        self.0.borrow_mut().open_prompts.remove(&id);
    }
    fn finished(&mut self) {
        self.0.borrow_mut().finished = true;
    }
}

struct Test {
    world: Shared,
    controller: Option<Controller<FakeMac, FakeScreen>>,
    folder: tempfile::TempDir,
}

impl Test {
    fn new(incoming: &str, outgoing: &str) -> Self {
        Self::with(&format!(
            "incoming = \"{incoming}\"\noutgoing = \"{outgoing}\"\ndelay_seconds = 10\nask_timeout_seconds = 30\n"
        ))
    }

    fn with(config: &str) -> Self {
        let mut test = Self {
            world: World::new(),
            controller: None,
            folder: tempfile::tempdir().unwrap(),
        };
        std::fs::write(test.paths().config(), config).unwrap();
        test.launch();
        // The controller looks at the clipboard first.
        test.run(3000);
        test
    }

    fn paths(&self) -> Paths {
        Paths::in_folder(self.folder.path())
    }

    fn now(&self) -> Now {
        let ms = self.world.borrow().ms;
        Now {
            wall: Wall(1_700_000_000_000 + ms),
            mono: Mono(ms),
        }
    }

    fn launch(&mut self) {
        let (mac, screen) = (FakeMac(self.world.clone()), FakeScreen(self.world.clone()));
        let now = self.now();
        self.controller = Some(Controller::start(
            mac,
            screen,
            self.paths(),
            false,
            now,
            BOOT,
        ));
    }

    /// The process dies. Nothing gets a chance to tidy up.
    fn kill(&mut self) {
        self.controller = None;
        let mut world = self.world.borrow_mut();
        world.busy = None;
        world.ended = None;
        world.late_write = None;
        world.waiting_delivery = None;
        world.news.clear();
        world.reported = 0;
        // Our writes are unknown to the next process.
        if world.origin == Origin::Own {
            world.origin = Origin::Local;
        }
        world.after_own = false;
        world.after_clear = false;
    }

    fn send(&mut self, message: Message) {
        let now = self.now();
        if let Some(controller) = &mut self.controller {
            controller.handle(now, Some(message));
        }
    }

    fn run(&mut self, ms: u64) {
        for _ in 0..ms / STEP {
            self.world.borrow_mut().step();
            loop {
                let news = self.world.borrow_mut().news.pop_front();
                let Some(news) = news else { break };
                self.send(news);
            }
            let now = self.now();
            if let Some(controller) = &mut self.controller
                && controller.next_call() <= now.mono
            {
                controller.handle(now, None);
                assert!(controller.next_call() > now.mono, "it never rests");
            }
        }
    }

    fn sleep(&mut self, ms: u64) {
        self.world.borrow_mut().ms += ms;
        self.send(Message::ClockChanged);
    }

    fn copy(&self, name: &str) {
        self.world.borrow_mut().put(Origin::Local, text(name));
    }

    fn copy_content(&self, content: Snapshot) {
        self.world.borrow_mut().put(Origin::Local, content);
    }

    /// A copy on the phone. It arrives only through an open gate.
    fn phone_copies(&self, name: &str) {
        self.phone_sends(marked(name, REMOTE));
    }

    fn phone_sends(&self, content: Snapshot) {
        let mut world = self.world.borrow_mut();
        if world.gates.incoming == Gate::Open {
            world.put(Origin::Remote, content);
        }
    }

    fn command(&mut self, command: Command) -> Result<String, String> {
        let (sender, receiver) = mpsc::channel();
        let reply: Reply = Box::new(move |result| sender.send(result).unwrap());
        self.send(Message::Command(command, reply));
        receiver.try_recv().expect("an answer at once")
    }

    fn edit(&mut self, edit: Edit) -> Result<String, String> {
        let (sender, receiver) = mpsc::channel();
        let reply: Reply = Box::new(move |result| sender.send(result).unwrap());
        self.send(Message::Edit(edit, reply));
        receiver.try_recv().expect("an answer at once")
    }

    fn write_config(&self, text: &str) {
        std::fs::write(self.paths().config(), text).unwrap();
    }

    fn last_prompt(&self) -> Prompt {
        let world = self.world.borrow();
        world.prompts.last().expect("a prompt").clone()
    }

    fn on_mac(&self) -> String {
        let world = self.world.borrow();
        world.content.text().unwrap_or_default().to_owned()
    }

    fn seen(&self, name: &str) -> bool {
        self.world.borrow().seen.contains(name)
    }

    fn on_phone(&self, name: &str) -> bool {
        self.world.borrow().on_phone.contains(name)
    }

    fn gates(&self) -> (Gate, Gate) {
        let world = self.world.borrow();
        (world.gates.incoming, world.gates.outgoing)
    }

    fn status(&self) -> Status {
        self.world.borrow().status.clone().expect("shown")
    }

    /// Whether the controller still expects a write of its own.
    fn waits_for_a_write(&self) -> bool {
        self.controller.as_ref().unwrap().write.is_some()
    }

    fn wait_of(&self, direction: Direction) -> Option<Wait> {
        let status = self.status();
        status.side(direction).waiting.as_ref().map(|w| w.wait)
    }

    fn crossed(&self, direction: Direction, name: &str) -> bool {
        match direction {
            Direction::Incoming => self.on_mac() == name,
            Direction::Outgoing => {
                let phone = self.on_phone(name);
                assert_eq!(phone, self.seen(name), "seen by the daemon but lost");
                phone
            }
        }
    }

    fn copies(&self, direction: Direction, name: &str) {
        match direction {
            Direction::Incoming => self.phone_copies(name),
            Direction::Outgoing => self.copy(name),
        }
    }
}

fn with_policy(direction: Direction, policy: Policy) -> Test {
    match direction {
        Direction::Incoming => Test::new(policy.as_str(), "never"),
        Direction::Outgoing => Test::new("never", policy.as_str()),
    }
}

// ---- Every policy in both directions ----

#[test]
fn without_an_answer_only_always_and_delay_cross() {
    for direction in Direction::ALL {
        for policy in POLICIES {
            let mut test = with_policy(direction, policy);
            test.copies(direction, "a");
            test.run(9_000);
            let at_9 = test.crossed(direction, "a");
            assert_eq!(at_9, policy == Policy::Always, "{direction:?} {policy:?}");
            test.run(40_000);
            let at_end = test.crossed(direction, "a");
            let expected = matches!(policy, Policy::Always | Policy::Delay);
            assert_eq!(at_end, expected, "{direction:?} {policy:?}");
            assert_eq!(test.gates().1, Gate::Closed);
        }
    }
}

#[test]
fn a_yes_lets_only_ask_cross_and_a_command_only_manual() {
    for direction in Direction::ALL {
        let mut test = with_policy(direction, Policy::Ask);
        test.copies(direction, "a");
        test.run(1_000);
        assert_eq!(test.wait_of(direction), Some(Wait::Answer));
        let prompt = test.last_prompt();
        assert_eq!(prompt.direction, direction);
        assert_eq!(prompt.kind, Some(Kind::Text));
        assert!(prompt.size.is_some(), "the size arrives in the prompt");
        let release = match direction {
            Direction::Incoming => Command::Accept { copy: None },
            Direction::Outgoing => Command::Share { copy: None },
        };
        assert!(test.command(release).is_err(), "a command is no answer");
        test.send(Message::Allow(prompt.id));
        test.run(5_000);
        assert!(test.crossed(direction, "a"), "{direction:?}");
        assert!(test.world.borrow().open_prompts.is_empty());

        let mut test = with_policy(direction, Policy::Manual);
        test.copies(direction, "a");
        test.run(1_000);
        assert_eq!(test.wait_of(direction), Some(Wait::Command));
        test.command(release).unwrap();
        test.run(5_000);
        assert!(test.crossed(direction, "a"), "{direction:?}");
        assert!(test.command(release).is_err(), "nothing waits any more");
    }
}

#[test]
fn a_cancelled_copy_never_crosses() {
    for direction in Direction::ALL {
        for policy in [Policy::Ask, Policy::Delay, Policy::Manual] {
            let mut test = with_policy(direction, policy);
            test.copies(direction, "a");
            test.run(2_000);
            test.command(Command::Cancel {
                direction: None,
                copy: None,
            })
            .unwrap();
            assert!(
                test.command(Command::Cancel {
                    direction: None,
                    copy: None
                })
                .is_err()
            );
            test.run(40_000);
            assert!(!test.crossed(direction, "a"), "{direction:?} {policy:?}");
        }
    }
    // An allowed copy waits a moment for the daemon, and can still be stopped.
    let mut test = Test::new("never", "always");
    test.copy("a");
    test.run(700);
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Transfer));
    test.command(Command::Cancel {
        direction: None,
        copy: None,
    })
    .unwrap();
    test.run(5_000);
    assert!(!test.seen("a"));
}

#[test]
fn a_prompt_that_nobody_answers_blocks_and_a_late_yes_does_nothing() {
    for direction in Direction::ALL {
        let mut test = with_policy(direction, Policy::Ask);
        test.copies(direction, "a");
        test.run(1_000);
        let prompt = test.last_prompt();
        test.run(31_000);
        assert!(test.world.borrow().open_prompts.is_empty());
        test.send(Message::Allow(prompt.id));
        test.run(5_000);
        assert!(!test.crossed(direction, "a"));
        assert!(test.status().notice.unwrap().contains("Nobody answered"));
    }
}

// ---- Leaks in the outgoing direction ----

#[test]
fn a_password_stays_back_even_with_always() {
    let mut test = Test::new("always", "always");
    test.copy_content(marked("secret", CONCEALED));
    test.run(10_000);
    assert!(!test.seen("secret"));
    test.copy("next");
    test.run(5_000);
    assert!(test.crossed(Direction::Outgoing, "next"));
    assert!(!test.seen("secret"));
}

#[test]
fn quitting_right_after_a_blocked_copy_does_not_leak_it() {
    for message in [0, 1, 2] {
        let mut test = Test::new("always", "never");
        test.copy("private");
        test.run(50);
        let (sender, answer) = mpsc::channel();
        match message {
            0 => test.send(Message::Quit),
            1 => drop(test.command(Command::Pause)),
            _ => test.send(Message::Command(
                Command::Reset,
                Box::new(move |result| sender.send(result).unwrap()),
            )),
        }
        test.run(1_000);
        assert_eq!(test.gates().1, Gate::Closed, "too soon");
        // Another one while it waits.
        test.copy("private 2");
        test.run(10_000);
        assert_eq!(test.gates(), (Gate::Open, Gate::Open), "put back");
        assert_eq!(test.world.borrow().finished, message == 0);
        if message == 2 {
            assert!(answer.try_recv().unwrap().is_ok());
        }
        assert!(!test.seen("private"), "leaked by {message}");
        assert!(!test.seen("private 2"), "leaked by {message}");
    }
}

#[test]
fn quitting_puts_a_closed_gate_back_as_closed() {
    let mut test = Test::new("always", "never");
    test.world.borrow_mut().found.outgoing = Gate::Closed;
    test.send(Message::Quit);
    test.run(10_000);
    assert!(test.world.borrow().finished);
    assert_eq!(test.gates(), (Gate::Open, Gate::Closed));
}

#[test]
fn a_waiting_copy_is_dropped_by_a_pause_and_everything_returns_on_resume() {
    let mut test = Test::new("ask", "ask");
    test.phone_copies("in");
    test.run(1_000);
    test.copy("out");
    test.run(1_000);
    let prompts = test.world.borrow().open_prompts.len();
    assert_eq!(prompts, 2);
    test.command(Command::Pause).unwrap();
    assert_eq!(test.status().state, State::Pausing);
    test.run(5_000);
    assert_eq!(test.status().state, State::Paused);
    assert!(test.world.borrow().open_prompts.is_empty());
    assert!(!test.seen("out"));
    assert_ne!(test.on_mac(), "in");

    test.command(Command::Resume).unwrap();
    assert_eq!(test.gates().1, Gate::Closed, "closed at once");
    test.run(1_000);
    // As if the content was just copied.
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Answer));
    assert!(!test.seen("out"));
}

#[test]
fn a_pause_stops_a_copy_that_is_about_to_cross() {
    let mut test = Test::new("always", "always");
    test.copy("private");
    test.run(700);
    assert!(!test.seen("private"), "too early for a share");
    test.command(Command::Pause).unwrap();
    test.run(10_000);
    assert_eq!(test.status().state, State::Paused);
    assert!(!test.seen("private"));
}

#[test]
fn what_it_wrote_itself_is_never_a_new_copy() {
    let mut test = Test::new("always", "ask");
    test.copy("mine");
    test.run(1_000);
    let id = test.last_prompt().id;
    test.send(Message::Allow(id));
    test.run(5_000);
    assert!(test.crossed(Direction::Outgoing, "mine"));
    assert_eq!(test.world.borrow().origin, Origin::Own);
    // It looks at the clipboard again after a pause.
    test.command(Command::Pause).unwrap();
    test.run(5_000);
    test.command(Command::Resume).unwrap();
    test.run(5_000);
    assert_eq!(test.last_prompt().id, id, "no new question");
}

#[test]
fn resuming_while_it_still_pauses_keeps_the_gate_closed() {
    let mut test = Test::new("always", "never");
    test.copy("private");
    test.run(200);
    test.command(Command::Pause).unwrap();
    test.run(500);
    test.command(Command::Resume).unwrap();
    test.run(10_000);
    assert_eq!(test.gates().1, Gate::Closed);
    assert!(!test.seen("private"));
}

#[test]
fn a_kill_during_a_share_is_repaired_at_the_next_start() {
    let mut test = Test::new("always", "manual");
    test.copy("allowed");
    test.run(2_000);
    test.command(Command::Share { copy: None }).unwrap();
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    test.kill();
    test.run(3_000);
    assert_eq!(test.gates().1, Gate::Open, "the kill left it open");
    test.launch();
    assert_eq!(test.gates().1, Gate::Closed, "the first thing it does");
    test.copy("private");
    test.run(10_000);
    assert!(!test.seen("private"));
    test.send(Message::Quit);
    test.run(10_000);
    assert_eq!(
        test.gates(),
        (Gate::Open, Gate::Open),
        "as before PasteGate"
    );
    assert!(!test.seen("private"));
}

#[test]
fn a_copy_made_during_a_share_is_decided_on_its_own() {
    let mut test = Test::new("always", "manual");
    test.copy("allowed");
    test.run(2_000);
    test.command(Command::Share { copy: None }).unwrap();
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    test.run(100);
    test.copy("private");
    test.run(5_000);
    // The daemon could see it for a moment. That is a known limit. But it was
    // taken back, and it waits for its own permission.
    assert_eq!(test.on_mac(), "private");
    assert_eq!(test.world.borrow().origin, Origin::Own, "written again");
    assert_eq!(test.gates().1, Gate::Closed);
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
}

#[test]
fn a_copy_exposed_during_a_share_is_never_silent() {
    for (withdrawal, says) in [
        (None, "PasteGate took it back."),
        (Some(Ok(Withdrawal::Replaced)), "A newer copy replaced it."),
        (
            Some(Err(Error::WriteNotStarted)),
            "PasteGate could not take it back",
        ),
    ] {
        let mut test = Test::new("always", "manual");
        test.copy("allowed");
        test.run(2_000);
        test.command(Command::Share { copy: None }).unwrap();
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.run(100);
        assert_eq!(test.status().problems, Vec::<String>::new());
        test.world.borrow_mut().withdrawal = withdrawal;
        test.copy("private");
        test.run(1_000);
        let problems = test.status().problems;
        assert_eq!(problems.len(), 1, "{says} {problems:?}");
        assert!(problems[0].contains("may have reached"), "{problems:?}");
        assert!(problems[0].contains(says), "{problems:?}");

        // The next copy does not hide it at once, but it does not stay forever.
        test.copy("soon after");
        test.run(1_000);
        assert_eq!(test.status().problems, problems);
        test.run(60_000);
        test.copy("much later");
        test.run(1_000);
        assert_eq!(test.status().problems, Vec::<String>::new());
    }
}

#[test]
fn a_share_never_opens_the_gate_over_a_newer_copy() {
    // The new copy comes at every moment around the start of the share.
    for delay in (1_800..2_300).step_by(30) {
        let mut test = Test::with(
            "incoming = \"always\"\noutgoing = \"always\"\n[[rules]]\ndirection = \"outgoing\"\npattern = \"private\"\npolicy = \"never\"\n",
        );
        test.copy("allowed");
        test.run(delay);
        if test.gates().1 == Gate::Open || test.seen("allowed") {
            continue;
        }
        test.copy("private");
        test.run(10_000);
        assert!(!test.seen("private"), "after {delay} ms");
        assert_eq!(test.on_mac(), "private", "after {delay} ms");
    }
}

#[test]
fn a_mark_that_comes_after_the_decision_stops_the_share() {
    let mut test = Test::new("always", "always");
    test.copy("secret");
    test.run(1_000);
    test.world.borrow_mut().content = marked("secret", CONCEALED);
    test.run(10_000);
    assert!(!test.seen("secret"));
    assert_eq!(test.wait_of(Direction::Outgoing), None);
    let notice = test.status().notice.expect("says why");
    assert!(notice.contains("marked it as secret"), "{notice}");
}

#[test]
fn copies_that_follow_each_other_reach_the_phone() {
    let mut test = Test::new("never", "always");
    test.copy("one");
    test.run(300);
    test.copy("two");
    test.run(5_000);
    assert!(!test.seen("one"), "replaced before it was shared");
    assert!(test.crossed(Direction::Outgoing, "two"));
}

#[test]
fn a_gate_that_somebody_else_opens_is_closed_again() {
    let mut test = Test::new("always", "never");
    test.world.borrow_mut().gates.outgoing = Gate::Open;
    test.run(1_100);
    assert_eq!(test.gates().1, Gate::Closed);
    test.world.borrow_mut().gate_fails = true;
    test.world.borrow_mut().gates.outgoing = Gate::Open;
    test.run(1_100);
    assert_eq!(test.status().problems.len(), 1);
    test.world.borrow_mut().gate_fails = false;
    test.run(1_100);
    assert!(test.status().problems.is_empty());
    assert_eq!(test.gates().1, Gate::Closed);
}

#[test]
fn an_outgoing_gate_that_macos_keeps_open_never_looks_protected() {
    use crate::status::Look;
    for policy in ["never", "always"] {
        let mut test = Test::new("never", policy);
        assert!(!test.status().outgoing.unprotected);
        test.world.borrow_mut().overridden = true;
        test.world.borrow_mut().gates.outgoing = Gate::Open;
        test.run(1_100);
        // Also while a share runs and after it.
        test.copy("mine");
        for _ in 0..500 {
            test.run(STEP);
            let status = test.status();
            assert!(status.outgoing.unprotected, "{policy}");
            assert!(!status.incoming.unprotected);
            assert_eq!(status.look(), Look::Error);
            assert!(status.problems[0].contains("Outgoing copies are NOT protected"));
        }
        let notice = test.status().notice.unwrap_or_default();
        assert_eq!(notice.contains("was shared, but"), policy == "always");
        test.world.borrow_mut().overridden = false;
        test.run(1_100);
        assert!(!test.status().outgoing.unprotected);
        assert!(test.status().problems.is_empty());
        assert_eq!(test.gates().1, Gate::Closed);
    }
    // At once after a share that could not close it.
    let mut test = Test::new("never", "always");
    test.copy("mine");
    test.run(1_500);
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    test.world.borrow_mut().overridden = true;
    while test.world.borrow().busy.is_some() {
        assert!(!test.status().outgoing.unprotected);
        test.run(STEP);
    }
    assert!(test.status().outgoing.unprotected);
    // From the first moment, and not any more when nothing is promised.
    let mut test = Test::new("never", "never");
    test.kill();
    test.world.borrow_mut().overridden = true;
    test.launch();
    assert!(test.status().outgoing.unprotected);
    test.command(Command::Pause).unwrap();
    test.run(5_000);
    assert_eq!(test.status().state, State::Paused);
    assert!(!test.status().outgoing.unprotected);
    assert!(test.status().problems.is_empty());
}

// ---- The incoming direction ----

#[test]
fn a_held_copy_leaves_the_clipboard_and_the_earlier_one_is_not_offered() {
    let mut test = Test::new("ask", "always");
    test.copy("mine");
    test.run(5_000);
    test.world.borrow_mut().seen.clear();
    test.phone_copies("incoming");
    test.run(1_000);
    assert_eq!(test.on_mac(), "mine");
    test.run(5_000);
    assert!(!test.seen("mine"), "offered a second time");
    test.send(Message::Allow(test.last_prompt().id));
    test.run(5_000);
    assert_eq!(test.on_mac(), "incoming");
    assert!(!test.seen("incoming"), "sent back to the phone");
    let world = test.world.borrow();
    let ids: BTreeSet<ItemId> = world.prompts.iter().map(|prompt| prompt.id).collect();
    assert_eq!(ids.len(), 1, "own writes are no copies");
}

#[test]
fn an_answer_about_my_copy_counts_after_an_incoming_one_came_and_went() {
    let mut test = Test::new("ask", "ask");
    test.copy("mine");
    test.run(1_000);
    let mine = test.last_prompt();
    test.phone_copies("incoming");
    test.run(1_000);
    test.send(Message::Allow(mine.id));
    test.run(5_000);
    assert!(test.crossed(Direction::Outgoing, "mine"));
    test.send(Message::Allow(test.last_prompt().id));
    test.run(5_000);
    assert_eq!(test.on_mac(), "incoming");
}

#[test]
fn an_incoming_copy_that_stays_ends_the_wait_of_mine() {
    let mut test = Test::new("always", "ask");
    test.copy("mine");
    test.run(1_000);
    let mine = test.last_prompt();
    test.phone_copies("incoming");
    test.run(1_000);
    assert!(test.world.borrow().open_prompts.is_empty());
    test.send(Message::Allow(mine.id));
    test.run(5_000);
    assert_eq!(test.on_mac(), "incoming");
    assert!(!test.seen("mine") && !test.seen("incoming"));
}

#[test]
fn a_blocked_incoming_copy_is_removed_and_never_downloaded() {
    let mut test = Test::with(
        "incoming = \"always\"\noutgoing = \"never\"\n[[rules]]\ndirection = \"incoming\"\nkind = \"text\"\npolicy = \"never\"\n",
    );
    test.copy("mine");
    test.run(1_000);
    test.phone_copies("incoming");
    test.run(300);
    assert_eq!(test.on_mac(), "mine");
    assert_eq!(test.world.borrow().downloads, 0);
}

#[test]
fn with_from_iphone_only_nothing_is_ever_read() {
    let mut test = Test::new("always", "never");
    test.world.borrow_mut().access = Access::Denied;
    test.copy("mine");
    test.run(2_000);
    test.phone_copies("incoming");
    test.run(5_000);
    assert_eq!(test.on_mac(), "incoming");
    assert!(test.status().problems.is_empty());
    assert_eq!(test.status().notice, None);
    test.command(Command::Set {
        direction: Direction::Outgoing,
        policy: Policy::Ask,
    })
    .unwrap();
    test.run(1_100);
    assert!(test.status().problems[0].contains("may not read"));
}

#[test]
fn a_new_copy_of_mine_ends_an_incoming_delay_but_not_a_prompt() {
    let mut test = Test::new("delay", "never");
    test.phone_copies("incoming");
    test.run(2_000);
    test.copy("mine");
    test.run(20_000);
    assert_eq!(test.on_mac(), "mine");

    let mut test = Test::new("ask", "never");
    test.phone_copies("incoming");
    test.run(2_000);
    test.copy("mine");
    test.run(2_000);
    test.send(Message::Allow(test.last_prompt().id));
    test.run(1_000);
    assert_eq!(test.on_mac(), "incoming");
}

#[test]
fn a_slow_download_blocks_nothing_and_can_be_cancelled() {
    let mut test = Test::new("ask", "never");
    test.copy("mine");
    test.run(1_000);
    test.world.borrow_mut().download = 20_000;
    test.phone_copies("incoming");
    test.run(5_000);
    assert!(test.wait_of(Direction::Incoming).is_some());
    test.command(Command::Cancel {
        direction: None,
        copy: None,
    })
    .unwrap();
    test.run(30_000);
    assert_eq!(test.on_mac(), "mine");

    // A yes during the download counts when it ends.
    test.phone_copies("incoming 2");
    test.run(1_000);
    test.send(Message::Allow(test.last_prompt().id));
    assert_eq!(test.wait_of(Direction::Incoming), Some(Wait::Transfer));
    test.run(30_000);
    assert_eq!(test.on_mac(), "incoming 2");
    assert_eq!(test.wait_of(Direction::Incoming), None);
}

#[test]
fn a_download_that_hangs_ends_with_the_earlier_clipboard() {
    let mut test = Test::new("ask", "manual");
    test.copy("mine");
    test.run(1_000);
    test.world.borrow_mut().download = 40_000;
    test.phone_copies("incoming");
    test.run(36_000);
    assert!(test.world.borrow().open_prompts.is_empty());
    assert_eq!(test.on_mac(), "incoming", "macOS allows nothing else");
    test.run(10_000);
    assert_eq!(test.on_mac(), "mine");
    // It is the same copy as before, so the command still works.
    test.command(Command::Share { copy: None }).unwrap();
    test.run(5_000);
    assert!(test.crossed(Direction::Outgoing, "mine"));
}

#[test]
fn a_write_that_never_started_is_a_failure_and_not_a_wait() {
    // The item that must go is still there, and the menu says so.
    let mut test = Test::new("ask", "never");
    test.world.borrow_mut().writes_full = true;
    test.phone_copies("incoming");
    test.run(1_000);
    let status = test.status();
    assert!(
        status
            .problems
            .iter()
            .any(|problem| problem.contains("could not be removed")
                && problem.contains("nothing was written")),
        "{status:?}"
    );
    assert_eq!(status.notice, None, "nothing is promised for later");

    // The item that was allowed does not come, and nothing waits for it.
    let mut test = Test::new("ask", "never");
    test.phone_copies("incoming");
    test.run(1_000);
    test.world.borrow_mut().writes_full = true;
    let id = test.last_prompt().id;
    test.send(Message::Allow(id));
    test.run(1_000);
    assert_eq!(test.wait_of(Direction::Incoming), None);
    let notice = test.status().notice.expect("says why");
    assert!(notice.contains("was not delivered"), "{notice}");
    assert!(notice.contains("nothing was written"), "{notice}");
}

#[test]
fn quitting_during_a_download_waits_until_the_item_is_gone() {
    let mut test = Test::new("ask", "never");
    test.copy("mine");
    test.run(1_000);
    test.world.borrow_mut().download = 10_000;
    test.phone_copies("incoming");
    test.run(1_000);
    test.send(Message::Quit);
    test.run(5_000);
    assert!(!test.world.borrow().finished);
    test.run(15_000);
    assert!(test.world.borrow().finished);
    assert_eq!(test.on_mac(), "mine");
    assert!(!test.seen("mine"));
}

#[test]
fn stopping_during_a_write_that_macos_delays_waits_for_its_end() {
    for quits in [false, true] {
        let mut test = Test::new("ask", "never");
        test.copy("mine");
        test.run(1_000);
        test.world.borrow_mut().download = 40_000;
        test.phone_copies("incoming");
        test.run(1_000);
        if quits {
            test.send(Message::Quit);
        } else {
            test.command(Command::Pause).unwrap();
        }
        let stopped =
            |test: &Test| test.world.borrow().finished || test.status().state == State::Paused;
        // The job gave up, and the write behind it still comes.
        test.run(38_000);
        assert!(test.world.borrow().late_write.is_some());
        assert!(!stopped(&test), "quits: {quits}");
        assert_eq!(test.gates().1, Gate::Closed);
        test.run(10_000);
        assert!(stopped(&test), "quits: {quits}");
        assert_eq!(test.on_mac(), "mine");
        assert!(!test.seen("mine"), "offered again, quits: {quits}");
    }
}

#[test]
fn a_share_behind_a_slow_download_does_not_keep_the_app_busy() {
    let mut test = Test::new("ask", "always");
    test.copy("mine");
    test.run(1_000);
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Transfer));
    test.world.borrow_mut().download = 10_000;
    test.phone_copies("incoming");
    // `run` checks that the controller rests after each call.
    test.run(20_000);
    assert!(test.crossed(Direction::Outgoing, "mine"));
}

#[test]
fn quitting_gives_up_on_a_write_that_never_ends() {
    let mut test = Test::new("ask", "never");
    test.world.borrow_mut().download = 10_000_000;
    test.phone_copies("incoming");
    test.run(1_000);
    test.send(Message::Quit);
    test.run(44_000);
    assert!(!test.world.borrow().finished);
    test.run(5_000);
    assert!(test.world.borrow().finished);
}

#[test]
fn the_time_of_a_pause_does_not_count_for_a_quit() {
    let mut test = Test::new("ask", "never");
    test.copy("mine");
    test.run(1_000);
    // The removal fails again and again, so the pause takes long.
    test.world.borrow_mut().writes_full = true;
    test.phone_copies("incoming");
    test.run(1_000);
    test.command(Command::Pause).unwrap();
    test.run(60_000);
    assert_eq!(test.status().state, State::Pausing);
    // Now a write starts, and macOS makes it wait.
    test.world.borrow_mut().put_back_waits = Some(20_000);
    while test.world.borrow().late_write.is_none() {
        test.run(STEP);
    }
    test.send(Message::Quit);
    while test.world.borrow().late_write.is_some() {
        assert!(!test.world.borrow().finished, "the write still comes");
        assert_eq!(test.gates().1, Gate::Closed);
        test.run(STEP);
    }
    test.run(5_000);
    assert!(test.world.borrow().finished);
    assert_eq!(test.on_mac(), "mine");
}

#[test]
fn quitting_gives_up_on_a_job_that_hangs() {
    // Alone, and with another job behind it.
    for queued in [false, true] {
        let mut test = Test::new("ask", "always");
        test.world.borrow_mut().share_hangs = true;
        test.copy("mine");
        test.run(3_000);
        assert!(test.world.borrow().busy.is_some(), "the share runs");
        if queued {
            test.phone_copies("incoming");
            test.run(500);
        }
        test.send(Message::Quit);
        test.run(44_000);
        assert!(!test.world.borrow().finished, "queued: {queued}");
        test.run(5_000);
        assert!(test.world.borrow().finished, "queued: {queued}");
        assert_eq!(test.gates(), (Gate::Open, Gate::Open), "as before");
    }
}

#[test]
fn a_setting_that_does_not_come_back_is_no_finished_pause() {
    for direction in Direction::ALL {
        let mut test = Test::new("ask", "never");
        test.world.borrow_mut().reset_fails = Some(direction);
        let (sender, answer) = mpsc::channel();
        let reply: Reply = Box::new(move |result| sender.send(result).unwrap());
        test.send(Message::Command(Command::Reset, reply));
        test.run(10_000);
        assert!(answer.try_recv().expect("an answer").is_err());
        assert_eq!(test.status().state, State::Pausing);
        assert_eq!(test.status().look(), crate::status::Look::Error);
        test.world.borrow_mut().reset_fails = None;
        test.run(2_000);
        assert_eq!(test.status().state, State::Paused);
        assert!(test.status().problems.is_empty());
        assert_eq!(test.gates(), (Gate::Open, Gate::Open));
    }
    // A logout must not hang for good.
    let mut test = Test::new("ask", "never");
    test.world.borrow_mut().reset_fails = Some(Direction::Incoming);
    test.send(Message::Quit);
    test.run(4_000);
    assert!(!test.world.borrow().finished);
    test.run(10_000);
    assert!(test.world.borrow().finished);
}

#[test]
fn a_removal_that_never_started_is_tried_again() {
    for (config, kept) in [("ask", true), ("never", false)] {
        let mut test = Test::with(&format!(
            "incoming = \"always\"\noutgoing = \"never\"\n[[rules]]\nkind = \"text\"\ndirection = \"incoming\"\npolicy = \"{config}\"\n"
        ));
        test.copy("mine");
        test.run(1_000);
        test.world.borrow_mut().writes_full = true;
        test.phone_copies("incoming");
        test.run(20_000);
        assert_eq!(test.on_mac(), "incoming");
        assert_eq!(test.status().problems.len(), 1);
        test.world.borrow_mut().writes_full = false;
        test.run(9_000);
        assert_eq!(test.on_mac(), "mine", "{config}");
        assert!(test.status().problems.is_empty());
        let prompts = test.world.borrow().open_prompts.len();
        assert_eq!(prompts, usize::from(kept), "{config}: asked once");
    }

    // A newer copy ends it.
    let mut test = Test::new("ask", "never");
    test.world.borrow_mut().writes_full = true;
    test.phone_copies("incoming");
    test.run(3_000);
    test.copy("newer");
    test.run(1_000);
    assert!(test.status().problems.is_empty());
    test.world.borrow_mut().writes_full = false;
    test.run(20_000);
    assert_eq!(test.on_mac(), "newer");
}

#[test]
fn the_end_of_an_older_delivery_leaves_a_newer_copy_alone() {
    for fails in [false, true] {
        let mut test = Test::new("ask", "never");
        test.phone_copies("older");
        test.run(1_000);
        let older = test.last_prompt().id;
        test.world.borrow_mut().delivery = 1_000;
        test.world.borrow_mut().writes_full = fails;
        test.send(Message::Allow(older));
        test.run(200);
        assert_eq!(test.on_mac(), if fails { "" } else { "older" });
        // The job of the older one still runs.
        test.world.borrow_mut().writes_full = false;
        test.phone_copies("newer");
        test.run(200);
        let newer = test.last_prompt().id;
        assert_ne!(newer, older);
        test.send(Message::Allow(newer));
        assert_eq!(test.wait_of(Direction::Incoming), Some(Wait::Transfer));
        test.run(5_000);
        assert_eq!(test.on_mac(), "newer", "fails: {fails}");
        assert_eq!(test.world.borrow().origin, Origin::Own, "delivered");
        assert_eq!(test.wait_of(Direction::Incoming), None);
    }
}

#[test]
fn an_allowed_copy_never_replaces_a_newer_one() {
    // The newer copy comes while macOS makes the write wait, before or after the
    // app notices it.
    for (name, comes_after) in [("local", 0), ("local", 800), ("remote", 500)] {
        let mut test = Test::new("ask", "never");
        test.phone_copies("allowed");
        test.run(1_000);
        test.world.borrow_mut().delivery_waits = 1_000;
        let id = test.last_prompt().id;
        test.send(Message::Allow(id));
        test.run(comes_after);
        assert_eq!(test.wait_of(Direction::Incoming), Some(Wait::Transfer));
        if name == "local" {
            test.copy("newer");
            test.run(3_000);
            assert_eq!(test.on_mac(), "newer", "after {comes_after} ms");
            assert_eq!(test.wait_of(Direction::Incoming), None);
            let notice = test.status().notice.expect("says why");
            assert!(notice.contains("a newer copy"), "{notice}");
            test.copy("next");
            test.run(1_000);
            assert_eq!(test.status().notice, None, "it is over");
        } else {
            test.phone_copies("newer");
            test.run(3_000);
            assert_eq!(test.on_mac(), "", "it waits for its own answer");
            let newer = test.last_prompt().id;
            assert_ne!(newer, id);
            test.send(Message::Allow(newer));
            test.run(3_000);
            assert_eq!(test.on_mac(), "newer");
        }
    }
}

/// An allowed incoming copy that waits, because a share still runs.
fn allowed_behind_a_share() -> Test {
    let mut test = Test::new("ask", "always");
    test.phone_copies("allowed");
    test.run(1_000);
    let id = test.last_prompt().id;
    test.copy("mine");
    test.run(1_500);
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    test.send(Message::Allow(id));
    assert_eq!(test.wait_of(Direction::Incoming), Some(Wait::Transfer));
    test
}

#[test]
fn a_newer_copy_ends_a_delivery_that_did_not_start() {
    let mut test = allowed_behind_a_share();
    test.copy("newer");
    test.run(100);
    assert_eq!(test.wait_of(Direction::Incoming), None, "at once");
    test.run(5_000);
    assert_eq!(test.on_mac(), "newer");
    // The share itself is no newer copy.
    let mut test = allowed_behind_a_share();
    test.run(5_000);
    assert_eq!(test.on_mac(), "allowed");
    assert_eq!(test.wait_of(Direction::Incoming), None);
}

#[test]
fn a_late_put_back_is_no_newer_copy() {
    let mut test = Test::new("ask", "never");
    test.copy("mine");
    test.run(1_000);
    test.world.borrow_mut().put_back_waits = Some(2_000);
    test.phone_copies("allowed");
    test.run(500);
    test.send(Message::Allow(test.last_prompt().id));
    test.run(5_000);
    assert_eq!(test.on_mac(), "allowed");
    assert_eq!(test.wait_of(Direction::Incoming), None);
}

#[test]
fn a_late_share_is_no_newer_copy() {
    // The user says yes while the job of the share runs, and after it gave up.
    for says_yes_after in [1_000, 3_500] {
        let mut test = Test::new("ask", "always");
        test.phone_copies("allowed");
        test.run(1_000);
        let id = test.last_prompt().id;
        test.world.borrow_mut().share_waits = Some(5_000);
        test.copy("mine");
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.run(says_yes_after);
        test.send(Message::Allow(id));
        test.run(4_500 - says_yes_after);
        assert!(test.world.borrow().late_write.is_some());
        assert_eq!(test.on_mac(), "mine");
        assert_eq!(test.wait_of(Direction::Incoming), Some(Wait::Transfer));
        test.run(3_000);
        assert_eq!(test.on_mac(), "allowed", "yes after {says_yes_after} ms");
        assert_eq!(test.wait_of(Direction::Incoming), None);
        assert_ne!(test.status().notice.as_deref(), Some(OVERTAKEN));
    }
}

#[test]
fn a_write_that_lands_between_the_two_questions_is_not_missed() {
    let mut test = Test::new("ask", "always");
    test.phone_copies("allowed");
    test.run(1_000);
    let id = test.last_prompt().id;
    test.world.borrow_mut().share_waits = Some(60_000);
    test.copy("mine");
    test.run(7_000);
    let before = test.world.borrow().count;
    test.world.borrow_mut().lands_after_a_question = true;
    test.send(Message::Allow(id));
    assert_eq!(test.world.borrow().count, before + 1, "it landed just now");
    assert!(test.world.borrow().busy.is_none(), "so nothing starts yet");
    test.run(3_000);
    assert_eq!(test.on_mac(), "allowed");
    assert_ne!(test.status().notice.as_deref(), Some(OVERTAKEN));
}

#[test]
fn a_copy_that_a_late_write_put_there_comes_back_after_an_arrival() {
    for is_share in [true, false] {
        let mut test = Test::new("ask", if is_share { "always" } else { "never" });
        let name = if is_share {
            test.world.borrow_mut().share_waits = Some(5_000);
            test.copy("mine");
            "mine"
        } else {
            test.copy("before");
            test.run(1_000);
            test.phone_copies("allowed");
            test.run(1_000);
            test.world.borrow_mut().late_delivery = Some(7_000);
            test.send(Message::Allow(test.last_prompt().id));
            "allowed"
        };
        test.run(6_000);
        assert!(test.world.borrow().late_write.is_some());
        test.run(4_000);
        assert_eq!(test.on_mac(), name, "the late write landed");
        test.phone_copies("incoming");
        test.run(1_000);
        assert_eq!(test.on_mac(), name, "back after the arrival");
        assert_eq!(test.wait_of(Direction::Incoming), Some(Wait::Answer));
    }

    // A newer copy ends the late write, and then that copy comes back. Nothing
    // shares it, so only the put-backs write over it.
    let mut test = Test::new("ask", "ask");
    test.world.borrow_mut().share_waits = Some(5_000);
    test.copy("mine");
    test.run(1_000);
    test.send(Message::Allow(test.last_prompt().id));
    test.run(5_000);
    assert!(test.world.borrow().late_write.is_some());
    assert!(test.waits_for_a_write());
    test.copy("newer");
    test.run(3_000);
    assert!(!test.waits_for_a_write());
    for name in ["incoming", "another"] {
        test.phone_copies(name);
        test.run(1_000);
        assert_eq!(test.on_mac(), "newer", "{name}");
    }
}

#[test]
fn a_put_back_that_is_seen_before_its_job_ends_counts() {
    // The answer comes from the write in time, and from the one that gave up.
    for waits in [None, Some(200)] {
        let mut test = Test::new("ask", "manual");
        test.copy("mine");
        test.run(1_000);
        test.world.borrow_mut().put_back_waits = waits;
        test.world.borrow_mut().done_waits = 1_000;
        test.phone_copies("incoming");
        test.run(700);
        assert_eq!(test.on_mac(), "mine");
        assert!(test.world.borrow().ended.is_some(), "not reported yet");
        assert!(!test.waits_for_a_write());
        test.run(3_000);
        assert_eq!(test.status().notice, None, "{waits:?}: it is gone");
        assert!(!test.waits_for_a_write());
        test.phone_copies("another");
        test.run(3_000);
        assert_eq!(test.on_mac(), "mine", "{waits:?}");
        test.command(Command::Share { copy: None }).unwrap();
        test.run(6_000);
        assert!(test.on_phone("mine"), "{waits:?}");
    }
}

#[test]
fn a_newer_copy_that_is_seen_before_a_put_back_gives_up_ends_it() {
    let mut test = Test::new("ask", "manual");
    test.copy("mine");
    test.run(1_000);
    test.world.borrow_mut().put_back_waits = Some(2_000);
    test.world.borrow_mut().done_waits = 1_000;
    test.phone_copies("incoming");
    test.run(300);
    test.copy("newer");
    test.run(300);
    assert!(test.world.borrow().ended.is_some(), "not reported yet");
    assert!(!test.waits_for_a_write());
    test.run(4_000);
    assert!(!test.waits_for_a_write());
    assert_eq!(test.status().notice, None, "nothing can be pasted");
    assert_eq!(test.on_mac(), "newer");
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
}

#[test]
fn an_arrival_while_a_share_ends_keeps_the_shared_copy() {
    // At every moment around the end of a share that writes in time, and of one
    // whose write lands just before the job gives up.
    for (waits, moments) in [(None, 0..500), (Some(2_500), 2_400..3_400)] {
        for at in moments.step_by(20) {
            let mut test = Test::new("ask", "always");
            test.world.borrow_mut().share_waits = waits;
            test.copy("mine");
            while test.gates().1 == Gate::Closed {
                test.run(STEP);
            }
            test.run(at);
            let landed = test.world.borrow().origin == Origin::Own;
            test.phone_copies("incoming");
            test.run(5_000);
            // An arrival before the write takes its place.
            if landed {
                assert_eq!(test.on_mac(), "mine", "{waits:?} at {at} ms");
            }
        }
    }
}

/// `before` waits for the command to share it, and a delivery over it was
/// allowed. macOS makes its write wait this long, and the job gives up at 3 s.
fn late_delivery(waits: u64) -> Test {
    let mut test = Test::new("ask", "manual");
    test.copy("before");
    test.run(1_000);
    test.phone_copies("allowed");
    test.run(1_000);
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
    test.world.borrow_mut().late_delivery = Some(waits);
    test.send(Message::Allow(test.last_prompt().id));
    test
}

#[test]
fn a_late_delivery_ends_the_wait_of_the_copy_that_it_replaces() {
    // It lands before the end of its job, and after it.
    for waits in [2_500, 7_000] {
        let mut test = late_delivery(waits);
        test.run(waits - 100);
        assert_eq!(test.on_mac(), "before");
        assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
        test.run(300);
        assert_eq!(test.on_mac(), "allowed");
        assert_eq!(test.wait_of(Direction::Outgoing), None, "{waits}");
        test.run(1_000);
        assert_eq!(test.wait_of(Direction::Incoming), None, "{waits}");
        if waits < 3_000 {
            assert_eq!(test.status().notice, None, "it is there already");
        }
        assert!(test.command(Command::Share { copy: None }).is_err());
        test.phone_copies("incoming");
        test.run(1_000);
        assert_eq!(test.on_mac(), "allowed", "{waits}");
    }
}

#[test]
fn a_late_delivery_ends_that_wait_also_when_nothing_is_kept_to_put_back() {
    let mut test = late_delivery(7_000);
    test.run(4_000);
    test.command(Command::Set {
        direction: Direction::Incoming,
        policy: Policy::Always,
    })
    .unwrap();
    test.run(2_500);
    assert_eq!(test.on_mac(), "before");
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
    assert!(!test.controller.as_ref().unwrap().needs_earlier());
    test.run(1_000);
    assert_eq!(test.on_mac(), "allowed");
    assert_eq!(test.wait_of(Direction::Outgoing), None);
}

#[test]
fn a_newer_copy_that_is_seen_before_a_delivery_gives_up_ends_it() {
    for origin in [Origin::Local, Origin::Remote] {
        let mut test = late_delivery(2_900);
        test.run(2_500);
        if origin == Origin::Local {
            test.copy("newer");
        } else {
            test.phone_copies("newer");
        }
        test.run(300);
        assert!(test.world.borrow().busy.is_some(), "not reported yet");
        assert!(!test.waits_for_a_write());
        test.run(1_000);
        assert!(!test.waits_for_a_write());
        assert_eq!(test.status().notice.as_deref(), Some(OVERTAKEN));
        let (waits, stays) = if origin == Origin::Local {
            (Direction::Outgoing, "newer")
        } else {
            (Direction::Incoming, "before")
        };
        assert!(test.wait_of(waits).is_some());
        assert_eq!(test.on_mac(), stays);
        test.phone_copies("incoming");
        test.run(1_000);
        assert_eq!(test.on_mac(), stays);
    }
}

#[test]
fn a_share_waits_for_a_late_delivery_over_the_same_copy() {
    let mut test = late_delivery(7_000);
    test.run(4_000);
    test.command(Command::Share { copy: None }).unwrap();
    test.run(5_000);
    assert_eq!(test.on_mac(), "allowed");
    assert!(!test.seen("before") && !test.seen("allowed"));
    test.phone_copies("incoming");
    test.run(1_000);
    assert_eq!(test.on_mac(), "allowed");
}

#[test]
fn a_write_that_lands_while_the_app_pauses_is_not_missed() {
    // It lands between two looks of the watcher, and a message comes first.
    for waits in (3_100..3_300).step_by(STEP as usize) {
        let mut test = late_delivery(waits);
        test.run(3_010);
        test.command(Command::Pause).unwrap();
        while test.status().state != State::Paused {
            test.run(STEP);
            let _ = test.command(Command::Status);
        }
        assert_eq!(test.on_mac(), "allowed");
        test.command(Command::Resume).unwrap();
        test.run(3_000);
        test.phone_copies("incoming");
        test.run(1_000);
        assert_eq!(test.on_mac(), "allowed", "{waits}");
    }
}

#[test]
fn an_exposed_copy_ends_the_late_write_of_the_share() {
    // The job ends before the watcher reports the copy, and after it.
    for left in [30, 500] {
        let mut test = Test::new("ask", "ask");
        test.world.borrow_mut().share_waits = Some(9_000);
        test.copy("mine");
        test.run(1_000);
        test.send(Message::Allow(test.last_prompt().id));
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.run(3_000 - left);
        test.copy("private");
        test.run(left + 200);
        assert!(!test.waits_for_a_write());
        assert_eq!(test.last_prompt().direction, Direction::Outgoing);
        assert_eq!(test.status().problems.len(), 1);
        for name in ["incoming", "another"] {
            test.phone_copies(name);
            test.run(1_000);
            assert_eq!(test.on_mac(), "private", "{left} {name}");
        }
    }
}

#[test]
fn an_exposed_copy_that_is_taken_back_late_is_still_that_copy() {
    // The write lands after the end of the job, and before it.
    // Or an incoming item has to go first, but it left already.
    for (waits, done_waits, arrives) in [(2_000, 0, false), (100, 600, false), (2_000, 600, true)] {
        let mut test = Test::with(
            "incoming = \"ask\"\noutgoing = \"ask\"\n[[rules]]\ndirection = \"outgoing\"\napp = \"com.example.mine\"\npolicy = \"always\"\n",
        );
        test.world.borrow_mut().app = Some("com.example.mine");
        test.copy("mine");
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.world.borrow_mut().withdrawal_waits = Some(waits);
        test.world.borrow_mut().done_waits = done_waits;
        test.world.borrow_mut().app = Some("com.example.other");
        if arrives {
            test.phone_copies("gone");
            test.run(150);
        }
        test.copy("private");
        test.run(4_000);
        assert!(test.world.borrow().late_write.is_none());
        assert_eq!(test.world.borrow().origin, Origin::Own, "it landed");
        test.phone_copies("incoming");
        test.run(1_000 + done_waits);
        assert_eq!(test.on_mac(), "private", "{waits}");
        let outgoing = test.status().outgoing.waiting.clone();
        assert_eq!(outgoing.map(|w| w.wait), Some(Wait::Answer), "{waits}");
        assert!(!test.on_phone("private"));
    }
}

#[test]
fn a_copy_that_is_seen_before_an_exposed_one_is_reported_is_not_forgotten() {
    for (timed_out, at) in [false, true]
        .into_iter()
        .flat_map(|timed_out| (100..700).step_by(50).map(move |at| (timed_out, at)))
    {
        let mut test = Test::new("ask", "ask");
        test.copy("mine");
        test.run(1_000);
        test.send(Message::Allow(test.last_prompt().id));
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.world.borrow_mut().withdrawal_waits = timed_out.then_some(5_000);
        test.world.borrow_mut().done_waits = 600;
        // So late that nothing looks at it again before the share ends.
        test.run(250);
        test.copy("private");
        test.run(at);
        test.copy("newer");
        test.run(3_000);
        assert_eq!(test.on_mac(), "newer");
        assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Answer));
        test.send(Message::Allow(test.last_prompt().id));
        test.run(6_000);
        assert!(test.on_phone("newer"), "{timed_out} at {at} ms");
    }
}

#[test]
fn a_copy_never_gets_the_rule_of_an_exposed_one() {
    for at in (100..700).step_by(50) {
        let mut test = Test::with(
            "incoming = \"ask\"\noutgoing = \"ask\"\n[[rules]]\ndirection = \"outgoing\"\napp = \"com.example.mine\"\npolicy = \"always\"\n",
        );
        test.world.borrow_mut().app = Some("com.example.mine");
        test.copy("mine");
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.world.borrow_mut().withdrawal_waits = Some(5_000);
        test.world.borrow_mut().done_waits = 600;
        test.run(250);
        test.copy("exposed");
        test.run(at);
        test.world.borrow_mut().app = Some("com.example.other");
        test.copy("private");
        test.run(8_000);
        assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Answer));
        assert!(!test.seen("private"), "at {at} ms");
    }
}

#[test]
fn an_arrival_after_an_exposed_copy_is_not_that_copy() {
    for at in (100..700).step_by(50) {
        let mut test = Test::new("always", "ask");
        test.copy("mine");
        test.run(1_000);
        test.send(Message::Allow(test.last_prompt().id));
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.world.borrow_mut().withdrawal_waits = Some(5_000);
        test.world.borrow_mut().done_waits = 600;
        test.run(250);
        test.copy("private");
        test.run(at);
        test.phone_copies("incoming");
        test.run(3_000);
        assert_eq!(test.on_mac(), "incoming");
        assert_eq!(test.wait_of(Direction::Outgoing), None, "at {at} ms");
    }
}

#[test]
fn a_newer_copy_after_a_landed_delivery_did_not_overtake_it() {
    let mut test = late_delivery(2_500);
    test.run(2_700);
    assert_eq!(test.on_mac(), "allowed");
    assert!(test.world.borrow().busy.is_some(), "not reported yet");
    test.copy("newer");
    test.run(3_000);
    assert_eq!(test.status().notice, None);
    assert_eq!(test.wait_of(Direction::Incoming), None);
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
}

#[test]
fn a_copy_that_is_taken_back_is_not_the_late_write_of_the_share() {
    // The watcher sees only the write that takes it back, before the job ends.
    let mut test = Test::new("ask", "always");
    test.world.borrow_mut().share_waits = Some(9_000);
    test.world.borrow_mut().done_waits = 600;
    test.copy("mine");
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    test.run(2_980);
    test.copy("private");
    test.run(200);
    assert_eq!(test.world.borrow().origin, Origin::Own);
    assert!(test.world.borrow().ended.is_some(), "not reported yet");
    test.phone_copies("incoming");
    test.run(3_000);
    assert_eq!(test.on_mac(), "", "never an older copy");
}

/// A share is over, and the write that takes back `exposed` lands 2 s after its
/// job gave up. This is before that.
fn late_withdrawal(outgoing: &str) -> Test {
    let mut test = Test::with(&format!(
        "incoming = \"ask\"\noutgoing = \"{outgoing}\"\n[[rules]]\ndirection = \"outgoing\"\napp = \"com.example.mine\"\npolicy = \"always\"\n"
    ));
    test.world.borrow_mut().app = Some("com.example.mine");
    test.copy("mine");
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    test.world.borrow_mut().withdrawal_waits = Some(2_000);
    test.world.borrow_mut().app = Some("com.example.other");
    test.run(200);
    test.copy("exposed");
    test.run(500);
    assert!(test.world.borrow().late_write.is_some());
    // What the daemon saw during the share cannot be undone.
    test.world.borrow_mut().seen.clear();
    test
}

#[test]
fn a_blocked_copy_stays_blocked_when_it_is_taken_back_late() {
    let mut test = late_withdrawal("ask");
    test.send(Message::Block(test.last_prompt().id));
    test.command(Command::Open {
        direction: Some(Direction::Outgoing),
        minutes: 10,
    })
    .unwrap();
    test.run(10_000);
    assert!(test.world.borrow().late_write.is_none());
    assert_eq!(test.on_mac(), "exposed");
    assert!(!test.seen("exposed") && !test.on_phone("exposed"));
    test.phone_copies("incoming");
    test.run(1_000);
    assert_eq!(test.on_mac(), "exposed", "still known");
}

#[test]
fn a_yes_stays_a_yes_when_the_copy_is_taken_back_late() {
    let mut test = late_withdrawal("ask");
    let prompts = test.world.borrow().prompts.last().unwrap().id;
    test.send(Message::Allow(prompts));
    test.run(10_000);
    assert_eq!(test.last_prompt().id, prompts, "asked once");
    assert!(test.seen("exposed"));
}

#[test]
fn a_copy_that_is_taken_back_during_a_pause_is_still_known() {
    // The pause comes after the end of the share, and before it.
    for after in [true, false] {
        let mut test = Test::new("ask", "manual");
        test.copy("mine");
        test.run(1_000);
        test.command(Command::Share { copy: None }).unwrap();
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.world.borrow_mut().withdrawal_waits = Some(1_000);
        test.copy("private");
        test.run(if after { 400 } else { 100 });
        test.command(Command::Pause).unwrap();
        let reads = test.world.borrow().reads;
        test.run(6_000);
        assert_eq!(test.world.borrow().origin, Origin::Own, "it landed");
        assert_eq!(test.world.borrow().reads, reads, "a pause reads nothing");
        test.command(Command::Resume).unwrap();
        test.run(1_000);
        test.phone_copies("incoming");
        test.run(1_000);
        assert_eq!(test.on_mac(), "private", "after the share: {after}");
    }
}

#[test]
fn a_copy_made_in_a_pause_is_not_the_one_that_is_taken_back() {
    for origin in [Origin::Local, Origin::Remote] {
        let mut test = Test::with(
            "incoming = \"always\"\noutgoing = \"ask\"\n[[rules]]\ndirection = \"outgoing\"\napp = \"com.example.mine\"\npolicy = \"always\"\n",
        );
        test.world.borrow_mut().app = Some("com.example.mine");
        test.copy("mine");
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.world.borrow_mut().withdrawal_waits = Some(5_000);
        test.world.borrow_mut().done_waits = 1_500;
        test.run(200);
        test.copy("exposed");
        test.run(200);
        test.command(Command::Pause).unwrap();
        test.world.borrow_mut().app = Some("com.example.other");
        test.world.borrow_mut().put(
            origin,
            match origin {
                Origin::Remote => marked("secret", REMOTE),
                _ => text("secret"),
            },
        );
        test.run(300);
        test.command(Command::Resume).unwrap();
        test.run(200);
        assert!(test.world.borrow().ended.is_some(), "not reported yet");
        test.run(10_000);
        assert_eq!(test.on_mac(), "secret");
        assert!(!test.seen("secret") && !test.on_phone("secret"));
        let asks = (origin == Origin::Local).then_some(Wait::Answer);
        assert_eq!(test.wait_of(Direction::Outgoing), asks);
    }
}

/// Runs until the next write. Whether the watcher has not seen it yet.
fn run_to_an_unseen_write(test: &mut Test) -> bool {
    let before = test.world.borrow().count;
    while test.world.borrow().count == before {
        test.run(STEP);
    }
    let world = test.world.borrow();
    assert_eq!(world.origin, Origin::Own);
    world.reported == before
}

#[test]
fn a_write_that_the_watcher_misses_still_counts() {
    // At any distance from its next look, and with the job over or not.
    let mut missed = [0; 3];
    for lands in (2_400..2_500).step_by(20).chain((4_000..4_100).step_by(20)) {
        let mut test = late_delivery(lands);
        if run_to_an_unseen_write(&mut test) {
            missed[0] += 1;
            test.phone_copies("incoming");
            test.run(4_000);
            assert_eq!(test.on_mac(), "allowed", "delivery at {lands} ms");
            assert_eq!(test.wait_of(Direction::Outgoing), None);
        }

        let mut test = Test::new("ask", "always");
        test.world.borrow_mut().share_waits = Some(lands);
        test.copy("mine");
        if run_to_an_unseen_write(&mut test) {
            missed[1] += 1;
            test.phone_copies("incoming");
            test.run(4_000);
            assert_eq!(test.on_mac(), "mine", "share at {lands} ms");
        }

        let mut test = Test::new("ask", "manual");
        test.copy("mine");
        test.run(1_000);
        test.world.borrow_mut().put_back_waits = Some(lands - 2_000);
        test.phone_copies("incoming");
        if run_to_an_unseen_write(&mut test) {
            missed[2] += 1;
            test.phone_copies("another");
            test.run(4_000);
            assert_eq!(test.on_mac(), "mine", "put-back at {lands} ms");
            assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
        }
    }
    assert!(missed.iter().all(|times| *times >= 6), "{missed:?}");
}

#[test]
fn a_copy_that_nobody_saw_does_not_bring_an_older_one_back() {
    let mut test = Test::new("ask", "manual");
    test.copy("mine");
    test.run(1_000);
    test.copy("unseen");
    test.phone_copies("incoming");
    test.run(1_000);
    assert_eq!(test.on_mac(), "");
}

#[test]
fn a_write_after_a_copy_in_the_last_moment_landed() {
    for done_waits in [0, 600] {
        let mut test = Test::new("ask", "manual");
        test.copy("before");
        test.run(1_000);
        test.phone_copies("allowed");
        test.run(1_000);
        test.world.borrow_mut().copy_in_the_gap = true;
        test.world.borrow_mut().done_waits = done_waits;
        test.send(Message::Allow(test.last_prompt().id));
        test.run(2_000);
        assert_eq!(test.on_mac(), "allowed");
        assert_eq!(test.wait_of(Direction::Outgoing), None, "{done_waits}");
        test.phone_copies("incoming");
        test.run(2_000);
        assert_eq!(test.on_mac(), "allowed", "delivery, {done_waits}");

        let mut test = Test::new("ask", "manual");
        test.copy("mine");
        test.run(1_000);
        test.world.borrow_mut().copy_in_the_gap = true;
        test.world.borrow_mut().done_waits = done_waits;
        for name in ["incoming", "another"] {
            test.phone_copies(name);
            test.run(2_000);
            assert_eq!(test.on_mac(), "mine", "put-back, {done_waits}");
            assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
        }

        // In time, and after the job gave up.
        for share_waits in [None, Some(2_500), Some(5_000)] {
            let mut test = Test::new("ask", "always");
            test.world.borrow_mut().copy_in_the_gap = true;
            test.world.borrow_mut().done_waits = done_waits;
            test.world.borrow_mut().share_waits = share_waits;
            test.copy("mine");
            test.run(9_000);
            test.phone_copies("incoming");
            test.run(2_000);
            assert_eq!(test.on_mac(), "mine", "share {share_waits:?}, {done_waits}");
        }
    }
}

#[test]
fn a_write_that_macos_refused_did_not_land() {
    for done_waits in [0, 600] {
        let mut test = Test::new("ask", "manual");
        test.copy("before");
        test.run(1_000);
        test.phone_copies("allowed");
        test.run(1_000);
        test.world.borrow_mut().refuses = true;
        test.world.borrow_mut().done_waits = done_waits;
        test.send(Message::Allow(test.last_prompt().id));
        test.run(2_000);
        assert_eq!(test.on_mac(), "");
        assert!(test.status().notice.unwrap().contains("not delivered"));
        test.phone_copies("incoming");
        test.run(2_000);
        // The allowed one never came, so the copy that made room for it is back.
        assert_eq!(test.on_mac(), "before", "{done_waits}");

        let mut test = Test::new("ask", "manual");
        test.copy("mine");
        test.run(1_000);
        test.world.borrow_mut().refuses = true;
        test.world.borrow_mut().done_waits = done_waits;
        test.phone_copies("incoming");
        test.run(4_000);
        assert_eq!(test.on_mac(), "");
        let shared = test.command(Command::Share { copy: None });
        assert!(shared.is_err(), "it is not there, {done_waits}");
    }
}

/// `copy` is made in `com.example.copied`, and then PasteGate resumes while
/// `com.example.front` is in front. macOS shares nothing during the pause.
/// Whether the copy crossed, for every moment of the copy.
fn crosses_after_a_pause(default: &str, copied: &str, front: &str) -> Option<bool> {
    let rules = [("copied", copied), ("front", front)]
        .into_iter()
        .filter(|(_, policy)| !policy.is_empty())
        .map(|(app, policy)| {
            format!(
                "[[rules]]\ndirection = \"outgoing\"\napp = \"com.example.{app}\"\npolicy = \"{policy}\"\n"
            )
        })
        .collect::<String>();
    let mut crossed = BTreeSet::new();
    for moment in ["before", "just before", "at once", "in the pause"] {
        let mut test = Test::with(&format!(
            "incoming = \"never\"\noutgoing = \"{default}\"\n{rules}"
        ));
        test.world.borrow_mut().found.outgoing = Gate::Closed;
        test.world.borrow_mut().app = Some("com.example.copied");
        match moment {
            "before" => {
                test.copy("copy");
                test.run(1_000);
                test.command(Command::Pause).unwrap();
            }
            "just before" => {
                test.copy("copy");
                test.run(100);
                test.command(Command::Pause).unwrap();
            }
            "at once" => {
                // Not long after another one, so the pause has to wait.
                test.copy("earlier");
                test.run(1_010);
                test.command(Command::Pause).unwrap();
                test.copy("copy");
                // So the pause counts it before the watcher reports it.
                test.command(Command::Status).unwrap();
                let count = test.world.borrow().count;
                assert_eq!(test.controller.as_ref().unwrap().last.count, count);
            }
            _ => {
                test.command(Command::Pause).unwrap();
                test.run(5_000);
                test.copy("copy");
            }
        }
        test.run(5_000);
        assert_eq!(test.status().state, State::Paused);
        assert!(!test.seen("copy"), "{moment}");
        test.world.borrow_mut().app = Some("com.example.front");
        test.command(Command::Resume).unwrap();
        test.run(8_000);
        crossed.insert(test.seen("copy"));
    }
    (crossed.len() == 1).then(|| crossed.contains(&true))
}

#[test]
fn a_copy_of_a_never_app_does_not_cross_after_a_pause() {
    for default in ["ask", "always"] {
        for front in ["always", ""] {
            let crosses = crosses_after_a_pause(default, "never", front);
            assert_eq!(crosses, Some(false), "{default} {front}");
        }
    }
}

#[test]
fn a_copy_of_an_always_app_crosses_after_a_pause() {
    for front in ["never", "ask", ""] {
        let crosses = crosses_after_a_pause("ask", "always", front);
        assert_eq!(crosses, Some(true), "{front}");
    }
}

#[test]
fn the_default_decides_after_a_pause_about_an_app_without_a_rule() {
    for (default, crosses) in [("always", true), ("ask", false), ("never", false)] {
        for front in ["always", "never"] {
            let crossed = crosses_after_a_pause(default, "", front);
            assert_eq!(crossed, Some(crosses), "{default} {front}");
        }
    }
}

#[test]
fn a_copy_that_gets_new_marks_keeps_its_app() {
    // The mark comes after the decision, and then another app is in front.
    let mut test = Test::with(
        "incoming = \"never\"\noutgoing = \"always\"\n[[rules]]\ndirection = \"outgoing\"\napp = \"com.example.front\"\npolicy = \"never\"\n",
    );
    test.world.borrow_mut().app = Some("com.example.copied");
    test.copy("copy");
    test.run(1_000);
    let mark = "org.nspasteboard.AutoGeneratedType";
    test.world.borrow_mut().content = marked("copy", mark);
    test.world.borrow_mut().app = Some("com.example.front");
    test.run(8_000);
    assert!(test.seen("copy"));
}

#[test]
fn an_exposed_copy_keeps_its_app() {
    let mut test = Test::with(
        "incoming = \"never\"\noutgoing = \"ask\"\n[[rules]]\ndirection = \"outgoing\"\napp = \"com.example.front\"\npolicy = \"always\"\n",
    );
    test.world.borrow_mut().app = Some("com.example.front");
    test.copy("mine");
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    test.world.borrow_mut().app = Some("com.example.copied");
    test.copy("private");
    test.run(200);
    test.world.borrow_mut().app = Some("com.example.front");
    test.run(200);
    assert_eq!(test.status().problems.len(), 1, "it was exposed");
    // What the daemon saw during the share cannot be undone.
    test.world.borrow_mut().seen.clear();
    test.run(8_000);
    assert!(!test.seen("private"));
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Answer));
}

#[test]
fn a_newer_copy_keeps_its_app_when_an_exposed_one_is_reported_later() {
    let mut test = Test::with(
        "incoming = \"never\"\noutgoing = \"ask\"\n[[rules]]\ndirection = \"outgoing\"\napp = \"com.example.front\"\npolicy = \"always\"\n",
    );
    test.world.borrow_mut().app = Some("com.example.front");
    test.copy("mine");
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    test.world.borrow_mut().done_waits = 600;
    test.world.borrow_mut().app = Some("com.example.copied");
    test.copy("exposed");
    test.run(500);
    test.copy("private");
    test.run(100);
    assert!(test.world.borrow().ended.is_some(), "not reported yet");
    test.world.borrow_mut().app = Some("com.example.front");
    test.run(10_000);
    assert!(!test.seen("private"));
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Answer));
}

#[test]
fn an_arrival_during_a_share_that_another_app_raced_keeps_the_shared_copy() {
    // The watcher sees our write first, or only the arrival after it.
    for at in (0..280).step_by(20) {
        let mut test = Test::new("ask", "always");
        test.world.borrow_mut().copy_in_the_gap = true;
        test.copy("mine");
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.run(at);
        test.phone_copies("incoming");
        test.run(4_000);
        assert_eq!(test.on_mac(), "mine", "at {at} ms");
        test.phone_copies("another");
        test.run(1_000);
        assert_eq!(test.on_mac(), "mine", "at {at} ms, again");
    }
}

#[test]
fn two_arrivals_during_a_share_keep_the_shared_copy() {
    let mut test = Test::new("ask", "always");
    test.copy("mine");
    test.world.borrow_mut().done_waits = 1_000;
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    for name in ["incoming", "another"] {
        test.phone_copies(name);
        test.run(400);
    }
    assert!(matches!(
        test.world.borrow().ended,
        Some((Outcome::Shared(_), _))
    ));
    assert_eq!(test.world.borrow().prompts.len(), 2, "both reported first");
    test.run(6_000);
    assert_eq!(test.on_mac(), "mine");
}

#[test]
fn a_read_that_ends_late_does_not_replace_a_late_delivery() {
    for lands in (3_200..5_500).step_by(100) {
        // Nothing was there before, so the look after the pause reads again.
        let mut test = Test::new("ask", "never");
        test.phone_copies("allowed");
        test.run(1_000);
        test.world.borrow_mut().late_delivery = Some(lands);
        test.send(Message::Allow(test.last_prompt().id));
        test.run(3_100);
        test.world.borrow_mut().done_waits = 500;
        test.command(Command::Pause).unwrap();
        test.command(Command::Resume).unwrap();
        test.run(4_000);
        assert_eq!(test.on_mac(), "allowed");
        test.phone_copies("incoming");
        test.run(3_000);
        assert_eq!(test.on_mac(), "allowed", "lands after {lands} ms");
    }
}

#[test]
fn an_arrival_that_a_look_sees_again_keeps_the_earlier_copy() {
    let mut test = Test::new("ask", "never");
    test.copy("mine");
    test.run(1_000);
    test.command(Command::Pause).unwrap();
    test.run(5_000);
    test.world.borrow_mut().done_waits = 300;
    test.command(Command::Resume).unwrap();
    test.phone_copies("incoming");
    test.run(200);
    assert_eq!(test.on_mac(), "incoming");
    assert_eq!(test.world.borrow().prompts.len(), 1, "reported first");
    assert!(matches!(
        test.world.borrow().ended,
        Some((Outcome::Looked(_), _))
    ));
    for name in ["incoming", "another"] {
        test.run(2_000);
        assert_eq!(test.on_mac(), "mine", "after {name}");
        test.phone_copies("another");
    }
    test.run(2_000);
    assert_eq!(test.on_mac(), "mine");
}

#[test]
fn an_arrival_right_after_a_read_keeps_what_it_read() {
    let mut test = Test::new("ask", "never");
    test.world.borrow_mut().done_waits = 400;
    test.copy("mine");
    while !matches!(
        test.world.borrow().ended,
        Some((Outcome::Read(_, Ok(_)), _))
    ) {
        test.run(STEP);
    }
    test.phone_copies("incoming");
    test.run(3_000);
    assert_eq!(test.on_mac(), "mine");
}

#[test]
fn a_second_arrival_during_the_download_of_the_first_keeps_the_earlier_copy() {
    for outgoing in ["never", "manual"] {
        let mut test = Test::new("ask", outgoing);
        test.copy("mine");
        test.run(1_000);
        test.world.borrow_mut().download = 2_000;
        test.phone_copies("incoming");
        test.run(1_000);
        test.phone_copies("another");
        test.run(8_000);
        assert_eq!(test.on_mac(), "mine");
        assert_eq!(test.wait_of(Direction::Incoming), Some(Wait::Answer));
        let waits = (outgoing == "manual").then_some(Wait::Command);
        assert_eq!(test.wait_of(Direction::Outgoing), waits);
    }

    // What arrived in a pause was let in, so nothing older comes back over it.
    let mut test = Test::new("ask", "never");
    test.copy("mine");
    test.run(1_000);
    test.command(Command::Pause).unwrap();
    test.run(5_000);
    test.phone_copies("let in");
    test.run(1_000);
    test.command(Command::Resume).unwrap();
    test.phone_copies("incoming");
    test.run(2_000);
    assert_ne!(test.on_mac(), "mine");
}

#[test]
fn a_late_change_of_marks_does_not_report_a_newer_arrival_twice() {
    let mut test = Test::new("ask", "always");
    test.world.borrow_mut().done_waits = 1_000;
    // So the arrival stays, and the next look finds it.
    test.world.borrow_mut().writes_full = true;
    test.copy("mine");
    while !matches!(test.world.borrow().busy, Some((Job::Share { .. }, _))) {
        test.run(STEP);
        let is_due = test.world.borrow().ms - test.world.borrow().changed_at == 1_500;
        if is_due {
            let mark = "org.nspasteboard.AutoGeneratedType";
            test.world.borrow_mut().content = marked("mine", mark);
        }
    }
    test.run(100);
    assert!(matches!(
        test.world.borrow().ended,
        Some((Outcome::MarksChanged(_), _))
    ));
    test.command(Command::Pause).unwrap();
    test.command(Command::Resume).unwrap();
    test.phone_copies("incoming");
    test.run(8_000);
    let arrivals = test
        .world
        .borrow()
        .prompts
        .iter()
        .map(|prompt| prompt.id)
        .collect::<BTreeSet<_>>();
    assert_eq!(arrivals.len(), 1);
}

#[test]
fn a_put_back_of_nothing_ends_the_wait_of_the_copy_before() {
    for (put_back_waits, done_waits) in [(None, 0), (None, 600), (Some(500), 0)] {
        let mut test = Test::new("ask", "manual");
        // So nothing is known to put back.
        test.world.borrow_mut().access = Access::Denied;
        test.copy("mine");
        test.run(1_000);
        assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
        test.world.borrow_mut().put_back_waits = put_back_waits;
        test.world.borrow_mut().done_waits = done_waits;
        test.phone_copies("incoming");
        test.run(2_000);
        assert_eq!(test.on_mac(), "");
        assert_eq!(test.wait_of(Direction::Outgoing), None);
    }
}

#[test]
fn a_blocked_copy_that_cannot_be_removed_is_never_read_or_put_back() {
    // It comes while the app runs, or in a pause that counts it before the
    // watcher reports it.
    for in_a_pause in [false, true] {
        let mut test = Test::with(
            "incoming = \"always\"\noutgoing = \"never\"\n[[rules]]\ndirection = \"incoming\"\nkind = \"text\"\npolicy = \"never\"\n",
        );
        test.copy("mine");
        test.run(1_010);
        test.world.borrow_mut().writes_full = true;
        if in_a_pause {
            test.command(Command::Pause).unwrap();
            test.phone_copies("blocked");
            test.command(Command::Status).unwrap();
            let count = test.world.borrow().count;
            assert_eq!(test.controller.as_ref().unwrap().last.count, count);
            test.run(5_000);
            test.command(Command::Resume).unwrap();
        } else {
            test.phone_copies("blocked");
        }
        test.run(500);
        assert_eq!(test.on_mac(), "blocked");
        let reads = test.world.borrow().reads;
        test.command(Command::Set {
            direction: Direction::Outgoing,
            policy: Policy::Ask,
        })
        .unwrap();
        test.run(500);
        assert_eq!(test.world.borrow().reads, reads);
        test.world.borrow_mut().writes_full = false;
        test.run(20_000);
        assert_ne!(test.on_mac(), "blocked");
        test.phone_copies("another");
        test.run(1_000);
        assert_ne!(test.on_mac(), "blocked");
    }
}

#[test]
fn a_copy_is_read_when_a_window_can_need_it() {
    let mut test = Test::new("never", "never");
    test.copy("mine");
    test.run(1_000);
    test.command(Command::Open {
        direction: Some(Direction::Incoming),
        minutes: 10,
    })
    .unwrap();
    test.run(1_000);
    // A window lets no secret in, so this one goes off the clipboard.
    let secret = Content::new().with(TEXT, "secret");
    test.phone_sends(Snapshot::new(vec![
        secret.with(REMOTE, "").with(CONCEALED, ""),
    ]));
    test.run(1_000);
    assert_eq!(test.on_mac(), "mine");
}

#[test]
fn a_prompt_shows_the_size_of_a_copy_that_was_taken_back_late() {
    // The write lands around the end of the job.
    for waits in (400..700).step_by(10) {
        let mut test = Test::new("never", "ask");
        test.copy("mine");
        test.run(1_000);
        test.send(Message::Allow(test.last_prompt().id));
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.world.borrow_mut().withdrawal_waits = Some(waits);
        test.world.borrow_mut().done_waits = 600;
        test.copy("exposed");
        test.run(4_000);
        assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Answer));
        assert!(test.last_prompt().size.is_some(), "{waits}");
    }
}

#[test]
fn a_copy_that_was_exposed_is_not_taken_for_the_shared_one() {
    let mut taken_back = 0;
    for left in (STEP..=200).step_by(STEP as usize) {
        let mut test = Test::new("ask", "always");
        test.world.borrow_mut().share_waits = Some(9_000);
        test.copy("mine");
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.run(3_000 - left);
        test.copy("private");
        let count = test.world.borrow().count + 1;
        while test.world.borrow().reported != count {
            test.run(STEP);
        }
        // The next arrival comes before anything can read that copy.
        test.phone_copies("incoming");
        test.run(1_000);
        assert_ne!(test.on_mac(), "mine", "{left}");
        taken_back += usize::from(test.on_mac().is_empty());
    }
    assert!(taken_back > 0, "no arrival was that early");
}

#[test]
fn a_late_share_lands_also_when_its_gate_did_not_close() {
    let mut test = Test::new("ask", "always");
    test.world.borrow_mut().overridden = true;
    test.world.borrow_mut().share_waits = Some(5_000);
    test.copy("mine");
    test.run(10_000);
    assert_eq!(test.world.borrow().origin, Origin::Own, "it landed");
    test.phone_copies("incoming");
    test.run(1_000);
    assert_eq!(test.on_mac(), "mine");
}

#[test]
fn a_job_that_wrote_nothing_leaves_no_write_to_wait_for() {
    let mut test = Test::new("ask", "manual");
    test.copy("before");
    test.run(1_000);
    test.phone_copies("allowed");
    test.run(1_000);
    test.world.borrow_mut().writes_full = true;
    test.send(Message::Allow(test.last_prompt().id));
    test.run(500);
    assert!(test.status().notice.unwrap().contains("not delivered"));
    assert!(!test.waits_for_a_write());
}

#[test]
fn a_copy_is_read_when_new_settings_can_need_it() {
    // During a share that writes in time, before its job gives up, or after it.
    // And without any share.
    for (outgoing, waits) in [
        ("always", None),
        ("always", Some(2_500)),
        ("always", Some(5_000)),
        ("never", None),
    ] {
        for at in [20, 250, 600] {
            let mut test = Test::new("always", outgoing);
            test.world.borrow_mut().share_waits = waits;
            test.copy("mine");
            test.run(1_500);
            while outgoing == "always" && test.gates().1 == Gate::Closed {
                test.run(STEP);
            }
            test.run(at);
            test.command(Command::Set {
                direction: Direction::Incoming,
                policy: Policy::Ask,
            })
            .unwrap();
            test.run(6_000);
            test.phone_copies("incoming");
            test.run(1_000);
            assert_eq!(test.on_mac(), "mine", "{outgoing} {waits:?} at {at} ms");
        }
    }
}

#[test]
fn a_put_back_that_a_newer_copy_ends_is_forgotten() {
    let mut test = Test::new("ask", "manual");
    // So nothing is known to put back.
    test.world.borrow_mut().access = Access::Denied;
    test.world.borrow_mut().put_back_waits = Some(2_000);
    test.phone_copies("incoming");
    test.run(1_000);
    assert!(test.waits_for_a_write());
    test.copy("mine");
    test.run(3_000);
    assert!(test.world.borrow().late_write.is_none());
    assert_eq!(test.on_mac(), "mine");
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
    assert!(!test.waits_for_a_write());
    // Another write of ours says nothing about that put-back.
    test.world.borrow_mut().put(Origin::Own, text("mine"));
    test.run(200);
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Command));
}

#[test]
fn an_allowed_copy_still_comes_when_the_app_pauses_or_quits() {
    for quits in [false, true] {
        let mut test = allowed_behind_a_share();
        if quits {
            test.send(Message::Quit);
        } else {
            test.command(Command::Pause).unwrap();
        }
        test.run(10_000);
        assert_eq!(test.on_mac(), "allowed", "quits: {quits}");
        assert_eq!(test.wait_of(Direction::Incoming), None, "quits: {quits}");
        assert!(!test.seen("allowed"), "never offered back");
        if quits {
            assert!(test.world.borrow().finished);
        } else {
            assert_eq!(test.status().state, State::Paused);
        }
    }
}

/// What a click on this item does, in a menu that opened now.
fn menu_item(test: &Test, wanted: &str) -> Command {
    menu::entries(&test.status())
        .into_iter()
        .find_map(|entry| match entry {
            Entry::Item {
                title,
                action: Action::Do(command),
                ..
            } if title.trim() == wanted => Some(command),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {wanted} in the menu"))
}

#[test]
fn a_click_in_an_open_menu_never_releases_a_copy_that_came_later() {
    for (direction, name) in [
        (Direction::Outgoing, "Share Now"),
        (Direction::Incoming, "Accept Now"),
    ] {
        // The new copy comes at every moment before the click, also when the
        // app has not noticed it yet.
        for noticed in [0, 50, 150, 300, 1_000] {
            let mut test = with_policy(direction, Policy::Manual);
            test.copies(direction, "shown");
            test.run(1_000);
            let click = menu_item(&test, name);
            test.copies(direction, "unseen");
            test.run(noticed);
            let answer = test.command(click);
            let problem = answer.expect_err("refused");
            if noticed >= 300 {
                assert!(problem.contains("newer copy"), "{problem}");
            }
            test.run(10_000);
            let case = format!("{name} after {noticed} ms");
            assert!(!test.seen("unseen") && !test.seen("shown"), "{case}");
            if direction == Direction::Incoming {
                assert_ne!(test.on_mac(), "unseen", "{case}");
            }
            assert_eq!(test.wait_of(direction), Some(Wait::Command), "{case}");
            // A menu that opens now shows the new copy.
            test.command(menu_item(&test, name)).unwrap();
            test.run(5_000);
            assert!(test.crossed(direction, "unseen"), "{case}");
        }
    }
}

#[test]
fn a_cancel_in_an_open_menu_leaves_a_copy_that_came_later() {
    for direction in Direction::ALL {
        let mut test = with_policy(direction, Policy::Manual);
        test.copies(direction, "shown");
        test.run(1_000);
        let click = menu_item(&test, "Cancel");
        test.copies(direction, "newer");
        test.run(1_000);
        assert!(test.command(click).is_err());
        assert_eq!(test.wait_of(direction), Some(Wait::Command));
        test.command(menu_item(&test, "Cancel")).unwrap();
        assert_eq!(test.wait_of(direction), None);
    }
}

#[test]
fn a_menu_item_still_works_after_an_incoming_copy_came_and_went() {
    // The same copy is back under another change count.
    let mut test = Test::new("ask", "manual");
    test.copy("mine");
    test.run(1_000);
    let click = menu_item(&test, "Share Now");
    test.phone_copies("incoming");
    test.run(1_000);
    assert_eq!(test.on_mac(), "mine");
    test.command(click).unwrap();
    test.run(5_000);
    assert!(test.crossed(Direction::Outgoing, "mine"));
}

#[test]
fn a_rule_that_lets_copies_through_shows_in_the_icon() {
    use crate::status::Look;
    let icon = |policy| {
        let rule = format!("[[rules]]\nkind = \"image\"\npolicy = \"{policy}\"\n");
        let test = Test::with(&format!(
            "incoming = \"never\"\noutgoing = \"never\"\n{rule}"
        ));
        test.status().look()
    };
    assert_eq!(icon("always"), Look::Open);
    assert_eq!(icon("never"), Look::Closed);
}

// ---- Time ----

#[test]
fn sleep_counts_for_prompts_and_windows() {
    let mut test = Test::new("never", "ask");
    test.copy("a");
    test.run(1_000);
    let prompt = test.last_prompt();
    test.sleep(60_000);
    test.send(Message::Allow(prompt.id));
    test.run(5_000);
    assert!(!test.seen("a"));

    test.command(Command::Open {
        direction: None,
        minutes: 5,
    })
    .unwrap();
    assert_eq!(test.gates().0, Gate::Open);
    test.sleep(6 * 60_000);
    assert_eq!(
        test.gates().0,
        Gate::Closed,
        "closed at once after the sleep"
    );
    test.copy("b");
    test.run(5_000);
    assert!(!test.seen("b"));
}

#[test]
fn a_window_opens_both_gates_for_its_time_only() {
    let mut test = Test::new("never", "never");
    assert_eq!(test.gates(), (Gate::Closed, Gate::Closed));
    test.copy("before");
    test.run(1_000);
    test.command(Command::Open {
        direction: None,
        minutes: 1,
    })
    .unwrap();
    test.run(5_000);
    assert!(!test.seen("before"), "it covers only new copies");
    test.copy("inside");
    test.run(5_000);
    assert!(test.crossed(Direction::Outgoing, "inside"));
    test.phone_copies("incoming");
    test.run(1_000);
    assert_eq!(test.on_mac(), "incoming");

    // It goes on after a restart, and ends at its original time.
    test.kill();
    test.launch();
    assert!(test.status().outgoing.window_ends_ms.is_some());
    test.run(50_000);
    assert_eq!(test.gates(), (Gate::Closed, Gate::Closed));
    test.copy("after");
    test.run(5_000);
    assert!(!test.seen("after"));
    test.phone_copies("late");
    test.run(1_000);
    assert_eq!(test.on_mac(), "after");
}

#[test]
fn a_window_does_not_cover_what_was_there_at_the_start_or_after_a_pause() {
    for resume in [false, true] {
        for direction in Direction::ALL {
            let mut test = Test::new("never", "never");
            let open = Command::Open {
                direction: None,
                minutes: 5,
            };
            test.command(open).unwrap();
            test.run(3_000);
            if resume {
                test.command(Command::Pause).unwrap();
                test.run(5_000);
                assert_eq!(test.status().state, State::Paused);
            } else {
                test.kill();
            }
            {
                let mut world = test.world.borrow_mut();
                // Nobody offers it: only what the app does counts here.
                world.gates.outgoing = Gate::Closed;
                match direction {
                    Direction::Incoming => world.put(Origin::Remote, marked("found", REMOTE)),
                    Direction::Outgoing => world.put(Origin::Local, text("found")),
                };
            }
            if resume {
                test.command(Command::Resume).unwrap();
            } else {
                test.launch();
            }
            let status = test.status();
            assert!(status.side(direction).window_ends_ms.is_some());
            test.run(10_000);
            let crossed = test.crossed(direction, "found");
            assert!(!crossed, "{direction:?}, resume: {resume}");

            // The window still covers a new copy.
            test.copies(direction, "new");
            test.run(5_000);
            let crossed = test.crossed(direction, "new");
            assert!(crossed, "{direction:?}, resume: {resume}");
        }
    }
}

#[test]
fn a_copy_made_before_the_first_look_is_new() {
    let mut test = Test::new("never", "never");
    test.command(Command::Open {
        direction: None,
        minutes: 5,
    })
    .unwrap();
    test.run(3_000);
    test.kill();
    test.launch();
    test.copy("new");
    test.run(5_000);
    assert!(test.crossed(Direction::Outgoing, "new"));
}

#[test]
fn a_window_that_could_not_be_saved_is_shown_and_saved_later() {
    let mut test = Test::new("never", "never");
    test.command(Command::Open {
        direction: None,
        minutes: 5,
    })
    .unwrap();
    test.run(1_000);
    let file = test.paths().state();
    let window_open = std::fs::read(&file).unwrap();
    // A folder with this name cannot be replaced by a file.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let answer = test.command(Command::End { direction: None }).unwrap();
    assert!(answer.contains("could not be saved"), "{answer}");
    assert!(answer.contains("can open again"), "{answer}");
    assert_eq!(test.gates(), (Gate::Closed, Gate::Closed), "closed anyway");
    test.run(3_000);
    let problems = test.status().problems;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].contains("a window you ended can open again"),
        "{problems:?}"
    );

    // As it would be after a failed write: the old file is still there.
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, window_open).unwrap();
    test.run(1_500);
    assert_eq!(test.status().problems, Vec::<String>::new());
    let answer = test.command(Command::End { direction: None }).unwrap();
    assert_eq!(
        answer,
        "the timed window is over, and this is saved for a restart"
    );
    test.kill();
    test.launch();
    assert!(test.status().outgoing.window_ends_ms.is_none());
}

// ---- The configuration ----

#[test]
fn a_config_edit_never_releases_a_waiting_copy() {
    for direction in Direction::ALL {
        let mut test = with_policy(direction, Policy::Manual);
        test.copies(direction, "a");
        test.run(1_000);
        // Somebody edits the file by hand.
        test.write_config("incoming = \"always\"\noutgoing = \"always\"\n");
        test.run(10_000);
        assert!(!test.crossed(direction, "a"), "{direction:?}");
        assert!(test.status().notice.unwrap().contains("Copy it again"));
        test.copies(direction, "b");
        test.run(5_000);
        assert!(test.crossed(direction, "b"), "{direction:?}");
    }
}

#[test]
fn a_config_edit_stops_a_copy_that_is_about_to_cross() {
    let mut test = Test::new("never", "always");
    test.copy("a");
    test.run(700);
    test.edit(Edit::Default(Direction::Outgoing, Policy::Never))
        .unwrap();
    test.run(5_000);
    assert!(!test.seen("a"));
}

#[test]
fn an_invalid_file_keeps_the_last_valid_settings_and_shows_the_line() {
    let mut test = Test::new("always", "never");
    test.write_config("incoming = \"always\"\noutgoing = \"sometimes\"\n");
    test.run(1_500);
    let settings = test.world.borrow().settings.clone();
    assert!(settings.error.unwrap().contains("line 2"));
    assert!(settings.valid.is_some());
    assert!(test.status().problems[0].contains("line 2"));
    assert_eq!(test.gates(), (Gate::Open, Gate::Closed));
    test.copy("a");
    test.run(5_000);
    assert!(!test.seen("a"));
    test.write_config("incoming = \"never\"\noutgoing = \"never\"\n");
    test.run(1_500);
    assert!(test.status().problems.is_empty());
    assert_eq!(test.gates(), (Gate::Closed, Gate::Closed));
}

#[test]
fn without_any_valid_file_both_gates_are_closed() {
    let mut test = Test::with("incoming = 1\n");
    assert_eq!(test.gates(), (Gate::Closed, Gate::Closed));
    let open = Command::Open {
        direction: None,
        minutes: 5,
    };
    assert!(test.command(open).is_err());
    test.copy("a");
    test.run(5_000);
    assert!(!test.seen("a"));
    assert_eq!(test.gates(), (Gate::Closed, Gate::Closed));
}

#[test]
fn a_rule_about_the_app_or_the_text_decides() {
    let mut test = Test::with(
        "incoming = \"never\"\noutgoing = \"always\"\n[[rules]]\ndirection = \"outgoing\"\napp = \"com.example.bank\"\npolicy = \"never\"\n[[rules]]\ndirection = \"outgoing\"\npattern = '^\\d{6}$'\npolicy = \"never\"\n",
    );
    test.world.borrow_mut().app = Some("com.example.bank");
    test.copy("a");
    test.run(5_000);
    test.world.borrow_mut().app = Some("com.example.editor");
    test.copy("123456");
    test.run(5_000);
    test.copy("b");
    test.run(5_000);
    assert!(!test.seen("a") && !test.seen("123456"));
    assert!(test.crossed(Direction::Outgoing, "b"));

    // When nobody knows the app, the rule could apply. So nothing crosses.
    test.world.borrow_mut().app = None;
    test.copy("c");
    test.run(5_000);
    assert!(!test.seen("c"));
    assert_eq!(test.wait_of(Direction::Outgoing), Some(Wait::Fact));
}

#[test]
fn the_state_never_holds_the_content_or_the_app() {
    let mut test = Test::new("ask", "ask");
    test.world.borrow_mut().app = Some("com.example.secret-app");
    test.copy("content-1");
    test.run(1_000);
    let id = test.last_prompt().id;
    let shown = format!("{:?} {:?}", test.status(), test.last_prompt());
    assert!(!shown.contains("content-1") && !shown.contains("secret-app"));
    // Only the preview has it.
    let (sender, receiver) = mpsc::channel();
    let reply: PreviewReply = Box::new(move |content| sender.send(content).unwrap());
    test.send(Message::Preview(id, reply));
    let preview = receiver.try_recv().unwrap().unwrap();
    assert_eq!(preview.text(), Some("content-1"));
}

/// Takes every arrival off again, but cannot start a write.
fn stuck_arrival(outgoing: &str) -> Test {
    let mut test = Test::new("ask", outgoing);
    test.copy("mine");
    test.run(5_000);
    test.world.borrow_mut().writes_full = true;
    test.phone_copies("incoming");
    test.run(300);
    assert_eq!(test.on_mac(), "incoming", "it is stuck");
    test
}

#[test]
fn a_newer_arrival_over_a_stuck_one_keeps_the_earlier_copy() {
    let mut test = stuck_arrival("never");
    test.world.borrow_mut().writes_full = false;
    test.phone_copies("another");
    test.run(1_000);
    assert_eq!(test.on_mac(), "mine");

    // Also when the user let the stuck one in, and that failed as well.
    let mut test = stuck_arrival("never");
    test.send(Message::Allow(test.last_prompt().id));
    test.run(100);
    assert!(!test.waits_for_a_write(), "the delivery failed");
    test.world.borrow_mut().writes_full = false;
    test.phone_copies("another");
    test.run(1_000);
    assert_eq!(test.on_mac(), "mine");
}

#[test]
fn a_newer_arrival_during_a_late_put_back_keeps_the_earlier_copy() {
    let mut test = Test::new("ask", "never");
    test.copy("mine");
    test.run(1_000);
    test.world.borrow_mut().put_back_waits = Some(5_000);
    test.phone_copies("incoming");
    test.run(2_000);
    test.phone_copies("another");
    test.run(8_000);
    assert_eq!(test.on_mac(), "mine");
}

#[test]
fn the_removal_of_a_stuck_arrival_does_not_race_its_delivery() {
    let mut test = stuck_arrival("never");
    // The user lets it in, and macOS makes that write wait.
    test.world.borrow_mut().writes_full = false;
    test.world.borrow_mut().late_delivery = Some(5_000);
    test.send(Message::Allow(test.last_prompt().id));
    // Nothing else writes over it meanwhile.
    test.run(4_500);
    assert_eq!(test.world.borrow().count, 9, "no other write");
    test.run(3_000);
    assert_eq!(test.on_mac(), "incoming", "the user let it in");
    test.phone_copies("another");
    test.run(1_000);
    assert_eq!(test.on_mac(), "incoming");
}

#[test]
fn a_share_behind_a_delivery_that_cannot_start_does_not_spin() {
    // `run` fails when the controller wants a call for a time that is over.
    let mut test = Test::new("manual", "always");
    test.phone_copies("incoming");
    test.run(1_000);
    test.world.borrow_mut().put_back_waits = Some(9_000);
    test.phone_copies("late");
    test.run(4_000);
    // This ends the late put-back, but macOS still waits with it.
    test.copy("mine");
    test.run(1_500);
    test.command(Command::Accept { copy: None }).unwrap();
    test.run(2_000);
    assert_eq!(test.on_mac(), "mine", "the delivery waits");
    test.run(8_000);
    assert_eq!(test.on_mac(), "late");
}

#[test]
fn a_share_that_timed_out_and_was_raced_keeps_the_shared_copy() {
    // The share lands 100 ms before its job gives up, over a copy that another
    // app made in the last moment. Then an item arrives.
    for done_waits in [0, 600] {
        for arrives in [2_950, 3_050, 3_500, 4_000] {
            let mut test = Test::new("ask", "always");
            test.world.borrow_mut().share_waits = Some(2_900);
            test.world.borrow_mut().copy_in_the_gap = true;
            test.world.borrow_mut().done_waits = done_waits;
            test.copy("mine");
            while test.gates().1 == Gate::Closed {
                test.run(STEP);
            }
            test.run(arrives);
            assert_eq!(test.on_mac(), "mine", "the share landed");
            for name in ["incoming", "another"] {
                test.phone_copies(name);
                test.run(2_000);
                let found = test.on_mac();
                assert_eq!(found, "mine", "{name}, {done_waits}, {arrives}");
            }
            assert!(!test.seen("incoming") && !test.seen("another"));
        }
    }
}

#[test]
fn a_copy_that_nobody_saw_during_a_share_does_not_bring_the_shared_one_back() {
    for done_waits in [0, 600] {
        let mut test = Test::new("ask", "always");
        test.world.borrow_mut().done_waits = done_waits;
        test.copy("mine");
        while test.gates().1 == Gate::Closed {
            test.run(STEP);
        }
        test.copy("unseen");
        test.phone_copies("incoming");
        test.run(4_000);
        assert_eq!(test.on_mac(), "", "the older copy is not the last one");
    }
}

#[test]
fn a_raced_share_that_timed_out_is_known_before_the_next_write() {
    // An allowed item cannot be delivered after it, and that must not hide
    // where the shared copy is.
    let mut test = Test::new("manual", "always");
    test.phone_copies("incoming");
    test.run(1_000);
    test.copy("mine");
    test.world.borrow_mut().share_waits = Some(2_900);
    test.world.borrow_mut().copy_in_the_gap = true;
    while test.gates().1 == Gate::Closed {
        test.run(STEP);
    }
    test.command(Command::Accept { copy: None }).unwrap();
    test.world.borrow_mut().writes_full = true;
    test.run(4_000);
    assert_eq!(test.wait_of(Direction::Incoming), None, "it failed");
    test.world.borrow_mut().writes_full = false;
    test.phone_copies("another");
    test.run(1_000);
    assert_eq!(test.on_mac(), "mine");
}

/// macOS clears the clipboard and takes the content in two steps, and nobody can
/// join them. So the copy that comes between them stays, and ours is refused.
#[test]
fn a_copy_inside_our_write_never_leaks_and_never_brings_back_a_wrong_one() {
    for write in ["put-back", "share", "delivery"] {
        for origin in [Origin::Local, Origin::Remote] {
            for done_waits in [0, 300, 1_000] {
                let case = format!("{write}, {origin:?}, {done_waits}");
                let outgoing = if write == "share" { "always" } else { "never" };
                let mut test = Test::new("ask", outgoing);
                test.world.borrow_mut().done_waits = done_waits;
                let copy = match origin {
                    Origin::Local => text("newer"),
                    _ => marked("newer", REMOTE),
                };
                test.copy("mine");
                if write != "share" {
                    test.run(3_000);
                    test.phone_copies("incoming");
                }
                if write == "delivery" {
                    test.run(3_000);
                }
                // The first write from now on.
                test.world.borrow_mut().copy_inside_the_write = Some((origin, copy));
                if write == "delivery" {
                    test.send(Message::Allow(test.last_prompt().id));
                }
                test.run(9_000);
                assert!(
                    test.world.borrow().copy_inside_the_write.is_none(),
                    "{case}"
                );
                // The user's own copy stays, also after the next arrival. An
                // arrival goes, and what our write took away comes back.
                let right = match origin {
                    Origin::Local => "newer",
                    _ => "mine",
                };
                for name in ["", "another"] {
                    if !name.is_empty() {
                        test.phone_copies(name);
                        test.run(5_000);
                    }
                    assert_eq!(test.on_mac(), right, "{case}, {name:?}");
                }
                let world = test.world.borrow();
                for name in ["incoming", "another"] {
                    assert!(!world.seen.contains(name), "{case}: {name} leaked");
                }
                // Only a copy made while the gate is open for a share can cross.
                if write != "share" || origin == Origin::Remote {
                    assert!(!world.seen.contains("newer"), "{case}");
                }
                assert_eq!(world.gates.outgoing, Gate::Closed);
            }
        }
    }
}

// ---- Any order of events ----

/// A small generator, so the number of a story repeats it.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) as usize % sides
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.roll(from.len())]
    }
}

struct Story {
    test: Test,
    dice: Dice,
    log: Vec<String>,
    policies: [Policy; 2],
    /// Outgoing copies only wait for the policy, and nothing disturbs a write.
    is_plain: bool,
    /// The user or a policy let copies out at some time.
    lets_out: bool,
}

impl Story {
    fn new(number: u64) -> Self {
        let mut dice = Dice(number.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let incoming = dice.pick(&[Policy::Ask, Policy::Manual, Policy::Delay, Policy::Never]);
        let outgoing = dice.pick(&POLICIES);
        Self {
            test: Test::new(incoming.as_str(), outgoing.as_str()),
            dice,
            log: vec![format!("story {number}: {incoming:?} {outgoing:?}")],
            policies: [incoming, outgoing],
            is_plain: true,
            lets_out: matches!(outgoing, Policy::Always | Policy::Delay),
        }
    }

    fn arrive(&mut self, name: &str) {
        let count = self.test.world.borrow().count;
        self.test.phone_copies(name);
        let is_running = self.test.status().state == State::Running;
        let mut world = self.test.world.borrow_mut();
        if world.count == count {
            return;
        }
        if !is_running {
            // It stays for now, so what was there before is over.
            world.expected.is_known = false;
        }
    }

    fn step(&mut self, number: usize) {
        let ms = self.test.world.borrow().ms;
        let what = self.dice.roll(28);
        let is_time = ms - self.test.world.borrow().expected.last_arrival >= CHANGES_OFFER_EVERY;
        let shared = self.test.world.clone();
        let mut text_of = String::new();
        match what {
            0..=5 => {
                text_of = format!("copy u{number}");
                self.test.copy(&format!("u{number}"));
            }
            // A device changes its offer at most once a second.
            6..=11 if is_time => {
                text_of = format!("arrival p{number}");
                self.arrive(&format!("p{number}"));
            }
            12 => {
                text_of = "pause".to_owned();
                self.is_plain = false;
                let _ = self.test.command(Command::Pause);
            }
            13 => {
                text_of = "resume".to_owned();
                let _ = self.test.command(Command::Resume);
            }
            14 | 15 => {
                text_of = "allow what waits".to_owned();
                self.is_plain = false;
                self.lets_out = true;
                let prompts = shared.borrow().open_prompts.clone();
                for id in prompts {
                    self.test.send(Message::Allow(id));
                }
                let _ = self.test.command(Command::Accept { copy: None });
                let _ = self.test.command(Command::Share { copy: None });
            }
            16 => {
                shared.borrow_mut().done_waits = self.dice.pick(&[0, 50, 300, 1_000]);
                text_of = format!("jobs report after {}", shared.borrow().done_waits);
            }
            17 => {
                text_of = "a copy before the next write".to_owned();
                shared.borrow_mut().copy_in_the_gap = true;
            }
            18 => {
                let is_local = self.dice.roll(2) == 0 || self.policies[0] == Policy::Never;
                let copy = if is_local {
                    (Origin::Local, text(&format!("u{number}")))
                } else {
                    (Origin::Remote, marked(&format!("p{number}"), REMOTE))
                };
                self.is_plain = false;
                text_of = format!("a copy {number} inside the next write, {:?}", copy.0);
                shared.borrow_mut().copy_inside_the_write = Some(copy);
            }
            19 | 20 => {
                let wait = Some(500 + self.dice.roll(60) as u64 * 100);
                self.is_plain = false;
                let mut world = shared.borrow_mut();
                let which = self
                    .dice
                    .pick(&["put-back", "share", "delivery", "withdrawal"]);
                match which {
                    "put-back" => world.put_back_waits = wait,
                    "share" => world.share_waits = wait,
                    "delivery" => world.late_delivery = wait,
                    _ => world.withdrawal_waits = wait,
                }
                world.lands_after_a_question = self.dice.roll(8) == 0;
                text_of = format!("the next {which} waits {wait:?}");
            }
            21 => {
                shared.borrow_mut().download = self.dice.pick(&[50, 1_000, 3_000]);
                text_of = format!("a download takes {}", shared.borrow().download);
            }
            22 => {
                self.is_plain = false;
                let is_full = !shared.borrow().writes_full;
                shared.borrow_mut().writes_full = is_full;
                text_of = format!("no room for writes: {is_full}");
            }
            23 => {
                self.is_plain = false;
                shared.borrow_mut().refuses = true;
                text_of = "macOS refuses the next write".to_owned();
            }
            24 => {
                text_of = "the user clears the clipboard".to_owned();
                self.test.copy_content(Snapshot::new(Vec::new()));
            }
            25 | 26 => {
                self.is_plain = false;
                let side = self.dice.roll(2);
                self.policies[side] = self.dice.pick(&POLICIES);
                if self.policies[0] == Policy::Always {
                    let mut world = shared.borrow_mut();
                    world.expected.is_open = true;
                    world.expected.is_known &= world.origin != Origin::Remote;
                }
                text_of = format!("policies {:?}", self.policies);
                self.lets_out |= matches!(self.policies[1], Policy::Always | Policy::Delay);
                self.test
                    .command(Command::Set {
                        direction: Direction::ALL[side],
                        policy: self.policies[side],
                    })
                    .unwrap();
            }
            27 => {
                let mut world = shared.borrow_mut();
                if world.origin == Origin::Local
                    && let Some(name) = world.content.text().map(str::to_owned)
                {
                    text_of = "the app adds a mark".to_owned();
                    world.content = marked(&name, "org.nspasteboard.AutoGeneratedType");
                }
            }
            _ => {}
        }
        if !text_of.is_empty() {
            self.log.push(format!("{ms} {text_of}"));
        }
        let wait = self
            .dice
            .pick(&[0, 20, 100, 150, 300, 500, 1_000, 2_100, 4_000]);
        self.test.run(wait + 10 * self.dice.roll(20) as u64);
    }

    fn end(&mut self) {
        {
            let mut world = self.test.world.borrow_mut();
            world.writes_full = false;
            world.refuses = false;
            world.copy_in_the_gap = false;
            world.copy_inside_the_write = None;
            world.put_back_waits = None;
            world.done_waits = 0;
            world.download = 50;
        }
        if self.dice.roll(4) == 0 {
            self.log.push("quit".to_owned());
            self.is_plain = false;
            // What arrives in a pause, or that nobody saw yet, stays.
            let mut world = self.test.world.borrow_mut();
            if world.origin == Origin::Remote {
                world.expected.is_open = true;
                world.expected.is_known = false;
            }
            drop(world);
            self.test.send(Message::Quit);
        } else {
            let _ = self.test.command(Command::Resume);
        }
        self.test.run(20_000);
    }

    /// What is wrong, if anything.
    fn check(&self) -> Option<String> {
        let found = self.test.on_mac();
        let world = self.test.world.borrow();
        let expected = &world.expected;
        let is_let_in = expected.is_open && expected.can_stay.as_ref() == Some(&found);
        if found != expected.name && !is_let_in && (expected.is_known || !found.is_empty()) {
            return Some(format!("found {found:?}, not {:?}", expected.name));
        }
        // Only a copy made while the gate was open can cross without a yes.
        let leak = world.seen.iter().find(|name| {
            (name.starts_with('p') || !self.lets_out) && !expected.exposed.contains(*name)
        });
        if let Some(name) = leak {
            return Some(format!("{name:?} leaked"));
        }
        // The decision about the user's copy still counts for it.
        if self.is_plain && found.starts_with('u') && found == expected.name {
            let wait = self.test.wait_of(Direction::Outgoing);
            let is_right = match self.policies[1] {
                Policy::Manual => wait == Some(Wait::Command),
                Policy::Always | Policy::Delay => expected.offered.contains(&found),
                Policy::Never => wait.is_none(),
                // The question can be over.
                Policy::Ask => true,
            };
            if !is_right {
                return Some(format!("{found:?} was forgotten: {wait:?}"));
            }
        }
        None
    }
}

fn play(number: u64) -> Option<String> {
    let mut story = Story::new(number);
    for step in 0..story.dice.roll(12) + 3 {
        story.step(step);
    }
    story.end();
    let mut wrong = story.check();
    let has_quit = story.test.world.borrow().finished;
    if wrong.is_none() && !has_quit && story.policies[0] != Policy::Always {
        // One more, because what goes back then can be wrong too.
        story.arrive("probe");
        story.test.run(20_000);
        wrong = story
            .check()
            .map(|wrong| format!("after one more arrival: {wrong}"));
    }
    wrong.map(|wrong| {
        let clipboard = &story.test.world.borrow().expected.log;
        format!(
            "{}\n  {}\n{wrong}",
            story.log.join("\n  "),
            clipboard.join("\n  ")
        )
    })
}

/// Random stories. After each one, the clipboard has the last copy that the user
/// made or let in. It may be empty only when PasteGate could not know that copy,
/// and nothing else may ever be there. For more stories, set `STORIES=30000`.
#[test]
fn no_order_of_events_loses_a_copy() {
    let first: u64 = std::env::var("FROM").map_or(0, |first| first.parse().unwrap());
    let count: u64 = std::env::var("STORIES").map_or(200, |count| count.parse().unwrap());
    let play_some = |thread| {
        (first..first + count)
            .filter(|number| number % 8 == thread)
            .filter_map(|number| {
                std::panic::catch_unwind(|| play(number))
                    .unwrap_or_else(|_| Some(format!("story {number} panicked")))
            })
            .collect::<Vec<_>>()
    };
    let wrong: Vec<_> = std::thread::scope(|scope| {
        let threads = [0, 1, 2, 3, 4, 5, 6, 7].map(|n| scope.spawn(move || play_some(n)));
        let ended = threads
            .into_iter()
            .flat_map(|thread| thread.join().unwrap());
        ended.collect()
    });
    let shortest = wrong.iter().min_by_key(|story| story.lines().count());
    assert!(
        wrong.is_empty(),
        "{} are wrong, for example {}",
        wrong.len(),
        shortest.unwrap()
    );
}
