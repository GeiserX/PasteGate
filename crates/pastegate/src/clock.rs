//! Both clocks of the engine.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pastegate_core::{Mono, Now, Wall};

unsafe extern "C" {
    /// Ticks since the start of the Mac, sleep included.
    safe fn mach_continuous_time() -> u64;
}

/// Reads both clocks.
pub fn now() -> Now {
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    Now {
        wall: Wall(millis(wall)),
        mono: Mono(ticks_to_millis(mach_continuous_time())),
    }
}

/// From one steady time to a later one. Zero when it has passed.
pub fn until(now: Mono, later: Mono) -> Duration {
    Duration::from_millis(later.0.saturating_sub(now.0))
}

#[expect(
    deprecated,
    reason = "libc points to the mach2 crate, which is not worth one call"
)]
fn ticks_to_millis(ticks: u64) -> u64 {
    let mut base = libc::mach_timebase_info { numer: 0, denom: 0 };
    // SAFETY: the pointer is valid for the call, which only writes to it.
    unsafe { libc::mach_timebase_info(&mut base) };
    let nanos = u128::from(ticks) * u128::from(base.numer) / u128::from(base.denom.max(1));
    u64::try_from(nanos / 1_000_000).unwrap_or(u64::MAX)
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_steady_clock_counts_milliseconds() {
        let before = now().mono.0;
        std::thread::sleep(Duration::from_millis(50));
        let passed = now().mono.0 - before;
        assert!((49..5000).contains(&passed), "{passed} ms");
    }
}
