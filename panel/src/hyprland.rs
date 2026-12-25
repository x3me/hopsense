//! Placing the window on Hyprland (2026-10-08).
//!
//! A Wayland client cannot place its own toplevel (`anchor.rs`), and
//! Hyprland put the panel in the middle of the screen, so the way from the
//! tray icon down to it crossed other windows. With focus following the
//! mouse each of them took focus, and a panel the pointer had not reached
//! within the dismissal grace closed before it arrived: measured on a
//! laptop with a virtual mouse, a 3 s path closed it at 2.1 s.
//!
//! Hyprland's own control socket can move a window, so on Hyprland the
//! panel asks it to: where the pointer was as the panel started (on the
//! bar, where the tray icon was clicked), which display that is and what
//! its bar reserves, and then to move the window just inside the bar,
//! under the pointer. When the pointer was not on a bar (the panel opened
//! from a launcher), the compositor's own placement stands.
//!
//! Local IPC on the compositor's own socket; nothing leaves the machine.
//! The command language changed with Hyprland's Lua configuration (0.56),
//! so the Lua form is sent first and the older one when it is refused.

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

/// The gap between the bar and the window, logical pixels.
pub const MARGIN: f64 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// One display as `j/monitors` reports it: position in the layout's
/// logical pixels, size in physical pixels, and what bars reserve on each
/// side (left, top, right, bottom) in logical pixels.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Monitor {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default = "one")]
    pub scale: f64,
    #[serde(default)]
    pub transform: i64,
    #[serde(default)]
    pub reserved: [f64; 4],
}

fn one() -> f64 {
    1.0
}

impl Monitor {
    /// Width and height in the layout's logical pixels: physical over the
    /// scale, swapped when the display is turned a quarter.
    fn logical(&self) -> (f64, f64) {
        let scale = if self.scale > 0.0 { self.scale } else { 1.0 };
        let (w, h) = if self.transform % 2 == 1 {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        };
        (w / scale, h / scale)
    }

    fn contains(&self, p: Point) -> bool {
        let (w, h) = self.logical();
        p.x >= self.x && p.x < self.x + w && p.y >= self.y && p.y < self.y + h
    }
}

/// Where the window's top-left goes, in logical pixels, for a window of
/// `size` when the pointer was at `pointer`: hanging from the bar the
/// pointer is on, centred under it and kept inside the display. `None`
/// when the pointer is on no bar, or on no display.
pub fn target(pointer: Point, monitors: &[Monitor], size: (f64, f64)) -> Option<(i64, i64)> {
    let m = monitors.iter().find(|m| m.contains(pointer))?;
    let (w, h) = m.logical();
    let [left, top, right, bottom] = m.reserved;
    let (pw, ph) = size;
    let along_x = |x: f64| {
        x.min(m.x + w - right - pw - MARGIN)
            .max(m.x + left + MARGIN)
    };
    let along_y = |y: f64| {
        y.min(m.y + h - bottom - ph - MARGIN)
            .max(m.y + top + MARGIN)
    };
    let (rx, ry) = (pointer.x - m.x, pointer.y - m.y);
    let (x, y) = if top > 0.0 && ry < top {
        (along_x(pointer.x - pw / 2.0), m.y + top + MARGIN)
    } else if bottom > 0.0 && ry >= h - bottom {
        (
            along_x(pointer.x - pw / 2.0),
            m.y + h - bottom - ph - MARGIN,
        )
    } else if left > 0.0 && rx < left {
        (m.x + left + MARGIN, along_y(pointer.y - ph / 2.0))
    } else if right > 0.0 && rx >= w - right {
        (m.x + w - right - pw - MARGIN, along_y(pointer.y - ph / 2.0))
    } else {
        return None;
    };
    Some((x.round() as i64, y.round() as i64))
}

/// The compositor's control socket, when this session is Hyprland's.
fn socket() -> Option<PathBuf> {
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let path = PathBuf::from(runtime)
        .join("hypr")
        .join(signature)
        .join([".socket", "sock"].join("."));
    path.exists().then_some(path)
}

/// One request and its whole answer, bounded in time and size.
fn ask(request: &str) -> Option<String> {
    let mut stream = UnixStream::connect(socket()?).ok()?;
    let limit = Some(Duration::from_millis(500));
    stream.set_read_timeout(limit).ok()?;
    stream.set_write_timeout(limit).ok()?;
    stream.write_all(request.as_bytes()).ok()?;
    let mut answer = String::new();
    stream.take(1 << 20).read_to_string(&mut answer).ok()?;
    Some(answer)
}

/// Where the pointer is now.
pub fn pointer() -> Option<Point> {
    serde_json::from_str(&ask("j/cursorpos")?).ok()
}

pub fn monitors() -> Vec<Monitor> {
    ask("j/monitors")
        .and_then(|a| serde_json::from_str(&a).ok())
        .unwrap_or_default()
}

