use std::time::Duration;

/// Wall-clock time: milliseconds since the Unix epoch. The user or a time
/// server can move it. Only timed windows use it, because they outlive the
/// process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Wall(pub u64);

/// Milliseconds on a clock that never goes back and that **keeps counting while
/// the Mac sleeps**. The start point is free. Rust's `Instant` stops during
/// sleep on macOS, so it is not a correct source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mono(pub u64);

impl Mono {
    pub(crate) fn after(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(millis(duration)))
    }
}

/// Both clocks, read together when the event happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    /// Wall-clock time.
    pub wall: Wall,
    /// Steady time.
    pub mono: Mono,
}

/// How long a timed window lasts: 1 minute to 24 hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowLength(u64);

impl WindowLength {
    const MAX_MINUTES: u64 = 24 * 60;

    /// `None` when `minutes` is 0 or more than 24 hours.
    pub fn from_minutes(minutes: u64) -> Option<Self> {
        (1..=Self::MAX_MINUTES)
            .contains(&minutes)
            .then_some(Self(minutes * 60_000))
    }
}

/// A timed window as it is stored: absolute times, so it survives a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// When the user opened it.
    pub opened: Wall,
    /// When it ends.
    pub ends: Wall,
}

/// A window in this process. It ends when the wall clock reaches its end or
/// when its real length has passed, whichever comes first. A clock set back
/// therefore cannot extend it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunningWindow {
    pub(crate) window: Window,
    pub(crate) deadline: Mono,
}

impl RunningWindow {
    pub(crate) fn open(now: Now, length: WindowLength) -> Self {
        Self {
            window: Window {
                opened: now.wall,
                ends: Wall(now.wall.0.saturating_add(length.0)),
            },
            deadline: Mono(now.mono.0.saturating_add(length.0)),
        }
    }

    /// Picks up a stored window. `None` when it is over, when the clock is now
    /// before the moment it was opened, or when the stored times make no sense.
    pub(crate) fn restore(window: Window, now: Now) -> Option<Self> {
        let length = window.ends.0.checked_sub(window.opened.0)?;
        if length > WindowLength::MAX_MINUTES * 60_000 || now.wall < window.opened {
            return None;
        }
        let left = window.ends.0.checked_sub(now.wall.0).filter(|&ms| ms > 0)?;
        Some(Self {
            window,
            deadline: Mono(now.mono.0.saturating_add(left)),
        })
    }

    pub(crate) fn is_over(&self, now: Now) -> bool {
        now.wall >= self.window.ends || now.mono >= self.deadline
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
