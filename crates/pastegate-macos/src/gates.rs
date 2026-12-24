use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFPreferencesAppSynchronize, CFPreferencesCopyAppValue,
    CFPreferencesCopyValue, CFPreferencesSetValue, CFPreferencesSynchronize, CFPropertyList,
    CFRetained, CFString, CFType, kCFPreferencesAnyHost, kCFPreferencesCurrentUser,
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

/// What PasteGate last did to a key.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ours {
    Zero,
    Deleted,
}

struct Entry {
    ours: Ours,
    previous: Option<CFRetained<CFPropertyList>>,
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
        let key = direction.key();
        let current = read(&self.domain, key);
        let previous = match self.entry(direction) {
            Some(entry) if entry.ours.is(current.as_deref()) => entry.previous,
            // The first change, or somebody else changed the key after us.
            _ => current.clone(),
        };

        match gate {
            Gate::Closed => {
                // The journal goes first. A crash between the two steps then
                // leaves an entry that does not match, and reset ignores it.
                self.remember(direction, Ours::Zero, previous.as_deref())?;
                write(&self.domain, key, Some(&CFNumber::new_i64(0)))?;
            }
            Gate::Open => match previous {
                Some(value) if is_zero(&value) => {
                    self.remember(direction, Ours::Deleted, Some(&value))?;
                    write(&self.domain, key, None)?;
                }
                original => {
                    write(&self.domain, key, original.as_deref())?;
                    self.forget(direction)?;
                }
            },
        }

        if self.gate(direction) == gate {
            Ok(())
        } else {
            Err(Error::GateNotConfirmed {
                direction,
                wanted: gate,
            })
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
        let outcome = if entry.ours.is(read(&self.domain, key).as_deref()) {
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
        let ours = stored.get(&CFString::from_static_str("closed"))?;
        Some(Entry {
            ours: if is_zero(&ours) {
                Ours::Deleted
            } else {
                Ours::Zero
            },
            previous: stored.get(&CFString::from_static_str("previous")),
        })
    }

    fn remember(
        &self,
        direction: Direction,
        ours: Ours,
        previous: Option<&CFPropertyList>,
    ) -> Result<()> {
        let closed_key = CFString::from_static_str("closed");
        let previous_key = CFString::from_static_str("previous");
        let closed: &CFType = CFBoolean::new(ours == Ours::Zero);
        let entry = match previous {
            Some(value) => {
                CFDictionary::from_slices(&[&*closed_key, &*previous_key], &[closed, value])
            }
            None => CFDictionary::from_slices(&[&*closed_key], &[closed]),
        };
        write(&self.journal, direction.key(), Some(entry.as_opaque()))
    }

    fn forget(&self, direction: Direction) -> Result<()> {
        write(&self.journal, direction.key(), None)
    }
}

impl Ours {
    fn is(self, current: Option<&CFPropertyList>) -> bool {
        match self {
            Self::Zero => current.is_some_and(is_zero),
            Self::Deleted => current.is_none(),
        }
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
