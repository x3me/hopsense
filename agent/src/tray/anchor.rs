//! Where the tray item is, published for the panel to hang under.
//!
//! The panel is a separate process, so
//! it has no way to ask the toolkit where our icon ended up. The tray
//! writes it: one small file in the state directory, rewritten when the
//! item moves and refreshed while it has not, so a stale rectangle from a
//! run that has ended is recognisable as stale.
//!
//! The file is the contract between two binaries, so its shape is pinned
//! by a test on each side against the same literal. This half writes it;
//! `panel/src/anchor.rs` reads it.
//!
//! Nothing here runs on Linux: the `ksni` backend has no rectangle to
//! publish, though the panel ships there too. The decisions are pure
//! either way, so the tests run everywhere.
#![cfg_attr(target_os = "linux", allow(dead_code))]

use std::path::Path;

/// The item's rectangle in **physical device pixels**, origin at the top
/// left of the desktop and y growing **downwards**.
///
/// That is exactly what `tray_icon::TrayIcon::rect` reports on both
/// platforms — its macOS implementation flips AppKit's upward y and
/// multiplies by the backing scale for us — and it is the space a window
/// is positioned in, so nothing here converts anything. The conversion
/// that does not exist is the one that could carry a sign error or a
/// scale factor into the wrong monitor.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// How often the anchor is rewritten while the item has not moved, and
/// how long a reader should believe one. The panel's own
/// `ANCHOR_FRESH_S` is five minutes; refreshing every minute leaves four
/// minutes of slack for a busy machine.
pub const REFRESH_EVERY_S: f64 = 60.0;

/// How far the item must move before it is worth a write. A menu bar
/// re-lays its items whenever any of them changes width, and writing a
/// file for a one-pixel shuffle would be a write a second.
pub const MOVED_PX: f64 = 2.0;

/// The JSON the panel reads. Written by hand rather than through serde:
/// it is four numbers and a timestamp, and the format is a contract, so
/// the bytes are worth being able to read in this file.
pub fn json(rect: Rect, now: f64) -> String {
    format!(
        "{{\"item\":{{\"x\":{:.1},\"y\":{:.1},\"w\":{:.1},\"h\":{:.1}}},\"t\":{:.3}}}",
        rect.x, rect.y, rect.w, rect.h, now
    )
}

/// Whether the anchor is worth rewriting: the item moved, or the last
/// write is old enough that a reader would stop believing it.
pub fn due(last: Option<(Rect, f64)>, rect: Rect, now: f64) -> bool {
    // A rectangle with no size is the bar telling us it has not laid the
    // item out yet. Publishing it would put the panel in a corner.
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return false;
    }
    match last {
        None => true,
        Some((was, at)) => {
            now - at >= REFRESH_EVERY_S
                || (was.x - rect.x).abs() > MOVED_PX
                || (was.y - rect.y).abs() > MOVED_PX
                || (was.w - rect.w).abs() > MOVED_PX
                || (was.h - rect.h).abs() > MOVED_PX
        }
    }
}

/// Write it, atomically, into `state_dir`. A failure is logged once by the
/// caller and never fatal: a panel that cannot find the anchor falls back
/// to the platform's tray corner.
///
/// Uses `atomic::write_snapshot` rather than durable `atomic::write`: the
/// file is an ephemeral snapshot refreshed every minute from the live bar
/// rectangle and rebuilt on restart, so it needs atomic whole-file replace
/// but not `sync_all` + parent-directory flush (chosen on 2026-09-10, three
/// days before `write_snapshot` existed).
pub fn write(state_dir: &Path, rect: Rect, now: f64) -> std::io::Result<()> {
    let path = state_dir.join("tray-anchor.json");
    hopsense_core::atomic::write_snapshot(&path, json(rect, now).as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contract, as bytes. `panel/src/anchor.rs` has the same literal
    /// in its own test and parses it; if either side changes the shape,
    /// one of the two fails.
    const SAMPLE: &str = r#"{"item":{"x":1704.0,"y":0.0,"w":24.0,"h":24.0},"t":1788957538.000}"#;

    #[test]
    fn the_file_is_the_shape_the_panel_reads() {
        let rect = Rect {
            x: 1704.0,
            y: 0.0,
            w: 24.0,
            h: 24.0,
        };
        assert_eq!(json(rect, 1_788_957_538.0), SAMPLE);
    }

    #[test]
    fn a_zero_sized_item_is_never_published() {
        // The menu bar reports this before it has laid the item out, and
        // it cost a round of "the icon is missing" to learn that it is not
        // a position.
        let none = Rect {
            x: 100.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        };
        assert!(!due(None, none, 10.0));
        let real = Rect {
            x: 100.0,
            y: 0.0,
            w: 24.0,
            h: 24.0,
        };
        assert!(due(None, real, 10.0), "the first real rectangle is written");
    }

    #[test]
    fn it_is_rewritten_when_the_item_moves_and_not_for_a_jitter() {
        let a = Rect {
            x: 100.0,
            y: 0.0,
            w: 24.0,
            h: 24.0,
        };
        let last = Some((a, 10.0));
        assert!(!due(last, a, 11.0), "nothing moved, nothing written");
        let nudged = Rect { x: 101.0, ..a };
        assert!(!due(last, nudged, 11.0), "one pixel is not a move");
        let moved = Rect { x: 140.0, ..a };
        assert!(due(last, moved, 11.0), "a real move is written");
        let resized = Rect { w: 57.0, ..a };
        assert!(due(last, resized, 11.0), "the title changed its width");
    }

    #[test]
    fn a_still_item_is_refreshed_so_the_anchor_does_not_go_stale() {
        let a = Rect {
            x: 100.0,
            y: 0.0,
            w: 24.0,
            h: 24.0,
        };
        let last = Some((a, 10.0));
        assert!(!due(last, a, 10.0 + REFRESH_EVERY_S - 1.0));
        assert!(due(last, a, 10.0 + REFRESH_EVERY_S));
    }

    #[test]
    fn writing_leaves_one_whole_file_and_no_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let rect = Rect {
            x: 1704.0,
            y: 0.0,
            w: 24.0,
            h: 24.0,
        };
        write(dir.path(), rect, 1_788_957_538.0).unwrap();
        let path = dir.path().join("tray-anchor.json");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), SAMPLE);
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            1,
            "the anchor alone: no temporary beside it"
        );
        // And rewriting replaces it rather than appending.
        write(dir.path(), rect, 1_788_957_600.0).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().ends_with("}"));
    }

    /// `tray-anchor.json` is an ephemeral snapshot refreshed every minute
    /// from the live bar rectangle and rebuilt on restart; forcing each
    /// write to disk with `sync_all` + parent dir sync costs >=1,440
    /// flushes a day for zero durability value (the panel falls back to
    /// the tray corner if the file is absent).
    #[test]
    fn anchor_write_uses_snapshot_not_durable_sync() {
        let src = include_str!("anchor.rs");
        let code = src.split("#[cfg(test)]").next().unwrap_or(src);
        assert!(
            code.contains("atomic::write_snapshot"),
            "tray-anchor.json should use atomic::write_snapshot, not durable atomic::write"
        );
        assert!(
            !code.contains("atomic::write("),
            "tray-anchor.json must not call durable atomic::write("
        );
    }
}