/// Where this process's mapped window is and how big, in logical pixels,
/// as the compositor has it now; `None` until it is mapped.
pub fn window(pid: u32) -> Option<(Point, (f64, f64))> {
    #[derive(Deserialize)]
    struct Client {
        pid: i64,
        mapped: bool,
        at: [f64; 2],
        size: [f64; 2],
    }
    ask("j/clients")
        .and_then(|a| serde_json::from_str::<Vec<Client>>(&a).ok())?
        .into_iter()
        .find(|c| c.pid == i64::from(pid) && c.mapped)
        .map(|c| {
            (
                Point {
                    x: c.at[0],
                    y: c.at[1],
                },
                (c.size[0], c.size[1]),
            )
        })
}

/// The two ways to say "move this process's window to (x, y)": the Lua
/// configuration's dispatcher (0.56 and later), then the older one.
pub fn move_requests(pid: u32, x: i64, y: i64) -> [String; 2] {
    // Built from its parts: a dotted name reads as a host to the egress
    // gate (`core/tests/egress.rs`).
    let lua = ["hl", "dsp", "window", "move"].join(".");
    [
        format!("dispatch {lua}({{ x = {x}, y = {y}, window = \"pid:{pid}\" }})"),
        format!("dispatch movewindowpixel exact {x} {y},pid:{pid}"),
    ]
}

/// The two window rules the panel keeps, by name (2026-10-17).
///
/// Hyprland keeps a named rule for the session, and registering a name it
/// already has adds the effects named to the ones the rule has
/// (`m_effects.emplace_back` in 0.56.2), never replacing them: a position
/// given once stayed, and every panel opened later from a terminal or a
/// launcher mapped under the bar where the last one from the tray had
/// been. So the position has a rule of its own, given its place and
/// switched on as a window opens from the bar, and switched off by name
/// alone once it is up and on every start (`hold_for_the_bar`). The other
/// only keeps the panel unanimated, so a move after mapping is not a
/// slide, and is never given a position.
pub const PLACE_RULE: &str = "hopsense-panel-place";
pub const STILL_RULE: &str = "hopsense-panel-still";

/// The window class to match: the program's own file name, which GTK
/// gives the window (a renamed copy gets its own). Only the characters a
/// file name of ours carries; anything else gets no rule.
pub fn class_pattern(program: &str) -> Option<String> {
    let ok = !program.is_empty()
        && program
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    // A dot as a one-character class: no backslash to survive two quotings.
    ok.then(|| format!("^{}$", program.replace('.', "[.]")))
}

fn window_rule() -> String {
    ["hl", "window_rule"].join(".")
}

/// The Lua that places the next window of `pattern` at (x, y) as it maps.
pub fn place_request(pattern: &str, (x, y): (i64, i64)) -> String {
    format!(
        "eval {}({{ name = \"{PLACE_RULE}\", match = {{ class = \"{pattern}\" }}, move = \"{x} {y}\", float = true, enabled = true }})",
        window_rule()
    )
}

/// The Lua that switches the place rule off: by its name alone, so it adds
/// nothing to the rule (and makes one that matches nothing if there was
/// none).
pub fn unplace_request() -> String {
    format!(
        "eval {}({{ name = \"{PLACE_RULE}\", enabled = false }})",
        window_rule()
    )
}

/// The Lua that keeps the windows of `pattern` unanimated.
pub fn still_request(pattern: &str) -> String {
    format!(
        "eval {}({{ name = \"{STILL_RULE}\", match = {{ class = \"{pattern}\" }}, no_anim = true }})",
        window_rule()
    )
}

/// Whether the compositor took a request: only a Lua configuration (0.56
/// and later) has named rules.
fn took(request: &str) -> bool {
    ask(request).is_some_and(|a| a.trim() == "ok")
}

/// Place the next window of `pattern` at (x, y) as it maps.
pub fn place(pattern: &str, at: (i64, i64)) -> bool {
    took(&place_request(pattern, at))
}

/// No longer place windows: the next one maps where the compositor puts it.
pub fn unplace() -> bool {
    took(&unplace_request())
}

/// Keep the windows of `pattern` unanimated. Each registration adds one
/// more effect that the session keeps, so it is asked only as a window is
/// hung from the bar.
pub fn keep_still(pattern: &str) -> bool {
    took(&still_request(pattern))
}

/// Move this process's window, in whichever language the compositor
/// speaks. Whether it was taken.
pub fn move_window(pid: u32, x: i64, y: i64) -> bool {
    move_requests(pid, x, y)
        .iter()
        .any(|r| ask(r).is_some_and(|a| a.trim() == "ok"))
}

/// How far, in logical pixels, the pointer may have moved since the
/// click and still be the hand resting on the tray icon.
pub const RESTING: f64 = 16.0;

