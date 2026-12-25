//! Windows: `PowerRegisterSuspendResumeNotification`.
//!
//! The callback form (`DEVICE_NOTIFY_CALLBACK`) is used rather than
//! `WM_POWERBROADCAST` because it needs no window. The agent never creates
//! one it owns — the tray build's window belongs to the menu's event loop
//! and the headless build has none at all — and a probe that has no window
//! is also a probe with nothing for a message loop to get stuck behind.
//!
//! The window it gives is short. Windows delivers `PBT_APMSUSPEND` and then
//! suspends whether or not anything answered; the documented allowance is
//! about two seconds, which is why [`hopsense_core::away::GASP_BUDGET_S`] is
//! smaller than that rather than sized for the platform that is most
//! generous. The callback must return quickly for the same reason: it runs
//! on a system thread, and everything it spends is a person waiting for
//! their laptop to close.
//!
//! Shutdown does not arrive here. `PBT_APMSUSPEND` is suspend and hibernate
//! only; ending a session is a window message. A console build hears it
//! through the termination handler as the agent being stopped, and the tray
//! build hears nothing — see the table in `mod.rs`.

use std::ffi::c_void;

use hopsense_core::away::Departure;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Power::{
    DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS, PowerRegisterSuspendResumeNotification,
};
// `DEVICE_NOTIFY_CALLBACK`: `Recipient` is a pointer to the subscribe
// parameters rather than a window handle.
use windows::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_CALLBACK;

/// `PBT_APMSUSPEND` (WinUser.h): the system is about to suspend. There is
/// no separate hibernate message; both arrive as this.
const PBT_APMSUSPEND: u32 = 0x0004;

struct Context {
    on_departure: Box<dyn Fn(Departure) + Send + Sync>,
}

/// Holds the registration, the leaked context and the leaked subscribe
/// parameters. Dropping it would have to unregister before freeing either,
/// and the agent registers once for the life of the process, so it simply
/// keeps all three.
pub struct Registration {
    _handle: *mut c_void,
    _ctx: *mut Context,
    _params: *mut DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS,
}

// SAFETY: the handle is only ever unregistered by the system at process
// exit, and the context is read-only after registration.
unsafe impl Send for Registration {}
unsafe impl Sync for Registration {}

unsafe extern "system" fn on_power_event(
    context: *const c_void,
    event_type: u32,
    _setting: *const c_void,
) -> u32 {
    if event_type == PBT_APMSUSPEND && !context.is_null() {
        // SAFETY: `context` is the leaked `Context` this callback was
        // registered with, and it is leaked for the life of the process.
        let ctx: &Context = unsafe { &*(context as *const Context) };
        (ctx.on_departure)(Departure::Sleep);
    }
    // ERROR_SUCCESS. Windows ignores the value but the signature wants one.
    0
}

pub fn register<F>(on_departure: F) -> Option<Registration>
where
    F: Fn(Departure) + Send + Sync + 'static,
{
    let ctx = Box::into_raw(Box::new(Context {
        on_departure: Box::new(on_departure),
    }));
    // The parameters are leaked rather than left on the stack. Windows is
    // documented to take a *pointer* to them and is not documented to copy
    // what it finds there; a struct that outlives the call costs one small
    // allocation for the life of the process and removes the question.
    let params = Box::into_raw(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
        Callback: Some(on_power_event),
        Context: ctx as *mut c_void,
    }));
    let mut handle: *mut c_void = std::ptr::null_mut();
    // SAFETY: both `params` and `ctx` outlive the registration, because
    // both are leaked.
    let rc = unsafe {
        PowerRegisterSuspendResumeNotification(
            DEVICE_NOTIFY_CALLBACK,
            HANDLE(params as *mut c_void),
            &mut handle,
        )
    };
    if rc.is_err() {
        // SAFETY: registration failed, so nothing took ownership of either.
        unsafe {
            drop(Box::from_raw(ctx));
            drop(Box::from_raw(params));
        }
        return None;
    }
    Some(Registration {
        _handle: handle,
        _ctx: ctx,
        _params: params,
    })
}
