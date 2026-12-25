//! The person's module switch on the loop (`design/modules.md`): the
//! choices kept in the store's meta, read again only after another
//! process wrote the store, and the panel's request file.
//!
//! The command line (`hopsense-agent modules on|off`) writes the store from
//! its own connection, which `Store::generation` does not see. SQLite's
//! `data_version` does, so the choices are read again when it moves, looked
//! at no more than once every [`LOOK_EVERY_S`] and only while a module is
//! in play: a machine whose sink serves no module and with no local module
//! built spends nothing on this.

use std::cell::RefCell;
use std::collections::BTreeMap;

use hopsense_core::modules::{self as m, Choice};
use hopsense_core::store::Store;

/// The least time between two looks at whether another process wrote the
/// store: a `modules off` from a terminal stops a run within a second or
/// two, the next tick or so, as a switch-off from the sink does.
pub(crate) const LOOK_EVERY_S: f64 = 1.0;
/// The least time between two looks for the panel's request file.
pub(crate) const REQUEST_EVERY_S: f64 = 1.0;

#[derive(Default)]
struct Cached {
    choices: BTreeMap<&'static str, Choice>,
    data_version: Option<i64>,
    looked_at: f64,
}

#[derive(Default)]
pub(crate) struct Switch {
    cached: RefCell<Option<Cached>>,
    /// When the loop last looked for the panel's request.
    pub request_checked_at: f64,
    #[cfg(test)]
    pub reads: std::cell::Cell<usize>,
}

impl Switch {
    /// The person's choice for `name` as the store holds it now, or as of
    /// at most [`LOOK_EVERY_S`] ago when no other process has written.
    pub fn choice(&self, store: &Store, name: &str, now: f64) -> Choice {
        let mut cached = self.cached.borrow_mut();
        let fresh = cached.as_mut().is_some_and(|c| {
            if now >= c.looked_at && now - c.looked_at < LOOK_EVERY_S {
                return true;
            }
            c.looked_at = now;
            store.data_version().ok() == c.data_version
        });
        if !fresh {
            *cached = Some(Cached {
                data_version: store.data_version().ok(),
                choices: m::choices(store),
                looked_at: now,
            });
            #[cfg(test)]
            self.reads.set(self.reads.get() + 1);
        }
        cached
            .as_ref()
            .and_then(|c| c.choices.get(name).copied())
            .unwrap_or_default()
    }

    /// The loop wrote a choice itself: its own writes do not move
    /// `data_version`, so the next look reads again.
    pub fn forget(&self) {
        *self.cached.borrow_mut() = None;
    }
}
