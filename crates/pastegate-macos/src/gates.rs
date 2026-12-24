use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFMutableDictionary, CFNumber, CFPreferencesAppSynchronize,
    CFPreferencesCopyAppValue, CFPreferencesCopyValue, CFPreferencesSetValue,
    CFPreferencesSynchronize, CFPropertyList, CFRetained, CFString, CFType, kCFPreferencesAnyHost,
    kCFPreferencesCurrentUser,
};

use crate::{Error, Result};

const DAEMON_DOMAIN: &str = "com.apple.coreservices.useractivityd";
const JOURNAL_DOMAIN: &str = "io.github.geiserx.pastegate.gates";
const SHARING_KEY: &str = "ClipboardSharingEnabled";

/// Which way a copy travels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// From another device to this Mac.
    Incoming,
    /// From this Mac to the other devices.
    Outgoing,
}

impl Direction {
    /// Both directions.
    pub const ALL: [Self; 2] = [Self::Incoming, Self::Outgoing];

    fn key(self) -> &'static str {
        match self {
            Self::Incoming => "UASharedPboardRemoteAvailableTimeout",
            Self::Outgoing => "UASharedPboardLocalAdvertisementTime",
        }
    }
}

impl fmt::Display for Direction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Incoming => "incoming",
            Self::Outgoing => "outgoing",
        })
    }
}

/// The state of one direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Gate {
    /// Copies cross.
    Open,
    /// Copies do not cross.
    Closed,
}

impl fmt::Display for Gate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Open => "open",
            Self::Closed => "closed",
        })
    }
}

/// Whether Universal Clipboard is on at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Sharing {
    /// It is on, and the gates decide.
    Enabled,
    /// `ClipboardSharingEnabled` is false. Nothing crosses, whatever the gates say.
    Disabled,
}

/// What [`Gates::status`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GateStatus {
    /// Universal Clipboard as a whole.
    pub sharing: Sharing,
    /// The incoming gate.
    pub incoming: Gate,
    /// The outgoing gate.
    pub outgoing: Gate,
}

/// What [`Gates::reset`] did with one direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResetOutcome {
    /// PasteGate had not set it.
    NothingToDo,
    /// Our value is gone, and there was none before it.
    Removed,
    /// The value from before PasteGate is back.
    Restored,
    /// Someone else changed it after PasteGate did, so it stays.
    ChangedByOthers,
}

/// A value that PasteGate gives a key.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ours {
    /// What was there before PasteGate, also when that was nothing.
    Original,
    Zero,
    Deleted,
}

/// The journal of one key.
struct Entry {
    /// The value from before PasteGate.
    previous: Option<CFRetained<CFPropertyList>>,
    ours: Ours,
    /// The value that a change was about to write. It stays here when the
    /// process ends in the middle, and then the key can hold either value.
    next: Option<Ours>,
}

/// The two gates of Universal Clipboard.
///
/// A closed gate is the value `0` in the settings of Apple's clipboard daemon.
/// Before the first change, the earlier value goes into a journal in PasteGate's
/// own settings. So [`Gates::reset`] also works in a new process after a crash.
///
/// Two processes must not change the gates at the same moment. Inside one
/// process that is safe.
#[derive(Debug, Clone)]
pub struct Gates {
    domain: String,
    journal: String,
}

impl Default for Gates {
    fn default() -> Self {
        Self::new()
    }
}

impl Gates {
    /// The gates of this user account.
    pub fn new() -> Self {
        Self::with_domains(DAEMON_DOMAIN, JOURNAL_DOMAIN)
    }

    /// Gates in other settings domains, for tests. They control nothing.
    pub fn with_domains(domain: &str, journal: &str) -> Self {
        Self {
            domain: domain.to_owned(),
            journal: journal.to_owned(),
        }
    }

    /// Reads both gates and the main switch.
    pub fn status(&self) -> GateStatus {
        GateStatus {
            sharing: self.sharing(),
            incoming: self.gate(Direction::Incoming),
            outgoing: self.gate(Direction::Outgoing),
        }
    }

    /// Whether Universal Clipboard is on at all.
    pub fn sharing(&self) -> Sharing {
        match self.effective(SHARING_KEY) {
            Some(value) if is_zero(&value) => Sharing::Disabled,
            _ => Sharing::Enabled,
        }
    }

    /// The state the daemon sees, whoever set it.
    pub fn gate(&self, direction: Direction) -> Gate {
        match self.effective(direction.key()) {
            Some(value) if is_zero(&value) => Gate::Closed,
            _ => Gate::Open,
        }
    }

