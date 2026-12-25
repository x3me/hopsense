//! The platform's warning that the machine is about to go.
//!
//! Every desktop gives a short window before sleep and before shutdown, and
//! this is where the agent takes it, hands the [`crate::gasp`] the reason,
//! and gives the window straight back. What each platform offers, and what
//! it does not, is written down here rather than assumed:
//!
//! | Platform | Sleep | Shutdown | How |
//! |---|---|---|---|
//! | macOS | yes | yes | `IORegisterForSystemPower`, acknowledged with `IOAllowPowerChange` |
//! | Windows | yes | no (see below) | `PowerRegisterSuspendResumeNotification`, no window needed |
//! | Linux | no (see below) | no | — |
//!
//! Everywhere, a signal that stops the process is a departure of its own
//! ([`Departure::AgentStop`]); that path lives in `main.rs` and `daemon.rs`
//! rather than here, because it is not a power event.
//!
//! **Windows shutdown.** A console build is told through the console
//! control handler, which the process already installs for termination. The
//! tray build has no console, and the window-message route
//! (`WM_QUERYENDSESSION`) would mean reaching into the event loop that owns
//! the menu-bar item. It is not done, so a Windows machine that is shut
//! down leaves an unexplained gap until it comes back, and then explains it
//! with the interval and no reason. That is the designed failure mode, not
//! a surprise.
//!
//! **Linux.** logind's DELAY inhibitor is the right mechanism and it is not
//! wired up: taking one means a D-Bus client, and the agent deliberately
//! has none outside the optional tray. `systemctl stop` and a shutdown both
//! arrive as `SIGTERM`, so both are recorded as the agent being stopped —
//! true, and less than logind would have told us. Named here so the gap
//! stays a gap.
//!
//! Nothing in here ever refuses a power change. A person closing their
//! laptop is not asking our permission.

use hopsense_core::away::Departure;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

/// What the platform hands the agent. Kept alive for as long as the agent
/// wants to be told; dropping it unregisters.
pub struct Watcher {
    #[cfg(target_os = "macos")]
    _inner: Option<macos::Registration>,
    #[cfg(windows)]
    _inner: Option<windows::Registration>,
}

/// Ask the platform to call `on_departure` before it takes the machine
/// away.
///
/// The callback runs on the platform's own notification thread and must
/// return promptly: the platform is told to go ahead the moment it does, so
/// everything the callback spends is a person waiting for their laptop to
/// close. The gasp's budget is what keeps that honest.
///
/// A platform with no hook returns a watcher that never fires. That is not
/// an error and is not logged as one: it is the table above.
pub fn watch<F>(on_departure: F) -> Watcher
where
    F: Fn(Departure) + Send + Sync + 'static,
{
    #[cfg(target_os = "macos")]
    {
        Watcher {
            _inner: macos::register(on_departure),
        }
    }
    #[cfg(windows)]
    {
        Watcher {
            _inner: windows::register(on_departure),
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = on_departure;
        Watcher {}
    }
}

/// Whether this build can be told about sleep at all: the loop asks before
/// it registers, beside the start-up line that says so (`notice`), since a
/// person diagnosing "why is there a gap every night" should not have to
/// read this file to find out.
pub const fn hooked() -> bool {
    cfg!(any(target_os = "macos", windows))
}

/// What the start-up log says about it, in one line.
pub fn notice() -> &'static str {
    if cfg!(target_os = "macos") {
        "power: sleep and shutdown are announced to the sink before they happen"
    } else if cfg!(windows) {
        "power: sleep is announced before it happens; a shutdown is explained on the next start"
    } else {
        "power: no sleep hook on this platform; an absence is explained on the next start"
    }
}
