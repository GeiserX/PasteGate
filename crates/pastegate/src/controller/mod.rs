//! Connects the engine, the clipboard and the screen. It knows no threads: it
//! gets one message at a time and answers at once, so the tests drive it with a
//! made-up Mac and a made-up clock.
//!
//! # The outgoing gate
//!
//! It is closed all the time, whatever the policy, and opens only while one
//! allowed copy is shared. So `always` still keeps a password back, and content
//! that PasteGate puts back on the clipboard is never offered again.

use std::collections::{BTreeMap, VecDeque};
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

use pastegate_core::{
    AppId, BootId, ConfigError, ConfigFile, Direction, Effect, Engine, Event, Hold, Item, ItemId,
    Kind, Mono, Now, PerDirection, Policy, Preset, Reason, StateFile, Window, WindowLength,
};
use pastegate_macos::{
    Access, Change, Error, Gate, GateStatus, Marks, Origin, PutBack, QUIET_TIME, ShareReport,
    Sharing, Snapshot, Withdrawal,
};

use crate::command::Command;
use crate::facts::{self, gate_of};
use crate::jobs::{Job, Outcome};
use crate::paths::Paths;
use crate::rules::{self, Edit, RuleText, kind_word};
use crate::status::{Side, State, Status, Wait, Waiting};

/// The daemon looks at a new copy several times in about 2 seconds. The outgoing
/// gate opens for good only when the clipboard did not change for this long.
pub const QUIET: Duration = Duration::from_millis(2500);
/// A share waits this long after the last change. `Clipboard::share` would wait
/// for the rest of this time itself, but a job that runs cannot be cancelled. It
/// is also longer than the second in which the daemon drops a new offer.
pub const SHARE_AFTER: Duration = QUIET_TIME;
/// Some apps write a copy in several steps. The types are read again after this
/// time, before anything is decided about a local copy.
pub const SETTLE: Duration = Duration::from_millis(150);
/// How often the gates and the configuration file are checked.
const CHECK_EVERY: Duration = Duration::from_secs(1);
/// A download ends after 30 seconds, and then the write behind it. If the work on
/// the clipboard takes longer than this, macOS hangs, and quitting ends without
/// it. Then the end of the process also ends the write.
const LONGEST_WRITE: Duration = Duration::from_secs(45);
/// How long quitting tries to put a setting back that macOS does not save.
const LONGEST_RESTORE: Duration = Duration::from_secs(5);
/// The longest time between two tries to remove an incoming copy.
const RETRY_AT_LEAST_EVERY: Duration = Duration::from_secs(8);
const OVERTAKEN: &str =
    "An allowed incoming copy was not delivered, because a newer copy came first.";
/// A possible leak stays in the menu for at least this long.
const SHOW_LEAK: Duration = Duration::from_secs(60);

/// The clipboard and the gates of this Mac. Every call returns at once.
pub trait Mac {
    /// The change count of the clipboard.
    fn count(&self) -> isize;
    /// Whether a write has not ended yet, also one that its job gave up on.
    fn is_writing(&self) -> bool;
    /// Whether macOS lets this app read copies of other apps.
    fn access(&self) -> Access;
    /// Reads the gates.
    fn gates(&self) -> GateStatus;
    /// Opens or closes a gate.
    fn set_gate(&self, direction: Direction, gate: Gate) -> Result<(), Error>;
    /// Puts back the setting from before PasteGate.
    fn reset_gate(&self, direction: Direction) -> Result<(), Error>;
    /// Starts a job. Its outcome comes later as [`Message::Done`]. The
    /// controller never starts one while another runs.
    fn start(&self, job: Job);
}

/// Where the user sees something.
pub trait Screen {
    /// Shows the state and the settings.
    fn show(&mut self, status: Status, settings: Settings);
    /// Shows a prompt, or new facts in one that is there.
    fn prompt(&mut self, prompt: Prompt);
    /// Removes a prompt.
    fn close_prompt(&mut self, id: ItemId);
    /// After [`Message::Quit`]: everything is put back, so the process can end.
    fn finished(&mut self);
}

/// What the settings window edits.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    /// The last valid configuration.
    pub valid: Option<ValidSettings>,
    /// What is wrong with the file now.
    pub error: Option<String>,
}

/// The content of a valid configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidSettings {
    /// Both default policies.
    pub defaults: PerDirection<Policy>,
    /// In seconds.
    pub ask_timeout: u64,
    /// In seconds.
    pub delay: u64,
    /// Whether concealed and transient content may cross.
    pub allow_concealed: bool,
    /// From top to bottom.
    pub rules: Vec<RuleText>,
}

/// A question for the user. It holds facts, never the content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    /// Goes back with the answer.
    pub id: ItemId,
    /// Which way the copy wants to go.
    pub direction: Direction,
    /// The kind, when known.
    pub kind: Option<Kind>,
    /// The size, when known.
    pub size: Option<u64>,
    /// The source app, when known.
    pub app: Option<AppId>,
    /// Then the answer is no.
    pub deadline: Mono,
}

/// Gets the result of a command: a line for the user.
pub type Reply = Box<dyn FnOnce(Result<String, String>) + Send>;
/// Gets the state.
pub type StatusReply = Box<dyn FnOnce(Status) + Send>;
/// Gets the content of a waiting copy, if it is known.
pub type PreviewReply = Box<dyn FnOnce(Option<Snapshot>) + Send>;

