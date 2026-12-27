//! The `trace` module's rules (`trace@1`, since 2026-12-13), so that a
//! route change seen in the round trip says which way it moved: the path
//! to the pool's Cloudflare anchor and its Google target, every
//! `every_min` minutes on a server-mode probe, kept and sent only
//! when it differs from the last one kept for that target, or six hours
//! after it. The loop (`Daemon::maybe_trace_run`, `Daemon::poll_trace_run`)
//! decides when a trace may run; this file says what one keeps.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use hopsense_core::pathtrace::{TraceFailure, TraceResult, differs};
use hopsense_core::store::Store;
use hopsense_core::wire::{ModuleRecord, Modules, Network, TraceCfg, TraceHop};
use serde::{Deserialize, Serialize};

use crate::deps::TraceTicket;

/// A kept trace is sent again, unchanged, this long after the last one:
/// what says the path held while nothing was sent.
pub(crate) const REFRESH_S: i64 = 6 * 3600;
/// The identifier the first target's socket asks for; the second asks for
/// the next. Fixed, so every trace to a target is one flow to a router
/// that spreads flows across links.
pub(crate) const IDENT_BASE: u16 = 0x4854;

/// The trace module's settings when the sink switched it on. Whether this
/// machine may run it at all (server mode) is the loop's question.
pub(crate) fn trace_wanted(modules: &Modules) -> Option<&TraceCfg> {
    modules
        .trace
        .as_ref()
        .filter(|c| c.enabled && !c.targets.is_empty())
}

/// The store's meta key for the last trace kept to `target`.
pub(crate) fn meta_key(target: &str) -> String {
    // From parts: a dotted literal reads as a host to the egress gate.
    ["modules", "trace", "kept", target].join(".")
}

/// The last trace kept to one target: what the next is compared with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Kept {
    pub ts: i64,
    pub fingerprint: String,
    pub dest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub reached: bool,
    pub hops: Vec<TraceHop>,
}

impl Kept {
    pub fn load(store: &Store, target: &str) -> Option<Kept> {
        let raw = store.meta_get(&meta_key(target)).ok().flatten()?;
        serde_json::from_str(&raw).ok()
    }

    /// Saved without moving the store's generation: nothing reads it
    /// through the cache, and a write every kept trace must not empty it.
    pub fn save(&self, store: &Store, target: &str) {
        if let Ok(json) = serde_json::to_string(self) {
            let _ = store.meta_set_quiet(&meta_key(target), &json);
        }
    }

    pub fn of(rec: &ModuleRecord) -> Kept {
        Kept {
            ts: rec.ts,
            fingerprint: rec.network.fingerprint.clone(),
            dest: rec.dest.clone().unwrap_or_default(),
            failure: rec.failure.clone(),
            reached: rec.reached.unwrap_or(false),
            hops: rec.hops.clone().unwrap_or_default(),
        }
    }
}

/// One target's trace as it finished.
#[derive(Clone, Debug, PartialEq)]
pub struct TracePart {
    pub target: String,
    pub dest: IpAddr,
    /// When it started, on the wall clock: its record's `ts`.
    pub started: f64,
    pub result: TraceResult,
}

/// What one trace job is: a named target, the address the pool probes it
/// at, and the identifier its socket asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct TraceJob {
    pub target: String,
    pub dest: IpAddr,
    pub ident: u16,
}

/// The record a finished trace keeps, or `None` when it keeps nothing: the
/// same path (or the same failure) as the one kept, on the same network to
/// the same address, within [`REFRESH_S`] of it. A trace that was stopped
/// keeps nothing: it is not a path, and the next one is ten minutes away.
/// `ts` is the trace's start, at least a second after `after` (the
/// sink keeps one module result per machine, kind and second).
pub(crate) fn record_of(
    part: &TracePart,
    network: &Network,
    after: Option<i64>,
    kept: Option<&Kept>,
) -> Option<ModuleRecord> {
    let r = &part.result;
    if r.failure == Some(TraceFailure::Stopped) {
        return None;
    }
    let ts = (part.started as i64).max(after.map_or(i64::MIN, |t| t + 1));
    let dest = part.dest.to_string();
    let failure = r.failure.map(|f| f.word().to_string());
    let same_place = kept.filter(|k| k.fingerprint == network.fingerprint && k.dest == dest);
    let fresh = |k: &Kept| ts - k.ts < REFRESH_S;
    let (changed, at) = match (same_place, &failure) {
        // The same failure as the one kept, lately: nothing new.
        (Some(k), Some(f)) if k.failure.as_ref() == Some(f) && fresh(k) => return None,
        (Some(k), None) if k.failure.is_none() => {
            match differs(&k.hops, k.reached, &r.hops, r.reached) {
                None if fresh(k) => return None,
                None => (Some(false), None),
                Some(d) => (Some(true), d.ttl),
            }
        }
        // Nothing to compare it with: a baseline.
        _ => (None, None),
    };
    let ok = failure.is_none();
    Some(ModuleRecord {
        kind_tag: "module".into(),
        kind: "trace".into(),
        ts,
        ok,
        target: part.target.clone(),
        network: network.clone(),
        direction: None,
        streams: None,
        seconds: None,
        mbps: None,
        bytes: None,
        retrans_pct: None,
        rtt_ms: None,
        ooo_pct: None,
        dest: Some(dest),
        reached: ok.then_some(r.reached),
        hops: ok.then(|| r.hops.clone()),
        changed,
        changed_ttl: at.as_ref().map(|(ttl, _)| *ttl),
        changed_from: at.map(|(_, from)| from),
        failure,
        vpn: None,
        band_mhz: None,
        once: None,
        lag: None,
    })
}

