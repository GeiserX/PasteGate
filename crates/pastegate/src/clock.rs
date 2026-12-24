//! Both clocks of the engine.

use std::ffi::CStr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pastegate_core::{BootId, Mono, Now, Wall};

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

/// Names this boot of the Mac. If macOS does not say it, the name is one that no
/// other start can have, so that no stored window goes on.
pub fn boot() -> BootId {
    let digits: String = sysctl(c"kern.bootsessionuuid")
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_hexdigit)
        .collect();
    match u128::from_str_radix(&digits, 16) {
        Ok(id) if digits.len() == 32 => BootId(id),
        _ => BootId(u128::from(now().wall.0) << 64 | u128::from(std::process::id())),
    }
}

/// A text that the kernel tells.
pub fn sysctl(name: &CStr) -> Option<String> {
    let mut text = [0u8; 256];
    let mut length = text.len();
    // SAFETY: the name ends with a zero, `length` is the size of `text`, and
    // nothing is set.
    let failed = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            text.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if failed != 0 {
        return None;
    }
    let text = CStr::from_bytes_until_nul(&text).ok()?;
    text.to_str().ok().map(str::to_owned)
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

    #[test]
    fn the_boot_has_the_name_that_macos_gives_it() {
        let said = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .unwrap();
        let said = String::from_utf8(said.stdout).unwrap().replace('-', "");
        assert_eq!(format!("{:032X}", boot().0), said.trim());
    }
}