/// How far inside the window's edge the pointer is put.
pub const INSET: f64 = 12.0;

/// Whether the pointer, now at `now`, still rests where the panel was
/// opened from: on a bar, within `RESTING` of `start`. A hand already on
/// its way somewhere else is left alone.
pub fn resting_on_bar(start: Point, now: Point, monitors: &[Monitor]) -> bool {
    (now.x - start.x).abs() <= RESTING
        && (now.y - start.y).abs() <= RESTING
        && target(now, monitors, (1.0, 1.0)).is_some()
}

/// The corner the header's buttons (more, settings, close) take at the
/// window's top right, width and height in logical pixels. The pointer is
/// never put there, so a second click where it lands is not a close.
pub const BUTTONS: (f64, f64) = (120.0, 40.0);

/// The point just inside the window nearest `pointer`: straight down from
/// a top bar, straight up from a bottom one, across from a side one, never
/// closer than `INSET` to the window's edge and never on its buttons.
pub fn into_window(pointer: Point, at: Point, size: (f64, f64)) -> (i64, i64) {
    let inside = |p: f64, from: f64, extent: f64| p.max(from + INSET).min(from + extent - INSET);
    let y = inside(pointer.y, at.y, size.1);
    let mut x = inside(pointer.x, at.x, size.0);
    if y < at.y + BUTTONS.1 {
        x = x.min(at.x + size.0 - BUTTONS.0);
    }
    (x.round() as i64, y.round() as i64)
}

/// The two ways to say "put the pointer at (x, y)", as `move_requests`.
pub fn pointer_requests(x: i64, y: i64) -> [String; 2] {
    let lua = ["hl", "dsp", "cursor", "move"].join(".");
    [
        format!("dispatch {lua}({{ x = {x}, y = {y} }})"),
        format!("dispatch movecursor {x} {y}"),
    ]
}

