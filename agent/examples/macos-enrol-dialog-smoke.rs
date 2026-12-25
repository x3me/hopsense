//! Runs the actual AppKit enrolment field and Edit menu in a disposable
//! process. No agent, state, enrolment or network is used. Clipboard items
//! are restored afterwards, unless somebody copied newer content meanwhile.
//! Run on a logged-in Mac: cargo run --example macos-enrol-dialog-smoke

#[cfg(target_os = "macos")]
#[allow(dead_code)] // The smoke exercises ask; production also uses say.
#[path = "../src/enrolentry.rs"]
mod enrolentry;
#[cfg(target_os = "macos")]
#[allow(dead_code)] // The smoke exercises the enrolment prompt; the agent also confirms and reports leaving.
#[path = "../src/tray/platform/mac_dialog.rs"]
mod mac_dialog;

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("This smoke requires a logged-in Mac.");
}

#[cfg(target_os = "macos")]
fn main() {
    native::run();
}

#[cfg(target_os = "macos")]
mod native {
    use std::cell::{Cell, RefCell};
    use std::ptr::NonNull;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{
        NSAlertFirstButtonReturn, NSApplication, NSApplicationActivationPolicy, NSEvent,
        NSEventModifierFlags, NSEventType, NSModalPanelRunLoopMode, NSPasteboard, NSPasteboardItem,
        NSPasteboardTypeString, NSPasteboardWriting, NSStandardKeyBindingResponding,
        NSTextInputClient, NSTextView,
    };
    use objc2_foundation::{NSArray, NSPoint, NSRunLoop, NSString, NSTimer};

    use super::enrolentry::Prompt;
    use super::mac_dialog::AppKitPrompt;

    struct Clipboard {
        board: Retained<NSPasteboard>,
        original: Vec<Retained<NSPasteboardItem>>,
        last_write: Cell<isize>,
    }

    impl Clipboard {
        fn save() -> Self {
            let board = NSPasteboard::generalPasteboard();
            let mut original = Vec::new();
            if let Some(items) = board.pasteboardItems() {
                for item in items {
                    let saved = NSPasteboardItem::new();
                    let mut kept = 0;
                    for kind in item.types() {
                        // A type macOS will not hand back (seen on the
                        // runner, 2026-12-10: "Apple Web Archive pasteboard
                        // type", not a valid UTI) cannot be restored; the
                        // rest of what was copied is.
                        let Some(data) = item.dataForType(&kind) else {
                            eprintln!("clipboard: a type that cannot be read is not restored");
                            continue;
                        };
                        assert!(saved.setData_forType(&data, &kind));
                        kept += 1;
                    }
                    if kept > 0 {
                        original.push(saved);
                    }
                }
            }
            Self {
                last_write: Cell::new(board.changeCount()),
                board,
                original,
            }
        }

        fn set(&self, text: &str) -> bool {
            if self.board.changeCount() != self.last_write.get() {
                return false;
            }
            self.board.clearContents();
            let result = self
                .board
                .setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
            self.last_write.set(self.board.changeCount());
            result
        }
    }

    impl Drop for Clipboard {
        fn drop(&mut self) {
            if self.board.changeCount() != self.last_write.get() {
                return;
            }
            self.board.clearContents();
            let items: Vec<&ProtocolObject<dyn NSPasteboardWriting>> = self
                .original
                .iter()
                .map(|i| ProtocolObject::from_ref(&**i))
                .collect();
            if !items.is_empty() {
                assert!(self.board.writeObjects(&NSArray::from_slice(&items)));
            }
        }
    }

