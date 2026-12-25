//! Where the window goes.
//!
//! A popover that lands half off the screen, or on the wrong display, or
//! under the menu bar it is supposed to hang from, is the kind of defect
//! nobody writes a bug report for — they just stop opening it. So the
//! arithmetic is here, pure, with the awkward monitors as test cases, and
//! the platform code below only supplies the rectangles.
//!
//! The tray writes its own item rectangle to `tray-anchor.json` in the
//! state directory every time it moves, because the panel is a separate
//! process from the agent in 1a and has no other way to know where the
//! icon is. With no anchor file the window falls back to the corner the
//! platform keeps its tray in, which is the honest degraded case rather
//! than the middle of the screen.
//!
//! ## What this does not reach on Wayland
//!
//! The arithmetic below has never positioned a window on a Wayland
//! compositor and cannot: a Wayland client is not allowed to place its own
//! toplevel, so `set_position` is accepted and discarded. Watched happening
//! (2026-09-09, Hyprland 0.56.2, `[R]`): the panel asked for the top-right
//! tray corner of a 1920×1200 screen and the compositor mapped it at
//! (582, 233), its own idea of the middle.
//!
//! That is not a defect to fix here. A popover that hangs from a tray icon
//! is, on Wayland, either a `wlr-layer-shell` surface or an `xdg_popup`
//! parented to the surface that owns the icon — the first is not something
//! Tauri exposes, and the second is impossible for a separate process,
//! which is what the panel is in 1a. On Windows, macOS and X11
//! `set_position` works and these tests are the specification for it; on a
//! Wayland compositor the compositor's placement stands. The one change
//! worth making was to say so out loud rather than silently computing a
//! position nothing uses: `main.rs` logs it.
//!
//! Hyprland is the exception (2026-10-08, `hyprland.rs`): its own control
//! socket moves a window, so there the panel hangs from the bar the tray
//! icon was clicked on, and the way to it no longer crosses other windows
//! that take focus as the pointer passes.

use serde::{Deserialize, Serialize};

/// A rectangle in **physical device pixels**, origin at the top left of
/// the desktop and y growing downwards.
///
/// Physical rather than logical throughout, on purpose: it is the space
/// the tray reports its item in, the space a monitor reports its own
/// bounds in, and the space a window is positioned in. A conversion in
/// the middle would be one more place for a scale factor to be applied
/// once too often, and on a mixed-DPI desktop that lands the window on
/// the wrong monitor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub fn centre_x(&self) -> f64 {
        self.x + self.w / 2.0
    }
    pub fn bottom(&self) -> f64 {
        self.y + self.h
    }
    pub fn right(&self) -> f64 {
        self.x + self.w
    }
    pub fn contains_x(&self, x: f64) -> bool {
        x >= self.x && x <= self.right()
    }
}

/// What the tray publishes for the panel to hang from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Anchor {
    /// The tray item's rectangle, in the same space as [`Rect`].
    pub item: Rect,
    /// When it was written, so a rectangle from a session that has ended
    /// is not trusted to still be where it was.
    pub t: f64,
}

/// How far the window sits below the bar, and how close it may come to a
/// screen edge.
pub const GAP: f64 = 6.0;
pub const EDGE_MARGIN: f64 = 8.0;

/// The corner a platform keeps its tray in, used when there is no anchor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    /// macOS: the menu bar, top right.
    TopRight,
    /// Windows: the notification area, bottom right.
    BottomRight,
}

/// Work out where to put a `size`-sized window given the tray item's
/// rectangle and the work areas of every display.
///
/// The rules, in the order they are applied:
///
/// 1. The window belongs to the display the tray item is on. On a Mac
///    with a laptop screen and an external one, the menu bar — and so the
///    item — is on whichever display the user made primary, and the
///    popover has to follow it rather than the primary display's origin.
/// 2. It is centred under the item, so the eye goes from the icon to the
///    window.
/// 3. It never leaves that display's work area: it slides along until it
///    fits, and if the display is narrower than the window it starts at
///    the left margin rather than centring off-screen.
/// 4. If there is no room below the item it goes above it, which is the
///    Windows notification-area case and also a Mac with the bar at the
///    bottom of a rotated display.
pub fn place(item: Rect, size: (f64, f64), screens: &[Rect]) -> (f64, f64) {
    let screen = screen_for(item, screens);
    let (w, h) = size;
    let mut x = item.centre_x() - w / 2.0;
    let max_x = screen.right() - w - EDGE_MARGIN;
    let min_x = screen.x + EDGE_MARGIN;
    x = if min_x > max_x {
        // A display narrower than the window: the left margin wins, so at
        // least the beginning of the window is on screen.
        min_x
    } else {
        x.clamp(min_x, max_x)
    };

    let below = (item.bottom() + GAP).max(screen.y + EDGE_MARGIN);
    let above = (item.y - GAP).min(screen.bottom() - EDGE_MARGIN) - h;
    let fits_below = below + h <= screen.bottom() - EDGE_MARGIN;
    let y = if fits_below {
        below
    } else if above >= screen.y + EDGE_MARGIN {
        above
    } else {
        // Neither: pin to the work area's top and let the window scroll.
        screen.y + EDGE_MARGIN
    };
    (x.round(), y.round())
}