    /// Opens or closes one direction and reads it back.
    ///
    /// The daemon looks at a copy several times in the first second. So a copy
    /// made behind the closed outgoing gate still crosses when the gate opens
    /// right after it. Wait 2 seconds after the last copy before opening it.
    pub fn set(&self, direction: Direction, gate: Gate) -> Result<()> {
        let _turn = turn();
        let entry = self.begin(direction, gate)?;
        self.finish(direction, entry)?;

        if self.gate(direction) == gate {
            Ok(())
        } else {
            Err(Error::GateNotConfirmed {
                direction,
                wanted: gate,
            })
        }
    }

    /// Writes down what a change starts from and what it will write. From here
    /// on the change can stop at any point, and the journal still knows both.
    fn begin(&self, direction: Direction, gate: Gate) -> Result<Entry> {
        let current = read(&self.domain, direction.key());
        let entry = self.entry(direction);
        let owned = entry.and_then(|entry| Some((entry.found(current.as_deref())?, entry)));
        let (ours, previous) = match owned {
            Some((ours, entry)) => (ours, entry.previous),
            // The first change, or somebody else changed the key after us.
            None => (Ours::Original, current),
        };
        let next = match gate {
            Gate::Closed => Ours::Zero,
            // The original value was a closed gate.
            Gate::Open if previous.as_deref().is_some_and(is_zero) => Ours::Deleted,
            Gate::Open => Ours::Original,
        };
        let entry = Entry {
            previous,
            ours,
            next: Some(next),
        };
        self.remember(direction, &entry)?;
        Ok(entry)
    }

    /// Makes the change that [`Gates::begin`] wrote down.
    fn finish(&self, direction: Direction, mut entry: Entry) -> Result<()> {
        let Some(next) = entry.next.take() else {
            return Ok(());
        };
        let zero = CFNumber::new_i64(0);
        let value: Option<&CFPropertyList> = match next {
            Ours::Original => entry.previous.as_deref(),
            Ours::Zero => Some(&zero),
            Ours::Deleted => None,
        };
        write(&self.domain, direction.key(), value)?;
        if next == Ours::Original {
            self.forget(direction)
        } else {
            entry.ours = next;
            self.remember(direction, &entry)
        }
    }

    /// Takes back only what PasteGate set in one direction. It needs no state
    /// from the process that set it. For the outgoing gate the same wait applies
    /// as for [`Gates::set`].
    pub fn reset(&self, direction: Direction) -> Result<ResetOutcome> {
        let _turn = turn();
        let Some(entry) = self.entry(direction) else {
            return Ok(ResetOutcome::NothingToDo);
        };
        let key = direction.key();
        let outcome = if entry.found(read(&self.domain, key).as_deref()).is_some() {
            write(&self.domain, key, entry.previous.as_deref())?;
            match entry.previous {
                Some(_) => ResetOutcome::Restored,
                None => ResetOutcome::Removed,
            }
        } else {
            ResetOutcome::ChangedByOthers
        };
        self.forget(direction)?;
        Ok(outcome)
    }

    fn effective(&self, key: &str) -> Option<CFRetained<CFPropertyList>> {
        let domain = CFString::from_str(&self.domain);
        CFPreferencesAppSynchronize(&domain);
        CFPreferencesCopyAppValue(&CFString::from_str(key), &domain)
    }

    fn entry(&self, direction: Direction) -> Option<Entry> {
        let stored = read(&self.journal, direction.key())?;
        let stored = stored.downcast::<CFDictionary>().ok()?;
        // SAFETY: a dictionary from the settings is a property list, so its
        // keys are CFString and its values are CoreFoundation objects.
        let stored =
            unsafe { CFRetained::cast_unchecked::<CFDictionary<CFString, CFType>>(stored) };
        let state = |name| {
            let value = stored.get(&CFString::from_static_str(name))?;
            Ours::named(&value.downcast_ref::<CFString>()?.to_string())
        };
        Some(Entry {
            previous: stored.get(&CFString::from_static_str("previous")),
            ours: state("ours")?,
            next: state("next"),
        })
    }

    fn remember(&self, direction: Direction, entry: &Entry) -> Result<()> {
        let stored = CFMutableDictionary::<CFString, CFType>::empty();
        let ours = CFString::from_static_str(entry.ours.name());
        stored.set(&CFString::from_static_str("ours"), &ours);
        if let Some(next) = entry.next {
            let next = CFString::from_static_str(next.name());
            stored.set(&CFString::from_static_str("next"), &next);
        }
        if let Some(previous) = &entry.previous {
            stored.set(&CFString::from_static_str("previous"), previous);
        }
        write(&self.journal, direction.key(), Some(stored.as_opaque()))
    }

    fn forget(&self, direction: Direction) -> Result<()> {
        write(&self.journal, direction.key(), None)
    }
}

