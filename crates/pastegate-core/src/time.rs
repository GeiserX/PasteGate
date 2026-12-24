use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use crate::item::PerDirection;

/// Wall-clock time: milliseconds since the Unix epoch. The user or a time
/// server can move it. Only timed windows use it, because they outlive the
/// process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Wall(pub u64);

/// Milliseconds on a clock that never goes back, that **keeps counting while the
/// Mac sleeps**, and that every process sees alike until the next boot. On macOS
/// that is `mach_continuous_time`. Rust's `Instant` stops during sleep, so it is
/// not a correct source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Mono(pub u64);

impl Mono {
    pub(crate) fn after(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(millis(duration)))
    }
}

/// Names one boot of the Mac. [`Mono`] times compare only inside the same boot.
/// On macOS the value is `kern.bootsessionuuid`. `kern.boottime` is not a
/// correct source, because it moves with the wall clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootId(pub u128);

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
    const MIN_MS: u64 = 60_000;
    const MAX_MS: u64 = 24 * 60 * 60_000;

    /// `None` when `minutes` is 0 or more than 24 hours.
    pub fn from_minutes(minutes: u64) -> Option<Self> {
        let ms = minutes.checked_mul(60_000)?;
        (Self::MIN_MS..=Self::MAX_MS)
            .contains(&ms)
            .then_some(Self(ms))
    }
}

/// A timed window as it is stored. It ends when the wall clock reaches `ends` or
/// when the steady clock reaches `deadline`, whichever comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// When the user opened it.
    pub opened: Wall,
    /// When it ends.
    pub ends: Wall,
    /// When its real length has passed.
    pub deadline: Mono,
    /// The boot that `deadline` belongs to.
    pub boot: BootId,
}

impl Window {
    /// The steady time when it was opened. `None` when the parts do not fit
    /// together, so that PasteGate cannot have written them.
    fn opened_mono(&self) -> Option<Mono> {
        let length = self.ends.0.checked_sub(self.opened.0)?;
        if !(WindowLength::MIN_MS..=WindowLength::MAX_MS).contains(&length) {
            return None;
        }
        self.deadline.0.checked_sub(length).map(Mono)
    }
}

impl PerDirection<Option<Window>> {
    /// One impossible window means that the stored state cannot be trusted.
    pub(crate) fn is_possible(&self) -> bool {
        [self.incoming, self.outgoing]
            .iter()
            .flatten()
            .all(|window| window.opened_mono().is_some())
    }
}

/// A window in this process.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RunningWindow {
    pub(crate) window: Window,
    /// Two windows can have the same times when the clock was set back.
    pub(crate) serial: u64,
}

impl RunningWindow {
    pub(crate) fn open(now: Now, boot: BootId, length: WindowLength) -> Self {
        Self {
            window: Window {
                opened: now.wall,
                ends: Wall(now.wall.0.saturating_add(length.0)),
                deadline: Mono(now.mono.0.saturating_add(length.0)),
                boot,
            },
            serial: next_serial(),
        }
    }

    /// Picks up a stored window. `None` when it is over, when it is from another
    /// boot, or when one of the clocks is now before the moment it was opened.
    /// In the last two cases nothing shows how much of its time is left.
    pub(crate) fn restore(window: Window, now: Now, boot: BootId) -> Option<Self> {
        let running = Self {
            window,
            serial: next_serial(),
        };
        let continuous =
            window.boot == boot && now.wall >= window.opened && now.mono >= window.opened_mono()?;
        (continuous && !running.is_over(now)).then_some(running)
    }

    pub(crate) fn is_over(&self, now: Now) -> bool {
        now.wall >= self.window.ends || now.mono >= self.window.deadline
    }

    /// The steady time when it ends if nobody moves the wall clock again.
    pub(crate) fn wake_at(&self, now: Now) -> Mono {
        let by_wall = now
            .mono
            .0
            .saturating_add(self.window.ends.0.saturating_sub(now.wall.0));
        self.window.deadline.min(Mono(by_wall))
    }
}

/// A number that no other caller in this process gets. Item ids use it too, so
/// that two engines, or an engine and its clone, never give the same id.
pub(crate) fn next_serial() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
