//! A clock that keeps counting while the machine sleeps and never steps.
//!
//! The loop's wall clock ([`crate::probe::wall_now`]) sees a suspend, but it
//! also jumps whenever the time is set — NTP stepping it, a box with no RTC
//! booting at 1970, a person changing the date — and a jump looks exactly
//! like a suspend to anything that subtracts two wall readings. The standard
//! monotonic clocks do not jump, but on Linux and macOS they stop while the
//! machine is asleep, so they cannot see a sleep at all. What the seam
//! detector needs is the third kind: monotonic, and counting through
//! suspend (`design/unwatched-time.md`).
//!
//! * Linux: `CLOCK_BOOTTIME` — "identical to CLOCK_MONOTONIC, except that it
//!   also includes any time that the system is suspended" (`clock_gettime(2)`).
//! * macOS: `CLOCK_MONOTONIC` — on Darwin it "will continue to increment
//!   while the system is asleep", unlike `CLOCK_UPTIME_RAW`, which "does not"
//!   (Libc `clock_gettime.3`). Not Linux's meaning of the same name.
//! * Windows: `GetTickCount64` — milliseconds "since the system was
//!   started", which Microsoft contrasts with `QueryUnbiasedInterruptTime`
//!   for "the time the system has spent in the working state". 10–16 ms
//!   resolution, far below the six-second seam it is compared against.
//!
//! Only differences between two readings mean anything; the origin is
//! unspecified on every platform.

/// Seconds on the suspend-inclusive monotonic clock.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn awake_now() -> f64 {
    clock_seconds(libc::CLOCK_BOOTTIME)
}

/// Seconds on the suspend-inclusive monotonic clock.
#[cfg(target_os = "macos")]
pub fn awake_now() -> f64 {
    clock_seconds(libc::CLOCK_MONOTONIC)
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
fn clock_seconds(id: libc::clockid_t) -> f64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a live, writable timespec and `id` a clock this
    // platform defines; clock_gettime writes the struct and nothing else.
    let rc = unsafe { libc::clock_gettime(id, &mut ts) };
    if rc != 0 {
        // Never observed for these clock ids. Falling back to the wall
        // clock keeps the loop running; its steps are then seams, which
        // is the safe direction (withdrawn, never invented).
        return crate::probe::wall_now();
    }
    ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
}

/// Seconds on the suspend-inclusive monotonic clock.
#[cfg(windows)]
pub fn awake_now() -> f64 {
    // SAFETY: no arguments, no pointers; it reads a system counter.
    let ms = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
    ms as f64 / 1000.0
}

/// Seconds on the suspend-inclusive monotonic clock.
#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    windows
)))]
pub fn awake_now() -> f64 {
    crate::probe::wall_now()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_never_goes_backwards_and_advances_with_real_time() {
        let a = awake_now();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let b = awake_now();
        assert!(b >= a, "{a} then {b}");
        // Windows' tick has 10–16 ms resolution; 30 ms is above it.
        assert!(b - a >= 0.010, "{a} then {b}");
        assert!(b - a < 5.0, "{a} then {b}");
    }
}
