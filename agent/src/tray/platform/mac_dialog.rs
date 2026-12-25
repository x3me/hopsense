//! The macOS half of the enrolment dialog: an `NSAlert` with a text
//! field, and nothing else.
//!
//! Every decision — what to prefill, what the words are, what happens
//! after Enter, when to stop asking — is in `crate::enroldialog`, which
//! is plain Rust and unit-tested on any machine. This file only shows
//! text and hands a string back, which is the most that can be written
//! for AppKit on a machine that cannot run it.
//!
//! Code edits are formatted without changing pasted links. The temporary
//! Edit menu supplies the standard Command-V/A/C/X actions to this menu-bar
//! app; an editable field alone does not install those keyboard shortcuts.

// `MainThreadOnly` is what puts `alloc(mtm)` on the AppKit classes; it is
// a trait, so it has to be in scope even though nothing names it.
use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSApplication, NSControlTextEditingDelegate, NSMenu,
    NSTextField, NSTextFieldDelegate, NSView,
};
use objc2_foundation::{
    NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRange, NSRect, NSSize, NSString,
};
use tray_icon::menu::{Menu, PredefinedMenuItem, Submenu};

use crate::enrolentry::{Prompt, format_entry, formatted_cursor};

/// The width of the field, in points. Wide enough for the display form
/// with room to spare, so a pasted link does not look truncated while
/// the person reads it back.
const FIELD_WIDTH: f64 = 360.0;
const FIELD_HEIGHT: f64 = 24.0;

#[derive(Default)]
struct EditState {
    changing: Cell<bool>,
    previous: RefCell<String>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = EditState]
    struct EnrolmentFieldDelegate;

    unsafe impl NSObjectProtocol for EnrolmentFieldDelegate {}
    unsafe impl NSTextFieldDelegate for EnrolmentFieldDelegate {}
    unsafe impl NSControlTextEditingDelegate for EnrolmentFieldDelegate {
        #[unsafe(method(controlTextDidChange:))]
        fn text_changed(&self, notification: &NSNotification) {
            if self.ivars().changing.get() {
                return;
            }
            let Some(object) = notification.object() else {
                return;
            };
            let Some(field) = object.downcast_ref::<NSTextField>() else {
                return;
            };
            let entered = field.stringValue().to_string();
            let formatted = format_entry(&entered);
            let deleting = entered.len() < self.ivars().previous.borrow().len();
            *self.ivars().previous.borrow_mut() = formatted.clone();
            if entered == formatted {
                return;
            }
            let editor = field.currentEditor();
            let selection = editor.as_ref().map(|e| e.selectedRange());
            self.ivars().changing.set(true);
            field.setStringValue(&NSString::from_str(&formatted));
            if let (Some(editor), Some(selection)) = (editor, selection) {
                // URL normalization changes only the scheme's case, so
                // its UTF-16 offsets remain unchanged.
                let position = if formatted.contains("://") {
                    selection.location
                } else {
                    formatted_cursor(&entered, selection.location, deleting)
                };
                editor.setSelectedRange(NSRange::new(
                    position.min(formatted.encode_utf16().count()),
                    0,
                ));
            }
            self.ivars().changing.set(false);
        }
    }
);

impl EnrolmentFieldDelegate {
    fn new(mtm: MainThreadMarker, prefill: &str) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(EditState {
            previous: RefCell::new(prefill.into()),
            ..Default::default()
        });
        // SAFETY: NSObject initialization of our allocated subclass.
        unsafe { msg_send![super(this), init] }
    }
}

pub struct AppKitPrompt {
    title: String,
    mtm: MainThreadMarker,
    _edit_menu: Menu,
    previous_menu: Option<Retained<NSMenu>>,
}

impl AppKitPrompt {
    /// `None` off the main thread, where AppKit may not be touched. The
    /// tray's menu handler runs on it; anything else must not.
    pub fn new(title: &str) -> Option<AppKitPrompt> {
        let mtm = MainThreadMarker::new()?;
        let app = NSApplication::sharedApplication(mtm);
        let previous_menu = app.mainMenu();
        let menu = Menu::new();
        let application = Submenu::new(title, true);
        let edit = Submenu::new("Edit", true);
        edit.append_items(&[
            &PredefinedMenuItem::undo(None),
            &PredefinedMenuItem::redo(None),
            &PredefinedMenuItem::separator(),
            &PredefinedMenuItem::cut(None),
            &PredefinedMenuItem::copy(None),
            &PredefinedMenuItem::paste(None),
            &PredefinedMenuItem::select_all(None),
        ])
        .ok()?;
        menu.append_items(&[&application, &edit]).ok()?;
        menu.init_for_nsapp();
        Some(AppKitPrompt {
            title: title.to_string(),
            mtm,
            _edit_menu: menu,
            previous_menu,
        })
    }