/// A kept trace as its log line says it: no address, no network.
pub(crate) fn said(rec: &ModuleRecord) -> String {
    let what = match (&rec.failure, rec.changed, rec.changed_ttl) {
        (Some(f), ..) => format!("failed ({f})"),
        (None, Some(true), Some(ttl)) => format!("changed at hop {ttl}"),
        (None, Some(true), None) => "changed".to_string(),
        (None, Some(false), _) => "unchanged, kept again".to_string(),
        (None, None, _) => "first on this network".to_string(),
    };
    let hops = rec.hops.as_ref().map_or(0, Vec::len);
    let reached = if rec.reached == Some(true) {
        "reached"
    } else {
        "not reached"
    };
    if rec.failure.is_some() {
        format!("trace to {}: {what}", rec.target)
    } else {
        format!("trace to {}: {hops} hop(s), {reached}, {what}", rec.target)
    }
}

/// A trace in flight.
pub(crate) struct Running {
    pub ticket: TraceTicket,
    pub stop: Arc<AtomicBool>,
    pub started: f64,
    pub fingerprint: String,
    pub network: Network,
    pub last_ts: Option<i64>,
    pub stopped_by: Option<&'static str>,
    /// The targets this trace confirms: a change it finds again is kept.
    pub confirming: Vec<String>,
}

/// What the loop keeps for the trace module between ticks.
#[derive(Default)]
pub(crate) struct State {
    /// When the last trace started or was skipped, on the wall clock; 0
    /// for never. Not kept across a restart: the awake guard holds the
    /// first one ten minutes anyway.
    pub last_run: f64,
    pub running: Option<Running>,
    /// The targets whose path differed from the one kept and are traced
    /// again before the change is kept, and when.
    pub confirm: Vec<String>,
    pub confirm_at: Option<f64>,
}

/// How long after a trace that found a different path it is traced again
/// to confirm it: one trace that heard nothing past the first hop while
/// the line answered every echo (this laptop, 2026-12-13) would otherwise
/// be kept as a change, and the next good one as a change back.
pub(crate) const CONFIRM_AFTER_S: f64 = 30.0;

/// Whether a record is a change, which is kept only once a second trace
/// finds it too.
pub(crate) fn needs_confirming(rec: &ModuleRecord) -> bool {
    rec.changed == Some(true)
}

impl State {
    pub fn stop(&mut self, guard: &'static str) {
        if let Some(run) = self.running.as_mut() {
            if run.stopped_by.is_none() {
                log::debug!("trace stopped: {guard}");
                run.stopped_by = Some(guard);
            }
            run.stop.store(true, Ordering::Relaxed);
        }
    }