    fn shortcut(app: &NSApplication, key: &str) -> bool {
        let Some(window) = app.modalWindow().or_else(|| app.keyWindow()) else {
            return false;
        };
        let text = NSString::from_str(key);
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            NSEventType::KeyDown, NSPoint::new(0.0, 0.0), NSEventModifierFlags::Command,
            0.0, window.windowNumber(), None, &text, &text, false, 0,
        ).unwrap();
        app.mainMenu()
            .is_some_and(|menu| menu.performKeyEquivalent(&event))
    }

    fn scenario(
        app: &NSApplication,
        editor: &NSTextView,
        clipboard: &Clipboard,
        link: bool,
    ) -> Result<(), &'static str> {
        let input = if link {
            "https://sink.example/e/H7K2-9QWD"
        } else {
            "h7k29qwd"
        };
        let expected = if link { input } else { "H7K2-9QWD" };
        if !clipboard.set(input) || !shortcut(app, "a") || !shortcut(app, "v") {
            return Err("Command-A/V was not handled by the enrolment dialog");
        }
        if editor.string().to_string() != expected {
            return Err("pasted link/code changed incorrectly");
        }
        if !link {
            if !shortcut(app, "a") {
                return Err("select all failed");
            }
            // Real editor input invokes the production text-change delegate.
            for c in ["h", "7", "k", "2"] {
                unsafe {
                    editor
                        .insertText_replacementRange(&NSString::from_str(c), editor.selectedRange())
                };
            }
            if editor.string().to_string() != "H7K2-" || editor.selectedRange().location != 5 {
                return Err("four typed characters did not uppercase and add the dash");
            }
            unsafe { editor.deleteBackward(None) };
            if editor.selectedRange().location != 4 {
                return Err("backspace is trapped behind the dash");
            }
            unsafe { editor.deleteBackward(None) };
            if editor.string().to_string() != "H7K" {
                return Err("backspace did not delete the fourth code character");
            }
            if !clipboard.set(input) || !shortcut(app, "a") || !shortcut(app, "v") {
                return Err("replacing the corrected code failed");
            }
        }
        Ok(())
    }

    pub fn run() {
        let mtm = MainThreadMarker::new().expect("main thread");
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();
        let clipboard = Rc::new(Clipboard::save());
        let original_menu = app.mainMenu();
        for link in [true, false] {
            let mut prompt = AppKitPrompt::new("HopSense enrolment smoke").unwrap();
            let result = Rc::new(RefCell::new(None));
            let result_in = result.clone();
            let app_in = app.clone();
            let clipboard_in = clipboard.clone();
            let start = Instant::now();
            let callback = RcBlock::new(move |timer: NonNull<NSTimer>| {
                let editor = app_in
                    .modalWindow()
                    .and_then(|w| w.firstResponder())
                    .and_then(|r| r.downcast::<NSTextView>().ok());
                let Some(editor) = editor else {
                    if start.elapsed() > Duration::from_secs(5) {
                        eprintln!(
                            "active={}, key={}, modal={}, responder={:?}",
                            app_in.isActive(),
                            app_in.keyWindow().is_some(),
                            app_in.modalWindow().is_some(),
                            app_in
                                .modalWindow()
                                .and_then(|w| w.firstResponder())
                                .map(|r| r.class().name())
                        );
                        *result_in.borrow_mut() =
                            Some(Err("enrolment field did not become first responder"));
                        app_in.stopModalWithCode(NSAlertFirstButtonReturn);
                        unsafe { timer.as_ref().invalidate() };
                    }
                    return;
                };
                *result_in.borrow_mut() = Some(scenario(&app_in, &editor, &clipboard_in, link));
                app_in.stopModalWithCode(NSAlertFirstButtonReturn);
                unsafe { timer.as_ref().invalidate() };
            });
            let timer =
                unsafe { NSTimer::timerWithTimeInterval_repeats_block(0.1, true, &callback) };
            unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSModalPanelRunLoopMode) };
            let value = prompt.ask(
                "Testing paste and code editing in the actual enrolment field.",
                "old text",
            );
            timer.invalidate();
            assert_eq!(result.borrow_mut().take(), Some(Ok(())));
            assert_eq!(
                value.as_deref(),
                Some(if link {
                    "https://sink.example/e/H7K2-9QWD"
                } else {
                    "H7K2-9QWD"
                })
            );
            drop(prompt);
            assert_eq!(app.mainMenu(), original_menu, "original menu not restored");
        }
        drop(clipboard);
        println!(
            "PASS: native Command-A/V, full link preservation, code capitalization/dash, backspace, and menu restoration"
        );
    }
}