/// Everything that can happen.
pub enum Message {
    /// The clipboard changed.
    Changed(Change),
    /// The job ended.
    Done(Outcome),
    /// The user wants something.
    Command(Command, Reply),
    /// Somebody wants the state.
    Status(StatusReply),
    /// The settings window changes the file.
    Edit(Edit, Reply),
    /// The user said yes to a prompt.
    Allow(ItemId),
    /// The user said no to a prompt.
    Block(ItemId),
    /// The user wants to see a waiting copy.
    Preview(ItemId, PreviewReply),
    /// The Mac woke up, or its clock was set.
    ClockChanged,
    /// Put everything back, and then call [`Screen::finished`].
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Topic {
    Unprotected,
    Config,
    Gates,
    Windows,
    Access,
    Stuck,
    Leak,
}

/// Where the content of a waiting copy is. An outgoing copy stays on the
/// clipboard all the time, and `Memory` holds what the preview shows.
#[derive(Debug, Clone)]
enum Place {
    Clipboard,
    /// A job takes it off.
    Leaving,
    Memory(Snapshot),
}

/// A copy the engine holds, or an incoming one that was allowed and is not on
/// the clipboard yet.
#[derive(Debug, Clone)]
struct Held {
    id: ItemId,
    change: Change,
    facts: Item,
    hold: Option<Hold>,
    deadline: Option<Mono>,
    place: Place,
    released: bool,
    prompt: Option<Prompt>,
}

/// An outgoing copy that the engine allowed.
#[derive(Debug, Clone)]
struct Share {
    id: ItemId,
    count: isize,
    marks: Marks,
    facts: Item,
}

/// An incoming copy that must go and is still there, because its removal failed.
#[derive(Debug, Clone)]
struct Stuck {
    arrival: Change,
    retry_at: Mono,
}

/// The last change of the clipboard.
#[derive(Debug, Clone, Copy)]
struct Last {
    count: isize,
    /// Where it came from. `None` while nobody has looked at it, and when it
    /// left the clipboard empty.
    origin: Option<Origin>,
    /// Seen up to one watcher interval after it was made.
    at: Mono,
}

/// A write of ours that was not seen on the clipboard yet. It is known from the
/// start of its job, because the watcher can report it before the job ends, and
/// macOS can also make it wait until long after that.
#[derive(Debug, Clone)]
struct Write {
    /// The change count that it replaces.
    over: isize,
    what: Writing,
}

#[derive(Debug, Clone)]
enum Writing {
    /// The clipboard from before an incoming copy.
    PutBack,
    /// The copy that is there already, to share it or to take it back.
    Same,
    /// An incoming item.
    Delivery(Snapshot),
}

/// See the [module](self).
pub struct Controller<M, S> {
    mac: M,
    screen: S,
    paths: Paths,
    engine: Engine,
    rules: Vec<RuleText>,
    /// To notice that the configuration file changed.
    file: Option<FileMark>,
    config_error: Option<ConfigError>,
    state: State,
    last: Last,
    /// The change count that the engine was told about.
    told: Option<isize>,
    /// The change count when control began. Nobody knows when that copy was
    /// made, so no timed window covers it.
    found: isize,
    /// The timed windows, while the file with them could not be written.
    unsaved: Option<PerDirection<Option<Window>>>,
    /// When the types of the last local copy are read again.
    settling: Option<Mono>,
    /// The change count of the last local copy, and the app in front when it was
    /// first seen. Another app can be in front at a later look.
    seen_app: Option<(isize, Option<pastegate_macos::AppId>)>,
    held: PerDirection<Option<Held>>,
    share: Option<Share>,
    /// What is on the clipboard, to put it back after an incoming copy.
    earlier: Option<(isize, Snapshot)>,
    write: Option<Write>,
    stuck: Option<Stuck>,
    /// How often the removal of the last incoming copy failed.
    failed_removals: u32,
    jobs: VecDeque<Job>,
    running: Option<Running>,
    wake: Option<Mono>,
    check_at: Mono,
    problems: BTreeMap<Topic, String>,
    leak_seen: Option<Mono>,
    notice: Option<String>,
    /// The notice is about the next copy that is decided, so that one keeps it.
    keeps_notice: bool,
    /// The outgoing gate must be closed, and macOS does not confirm it.
    unprotected: bool,
    resets: Vec<Reply>,
    /// While it stops: when the clipboard is quiet long enough.
    restore_at: Option<Mono>,
    /// While it quits: since when work on the clipboard holds it up.
    writing_since: Option<Mono>,
    /// While it stops: since when macOS does not take a setting back.
    failing_since: Option<Mono>,
    finished: bool,
    shown: Option<(Status, Settings)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Running {
    /// Over the copy with this change count.
    Share(isize),
    Deliver,
    /// The item is on the clipboard already, and the job has not ended yet.
    Delivered,
    Other,
}

type FileMark = (u64, i64, i64, u64);

impl<M: Mac, S: Screen> Controller<M, S> {
    /// Starts. The first thing it does is to close the outgoing gate: if the
    /// last process was killed during a share, it is open.
    pub fn start(mac: M, screen: S, paths: Paths, first_run: bool, now: Now, boot: BootId) -> Self {
        let closed = mac.set_gate(Direction::Outgoing, Gate::Closed);
        let path = paths.config();
        let mut created = Ok(());
        if first_run {
            created = ConfigFile::new(&path).create(Preset::default()).map(drop);
        }
        if created.is_ok()
            && let Err(error) = paths.end_first_run()
        {
            eprintln!("the end of the first run was not saved: {error}");
        }
        let file = mark_of(&path);
        let loaded = created.and_then(|()| rules::load(&path));
        let rules = loaded
            .as_ref()
            .map_or_else(|_| Vec::new(), |loaded| loaded.rules.clone());
        let config_error = loaded.as_ref().err().cloned();
        let windows = StateFile::new(paths.state()).load();
        let (engine, effects) =
            Engine::start(loaded.map(|loaded| loaded.config), windows, now, boot);
        let mut this = Self {
            mac,
            screen,
            paths,
            engine,
            rules,
            file,
            config_error,
            state: State::Running,
            // Nobody knows when the last copy was made. Now is the safe answer.
            last: Last {
                count: isize::MIN,
                origin: None,
                at: now.mono,
            },
            told: None,
            found: isize::MIN,
            unsaved: None,
            settling: None,
            seen_app: None,
            held: PerDirection::default(),
            share: None,
            earlier: None,
            write: None,
            stuck: None,
            failed_removals: 0,
            jobs: VecDeque::new(),
            running: None,
            wake: None,
            check_at: now.mono,
            problems: BTreeMap::new(),
            leak_seen: None,
            notice: None,
            keeps_notice: false,
            unprotected: false,
            resets: Vec::new(),
            restore_at: None,
            writing_since: None,
            failing_since: None,
            finished: false,
            shown: None,
        };
        this.note_outgoing(closed);
        this.perform(now, effects, None);
        this.after(now);
        this
    }

    /// Takes one message, or `None` when only time has passed.
    pub fn handle(&mut self, now: Now, message: Option<Message>) {
        match message {
            None => {}
            Some(Message::Changed(change)) => self.changed(now, change),
            Some(Message::Done(outcome)) => {
                let running = self.running.take();
                if outcome.wrote_nothing() {
                    self.write = None;
                }
                self.done(now, running, outcome);
                if matches!(running, Some(Running::Share(_))) {
                    // It may have failed to close the gate.
                    self.set_gates();
                }
            }
            Some(Message::Command(Command::Reset, reply)) => {
                self.suspend(now, State::Pausing);
                self.resets.push(reply);
            }
            Some(Message::Command(command, reply)) => reply(self.command(now, command)),
            Some(Message::Status(reply)) => reply(self.status(now)),
            Some(Message::Edit(edit, reply)) => reply(self.edit(now, &edit)),
            Some(Message::Allow(id)) => self.feed(now, Event::Approve(id)),
            Some(Message::Block(id)) => self.feed(now, Event::Reject(id)),
            Some(Message::Preview(id, reply)) => reply(self.preview(id)),
            Some(Message::ClockChanged) => self.feed(now, Event::Tick),
            Some(Message::Quit) => self.suspend(now, State::Quitting),
        }
        self.after(now);
    }

