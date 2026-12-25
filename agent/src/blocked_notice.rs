//! This computer blocking the probes, said once on the desktop
//! (design/blocked-and-no-network.md, section 4).
//!
//! Two blocks, each from what the snapshot already says: the probe to the
//! router refused (`Snapshot::router_blocked`: macOS's Local Network
//! permission, a firewall) and every probe to the internet refused
//! (`Snapshot::internet_blocked`: a firewall that filters by app). The tray
//! and the panel say either while it lasts; this is the one time the
//! desktop does. The rules, in the order [`BlockWatch::observe`] applies
//! them:
//!
//! 1. Only watched time counts. A look more than `leg::UNWATCHED_AFTER_S`
//!    after the last, a seam the loop reports (`lost_sight`), a pause or
//!    another network starts the fifteen minutes again.
//! 2. A block is said once it has held [`BLOCKED_AFTER_S`].
//! 3. Once per block. What was said is remembered per network, across a
//!    sleep and a restart ([`BlockWatch::load`]), and a block that was said
//!    stands until its leg is **measured** again on that network: the flag
//!    going away is not enough (no network clears it too).
//! 4. At most once in [`BLOCKED_AGAIN_AFTER_S`] per block and network: a
//!    block lifted and back the same day waits, and is said when the day
//!    is over if it still stands.
//!
//! No switch in the panel: it is said once, as an installed update is. No
//! "back to normal" either: measuring again says so.
//!
//! Pure but for `load` and `save`, so the tests drive every rule on every
//! platform.

use hopsense_core::leg::UNWATCHED_AFTER_S;
use hopsense_core::store::Store;
use serde::{Deserialize, Serialize};

use crate::control::Snapshot;

/// How long a block must have held, watched throughout: the internet
/// alert's own time (`notices::INTERNET_AFTER_S`). A permission prompt
/// nobody has answered yet is not a block to announce.
pub const BLOCKED_AFTER_S: f64 = 900.0;
/// How soon the same block may be said again on the same network.
pub const BLOCKED_AGAIN_AFTER_S: f64 = 86_400.0;
/// How many answers are remembered; the oldest go first.
pub const BLOCKS_KEPT: usize = 64;
/// Where what was said lives between restarts.
pub const META_BLOCKED: &str = "blocked-notices";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Block {
    Router,
    Internet,
}

impl Block {
    const ALL: [Block; 2] = [Block::Router, Block::Internet];

    /// The notice, `(title, body)`.
    pub fn notice(self, mac: bool) -> (&'static str, &'static str) {
        match self {
            Block::Router => crate::tray::router_refused_notice(mac),
            Block::Internet => crate::tray::internet_refused_notice(),
        }
    }
}

/// A block that was said.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Told {
    block: Block,
    network: String,
    at: f64,
    /// Not seen lifted since: its leg has not been measured on this
    /// network after the notice.
    standing: bool,
}

/// What one look found.
#[derive(Debug, Default, PartialEq)]
pub struct Seen {
    /// The blocks to say now.
    pub show: Vec<Block>,
    /// What is remembered changed: save it.
    pub changed: bool,
}

#[derive(Debug, Default)]
pub struct BlockWatch {
    last: Option<f64>,
    network: Option<String>,
    /// Since when each block has held, watched throughout.
    since: [Option<f64>; 2],
    told: Vec<Told>,
}

impl BlockWatch {
    /// What was saved, or nothing said yet. An unreadable value is nothing
    /// said: telling a person twice is the smaller fault.
    pub fn load(store: &Store) -> Self {
        let told = store
            .meta_get(META_BLOCKED)
            .ok()
            .flatten()
            .map(|s| Self::told_from(&s))
            .unwrap_or_default();
        Self {
            told,
            ..Self::default()
        }
    }

    pub fn save(&self, store: &Store) -> Result<(), String> {
        store
            .meta_set(META_BLOCKED, &self.told_json())
            .map_err(|e| e.to_string())
    }

    fn told_json(&self) -> String {
        serde_json::to_string(&self.told).unwrap_or_else(|_| "[]".into())
    }

