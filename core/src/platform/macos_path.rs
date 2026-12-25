//! macOS: the system's own verdict on the current path's cost, from
//! Network.framework's public C API (`nw_path_monitor`, macOS 10.14+).
//!
//! `nw_path_is_expensive` is true for "an interface that is considered
//! expensive, such as Cellular or a Personal Hotspot", and
//! `nw_path_is_constrained` (10.15+) is Low Data Mode, the user's own
//! declaration that data on this network is limited. Either is a platform
//! answer that data costs something right now, which is what `metered`
//! means on the other two platforms (Windows' connection cost, Network
//! Manager's metered state). Apple's reference:
//! <https://developer.apple.com/documentation/network/nw_path_is_expensive(_:)>.
//!
//! The monitor is asynchronous by design: there is no call that returns the
//! current path. So one monitor is started on first use, on a serial queue
//! of its own, and its update handler stores the latest answer in an atomic
//! the measurement loop reads without waiting. Until the first update
//! arrives (milliseconds after start) the answer is `None`, never a guess.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use block2::RcBlock;
use dispatch2::DispatchQueue;

/// `nw_path_status_satisfied`: the path is usable.
const STATUS_SATISFIED: i32 = 1;

const UNKNOWN: u8 = 0;
const NOT_METERED: u8 = 1;
const METERED: u8 = 2;

#[link(name = "Network", kind = "framework")]
unsafe extern "C" {
    fn nw_path_monitor_create() -> *mut c_void;
    fn nw_path_monitor_set_queue(monitor: *mut c_void, queue: *mut c_void);
    fn nw_path_monitor_set_update_handler(
        monitor: *mut c_void,
        handler: *mut block2::Block<dyn Fn(*mut c_void)>,
    );
    fn nw_path_monitor_start(monitor: *mut c_void);
    fn nw_path_get_status(path: *mut c_void) -> i32;
    fn nw_path_is_expensive(path: *mut c_void) -> bool;
    fn nw_path_is_constrained(path: *mut c_void) -> bool;
}

static STATE: AtomicU8 = AtomicU8::new(UNKNOWN);
static STARTED: OnceLock<()> = OnceLock::new();

/// Pure: the stored state from one path update.
pub fn state_of(satisfied: bool, expensive: bool, constrained: bool) -> u8 {
    if !satisfied {
        UNKNOWN
    } else if expensive || constrained {
        METERED
    } else {
        NOT_METERED
    }
}

/// Pure: the answer the rest of the agent reads.
pub fn answer_of(state: u8) -> Option<bool> {
    match state {
        METERED => Some(true),
        NOT_METERED => Some(false),
        _ => None,
    }
}

fn start() {
    // The queue and the handler live for the life of the process, as the
    // monitor does: both are leaked on purpose, once.
    let queue = DispatchQueue::new("hopsense-path-cost", None);
    let handler = RcBlock::new(|path: *mut c_void| {
        if path.is_null() {
            return;
        }
        // SAFETY: `path` is the nw_path_t the framework passes to the update
        // handler, valid for the duration of the call.
        let state = unsafe {
            state_of(
                nw_path_get_status(path) == STATUS_SATISFIED,
                nw_path_is_expensive(path),
                nw_path_is_constrained(path),
            )
        };
        STATE.store(state, Ordering::Relaxed);
    });
    // SAFETY: the monitor is a fresh object; the queue pointer is a live
    // dispatch_queue_t kept alive by leaking its retain below; the handler
    // is copied by the framework and also kept alive here.
    unsafe {
        let monitor = nw_path_monitor_create();
        if monitor.is_null() {
            return;
        }
        let q = dispatch2::DispatchRetained::as_ptr(&queue).as_ptr() as *mut c_void;
        nw_path_monitor_set_queue(monitor, q);
        nw_path_monitor_set_update_handler(monitor, RcBlock::as_ptr(&handler));
        nw_path_monitor_start(monitor);
    }
    std::mem::forget(queue);
    std::mem::forget(handler);
}

/// The system's answer for the current path: `Some(true)` when it is
/// expensive or in Low Data Mode, `Some(false)` when neither, `None` until
/// the monitor has reported a usable path.
pub fn metered() -> Option<bool> {
    STARTED.get_or_init(start);
    answer_of(STATE.load(Ordering::Relaxed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expensive_or_constrained_is_metered_and_an_unusable_path_is_no_answer() {
        assert_eq!(answer_of(state_of(true, false, false)), Some(false));
        assert_eq!(answer_of(state_of(true, true, false)), Some(true));
        assert_eq!(answer_of(state_of(true, false, true)), Some(true));
        assert_eq!(answer_of(state_of(false, true, true)), None);
        assert_eq!(answer_of(UNKNOWN), None);
    }
}
