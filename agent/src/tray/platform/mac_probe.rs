//! What macOS says about the status item, rather than what our code
//! believes about it.
//!
//! Two rounds went on plausible explanations, so this reads the item
//! itself through AppKit: whether the system considers it visible, what
//! length it was given, whether its button carries our image and title,
//! and whether the button has a window with a frame. `tray-icon` exposes
//! the `NSStatusItem` for exactly this, and every call here is a safe
//! generated accessor. Nothing is drawn or changed by reading.
//!
//! The one thing it does change is deliberate and named in the log: a
//! status item that macOS reports as **not visible** is asked once to
//! become visible. That is the documented API for the state a person
//! reaches by holding Command and dragging an item off the menu bar,
//! which macOS then remembers for the application.

use objc2::MainThreadMarker;
use objc2::runtime::AnyObject;
use objc2_app_kit::{NSBitmapImageFileType, NSStatusBar};
use objc2_foundation::{NSDictionary, NSString, NSUserDefaults};
use tray_icon::TrayIcon;

use crate::tray::icon::Appearance;

/// The height, in points, that `tray-icon` gives the status item's image.
///
/// It is a constant inside that crate rather than anything we choose, and
/// it decides the only size worth drawing at: the image is scaled to this
/// height whatever we hand it, so drawing 44 px and letting AppKit squash
/// it to 18 points is a resample for nothing. Eighteen points in a
/// twenty-two point bar is also what Apple's own menu-bar icons use.
const IMAGE_POINTS: f64 = 18.0;

/// What the menu bar will actually rasterise, asked of the item rather
/// than assumed: how many device pixels the image becomes, and which
/// appearance the button draws in.
///
/// `None` when there is no item or we are off the main thread, which the
/// caller answers with its own fallback rather than a guess that would be
/// wrong on half the Macs.
pub fn look(tray: &TrayIcon) -> Option<(u32, Appearance)> {
    let item = tray.ns_status_item()?;
    let mtm = MainThreadMarker::new()?;
    let button = item.button(mtm)?;
    // The window the button lives in is on the screen that carries the
    // menu bar, so its backing scale is the one that matters — not the
    // main screen's, which on a two-display Mac need not be the same.
    let scale = button
        .window()
        .map(|w| w.backingScaleFactor())
        .unwrap_or(2.0);
    let px = (IMAGE_POINTS * scale).round().clamp(8.0, 256.0) as u32;
    Some((px, system_appearance()))
}

/// Whether the menu bar is dark, from the one place that is right on the
/// first frame.
///
/// The obvious answer — the status item button's own `effectiveAppearance`
/// — is wrong for the first few seconds, and the first run on a real Mac
/// (2026-09-09, a Dark Mac) proved it: for three ticks the button reported
/// Aqua, because the status item's window has not joined the menu bar yet,
/// and AppKit drew the item's own title in near-black on the dark bar
/// until it settled. Copying that into the mark means a launch that shows
/// a dark-green arc on a dark bar and then corrects itself, which is
/// exactly the "read the platform before it settled" class of bug this
/// file exists to stop.
///
/// `AppleInterfaceStyle` in the global domain is what the menu bar itself
/// follows: the string `Dark`, or absent for light.
pub(super) fn system_appearance() -> Appearance {
    let defaults = NSUserDefaults::standardUserDefaults();
    match defaults.stringForKey(&NSString::from_str("AppleInterfaceStyle")) {
        Some(style) if style.to_string().eq_ignore_ascii_case("dark") => Appearance::Dark,
        // Anything else in that key is not "Dark", and absent is light:
        // macOS removes the key rather than writing "Light".
        _ => Appearance::Light,
    }
}

/// One line for the log: everything AppKit will tell us about the item.
pub fn report(tray: &TrayIcon) -> String {
    let Some(item) = tray.ns_status_item() else {
        return "no NSStatusItem behind it".to_string();
    };
    let Some(mtm) = MainThreadMarker::new() else {
        return "not on the main thread; nothing safe to read".to_string();
    };
    let length = item.length();
    let mut out = format!(
        "visible {}, length {}, bar {:.0}pt",
        item.isVisible(),
        if length < 0.0 {
            "variable".to_string()
        } else {
            format!("{length:.0}pt")
        },
        NSStatusBar::systemStatusBar().thickness(),
    );
    match item.button(mtm) {
        Some(button) => {
            let f = button.frame();
            let image = match button.image() {
                Some(i) => {
                    let s = i.size();
                    format!("{:.0}x{:.0}", s.width, s.height)
                }
                None => "none".to_string(),
            };
            let window = match button.window() {
                Some(w) => {
                    let wf = w.frame();
                    format!(
                        "{:.0}x{:.0} at ({:.0}, {:.0})",
                        wf.size.width, wf.size.height, wf.origin.x, wf.origin.y
                    )
                }
                None => "none".to_string(),
            };
            out.push_str(&format!(
                ", button {:.0}x{:.0}, image {image}, title {:?}, window {window}",
                f.size.width,
                f.size.height,
                button.title().to_string(),
            ));
        }
        None => out.push_str(", no button"),
    }
    out
}

/// Ask macOS to show an item it is hiding. `true` when it was hidden and
/// we asked; `false` when there was nothing to do.
pub fn show_if_hidden(tray: &TrayIcon) -> bool {
    let Some(item) = tray.ns_status_item() else {
        return false;
    };
    if item.isVisible() {
        return false;
    }
    item.setVisible(true);
    true
}

/// Write the pixels the menu bar is actually compositing for our item.
///
/// Deliberately **not** a screen capture. `screencapture` needs a Screen
/// Recording grant that a remote shell does not have and cannot be given
/// without somebody at the keyboard, and a picture of the screen would in
/// any case be one step further from the question: this asks the status
/// item's own button to draw itself into a bitmap, so what comes out is
/// the icon after AppKit has scaled our PNG to eighteen points at the
/// bar's backing scale, in the appearance the bar gave the button. That
/// is exactly the rasterisation a person sees, with the bar's own
/// translucent ground left out because the button does not own it.
///
/// Only ever called when `HOPSENSE_TRAY_SHOT` names a directory, so a
/// shipped agent never touches the disk for this.
pub fn snapshot(tray: &TrayIcon, path: &std::path::Path) -> Result<(), String> {
    let item = tray.ns_status_item().ok_or("no NSStatusItem")?;
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let button = item.button(mtm).ok_or("no button")?;
    let bounds = button.bounds();
    if bounds.size.width < 1.0 || bounds.size.height < 1.0 {
        return Err(format!(
            "the button has no size yet ({:.0}x{:.0})",
            bounds.size.width, bounds.size.height
        ));
    }
    let rep = button
        .bitmapImageRepForCachingDisplayInRect(bounds)
        .ok_or("AppKit would not give a bitmap for the button")?;
    button.cacheDisplayInRect_toBitmapImageRep(bounds, &rep);
    let empty: objc2::rc::Retained<
        NSDictionary<objc2_app_kit::NSBitmapImageRepPropertyKey, AnyObject>,
    > = NSDictionary::new();
    // SAFETY: PNG takes no properties, and an empty dictionary is the
    // documented way to say so.
    let data =
        unsafe { rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &empty) }
            .ok_or("no PNG came back")?;
    std::fs::write(path, data.to_vec()).map_err(|e| e.to_string())
}