/// Fit content to the space on the icon's display, above or below the
/// icon. All inputs and the result are physical pixels, including at 2×.
pub fn fit_height(item: Rect, requested: f64, screens: &[Rect]) -> f64 {
    let screen = screen_for(item, screens);
    let below = screen.bottom() - EDGE_MARGIN - (item.bottom() + GAP).max(screen.y + EDGE_MARGIN);
    let above = (item.y - GAP).min(screen.bottom() - EDGE_MARGIN) - (screen.y + EDGE_MARGIN);
    // Up to a whole pixel, never down: at a fractional scale (125 % and
    // 150 % are common on Windows laptops) a height floored in device pixels
    // is a fraction short of the content, and the webview scrolls a panel
    // that fits (2026-09-14). Only the screen's own limit rounds down.
    requested.ceil().min(below.max(above).max(1.0).floor())
}

/// Select a monitor from its full bounds, including the taskbar or menu
/// bar. Selecting against work areas alone is ambiguous on vertically
/// stacked displays because the tray usually lies outside the work area.
pub fn monitor_index(item: Rect, bounds: &[Rect]) -> Option<usize> {
    let cx = item.centre_x();
    let cy = item.y + item.h / 2.0;
    bounds
        .iter()
        .position(|s| s.contains_x(cx) && cy >= s.y && cy <= s.bottom())
        .or_else(|| bounds.iter().position(|s| s.contains_x(cx)))
        .or_else(|| (!bounds.is_empty()).then_some(0))
}

fn screen_for(item: Rect, screens: &[Rect]) -> Rect {
    // Nothing to place against: a 1280×800 work area is the smallest
    // display this ships on, so it is the safe assumption.
    monitor_index(item, screens).map_or(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 1280.0,
            h: 800.0,
        },
        |index| screens[index],
    )
}

/// The rectangle to hang from when the tray never published one: a
/// notional item in the platform's tray corner of the first display.
pub fn fallback_item(screens: &[Rect], corner: Corner) -> Rect {
    let s = screens.first().copied().unwrap_or(Rect {
        x: 0.0,
        y: 0.0,
        w: 1280.0,
        h: 800.0,
    });
    match corner {
        Corner::TopRight => Rect {
            x: s.right() - 120.0,
            y: s.y,
            w: 24.0,
            h: 0.0,
        },
        Corner::BottomRight => Rect {
            x: s.right() - 120.0,
            y: s.bottom(),
            w: 24.0,
            h: 0.0,
        },
    }
}

/// Whether the item is on a display at all.
///
/// macOS parks a menu-bar item it has no room for far off screen (seen at
/// x −6270 on a 5120-pixel display, 2026-09-15) and brings it back when the
/// bar has room again. A rectangle on no display is not a place to hang
/// from: [`monitor_index`] would fall back to the first display and
/// [`place`] would clamp the window against its left edge, which is the
/// top-left corner. The tray corner is the honest fallback instead.
pub fn on_a_display(item: Rect, bounds: &[Rect]) -> bool {
    let cx = item.centre_x();
    let cy = item.y + item.h / 2.0;
    bounds
        .iter()
        .any(|s| s.contains_x(cx) && cy >= s.y && cy <= s.bottom())
}

/// Whether an anchor is recent enough to believe.
///
/// The tray rewrites it whenever the item moves and at least once a
/// minute; anything older than this was written by a run that has since
/// ended, and the icon may not be there any more.
pub const ANCHOR_FRESH_S: f64 = 300.0;

pub fn fresh(anchor: &Anchor, now: f64) -> bool {
    anchor.t > 0.0 && now - anchor.t <= ANCHOR_FRESH_S && anchor.item.w > 0.0
}