    fn alert(&self, message: &str) -> Retained<NSAlert> {
        let alert = NSAlert::new(self.mtm);
        alert.setMessageText(&NSString::from_str(&self.title));
        alert.setInformativeText(&NSString::from_str(message));
        alert
    }
}

impl Drop for AppKitPrompt {
    fn drop(&mut self) {
        NSApplication::sharedApplication(self.mtm).setMainMenu(self.previous_menu.as_deref());
    }
}

/// A question with two buttons: `Some(true)` only for the first, which is
/// named for what it does. `None` off the main thread, where AppKit may not
/// be touched, which the caller treats as a no. The same calls as
/// `AppKitPrompt` above.
pub fn confirm(title: &str, message: &str, yes: &str, no: &str) -> Option<bool> {
    let mtm = MainThreadMarker::new()?;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    let _ = alert.addButtonWithTitle(&NSString::from_str(yes));
    let _ = alert.addButtonWithTitle(&NSString::from_str(no));
    // The person chose the item; bring the question in front of whatever
    // app they were in.
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    Some(alert.runModal() == NSAlertFirstButtonReturn)
}

/// A statement with an OK button. Nothing off the main thread.
pub fn inform(title: &str, message: &str) {
    let Some(mtm) = MainThreadMarker::new() else {
        log::warn!("{title}: {message}");
        return;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    let _ = alert.addButtonWithTitle(&NSString::from_str("OK"));
    #[allow(deprecated)]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let _ = alert.runModal();
}

impl Prompt for AppKitPrompt {
    fn ask(&mut self, message: &str, prefill: &str) -> Option<String> {
        self.ask_in_field(message, prefill, Field::Entry)
    }

    fn ask_server(&mut self, message: &str, prefill: &str) -> Option<String> {
        self.ask_in_field(message, prefill, Field::Server)
    }

    fn say(&mut self, message: &str) {
        let alert = self.alert(message);
        let _ = alert.addButtonWithTitle(&NSString::from_str("OK"));
        let _ = alert.runModal();
    }
}

/// What the field takes: a link or a code, formatted as a code is typed,
/// or a server's address, kept as typed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Entry,
    Server,
}

impl AppKitPrompt {
    fn ask_in_field(&mut self, message: &str, prefill: &str, kind: Field) -> Option<String> {
        let alert = self.alert(message);
        // The first button is the default one, so Return submits.
        let _ = alert.addButtonWithTitle(&NSString::from_str("Connect"));
        let _ = alert.addButtonWithTitle(&NSString::from_str("Cancel"));

        let field = NSTextField::initWithFrame(
            NSTextField::alloc(self.mtm),
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(FIELD_WIDTH, FIELD_HEIGHT),
            ),
        );
        field.setStringValue(&NSString::from_str(prefill));
        let placeholder = match kind {
            Field::Entry => "Enrolment link or code",
            Field::Server => "Server address",
        };
        field.setPlaceholderString(Some(&NSString::from_str(placeholder)));
        // Links retain the address; codes are formatted as they are edited.
        // A server's address is not a code, and the formatting would
        // capitalise it and cut it into groups.
        let delegate =
            (kind == Field::Entry).then(|| EnrolmentFieldDelegate::new(self.mtm, prefill));
        if let Some(delegate) = &delegate {
            // SAFETY: this delegate implements the declared protocol and
            // stays alive until after the modal alert has stopped editing
            // the field.
            unsafe { field.setDelegate(Some(ProtocolObject::from_ref(&**delegate))) };
        }
        let view: &NSView = &field;
        alert.setAccessoryView(Some(view));
        alert.layout();
        // Without this the field is not focused and the first thing typed
        // goes nowhere, which reads as a dialog that ignores the keyboard.
        alert.window().setInitialFirstResponder(Some(view));
        // A user explicitly selected the tray action. Activate this app so
        // its field and Edit menu receive keys rather than the previous app.
        #[allow(deprecated)]
        NSApplication::sharedApplication(self.mtm).activateIgnoringOtherApps(true);
        alert.window().makeKeyAndOrderFront(None);
        alert.window().makeFirstResponder(Some(view));

        let response = alert.runModal();
        unsafe { field.setDelegate(None) };
        drop(delegate);
        if response != NSAlertFirstButtonReturn {
            return None;
        }
        Some(field.stringValue().to_string())
    }
}