impl Ours {
    fn name(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Zero => "zero",
            Self::Deleted => "deleted",
        }
    }

    fn named(name: &str) -> Option<Self> {
        [Self::Original, Self::Zero, Self::Deleted]
            .into_iter()
            .find(|ours| ours.name() == name)
    }
}

impl Entry {
    /// Which of our values the key holds. `None` means that somebody else
    /// changed it.
    fn found(&self, current: Option<&CFPropertyList>) -> Option<Ours> {
        [Some(self.ours), self.next]
            .into_iter()
            .flatten()
            .find(|ours| match ours {
                Ours::Original => current == self.previous.as_deref(),
                Ours::Zero => current.is_some_and(is_zero),
                Ours::Deleted => current.is_none(),
            })
    }
}

/// One change at a time, because each one reads and writes several values.
fn turn() -> MutexGuard<'static, ()> {
    static TURN: Mutex<()> = Mutex::new(());
    TURN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Zero, false and the text "0" all count as zero, as they do for the daemon.
fn is_zero(value: &CFType) -> bool {
    if let Some(number) = value.downcast_ref::<CFNumber>() {
        number.as_f64() == Some(0.0)
    } else if let Some(boolean) = value.downcast_ref::<CFBoolean>() {
        !boolean.as_bool()
    } else if let Some(text) = value.downcast_ref::<CFString>() {
        text.to_string().trim().parse::<f64>() == Ok(0.0)
    } else {
        false
    }
}

fn read(domain: &str, key: &str) -> Option<CFRetained<CFPropertyList>> {
    // SAFETY: both are constants that CoreFoundation sets up when it loads.
    let (user, host) = unsafe { (kCFPreferencesCurrentUser, kCFPreferencesAnyHost) };
    let domain = CFString::from_str(domain);
    CFPreferencesSynchronize(&domain, user, host);
    CFPreferencesCopyValue(&CFString::from_str(key), &domain, user, host)
}