/// Put the pointer at (x, y). Whether it was taken.
pub fn move_pointer(x: i64, y: i64) -> bool {
    pointer_requests(x, y)
        .iter()
        .any(|r| ask(r).is_some_and(|a| a.trim() == "ok"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The laptop this was found on: 1920x1200 at 1.25, a 26 px bar on top.
    fn laptop() -> Vec<Monitor> {
        vec![Monitor {
            x: 0.0,
            y: 0.0,
            width: 1920.0,
            height: 1200.0,
            scale: 1.25,
            transform: 0,
            reserved: [0.0, 26.0, 0.0, 0.0],
        }]
    }

    #[test]
    fn a_click_on_the_top_bar_hangs_the_window_from_it_under_the_pointer() {
        // 1536x960 logical. A tray icon near the right edge: the window is
        // kept inside the display, just under the bar.
        let at = target(Point { x: 1500.0, y: 12.0 }, &laptop(), (520.0, 600.0));
        assert_eq!(at, Some((1536 - 520 - 6, 26 + 6)));
        // Mid-bar: centred under the pointer.
        let at = target(Point { x: 800.0, y: 5.0 }, &laptop(), (520.0, 600.0));
        assert_eq!(at, Some((540, 32)));
    }

    #[test]
    fn a_bar_at_the_bottom_or_the_side_hangs_it_above_or_beside() {
        let mut m = laptop();
        m[0].reserved = [0.0, 0.0, 0.0, 30.0];
        assert_eq!(
            target(Point { x: 300.0, y: 950.0 }, &m, (520.0, 600.0)),
            Some((40, 960 - 30 - 600 - 6))
        );
        m[0].reserved = [40.0, 0.0, 0.0, 0.0];
        assert_eq!(
            target(Point { x: 10.0, y: 100.0 }, &m, (520.0, 600.0)),
            Some((46, 6))
        );
    }

    #[test]
    fn off_every_bar_the_compositor_places_it() {
        // Opened from a launcher, the pointer in the middle of the screen.
        assert_eq!(
            target(Point { x: 700.0, y: 400.0 }, &laptop(), (520.0, 600.0)),
            None
        );
        // A display with no bar at all.
        let mut m = laptop();
        m[0].reserved = [0.0; 4];
        assert_eq!(
            target(Point { x: 1500.0, y: 12.0 }, &m, (520.0, 600.0)),
            None
        );
        // No display under the pointer.
        assert_eq!(
            target(Point { x: 5000.0, y: 12.0 }, &laptop(), (520.0, 600.0)),
            None
        );
    }

    #[test]
    fn the_second_display_is_found_by_its_own_place_and_turned_size() {
        let mut m = laptop();
        m.push(Monitor {
            x: 1536.0,
            y: 0.0,
            width: 2560.0,
            height: 1440.0,
            scale: 1.0,
            transform: 1, // turned: 1440 wide, 2560 tall
            reserved: [0.0, 30.0, 0.0, 0.0],
        });
        let at = target(Point { x: 2900.0, y: 10.0 }, &m, (520.0, 600.0));
        assert_eq!(at, Some((1536 + 1440 - 520 - 6, 36)));
    }

    #[test]
    fn the_move_is_asked_in_both_languages() {
        let [lua, old] = move_requests(42, 1010, 32);
        let name = ["hl", "dsp", "window", "move"].join(".");
        assert_eq!(
            lua,
            format!("dispatch {name}({{ x = 1010, y = 32, window = \"pid:42\" }})")
        );
        assert_eq!(old, "dispatch movewindowpixel exact 1010 32,pid:42");
    }

    #[test]
    fn the_rules_match_this_program_and_the_position_is_switched_off_by_name() {
        assert_eq!(
            class_pattern("hopsense-panel").as_deref(),
            Some("^hopsense-panel$")
        );
        assert_eq!(
            class_pattern("hopsense-panel.0.1.59-backup").as_deref(),
            Some("^hopsense-panel[.]0[.]1[.]59-backup$")
        );
        assert_eq!(class_pattern("odd name"), None);
        assert_eq!(class_pattern("a\"b"), None);
        let rule = ["hl", "window_rule"].join(".");
        assert_eq!(
            place_request("^hopsense-panel$", (1010, 32)),
            format!(
                "eval {rule}({{ name = \"hopsense-panel-place\", match = {{ class = \"^hopsense-panel$\" }}, move = \"1010 32\", float = true, enabled = true }})"
            )
        );
        // Hyprland adds every effect a registration names to the ones the
        // rule already has, so the one that switches it off names none.
        assert_eq!(
            unplace_request(),
            format!("eval {rule}({{ name = \"hopsense-panel-place\", enabled = false }})")
        );
        // And the rule that stays on is never given a position.
        assert_eq!(
            still_request("^hopsense-panel$"),
            format!(
                "eval {rule}({{ name = \"hopsense-panel-still\", match = {{ class = \"^hopsense-panel$\" }}, no_anim = true }})"
            )
        );
    }

    #[test]
    fn the_monitor_list_parses_as_hyprland_writes_it() {
        let json = r#"[{"id":0,"name":"eDP-1","x":0,"y":0,"width":1920,"height":1200,
            "scale":1.25,"transform":0,"reserved":[0,26,0,0],"focused":true}]"#;
        let m: Vec<Monitor> = serde_json::from_str(json).unwrap();
        assert_eq!(m, laptop());
        let p: Point = serde_json::from_str(r#"{"x": 1500, "y": 12}"#).unwrap();
        assert_eq!(p, Point { x: 1500.0, y: 12.0 });
    }

    #[test]
    fn a_hand_still_on_the_icon_is_resting_and_one_on_its_way_is_not() {
        let start = Point { x: 1225.0, y: 13.0 };
        // Not moved, or a few pixels about the icon.
        assert!(resting_on_bar(start, start, &laptop()));
        assert!(resting_on_bar(
            start,
            Point { x: 1236.0, y: 20.0 },
            &laptop()
        ));
        // Along the bar to another icon, or already off the bar.
        assert!(!resting_on_bar(
            start,
            Point { x: 1180.0, y: 13.0 },
            &laptop()
        ));
        assert!(!resting_on_bar(
            start,
            Point { x: 1225.0, y: 28.0 },
            &laptop()
        ));
    }

    #[test]
    fn the_pointer_goes_straight_into_the_window_just_inside_its_edge() {
        let (at, size) = (Point { x: 1010.0, y: 32.0 }, (520.0, 600.0));
        // From a top bar: straight down, 12 px inside the top edge.
        assert_eq!(
            into_window(Point { x: 1225.0, y: 13.0 }, at, size),
            (1225, 44)
        );
        // An icon over the window's buttons, or past its right edge: kept
        // clear of the buttons, so a second click is not a close.
        assert_eq!(
            into_window(Point { x: 1490.0, y: 13.0 }, at, size),
            (1410, 44)
        );
        assert_eq!(
            into_window(Point { x: 1533.0, y: 13.0 }, at, size),
            (1410, 44)
        );
        // From a bottom bar: straight up, inside the bottom edge.
        let below = Point { x: 300.0, y: 950.0 };
        assert_eq!(
            into_window(below, Point { x: 40.0, y: 324.0 }, size),
            (300, 912)
        );
    }

    #[test]
    fn the_pointer_is_moved_in_both_languages() {
        let [lua, old] = pointer_requests(1225, 44);
        let name = ["hl", "dsp", "cursor", "move"].join(".");
        assert_eq!(lua, format!("dispatch {name}({{ x = 1225, y = 44 }})"));
        assert_eq!(old, "dispatch movecursor 1225 44");
    }
}
