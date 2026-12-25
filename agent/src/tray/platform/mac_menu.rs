//! Typography for the native menu; ordinary actions keep AppKit's styling.
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSColor, NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSMenu};
use objc2_foundation::{NSAttributedString, NSDictionary, NSString};
use tray_icon::menu::{ContextMenu, Menu};

use super::RowStyle;

/// Write the row labelled `label` in `style`, or in AppKit's own again. The
/// styled title is a copy of the label and hides the plain one, so a label
/// that changed is styled again (`apply_plan`).
pub(super) fn style(menu: &Menu, label: &str, style: Option<RowStyle>) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    // The borrowed NSMenu belongs to `menu`, which outlives this call.
    let Some(native) = (unsafe { menu.ns_menu().cast::<NSMenu>().as_ref() }) else {
        return;
    };
    let title = NSString::from_str(label);
    let Some(row) = native.itemWithTitle(&title) else {
        return;
    };
    let Some(RowStyle { size, rgb }) = style else {
        row.setAttributedTitle(None);
        return;
    };
    let font = NSFont::boldSystemFontOfSize(size.into());
    let color = NSColor::colorWithSRGBRed_green_blue_alpha(
        rgb[0] as f64 / 255.0,
        rgb[1] as f64 / 255.0,
        rgb[2] as f64 / 255.0,
        1.0,
    );
    let values: [&AnyObject; 2] = [&font, &color];
    // These attribute names accept NSFont and NSColor respectively.
    let styled = unsafe {
        let attributes = NSDictionary::from_slices(
            &[NSFontAttributeName, NSForegroundColorAttributeName],
            &values,
        );
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &title,
            Some(&attributes),
        )
    };
    row.setAttributedTitle(Some(&styled));
}