    pub fn carry_across_step(&mut self, step_s: f64) {
        if self.last_run != 0.0 && self.last_run.is_finite() {
            self.last_run += step_s;
        }
        if let Some(run) = self.running.as_mut() {
            run.started += step_s;
        }
        if let Some(t) = self.confirm_at.as_mut() {
            *t += step_s;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(fp: &str) -> Network {
        serde_json::from_str(&format!(r#"{{"fingerprint":"{fp}","kind":"private"}}"#)).unwrap()
    }

    fn hop(ttl: u8, addr: Option<&str>) -> TraceHop {
        TraceHop {
            ttl,
            addr: addr.map(str::to_string),
            ms: addr.map(|_| 1.5),
            others: vec![],
        }
    }

    fn path(third: &str) -> Vec<TraceHop> {
        vec![
            hop(1, Some("203.0.113.1")),
            hop(2, None),
            hop(3, Some(third)),
            hop(4, Some("192.0.2.9")),
        ]
    }

    fn part(started: f64, hops: Vec<TraceHop>, failure: Option<TraceFailure>) -> TracePart {
        TracePart {
            target: "cloudflare".into(),
            dest: "192.0.2.9".parse().unwrap(),
            started,
            result: TraceResult {
                reached: failure.is_none(),
                hops: if failure.is_none() { hops } else { vec![] },
                failure,
            },
        }
    }

    const FP: &str = "3f9a1c0e7b2d4a61";

    #[test]
    fn the_first_trace_is_kept_as_a_baseline_and_the_same_path_is_not_kept_again_for_six_hours() {
        let n = network(FP);
        let first = record_of(&part(1000.4, path("198.51.100.2"), None), &n, None, None).unwrap();
        assert_eq!(first.ts, 1000);
        assert_eq!((first.kind.as_str(), first.ok), ("trace", true));
        assert_eq!(first.changed, None, "nothing to compare with");
        assert_eq!(first.dest.as_deref(), Some("192.0.2.9"));
        assert_eq!(first.reached, Some(true));
        assert_eq!(first.hops.as_ref().unwrap().len(), 4);
        let kept = Kept::of(&first);
        // Ten minutes on, the same path: nothing.
        assert_eq!(
            record_of(
                &part(1600.0, path("198.51.100.2"), None),
                &n,
                None,
                Some(&kept)
            ),
            None
        );
        // A hop silent this time is the same path.
        let mut quiet = path("198.51.100.2");
        quiet[0].addr = None;
        assert_eq!(
            record_of(&part(2200.0, quiet, None), &n, None, Some(&kept)),
            None
        );
        // Six hours on, kept again, unchanged.
        let again = record_of(
            &part(1000.0 + 6.0 * 3600.0, path("198.51.100.2"), None),
            &n,
            None,
            Some(&kept),
        )
        .unwrap();
        assert_eq!(again.changed, Some(false));
        assert_eq!(again.changed_ttl, None);
    }

    #[test]
    fn a_path_that_moved_is_kept_with_the_hop_it_moved_at_and_the_address_it_had() {
        let n = network(FP);
        let kept = Kept::of(
            &record_of(&part(1000.0, path("198.51.100.2"), None), &n, None, None).unwrap(),
        );
        let moved = record_of(
            &part(1600.0, path("198.51.100.77"), None),
            &n,
            None,
            Some(&kept),
        )
        .unwrap();
        assert_eq!(moved.changed, Some(true));
        assert_eq!(moved.changed_ttl, Some(3));
        assert_eq!(moved.changed_from.as_deref(), Some("198.51.100.2"));
        let line = serde_json::to_string(&moved).unwrap();
        for absent in ["direction", "streams", "mbps", "bytes", "\"seconds\""] {
            assert!(!line.contains(absent), "{line}");
        }
        assert!(
            line.contains(r#""hops":[{"ttl":1,"addr":"203.0.113.1","ms":1.5},{"ttl":2},"#),
            "{line}"
        );
    }

    #[test]
    fn another_network_or_address_is_a_new_baseline_not_a_change() {
        let kept = Kept::of(
            &record_of(
                &part(1000.0, path("198.51.100.2"), None),
                &network(FP),
                None,
                None,
            )
            .unwrap(),
        );
        let other = record_of(
            &part(1600.0, path("198.51.100.77"), None),
            &network("0000aaaa1111bbbb"),
            None,
            Some(&kept),
        )
        .unwrap();
        assert_eq!(other.changed, None);
        let mut p = part(1600.0, path("198.51.100.77"), None);
        p.dest = "192.0.2.10".parse().unwrap();
        assert_eq!(
            record_of(&p, &network(FP), None, Some(&kept))
                .unwrap()
                .changed,
            None
        );
    }

    #[test]
    fn a_failure_is_kept_once_a_stop_never_and_stamps_are_a_second_apart() {
        let n = network(FP);
        let refused = record_of(
            &part(1000.0, vec![], Some(TraceFailure::Refused)),
            &n,
            None,
            None,
        )
        .unwrap();
        assert!(!refused.ok);
        assert_eq!(refused.failure.as_deref(), Some("refused"));
        assert_eq!(
            (refused.hops.as_ref(), refused.reached, refused.changed),
            (None, None, None)
        );
        let kept = Kept::of(&refused);
        assert_eq!(
            record_of(
                &part(1600.0, vec![], Some(TraceFailure::Refused)),
                &n,
                None,
                Some(&kept)
            ),
            None
        );
        // It works again: a baseline.
        let back = record_of(
            &part(2200.0, path("198.51.100.2"), None),
            &n,
            None,
            Some(&kept),
        )
        .unwrap();
        assert!(back.ok && back.changed.is_none());
        assert_eq!(
            record_of(
                &part(2200.0, vec![], Some(TraceFailure::Stopped)),
                &n,
                None,
                None
            ),
            None
        );
        assert_eq!(
            record_of(&part(1000.2, path("x"), None), &n, Some(1000), None)
                .unwrap()
                .ts,
            1001
        );
    }

    #[test]
    fn a_kept_trace_round_trips_through_the_store_and_its_line_names_no_address() {
        let store = Store::open_in_memory().unwrap();
        let rec = record_of(
            &part(1000.0, path("198.51.100.2"), None),
            &network(FP),
            None,
            None,
        )
        .unwrap();
        Kept::of(&rec).save(&store, "cloudflare");
        assert_eq!(Kept::load(&store, "cloudflare"), Some(Kept::of(&rec)));
        assert_eq!(Kept::load(&store, "google"), None);
        let line = said(&rec);
        assert_eq!(
            line,
            "trace to cloudflare: 4 hop(s), reached, first on this network"
        );
        for secret in ["203.0.113", "198.51", "192.0.2", FP] {
            assert!(!line.contains(secret));
        }
    }
}
