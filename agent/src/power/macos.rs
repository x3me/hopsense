//! macOS: `IORegisterForSystemPower`.
//!
//! The system asks twice before it sleeps — "may I?"
//! (`kIOMessageCanSystemSleep`) and then "I am about to"
//! (`kIOMessageSystemWillSleep`) — and waits for an acknowledgement to each.
//! We never say no to the first: a person closing their laptop is not asking
//! our permission, and an application that vetoes sleep is a bug report. The
//! gasp happens on the second, which is the one that means it, and on the
//! power-off and restart messages, which mean the machine is not coming
//! back this time.
//!
//! The acknowledgement is the whole discipline here. `IOAllowPowerChange`
//! must be called for every message that carries a notification id, and
//! until it is, the system waits — up to about thirty seconds — with the
//! screen already dark and the person wondering what is wrong. So it is
//! called on every path out of the callback, including the ones where the
//! gasp failed.
//!
//! The notification port needs a run loop, and the agent's main thread
//! belongs to the menu-bar item's event loop, so this runs its own on a
//! dedicated thread. Registration is reported back from that thread before
//! the run loop starts, so `register` returns `None` when it failed rather
//! than a thread that will never hear anything.

use std::ffi::c_void;
use std::sync::mpsc;

use hopsense_core::away::Departure;

type IoConnect = u32;
type IoObject = u32;
type IoService = u32;
type IoReturn = i32;

/// `IOServiceInterestCallback`.
type InterestCallback =
    extern "C" fn(refcon: *mut c_void, service: IoService, msg_type: u32, msg_arg: *mut c_void);

// IOKit/IOMessage.h. `iokit_common_msg(x)` is `0xE0000000 | x`.
const K_IO_MESSAGE_CAN_SYSTEM_SLEEP: u32 = 0xE000_0270;
const K_IO_MESSAGE_SYSTEM_WILL_SLEEP: u32 = 0xE000_0280;
const K_IO_MESSAGE_SYSTEM_WILL_POWER_OFF: u32 = 0xE000_0250;
const K_IO_MESSAGE_SYSTEM_WILL_RESTART: u32 = 0xE000_0310;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IORegisterForSystemPower(
        refcon: *mut c_void,
        port: *mut *mut c_void,
        callback: InterestCallback,
        notifier: *mut IoObject,
    ) -> IoConnect;
    fn IODeregisterForSystemPower(notifier: *mut IoObject) -> IoReturn;
    fn IONotificationPortGetRunLoopSource(port: *mut c_void) -> *mut c_void;
    fn IONotificationPortDestroy(port: *mut c_void);
    fn IOAllowPowerChange(kernel_port: IoConnect, notification_id: isize) -> IoReturn;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: *const c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRun();
}

/// What the callback is handed: the port to acknowledge on, and what to do
/// about a departure. Leaked for the life of the process, because the run
/// loop below never returns.
struct Context {
    root_port: IoConnect,
    on_departure: Box<dyn Fn(Departure) + Send + Sync>,
}

/// Kept by the caller so the registration reads as owned. The thread and
/// its run loop outlive it either way: there is no clean way to stop a
/// `CFRunLoopRun` from outside, and an agent that has stopped listening for
/// sleep has also stopped running.
pub struct Registration {
    _thread: std::thread::JoinHandle<()>,
}

extern "C" fn on_power_message(
    refcon: *mut c_void,
    _service: IoService,
    msg_type: u32,
    msg_arg: *mut c_void,
) {
    // SAFETY: `refcon` is the leaked `Context` this callback was registered
    // with, and it is leaked for the life of the process.
    let ctx: &Context = unsafe { &*(refcon as *const Context) };
    let id = msg_arg as isize;
    match msg_type {
        K_IO_MESSAGE_CAN_SYSTEM_SLEEP => {
            // "May I?" — always yes, and at once. Idle sleep waits on this.
        }
        K_IO_MESSAGE_SYSTEM_WILL_SLEEP => (ctx.on_departure)(Departure::Sleep),
        K_IO_MESSAGE_SYSTEM_WILL_POWER_OFF | K_IO_MESSAGE_SYSTEM_WILL_RESTART => {
            (ctx.on_departure)(Departure::Shutdown)
        }
        // Everything else (the machine has powered on, a capability
        // change) needs no answer and tells us nothing we do not already
        // see in the clock.
        _ => return,
    }
    // SAFETY: acknowledging the message we were just handed. Called on
    // every path that carries a notification id, including the ones where
    // the gasp failed: the system is waiting for this and a person is
    // watching a dark screen.
    unsafe { IOAllowPowerChange(ctx.root_port, id) };
}

pub fn register<F>(on_departure: F) -> Option<Registration>
where
    F: Fn(Departure) + Send + Sync + 'static,
{
    let (tx, rx) = mpsc::channel::<bool>();
    let thread = std::thread::Builder::new()
        .name("power-macos".into())
        .spawn(move || {
            let ctx = Box::into_raw(Box::new(Context {
                root_port: 0,
                on_departure: Box::new(on_departure),
            }));
            let mut port: *mut c_void = std::ptr::null_mut();
            let mut notifier: IoObject = 0;
            // SAFETY: the out-parameters are ours and live for the call;
            // `ctx` outlives the registration because it is leaked.
            let root_port = unsafe {
                IORegisterForSystemPower(
                    ctx as *mut c_void,
                    &mut port,
                    on_power_message,
                    &mut notifier,
                )
            };
            if root_port == 0 || port.is_null() {
                // SAFETY: nothing took ownership of `ctx`.
                unsafe { drop(Box::from_raw(ctx)) };
                let _ = tx.send(false);
                return;
            }
            // SAFETY: `ctx` is not yet shared with the run loop.
            unsafe { (*ctx).root_port = root_port };
            // SAFETY: the port is live and this thread owns the run loop.
            unsafe {
                let source = IONotificationPortGetRunLoopSource(port);
                if source.is_null() {
                    IODeregisterForSystemPower(&mut notifier);
                    IONotificationPortDestroy(port);
                    drop(Box::from_raw(ctx));
                    let _ = tx.send(false);
                    return;
                }
                CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopDefaultMode);
            }
            let _ = tx.send(true);
            // SAFETY: runs until the process ends. `ctx`, `port` and
            // `notifier` are deliberately never freed: the run loop below
            // holds references to all three and there is nothing after it.
            unsafe { CFRunLoopRun() };
        })
        .ok()?;
    match rx.recv() {
        Ok(true) => Some(Registration { _thread: thread }),
        _ => None,
    }
}
