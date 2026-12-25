//! macOS's "opened again", taken by a handler of our own rather than
//! AppKit's (since 2026-10-16).
//!
//! A person opening an app that is already running sends it the reopen
//! Apple event (`aevt`/`rapp`). AppKit answers it by asking the delegate,
//! which is tao's, which calls the tray's closure under a lock it holds for
//! as long as that closure runs. The tray's dialogs are modal inside that
//! closure, so a delegate call during one would wait on the lock for ever:
//! a frozen tray. macOS 27 makes no such call while a modal runs (the Mac
//! Studio, 2026-10-16), and no older version could be tried. This handler
//! does not depend on either, because it never enters tao. With a dialog of
//! ours up it brings the dialog to the front, which is what the person
//! asked for; otherwise it notes the request and wakes the loop, which
//! shows the window on that pass.

use std::sync::atomic::{AtomicBool, Ordering};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSAppleEventManager, NSObject, NSObjectProtocol};
use tao::event_loop::EventLoopProxy;

/// `kCoreEventClass` and `kAEReopenApplication`, four-character codes.
const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const REOPEN_APPLICATION: u32 = u32::from_be_bytes(*b"rapp");

/// Opened again since the loop last asked.
static REOPENED: AtomicBool = AtomicBool::new(false);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "HopSenseReopenHandler"]
    #[ivars = EventLoopProxy<()>]
    struct ReopenHandler;

    unsafe impl NSObjectProtocol for ReopenHandler {}

    impl ReopenHandler {
        #[unsafe(method(handleReopen:withReplyEvent:))]
        fn handle_reopen(&self, _event: &AnyObject, _reply: &AnyObject) {
            let app = NSApplication::sharedApplication(MainThreadMarker::from(self));
            if let Some(dialog) = app.modalWindow() {
                #[allow(deprecated)]
                app.activateIgnoringOtherApps(true);
                dialog.makeKeyAndOrderFront(None);
                log::info!("opened again with a dialog up; brought it to the front");
                return;
            }
            REOPENED.store(true, Ordering::Relaxed);
            // Outside a modal this runs between the loop's passes, never
            // inside one, so waking the loop re-enters nothing.
            let _ = self.ivars().send_event(());
        }
    }
);

/// Take the reopen event from AppKit for the life of the process: on the
/// loop's `Init`, after AppKit installed its own handlers and before
/// anything of ours can put a dialog up. `false` off the main thread, where
/// nothing is installed and tao's `Event::Reopen` stays the way in.
pub fn install(proxy: EventLoopProxy<()>) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let this = ReopenHandler::alloc(mtm).set_ivars(proxy);
    // SAFETY: NSObject's initializer, on our own allocated subclass.
    let handler: Retained<ReopenHandler> = unsafe { msg_send![super(this), init] };
    let manager = NSAppleEventManager::sharedAppleEventManager();
    // SAFETY: the selector is the handler's own method, which takes the
    // (event, reply) pair the manager calls it with; both codes are
    // `AEEventClass` and `AEEventID` values, a `UInt32` each.
    unsafe {
        let _: () = msg_send![
            &*manager,
            setEventHandler: &*handler,
            andSelector: sel!(handleReopen:withReplyEvent:),
            forEventClass: CORE_EVENT_CLASS,
            andEventID: REOPEN_APPLICATION
        ];
    }
    // The manager does not keep its handlers alive; this one lives as long
    // as the process.
    std::mem::forget(handler);
    true
}

/// Whether the app was opened again since the last call.
pub fn take() -> bool {
    REOPENED.swap(false, Ordering::Relaxed)
}