    fn told_from(json: &str) -> Vec<Told> {
        serde_json::from_str(json).unwrap_or_default()
    }

    /// The loop lost sight (`Daemon::lose_sight`): what was held was not
    /// watched throughout.
    pub fn lost_sight(&mut self) {
        self.since = [None; 2];
    }

    /// One look at the snapshot the tray was just given. `network` is the
    /// network's fingerprint; a block with no fingerprint to be had is
    /// still this computer's, and is remembered under no name.
    pub fn observe(&mut self, now: f64, s: &Snapshot, network: Option<&str>) -> Seen {
        if self
            .last
            .is_some_and(|last| now < last || now - last > UNWATCHED_AFTER_S)
        {
            self.lost_sight();
        }
        self.last = Some(now);
        let mut seen = Seen::default();
        if s.paused {
            self.lost_sight();
            return seen;
        }
        let network = network.unwrap_or("");
        if self.network.as_deref() != Some(network) {
            self.lost_sight();
            self.network = Some(network.to_string());
        }
        for (i, block) in Block::ALL.into_iter().enumerate() {
            let (refused, measured) = match block {
                Block::Router => (
                    s.router_blocked.is_some() && !s.internet_silent_unjudged,
                    s.legs.local_ms.is_some(),
                ),
                // The whole round trip: a router that answers no ping
                // leaves the internet measured and its own leg not.
                Block::Internet => (s.internet_blocked.is_some(), s.legs.total_ms.is_some()),
            };
            let told = self
                .told
                .iter_mut()
                .find(|t| t.block == block && t.network == network);
            if !refused {
                self.since[i] = None;
                if let Some(t) = told.filter(|t| measured && t.standing) {
                    t.standing = false;
                    seen.changed = true;
                }
                continue;
            }
            let since = *self.since[i].get_or_insert(now);
            if now - since < BLOCKED_AFTER_S {
                continue;
            }
            match told {
                // A clock set back reads as inside the day: nothing is
                // said twice for it.
                Some(t) if t.standing || now - t.at < BLOCKED_AGAIN_AFTER_S => continue,
                Some(t) => {
                    t.at = now;
                    t.standing = true;
                }
                None => self.told.push(Told {
                    block,
                    network: network.to_string(),
                    at: now,
                    standing: true,
                }),
            }
            seen.show.push(block);
            seen.changed = true;
        }
        if self.told.len() > BLOCKS_KEPT {
            self.told.sort_by(|a, b| a.at.total_cmp(&b.at));
            let over = self.told.len() - BLOCKS_KEPT;
            self.told.drain(..over);
        }
        seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Legs;

    const NET: &str = "net-a";
    const FIREWALL: &str = "Operation not permitted (os error 1)";

    /// Every probe to the internet refused while the router answers.
    fn internet_refused() -> Snapshot {
        Snapshot {
            state: "ok".into(),
            has_data: true,
            enrolled: true,
            internet_blocked: Some(FIREWALL.into()),
            legs: Legs {
                local_ms: Some(4.0),
                wireless: true,
                ..Legs::default()
            },
            ..Snapshot::default()
        }
    }

    /// The probe to the router refused while the internet answers.
    fn router_refused() -> Snapshot {
        Snapshot {
            state: "ok".into(),
            has_data: true,
            enrolled: true,
            router_blocked: Some(FIREWALL.into()),
            legs: Legs {
                total_ms: Some(16.0),
                wireless: true,
                ..Legs::default()
            },
            ..Snapshot::default()
        }
    }

    /// Both legs measured.
    fn measured() -> Snapshot {
        Snapshot {
            state: "ok".into(),
            has_data: true,
            enrolled: true,
            index: Some(95),
            legs: Legs {
                local_ms: Some(4.0),
                internet_ms: Some(12.0),
                total_ms: Some(16.0),
                wireless: true,
                ..Legs::default()
            },
            ..Snapshot::default()
        }
    }

    /// Neither refused nor measured: no network, an outage.
    fn nothing() -> Snapshot {
        Snapshot {
            state: "no-route".into(),
            ..Snapshot::default()
        }
    }

    struct Clock {
        w: BlockWatch,
        t: f64,
        saves: usize,
    }

    impl Clock {
        fn new() -> Self {
            Self {
                w: BlockWatch::default(),
                t: 1_000_000.0,
                saves: 0,
            }
        }

        /// Looks every two seconds, as the loop does, for `seconds`.
        fn run(&mut self, seconds: f64, s: &Snapshot) -> Vec<Block> {
            self.run_on(seconds, s, Some(NET))
        }

        fn run_on(&mut self, seconds: f64, s: &Snapshot, net: Option<&str>) -> Vec<Block> {
            let mut out = Vec::new();
            let end = self.t + seconds;
            while self.t < end {
                self.t += 2.0;
                let seen = self.w.observe(self.t, s, net);
                self.saves += usize::from(seen.changed);
                out.extend(seen.show);
            }
            out
        }

        /// The machine asleep, or the loop not looking.
        fn away(&mut self, seconds: f64) {
            self.t += seconds;
        }
    }

    #[test]
    fn a_block_held_fifteen_minutes_is_said_and_only_once() {
        let mut c = Clock::new();
        // A run starts at the first look that sees it.
        assert_eq!(c.run(BLOCKED_AFTER_S, &internet_refused()), []);
        assert_eq!(c.run(2.0, &internet_refused()), [Block::Internet]);
        assert_eq!(c.saves, 1, "what was said is saved");
        // While it stands it is not said again: not that day, not the
        // next, not the one after.
        assert_eq!(c.run(3.0 * 86_400.0, &internet_refused()), []);
        assert_eq!(c.saves, 1, "and nothing is written while it stands");
    }

    #[test]
    fn the_router_block_is_under_the_same_rule() {
        let mut c = Clock::new();
        assert_eq!(c.run(BLOCKED_AFTER_S, &router_refused()), []);
        assert_eq!(c.run(2.0, &router_refused()), [Block::Router]);
        assert_eq!(c.run(3.0 * 86_400.0, &router_refused()), []);
    }

    #[test]
    fn a_block_that_ends_before_fifteen_minutes_is_never_said() {
        let mut c = Clock::new();
        assert_eq!(c.run(BLOCKED_AFTER_S - 60.0, &internet_refused()), []);
        assert_eq!(c.run(60.0, &measured()), []);
        // The next one starts its own fifteen minutes.
        assert_eq!(c.run(BLOCKED_AFTER_S, &internet_refused()), []);
        assert_eq!(c.run(2.0, &internet_refused()), [Block::Internet]);
        assert_eq!(c.saves, 1);
    }

    /// A laptop closed ten minutes into a block and opened an hour later
    /// has not watched it for fifteen.
    #[test]
    fn only_watched_time_counts() {
        let mut c = Clock::new();
        assert_eq!(c.run(600.0, &internet_refused()), []);
        c.away(3600.0);
        assert_eq!(c.run(BLOCKED_AFTER_S, &internet_refused()), []);
        assert_eq!(c.run(2.0, &internet_refused()), [Block::Internet]);
    }

    #[test]
    fn a_seam_the_loop_reports_starts_the_time_again() {
        let mut c = Clock::new();
        assert_eq!(c.run(600.0, &internet_refused()), []);
        c.w.lost_sight();
        assert_eq!(c.run(BLOCKED_AFTER_S, &internet_refused()), []);
        assert_eq!(c.run(2.0, &internet_refused()), [Block::Internet]);
    }

    #[test]
    fn a_pause_starts_the_time_again() {
        let mut c = Clock::new();
        assert_eq!(c.run(600.0, &internet_refused()), []);
        let mut paused = internet_refused();
        paused.paused = true;
        assert_eq!(c.run(1200.0, &paused), [], "nothing is said while paused");
        assert_eq!(c.run(BLOCKED_AFTER_S, &internet_refused()), []);
        assert_eq!(c.run(2.0, &internet_refused()), [Block::Internet]);
    }

    /// The same firewall every morning: a block that was said is the same
    /// block after a night's sleep, however long the night.
    #[test]
    fn a_block_that_was_said_is_the_same_block_after_a_sleep() {
        let mut c = Clock::new();
        assert_eq!(
            c.run(BLOCKED_AFTER_S + 2.0, &internet_refused()),
            [Block::Internet]
        );
        for _ in 0..5 {
            c.away(16.0 * 3600.0);
            assert_eq!(c.run(8.0 * 3600.0, &internet_refused()), []);
        }
        assert_eq!(c.saves, 1);
    }

    /// And after a restart: what was said is read back.
    #[test]
    fn what_was_said_survives_a_restart() {
        let mut c = Clock::new();
        assert_eq!(
            c.run(BLOCKED_AFTER_S + 2.0, &internet_refused()),
            [Block::Internet]
        );
        let saved = c.w.told_json();
        c.w = BlockWatch {
            told: BlockWatch::told_from(&saved),
            ..BlockWatch::default()
        };
        c.away(3.0 * 86_400.0);
        assert_eq!(c.run(3600.0, &internet_refused()), []);
        // The router's block on the same network was never said.
        assert_eq!(c.run(60.0, &measured()), []);
        assert_eq!(
            c.run(BLOCKED_AFTER_S + 2.0, &router_refused()),
            [Block::Router]
        );
    }

    #[test]
    fn a_saved_value_that_cannot_be_read_is_nothing_said() {
        for bad in ["", "{", "null", "[{\"block\":\"wifi\"}]", "42"] {
            assert_eq!(BlockWatch::told_from(bad), [], "{bad}");
        }
    }

    /// Lifted and back within the day, it waits; still standing when the
    /// day is over, it is said, and then stands as any other.
    #[test]
    fn a_block_back_within_a_day_waits_for_the_day_to_be_over() {
        let mut c = Clock::new();
        assert_eq!(
            c.run(BLOCKED_AFTER_S + 2.0, &internet_refused()),
            [Block::Internet]
        );
        let said = c.t;
        assert_eq!(c.run(3600.0, &measured()), [], "allowed: measured again");
        assert_eq!(c.saves, 2, "that it was lifted is saved");
        let left = BLOCKED_AGAIN_AFTER_S - (c.t - said);
        assert_eq!(c.run(left - 2.0, &internet_refused()), []);
        assert_eq!(c.run(4.0, &internet_refused()), [Block::Internet]);
        assert_eq!(c.run(3.0 * 86_400.0, &internet_refused()), []);
        assert_eq!(c.saves, 3);
    }

    /// Lifted, and back a week later: a new block, said after its own
    /// fifteen minutes.
    #[test]
    fn a_block_lifted_and_back_another_day_is_said_again() {
        let mut c = Clock::new();
        assert_eq!(
            c.run(BLOCKED_AFTER_S + 2.0, &internet_refused()),
            [Block::Internet]
        );
        assert_eq!(c.run(3600.0, &measured()), []);
        c.away(7.0 * 86_400.0);
        assert_eq!(c.run(BLOCKED_AFTER_S, &internet_refused()), []);
        assert_eq!(c.run(2.0, &internet_refused()), [Block::Internet]);
    }

    /// The flag going away is not the block lifted: no network and an
    /// outage clear it too. Only the leg measured again ends a block.
    #[test]
    fn only_the_leg_measured_again_ends_a_block() {
        let mut c = Clock::new();
        assert_eq!(
            c.run(BLOCKED_AFTER_S + 2.0, &internet_refused()),
            [Block::Internet]
        );
        assert_eq!(c.run(3600.0, &nothing()), []);
        c.away(7.0 * 86_400.0);
        assert_eq!(c.run(3600.0, &internet_refused()), []);
        assert_eq!(c.saves, 1);
        // The router's leg measured says nothing about the internet's.
        let mut router_only = nothing();
        router_only.state = "ok".into();
        router_only.legs.local_ms = Some(4.0);
        assert_eq!(c.run(3600.0, &router_only), []);
        c.away(7.0 * 86_400.0);
        assert_eq!(c.run(3600.0, &internet_refused()), []);
        assert_eq!(c.saves, 1);
    }

    /// A router that answers no ping still has a whole round trip: the
    /// internet is measured, and its block is over.
    #[test]
    fn the_whole_round_trip_alone_is_the_internet_measured() {
        let mut c = Clock::new();
        assert_eq!(
            c.run(BLOCKED_AFTER_S + 2.0, &internet_refused()),
            [Block::Internet]
        );
        let mut silent_router = measured();
        silent_router.legs.local_ms = None;
        silent_router.legs.internet_ms = None;
        assert_eq!(c.run(60.0, &silent_router), []);
        assert_eq!(c.saves, 2);
    }

    #[test]
    fn each_network_is_told_for_itself() {
        let mut c = Clock::new();
        assert_eq!(
            c.run(BLOCKED_AFTER_S + 2.0, &internet_refused()),
            [Block::Internet]
        );
        // Another network starts its own fifteen minutes.
        assert_eq!(
            c.run_on(BLOCKED_AFTER_S, &internet_refused(), Some("net-b")),
            []
        );
        assert_eq!(
            c.run_on(2.0, &internet_refused(), Some("net-b")),
            [Block::Internet]
        );
        // Back on the first, where it was said and still stands.
        assert_eq!(c.run(3600.0, &internet_refused()), []);
        // Measured on the second does not lift the first's.
        assert_eq!(c.run_on(60.0, &measured(), Some("net-b")), []);
        c.away(7.0 * 86_400.0);
        assert_eq!(c.run(3600.0, &internet_refused()), []);
    }

    /// Ten minutes on one network and ten on another is not fifteen on
    /// either.
    #[test]
    fn a_move_between_networks_starts_the_time_again() {
        let mut c = Clock::new();
        assert_eq!(c.run(600.0, &internet_refused()), []);
        assert_eq!(c.run_on(600.0, &internet_refused(), Some("net-b")), []);
        assert_eq!(c.run(600.0, &internet_refused()), []);
    }

    /// A block is this computer's whether or not its network can be
    /// named: with no fingerprint it is still said, once.
    #[test]
    fn a_block_on_a_network_with_no_fingerprint_is_still_said_once() {
        let mut c = Clock::new();
        assert_eq!(c.run_on(BLOCKED_AFTER_S, &router_refused(), None), []);
        assert_eq!(c.run_on(2.0, &router_refused(), None), [Block::Router]);
        assert_eq!(c.run_on(3.0 * 86_400.0, &router_refused(), None), []);
    }

    /// The wall clock set back does not make a day pass.
    #[test]
    fn a_clock_set_back_says_nothing_again() {
        let mut c = Clock::new();
        assert_eq!(
            c.run(BLOCKED_AFTER_S + 2.0, &internet_refused()),
            [Block::Internet]
        );
        assert_eq!(c.run(60.0, &measured()), []);
        c.t -= 30.0 * 86_400.0;
        assert_eq!(c.run(3600.0, &internet_refused()), []);
    }

    #[test]
    fn only_the_newest_answers_are_kept() {
        let mut c = Clock::new();
        for i in 0..BLOCKS_KEPT + 6 {
            let net = format!("net-{i}");
            assert_eq!(
                c.run_on(BLOCKED_AFTER_S + 2.0, &internet_refused(), Some(&net)),
                [Block::Internet],
                "{net}"
            );
        }
        assert_eq!(c.w.told.len(), BLOCKS_KEPT);
        assert!(c.w.told.iter().all(|t| t.network != "net-0"));
        assert!(
            c.w.told
                .iter()
                .any(|t| t.network == format!("net-{}", BLOCKS_KEPT + 5))
        );
    }

    /// The words: the router's are the ones the refusal has always had,
    /// the internet's name what is lost and where to allow it.
    #[test]
    fn each_block_has_its_notice() {
        for mac in [false, true] {
            assert_eq!(
                Block::Router.notice(mac),
                crate::tray::router_refused_notice(mac)
            );
            let (title, body) = Block::Internet.notice(mac);
            assert_eq!(title, "Can't measure your internet");
            assert_eq!(
                body,
                "Something on this computer, usually a firewall, blocks the probes to the internet, so no score is given. Allow this app there."
            );
        }
    }
}