    /// When [`Controller::handle`] wants to be called without a message. After
    /// a call this is always later than the time of that call. What waits for a
    /// job is not here, because the end of the job is a message.
    pub fn next_call(&self) -> Mono {
        let idle = self.running.is_none();
        [
            self.wake,
            self.settling,
            self.share
                .as_ref()
                // Behind a write or a delivery it waits for the next check or
                // report.
                .filter(|_| idle && self.write.is_none() && self.jobs.is_empty())
                .map(|_| later(self.last.at, SHARE_AFTER)),
            self.stuck
                .as_ref()
                .filter(|_| idle && !self.is_delivering())
                .map(|stuck| stuck.retry_at),
            self.restore_at,
            Some(self.check_at),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(self.check_at)
    }

    /// Whether an item that the user let in can still land. It goes over the copy
    /// of the arrival, so a put-back over the same copy could take its place.
    fn is_delivering(&self) -> bool {
        matches!(&self.write, Some(write) if matches!(write.what, Writing::Delivery(_)))
    }

    /// Everything that depends on the time or on an earlier step.
    fn after(&mut self, now: Now) {
        if self.wake.is_some_and(|at| at <= now.mono) {
            self.wake = None;
            self.feed(now, Event::Tick);
        }
        if now.mono >= self.check_at {
            self.check_at = later(now.mono, CHECK_EVERY);
            self.check(now);
        }
        if self.settling.is_some_and(|at| at <= now.mono) {
            if !self.jobs.iter().any(|job| matches!(job, Job::Look)) {
                self.jobs.push_back(Job::Look);
            }
            if let Some(at) = &mut self.settling {
                // Look again if this one gets lost behind a slow job.
                *at = later(now.mono, CHECK_EVERY);
            }
        }
        if self.running.is_none()
            && !self.is_delivering()
            && let Some(stuck) = self.stuck.take_if(|stuck| stuck.retry_at <= now.mono)
        {
            // It was read or refused at the first try, so now it only has to go.
            self.take_off(stuck.arrival, false);
        }
        self.finish_suspend(now);
        self.start_job(now);
        self.publish(now);
    }

    fn start_job(&mut self, now: Now) {
        if self.running.is_some() {
            return;
        }
        if matches!(self.jobs.front(), Some(Job::Deliver { .. })) && self.is_unsettled() {
            // What comes is reported, and that decides whether the item still
            // goes there.
            return;
        }
        if let Some(mut job) = self.jobs.pop_front() {
            self.running = Some(Running::Other);
            match &mut job {
                Job::Deliver { over, item, .. } => {
                    // Our own writes can have changed it since the approval.
                    *over = self.last.count;
                    self.running = Some(Running::Deliver);
                    self.write = Some(Write {
                        over: *over,
                        what: Writing::Delivery(item.clone()),
                    });
                }
                // Over a newer copy it writes nothing.
                Job::TakeOff {
                    arrival, earlier, ..
                } if arrival.count == self.last.count => {
                    // Only what was there right before it goes back. The job
                    // that ran when it arrived has told by now what it wrote.
                    self.earlier.take_if(|(at, _)| *at != arrival.count - 1);
                    *earlier = self.earlier.as_ref().map(|(_, content)| content.clone());
                    self.write = Some(Write {
                        over: arrival.count,
                        what: Writing::PutBack,
                    });
                }
                _ => {}
            }
            return self.mac.start(job);
        }
        if self
            .share
            .as_ref()
            .is_some_and(|share| share.count != self.last.count)
        {
            // Something else is on the clipboard now.
            self.share = None;
        }
        if now.mono >= later(self.last.at, SHARE_AFTER)
            // Two writes over the same copy could not be told apart.
            && (self.write.is_none() || !self.is_unsettled())
            && let Some(share) = self.share.take()
        {
            self.running = Some(Running::Share(share.count));
            self.write = Some(Write {
                over: share.count,
                what: Writing::Same,
            });
            self.mac.start(Job::Share {
                count: share.count,
                marks: share.marks,
            });
        }
    }

    /// Whether something is on the clipboard that nobody has looked at yet, or a
    /// write of ours still comes. The order matters. A write that is over when
    /// the first question comes is in the count. The other way round, one that
    /// ends between the two would be in neither answer.
    fn is_unsettled(&self) -> bool {
        self.mac.is_writing() || self.mac.count() > self.last.count
    }

    // ---- What is on the clipboard ----

    fn changed(&mut self, now: Now, mut change: Change) {
        self.keep_first_app(&mut change);
        if change.count <= self.last.count {
            return;
        }
        self.last.count = change.count;
        self.last.at = now.mono;
        self.settling = None;
        if let Some(stuck) = &self.stuck {
            let count = stuck.arrival.count;
            self.overtook(count);
        }
        self.removal_is_over();
        self.observe(now, &change);
        if change.origin == Origin::Own {
            return;
        }
        self.overtake();
        if self.state != State::Running {
            return;
        }
        match change.origin {
            Origin::Own => {}
            Origin::Remote => {
                self.arrived(now, change);
            }
            Origin::Local => {
                self.settling = Some(later(now.mono, SETTLE));
            }
        }
    }

    /// A local copy belongs to the app that was in front when it was first seen,
    /// also when it is decided only after a pause.
    fn keep_first_app(&mut self, change: &mut Change) {
        if change.origin != Origin::Local {
            return;
        }
        match &self.seen_app {
            Some((count, app)) if *count == change.count => change.source_app.clone_from(app),
            Some((count, _)) if *count > change.count => {}
            _ => self.seen_app = Some((change.count, change.source_app.clone())),
        }
    }

    /// Notes who wrote what is there. That also ends our write over an earlier
    /// copy: it landed, or something else came first.
    fn observe(&mut self, now: Now, change: &Change) {
        let is_empty = change.types.is_empty();
        self.last.origin = (!is_empty).then_some(change.origin);
        if change.after_own {
            // The watcher may have missed it.
            self.landed(now, change.count - 1, false);
        }
        if change.origin == Origin::Own {
            self.landed(now, change.count, is_empty);
        } else {
            let write = self.write.take_if(|write| change.count > write.over);
            if let Some(Write {
                over,
                what: Writing::PutBack,
            }) = write
            {
                self.overtook(over);
            }
            if change.after_clear {
                // Our write took away what was there and brought nothing. If
                // this copy must go too, that goes back.
                self.same_copy(change.count - 2, change.count - 1);
            }
        }
    }

    /// PasteGate itself wrote the copy with this change count.
    fn landed(&mut self, now: Now, count: isize, is_empty: bool) {
        if matches!(self.running, Some(Running::Share(_)))
            && self
                .write
                .as_ref()
                .is_some_and(|write| count != write.over + 1)
        {
            // The job can also have taken back an exposed copy. Its end tells.
            return;
        }
        let Some(write) = self.write.take_if(|write| count > write.over) else {
            return;
        };
        if is_empty && !(matches!(write.what, Writing::PutBack) && self.earlier.is_none()) {
            // macOS refused the content after the clipboard was cleared.
            return;
        }
        match write.what {
            Writing::PutBack => match self.earlier {
                Some((at, _)) => self.same_copy(at, count),
                None => self.drop_outgoing(now),
            },
            Writing::Same => {
                self.same_copy(write.over, count);
                self.read_again();
            }
            Writing::Delivery(item) => {
                if self.running == Some(Running::Deliver) {
                    self.running = Some(Running::Delivered);
                }
                self.drop_outgoing(now);
                self.earlier = self.needs_earlier().then_some((count, item));
            }
        }
    }

    fn looked(&mut self, now: Now, mut change: Change) {
        self.keep_first_app(&mut change);
        if change.count > self.last.count {
            return self.changed(now, change);
        }
        if change.count < self.last.count {
            return;
        }
        // A pause counts a change before anybody looks at it.
        self.observe(now, &change);
        if self.state != State::Running {
            return;
        }
        self.settling = None;
        match change.origin {
            Origin::Own => self.read_again(),
            Origin::Remote => {
                self.arrived(now, change);
            }
            Origin::Local => self.copied(now, change),
        }
    }

    /// A newer copy replaced this arrival before PasteGate took it off. If that
    /// one must go too, the same content goes back.
    fn overtook(&mut self, arrival: isize) {
        self.same_copy(arrival - 1, arrival);
    }

    /// The incoming copy that must go is no longer on the clipboard.
    fn removal_is_over(&mut self) {
        self.stuck = None;
        self.failed_removals = 0;
        self.problems.remove(&Topic::Stuck);
    }

    /// A newer copy came, so an item that was allowed before it must not replace
    /// it. A delivery that runs already checks that itself.
    fn overtake(&mut self) {
        if matches!(self.running, Some(Running::Deliver | Running::Delivered)) {
            return;
        }
        if self.held.incoming.take_if(|held| held.released).is_some() {
            self.jobs.retain(|job| !matches!(job, Job::Deliver { .. }));
            self.notice = Some(OVERTAKEN.to_owned());
            self.keeps_notice = true;
        }
    }

    /// A new copy is decided now, so what happened to the last one is over.
    fn clear_notice(&mut self) {
        if !std::mem::take(&mut self.keeps_notice) {
            self.notice = None;
        }
    }

    /// A copy from another device is on the clipboard.
    fn arrived(&mut self, now: Now, change: Change) {
        if self.told.replace(change.count) == Some(change.count) {
            return;
        }
        // An allowed item from before is older than this one.
        self.jobs.retain(|job| !matches!(job, Job::Deliver { .. }));
        self.clear_notice();
        let event = self.new_item(Direction::Incoming, &change);
        self.feed_copy(now, event, change);
    }

    /// An app on this Mac made a copy.
    fn copied(&mut self, now: Now, change: Change) {
        if change.types.is_empty() || self.told.replace(change.count) == Some(change.count) {
            return;
        }
        self.clear_notice();
        if self
            .leak_seen
            .is_some_and(|at| now.mono >= later(at, SHOW_LEAK))
        {
            self.leak_seen = None;
            self.problems.remove(&Topic::Leak);
        }
        self.share = None;
        // "Unless the user copies something else." A prompt or a command is an
        // explicit answer, so those keep waiting.
        if let Some(held) = &self.held.incoming
            && held.hold == Some(Hold::Delay)
            && !held.released
        {
            self.feed(now, Event::Reject(held.id));
        }
        let event = self.new_item(Direction::Outgoing, &change);
        let count = change.count;
        self.feed_copy(now, event, change);
        if self.held.outgoing.is_some() || self.needs_earlier() {
            self.jobs.push_back(Job::Read(count));
        }
    }

    fn new_item(&self, direction: Direction, change: &Change) -> Event {
        let item = facts::of_change(change);
        if change.count <= self.found {
            Event::Found { direction, item }
        } else {
            Event::Copied { direction, item }
        }
    }

    /// Whether an incoming copy may have to leave the clipboard. Only then the
    /// local copies are read, to put them back.
    fn needs_earlier(&self) -> bool {
        self.incoming_gate() == Gate::Open
            && self.engine.config().is_some_and(|config| {
                config.default_policy(Direction::Incoming) != Policy::Always
                    || self
                        .rules
                        .iter()
                        .any(|rule| rule.is_for(Direction::Incoming))
            })
    }

    fn done(&mut self, now: Now, running: Option<Running>, outcome: Outcome) {
        match outcome {
            Outcome::Looked(change) => self.looked(now, change),
            Outcome::Read(count, content) => self.read(now, count, content),
            Outcome::TakenOff {
                arrival,
                item,
                put_back,
            } => {
                let count = arrival.count;
                self.taken_off(now, arrival, put_back);
                if let Some(item) = item {
                    self.kept(now, count, item);
                }
            }
            Outcome::Shared(ShareReport { written, exposed }) => {
                match &written {
                    Ok(written) => self.wrote(now, written.count),
                    Err(Error::Changed) => {}
                    Err(error) => {
                        self.notice = Some(format!("The copy was not shared: {}.", why(error)));
                    }
                }
                if let Some(Running::Share(over)) = running
                    && exposed.is_none()
                    && let Some(count) = self.last_own()
                {
                    // The job took nothing back, so this write is the share,
                    // also when the job gave up on it or an arrival came first.
                    self.same_copy(over, count);
                }
                if let Some(exposed) = exposed {
                    self.exposed(now, exposed.change, exposed.withdrawn);
                }
            }
            Outcome::MarksChanged(change) => {
                if change.count == self.last.count {
                    self.told = None;
                }
                self.looked(now, change);
            }
            // The newer copy is reported on its own.
            Outcome::NotShared(Error::Changed) => {}
            Outcome::NotShared(Error::GateNotConfirmed {
                wanted: Gate::Closed,
                ..
            }) => {
                self.notice = Some(
                    "The copy was shared, but the outgoing gate did not close after it.".to_owned(),
                );
            }
            Outcome::NotShared(error) => {
                self.notice = Some(format!("The copy was not shared: {error}."));
            }
            Outcome::Promised => {
                self.notice = Some(
                    "The copy was not shared: its app delivers the file only on this Mac."
                        .to_owned(),
                );
            }
            Outcome::Delivered { count, written } => {
                if let Ok(written) = written {
                    self.wrote(now, written.count);
                }
                // A newer copy can be here by now, and it still waits.
                self.held
                    .incoming
                    .take_if(|held| held.released && held.change.count == count);
                match written {
                    Ok(_) => {}
                    Err(Error::WriteStillRunning) if self.write.is_some() => {
                        self.notice = Some(
                            "The incoming copy appears when macOS ends a download.".to_owned(),
                        );
                    }
                    Err(Error::WriteStillRunning) if running == Some(Running::Delivered) => {}
                    Err(Error::Changed | Error::WriteStillRunning) => {
                        self.notice = Some(OVERTAKEN.to_owned());
                        // The newer copy may not be decided yet.
                        self.keeps_notice = self.mac.count() > self.last.count
                            || self.told != Some(self.last.count);
                    }
                    Err(error) => {
                        self.notice = Some(format!(
                            "The incoming copy was not delivered: {}.",
                            why(&error)
                        ));
                    }
                }
            }
        }
    }

    /// Our last write, if only an arrival that still has to go came after it.
    fn last_own(&self) -> Option<isize> {
        if self.last.origin == Some(Origin::Own) {
            return Some(self.last.count);
        }
        self.jobs.iter().find_map(|job| match job {
            Job::TakeOff { arrival, .. } if arrival.after_own => Some(arrival.count - 1),
            _ => None,
        })
    }

    /// PasteGate itself changed the clipboard.
    fn wrote(&mut self, now: Now, count: isize) {
        self.last.count = self.last.count.max(count);
        self.last.at = now.mono;
        if self.last.count == count {
            self.last.origin = Some(Origin::Own);
            self.told = Some(count);
        }
        self.landed(now, count, false);
    }

    /// Reads what is on the clipboard if it can be needed and is not known. A
    /// read of the same copy under an earlier count finds nothing.
    fn read_again(&mut self) {
        let count = self.last.count;
        // It can be one that must not cross, and that is still there.
        if self.last.origin == Some(Origin::Remote) {
            return;
        }
        let is_known = self.earlier.as_ref().is_some_and(|(at, _)| *at == count);
        let is_waiting = self.held.outgoing.as_ref().is_some_and(|held| {
            held.change.count == count && matches!(held.place, Place::Clipboard)
        });
        if self.state == State::Running && (is_waiting || !is_known && self.needs_earlier()) {
            self.jobs.push_back(Job::Read(count));
        }
    }

    fn read(&mut self, now: Now, count: isize, content: Result<Snapshot, Error>) {
        match content {
            Ok(content) => {
                let facts = facts::of_snapshot(&content);
                // Also under an arrival that was reported first.
                let is_newest = self.earlier.as_ref().is_none_or(|(at, _)| *at < count);
                if is_newest && self.needs_earlier() {
                    self.earlier = Some((count, content.clone()));
                }
                if let Some(held) = &mut self.held.outgoing
                    && held.change.count == count
                {
                    held.place = Place::Memory(content);
                    let id = held.id;
                    self.learned(now, Direction::Outgoing, id, facts);
                }
            }
            // The newer copy is reported on its own.
            Err(Error::Changed) => {}
            Err(error) => self.notice = Some(format!("The copy cannot be read: {error}.")),
        }
    }

    /// More is known about a held copy. The prompt shows it too.
    fn learned(&mut self, now: Now, direction: Direction, id: ItemId, facts: Item) {
        if let Some(held) = slot(&mut self.held, direction)
            && held.id == id
        {
            held.facts.kind = facts.kind.or(held.facts.kind);
            held.facts.size = facts.size.or(held.facts.size);
            if let Some(prompt) = &mut held.prompt {
                prompt.kind = held.facts.kind;
                prompt.size = held.facts.size;
                self.screen.prompt(prompt.clone());
            }
        }
        self.feed(now, Event::Described { id, item: facts });
    }

    fn taken_off(&mut self, now: Now, arrival: Change, put_back: Result<PutBack, Error>) {
        match put_back {
            Ok(PutBack::Earlier(written)) => {
                self.wrote(now, written.count);
                self.removal_is_over();
            }
            Ok(PutBack::NewerCopy) => {
                self.overtook(arrival.count);
                self.removal_is_over();
            }
            Err(Error::WriteStillRunning) => {
                // Without it, the item left before the job said so.
                if self.write.is_some() {
                    self.notice = Some(
                        "An incoming copy can be pasted until macOS ends its download.".to_owned(),
                    );
                }
            }
            Err(error) => {
                // It is still there, and nothing reports it a second time.
                let wait = Duration::from_secs(1 << self.failed_removals.min(3));
                self.failed_removals += 1;
                self.stuck = Some(Stuck {
                    arrival,
                    retry_at: later(now.mono, wait.min(RETRY_AT_LEAST_EVERY)),
                });
                self.problems.insert(
                    Topic::Stuck,
                    format!("An incoming copy could not be removed: {}.", why(&error)),
                );
            }
        }
    }

    /// The copy with the change count `old` is on the clipboard under a new one.
    /// So an answer about it still counts.
    fn same_copy(&mut self, old: isize, count: isize) {
        if let Some((at, _)) = &mut self.earlier
            && *at == old
        {
            *at = count;
        }
        if let Some(held) = &mut self.held.outgoing
            && held.change.count == old
        {
            held.change.count = count;
        }
        if let Some(share) = &mut self.share
            && share.count == old
        {
            share.count = count;
        }
    }

    /// The content of an incoming copy, now in memory.
    fn kept(&mut self, now: Now, count: isize, item: Result<Snapshot, Error>) {
        let Some(held) = &mut self.held.incoming else {
            return;
        };
        if held.change.count != count {
            return;
        }
        let id = held.id;
        match item {
            Ok(content) => {
                if held.released {
                    self.jobs.push_back(Job::Deliver {
                        count,
                        over: self.last.count,
                        item: content,
                    });
                    return;
                }
                let facts = facts::of_snapshot(&content);
                held.place = Place::Memory(content);
                self.learned(now, Direction::Incoming, id, facts);
            }
            Err(error) => {
                if held.released {
                    self.held.incoming = None;
                } else {
                    self.feed(now, Event::Reject(id));
                }
                self.notice = Some(format!("An incoming copy was lost: {error}."));
            }
        }
    }

    /// Somebody made a copy while the outgoing gate was open for another one.
    /// Taking it back ends the offer, but a device that read it keeps it.
    fn exposed(&mut self, now: Now, mut change: Change, withdrawn: Result<Withdrawal, Error>) {
        self.keep_first_app(&mut change);
        // The share wrote before that copy, or it never will.
        self.write = None;
        self.overtake();
        let after = match &withdrawn {
            Ok(Withdrawal::Rewritten { .. }) => "PasteGate took it back".to_owned(),
            Ok(Withdrawal::Replaced) => "A newer copy replaced it".to_owned(),
            Err(error) => format!("PasteGate could not take it back: {}", why(error)),
        };
        self.leak_seen = Some(now.mono);
        self.problems.insert(
            Topic::Leak,
            format!("A copy made during a share may have reached your other devices. {after}."),
        );
        match withdrawn {
            Ok(Withdrawal::Rewritten { written, .. }) => {
                change.count = written.count;
            }
            // The newer one is reported on its own.
            Ok(Withdrawal::Replaced) => return,
            Err(Error::WriteStillRunning) => {
                if self.last.origin == Some(Origin::Own) && self.last.count > change.count {
                    // It landed before the job said so.
                    change.count = self.last.count;
                } else if self.last.count <= change.count {
                    self.write = Some(Write {
                        over: change.count,
                        what: Writing::Same,
                    });
                }
            }
            Err(_) => {}
        }
        if self.last.count > change.count {
            // A newer one was reported already, and that one is decided.
            return;
        }
        self.last = Last {
            count: change.count,
            origin: Some(change.origin),
            at: now.mono,
        };
        self.settling = None;
        self.told = None;
        if self.state == State::Running {
            self.copied(now, change);
        }
    }

    /// The outgoing copy is no longer on the clipboard, so it cannot be shared.
    fn drop_outgoing(&mut self, now: Now) {
        self.share = None;
        if let Some(held) = &self.held.outgoing {
            self.feed(now, Event::Reject(held.id));
        }
    }

    // ---- What the engine decides ----

    fn feed(&mut self, now: Now, event: Event) {
        let effects = self.engine.handle(now, event);
        self.perform(now, effects, None);
    }

    fn feed_copy(&mut self, now: Now, event: Event, change: Change) {
        let effects = self.engine.handle(now, event);
        self.perform(now, effects, Some(change));
    }

    /// `fresh` is the copy that the effects with a new id are about.
    fn perform(&mut self, now: Now, effects: Vec<Effect>, mut fresh: Option<Change>) {
        for effect in effects {
            match effect {
                Effect::Allow { id, direction } => {
                    self.introduce(id, direction, &mut fresh);
                    self.allow(now, id, direction);
                }
                Effect::Block {
                    id,
                    direction,
                    reason,
                } => {
                    self.introduce(id, direction, &mut fresh);
                    self.block(id, direction, reason);
                }
                Effect::Hold {
                    id,
                    direction,
                    hold,
                } => {
                    self.introduce(id, direction, &mut fresh);
                    self.hold(now, id, direction, hold);
                }
                Effect::ShowPrompt {
                    id,
                    direction,
                    kind,
                    size,
                    app,
                    deadline,
                } => {
                    let prompt = Prompt {
                        id,
                        direction,
                        kind,
                        size,
                        app,
                        deadline,
                    };
                    if let Some(held) = slot(&mut self.held, direction) {
                        held.deadline = Some(deadline);
                        held.prompt = Some(prompt.clone());
                    }
                    self.screen.prompt(prompt);
                }
                Effect::ClosePrompt(id) => {
                    for direction in Direction::ALL {
                        if let Some(held) = slot(&mut self.held, direction)
                            && held.id == id
                        {
                            held.prompt = None;
                        }
                    }
                    self.screen.close_prompt(id);
                }
                Effect::WakeAt(at) => self.wake = Some(at),
                Effect::CancelWake => self.wake = None,
                Effect::Enforce => {
                    self.state = State::Running;
                    self.restore_at = None;
                    self.writing_since = None;
                    self.failing_since = None;
                    // The look below decides about it again.
                    self.removal_is_over();
                    // Before the incoming gate opens, so an arrival is new.
                    self.found = self.mac.count();
                    self.set_gates();
                    self.told = None;
                    self.jobs.push_back(Job::Look);
                }
                Effect::Suspend => {
                    self.share = None;
                    self.settling = None;
                    // What must not stay on the clipboard still has to go, and
                    // what the user let in still comes.
                    self.jobs
                        .retain(|job| matches!(job, Job::TakeOff { .. } | Job::Deliver { .. }));
                }
                Effect::WindowsChanged(windows) => {
                    self.save_windows(windows);
                    self.set_gates();
                    self.read_again();
                }
                Effect::ShowConfigError(error) => {
                    self.problems.insert(
                        Topic::Config,
                        format!("The configuration file is not valid: {error}"),
                    );
                    self.config_error = Some(error);
                }
                Effect::ClearConfigError => {
                    self.problems.remove(&Topic::Config);
                    self.config_error = None;
                }
            }
        }
    }

    fn introduce(&mut self, id: ItemId, direction: Direction, fresh: &mut Option<Change>) {
        let place = slot(&mut self.held, direction);
        if place.as_ref().is_none_or(|held| held.id != id)
            && let Some(change) = fresh.take()
        {
            *place = Some(Held {
                id,
                facts: facts::of_change(&change),
                change,
                hold: None,
                deadline: None,
                place: Place::Clipboard,
                released: false,
                prompt: None,
            });
        }
    }

    fn allow(&mut self, now: Now, id: ItemId, direction: Direction) {
        let place = slot(&mut self.held, direction);
        let Some(mut held) = place.take_if(|held| held.id == id) else {
            return;
        };
        log(direction, &held.facts, "allowed");
        match direction {
            Direction::Outgoing => {
                self.share = Some(Share {
                    id,
                    count: held.change.count,
                    marks: held.change.marks,
                    facts: held.facts,
                });
            }
            Direction::Incoming => match held.place {
                Place::Clipboard => {
                    // It stays. What was there before it is gone.
                    self.earlier = None;
                    self.drop_outgoing(now);
                }
                Place::Leaving => {
                    held.released = true;
                    *place = Some(held);
                }
                Place::Memory(content) => {
                    self.jobs.push_back(Job::Deliver {
                        count: held.change.count,
                        over: self.last.count,
                        item: content,
                    });
                    held.place = Place::Leaving;
                    held.released = true;
                    *place = Some(held);
                }
            },
        }
    }

    fn block(&mut self, id: ItemId, direction: Direction, reason: Reason) {
        let Some(held) = slot(&mut self.held, direction).take_if(|held| held.id == id) else {
            return;
        };
        log(direction, &held.facts, reason_word(reason));
        let name = facts_text(&held.facts);
        let way = match direction {
            Direction::Incoming => "from",
            Direction::Outgoing => "to",
        };
        let never = self
            .engine
            .config()
            .is_some_and(|config| config.default_policy(direction) == Policy::Never);
        match reason {
            Reason::TimedOut => {
                self.notice = Some(format!(
                    "Nobody answered, so the {name} {way} your other devices did not cross."
                ));
            }
            Reason::ConfigChanged => {
                self.notice = Some(format!(
                    "The settings changed, so the waiting {name} did not cross. Copy it again."
                ));
            }
            Reason::Protected if direction == Direction::Incoming || !never => {
                self.notice = Some(format!(
                    "The {name} did not cross: its app marked it as secret or temporary."
                ));
            }
            _ => {}
        }
        if direction == Direction::Incoming && matches!(held.place, Place::Clipboard) {
            self.take_off(held.change, false);
        }
    }

    fn hold(&mut self, now: Now, id: ItemId, direction: Direction, hold: Hold) {
        let delay = self.engine.config().map(|config| config.delay());
        let Some(held) = slot(&mut self.held, direction) else {
            return;
        };
        if held.id != id {
            return;
        }
        held.hold = Some(hold);
        held.deadline = match hold {
            Hold::Delay => delay.map(|delay| later(now.mono, delay)),
            _ => None,
        };
        log(direction, &held.facts, "waits");
        if direction == Direction::Incoming && matches!(held.place, Place::Clipboard) {
            held.place = Place::Leaving;
            let change = held.change.clone();
            self.take_off(change, true);
        }
    }

    /// Goes before every other job, because the item can be pasted until then.
    /// Only an older removal goes first, because it tells what goes back.
    fn take_off(&mut self, arrival: Change, keep: bool) {
        let is_removal = |job: &&Job| matches!(job, Job::TakeOff { .. });
        let place = self.jobs.iter().take_while(is_removal).count();
        self.jobs.insert(
            place,
            Job::TakeOff {
                arrival,
                earlier: None,
                keep,
            },
        );
    }

    // ---- The gates ----

    /// Open when at least one incoming copy could be allowed.
    fn incoming_gate(&self) -> Gate {
        if self.can_cross(Direction::Incoming) {
            Gate::Open
        } else {
            Gate::Closed
        }
    }

    /// Whether the policy, a timed window or a rule can let a copy through.
    fn can_cross(&self, direction: Direction) -> bool {
        self.engine.config().is_some_and(|config| {
            config.default_policy(direction) != Policy::Never
                || self.engine.windows().get(direction).is_some()
                || self
                    .rules
                    .iter()
                    .any(|rule| rule.is_for(direction) && rule.policy != Policy::Never)
        })
    }

    /// The file decides about the windows after a restart, so a failure is shown
    /// and tried again.
    fn save_windows(&mut self, windows: PerDirection<Option<Window>>) {
        match StateFile::new(self.paths.state()).save(&windows) {
            Ok(()) => {
                self.unsaved = None;
                self.problems.remove(&Topic::Windows);
            }
            Err(error) => {
                self.unsaved = Some(windows);
                self.problems.insert(
                    Topic::Windows,
                    format!(
                        "The timed windows could not be saved, and PasteGate tries again: {error}. If it restarts before that, a window you ended can open again, and a window you opened can be gone."
                    ),
                );
            }
        }
    }

    /// Sets what differs. Somebody else can change the settings at any time.
    fn set_gates(&mut self) {
        if self.state != State::Running {
            return;
        }
        let found = self.mac.gates();
        if !matches!(self.running, Some(Running::Share(_))) {
            let mut closed = Ok(());
            if found.outgoing != Gate::Closed {
                closed = self.mac.set_gate(Direction::Outgoing, Gate::Closed);
            }
            self.note_outgoing(closed);
        }
        let incoming = self.incoming_gate();
        let mut result = Ok(());
        if found.incoming != incoming {
            result = self.mac.set_gate(Direction::Incoming, incoming);
        }
        self.note_gate(result);
    }

    /// Nobody can stop macOS from offering a copy when a setting that we cannot
    /// change keeps the gate open. So the least is to say it.
    fn note_outgoing(&mut self, closed: Result<(), Error>) {
        self.unprotected = closed.is_err();
        match closed {
            Ok(()) => {
                self.problems.remove(&Topic::Unprotected);
            }
            Err(error) => {
                self.problems.insert(
                    Topic::Unprotected,
                    format!(
                        "Outgoing copies are NOT protected: {error}. Each copy on this Mac can reach your other devices, whatever the settings here say."
                    ),
                );
            }
        }
    }

    fn note_gate(&mut self, result: Result<(), Error>) {
        match result {
            Ok(()) => {
                self.problems.remove(&Topic::Gates);
            }
            Err(error) => {
                self.problems.insert(
                    Topic::Gates,
                    format!("PasteGate cannot control Universal Clipboard: {error}."),
                );
            }
        }
    }

    fn check(&mut self, now: Now) {
        self.set_gates();
        if let Some(windows) = self.unsaved.take() {
            self.save_windows(windows);
        }
        if mark_of(&self.paths.config()) != self.file {
            self.reload(now);
        }
        // Only a policy that looks at content needs the permission.
        let reads = self.needs_earlier() || self.can_cross(Direction::Outgoing);
        if reads
            && self.state == State::Running
            && matches!(self.mac.access(), Access::Denied | Access::Prompts)
        {
            self.problems.insert(
                Topic::Access,
                "PasteGate may not read the clipboard. Allow it in System Settings, Privacy & Security, Paste from Other Apps."
                    .to_owned(),
            );
        } else {
            self.problems.remove(&Topic::Access);
        }
    }

    // ---- Pause and quit ----

    /// The engine drops what waits. The gates go back later, in
    /// [`Controller::finish_suspend`].
    fn suspend(&mut self, now: Now, state: State) {
        if self.state == State::Quitting
            || (self.state == State::Paused && state != State::Quitting)
        {
            return;
        }
        let was_paused = self.state == State::Paused;
        self.state = state;
        if !was_paused {
            self.feed(now, Event::Pause);
        }
    }

    /// Whether something still has to happen on the clipboard. The content from
    /// before an incoming copy is only in memory. And if it came back after the
    /// outgoing gate opened, macOS would offer it to the other devices.
    fn is_busy(&mut self, now: Now) -> bool {
        // A job can hang behind a write that macOS never ends, so it counts too.
        let is_pending = self.running.is_some()
            || !self.jobs.is_empty()
            || self.mac.is_writing()
            || self.stuck.is_some();
        if !is_pending {
            self.writing_since = None;
            return false;
        }
        if self.state != State::Quitting {
            // A pause has no limit, and its time does not count for a quit.
            self.writing_since = None;
            return true;
        }
        let since = *self.writing_since.get_or_insert(now.mono);
        now.mono < later(since, LONGEST_WRITE)
    }

    /// Puts the settings back when no copy can leak by it: the last one is old
    /// enough, and nothing is left to do on the clipboard.
    fn finish_suspend(&mut self, now: Now) {
        self.restore_at = None;
        match self.state {
            State::Running => return,
            State::Paused => {}
            State::Pausing | State::Quitting => {
                // This comes before the count, so the count knows every write.
                if self.finished || self.is_busy(now) {
                    return;
                }
                let count = self.mac.count();
                if count > self.last.count {
                    self.last = Last {
                        count,
                        origin: None,
                        at: now.mono,
                    };
                }
                let quiet = later(self.last.at, QUIET);
                if now.mono < quiet {
                    self.restore_at = Some(quiet);
                    return;
                }
                let result = Direction::ALL
                    .map(|direction| self.mac.reset_gate(direction))
                    .into_iter()
                    .fold(Ok(()), Result::and);
                if self.mac.count() != count {
                    // A copy came at the same moment. Close, and wait again.
                    let closed = self.mac.set_gate(Direction::Outgoing, Gate::Closed);
                    self.note_outgoing(closed);
                    self.last.at = now.mono;
                    self.restore_at = Some(later(now.mono, QUIET));
                    return;
                }
                let restored = result.is_ok();
                self.note_gate(result);
                if restored {
                    self.failing_since = None;
                    // From here on nobody expects it to be closed.
                    self.note_outgoing(Ok(()));
                }
                // Each check tries a setting again that is not back yet.
                let since = (!restored).then(|| *self.failing_since.get_or_insert(now.mono));
                if self.state == State::Quitting {
                    if since.is_none_or(|since| now.mono >= later(since, LONGEST_RESTORE)) {
                        self.finished = true;
                        self.screen.finished();
                    }
                } else if restored {
                    self.state = State::Paused;
                }
            }
        }
        let failed = self.problems.get(&Topic::Gates).cloned();
        for reply in self.resets.drain(..) {
            reply(match &failed {
                None => Ok("paused, and the settings of macOS are back".to_owned()),
                Some(problem) => Err(problem.clone()),
            });
        }
    }

    // ---- What the user wants ----

    fn command(&mut self, now: Now, command: Command) -> Result<String, String> {
        if self.state == State::Quitting {
            return Err("PasteGate is quitting".to_owned());
        }
        match command {
            Command::Status | Command::Reset => Ok(String::new()),
            Command::Set { direction, policy } => self.edit(now, &Edit::Default(direction, policy)),
            Command::Preset { number } => {
                let preset = Preset::ALL.get(number).ok_or("unknown preset")?;
                self.edit(now, &Edit::Preset(*preset))
            }
            Command::Open { direction, minutes } => {
                let length = WindowLength::from_minutes(minutes)
                    .ok_or("a timed window lasts 1 minute to 24 hours")?;
                if self.state != State::Running {
                    return Err("PasteGate is paused".to_owned());
                }
                if self.engine.config().is_none() {
                    return Err("there is no valid configuration, so nothing can open".to_owned());
                }
                for direction in some_or_both(direction) {
                    self.feed(now, Event::OpenWindow { direction, length });
                }
                Ok(format!("open for {minutes} min"))
            }
            Command::End { direction } => {
                for direction in some_or_both(direction) {
                    self.feed(now, Event::CloseWindow(direction));
                }
                // It is over in any case. The file decides after a restart.
                Ok(if self.unsaved.is_none() {
                    "the timed window is over, and this is saved for a restart".to_owned()
                } else {
                    "the timed window is over, but this could not be saved yet, and PasteGate tries again. If it restarts before that, the window can open again. See: pastegate status".to_owned()
                })
            }
            Command::Share { copy } => self.release(now, Direction::Outgoing, copy),
            Command::Accept { copy } => self.release(now, Direction::Incoming, copy),
            Command::Cancel { direction, copy } => {
                let is_meant = |id: ItemId| copy.is_none_or(|copy| copy == id.number());
                let mut cancelled = false;
                for direction in some_or_both(direction) {
                    if direction == Direction::Outgoing
                        && self.share.take_if(|share| is_meant(share.id)).is_some()
                    {
                        cancelled = true;
                    }
                    let place = slot(&mut self.held, direction);
                    if !place.as_ref().is_some_and(|held| is_meant(held.id)) {
                        continue;
                    }
                    if place.take_if(|held| held.released).is_some() {
                        // Allowed, but not on the clipboard yet.
                        self.jobs.retain(|job| !matches!(job, Job::Deliver { .. }));
                        cancelled = true;
                    } else if let Some(id) = place.as_ref().map(|held| held.id) {
                        self.feed(now, Event::Reject(id));
                        cancelled = true;
                    }
                }
                if cancelled {
                    Ok("cancelled".to_owned())
                } else {
                    Err("no copy waits".to_owned())
                }
            }
            Command::Pause => {
                self.suspend(now, State::Pausing);
                Ok("paused".to_owned())
            }
            Command::Resume => {
                for reply in self.resets.drain(..) {
                    reply(Err("PasteGate was resumed".to_owned()));
                }
                self.feed(now, Event::Resume);
                Ok("running".to_owned())
            }
        }
    }

    /// `copy` is the one that the user saw. A newer one never crosses by this.
    fn release(
        &mut self,
        now: Now,
        direction: Direction,
        copy: Option<u64>,
    ) -> Result<String, String> {
        if let (Some(copy), Some(held)) = (copy, slot(&mut self.held, direction))
            && copy != held.id.number()
        {
            return Err(
                "a newer copy took the place of the one you chose, so nothing crossed".to_owned(),
            );
        }
        // A copy that came just now is not in the menu, and maybe not even known
        // here. Then nobody can mean what the answer would do.
        let is_newer =
            |held: &Held| direction == Direction::Outgoing && held.change.count != self.last.count;
        if self.mac.count() != self.last.count
            || self.held.get(direction).as_ref().is_some_and(is_newer)
        {
            return Err("the clipboard changed at this moment; look again and retry".to_owned());
        }
        let manual = slot(&mut self.held, direction)
            .as_ref()
            .is_some_and(|held| held.hold == Some(Hold::Manual) && !held.released);
        if !manual {
            return Err("no copy waits for this command".to_owned());
        }
        self.feed(now, Event::Share(direction));
        Ok(match direction {
            Direction::Incoming => "the copy goes to the clipboard".to_owned(),
            Direction::Outgoing => "the copy goes to your other devices".to_owned(),
        })
    }

    fn edit(&mut self, now: Now, edit: &Edit) -> Result<String, String> {
        rules::edit(&self.paths.config(), edit)?;
        self.reload(now);
        Ok("saved".to_owned())
    }

    fn reload(&mut self, now: Now) {
        let path = self.paths.config();
        self.file = mark_of(&path);
        let loaded = rules::load(&path);
        if let Ok(loaded) = &loaded {
            self.rules.clone_from(&loaded.rules);
            // It was allowed by the old settings.
            self.share = None;
        }
        self.feed(now, Event::ConfigLoaded(loaded.map(|loaded| loaded.config)));
        self.set_gates();
        // The old settings may not have needed it.
        self.read_again();
    }

    /// The content of a waiting copy, for a user who asks to see it.
    fn preview(&self, id: ItemId) -> Option<Snapshot> {
        Direction::ALL.into_iter().find_map(|direction| {
            let held = self.held.get(direction).as_ref()?;
            match &held.place {
                Place::Memory(content) if held.id == id => Some(content.clone()),
                _ => None,
            }
        })
    }

    // ---- What the user sees ----

    fn publish(&mut self, now: Now) {
        let new = (self.status(now), self.settings());
        if self.shown.as_ref() != Some(&new) {
            self.shown = Some(new.clone());
            self.screen.show(new.0, new.1);
        }
    }

    /// The state now.
    pub fn status(&self, now: Now) -> Status {
        let side = |direction, window: Option<Window>| Side {
            policy: self
                .engine
                .config()
                .map(|config| config.default_policy(direction).as_str().to_owned()),
            window_ends_ms: window.map(|window| window.ends.0),
            can_cross: self.can_cross(direction),
            unprotected: direction == Direction::Outgoing && self.unprotected,
            waiting: self.waiting(direction, now),
        };
        let windows = self.engine.windows();
        Status {
            state: self.state,
            universal_clipboard: self.mac.gates().sharing == Sharing::Enabled,
            incoming: side(Direction::Incoming, windows.incoming),
            outgoing: side(Direction::Outgoing, windows.outgoing),
            problems: self.problems.values().cloned().collect(),
            notice: self.notice.clone(),
        }
    }

    fn waiting(&self, direction: Direction, now: Now) -> Option<Waiting> {
        let show = |id: ItemId, wait, facts: &Item, deadline: Option<Mono>| Waiting {
            copy: id.number(),
            wait,
            kind: facts.kind.map_or("item", kind_word).to_owned(),
            bytes: facts.size,
            seconds_left: deadline.map(|at| at.0.saturating_sub(now.mono.0).div_ceil(1000)),
        };
        if direction == Direction::Outgoing
            && let Some(share) = &self.share
        {
            return Some(show(share.id, Wait::Transfer, &share.facts, None));
        }
        let held = self.held.get(direction).as_ref()?;
        let wait = match held.hold {
            _ if held.released => Wait::Transfer,
            Some(Hold::Ask) => Wait::Answer,
            Some(Hold::Delay) => Wait::Delay,
            Some(Hold::Manual) => Wait::Command,
            _ if matches!(held.place, Place::Leaving) => Wait::Download,
            _ => Wait::Fact,
        };
        Some(show(held.id, wait, &held.facts, held.deadline))
    }

    fn settings(&self) -> Settings {
        Settings {
            valid: self.engine.config().map(|config| ValidSettings {
                defaults: PerDirection {
                    incoming: config.default_policy(Direction::Incoming),
                    outgoing: config.default_policy(Direction::Outgoing),
                },
                ask_timeout: config.ask_timeout().as_secs(),
                delay: config.delay().as_secs(),
                allow_concealed: config.allow_concealed(),
                rules: self.rules.clone(),
            }),
            error: self.config_error.as_ref().map(ToString::to_string),
        }
    }
}

fn slot<T>(both: &mut PerDirection<T>, direction: Direction) -> &mut T {
    match direction {
        Direction::Incoming => &mut both.incoming,
        Direction::Outgoing => &mut both.outgoing,
    }
}

fn some_or_both(direction: Option<Direction>) -> impl Iterator<Item = Direction> {
    Direction::ALL
        .into_iter()
        .filter(move |one| direction.is_none_or(|wanted| wanted == *one))
}

/// Why a write failed for good.
fn why(error: &Error) -> String {
    match error {
        // Unlike `WriteStillRunning`, nothing follows later.
        Error::WriteNotStarted => {
            "macOS is still busy with earlier copies, so nothing was written".to_owned()
        }
        other => other.to_string(),
    }
}

fn later(time: Mono, by: Duration) -> Mono {
    let by = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
    Mono(time.0.saturating_add(by))
}

fn mark_of(path: &std::path::Path) -> Option<FileMark> {
    let data: Metadata = std::fs::metadata(path).ok()?;
    Some((data.ino(), data.mtime(), data.mtime_nsec(), data.len()))
}

/// `text, 12 bytes`.
fn facts_text(facts: &Item) -> String {
    let kind = facts.kind.map_or("copy", kind_word);
    match facts.size {
        None => kind.to_owned(),
        Some(size) => format!("{kind} ({})", crate::status::size_text(size)),
    }
}

fn reason_word(reason: Reason) -> &'static str {
    match reason {
        Reason::Protected => "blocked, protected",
        Reason::NoConfig => "blocked, no configuration",
        Reason::Rule(_) => "blocked by a rule",
        Reason::Default => "blocked by the policy",
        Reason::TimedOut => "blocked, no answer",
        Reason::Rejected => "cancelled",
        Reason::Replaced => "replaced",
        Reason::ConfigChanged => "blocked, new settings",
        Reason::Paused => "dropped, paused",
    }
}

/// The kind, the size and the decision. Nothing else may be logged.
fn log(direction: Direction, facts: &Item, decision: &str) {
    eprintln!("{:?} {}: {decision}", gate_of(direction), facts_text(facts));
}

#[cfg(test)]
mod tests;