/// Whether the position we work out is a request the display server may
/// simply drop. True on a Wayland session, false on Windows, macOS and
/// X11, where `set_position` is honoured. See this module's header.
pub fn positioning_is_advisory() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// How far a reported position may sit from the one we asked for and
/// still be ours: a scale conversion on the way back can round a pixel.
pub const MOVE_TOLERANCE_PX: f64 = 2.0;

/// Who decided where the window is: the tray anchor, or the person.
///
/// The panel can be dragged by its header (decided
/// 2026-09-14). Once somebody has put it somewhere, the next resize must not
/// snap it back under the tray icon, which is what re-running [`place`]
/// on every `fit_height` would do. So the window remembers that it was
/// moved, and from then on sizes with [`keep`] instead.
///
/// "Moved" needs two facts, because a window reports a move for every
/// `set_position` of our own as well: the person pressed on the header
/// (the page's drag command), and the window then turned up somewhere
/// other than where we last asked for it. A press that goes nowhere, and
/// our own placement after it, change nothing. Where the person left it is
/// kept across launches too ([`Saved`], [`restore`]); a window opened at a
/// remembered spot counts as moved from the start.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Placement {
    asked: Option<(f64, f64)>,
    dragging: bool,
    moved: bool,
}

impl Placement {
    /// We are about to ask for this position.
    pub fn asked(&mut self, at: (f64, f64)) {
        self.asked = Some(at);
    }

    /// The person pressed on the header to drag the window.
    pub fn drag_started(&mut self) {
        self.dragging = true;
    }

    /// The window reports that it is at `at`. `true` when that is the
    /// person moving it rather than our own request arriving.
    pub fn reported(&mut self, at: (f64, f64)) -> bool {
        if !self.dragging {
            return false;
        }
        if let Some((x, y)) = self.asked
            && (at.0 - x).abs() <= MOVE_TOLERANCE_PX
            && (at.1 - y).abs() <= MOVE_TOLERANCE_PX
        {
            return false;
        }
        self.moved = true;
        true
    }

    /// The window opened where the person left it last time.
    pub fn restored(&mut self) {
        self.moved = true;
    }

    /// Whether the person has put the window somewhere of their own.
    pub fn moved(&self) -> bool {
        self.moved
    }
}

/// Where the person last left the window, remembered across launches
/// (decided 2026-09-15: it opens under the tray icon unless it was
/// moved, and then where it was left `[D]`). The window's top-left
/// in physical pixels, the space [`Rect`] is in. The panel's own file,
/// `panel-position.json` in the state directory; the agent never reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub x: f64,
    pub y: f64,
}

/// How close, in logical pixels, a window dragged back to the icon has to
/// come for the remembered spot to be forgotten. Putting it back under the
/// icon is how a person says "go back to opening there".
pub const SNAP_BACK: f64 = 24.0;

/// Where to open the window, given where it was left: `Some(top-left)` to
/// open there, `None` to hang under the icon as usual.
///
/// The rules, in order:
///
/// 1. The remembered top-left must still be on a display's work area. A
///    spot on a monitor that has since been unplugged, or one the menu bar
///    or dock now covers, is not a place anybody can see.
/// 2. A spot within [`SNAP_BACK`] of where the icon would put the window is
///    the icon's spot: the person dragged it back, and the icon wins, so
///    the next move of the icon is followed again.
///
/// `under_icon` is [`place`]'s answer for this launch and `scale` the
/// window's scale factor, so the snap distance means the same on every
/// display. A remembered spot that passes still goes through [`keep`],
/// which keeps the whole window on that display.
pub fn restore(
    saved: Saved,
    screens: &[Rect],
    under_icon: (f64, f64),
    scale: f64,
) -> Option<(f64, f64)> {
    let on_screen = screens
        .iter()
        .any(|s| saved.x >= s.x && saved.x < s.right() && saved.y >= s.y && saved.y < s.bottom());
    if !on_screen {
        return None;
    }
    let snap = SNAP_BACK * scale.max(1.0);
    if (saved.x - under_icon.0).abs() <= snap && (saved.y - under_icon.1).abs() <= snap {
        return None;
    }
    Some((saved.x, saved.y))
}

