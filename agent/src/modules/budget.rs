//! The capacity module's daily allowance: the bytes its runs moved today,
//! sent and received, aborted transfers included (`CapacityResult`'s
//! `wire_bytes`), against the tenant's `daily_mb`. Kept in the store's
//! meta so a restart does not start the day again, and begun afresh at
//! this computer's local midnight ([`today`]).

use hopsense_core::store::Store;
use serde::{Deserialize, Serialize};

/// The meta key the day's spend is kept under, as `{"day":…,"bytes":…}`.
pub(crate) const META_MODULE_BUDGET: &str = "modules.capacity.budget";

/// A megabyte as `daily_mb` counts it, decimal like the Mbps it measures.
pub(crate) const MB: u64 = 1_000_000;

/// The local date `now` falls on, which [`Budget::load`] is given: the
/// day turns at this computer's midnight (`tz_offset_s` as the minute row
/// carries it), not at UTC's.
pub(crate) fn today(now: i64, tz_offset_s: i32) -> String {
    crate::mcp::clock::date(now, tz_offset_s)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Budget {
    day: String,
    bytes: u64,
}

impl Budget {
    /// Today's spend as stored, or none on a new day. A record this code
    /// cannot read starts the day afresh (else it would stop every later
    /// day too). A store that cannot be read gives no budget at all: the
    /// run is skipped, so a fault never lets a run past the allowance, and
    /// nothing is saved, so a passing fault is never written down as a
    /// spent day.
    pub(crate) fn load(store: &Store, today: &str) -> Option<Budget> {
        let bytes = match store.meta_get(META_MODULE_BUDGET) {
            Ok(None) => 0,
            Ok(Some(text)) => match serde_json::from_str::<Budget>(&text) {
                Ok(kept) if kept.day == today => kept.bytes,
                Ok(_) => 0,
                Err(e) => {
                    log::warn!("modules: the day's budget was unreadable, begun afresh: {e}");
                    0
                }
            },
            Err(e) => {
                log::warn!("modules: the day's budget could not be read: {e}");
                return None;
            }
        };
        Some(Budget {
            day: today.to_string(),
            bytes,
        })
    }

    /// Count bytes a run moved.
    pub(crate) fn add(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
    }

    /// A part's reservation settled to what it moved: `reserved` (charged
    /// before it started) taken back, `spent` charged.
    pub(crate) fn settle(&mut self, reserved: u64, spent: u64) {
        self.bytes = self.bytes.saturating_sub(reserved).saturating_add(spent);
    }

    /// Bytes left today under `daily_mb`.
    pub(crate) fn left(&self, daily_mb: u32) -> u64 {
        (u64::from(daily_mb) * MB).saturating_sub(self.bytes)
    }

    /// Keep today's spend; whether it was kept. A part starts only on a
    /// kept reservation: one not kept would be forgotten by a restart, and
    /// the day could end past `daily_mb`. A failed write after a part (its
    /// settling) is logged and tried again at the next reservation.
    pub(crate) fn save(&self, store: &Store) -> bool {
        let text = match serde_json::to_string(self) {
            Ok(text) => text,
            Err(e) => {
                log::warn!("modules: the day's budget: {e}");
                return false;
            }
        };
        if !writable() {
            log::warn!("modules: the day's budget was not kept: refused");
            return false;
        }
        if let Err(e) = store.meta_set(META_MODULE_BUDGET, &text) {
            log::warn!("modules: the day's budget was not kept: {e}");
            return false;
        }
        true
    }
}

#[cfg(test)]
thread_local! {
    /// A test's store that refuses an allowance's write (a full disk, a
    /// locked file): what the loop does when a reservation is not kept.
    pub(crate) static REFUSE_WRITES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether an allowance's write may go ahead: always, outside a test that
/// refuses it ([`REFUSE_WRITES`]).
#[cfg(not(test))]
pub(crate) fn writable() -> bool {
    true
}

#[cfg(test)]
pub(crate) fn writable() -> bool {
    !REFUSE_WRITES.with(std::cell::Cell::get)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Review Focus 2: what a run spent is still spent after a restart the
    /// same day, and the next local day starts with the whole allowance.
    #[test]
    fn budget_survives_restart_and_resets_at_local_midnight() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        {
            let store = Store::open(&path).unwrap();
            let mut b = Budget::load(&store, "2026-12-09").unwrap();
            assert_eq!(b.left(1000), 1000 * MB);
            b.add(600 * MB);
            b.save(&store);
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(
            Budget::load(&store, "2026-12-09").unwrap().left(1000),
            400 * MB,
            "a restart the same day"
        );
        assert_eq!(
            Budget::load(&store, "2026-12-10").unwrap().left(1000),
            1000 * MB,
            "the next local day"
        );
        // 23:59 and 00:00 in India, 18:29 and 18:30 UTC.
        let midnight = 1_796_841_000;
        assert_eq!(today(midnight - 1, 19_800), "2026-12-09");
        assert_eq!(today(midnight, 19_800), "2026-12-10");
    }

    /// More than the allowance leaves nothing, never a wrapped figure, and
    /// a smaller allowance set mid-day counts what was already spent.
    #[test]
    fn an_overspent_day_has_nothing_left() {
        let store = Store::open_in_memory().unwrap();
        let mut b = Budget::load(&store, "2026-12-09").unwrap();
        b.add(900 * MB);
        b.add(300 * MB);
        assert_eq!(b.left(1000), 0);
        b.add(u64::MAX);
        assert_eq!(b.left(1000), 0);
        let mut c = Budget::load(&store, "2026-12-09").unwrap();
        c.add(600 * MB);
        assert_eq!(c.left(500), 0);
    }

    /// A part's allowance is charged before it starts and kept, so a
    /// process that ends mid-part leaves it spent; once the part ends it
    /// is charged at exactly the bytes it put on the wire.
    #[test]
    fn a_reservation_is_kept_until_it_is_settled_to_the_bytes_on_the_wire() {
        let store = Store::open_in_memory().unwrap();
        let mut b = Budget::load(&store, "2026-12-09").unwrap();
        b.add(7 * MB);
        b.add(50 * MB); // the part's reservation
        b.save(&store);
        assert_eq!(
            Budget::load(&store, "2026-12-09").unwrap().left(1000),
            943 * MB,
            "a part cut off stays charged"
        );
        b.settle(50 * MB, 51_234_567);
        b.save(&store);
        assert_eq!(
            Budget::load(&store, "2026-12-09").unwrap().left(1000),
            1000 * MB - 7 * MB - 51_234_567
        );
    }

    /// A stored value this code cannot read starts the day afresh rather
    /// than stopping every later day too.
    #[test]
    fn an_unreadable_record_starts_the_day_afresh() {
        let store = Store::open_in_memory().unwrap();
        store.meta_set(META_MODULE_BUDGET, "not json").unwrap();
        assert_eq!(
            Budget::load(&store, "2026-12-09").unwrap().left(1000),
            1000 * MB
        );
    }
}