fn write(domain: &str, key: &str, value: Option<&CFPropertyList>) -> Result<()> {
    // SAFETY: both are constants that CoreFoundation sets up when it loads.
    let (user, host) = unsafe { (kCFPreferencesCurrentUser, kCFPreferencesAnyHost) };
    let domain = CFString::from_str(domain);
    // SAFETY: every caller passes a value that came from the settings or one
    // built here from booleans, numbers and strings, so it is a property list.
    unsafe { CFPreferencesSetValue(&CFString::from_str(key), value, &domain, user, host) };
    if CFPreferencesSynchronize(&domain, user, host) {
        Ok(())
    } else {
        Err(Error::SettingsNotSaved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestGates;

    const OUT: &str = "UASharedPboardLocalAdvertisementTime";

    fn number(gates: &Gates) -> Option<i64> {
        read(&gates.domain, OUT)?
            .downcast_ref::<CFNumber>()?
            .as_i64()
    }

    fn put(gates: &Gates, key: &str, value: i64) {
        write(&gates.domain, key, Some(&CFNumber::new_i64(value))).unwrap();
    }

    #[test]
    fn each_gate_moves_alone() {
        let gates = TestGates::new();
        assert_eq!(gates.status().incoming, Gate::Open);
        for (one, other) in [
            (Direction::Incoming, Direction::Outgoing),
            (Direction::Outgoing, Direction::Incoming),
        ] {
            gates.set(one, Gate::Closed).unwrap();
            assert_eq!(gates.gate(one), Gate::Closed);
            assert_eq!(gates.gate(other), Gate::Open);
            gates.set(one, Gate::Open).unwrap();
            assert_eq!(gates.gate(one), Gate::Open);
        }
        assert!(read(&gates.domain, OUT).is_none(), "open deletes the key");
    }

    #[test]
    fn reset_works_from_a_new_process_and_repeats() {
        let gates = TestGates::new();
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        let after_crash = Gates::with_domains(&gates.domain, &gates.journal);
        assert_eq!(
            after_crash.reset(Direction::Outgoing),
            Ok(ResetOutcome::Removed)
        );
        assert_eq!(after_crash.gate(Direction::Outgoing), Gate::Open);
        assert_eq!(
            after_crash.reset(Direction::Outgoing),
            Ok(ResetOutcome::NothingToDo)
        );
    }

    #[test]
    fn an_earlier_value_comes_back() {
        let gates = TestGates::new();
        put(&gates, OUT, 45);
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        assert_eq!(number(&gates), Some(0));
        gates.set(Direction::Outgoing, Gate::Open).unwrap();
        assert_eq!(number(&gates), Some(45));
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        assert_eq!(gates.reset(Direction::Outgoing), Ok(ResetOutcome::Restored));
        assert_eq!(number(&gates), Some(45));
    }

    #[test]
    fn an_earlier_zero_opens_and_comes_back_on_reset() {
        let gates = TestGates::new();
        put(&gates, OUT, 0);
        gates.set(Direction::Outgoing, Gate::Open).unwrap();
        assert_eq!(gates.gate(Direction::Outgoing), Gate::Open);
        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        gates.set(Direction::Outgoing, Gate::Open).unwrap();
        assert_eq!(gates.reset(Direction::Outgoing), Ok(ResetOutcome::Restored));
        assert_eq!(number(&gates), Some(0));
    }

    #[test]
    fn a_change_that_stops_halfway_keeps_the_original_value() {
        for original in [None, Some(0), Some(45)] {
            for first in [Gate::Open, Gate::Closed] {
                for (second, written) in [
                    (Gate::Open, false),
                    (Gate::Open, true),
                    (Gate::Closed, false),
                    (Gate::Closed, true),
                ] {
                    let gates = TestGates::new();
                    if let Some(value) = original {
                        put(&gates, OUT, value);
                    }
                    let interrupted = || {
                        gates.set(Direction::Outgoing, first).unwrap();
                        let entry = gates.begin(Direction::Outgoing, second).unwrap();
                        if written {
                            // Stops before the journal says that it is done.
                            let halfway = read(&gates.journal, OUT);
                            gates.finish(Direction::Outgoing, entry).unwrap();
                            write(&gates.journal, OUT, halfway.as_deref()).unwrap();
                        }
                    };
                    let case = format!("{original:?}, {first}, {second}, {written}");
                    interrupted();
                    gates.reset(Direction::Outgoing).unwrap();
                    assert_eq!(number(&gates), original, "reset after {case}");

                    // An app that starts again closes the gate first.
                    interrupted();
                    gates.set(Direction::Outgoing, Gate::Closed).unwrap();
                    assert_eq!(number(&gates), Some(0));
                    gates.reset(Direction::Outgoing).unwrap();
                    assert_eq!(number(&gates), original, "restart after {case}");
                }
            }
        }
    }

    #[test]
    fn a_foreign_value_after_an_interrupted_change_stays() {
        let gates = TestGates::new();
        put(&gates, OUT, 0);
        gates.set(Direction::Outgoing, Gate::Open).unwrap();
        gates.begin(Direction::Outgoing, Gate::Closed).unwrap();
        put(&gates, OUT, 30);
        assert_eq!(
            gates.reset(Direction::Outgoing),
            Ok(ResetOutcome::ChangedByOthers)
        );
        assert_eq!(number(&gates), Some(30));
    }

    #[test]
    fn reset_leaves_what_others_set() {
        let gates = TestGates::new();
        put(&gates, OUT, 0);
        assert_eq!(
            gates.reset(Direction::Outgoing),
            Ok(ResetOutcome::NothingToDo)
        );
        assert_eq!(number(&gates), Some(0));

        gates.set(Direction::Outgoing, Gate::Closed).unwrap();
        put(&gates, OUT, 30);
        assert_eq!(
            gates.reset(Direction::Outgoing),
            Ok(ResetOutcome::ChangedByOthers)
        );
        assert_eq!(number(&gates), Some(30));
    }

    #[test]
    fn the_main_switch_is_reported() {
        let gates = TestGates::new();
        assert_eq!(gates.sharing(), Sharing::Enabled);
        write(&gates.domain, SHARING_KEY, Some(CFBoolean::new(true))).unwrap();
        assert_eq!(gates.sharing(), Sharing::Enabled);
        write(&gates.domain, SHARING_KEY, Some(CFBoolean::new(false))).unwrap();
        assert_eq!(gates.sharing(), Sharing::Disabled);
        assert_eq!(gates.gate(Direction::Outgoing), Gate::Open);
    }

    #[test]
    fn a_value_for_this_host_that_wins_is_an_error() {
        let gates = TestGates::new();
        gates.set_for_this_host(OUT, Some(90));
        let result = gates.set(Direction::Outgoing, Gate::Closed);
        gates.set_for_this_host(OUT, None);
        assert_eq!(
            result,
            Err(Error::GateNotConfirmed {
                direction: Direction::Outgoing,
                wanted: Gate::Closed
            })
        );
    }

    #[test]
    fn zero_in_every_form() {
        assert!(is_zero(&CFNumber::new_f64(0.0)));
        assert!(is_zero(CFBoolean::new(false)));
        assert!(is_zero(&CFString::from_str("0")));
        assert!(!is_zero(&CFNumber::new_f64(0.5)));
        assert!(!is_zero(&CFString::from_str("text")));
    }
}