/// Size a window the person has moved: the height the page asks for, the
/// top-left where they left it, and the whole of it inside one display's
/// work area.
///
/// `current` is the window's rectangle now; `width` and `requested` the
/// size it is about to be. Returns `(x, y, height)`, physical pixels.
///
/// The rules, in order:
///
/// 1. The display is the one the window is mostly on now, not the tray
///    icon's: a person who dragged it to the other monitor meant it.
/// 2. The height is what was asked, rounded up to hold the content (the
///    125 % rule of [`fit_height`]), and never taller than that display's
///    work area.
/// 3. The top-left stays. Only if the new size would put an edge outside
///    the work area does the window slide back just far enough, and if it
///    was dragged partly off screen it comes back whole. No margin is
///    added: an edge the person put against the screen's edge stays there.
pub fn keep(current: Rect, width: f64, requested: f64, screens: &[Rect]) -> (f64, f64, f64) {
    let screen = screen_under(current, screens);
    let height = requested.ceil().min(screen.h.floor()).max(1.0);
    let x = if width >= screen.w {
        screen.x
    } else {
        current.x.clamp(screen.x, screen.right() - width)
    };
    let y = current
        .y
        .clamp(screen.y, (screen.bottom() - height).max(screen.y));
    (x.round(), y.round(), height)
}

/// The work area a window is on: the one it overlaps most, else the one
/// whose middle is nearest, else the smallest display this ships on.
fn screen_under(window: Rect, screens: &[Rect]) -> Rect {
    let overlap = |s: &Rect| {
        let w = (window.right().min(s.right()) - window.x.max(s.x)).max(0.0);
        let h = (window.bottom().min(s.bottom()) - window.y.max(s.y)).max(0.0);
        w * h
    };
    let centre = |r: &Rect| (r.centre_x(), r.y + r.h / 2.0);
    let (wx, wy) = centre(&window);
    let distance = |s: &Rect| {
        let (sx, sy) = centre(s);
        (sx - wx).powi(2) + (sy - wy).powi(2)
    };
    screens
        .iter()
        .copied()
        .filter(|s| overlap(s) > 0.0)
        .max_by(|a, b| overlap(a).total_cmp(&overlap(b)))
        .or_else(|| {
            screens
                .iter()
                .copied()
                .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        })
        .unwrap_or(Rect {
            x: 0.0,
            y: 0.0,
            w: 1280.0,
            h: 800.0,
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `WINDOW_W` × `WINDOW_H` of `main.rs`: the size the window opens at.
    const SIZE: (f64, f64) = (520.0, 520.0);

    fn mac_bar_item(x: f64) -> Rect {
        Rect {
            x,
            y: 0.0,
            w: 24.0,
            h: 24.0,
        }
    }

    fn screen(x: f64, y: f64, w: f64, h: f64) -> Rect {
        Rect { x, y, w, h }
    }

    /// A MacBook Air's menu bar on 2026-09-15: the item parked at x −6270 while
    /// the frontmost app's menus left it no room. The window must not
    /// hang from that.
    #[test]
    fn an_item_macos_parked_off_screen_is_on_no_display() {
        let bounds = [screen(0.0, 0.0, 5120.0, 2880.0)];
        let parked = Rect {
            x: -6270.0,
            y: 0.0,
            w: 114.0,
            h: 60.0,
        };
        assert!(!on_a_display(parked, &bounds));
        let shown = Rect {
            x: 3760.0,
            y: 0.0,
            w: 114.0,
            h: 60.0,
        };
        assert!(on_a_display(shown, &bounds));
        // A display to the left of the main one has negative coordinates,
        // and an item on it is on a display.
        let left = [
            screen(-2560.0, 0.0, 2560.0, 1440.0),
            screen(0.0, 0.0, 5120.0, 2880.0),
        ];
        assert!(on_a_display(
            Rect {
                x: -1200.0,
                y: 0.0,
                w: 50.0,
                h: 30.0
            },
            &left
        ));
        assert!(!on_a_display(parked, &left));
    }

    #[test]
    fn a_remembered_spot_is_where_the_window_opens() {
        let screens = [screen(0.0, 50.0, 5120.0, 2730.0)];
        let saved = Saved { x: 400.0, y: 900.0 };
        assert_eq!(
            restore(saved, &screens, (3630.0, 72.0), 2.0),
            Some((400.0, 900.0))
        );
    }

    #[test]
    fn a_spot_on_a_display_that_has_gone_is_forgotten() {
        // Left on the external monitor to the right; the laptop is alone now.
        let screens = [screen(0.0, 50.0, 3024.0, 1914.0)];
        let saved = Saved {
            x: 4000.0,
            y: 300.0,
        };
        assert_eq!(restore(saved, &screens, (2500.0, 72.0), 2.0), None);
        // And one the menu bar now covers is not on the work area either.
        assert_eq!(
            restore(Saved { x: 400.0, y: 10.0 }, &screens, (2500.0, 72.0), 2.0),
            None
        );
    }

    #[test]
    fn a_window_dragged_back_under_the_icon_follows_the_icon_again() {
        let screens = [screen(0.0, 50.0, 5120.0, 2730.0)];
        let under = (3630.0, 72.0);
        // Within 24 logical pixels at 2x: the icon's spot.
        assert_eq!(
            restore(
                Saved {
                    x: 3660.0,
                    y: 100.0
                },
                &screens,
                under,
                2.0
            ),
            None
        );
        // Just beyond it: a spot of the person's own.
        assert_eq!(
            restore(
                Saved {
                    x: 3630.0 + 49.0,
                    y: 72.0
                },
                &screens,
                under,
                2.0
            ),
            Some((3679.0, 72.0))
        );
    }

    #[test]
    fn a_restored_window_keeps_its_spot_when_it_resizes() {
        let mut p = Placement::default();
        assert!(!p.moved());
        p.restored();
        assert!(p.moved(), "the next fit_height keeps it where it opened");
    }

    #[test]
    fn the_window_hangs_centred_under_the_icon() {
        let screens = [screen(0.0, 0.0, 1920.0, 1080.0)];
        let (x, y) = place(mac_bar_item(900.0), SIZE, &screens);
        assert_eq!(x, (900.0 + 12.0 - 260.0f64).round());
        assert_eq!(y, 24.0 + GAP);
    }

    /// The defect that makes a popover useless: half of it off the right
    /// edge, because the tray is by definition near one.
    #[test]
    fn a_window_never_hangs_off_the_right_edge() {
        let screens = [screen(0.0, 0.0, 1920.0, 1080.0)];
        let (x, _) = place(mac_bar_item(1890.0), SIZE, &screens);
        assert!(x + SIZE.0 <= 1920.0 - EDGE_MARGIN + 0.5, "x was {x}");
        assert!(x >= EDGE_MARGIN);
    }

    #[test]
    fn a_window_never_hangs_off_the_left_edge_either() {
        let screens = [screen(0.0, 0.0, 1920.0, 1080.0)];
        let (x, _) = place(mac_bar_item(0.0), SIZE, &screens);
        assert!(x >= EDGE_MARGIN);
    }

    /// A display narrower than the window is not a reason to put the
    /// window somewhere nobody can see it.
    #[test]
    fn a_display_narrower_than_the_window_still_shows_its_left_edge() {
        let screens = [screen(0.0, 0.0, 320.0, 480.0)];
        let (x, _) = place(mac_bar_item(300.0), SIZE, &screens);
        assert_eq!(x, EDGE_MARGIN);
    }

    /// The multi-monitor case, and the one a single-screen developer never
    /// sees: the item is on the second display, so the window is too.
    #[test]
    fn the_window_follows_the_display_the_icon_is_on() {
        let screens = [
            screen(0.0, 0.0, 1920.0, 1080.0),
            screen(1920.0, 0.0, 2560.0, 1440.0),
        ];
        let (x, _) = place(mac_bar_item(3000.0), SIZE, &screens);
        assert!(x >= 1920.0, "the window landed on the wrong display: {x}");
        assert!(x + SIZE.0 <= 4480.0 - EDGE_MARGIN + 0.5);
    }

    /// A display placed to the *left* of the primary one has negative
    /// coordinates, which is where a naive clamp to zero puts the window
    /// on the wrong screen.
    #[test]
    fn a_display_left_of_the_primary_keeps_its_negative_origin() {
        let screens = [
            screen(0.0, 0.0, 1920.0, 1080.0),
            screen(-1600.0, 0.0, 1600.0, 900.0),
        ];
        let (x, _) = place(mac_bar_item(-800.0), SIZE, &screens);
        assert!(x < 0.0, "expected the left-hand display, got {x}");
        assert!(x >= -1600.0 + EDGE_MARGIN);
    }

    /// Windows keeps its tray at the bottom, so the window opens upwards.
    #[test]
    fn a_tray_at_the_bottom_opens_the_window_upwards() {
        let screens = [screen(0.0, 0.0, 1920.0, 1040.0)];
        let item = Rect {
            x: 1800.0,
            y: 1040.0,
            w: 24.0,
            h: 0.0,
        };
        let (_, y) = place(item, SIZE, &screens);
        assert_eq!(y, 1040.0 - EDGE_MARGIN - SIZE.1);
        assert!(y >= 0.0);
    }

    #[test]
    fn growing_windows_use_the_work_area_and_keep_their_bottom_above_the_taskbar() {
        for scale in [1.0, 1.5, 2.0] {
            let screens = [screen(0.0, 0.0, 1920.0 * scale, 1040.0 * scale)];
            let item = Rect {
                x: 1800.0 * scale,
                y: 1040.0 * scale,
                w: 24.0 * scale,
                h: 40.0 * scale,
            };
            let height = fit_height(item, 850.0 * scale, &screens);
            assert_eq!(height, 850.0 * scale, "no arbitrary 700-point cap");
            let (_, y) = place(item, (520.0 * scale, height), &screens);
            assert!(y >= EDGE_MARGIN);
            assert!(y + height < item.y);
        }
        let screens = [screen(-1920.0, 0.0, 1920.0, 700.0)];
        let item = fallback_item(&screens, Corner::BottomRight);
        let height = fit_height(item, 1000.0, &screens);
        let (_, y) = place(item, (520.0, height), &screens);
        assert!(height < 700.0);
        assert!(y >= EDGE_MARGIN && y + height <= 700.0);
    }

    /// A Windows laptop at 125 %: 701 logical pixels of content is 876.25
    /// device pixels, and a window of 876 scrolled the whole panel for a
    /// quarter of a pixel.
    #[test]
    fn a_fractional_scale_rounds_the_window_up_to_hold_its_content() {
        let screens = [screen(0.0, 0.0, 1920.0 * 1.25, 1040.0 * 1.25)];
        let item = Rect {
            x: 2250.0,
            y: 1300.0,
            w: 30.0,
            h: 50.0,
        };
        let height = fit_height(item, 701.0 * 1.25, &screens);
        assert!(
            height >= 701.0 * 1.25,
            "{height} device pixels cannot hold 876.25"
        );
        assert_eq!(height, 877.0);
    }

    #[test]
    fn stacked_displays_select_by_full_bounds_then_fit_inside_the_work_area() {
        let bounds = [
            screen(0.0, 0.0, 1920.0, 1080.0),
            screen(0.0, 1080.0, 1920.0, 1080.0),
        ];
        let work_areas = [
            screen(0.0, 0.0, 1920.0, 1040.0),
            screen(0.0, 1080.0, 1920.0, 1040.0),
        ];
        for expected in [0, 1] {
            // A real tray icon is inset within the taskbar, outside the
            // work area; both displays overlap it horizontally.
            let item = Rect {
                x: 1840.0,
                y: bounds[expected].bottom() - 32.0,
                w: 24.0,
                h: 24.0,
            };
            let index = monitor_index(item, &bounds).unwrap();
            assert_eq!(index, expected);
            let work_area = work_areas[index];
            for requested in [850.0, 1200.0] {
                let height = fit_height(item, requested, &[work_area]);
                let (_, y) = place(item, (520.0, height), &[work_area]);
                assert!(y >= work_area.y + EDGE_MARGIN);
                assert!(y + height <= work_area.bottom() - EDGE_MARGIN);
                assert_eq!(height, requested.min(work_area.h - 2.0 * EDGE_MARGIN));
            }
        }
    }

    /// Short display, tall window: neither above nor below fits, and the
    /// window must still be on screen rather than at a negative y.
    #[test]
    fn a_screen_too_short_for_the_window_pins_it_to_the_top() {
        let screens = [screen(0.0, 0.0, 1920.0, 400.0)];
        let (_, y) = place(mac_bar_item(900.0), SIZE, &screens);
        assert_eq!(y, EDGE_MARGIN);
    }

    #[test]
    fn with_no_screens_at_all_the_window_still_gets_a_position() {
        let (x, y) = place(mac_bar_item(900.0), SIZE, &[]);
        assert!(x.is_finite() && y.is_finite());
        assert!(x >= EDGE_MARGIN && y >= 0.0);
    }

    #[test]
    fn the_fallback_item_is_in_the_platforms_own_tray_corner() {
        let screens = [screen(0.0, 0.0, 1920.0, 1040.0)];
        let mac = fallback_item(&screens, Corner::TopRight);
        assert_eq!(mac.y, 0.0);
        assert!(mac.right() < 1920.0);
        let win = fallback_item(&screens, Corner::BottomRight);
        assert_eq!(win.y, 1040.0);
        // And both place a window that is fully on the screen.
        for item in [mac, win] {
            let (x, y) = place(item, SIZE, &screens);
            assert!(x >= EDGE_MARGIN && x + SIZE.0 <= 1920.0 - EDGE_MARGIN + 0.5);
            assert!(y >= 0.0 && y + SIZE.1 <= 1040.0 + 0.5, "y was {y}");
        }
    }

    #[test]
    fn an_anchor_from_a_finished_session_is_not_believed() {
        let a = Anchor {
            item: mac_bar_item(900.0),
            t: 1_000.0,
        };
        assert!(fresh(&a, 1_010.0));
        assert!(!fresh(&a, 1_000.0 + ANCHOR_FRESH_S + 1.0));
        // A zero-width rectangle is what the bar reports before it has
        // laid the item out, and it is not an anchor.
        assert!(!fresh(
            &Anchor {
                item: Rect::default(),
                t: 1_000.0
            },
            1_010.0
        ));
        assert!(!fresh(&Anchor::default(), 1_010.0));
    }

    /// The other half of the contract.
    ///
    /// This literal is the one `agent/src/tray/anchor.rs` asserts its
    /// writer produces, byte for byte. Two tests, one string: if either
    /// side changes the shape of the file, one of them goes red rather
    /// than the panel quietly opening in the wrong corner.
    #[test]
    fn the_file_the_tray_writes_is_the_file_the_panel_reads() {
        const SAMPLE: &str =
            r#"{"item":{"x":1704.0,"y":0.0,"w":24.0,"h":24.0},"t":1788957538.000}"#;
        let a: Anchor = serde_json::from_str(SAMPLE).expect("the tray's own bytes");
        assert_eq!(
            a.item,
            Rect {
                x: 1704.0,
                y: 0.0,
                w: 24.0,
                h: 24.0
            }
        );
        assert_eq!(a.t, 1_788_957_538.0);
        assert!(fresh(&a, 1_788_957_540.0));
        // And it places a window on the display it names.
        let screens = [screen(0.0, 0.0, 1728.0, 1117.0)];
        let (x, y) = place(a.item, SIZE, &screens);
        assert!(x + SIZE.0 <= 1728.0 - EDGE_MARGIN + 0.5, "x {x}");
        assert_eq!(y, 24.0 + GAP);
    }

    /// The bug the drag would have had: the page resizes the window after
    /// the person has moved it, and the window jumps back under the tray.
    /// A moved window keeps its top-left through a resize that fits.
    #[test]
    fn a_moved_window_keeps_its_top_left_when_it_is_resized() {
        let screens = [screen(0.0, 0.0, 1920.0, 1040.0)];
        let dragged = Rect {
            x: 400.0,
            y: 200.0,
            w: 520.0,
            h: 520.0,
        };
        for requested in [300.0, 520.0, 700.0] {
            let (x, y, h) = keep(dragged, 520.0, requested, &screens);
            assert_eq!((x, y), (400.0, 200.0), "asked for {requested}");
            assert_eq!(h, requested);
        }
        // And the tray anchor would have put it somewhere else entirely,
        // which is the snap this replaces.
        let anchored = place(mac_bar_item(1800.0), SIZE, &screens);
        assert_ne!(anchored, (400.0, 200.0));
    }

    /// Growing past the bottom of the work area slides the window up just
    /// far enough, rather than hanging it off the screen or under the
    /// taskbar; a height taller than the display is capped to it.
    #[test]
    fn a_moved_window_that_grows_past_the_bottom_slides_up_and_stays_on_screen() {
        let screens = [screen(0.0, 0.0, 1920.0, 1040.0)];
        let low = Rect {
            x: 100.0,
            y: 800.0,
            w: 520.0,
            h: 200.0,
        };
        let (x, y, h) = keep(low, 520.0, 600.0, &screens);
        assert_eq!((x, h), (100.0, 600.0));
        assert_eq!(y, 1040.0 - 600.0, "the bottom edge on the work area's");
        let (_, y, h) = keep(low, 520.0, 5000.0, &screens);
        assert_eq!((y, h), (0.0, 1040.0), "never taller than the display");
        // The 125 % rounding: a fractional content height rounds up.
        let (_, _, h) = keep(
            low,
            520.0 * 1.25,
            876.25,
            &[screen(0.0, 0.0, 2400.0, 1300.0)],
        );
        assert_eq!(h, 877.0);
    }

    /// A window dragged partly off an edge comes back whole on the next
    /// resize, on every side, and one against an edge stays against it.
    #[test]
    fn a_window_dragged_off_an_edge_is_brought_back_inside_the_work_area() {
        let work = screen(0.0, 25.0, 1728.0, 1092.0);
        let screens = [work];
        for (from, want) in [
            ((1600.0, 100.0), (1728.0 - 520.0, 100.0)),
            ((-150.0, 100.0), (0.0, 100.0)),
            ((300.0, -40.0), (300.0, 25.0)),
            ((300.0, 1000.0), (300.0, 25.0 + 1092.0 - 400.0)),
            ((0.0, 25.0), (0.0, 25.0)),
        ] {
            let window = Rect {
                x: from.0,
                y: from.1,
                w: 520.0,
                h: 400.0,
            };
            let (x, y, h) = keep(window, 520.0, 400.0, &screens);
            assert_eq!((x, y), want, "from {from:?}");
            assert!(x >= work.x && x + 520.0 <= work.right());
            assert!(y >= work.y && y + h <= work.bottom());
        }
    }

    /// The display is the one the person dragged it to, including one to
    /// the left of the primary with a negative origin, not the tray's.
    #[test]
    fn a_moved_window_stays_on_the_display_it_was_dragged_to() {
        let screens = [
            screen(0.0, 0.0, 1920.0, 1040.0),
            screen(-1600.0, 0.0, 1600.0, 860.0),
        ];
        let over_there = Rect {
            x: -1000.0,
            y: 500.0,
            w: 520.0,
            h: 300.0,
        };
        let (x, y, h) = keep(over_there, 520.0, 600.0, &screens);
        assert_eq!(x, -1000.0);
        assert_eq!(
            (y, h),
            (860.0 - 600.0, 600.0),
            "the left display's work area"
        );
        // Straddling both, it belongs to the one holding more of it.
        let straddling = Rect {
            x: -100.0,
            y: 100.0,
            w: 520.0,
            h: 300.0,
        };
        let (x, _, _) = keep(straddling, 520.0, 300.0, &screens);
        assert_eq!(x, 0.0, "most of it was on the primary display");
        // Off every display (a monitor unplugged mid-glance): the nearest.
        let lost = Rect {
            x: 5000.0,
            y: 100.0,
            w: 520.0,
            h: 300.0,
        };
        let (x, _, _) = keep(lost, 520.0, 300.0, &screens);
        assert_eq!(x, 1920.0 - 520.0);
        // And with no displays at all, still a position.
        let (x, y, h) = keep(lost, 520.0, 300.0, &[]);
        assert!(x.is_finite() && y.is_finite() && h > 0.0);
    }

    /// Our own `set_position` is reported back as a move; only a drag the
    /// person started, ending somewhere we did not ask for, counts.
    #[test]
    fn only_a_drag_that_goes_somewhere_marks_the_window_moved() {
        let mut p = Placement::default();
        p.asked((1500.0, 30.0));
        assert!(!p.reported((1500.0, 30.0)), "our own placement");
        assert!(
            !p.reported((900.0, 400.0)),
            "a move nobody dragged: a compositor or our own resize"
        );
        assert!(!p.moved());
        p.drag_started();
        assert!(!p.reported((1501.0, 31.0)), "a press that went nowhere");
        assert!(!p.moved());
        assert!(p.reported((1300.0, 120.0)), "the person moved it");
        assert!(p.moved());
        // Our own clamp afterwards is not a second move, and moved stays.
        p.asked((1300.0, 100.0));
        assert!(!p.reported((1300.0, 100.0)));
        assert!(p.moved(), "once moved, kept for the life of the window");
        // A report at a fractional scale rounds within the tolerance.
        p.asked((1000.0, 200.0));
        assert!(!p.reported((1000.0 + MOVE_TOLERANCE_PX, 200.0 - 1.0)));
    }

    /// The anchor is a file another process wrote: it must survive an
    /// older or newer writer without stopping the window from opening.
    #[test]
    fn an_anchor_file_with_missing_fields_still_parses() {
        let a: Anchor = serde_json::from_str(r#"{"t": 5.0}"#).expect("tolerant");
        assert_eq!(a.item, Rect::default());
        assert!(!fresh(&a, 6.0));
        let a: Anchor = serde_json::from_str(
            r#"{"t": 5.0, "item": {"x": 1, "y": 2, "w": 3, "h": 4}, "extra": true}"#,
        )
        .expect("tolerant");
        assert_eq!(a.item.w, 3.0);
    }
}
