//! Loop tests with fakes: a fake clock, a fake prober that feeds scripted
//! samples, an in-process fake sink. No sleep, no network. Each test is
//! named after the bug it would catch.

use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use hopsense_core::away::{self, Departure};
use hopsense_core::bench::Kind;
use hopsense_core::content::ContentResult;
use hopsense_core::identity::Identity;
use hopsense_core::wifi::LinkInfo;
use hopsense_core::wire::{AgentVersion, InstrumentCfg, ProbeConfig, UploadLimits, WireError};

use super::*;
use crate::deps::Clock;
use crate::deps::fakes::{
    FakeCapacity, FakeClock, FakeContent, FakeNet, FakeNotifier, FakeProber, FakeSink, FakeTrace,
    FakeUpload,
};
use hopsense_core::probe::dns_check::{Asked, Check, Reply};

mod apps;
mod asked_update;
mod blame_tails;
mod blocked_notice;
mod capacity;
mod connecting;
mod core_gaps;
mod dashboard;
mod dns_server;
mod footprint;
mod internet_refused;
mod kicks;
mod leaving;
mod link_seams;
mod loop_clock_steps;
mod minute_index;
mod moving;
mod no_account_update;
mod now_on;
mod own_line_kept;
mod paired;
mod peak;
mod same_band;
mod server_speed;
// The loop takes a terminal's update request where it installs: macOS and
// Linux (`UPDATE_ASKS`).
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod terminal_update;
mod trace;
mod tray_icon;
mod tunnel_in_window;
mod withdrawn;

mod hour_cache;
mod no_route;
mod part_unreachable;
mod yield_gate;

struct Harness {
    _dir: tempfile::TempDir,
    clock: Rc<FakeClock>,
    net: Rc<FakeNet>,
    prober: Rc<FakeProber>,
    sink: Arc<FakeSink>,
    /// The sink at any other address (a move), and every address asked for.
    moved: Arc<FakeSink>,
    sink_urls: Rc<std::cell::RefCell<Vec<String>>>,
    content: Rc<FakeContent>,
    capacity: Rc<FakeCapacity>,
    trace: Rc<FakeTrace>,
    upload: Rc<FakeUpload>,
    notifier: Rc<FakeNotifier>,
    shared: Arc<Shared>,
    d: Daemon,
}

const T0: f64 = 1_000_000.0 + 40.0; // deliberately not on a minute boundary
/// A record timestamp from just before T0: the queue prune drops lines older
/// than the retention window, so test lines must look recent.
const TS: i64 = 1_000_000 - 10;

fn harness_with(enrolled: bool, t0: f64, prepare: impl FnOnce(&Store)) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let mut id = Identity::load_or_create(dir.path()).unwrap();
    if enrolled {
        id.set_enrolment("d_test", "http://127.0.0.1:1").unwrap();
    }
    {
        let store = Store::open(&dir.path().join("history.db")).unwrap();
        prepare(&store);
    }
    let clock = FakeClock::new(t0);
    let net = FakeNet::new();
    let prober = FakeProber::new();
    let sink = FakeSink::new(clock.clone());
    let moved = FakeSink::new(clock.clone());
    let sink_urls = Rc::new(std::cell::RefCell::new(Vec::new()));
    let content = FakeContent::new(clock.clone());
    let capacity = FakeCapacity::new(clock.clone());
    let trace = FakeTrace::new(clock.clone());
    let upload = FakeUpload::new();
    let notifier = FakeNotifier::new();
    let shared = Shared::new();
    let deps = Deps {
        clock: clock.clone(),
        net: net.clone(),
        prober: prober.clone(),
        sink: if enrolled { Some(sink.clone()) } else { None },
        content: content.clone(),
        capacity: capacity.clone(),
        trace: trace.clone(),
        server_mode: false,
        upload: upload.clone(),
        feed: None,
        notifier: notifier.clone(),
        sink_for: {
            let (moved, urls) = (moved.clone(), sink_urls.clone());
            Rc::new(move |url: &str| -> Arc<dyn crate::deps::Sink> {
                urls.borrow_mut().push(url.to_string());
                moved.clone()
            })
        },
    };
    let d = Daemon::with_deps(
        AgentConfig::default(),
        dir.path(),
        Arc::new(AtomicBool::new(true)),
        deps,
        shared.clone(),
    )
    .unwrap();
    Harness {
        _dir: dir,
        clock,
        net,
        prober,
        sink,
        moved,
        sink_urls,
        content,
        capacity,
        trace,
        upload,
        notifier,
        shared,
        d,
    }
}

fn harness(enrolled: bool) -> Harness {
    let mut h = harness_with(enrolled, T0, |_| {});
    h.d.start();
    h
}

impl Harness {
    fn now(&self) -> f64 {
        self.clock.now()
    }

    /// Advance in half-second ticks, feeding every instrument through `feed`
    /// before each tick: `feed(key) -> Option<rtt>`.
    fn run_for(&mut self, seconds: f64, feed: impl Fn(&str) -> Option<f64>) {
        let steps = (seconds / TICK_S).round() as usize;
        for _ in 0..steps {
            self.clock.advance(TICK_S);
            let t = self.now();
            for key in self.prober.keys() {
                self.prober.feed(&key, t, feed(&key));
            }
            self.d.tick(t);
        }
    }

    /// Like [`Harness::run_for`] with the details window open: it marks
    /// `panel-open` at each of its two-second refreshes, as the panel does,
    /// so `recent.json` is rewritten every five seconds.
    fn run_with_window_open<F: Fn(&str) -> Option<f64> + Copy>(&mut self, seconds: f64, feed: F) {
        let mark = self
            .d
            .state_dir
            .join(hopsense_core::recent::PANEL_OPEN_FILE);
        let mut left = seconds;
        while left > 0.0 {
            std::fs::write(&mark, format!("{}", self.now())).unwrap();
            let step = left.min(2.0);
            self.run_for(step, feed);
            left -= step;
        }
    }

    /// Like [`Harness::run_for`], in steps of `step` seconds rather than
    /// the loop's tick: for a test that only needs hours of calm to pass.
    /// The step stays below every gap the daemon reads as a seam or a
    /// return (`away::RESUME_AFTER_S`, `leg::UNWATCHED_AFTER_S`), so the
    /// hours are still watched hours. Six hours at the 0.5 s tick was
    /// 43,200 ticks and ~10,800 `live.json` writes; the Windows CI suite
    /// spent most of its six minutes in the one test that did it
    /// (2026-09-13).
    fn run_calm_for(&mut self, seconds: f64, step: f64, feed: impl Fn(&str) -> Option<f64>) {
        let seam = f64::min(away::RESUME_AFTER_S, hopsense_core::leg::UNWATCHED_AFTER_S);
        assert!(step < seam, "a {step} s step would be a seam, not calm");
        let steps = (seconds / step).round() as usize;
        for _ in 0..steps {
            self.clock.advance(step);
            let t = self.now();
            for key in self.prober.keys() {
                self.prober.feed(&key, t, feed(&key));
            }
            self.d.tick(t);
        }
    }

    /// Like [`Harness::run_for`], but `silent` is fed nothing at all —
    /// not a loss, no sample. That is the shape of an instrument whose
    /// sends the kernel refuses: it never asked, so it never learns.
    fn run_for_except(&mut self, seconds: f64, silent: &str, feed: impl Fn(&str) -> Option<f64>) {
        let steps = (seconds / TICK_S).round() as usize;
        for _ in 0..steps {
            self.clock.advance(TICK_S);
            let t = self.now();
            for key in self.prober.keys() {
                if key == silent {
                    continue;
                }
                self.prober.feed(&key, t, feed(&key));
            }
            self.d.tick(t);
        }
    }

    fn rows(&self) -> usize {
        self.d.store.minutes_since(0).unwrap().len()
    }

    fn events(&self) -> Vec<hopsense_core::store::Event> {
        self.d.store.events(1e9, 100, self.now()).unwrap()
    }

    fn queued_lines(&self) -> Vec<String> {
        self.d
            .store
            .queue_peek(10_000)
            .unwrap()
            .into_iter()
            .map(|(_, l)| l)
            .collect()
    }

    /// Every line that reached the sink, which is the wire itself: an
    /// enrolled agent's queue is drained as fast as it is filled.
    fn uploaded_lines(&self) -> Vec<String> {
        self.sink
            .requests()
            .iter()
            .flat_map(|r| r.lines.clone())
            .collect()
    }

    fn minute_lines(&self) -> Vec<String> {
        self.uploaded_lines()
            .into_iter()
            .filter(|l| l.contains("\"type\":\"minute\""))
            .collect()
    }

    fn tests_recorded(&self) -> usize {
        self.queued_lines()
            .iter()
            .filter(|l| l.starts_with("{\"type\":\"test\""))
            .count()
    }

    /// The machine goes away for `seconds` and comes back: the clock jumps,
    /// nothing fed a sample in between, and the next tick is the first one
    /// on the far side of the hole. Exactly what a resume looks like from
    /// inside the loop.
    fn away_for(&mut self, seconds: f64) {
        self.clock.advance(seconds);
        let t = self.now();
        self.d.tick(t);
    }

    /// A departure the platform announced, as the gasp's thread would leave
    /// it for the loop.
    fn announce(&mut self, why: hopsense_core::away::Departure) {
        self.d
            .departures
            .lock()
            .unwrap()
            .push(hopsense_core::away::Departed {
                at: self.now(),
                why,
            });
    }

    fn away_events(&self) -> Vec<hopsense_core::store::Event> {
        self.events()
            .into_iter()
            .filter(|e| e.kind == "away")
            .collect()
    }

    fn away_lines(&self) -> Vec<String> {
        self.queued_lines()
            .into_iter()
            .filter(|l| l.contains("\"kind\":\"away\""))
            .collect()
    }
}

fn wifi_link(bssid: &str, tx: f64) -> LinkInfo {
    LinkInfo {
        bssid: Some(bssid.into()),
        ssid: None,
        ap_changes: None,
        rssi_dbm: Some(-58),
        noise_dbm: None,
        freq_mhz: Some(5180),
        width_mhz: Some(80),
        tx_mbps: Some(tx),
        rx_mbps: Some(tx),
        phy: Some("ax".into()),
        quality: None,
        source: "test",
    }
}

fn replies(_key: &str) -> Option<f64> {
    Some(8.0)
}

/// This machine's own traffic for `seconds`: 8 MB/s, above the busy floor
/// even once a 200 Mbps check has raised it to a tenth of the line.
fn busy(h: &mut Harness, seconds: f64) {
    for _ in 0..(seconds * 2.0) as usize {
        h.net.add_bytes(4_000_000, 100_000);
        h.run_for(0.5, replies);
    }
}

/// The tray's hour draws the round trip, the figure on the line above it
/// (2026-10-13): each block is its bucket's highest minute median, never
/// the minute's Lag. Replies that alternate put the Lag (p75 plus 1.5
/// times the jitter) well above the median, so the two cannot agree by
/// chance.
#[test]
fn the_hours_blocks_are_the_round_trip_the_line_above_them_says() {
    let mut h = harness(true);
    h.d.start();
    let n = std::cell::Cell::new(0u32);
    h.run_for(200.0, |_| {
        n.set(n.get() + 1);
        Some(if n.get() % 2 == 0 { 8.0 } else { 30.0 })
    });
    let rows = h.d.store.minutes_since(0).unwrap();
    assert!(rows.len() >= 2, "{} minutes", rows.len());
    let newest = rows.last().unwrap();
    let (p50, lag) = (newest.internet.p50.unwrap(), newest.lag().unwrap());
    assert!(lag > p50 + 5.0, "a Lag of {lag} against a median of {p50}");
    let highest = |v: Vec<f64>| v.into_iter().fold(f64::MIN, f64::max);
    let snap = h.shared.snapshot();
    assert_eq!(
        highest(snap.hour.iter().filter_map(|b| b.worst_ms).collect()),
        highest(rows.iter().filter_map(|r| r.internet.p50).collect())
    );
}

/// The hour's caption words the outages when there are any, and dated
/// them with the first event of either kind: a drop before an outage read
/// "one outage at" the drop's time.
#[test]
fn the_hours_caption_dates_an_outage_by_the_outage_not_an_earlier_drop() {
    let mut h = harness(true);
    h.run_for(5.0, replies);
    let now = h.now() as i64;
    let (drop_at, outage_at) = (now - 40 * 60, now - 15 * 60);
    let store = &h.d.store;
    let id = store
        .open_event(drop_at, "disruption", "minor", "wan", "")
        .unwrap();
    store.close_event(id, drop_at + 3).unwrap();
    let id = store
        .open_event(outage_at, "outage", "major", "wan", "")
        .unwrap();
    store.close_event(id, outage_at + 90).unwrap();
    h.run_for(LIVE_EVERY_S, replies);
    let snap = h.shared.snapshot();
    assert_eq!((snap.hour_drops, snap.hour_outages), (1, 1));
    assert_eq!(snap.hour_first_event, Some(outage_at as f64));
    let (_, caption) = crate::tray::spark_lines(&snap);
    let at = crate::tray::verdict::clock(outage_at as f64, snap.tz_offset_s);
    assert_eq!(caption, format!("last hour \u{b7} one outage at {at}"));

    // Only drops: the first drop's time.
    let mut h = harness(true);
    h.run_for(5.0, replies);
    let now = h.now() as i64;
    for at in [now - 40 * 60, now - 15 * 60] {
        let id =
            h.d.store
                .open_event(at, "disruption", "minor", "wan", "")
                .unwrap();
        h.d.store.close_event(id, at + 3).unwrap();
    }
    h.run_for(LIVE_EVERY_S, replies);
    assert_eq!(
        h.shared.snapshot().hour_first_event,
        Some((now - 40 * 60) as f64)
    );
}

// ------------------------------------------------------------- minutes

#[test]
fn drain_source_keys_follow_samples_when_instruments_are_reordered() {
    let mut h = harness(false);
    h.run_for(20.0, |_| Some(10.0));
    assert!(h.d.seated_keys().len() >= 2);
    h.d.internet.reverse();
    for (i, instrument) in h.d.internet.iter_mut().enumerate() {
        let mut series = instrument.series.lock().unwrap();
        series.clear();
        series.add(h.clock.now(), Some(10.0 + i as f64), false);
    }
    let keys = h.d.seated_keys();
    let lists = h.d.seated_lists(60.0, h.now());
    for (key, samples) in keys.iter().zip(lists) {
        let index = h.d.internet.iter().position(|i| &i.cfg.key == key).unwrap();
        assert_eq!(samples[0].rtt, Some(10.0 + index as f64));
    }
}

#[test]
fn first_flush_is_one_full_minute_after_start() {
    let mut h = harness(false);
    // T0 = 1_000_040 is 20 s past 1_000_020, so the first whole wall-clock
    // minute is [1_000_080, 1_000_140), closing at T0 + 100 s (DIAGR-3).
    h.run_for(99.5, replies);
    assert_eq!(
        h.rows(),
        0,
        "no row before the first whole wall-clock minute closes"
    );
    h.run_for(0.5, replies);
    assert_eq!(h.rows(), 1);
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert_eq!(row.ts, 1_000_080);
    assert!(
        row.local.count >= 110,
        "a full window of gateway samples, got {}",
        row.local.count
    );
    assert!(row.internet.count > 0);
    assert_eq!(row.internet.loss, Some(0.0));
    assert_eq!(
        row.tz_offset_s,
        Some(19800),
        "the device's zone rides on the row"
    );
}

#[test]
fn empty_window_makes_no_row_in_the_loop() {
    let mut h = harness(false);
    h.run_for(165.0, |_| None); // losses are samples: still a row
    assert_eq!(h.rows(), 2);
    let mut quiet = harness(false);
    for _ in 0..250 {
        quiet.clock.advance(TICK_S);
        let t = quiet.now();
        quiet.d.tick(t); // nothing fed at all
    }
    assert_eq!(quiet.rows(), 0, "no samples on any leg means no minute row");
}

// -------------------------------------------------------------- uploads

#[test]
fn uploads_oldest_first() {
    let mut h = harness_with(true, T0, |s| {
        s.queue_push(TS + 3, "c").unwrap();
        s.queue_push(TS + 1, "a").unwrap();
        s.queue_push(TS + 2, "b").unwrap();
    });
    h.d.start();
    h.run_for(0.5, replies);
    let reqs = h.sink.requests();
    assert_eq!(reqs.len(), 1);
    // Queue order is insertion order (the id), which is the order the
    // records were produced — oldest first for the sink.
    assert_eq!(reqs[0].lines, vec!["c", "a", "b"]);
    assert_eq!(reqs[0].device_id, "d_test");
    drop(reqs);
    assert_eq!(
        h.d.store.queue_len().unwrap(),
        0,
        "accepted lines are acked"
    );
}

/// What a person's computer advertises: `peak@1` everywhere, and `kicks@1`
/// on Linux.
pub(crate) fn local_modules() -> &'static [&'static str] {
    if cfg!(target_os = "linux") {
        &["peak@1", "kicks@1"]
    } else {
        &["peak@1"]
    }
}

#[test]
fn probe_config_version_is_echoed() {
    let cfg = ProbeConfig {
        version: 7,
        ..ProbeConfig::default()
    };
    let json = serde_json::to_string(&cfg).unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &json).unwrap();
        s.meta_set(META_PROBE_CONFIG_AGENT, &probe_config_agent_key(false))
            .unwrap();
        s.queue_push(TS, "x").unwrap();
    });
    h.d.start();
    assert_eq!(h.d.probe_config.version, 7);
    h.run_for(0.5, replies);
    assert_eq!(h.sink.requests()[0].probe_config_version, 7);
    assert_eq!(h.sink.requests()[0].agent_version, AGENT_VERSION);
}

// ------------------------------------------ a configuration across upgrades

/// A tenant's configuration as a sink serves it to one agent: with
/// the observed QUIC entry, or without it as an older agent was served it.
fn served_v8(with_quic: bool) -> ProbeConfig {
    let mut cfg = config_v(8, "198.51.100.9", false);
    if with_quic {
        cfg.internet.push(InstrumentCfg {
            key: "quic-anchor".into(),
            kind: Kind::Quic,
            target: "198.51.100.9".into(),
            port: Some(443),
            sni: Some("anchor.example".into()),
            path: None,
            observed: true,
        });
    }
    cfg
}

/// 2026-09-15: two machines upgraded to 0.1.16 still held v8 as the
/// sink had served it to their older agents, without its QUIC, DNS and
/// HTTP entries, because the sink sends a configuration only when its
/// version is above the one an upload reports. A configuration kept from
/// another agent version is reported as 0 until the sink serves it again,
/// and the one it serves is taken at the same version.
#[test]
fn a_configuration_kept_across_an_upgrade_is_asked_for_again_and_taken_at_the_same_version() {
    let kept = serde_json::to_string(&served_v8(false)).unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &kept).unwrap();
        s.meta_set(META_PROBE_CONFIG_AGENT, "0.1.12").unwrap();
        s.queue_push(TS, "x").unwrap();
    });
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(served_v8(true));
    h.sink.push(Ok(resp));
    h.d.start();
    assert_eq!(h.d.probe_config.version, 8);
    assert!(!h.prober.keys().contains(&"quic-anchor".to_string()));
    h.run_for(0.5, replies);
    assert_eq!(h.sink.requests()[0].probe_config_version, 0, "asks again");
    assert!(
        h.prober.keys().contains(&"quic-anchor".to_string()),
        "the entry the older agent was spared now runs: {:?}",
        h.prober.keys()
    );
    assert_eq!(
        h.d.store
            .meta_get(META_PROBE_CONFIG_AGENT)
            .unwrap()
            .as_deref(),
        Some(probe_config_agent_key(false).as_str())
    );
    let stored: ProbeConfig =
        serde_json::from_str(&h.d.store.meta_get(META_PROBE_CONFIG).unwrap().unwrap()).unwrap();
    assert_eq!(stored, served_v8(true));
    // Confirmed: the next upload reports the version, and the same version
    // sent again changes nothing.
    h.d.store.queue_push(TS + 1, "y").unwrap();
    h.clock.advance(120.0);
    let t = h.now();
    h.d.tick(t);
    assert_eq!(h.sink.requests().last().unwrap().probe_config_version, 8);
    let spawned = h.prober.spawn_count();
    h.d.apply_probe_config(served_v8(false));
    assert_eq!(
        h.prober.spawn_count(),
        spawned,
        "a confirmed v8 is not replaced by another v8"
    );
    assert!(h.prober.keys().contains(&"quic-anchor".to_string()));
}

/// Final review of modules part 1: an enrolled agent made a server later
/// (no version change) starts advertising `capacity@1` and `@2`. The marker of its
/// confirmed configuration names what it advertised, so it reports version
/// 0 once and is served its section; once the answer is applied, it reports
/// the version again. A bare-version marker stays valid off a server.
#[test]
fn starting_to_advertise_capacity_reports_version_zero_once() {
    let kept = serde_json::to_string(&served_v8(true)).unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &kept).unwrap();
        s.meta_set(META_PROBE_CONFIG_AGENT, &probe_config_agent_key(false))
            .unwrap();
        s.queue_push(TS, "x").unwrap();
    });
    // A person's computer advertises the local modules built.
    let desktop: Vec<String> = local_modules().iter().map(|m| m.to_string()).collect();
    assert_eq!(
        probe_config_agent_key(false),
        if desktop.is_empty() {
            AGENT_VERSION.to_string()
        } else {
            format!("{AGENT_VERSION}+{}", desktop.join(","))
        }
    );
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(
        h.sink.requests()[0].probe_config_version,
        8,
        "confirmed off a server"
    );
    assert_eq!(
        h.sink.requests()[0].modules,
        (!desktop.is_empty()).then(|| desktop.clone())
    );

    // Made a server: the next upload advertises the module and asks again.
    h.d.server_mode = true;
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(served_v8(true));
    h.sink.push(Ok(resp));
    h.d.store.queue_push(TS + 1, "y").unwrap();
    h.clock.advance(120.0);
    let t = h.now();
    let spawned = h.prober.spawn_count();
    h.d.tick(t);
    let asked = h.sink.requests().last().unwrap().clone();
    assert_eq!(asked.probe_config_version, 0, "asks for its section");
    let mut all = desktop.clone();
    all.extend(["capacity@1", "capacity@2", "capacity@3", "trace@1"].map(String::from));
    assert_eq!(asked.modules, Some(all.clone()));
    assert_eq!(
        h.prober.spawn_count(),
        spawned,
        "the same probes, no rebuild"
    );
    let key =
        h.d.store
            .meta_get(META_PROBE_CONFIG_AGENT)
            .unwrap()
            .unwrap();
    assert_eq!(key, format!("{AGENT_VERSION}+{}", all.join(",")));

    // Answered: the version is reported again.
    h.d.store.queue_push(TS + 2, "z").unwrap();
    h.clock.advance(120.0);
    let t = h.now();
    h.d.tick(t);
    assert_eq!(h.sink.requests().last().unwrap().probe_config_version, 8);
}

/// An agent that finds its kept configuration is exactly what the sink
/// serves it confirms it without rebuilding a probe.
#[test]
fn a_kept_configuration_served_again_unchanged_is_confirmed_without_a_rebuild() {
    let kept = serde_json::to_string(&served_v8(true)).unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &kept).unwrap();
        s.queue_push(TS, "x").unwrap();
    });
    h.d.start();
    assert_eq!(
        h.d.reported_probe_config_version(),
        0,
        "never confirmed by this agent"
    );
    let spawned = h.prober.spawn_count();
    h.d.apply_probe_config(served_v8(true));
    assert_eq!(h.prober.spawn_count(), spawned);
    assert_eq!(h.d.reported_probe_config_version(), 8);
    assert_eq!(
        h.d.store
            .meta_get(META_PROBE_CONFIG_AGENT)
            .unwrap()
            .as_deref(),
        Some(probe_config_agent_key(false).as_str())
    );
    // An older version is still never taken.
    h.d.apply_probe_config(config_v(7, "198.51.100.10", false));
    assert_eq!(h.d.probe_config.version, 8);
}

#[test]
fn five_xx_backs_off_with_jitter_and_cap() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    for _ in 0..9 {
        h.sink.push(Err(WireError::Unavailable {
            status: 503,
            retry_after_s: None,
        }));
    }
    h.d.start();
    let mut expected_backoff = UPLOAD_BACKOFF_MIN_S;
    for attempt in 0..9 {
        // Become due: past the retry time and past the upload interval.
        let due = f64::max(
            h.d.upload_not_before,
            h.d.last_upload_try + h.d.upload_limits.interval_s as f64,
        );
        if due > h.now() {
            h.clock.set(due);
        }
        h.clock.advance(TICK_S);
        let t = h.now();
        h.d.tick(t);
        assert_eq!(h.sink.calls(), attempt + 1, "one attempt per due tick");
        let wait = h.d.upload_not_before - t;
        assert!(
            wait >= expected_backoff - 1e-9 && wait <= expected_backoff * 1.5 + 1e-9,
            "attempt {attempt}: wait {wait} outside [{expected_backoff}, {}]",
            expected_backoff * 1.5
        );
        expected_backoff = f64::min(expected_backoff * 2.0, UPLOAD_BACKOFF_MAX_S);
        assert_eq!(h.d.upload_backoff, expected_backoff);
    }
    assert_eq!(
        h.d.upload_backoff, UPLOAD_BACKOFF_MAX_S,
        "capped at five minutes"
    );
    assert_eq!(
        h.queued_lines()
            .iter()
            // The content check adds its own line, and the five-minute
            // jumps this test makes to reach each retry are, from inside
            // the loop, exactly what a sleeping machine looks like: it
            // records them as absences, quite rightly.
            .filter(|l| !l.contains("\"type\":\"test\"") && !l.contains("\"kind\":\"away\""))
            .count(),
        1,
        "nothing acked on failure"
    );
    // A success resets the backoff.
    let due = f64::max(h.d.upload_not_before, h.d.last_upload_try + 60.0) + TICK_S;
    h.clock.set(due);
    h.d.tick(due);
    assert_eq!(h.d.upload_backoff, UPLOAD_BACKOFF_MIN_S);
    assert_eq!(h.d.store.queue_len().unwrap(), 0);
}

fn limits_json(max_lines: usize) -> String {
    serde_json::to_string(&UploadLimits {
        interval_s: 60,
        max_lines,
        max_body_bytes: 1_048_576,
    })
    .unwrap()
}

/// Tick once the upload is due again: past its retry time and its interval.
fn tick_when_due(h: &mut Harness) {
    let due = f64::max(
        h.d.upload_not_before,
        h.d.last_upload_try + h.d.upload_limits.interval_s as f64,
    );
    if due > h.now() {
        h.clock.set(due);
    }
    h.clock.advance(TICK_S);
    let t = h.now();
    h.d.tick(t);
}

#[test]
fn four_thirteen_halves_the_batch_and_grows_it_back() {
    let json = limits_json(4);
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_UPLOAD_LIMITS, &json).unwrap();
        for i in 0..12 {
            s.queue_push(TS + i, &format!("l{i}")).unwrap();
        }
    });
    h.sink.push(Err(WireError::TooLarge));
    h.sink.push(Err(WireError::TooLarge));
    h.d.start();
    h.run_for(4.0, replies);
    let sizes: Vec<usize> = h.sink.requests().iter().map(|r| r.lines.len()).collect();
    // Two 413s halve 4 to 1, retried at once; every accepted batch after
    // that doubles it again, up to the sink's own 4 and never past it.
    assert_eq!(
        sizes,
        vec![4, 2, 1, 2, 4, 4, 1],
        "halved on refusal, grown back on acceptance"
    );
    assert!(sizes.iter().all(|&n| n <= 4), "never past the sink's limit");
    assert_eq!(h.d.upload_batch_lines, 4, "back at full size once accepted");
    assert_eq!(
        h.d.upload_limits.max_lines, 4,
        "the sink's limit is not lowered"
    );
    assert_eq!(h.d.store.queue_len().unwrap(), 0, "the backlog drained");
}

#[test]
fn a_backlog_after_a_halving_drains_at_full_size_again() {
    // 2000 is the sink's default. One 413 must not leave a week's catch-up
    // at a thousand lines a request.
    let json = limits_json(2000);
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_UPLOAD_LIMITS, &json).unwrap();
        for i in 0..7000 {
            s.queue_push(TS + i, "m").unwrap();
        }
    });
    h.sink.push(Err(WireError::TooLarge));
    h.d.start();
    h.run_for(3.0, replies);
    let sizes: Vec<usize> = h.sink.requests().iter().map(|r| r.lines.len()).collect();
    assert_eq!(
        &sizes[..3],
        &[2000, 1000, 2000],
        "back to full size after one accepted batch"
    );
    assert_eq!(h.d.upload_batch_lines, 2000);
}

#[test]
fn a_single_line_refused_as_too_large_is_kept_and_backed_off() {
    // Within the protocol's per-line limit and still refused: the sink or a
    // proxy is out of spec. The line is not at fault and is never dropped.
    let json = limits_json(1);
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_UPLOAD_LIMITS, &json).unwrap();
        s.queue_push(TS, "small").unwrap();
    });
    for _ in 0..3 {
        h.sink.push(Err(WireError::TooLarge));
    }
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.sink.calls(), 1);
    assert!(h.d.upload_not_before > h.now(), "backs off at one line");
    h.run_for(2.0, replies);
    assert_eq!(h.sink.calls(), 1, "no attempts while backing off");
    tick_when_due(&mut h);
    tick_when_due(&mut h);
    assert_eq!(h.sink.calls(), 3);
    assert!(
        h.queued_lines().contains(&"small".to_string()),
        "the line is kept"
    );
    assert_eq!(h.d.upload_dropped, 0);
}

/// A record `n` bytes long, valid JSON, so the discard log can name it.
fn record_of(n: usize) -> String {
    let head = r#"{"type":"event","kind":"network-change","ts":1757300100,"detail":""#;
    let tail = r#""}"#;
    format!("{head}{}{tail}", "x".repeat(n - head.len() - tail.len()))
}

#[test]
fn a_line_longer_than_the_sink_accepts_is_discarded_counted_and_said() {
    let exact = record_of(MAX_LINE_BYTES);
    let over = record_of(MAX_LINE_BYTES + 1);
    let (e, o) = (exact.clone(), over.clone());
    let mut h = harness_with(true, T0, move |s| {
        s.queue_push(TS, "a").unwrap();
        s.queue_push(TS + 1, &o).unwrap();
        s.queue_push(TS + 2, &e).unwrap();
        s.queue_push(TS + 3, "b").unwrap();
    });
    h.d.start();
    h.run_for(0.5, replies);
    let reqs = h.sink.requests();
    assert_eq!(reqs.len(), 1, "the line over the limit did not cost a 413");
    assert_eq!(
        reqs[0].lines,
        vec!["a".to_string(), exact, "b".to_string()],
        "a line exactly at the limit is sent; one byte over is not"
    );
    assert!(
        !h.queued_lines().contains(&over),
        "the oversized line left the queue"
    );
    assert_eq!(h.d.upload_dropped, 1);
    assert_eq!(
        h.d.store.meta_get(META_UPLOAD_DROPPED).unwrap().as_deref(),
        Some("1"),
        "the count survives a restart"
    );
    let now = h.now();
    assert_eq!(
        h.d.compose_live(now).upload.dropped_lines,
        1,
        "and reaches the panel"
    );
}

#[test]
fn a_peek_of_only_oversized_lines_does_not_wait_out_the_interval() {
    let over = record_of(MAX_LINE_BYTES + 10);
    let json = limits_json(1);
    let mut h = harness_with(true, T0, move |s| {
        s.meta_set(META_UPLOAD_LIMITS, &json).unwrap();
        s.queue_push(TS, &over).unwrap();
        s.queue_push(TS + 1, "next").unwrap();
    });
    h.d.start();
    h.run_for(1.0, replies);
    let reqs = h.sink.requests();
    assert_eq!(reqs.len(), 1, "the line behind it went on the next tick");
    assert_eq!(reqs[0].lines, vec!["next".to_string()]);
    assert_eq!(h.d.upload_dropped, 1);
}

#[test]
fn a_refusal_that_is_not_about_size_never_drops_a_line() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.sink.push(Err(WireError::Invalid("schema".into())));
    h.sink.push(Err(WireError::Unavailable {
        status: 503,
        retry_after_s: None,
    }));
    h.sink
        .push(Err(WireError::Network("connection refused".into())));
    h.sink.push(Err(WireError::SignatureInvalid));
    h.sink.push(Err(WireError::Server {
        status: 404,
        body: "no".into(),
    }));
    h.d.start();
    for _ in 0..5 {
        tick_when_due(&mut h);
    }
    assert_eq!(h.sink.calls(), 5);
    assert!(h.queued_lines().contains(&"x".to_string()), "still queued");
    assert_eq!(h.d.upload_dropped, 0);
}

#[test]
fn a_busy_sink_is_not_unreachable_but_a_network_failure_is() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    for _ in 0..5 {
        h.sink
            .push(Err(WireError::RateLimited { retry_after_s: 5 }));
    }
    for _ in 0..2 {
        h.sink.push(Err(WireError::Unavailable {
            status: 503,
            retry_after_s: Some(2),
        }));
    }
    for _ in 0..(UNREACHABLE_AFTER_FAILURES + 1) {
        h.sink.push(Err(WireError::Network("timed out".into())));
    }
    h.d.start();
    for i in 0..7 {
        tick_when_due(&mut h);
        assert_eq!(
            h.d.upload_failures, 0,
            "answer {i} asked for a pause; the sink is up"
        );
        assert_eq!(h.d.unreachable_note(), None);
    }
    for _ in 0..(UNREACHABLE_AFTER_FAILURES + 1) {
        tick_when_due(&mut h);
    }
    assert_eq!(h.d.upload_failures, UNREACHABLE_AFTER_FAILURES + 1);
    assert!(
        h.d.unreachable_note().is_some(),
        "a sink that does not answer is still unreachable"
    );
    // A 5xx with no Retry-After is what a proxy says for a sink that is down.
    h.sink.push(Err(WireError::Unavailable {
        status: 502,
        retry_after_s: None,
    }));
    tick_when_due(&mut h);
    assert_eq!(h.d.upload_failures, UNREACHABLE_AFTER_FAILURES + 2);
}

#[test]
fn an_absurd_retry_after_is_honoured_only_up_to_the_cap() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.sink.push(Err(WireError::RateLimited {
        retry_after_s: 86_400,
    }));
    h.sink.push(Err(WireError::Unavailable {
        status: 503,
        retry_after_s: Some(86_400),
    }));
    h.sink
        .push(Err(WireError::RateLimited { retry_after_s: 30 }));
    h.d.start();
    for want in [UPLOAD_RETRY_AFTER_MAX_S, UPLOAD_RETRY_AFTER_MAX_S, 30.0] {
        tick_when_due(&mut h);
        let wait = h.d.upload_not_before - h.now();
        assert!((wait - want).abs() < 1e-6, "waited {wait}, want {want}");
    }
}

#[test]
fn too_many_days_splits_the_batch_like_a_413() {
    // After a long offline stretch the queue spans many days; the sink
    // refuses the batch whole, and the agent halves it until it fits.
    let limits = UploadLimits {
        interval_s: 60,
        max_lines: 4,
        max_body_bytes: 1_048_576,
    };
    let json = serde_json::to_string(&limits).unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_UPLOAD_LIMITS, &json).unwrap();
        for i in 0..4 {
            s.queue_push(TS + i, &format!("d{i}")).unwrap();
        }
    });
    h.sink.push(Err(WireError::TooManyDays));
    h.sink.push(Ok(FakeSink::accepted(2)));
    h.d.start();
    h.run_for(1.0, replies);
    let sizes: Vec<usize> = h.sink.requests().iter().map(|r| r.lines.len()).collect();
    assert_eq!(sizes, vec![4, 2], "halved and retried at once");
    assert_eq!(
        h.d.store.queue_len().unwrap(),
        2,
        "the accepted half was acked"
    );
}

#[test]
fn four_oh_three_stops_uploads_and_keeps_measuring() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.sink.push(Err(WireError::Revoked));
    h.d.start();
    h.run_for(0.5, replies);
    assert!(h.d.revoked);
    assert!(h.d.upload_not_before >= h.now() + REVOKED_RETRY_S - 1.0);
    let before = h.d.store.queue_len().unwrap();
    h.run_for(180.0, replies);
    assert_eq!(h.sink.calls(), 1, "no further uploads after a revocation");
    assert!(h.rows() >= 2, "minute rows still land locally");
    assert!(h.d.store.queue_len().unwrap() > before, "and keep queueing");
    assert_eq!(h.d.state(), "ok");
}

// --------------------------------------------------------- probe config

fn config_v(version: u64, internet_target: &str, with_edge: bool) -> ProbeConfig {
    ProbeConfig {
        version,
        internet: vec![
            InstrumentCfg {
                sni: None,
                path: None,
                observed: false,
                key: "icmp-anchor".into(),
                kind: Kind::Icmp,
                target: internet_target.into(),
                port: None,
            },
            InstrumentCfg {
                sni: None,
                path: None,
                observed: false,
                key: "tcp-anchor".into(),
                kind: Kind::Tcp,
                target: internet_target.into(),
                port: Some(443),
            },
        ],
        edge: if with_edge {
            vec![InstrumentCfg {
                sni: None,
                path: None,
                observed: false,
                key: "icmp-edge".into(),
                kind: Kind::Icmp,
                target: "203.0.113.10".into(),
                port: None,
            }]
        } else {
            vec![]
        },
        ..ProbeConfig::default()
    }
}

#[test]
fn config_refresh_from_ingest_response_rebuilds_probes() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(config_v(2, "198.51.100.9", true));
    h.sink.push(Ok(resp));
    h.d.start();
    let spawned_before = h.prober.spawn_count();
    assert!(!h.prober.keys().contains(&"icmp-edge".to_string()));
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, 2);
    assert!(
        h.prober.spawn_count() > spawned_before,
        "probes were rebuilt"
    );
    let keys = h.prober.keys();
    assert!(
        keys.contains(&"icmp-edge".to_string()),
        "the edge instrument now runs: {keys:?}"
    );
    let last = h
        .prober
        .spawned
        .borrow()
        .iter()
        .rev()
        .find(|s| s.key == "icmp-anchor")
        .cloned()
        .unwrap();
    assert_eq!(last.target, "198.51.100.9");
    let persisted: ProbeConfig =
        serde_json::from_str(&h.d.store.meta_get(META_PROBE_CONFIG).unwrap().unwrap()).unwrap();
    assert_eq!(persisted.version, 2);
    // And the edge leg appears in the next minute row.
    h.run_for(105.0, replies);
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert!(row.edge.is_some());
    assert!(row.edge.unwrap().count > 0);
}

#[test]
fn newer_config_naming_a_lan_address_is_rejected_and_the_old_one_kept() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(config_v(3, "192.168.1.1", false));
    h.sink.push(Ok(resp));
    h.d.start();
    let version = h.d.probe_config.version;
    let spawned_before = h.prober.spawn_count();
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, version, "a LAN target is refused");
    assert_eq!(h.prober.spawn_count(), spawned_before, "no rebuild");
    assert_eq!(
        h.d.store.meta_get(META_PROBE_CONFIG).unwrap(),
        None,
        "nothing persisted"
    );
    // An older version is ignored too, even when valid.
    let mut resp = FakeSink::accepted(0);
    resp.probe_config = Some(config_v(0, "198.51.100.9", false));
    h.sink.push(Ok(resp));
    h.d.store.queue_push(TS + 2, "y").unwrap();
    h.d.last_upload_try = 0.0;
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, version);
    assert_eq!(h.prober.spawn_count(), spawned_before);
}

// ----------------------------------------------------------------- route

#[test]
fn route_change_resets_series_and_fingerprint() {
    let mut h = harness(false);
    h.run_for(105.0, replies);
    let f1 =
        h.d.store
            .last_minute()
            .unwrap()
            .unwrap()
            .network
            .unwrap()
            .fingerprint
            .clone();
    assert!(!f1.is_empty());
    let spawned_before = h.prober.spawn_count();
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    // Followed on the next tick (2026-09-13), not at the minute flush: the
    // gateway probe no longer spends up to a minute pinging the previous
    // network's router.
    h.run_for(0.5, replies);
    assert!(
        h.prober.spawn_count() > spawned_before,
        "probes rebuilt on the new route within one tick"
    );
    assert_eq!(
        h.d.local.lock().unwrap().len(),
        0,
        "the gateway series starts over"
    );
    assert!(
        h.d.seated_lists(600.0, h.now())
            .iter()
            .all(|l| l.is_empty()),
        "internet series start over"
    );
    assert_eq!(h.d.route.as_ref().unwrap().iface, "wlan0");
    h.run_for(60.0, replies);
    let f2 =
        h.d.store
            .last_minute()
            .unwrap()
            .unwrap()
            .network
            .unwrap()
            .fingerprint
            .clone();
    assert_ne!(
        f1, f2,
        "a different gateway and interface is a different network"
    );
    assert_eq!(h.d.network().unwrap().fingerprint, f2);
}

// ----------------------------------------------------------------- queue

#[test]
fn queue_trim_keeps_newest() {
    let cap = QUEUE_CAP_LINES_UNENROLLED as usize;
    let mut h = harness_with(false, T0, |s| {
        for i in 0..(cap + 50) {
            s.queue_push(TS + i as i64, &format!("line-{i}")).unwrap();
        }
    });
    h.d.start();
    h.run_for(0.5, replies); // the hourly prune runs on the first tick
    assert_eq!(h.d.store.queue_len().unwrap() as usize, cap);
    let oldest_left = h.d.store.queue_peek(1).unwrap()[0].1.clone();
    assert_eq!(oldest_left, "line-50", "the fifty oldest were dropped");
    let all = h.d.store.queue_peek(cap + 1).unwrap();
    assert_eq!(
        all.last().unwrap().1,
        format!("line-{}", cap + 49),
        "the newest survives"
    );
}

// --------------------------------------------------------------- outages

#[test]
fn gateway_quiet_is_not_an_outage() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    // The router stops answering pings while everything beyond it answers.
    h.run_for(8.0, |key| if key == "local" { None } else { Some(8.0) });
    let kinds: Vec<(String, String, String)> = h
        .events()
        .into_iter()
        .map(|e| (e.kind, e.leg, e.severity))
        .collect();
    assert!(
        kinds.contains(&("gateway-quiet".into(), "local".into(), "warn".into())),
        "expected a warn-toned gateway-quiet event, got {kinds:?}"
    );
    assert!(
        kinds.iter().all(|k| k.0 != "outage"),
        "never an outage: {kinds:?}"
    );
    assert_eq!(h.d.state(), "ok", "the bar stays calm");
    assert!(
        h.d.notifications.is_empty(),
        "nobody is told about a quiet router"
    );
    // When the router answers again the quiet event closes.
    h.run_for(3.0, replies);
    let ev = h.events();
    let quiet = ev.iter().find(|e| e.kind == "gateway-quiet").unwrap();
    assert!(quiet.ended_ts.is_some());
}

/// An airport's Wi-Fi, 2026-09-19 (a MacBook Air on 0.1.22): the gateway never
/// answers a ping, and in the first minute nothing past it answered either,
/// so a router outage was rightly declared. Then the internet answered
/// through that router and "Router unreachable" stood, the score withheld,
/// because the outage could only close on the router's own reply — which
/// that gateway never gives. Traffic through the router ends the outage.
#[test]
fn a_router_outage_ends_when_traffic_flows_through_the_router_again() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    // Everything goes silent: a real router outage.
    h.run_for(40.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    // The internet answers again; the router still drops every ping.
    h.run_for(10.0, |key| if key == "local" { None } else { Some(8.0) });
    assert_eq!(
        h.d.state(),
        "ok",
        "traffic through the router is not an unreachable router"
    );
    let ev = h.events();
    let outage = ev
        .iter()
        .find(|e| e.kind == "outage" && e.leg == "local")
        .expect("the outage was declared");
    assert!(
        outage.ended_ts.is_some(),
        "and closed when traffic flowed again: {ev:?}"
    );
    assert!(
        ev.iter()
            .any(|e| e.kind == "gateway-quiet" && e.ended_ts.is_none()),
        "the quiet row stands in its place: {ev:?}"
    );
}

/// The bug this catches, from a Mac running agent 0.1.3: macOS Local
/// Network privacy refused every `sendto` to the on-link gateway with
/// EHOSTUNREACH, the probe counted each refusal as a lost packet, the local
/// leg read 100 % loss, and the agent told the subscriber their router had
/// stopped answering pings — while `/sbin/ping` on the same machine got 30
/// of 30 replies from that router at 3.85 ms. "We could not send" and "the
/// router did not answer" are different facts about different things, and
/// only the second one is the subscriber's.
#[test]
fn a_gateway_probe_this_machine_will_not_let_send_is_unknown_not_a_quiet_router() {
    // Enrolled, so what the sink is told is part of the test (2026-09-18).
    let mut h = harness(true);
    // Refused from the first send, which is what the machine actually does:
    // the denial is a standing policy, not a network event.
    {
        let p =
            h.d.local_probe
                .as_ref()
                .expect("a gateway probe was started");
        let t = h.clock.now();
        p.control().refused(t, "No route to host (os error 65)");
        p.control().refused(t, "No route to host (os error 65)");
        assert!(p.blocked().is_some(), "two refusals in a row is a block");
    }
    // Long enough that a run of losses would have been an outage many times
    // over, and long enough to fill a live window.
    h.run_for_except(135.0, "local", replies);

    let kinds: Vec<String> = h.events().into_iter().map(|e| e.kind).collect();
    assert!(
        !kinds.iter().any(|k| k == "gateway-quiet"),
        "never accuse a router we never asked: {kinds:?}"
    );
    assert!(
        !kinds.iter().any(|k| k == "outage"),
        "and never an outage either: {kinds:?}"
    );
    // Nobody is told their router is unreachable. That this machine cannot
    // see it is said by the menu and the panel at once (below) and on the
    // desktop once it has held fifteen minutes, by one rule for every
    // block (2026-11-13, `tests/blocked_notice.rs`): until then the list
    // had its entry from the first second and the desktop never.
    let told: Vec<&str> =
        h.d.notifications
            .iter()
            .map(|n| n.summary.as_str())
            .collect();
    assert!(told.is_empty(), "{told:?}");
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());
    // The index and the menu say the same: nothing here is judged, and
    // the fix is asked for.
    h.d.last_live = 0.0;
    h.run_for_except(0.5, "local", replies);
    let snap = h.d.shared.snapshot();
    assert_eq!(
        snap.router_blocked.as_deref(),
        Some("No route to host (os error 65)")
    );
    assert_eq!(
        snap.index, None,
        "no index while the router probe is refused"
    );
    assert_eq!(
        crate::tray::state_text(&snap),
        crate::tray::ROUTER_REFUSED_STATE
    );

    // The leg reads short rather than perfect or lost, and the reason is
    // on the snapshot so the two facts can be told apart.
    let live = h.d.compose_live(h.now());
    assert_eq!(
        live.local.count, 0,
        "no samples, not a hundred percent loss"
    );
    assert_eq!(live.local.loss, None, "score None rather than invent one");
    let b = live
        .blocked
        .iter()
        .find(|b| b.key == "local")
        .expect("the snapshot names the instrument this machine will not let send");
    assert!(b.reason.contains("os error 65"), "{b:?}");

    // The sink hears it too (2026-09-18): a device page that only read "no
    // recent readings" sent people to look at the router.
    let blocked_on_the_wire = |lines: &[String]| -> Vec<serde_json::Value> {
        lines
            .iter()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["type"] == "minute")
            .map(|v| v["blocked"].clone())
            .collect()
    };
    let sent = blocked_on_the_wire(&h.uploaded_lines());
    let last = sent.last().expect("a minute was uploaded while blocked");
    assert_eq!(last[0]["leg"], "local", "{last}");
    assert_eq!(last[0]["instrument"], "local");
    assert_eq!(last[0]["reason"], "No route to host (os error 65)");
    assert!(last[0]["since"].as_i64().is_some_and(|t| t > 0));
    assert!(
        !last.to_string().contains("192.0.2.") && !last.to_string().contains("10.0.0."),
        "no address travels: {last}"
    );

    // And when the block clears, the leg goes back to being the network's
    // to explain.
    h.d.local_probe.as_ref().unwrap().control().transmitted();
    h.run_for(5.0, replies);
    assert!(h.d.compose_live(h.now()).blocked.is_empty());
    assert!(h.d.compose_live(h.now()).local.count > 0);
    h.d.last_live = 0.0;
    h.run_for(0.5, replies);
    assert_eq!(h.d.shared.snapshot().router_blocked, None);
    assert!(
        h.d.notifications.is_empty(),
        "a block of a minute is never announced: {:?}",
        h.d.notifications
    );
    let before = h.uploaded_lines().len();
    h.run_for(65.0, replies);
    let after = blocked_on_the_wire(&h.uploaded_lines()[before..]);
    assert!(
        after.last().is_some_and(|b| b.is_null()),
        "a minute after the block carries no blocked field: {after:?}"
    );
}

#[test]
fn outage_alarms_after_notify_delay_only_if_still_down() {
    // A short outage: everything dark for six seconds, then back.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.run_for(6.0, |_| None);
    assert_eq!(
        h.d.state(),
        "local-down",
        "nothing answers: the local leg is down"
    );
    let opened: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| e.kind == "outage")
        .collect();
    assert_eq!(opened.len(), 1);
    assert_eq!(opened[0].leg, "local");
    h.run_for(2.0, replies);
    assert_eq!(h.d.state(), "ok");
    assert!(
        h.d.notifications.is_empty(),
        "recovered before the alarm was due: no notice"
    );

    // A long one: the alarm fires once, and the recovery notice once.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.run_for(4.5, |_| None); // down at ~4 s of silence
    assert_eq!(h.d.state(), "local-down");
    assert!(
        h.d.notifications.is_empty(),
        "not yet: the alarm waits NOTIFY_AFTER_S"
    );
    h.run_for(6.0, |_| None);
    assert_eq!(h.d.notifications.len(), 1);
    assert!(h.d.notifications[0].urgent);
    assert_eq!(h.d.notifications[0].summary, "Router unreachable");
    h.run_for(10.0, |_| None);
    assert_eq!(h.d.notifications.len(), 1, "alarmed once, not every tick");
    h.run_for(2.0, replies);
    assert_eq!(h.d.state(), "ok");
    assert_eq!(h.d.notifications.len(), 2);
    assert!(!h.d.notifications[1].urgent);
    assert_eq!(h.d.notifications[1].summary, "Local network recovered");
    let outage = h.events().into_iter().find(|e| e.kind == "outage").unwrap();
    assert!(outage.ended_ts.is_some());
    assert!(
        h.d.store.queue_len().unwrap() >= 1,
        "the closed outage is queued for upload"
    );
}

// ------------------------------------------------------------------ load

#[test]
fn packet_rates_share_the_byte_window_and_its_reset_rule() {
    let mut h = harness(false);
    // A quiet minute: the counters do not move, so both rates are zero.
    // A link can genuinely carry no packets, unlike a retry percentage
    // with no frames, so zero is the answer and not an absence.
    h.run_for(101.0, replies);
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert_eq!(row.rx_bps, Some(0.0));
    assert_eq!(row.rx_pps, Some(0.0), "an idle link carries zero packets");
    assert_eq!(row.tx_pps, Some(0.0));

    // A busy minute: 100 packets and 150 kB a second each way.
    for _ in 0..120 {
        h.net.add_traffic(75_000, 75_000, 50, 50);
        h.run_for(0.5, replies);
    }
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert!(
        (row.rx_pps.unwrap() - 100.0).abs() < 5.0,
        "about a hundred packets a second: {:?}",
        row.rx_pps
    );
    assert!(
        (row.tx_pps.unwrap() - 100.0).abs() < 5.0,
        "{:?}",
        row.tx_pps
    );
    assert!(row.rx_bps.unwrap() > 100_000.0);
    let json = serde_json::to_string(&row).unwrap();
    assert!(
        json.contains("\"rx_pps\":"),
        "the wire carries them: {json}"
    );

    // The interface bounces: its counters restart, and neither rate is
    // published from the difference.
    h.net.reset_counters();
    h.run_for(0.5, replies);
    assert_eq!(h.d.rates, (None, None), "no spike from a counter reset");
    assert_eq!(h.d.packet_rates, (None, None));
    // And the window refills.
    for _ in 0..20 {
        h.net.add_traffic(75_000, 75_000, 50, 50);
        h.run_for(0.5, replies);
    }
    assert!(h.d.packet_rates.0.unwrap() > 50.0, "measuring again");
}

#[test]
fn the_minute_row_carries_the_whole_minute_beside_the_snapshot() {
    let mut h = harness(false);
    // T0 is 40 s before the next boundary; 200 half-second ticks complete the
    // first whole wall-clock minute at 1_000_140.0 with steady 150 kB/s traffic.
    for _ in 0..201 {
        h.net.add_traffic(75_000, 75_000, 50, 50);
        h.run_for(0.5, replies);
    }
    let row = h.d.store.last_minute().unwrap().unwrap();
    let t = row
        .traffic
        .expect("a minute watched from end to end has its figure");
    assert!(
        (t.span_s - 60.0).abs() < 1.0,
        "the seconds observed: {}",
        t.span_s
    );
    assert!(
        (t.rx_mean_bps - 150_000.0).abs() < 2_000.0,
        "bytes over the span: {}",
        t.rx_mean_bps
    );
    assert!((t.rx_mean_pps - 100.0).abs() < 2.0, "{}", t.rx_mean_pps);
    assert!(
        t.rx_bytes >= 8_900_000 && t.rx_bytes <= 9_100_000,
        "{}",
        t.rx_bytes
    );
    assert!(
        (t.rx_peak_bps.unwrap() - 150_000.0).abs() < 2_000.0,
        "steady: the peak is the rate"
    );
    // The snapshot is still there and still the snapshot.
    assert!(row.rx_bps.unwrap() > 100_000.0);
    let json = serde_json::to_string(&row).unwrap();
    assert!(
        json.contains("\"traffic\":{"),
        "the wire carries the object: {json}"
    );
    assert!(json.contains("\"span_s\":"), "{json}");

    // The interface bounces mid-minute: the run restarts at the reset, and
    // with only ten seconds after it the minute has no figure.
    for _ in 0..100 {
        h.net.add_traffic(75_000, 75_000, 50, 50);
        h.run_for(0.5, replies);
    }
    h.net.reset_counters();
    for _ in 0..20 {
        h.net.add_traffic(75_000, 75_000, 50, 50);
        h.run_for(0.5, replies);
    }
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert!(
        row.traffic.is_none(),
        "ten seconds after a reset is not a minute: {:?}",
        row.traffic
    );
    let json = serde_json::to_string(&row).unwrap();
    assert!(!json.contains("\"traffic\""), "absent, not null: {json}");
}

#[test]
fn a_return_from_an_absence_starts_the_traffic_over() {
    let mut h = harness(false);
    for _ in 0..201 {
        h.net.add_traffic(75_000, 75_000, 50, 50);
        h.run_for(0.5, replies);
    }
    assert!(h.d.store.last_minute().unwrap().unwrap().traffic.is_some());
    // The machine sleeps for an hour with the counters climbing meanwhile
    // (the interface kept counting), then comes back.
    h.net
        .add_traffic(4_000_000_000, 400_000_000, 3_000_000, 300_000);
    h.away_for(3600.0);
    // The flush was pushed out to the first whole wall-clock minute after the
    // return; it never divides the hour's bytes by sixty.
    for _ in 0..245 {
        h.net.add_traffic(75_000, 75_000, 50, 50);
        h.run_for(0.5, replies);
    }
    let row = h.d.store.last_minute().unwrap().unwrap();
    let t = row
        .traffic
        .expect("a full minute after the return has its figure");
    assert!(
        t.rx_bytes < 20_000_000,
        "the hour's bytes are not in it: {}",
        t.rx_bytes
    );
    assert!(
        (t.rx_mean_bps - 150_000.0).abs() < 5_000.0,
        "{}",
        t.rx_mean_bps
    );
}

#[test]
fn a_platform_with_no_counters_sends_no_rates_at_all() {
    let mut h = harness(false);
    h.net.counters.set(None);
    h.run_for(101.0, replies);
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert_eq!(row.rx_bps, None);
    assert_eq!(row.rx_pps, None);
    assert_eq!(row.tx_pps, None);
    let json = serde_json::to_string(&row).unwrap();
    assert!(!json.contains("rx_pps"), "absent, not null: {json}");
}

#[test]
fn load_tag_follows_the_interface_counters() {
    // Start on a minute boundary so the first whole minute closes at +60 s,
    // before the startup content check runs and raises `busy_floor_bps`.
    let mut h = harness_with(false, 1_000_020.0, |_| {});
    h.d.start();
    // Idle: no bytes move.
    h.run_for(60.0, replies);
    assert_eq!(h.d.store.last_minute().unwrap().unwrap().load, "idle");
    // Busy: well above TRAFFIC_FLOOR_BPS for the whole next minute.
    for _ in 0..120 {
        h.net.add_bytes(200_000, 20_000); // 440 kB/s over a 0.5 s tick
        h.run_for(0.5, replies);
    }
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert!(
        row.rx_bps.unwrap() > load::TRAFFIC_FLOOR_BPS,
        "rates come from the counters"
    );
    assert!(
        row.load == "loaded" || row.load == "mixed",
        "probes landing under load are tagged: {}",
        row.load
    );
    assert!(
        row.lag_loaded.is_some(),
        "the loaded half of the split is measured"
    );
}

// ---------------------------------------------------------- this computer

/// Twelve seconds of `rx`/`tx` bytes a second on the physical interface.
fn own_traffic_for(h: &mut Harness, seconds: f64, rx_per_s: u64, tx_per_s: u64) {
    for _ in 0..(seconds / TICK_S).round() as usize {
        h.net.add_bytes(rx_per_s / 2, tx_per_s / 2);
        h.run_for(TICK_S, replies);
    }
}

/// This computer's own traffic beside the line
/// (design/own-traffic.md): its rate each way over twelve
/// seconds, against the newest check Speed would count, published in
/// `live.json` and handed to the tray. Before any check there is no line,
/// so no share and no "most": only a rate above the absolute floor.
#[test]
fn this_computers_traffic_is_a_share_of_the_line_its_check_measured() {
    use crate::own_traffic::{Level, WINDOW_S};
    let mut h = harness(false);
    // No reading until a whole window has been counted.
    own_traffic_for(&mut h, WINDOW_S - 2.0, 1_000_000, 0);
    assert_eq!(h.d.own, None, "not yet a window");
    // 1 MB/s is 8 Mbps: busy against no line, with no share.
    own_traffic_for(&mut h, 6.0, 1_000_000, 0);
    let o = h.d.own.expect("a reading");
    assert!((o.down_mbps - 8.0).abs() < 0.2, "{}", o.down_mbps);
    assert_eq!(o.level, Level::Busy);
    assert_eq!((o.line_down_mbps, o.down_share), (None, None));
    assert_eq!(o.most_since, None, "no line, no most");
    // 0.5 MB/s, 4 Mbps, is under one HD stream: quiet.
    own_traffic_for(&mut h, WINDOW_S + 2.0, 500_000, 0);
    assert_eq!(h.d.own.unwrap().level, Level::Quiet);

    // The first check measures a 200 / 40 Mbps line once the machine is quiet.
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 30.0, replies);
    assert_eq!(h.content.count(), 1, "the first check ran");
    own_traffic_for(&mut h, WINDOW_S + 2.0, 0, 0);
    let o = h.d.own.unwrap();
    assert_eq!(
        (o.line_down_mbps, o.line_up_mbps),
        (Some(200.0), Some(40.0))
    );
    assert_eq!(o.level, Level::Quiet);
    // 20 MB/s down is 160 Mbps, 80 % of the line: most of it.
    own_traffic_for(&mut h, WINDOW_S + 2.0, 20_000_000, 100_000);
    let o = h.d.own.unwrap();
    assert_eq!(o.level, Level::Most);
    assert!(
        (o.down_share.unwrap() - 0.8).abs() < 0.02,
        "{:?}",
        o.down_share
    );
    assert!(o.up_share.unwrap() < 0.1);
    assert!(o.down_busy && !o.up_busy);
    let since = o.most_since.expect("most since");
    // Held: the clock carries, and after the minute the tray may name it.
    own_traffic_for(&mut h, 60.0, 20_000_000, 100_000);
    let o = h.d.own.unwrap();
    assert_eq!(o.most_since, Some(since));
    assert!(o.most_sustained(h.now()));
    // live.json and the tray read the same reading.
    let live = h.d.compose_live(h.now());
    assert_eq!(live.own_traffic, Some(o));
    let json = serde_json::to_value(&live).unwrap();
    assert_eq!(json["own_traffic"]["level"], "most");
    assert_eq!(h.d.shared.snapshot().own, Some(o));
    // 2 MB/s, 16 Mbps, is 8 %: quiet again, and the clock is gone.
    own_traffic_for(&mut h, WINDOW_S + 2.0, 2_000_000, 0);
    let o = h.d.own.unwrap();
    assert_eq!(o.level, Level::Quiet);
    assert_eq!(o.most_since, None);
}

/// The agent's own speed check is not this computer's traffic: no reading
/// while it runs, and the window starts again from after it, so its bytes
/// are never inside a difference. A reading across the check would read
/// the check as this computer filling its line.
#[test]
fn the_agents_own_speed_check_is_not_this_computers_traffic() {
    use crate::own_traffic::{Level, WINDOW_S};
    let mut h = harness(false);
    h.content.hold_next.set(true);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 2.0, replies);
    assert_eq!(h.content.count(), 1, "the check started");
    assert!(h.d.content.is_running());
    // The check moves 25 MB/s while it runs.
    own_traffic_for(&mut h, 20.0, 25_000_000, 2_000_000);
    assert_eq!(h.d.own, None, "no reading while the check runs");
    assert!(h.d.compose_live(h.now()).own_traffic.is_none());
    assert_eq!(h.d.shared.snapshot().own, None);
    // Its last bytes land as it finishes.
    h.net.add_bytes(25_000_000, 0);
    let (tx, _) = h.content.held.borrow_mut().take().expect("held");
    tx.send(FakeContent::ok(200.0, 40.0, h.now())).unwrap();
    h.run_for(TICK_S, replies);
    assert!(!h.d.content.is_running());
    // Quiet afterwards: the first reading is of after the check only.
    h.run_for(WINDOW_S + 2.0, replies);
    let o = h.d.own.expect("a reading a window after the check");
    assert_eq!(
        (o.down_mbps, o.up_mbps),
        (0.0, 0.0),
        "none of the check's bytes"
    );
    assert_eq!(o.level, Level::Quiet);
    assert_eq!(o.line_down_mbps, Some(200.0), "and its result is the line");
}

/// Through a VPN this computer's traffic is counted once, on the physical
/// interface the default route leaves by: the tunnel's bytes are the same
/// traffic again, inside it, and counting both would double it.
#[test]
fn through_a_vpn_this_computers_traffic_is_counted_once() {
    use crate::own_traffic::WINDOW_S;
    let mut h = harness(false);
    h.net.tunnel_everything("wg0", TunnelType::Wireguard);
    h.run_for(2.0, replies);
    assert!(h.d.vpn.is_some(), "measuring through the tunnel");
    for _ in 0..((WINDOW_S + 4.0) / TICK_S) as usize {
        // 2.5 MB/s outside, 20 Mbps, and nearly as much inside the tunnel.
        h.net.add_bytes(1_250_000, 0);
        h.net.add_iface_bytes("wg0", 1_200_000, 0);
        h.run_for(TICK_S, replies);
    }
    let o = h.d.own.expect("a reading");
    assert!(
        (o.down_mbps - 20.0).abs() < 0.5,
        "once, not twice: {}",
        o.down_mbps
    );
    assert_eq!(
        h.net
            .counters_asked
            .borrow()
            .iter()
            .cloned()
            .collect::<Vec<_>>(),
        vec!["eth0".to_string()],
        "only the physical interface is read"
    );
}

/// Every seam starts the count again, as every other stream does: a pause,
/// and a return from an absence, publish nothing until a whole window has
/// been counted after them.
#[test]
fn a_seam_starts_this_computers_traffic_again() {
    use crate::own_traffic::WINDOW_S;
    let mut h = harness(false);
    own_traffic_for(&mut h, WINDOW_S + 2.0, 1_000_000, 0);
    assert!(h.d.own.is_some());
    h.net.add_bytes(4_000_000_000, 0);
    h.away_for(3600.0);
    h.run_for(4.0, replies);
    assert_eq!(h.d.own, None, "the night's bytes are not a reading");
    own_traffic_for(&mut h, WINDOW_S, 1_000_000, 0);
    let o = h.d.own.expect("a window after the return");
    assert!((o.down_mbps - 8.0).abs() < 0.5, "{}", o.down_mbps);
    h.shared.pause_for(h.now(), 600.0);
    h.run_for(4.0, replies);
    assert_eq!(h.d.own, None, "nothing while paused");
}

// -------------------------------------------------------------- rejects

#[test]
fn rejected_lines_are_logged_and_dropped() {
    let mut h = harness_with(true, T0, |s| {
        s.queue_push(TS, "good").unwrap();
        s.queue_push(TS + 1, "future").unwrap();
        s.queue_push(TS + 2, "also-good").unwrap();
    });
    let mut resp = FakeSink::accepted(2);
    resp.rejected = vec![hopsense_core::wire::RejectedLine {
        line: 2,
        error: "ts".into(),
    }];
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.sink.calls(), 1);
    assert_eq!(
        h.d.store.queue_len().unwrap(),
        0,
        "a rejected line is dropped, never retried"
    );
    h.run_for(120.0, replies);
    let resent: Vec<String> = h
        .sink
        .requests()
        .iter()
        .skip(1)
        .flat_map(|r| r.lines.clone())
        .collect();
    assert!(
        !resent.iter().any(|l| l == "future"),
        "the rejected line never comes back: {resent:?}"
    );
}

#[test]
fn no_gateway_still_makes_a_row_with_network_null() {
    let mut h = harness_with(false, T0, |_| {});
    *h.net.route.borrow_mut() = None;
    h.d.start();
    assert!(h.d.route.is_none());
    h.run_for(100.0, replies); // the internet pool still measures
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert_eq!(row.network, None);
    assert_eq!(
        row.local.count, 0,
        "no gateway probe: the local leg is empty, not invented"
    );
    assert!(row.internet.count > 0);
    let json = serde_json::to_string(&row).unwrap();
    assert!(json.contains("\"network\":null"), "{json}");
}

// --------------------------------------------------------- content check

/// While a check runs, the live file names its phase for the panel and the
/// tray says "Checking speed…"; neither outlives the check (2026-09-23).
#[test]
fn a_running_check_publishes_its_phase_and_the_tray_says_so() {
    let mut h = harness(false);
    h.content.hold_next.set(true);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 2.0, replies);
    assert_eq!(
        h.content.started.borrow().len(),
        1,
        "the first check started"
    );
    let live = h.d.compose_live(h.now());
    assert!(live.content.running);
    assert_eq!(live.content.phase.as_deref(), Some("starting"));
    let (tx, phase) = h.content.held.borrow_mut().take().expect("held");
    phase.store(
        hopsense_core::content::Phase::Upload as u8,
        std::sync::atomic::Ordering::Relaxed,
    );
    h.run_for(1.0, replies);
    assert_eq!(
        h.d.compose_live(h.now()).content.phase.as_deref(),
        Some("upload")
    );
    let snap = h.d.shared.snapshot();
    assert!(snap.checking);
    assert!(
        crate::tray::info_lines(&snap, false)
            .iter()
            .any(|(a, l)| *a == crate::tray::Action::Checking && l == crate::tray::CHECKING_LINE),
        "the menu says a check is running"
    );
    let now = h.now();
    tx.send(crate::deps::fakes::FakeContent::ok(200.0, 40.0, now))
        .unwrap();
    h.run_for(2.0, replies);
    let live = h.d.compose_live(h.now());
    assert!(!live.content.running);
    assert_eq!(live.content.phase, None);
    let snap = h.d.shared.snapshot();
    assert!(!snap.checking);
    assert!(
        !crate::tray::info_lines(&snap, false)
            .iter()
            .any(|(a, _)| *a == crate::tray::Action::Checking)
    );
}

#[test]
fn content_check_runs_after_the_settle_window_and_records_a_test() {
    // Ethernet: no association to settle, so the first check comes
    // `CONTENT_AFTER_NETWORK_CHANGE_S` after start (the network-change rule:
    // 90 s, ten minutes on Linux), then hourly.
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S - 1.0, replies);
    assert_eq!(h.content.count(), 0, "not before the prompt-check delay");
    h.run_for(2.0, replies);
    assert_eq!(h.content.count(), 1);
    assert_eq!(
        h.tests_recorded(),
        1,
        "the result is queued as a test record"
    );
    let line = h
        .queued_lines()
        .into_iter()
        .find(|l| l.contains("\"type\":\"test\""))
        .unwrap();
    assert!(line.contains("\"kind\":\"content\""), "{line}");
    assert!(line.contains("\"down_mbps\":200.0"), "{line}");
    assert!(
        line.contains("\"ping_idle\":8.0"),
        "idle latency from the probes: {line}"
    );
    assert!(line.contains("\"network\":{\"fingerprint\":"), "{line}");
    // Not again before the interval.
    h.run_for(30.0 * 60.0, replies);
    assert_eq!(h.content.count(), 1);
    h.run_for(31.0 * 60.0, replies);
    assert_eq!(h.content.count(), 2, "hourly");
}

#[test]
fn content_check_is_skipped_on_a_metered_connection() {
    let mut h = harness(false);
    h.net.metered.set(Some(true));
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 30.0, replies);
    assert_eq!(h.content.count(), 0, "a metered link pays for nothing");
    assert!(h.d.content.skipped_metered);
    // A tethered gateway is metered by its address alone.
    let mut t = harness(false);
    t.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    t.run_for(61.0, replies); // the route is re-read at the flush
    assert_eq!(t.d.network().unwrap().kind.as_str(), "tether");
    t.run_for(800.0, replies);
    assert_eq!(t.content.count(), 0);
}

/// A phone hotspot is metered on the wire even where the platform has no
/// answer or says no (macOS and Linux never flagged an iPhone hotspot), and
/// the tray is told it is a phone with its checks paused. A home router
/// with the same platform answer stays unmetered.
#[test]
fn a_tether_is_metered_on_the_wire_whatever_the_platform_says() {
    let minute_metered = |h: &Harness| -> Vec<bool> {
        h.d.store
            .minutes_since(0)
            .unwrap()
            .into_iter()
            .map(|r| {
                serde_json::to_value(&r).unwrap()["metered"]
                    .as_bool()
                    .unwrap()
            })
            .collect()
    };
    for platform in [None, Some(false)] {
        let mut t = harness(false);
        t.net.metered.set(platform);
        t.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
        t.run_for(61.0, replies); // the route is re-read at the flush
        t.run_for(125.0, replies);
        let rows = minute_metered(&t);
        assert!(!rows.is_empty());
        assert_eq!(rows.last(), Some(&true), "platform {platform:?} on a phone");
        let snap = t.d.shared.snapshot();
        assert!(snap.legs.tether && snap.checks_paused, "{snap:?}");

        let mut home = harness(false);
        home.net.metered.set(platform);
        home.run_for(185.0, replies);
        assert!(
            minute_metered(&home).iter().all(|m| !m),
            "platform {platform:?} at home"
        );
        let snap = home.d.shared.snapshot();
        assert!(!snap.legs.tether && !snap.checks_paused, "{snap:?}");
    }
}

/// A MacBook Air came back from 2.4 GHz to 5 GHz and kept being judged on
/// the checks it ran on 2.4 GHz for another hour (2026-09-23). A band
/// change is a new link: a prompt check once it has settled.
#[test]
fn a_band_change_is_checked_again_once_it_settles() {
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(61.0, replies);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
    assert_eq!(h.content.count(), 1, "the network's first check");
    h.run_for(1200.0, replies);
    assert_eq!(h.content.count(), 1, "nothing due for most of an hour");

    let on_24 = LinkInfo {
        freq_mhz: Some(2437),
        width_mhz: Some(20),
        ..wifi_link("02:00:00:00:00:01", 130.0)
    };
    h.net.set_link(Some(on_24));
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S - 5.0, replies);
    assert_eq!(h.content.count(), 1, "not while the new band settles");
    h.run_for(10.0, replies);
    assert_eq!(h.content.count(), 2, "checked on the new band");

    // Back again five minutes later: not another check so soon.
    h.run_for(300.0, replies);
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 10.0, replies);
    assert_eq!(
        h.content.count(),
        2,
        "a flapping band is not a check each time"
    );
}

/// A scheduled check does not run over the person's own download: it waits
/// for thirty quiet seconds, and after half an hour of waiting it skips
/// that slot rather than measure under load.
#[test]
fn a_check_waits_for_this_machine_to_go_quiet_and_skips_if_it_never_does() {
    let mut h = harness(false);
    // Busy: 8 MB/s, above the busy floor even once a 200 Mbps check has
    // raised it to a tenth of the line (2.5 MB/s).
    let busy = |h: &mut Harness, seconds: f64| {
        for _ in 0..(seconds * 2.0) as usize {
            h.net.add_bytes(4_000_000, 100_000);
            h.run_for(0.5, replies);
        }
    };
    busy(&mut h, CONTENT_AFTER_NETWORK_CHANGE_S + 60.0);
    assert_eq!(h.content.count(), 0, "not over a download");
    // Quiet, but not yet for long enough.
    h.run_for(CONTENT_QUIET_S - 5.0, replies);
    assert_eq!(h.content.count(), 0, "not in a lull");
    h.run_for(10.0, replies);
    assert_eq!(h.content.count(), 1, "once the machine has gone quiet");
    // Its record says how quiet the machine was, so the rule can be
    // checked from real data: thirty seconds or a little more, and never
    // asked for.
    let rec = last_test_record(&h);
    let quiet = rec["quiet_s"].as_u64().expect("quiet_s");
    assert!((30..=36).contains(&quiet), "quiet_s {quiet}");
    assert!(rec.get("asked").is_none(), "{rec}");

    // A download starts, the next check falls due inside it, and the
    // download never ends: skipped.
    busy(&mut h, 5.0);
    h.d.content.last_test = h.now() - 3601.0;
    busy(&mut h, CONTENT_BUSY_DEFER_MAX_S + 5.0);
    assert_eq!(
        h.content.count(),
        1,
        "skipped after half an hour of waiting"
    );
    h.run_for(CONTENT_QUIET_S + 60.0, replies);
    assert_eq!(
        h.content.count(),
        1,
        "the skipped slot is not made up at once"
    );
}

/// The air around the Wi-Fi link, read once a minute onto the minute's
/// link: the access point's own load report,
/// the neighbours on our channel, and from the second minute on the retry
/// window. Observed only; nothing is judged from it yet.
#[test]
fn each_minute_carries_the_air_around_the_link() {
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    let air = |packets, retries| hopsense_core::wifi::AirReport {
        ap_load_pct: Some(37.6),
        ap_stations: Some(10),
        co_channel_aps: Some(2),
        co_channel_best_pct: Some(72),
        station: Some(hopsense_core::wifi::StationInfo {
            tx_packets: Some(packets),
            tx_retries: Some(retries),
            tx_failed: Some(0),
            ..Default::default()
        }),
    };
    h.net.set_air(Some(air(10_000, 100)));
    h.run_for(61.0, replies);
    h.net.set_air(Some(air(12_000, 300)));
    h.run_for(61.0, replies);
    h.net.set_air(Some(air(14_000, 500)));
    h.run_for(61.0, replies);
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert_eq!(row.link.kind, "wifi");
    assert_eq!(
        (row.link.ap_load_pct, row.link.ap_stations),
        (Some(37.6), Some(10))
    );
    assert_eq!(
        (row.link.co_channel_aps, row.link.co_channel_best_pct),
        (Some(2), Some(72))
    );
    assert_eq!(
        (row.link.retry_pct, row.link.ack_failure_pct),
        (Some(10.0), Some(0.0))
    );

    // A platform with nothing to report (Windows and macOS, or Linux
    // without the tools): none of it, and nothing invented.
    h.net.set_air(None);
    h.run_for(61.0, replies);
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert_eq!(row.link.ap_load_pct, None);
    assert_eq!(row.link.retry_pct, None);
}

#[test]
fn content_check_defers_until_the_link_settles_but_not_forever() {
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(61.0, replies); // route re-read at the flush: now on Wi-Fi
    assert_eq!(h.d.route.as_ref().unwrap().kind.as_str(), "wifi");
    // The route change scheduled a check `CONTENT_AFTER_NETWORK_CHANGE_S`
    // out; the link was first seen at the flush, so the settle window
    // (60 s) ends before that.
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
    assert_eq!(h.content.count(), 1, "settled and due");
    // Now keep reassociating every 30 s: the association never settles.
    let mut n = 1;
    let started_waiting = h.now();
    for i in 0..30 {
        n += 1;
        h.net
            .set_link(Some(wifi_link(&format!("02:00:00:00:00:{n:02x}"), 400.0)));
        h.run_for(30.0, replies);
        if i == 3 {
            // Force the next check due by rewinding the cadence.
            h.d.content.last_test = h.now() - 3601.0;
        }
    }
    // 26 × 30 s = 780 s since it became due: past the 600 s cap.
    assert!(h.now() - started_waiting > load::CHECK_DEFER_MAX_S);
    assert_eq!(
        h.content.count(),
        2,
        "the cap wins: a link that never settles is still measured"
    );
}

/// A due check given up, because this machine stayed busy or the link
/// turned metered, used to leave the wait for the link to settle open
/// behind it. The next due check then found a wait already past its cap
/// and ran at once, on a link that had associated seconds before.
#[test]
fn a_check_given_up_does_not_leave_its_settle_wait_to_the_next_one() {
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(61.0, replies);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
    assert_eq!(h.content.count(), 1, "the network's first check");
    let due_on_a_fresh_association = |h: &mut Harness, bssid: &str| {
        h.net.set_link(Some(wifi_link(bssid, 400.0)));
        h.run_for(10.0, replies);
        h.d.content.last_test = h.now() - 3601.0;
        h.run_for(2.0, replies);
    };

    due_on_a_fresh_association(&mut h, "02:00:00:00:00:02");
    assert!(h.d.content.waiting_since.is_some(), "waiting to settle");
    // A download starts and never ends: that check is given up.
    busy(&mut h, CONTENT_BUSY_DEFER_MAX_S + 10.0);
    assert_eq!(h.content.count(), 1, "skipped");
    assert_eq!(h.d.content.waiting_since, None, "and its wait with it");

    // The next one, quiet again, on a link that associated seconds ago.
    h.run_for(CONTENT_QUIET_S + 5.0, replies);
    due_on_a_fresh_association(&mut h, "02:00:00:00:00:03");
    h.run_for(20.0, replies);
    assert_eq!(h.content.count(), 1, "not on a link half a minute old");
    h.run_for(load::CHECK_SETTLE_S, replies);
    assert_eq!(h.content.count(), 2, "once it has settled");

    // And a wait that ends in a metered link is over too.
    h.run_for(120.0, replies);
    due_on_a_fresh_association(&mut h, "02:00:00:00:00:04");
    assert!(h.d.content.waiting_since.is_some());
    h.net.metered.set(Some(true));
    h.run_for(load::CHECK_SETTLE_S + CONTENT_METERED_REUSE_S, replies);
    assert!(h.d.content.skipped_metered);
    assert_eq!(h.content.count(), 2);
    assert_eq!(h.d.content.waiting_since, None);
}

/// A laptop that slept on one access point and woke on another records no
/// roam across the sleep: the first reading after a seam is a first
/// sighting (2026-10-06, a roam "· 31 min gap" two seconds before the
/// network change it really was).
#[test]
fn a_wake_on_another_access_point_is_no_roam() {
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(66.0, replies);
    h.net.set_link(Some(wifi_link("02:00:00:00:00:02", 400.0)));
    h.away_for(1800.0);
    h.run_for(10.0, replies);
    let roams = |h: &Harness| {
        h.d.store
            .events(1e9, 100, h.now() + 1.0)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "roam")
            .count()
    };
    assert_eq!(roams(&h), 0, "no move is claimed across the sleep");
    // Awake, a move between two readings is a roam as before.
    h.net.set_link(Some(wifi_link("02:00:00:00:00:03", 400.0)));
    h.run_for(5.0, replies);
    assert_eq!(roams(&h), 1);
}

#[test]
fn content_check_discards_a_result_when_the_network_changed_under_it() {
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S, replies);
    assert_eq!(h.content.count(), 1, "started on the tick it became due");
    // The gateway's hardware address changes before the result is read:
    // perhaps a different network, so the result is not this one's.
    h.net
        .macs
        .borrow_mut()
        .insert("192.168.1.1".into(), "aa:bb:cc:dd:ee:99".into());
    h.run_for(0.5, replies);
    assert_eq!(
        h.tests_recorded(),
        0,
        "a result from a changed network is dropped"
    );
}

/// A check that falls due while the machine has no default route does not
/// start, and starts once the route is back (2026-11-11). `route` keeps the
/// last network while there is none, so the old gate, `route.is_none()`,
/// let the check through: on a mesh that moved a laptop between bands, two
/// of a week's 252 checks started inside the half minute without a route
/// and were stored as that network's failed checks ("last check failed"
/// under Speed until the retry).
#[test]
fn a_check_due_without_a_route_waits_for_the_route() {
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S - 5.0, replies);
    assert_eq!(h.content.count(), 0);
    h.net.drop_route();
    for key in h.prober.keys() {
        h.refuse(&key);
    }
    h.run_blank(60.0);
    assert_eq!(h.d.state(), "no-route");
    assert_eq!(
        h.content.count(),
        0,
        "nothing to measure, and no network to file a failure under"
    );
    assert_eq!(h.tests_recorded(), 0);
    // One the person asks for waits as well, and the panel is told for what.
    std::fs::write(
        h.d.state_dir.join("panel-request.json"),
        format!(r#"{{"kind":"content-check","t":{}}}"#, h.now()),
    )
    .unwrap();
    h.run_blank(5.0);
    assert_eq!(h.content.count(), 0);
    assert_eq!(
        h.d.compose_live(h.now()).content.waiting_for.as_deref(),
        Some("no-network")
    );
    *h.net.route.borrow_mut() = Some(hopsense_core::platform::Route {
        iface: "eth0".into(),
        iface_index: 2,
        iface_id: "2".into(),
        kind: hopsense_core::platform::IfaceKind::Ethernet,
        gateway: Some("192.168.1.1".parse().unwrap()),
    });
    for key in h.prober.keys() {
        h.unrefuse(&key);
    }
    h.run_for(5.0, replies);
    assert_eq!(h.content.count(), 1, "the check it owed, on the network");
}

#[test]
fn content_check_retries_once_after_a_failure() {
    let mut h = harness(false);
    let first = T0 + CONTENT_AFTER_NETWORK_CHANGE_S;
    h.content.push(FakeContent::failed(first));
    h.content.push(FakeContent::failed(first + CONTENT_RETRY_S));
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 1.0, replies);
    assert_eq!(h.content.count(), 1);
    // The failure is a record with why, never a measurement (2026-09-25).
    let lines: Vec<String> = h
        .queued_lines()
        .into_iter()
        .filter(|l| l.starts_with("{\"type\":\"test\""))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let rec: TestRecord = serde_json::from_str(&lines[0]).unwrap();
    assert!(!rec.ok);
    assert_eq!(rec.down_mbps, None);
    assert_eq!(rec.failure.as_deref(), Some("down:http-429"));
    let fp = rec.network.fingerprint.clone();
    assert!(
        h.d.store
            .speed_history(&fp, None, first + 10.0)
            .unwrap()
            .is_empty(),
        "Speed never reads a failed check"
    );
    assert!(
        h.d.store
            .tests_on(&fp, None, "content", 10, first + 10.0)
            .unwrap()
            .is_empty()
    );
    assert!(h.d.content.retry_used);
    h.run_for(CONTENT_RETRY_S - 1.0, replies);
    assert_eq!(h.content.count(), 1, "not before the retry delay");
    h.run_for(2.0, replies);
    assert_eq!(h.content.count(), 2, "one retry");
    h.run_for(CONTENT_RETRY_S + 5.0, replies);
    assert_eq!(
        h.content.count(),
        2,
        "a second failure waits for the interval"
    );
}

/// The tray's Speed says why it is blank while the newest check failed,
/// and a check that passes after it takes the words away (backlog 18).
#[test]
fn the_snapshot_carries_why_the_newest_check_failed_until_one_passes() {
    let mut h = harness(false);
    let first = T0 + CONTENT_AFTER_NETWORK_CHANGE_S;
    h.content.push(FakeContent::failed(first));
    h.content
        .push(FakeContent::ok(200.0, 50.0, first + CONTENT_RETRY_S));
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 1.0, replies);
    let snap = h.d.shared.snapshot();
    assert_eq!(snap.speed_failure.as_deref(), Some("down:http-429"));
    assert_eq!(snap.speed.down_mbps, None, "nothing else counts yet");
    h.run_for(CONTENT_RETRY_S + 5.0, replies);
    assert_eq!(h.content.count(), 2, "the retry ran");
    let snap = h.d.shared.snapshot();
    assert_eq!(snap.speed_failure, None);
    assert!(snap.speed.down_mbps.is_some());
}

/// The rule the panel says it by: a failed newest check, until it is older
/// than the window Speed counts checks from.
#[test]
fn a_failed_check_explains_speed_only_while_it_could_have_counted() {
    let failed = FakeContent::failed(1_000.0);
    assert_eq!(
        speed_failure(Some(&failed), 1_000.0 + score::SPEED_FRESH_S).as_deref(),
        Some("down:http-429")
    );
    assert_eq!(
        speed_failure(Some(&failed), 1_001.0 + score::SPEED_FRESH_S),
        None
    );
    assert_eq!(
        speed_failure(Some(&FakeContent::ok(200.0, 50.0, 1_000.0)), 1_010.0),
        None
    );
    assert_eq!(speed_failure(None, 1_010.0), None);
}

/// The first check on the network at the line's 200 Mbps, then an hourly
/// one that reads `down` Mbps. Returns when that second one started.
fn a_low_hourly_check(h: &mut Harness, down: f64) -> f64 {
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 1.0, replies);
    assert_eq!(h.content.count(), 1, "the network's first check");
    let second = h.d.content.last_test + 3600.0;
    h.content.push(FakeContent::ok(down, 20.0, second));
    h.run_for(second - h.now() + 1.0, replies);
    assert_eq!(h.content.count(), 2, "the hourly check");
    second
}

/// A scheduled check under 60 % of the line's normal is checked again ten
/// minutes later rather than in an hour: one such reading among two set
/// Speed, and the person's own check made the score green again
/// (2026-10-07: on every sink, Speed resting on two checks was low a third
/// of the time, on three 11–17 %). Once: the confirmation asks for none.
#[test]
fn a_low_check_is_checked_again_ten_minutes_later_once() {
    let mut h = harness(false);
    let second = a_low_hourly_check(&mut h, 50.0);
    assert!(h.d.content.confirming.is_some(), "50 against 200 is low");
    assert_eq!(
        h.d.speed_now(h.now()).down_mbps,
        Some(50.0),
        "the lower of two"
    );
    h.content
        .push(FakeContent::ok(210.0, 40.0, second + CONTENT_CONFIRM_S));
    h.run_for(CONTENT_CONFIRM_S - 5.0, replies);
    assert_eq!(h.content.count(), 2, "not before the ten minutes");
    h.run_for(10.0, replies);
    assert_eq!(h.content.count(), 3, "checked again");
    assert_eq!(
        h.d.speed_now(h.now()).down_mbps,
        Some(200.0),
        "the middle of three: the one low reading no longer decides"
    );
    assert!(h.d.content.confirming.is_none());
    h.run_for(CONTENT_CONFIRM_S + 60.0, replies);
    assert_eq!(h.content.count(), 3, "and then the hourly cadence");
}

/// A line that really is slow stays slow: the confirmation reads low too,
/// Speed shows it, and no further check is asked for until the hour.
#[test]
fn a_slow_line_stays_slow_after_its_confirmation() {
    let mut h = harness(false);
    let second = a_low_hourly_check(&mut h, 50.0);
    h.content
        .push(FakeContent::ok(55.0, 20.0, second + CONTENT_CONFIRM_S));
    h.run_for(CONTENT_CONFIRM_S + 5.0, replies);
    assert_eq!(h.content.count(), 3);
    assert_eq!(h.d.speed_now(h.now()).down_mbps, Some(55.0));
    assert!(
        h.d.content.confirming.is_none(),
        "a confirmation asks for none"
    );
    h.run_for(30.0 * 60.0, replies);
    assert_eq!(h.content.count(), 3, "the next is a cadence later");
}

/// The way back (2026-10-09, a test laptop: 86, then 111, then 216 an
/// hour later, and the score stayed low until its owner's own check). A normal
/// reading under two low ones is checked again ten minutes later, and
/// Speed reads normal after it rather than an hour or more on.
#[test]
fn a_normal_reading_under_low_ones_is_checked_again_and_speed_recovers() {
    let mut h = harness(false);
    let second = a_low_hourly_check(&mut h, 50.0);
    h.content
        .push(FakeContent::ok(55.0, 20.0, second + CONTENT_CONFIRM_S));
    h.run_for(CONTENT_CONFIRM_S + 5.0, replies);
    assert_eq!(h.content.count(), 3, "the low one confirmed");
    // The next hourly check reads normal; two lows still outvote it.
    let back = h.d.content.last_test + 3600.0;
    h.content.push(FakeContent::ok(210.0, 40.0, back));
    h.run_for(back - h.now() + 1.0, replies);
    assert_eq!(h.content.count(), 4, "the hourly check");
    assert_eq!(
        h.d.speed_now(h.now()).down_mbps,
        Some(55.0),
        "the middle of 50, 55 and 210"
    );
    assert!(h.d.content.confirming.is_some(), "checked again");
    h.content
        .push(FakeContent::ok(205.0, 40.0, back + CONTENT_CONFIRM_S));
    h.run_for(CONTENT_CONFIRM_S + 5.0, replies);
    assert_eq!(h.content.count(), 5, "ten minutes later");
    assert_eq!(
        h.d.speed_now(h.now()).down_mbps,
        Some(205.0),
        "two normal readings outvote the low one left"
    );
    assert!(h.d.content.confirming.is_none(), "once, never a chain");
    h.run_for(30.0 * 60.0, replies);
    assert_eq!(h.content.count(), 5, "and then the hourly cadence");
}

/// A reading close to the line's own is not confirmed, nor the first on a
/// network (nothing to judge it by), nor one the person asked for: they
/// see it, and can run another.
#[test]
fn only_a_low_scheduled_check_with_a_normal_to_judge_it_by_is_confirmed() {
    let mut h = harness(false);
    a_low_hourly_check(&mut h, 150.0);
    assert!(
        h.d.content.confirming.is_none(),
        "150 against 200 is not low"
    );

    let mut first = harness(false);
    first.content.push(FakeContent::ok(
        40.0,
        10.0,
        T0 + CONTENT_AFTER_NETWORK_CHANGE_S,
    ));
    first.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 1.0, replies);
    assert_eq!(first.content.count(), 1);
    assert!(first.d.content.confirming.is_none(), "no normal yet");

    let mut asked = harness(false);
    asked.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 1.0, replies);
    let t = asked.now();
    asked.content.push(FakeContent::ok(40.0, 10.0, t));
    std::fs::write(
        asked.d.state_dir.join("panel-request.json"),
        format!(r#"{{"kind":"content-check","t":{t}}}"#),
    )
    .unwrap();
    asked.run_for(5.0, replies);
    assert_eq!(asked.content.count(), 2, "the person's check ran");
    assert_eq!(
        last_test_record(&asked)["asked"],
        serde_json::Value::Bool(true)
    );
    assert!(
        asked.d.content.confirming.is_none(),
        "theirs is not confirmed"
    );
}

/// Ten minutes on Linux before the first check after a move or a wake: the
/// one Linux laptop's checks in its first five minutes awake read half its
/// line, and from ten minutes on its normal (2026-10-07). Elsewhere the
/// waits stand.
#[test]
fn the_first_check_after_a_move_or_a_wake_waits_ten_minutes_on_linux() {
    let waits = (CONTENT_AFTER_NETWORK_CHANGE_S, CONTENT_AWAKE_BEFORE_S);
    if cfg!(target_os = "linux") {
        assert_eq!(waits, (600.0, 600.0));
    } else {
        assert_eq!(waits, (90.0, 120.0));
    }
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S - 1.0, replies);
    assert_eq!(h.content.count(), 0);
    h.run_for(2.0, replies);
    assert_eq!(h.content.count(), 1);
}

// ------------------------------------------------------------- Wi-Fi link

#[test]
fn link_events_reach_the_row_and_the_queue() {
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(61.0, replies);
    h.run_for(60.0, replies);
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert_eq!(row.link.kind, "wifi");
    assert_eq!(row.link.rssi_dbm, Some(-58));
    assert_eq!(row.link.band_mhz, Some(5180));
    assert_eq!(row.link.tx_rate_mbps, Some(400));
    let json = serde_json::to_string(&row).unwrap();
    assert!(!json.contains("02:00:00"), "no BSSID in a row: {json}");
    // A gap of six seconds, then back on another access point: the link
    // disconnected and connected again, and both reach the queue.
    h.net.set_link(None);
    h.run_for(6.0, replies);
    h.net.set_link(Some(wifi_link("02:00:00:00:00:02", 400.0)));
    h.run_for(2.0, replies);
    let ev = h.events();
    let dis = ev
        .iter()
        .find(|e| e.kind == "disassociate")
        .expect("a disconnection");
    assert!(
        dis.detail.starts_with("Disconnected \u{b7} "),
        "{}",
        dis.detail
    );
    assert!(dis.ended_ts.is_some(), "closed with its duration");
    let assoc = ev
        .iter()
        .find(|e| e.kind == "associate")
        .expect("and the link coming back");
    assert!(
        assoc.detail.starts_with("Connected \u{b7} "),
        "{}",
        assoc.detail
    );
    assert!(
        h.queued_lines()
            .iter()
            .any(|l| l.contains("\"kind\":\"associate\"")),
        "closed instantly, so queued at once"
    );
    assert!(
        !h.queued_lines().iter().any(|l| l.contains("reassociate")),
        "the old kind is retired"
    );
}

// --------------------------------------------------------- version notice

#[test]
fn version_notice_arrives_at_start_on_ingest_and_every_six_hours() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.sink.set_version_answer(Some(AgentVersion {
        latest: "9.9.9".into(),
        download_url: Some("http://127.0.0.1:1/dl".into()),
        sha256: None,
        notes_url: None,
        min_supported: None,
    }));
    h.d.start();
    assert_eq!(h.sink.version_calls(), 1, "asked at start");
    let u = h.d.update.clone().expect("notice kept");
    assert_eq!(u.latest, "9.9.9");
    assert!(u.available(AGENT_VERSION));
    assert_eq!(
        UpdateNotice::load(&h.d.store).unwrap().latest,
        "9.9.9",
        "persisted"
    );
    // The ingest response carries a newer notice.
    let mut resp = FakeSink::accepted(1);
    resp.agent = Some(AgentVersion {
        latest: "10.0.0".into(),
        download_url: Some("http://127.0.0.1:1/dl2".into()),
        sha256: None,
        notes_url: None,
        min_supported: Some("0.0.1".into()),
    });
    h.sink.push(Ok(resp));
    h.run_for(0.5, replies);
    assert_eq!(h.d.update.as_ref().unwrap().latest, "10.0.0");
    assert!(!h.d.update.as_ref().unwrap().required(AGENT_VERSION));
    // Six hours later it asks again; not before. Calm hours, in steps.
    h.run_calm_for(5.0 * 3600.0, 4.0, replies);
    assert_eq!(h.sink.version_calls(), 1);
    h.run_calm_for(3600.0 + 4.0, 4.0, replies);
    assert_eq!(h.sink.version_calls(), 2);
}

// --------------------------------------------------- updates (2026-09-16)

fn install_now(at: i64) -> hopsense_core::wire::InstallDirective {
    hopsense_core::wire::InstallDirective {
        mode: "now".into(),
        requested_at: Some(at),
    }
}

/// The envelope tells the sink what an instruction can do here, so the
/// owner's and operator's *Update now* is only offered where it works. A
/// build with no unattended updater says `notify`; the person's switch
/// says `off` whatever the build.
#[test]
fn the_envelope_says_what_this_agent_can_do_with_an_install() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.d.start();
    h.run_for(0.5, replies);
    let first = h.sink.requests();
    let expected = if cfg!(target_os = "macos") && crate::tray::update::available() {
        "unattended"
    } else {
        "notify"
    };
    assert_eq!(first.last().unwrap().can_update.as_deref(), Some(expected));

    crate::autoupdate::set_allowed(&h.d.store, false).unwrap();
    h.d.store.queue_push(TS + 60, "y").unwrap();
    h.run_for(120.0, replies);
    assert_eq!(
        h.sink.requests().last().unwrap().can_update.as_deref(),
        Some("off")
    );
}

/// The person at the machine wins over an owner's or operator's press,
/// and the press is answered in words on the device's own event list once,
/// not once a minute for as long as the request stands.
#[test]
fn a_requested_update_on_a_machine_with_updates_off_is_refused_once_and_said() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    crate::autoupdate::set_allowed(&h.d.store, false).unwrap();
    h.sink.set_version_answer(Some(AgentVersion {
        latest: "9.9.9".into(),
        download_url: Some("http://127.0.0.1:1/dl".into()),
        sha256: None,
        notes_url: None,
        min_supported: None,
    }));
    h.d.start();
    for _ in 0..3 {
        let mut resp = FakeSink::accepted(1);
        resp.install = Some(install_now(1_000));
        h.sink.push(Ok(resp));
    }
    h.d.store.queue_push(TS + 60, "y").unwrap();
    h.run_for(200.0, replies);
    let refusals: Vec<String> =
        h.d.store
            .events(1e9, 100, h.clock.now() + 1.0)
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == crate::autoupdate::EVENT_KIND)
            .map(|e| e.detail)
            .collect();
    assert_eq!(
        refusals,
        vec!["refused 9.9.9: updates are turned off on this machine".to_string()],
        "said once"
    );
}

/// An install that happened with nobody watching is said once on the
/// machine, by the version it installed (2026-09-18). A result for another
/// version, or a failure, is the device page's to show, not a notice.
#[test]
fn the_installed_version_says_it_was_updated_once() {
    let mut h = harness(true);
    let write = |h: &Harness, version: &str, outcome: &str| {
        std::fs::write(
            h.d.state_dir.join(crate::autoupdate::RESULT_FILE),
            format!(r#"{{"version":"{version}","outcome":"{outcome}","ts":1757300000}}"#),
        )
        .unwrap();
    };
    write(&h, AGENT_VERSION, "installed");
    h.run_for(2.0, replies);
    let told: Vec<_> =
        h.d.notifications
            .iter()
            .map(|n| n.summary.clone())
            .collect();
    assert_eq!(told, [format!("Updated to {AGENT_VERSION}")]);
    assert_eq!(
        h.notifier.titles(),
        [format!("Updated to {AGENT_VERSION}")],
        "on the desktop"
    );
    // And the menu and the panel say it for a day.
    h.d.last_live = 0.0;
    h.run_for(0.5, replies);
    let snap = h.d.shared.snapshot();
    let line = format!("Updated to {AGENT_VERSION}");
    assert_eq!(snap.updated.as_deref(), Some(line.as_str()));
    assert!(
        crate::tray::info_lines(&snap, false)
            .iter()
            .any(|(a, l)| *a == crate::tray::Action::Updated && *l == line),
        "{:?}",
        crate::tray::info_lines(&snap, false)
    );
    h.run_for(60.0, replies);
    assert_eq!(h.d.notifications.len(), 1, "once, not every tick");
    write(&h, "0.0.1", "installed");
    h.run_for(2.0, replies);
    // A failure of another version; one naming the running version is
    // the install it was (`autoupdate::reconcile`).
    write(&h, "99.0.0", "failed");
    h.run_for(2.0, replies);
    assert_eq!(h.d.notifications.len(), 1, "{:?}", h.d.notifications);
    // A day later the menu is back to its usual lines.
    let at = h.now() - UPDATED_SHOWN_S - 1.0;
    h.d.updated = h.d.updated.take().map(|(l, _)| (l, at));
    h.d.last_live = 0.0;
    h.run_for(0.5, replies);
    assert_eq!(h.d.shared.snapshot().updated, None);
}

/// What the updater left behind is reported by the agent that runs after
/// it, as an event, and the file does not outlive the report.
#[test]
fn an_update_outcome_left_by_the_updater_becomes_an_event() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    std::fs::write(
        h.d.state_dir.join(crate::autoupdate::RESULT_FILE),
        br#"{"version":"0.1.20","outcome":"failed","message":"The update server returned 503 Service Unavailable.","ts":1757300000}"#,
    )
    .unwrap();
    h.d.start();
    h.run_for(2.0, replies);
    assert!(!h.d.state_dir.join(crate::autoupdate::RESULT_FILE).exists());
    // Queued, and by now uploaded: it is in what the sink was sent.
    let sent: Vec<String> = h
        .sink
        .requests()
        .into_iter()
        .flat_map(|r| r.lines)
        .collect();
    assert!(
        sent.iter().any(|l| l.contains("\"agent-update\"")
            && l.contains("failed 0.1.20: The update server returned 503")),
        "{sent:?}"
    );
}

/// The helper swapped the app, started it and gave up before it reported
/// healthy, leaving "failed"; the agent that reads the file is the app it
/// installed, so the sink hears an install, with the delay (2026-09-20).
#[test]
fn a_failure_the_running_agent_disproves_reaches_the_sink_as_the_install() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let ts = T0 as i64 - 29;
    std::fs::write(
        h.d.state_dir.join(crate::autoupdate::RESULT_FILE),
        format!(
            r#"{{"version":"unknown","outcome":"failed","message":"Recovery files: /Applications/.hopsense-update-q0XfmH: {}. Open the app and check System Settings → General → Login Items.","mode":"attended","ts":{ts}}}"#,
            crate::autoupdate::INSTALLED_BUT_UNHEARD
        ),
    )
    .unwrap();
    h.d.start();
    h.run_for(2.0, replies);
    let sent: Vec<String> = h
        .sink
        .requests()
        .into_iter()
        .flat_map(|r| r.lines)
        .collect();
    let expected = format!(
        "installed {AGENT_VERSION} by hand: the helper did not see it start; it was running 29 s after giving up"
    );
    assert!(
        sent.iter()
            .any(|l| l.contains("\"agent-update\"") && l.contains(&expected)),
        "{sent:?}"
    );
    assert!(
        !sent.iter().any(|l| l.contains("failed unknown")),
        "the disproved failure was not sent: {sent:?}"
    );
    // Nor said: the person asked for it, and it worked.
    let told: Vec<String> =
        h.d.notifications
            .iter()
            .map(|n| n.summary.clone())
            .collect();
    assert!(
        !told.iter().any(|t| t.contains("did not finish")),
        "{told:?}"
    );
    assert_eq!(told, [format!("Updated to {AGENT_VERSION}")]);
}

/// The helper replaced the app, and starting it failed: its result says
/// "failed" for the version that is now running, in words that are not the
/// marker. The running version was installed.
#[test]
fn a_failed_start_after_the_swap_reaches_the_sink_and_the_person_as_the_install() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let ts = T0 as i64 - 40;
    std::fs::write(
        h.d.state_dir.join(crate::autoupdate::RESULT_FILE),
        format!(
            r#"{{"version":"{AGENT_VERSION}","outcome":"failed","message":"Recovery files: /Applications/.hopsense-update-a1B2c3: The update is installed; open the app to resume measurement.: launchctl bootstrap failed","mode":"attended","ts":{ts}}}"#
        ),
    )
    .unwrap();
    h.d.start();
    h.run_for(2.0, replies);
    let sent: Vec<String> = h
        .sink
        .requests()
        .into_iter()
        .flat_map(|r| r.lines)
        .collect();
    let installed = format!("installed {AGENT_VERSION} by hand");
    assert!(
        sent.iter()
            .any(|l| l.contains("\"agent-update\"") && l.contains(&installed)),
        "{sent:?}"
    );
    assert!(
        !sent.iter().any(|l| l.contains("\"failed ")),
        "no failure was sent: {sent:?}"
    );
    let told: Vec<String> =
        h.d.notifications
            .iter()
            .map(|n| n.summary.clone())
            .collect();
    assert_eq!(told, [format!("Updated to {AGENT_VERSION}")]);
}

#[test]
fn four_twenty_six_stops_uploads_and_flags_update_required() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.sink.push(Err(WireError::AgentTooOld {
        min_supported: "99.0.0".into(),
        agent: None,
    }));
    h.d.start();
    h.run_for(0.5, replies);
    assert!(h.d.too_old);
    assert!(h.d.update.as_ref().unwrap().required(AGENT_VERSION));
    h.run_for(180.0, replies);
    assert_eq!(h.sink.calls(), 1, "no further uploads");
    assert!(h.rows() >= 2, "still measuring");
    assert!(h.shared.snapshot().too_old, "the tray is told");
}

// ------------------------------------------------------------------ pause

#[test]
fn retired_protocol_keeps_measurements_and_queue_and_recovers_on_acceptance() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.sink.push(Err(WireError::ProtocolRetired { min: 2 }));
    h.d.start();
    h.run_for(180.0, replies);
    assert!(h.shared.snapshot().too_old);
    assert_eq!(h.sink.calls(), 1);
    assert!(h.rows() >= 2);
    assert!(h.queued_lines().iter().any(|line| line == "x"));
    assert_eq!(
        h.d.store
            .meta_get(META_INCOMPATIBLE_VERSION)
            .unwrap()
            .as_deref(),
        Some(AGENT_VERSION)
    );
    h.d.upload_not_before = 0.0;
    h.d.last_upload_try = 0.0;
    h.run_for(3.0, replies);
    assert!(!h.d.too_old);
    assert_eq!(
        h.d.store
            .meta_get(META_INCOMPATIBLE_VERSION)
            .unwrap()
            .as_deref(),
        Some("")
    );
}

#[test]
fn compatibility_warning_survives_restart_but_not_an_upgrade() {
    let current = harness_with(true, T0, |s| {
        s.meta_set(META_INCOMPATIBLE_VERSION, AGENT_VERSION)
            .unwrap()
    });
    assert!(current.d.too_old);
    let upgraded = harness_with(true, T0, |s| {
        s.meta_set(META_INCOMPATIBLE_VERSION, "0.0.1").unwrap()
    });
    assert!(!upgraded.d.too_old);
}

#[test]
fn required_update_keeps_the_download_details_from_the_rejection() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.sink.push(Err(WireError::AgentTooOld {
        min_supported: "99.0.0".into(),
        agent: Some(Box::new(AgentVersion {
            latest: "99.1.0".into(),
            min_supported: Some("99.0.0".into()),
            download_url: Some("http://127.0.0.1:1/download/macos/arm64".into()),
            sha256: None,
            notes_url: None,
        })),
    }));
    h.d.start();
    h.run_for(1.0, replies);
    let notice = h.d.update.as_ref().unwrap();
    assert_eq!(notice.latest, "99.1.0");
    assert_eq!(
        notice.download_url.as_deref(),
        Some("http://127.0.0.1:1/download/macos/arm64")
    );
}

/// The harness is enrolled with `http://127.0.0.1:1`; these are addresses
/// no answer from it may make the tray open.
const HOSTILE_DOWNLOADS: &[&str] = &[
    "file:///C:/Windows/System32/calc.exe",
    "javascript:alert(1)",
    "x-custom-handler://sink.example/run",
    "https://evil.example/setup.exe",
    "http://127.0.0.1:2/download/windows/x86_64",
    "http://user:pw@127.0.0.1:1/download/windows/x86_64",
];

fn version(latest: &str, download: &str) -> AgentVersion {
    AgentVersion {
        latest: latest.into(),
        download_url: Some(download.into()),
        sha256: None,
        notes_url: Some(download.into()),
        min_supported: None,
    }
}

#[test]
fn a_hostile_download_address_from_the_sink_is_never_kept() {
    for hostile in HOSTILE_DOWNLOADS {
        let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
        h.sink.set_version_answer(Some(version("9.9.9", hostile)));
        h.d.start();
        let u = h.d.update.clone().expect("the version news is kept");
        assert_eq!(u.latest, "9.9.9");
        assert_eq!(u.download_url, None, "{hostile} kept from GET /v1/version");
        assert_eq!(u.notes_url, None, "{hostile} kept as release notes");
        let stored = UpdateNotice::load(&h.d.store).unwrap();
        assert_eq!(stored.download_url, None, "{hostile} stored");
        h.run_for(2.0, replies);
        let published = h.shared.snapshot().update.expect("the tray is told");
        assert_eq!(published.download_url, None, "{hostile} reached the tray");
    }
}

#[test]
fn a_hostile_answer_does_not_erase_the_last_good_download_address() {
    let good = "http://127.0.0.1:1/download/windows/x86_64";
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.sink.set_version_answer(Some(version("9.9.9", good)));
    h.d.start();
    assert_eq!(
        h.d.update.as_ref().unwrap().download_url.as_deref(),
        Some(good)
    );
    // The same release, now with a hostile address, on an ingest answer.
    let mut resp = FakeSink::accepted(1);
    resp.agent = Some(version("9.9.9", "file:///etc/passwd"));
    h.sink.push(Ok(resp));
    h.run_for(0.5, replies);
    assert_eq!(h.sink.calls(), 1, "the ingest answer was read");
    assert_eq!(
        h.d.update.as_ref().unwrap().download_url.as_deref(),
        Some(good),
        "the good address stays"
    );
    assert_eq!(
        UpdateNotice::load(&h.d.store)
            .unwrap()
            .download_url
            .as_deref(),
        Some(good)
    );
}

#[test]
fn a_rejection_carrying_a_hostile_download_address_keeps_none() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.sink.push(Err(WireError::AgentTooOld {
        min_supported: "99.0.0".into(),
        agent: Some(Box::new(AgentVersion {
            min_supported: Some("99.0.0".into()),
            ..version("99.1.0", "file:///etc/passwd")
        })),
    }));
    h.d.start();
    h.run_for(1.0, replies);
    let notice = h.d.update.as_ref().unwrap();
    assert!(notice.required(AGENT_VERSION), "still told it is too old");
    assert_eq!(notice.download_url, None);
}

/// Addresses stored by an agent from before the policy, or edited on disk,
/// meet the same rule when they are read back.
#[test]
fn stored_hostile_addresses_never_reach_the_tray_or_the_panel() {
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_DASHBOARD_URL, "file:///etc/passwd")
            .unwrap();
        UpdateNotice {
            latest: "9.9.9".into(),
            download_url: Some("https://evil.example/setup.exe".into()),
            ..UpdateNotice::default()
        }
        .save(s);
        s.queue_push(TS, "x").unwrap();
    });
    assert_eq!(
        h.d.update.as_ref().unwrap().download_url,
        None,
        "vetted on load"
    );
    h.d.start();
    h.run_for(5.0, replies);
    let snap = h.shared.snapshot();
    assert_eq!(snap.dashboard_url, None, "the tray's Open dashboard");
    assert_eq!(snap.update.and_then(|u| u.download_url), None);
    let live: crate::live::Live =
        serde_json::from_str(&std::fs::read_to_string(h._dir.path().join("live.json")).unwrap())
            .unwrap();
    assert_eq!(live.tray.dashboard_url, None, "the panel's button");
}

#[test]
fn pause_stops_probes_keeps_uploading_and_resume_rebuilds() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.d.start();
    h.run_for(100.5, replies);
    assert_eq!(h.rows(), 1);
    let spawned = h.prober.spawn_count();
    h.shared.pause_for(h.now(), PAUSE_S);
    h.run_for(1.0, replies);
    assert!(h.d.paused);
    assert_eq!(h.d.state(), "paused");
    assert!(h.d.local_probe.is_none(), "the gateway probe is stopped");
    h.d.store.queue_push(TS + 5, "y").unwrap();
    h.d.last_upload_try = 0.0;
    h.run_for(120.0, replies);
    assert_eq!(h.rows(), 1, "no minute rows while paused");
    assert_eq!(
        h.d.store.queue_len().unwrap(),
        0,
        "queued lines still upload"
    );
    assert!(h.shared.snapshot().paused);
    h.shared.resume();
    h.run_for(1.0, replies);
    assert!(!h.d.paused);
    assert!(h.prober.spawn_count() > spawned, "probes rebuilt on resume");
    h.run_for(120.0, replies);
    assert_eq!(h.rows(), 2, "measuring again");
    // The hour runs out by itself too.
    h.shared.pause_for(h.now(), 10.0);
    h.run_for(1.0, replies);
    assert!(h.d.paused);
    h.run_for(10.0, replies);
    assert!(!h.d.paused, "resumed when the pause expired");
    // Quit from the tray ends the loop.
    h.shared.quit();
    h.run_for(0.5, replies);
    assert!(!h.d.running.load(Ordering::Relaxed));
}

// ---------------------------------------------------- malicious sink (M4)

#[test]
fn a_config_whose_hostname_resolves_to_a_private_address_is_rejected_and_the_old_one_kept() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.net.set_dns("internal.corp.example", &["10.0.0.1"]);
    let mut cfg = config_v(5, "198.51.100.9", false);
    cfg.internet.push(InstrumentCfg {
        sni: None,
        path: None,
        observed: false,
        key: "tcp-internal".into(),
        kind: Kind::Tcp,
        target: "internal.corp.example".into(),
        port: Some(443),
    });
    assert!(
        cfg.validate().is_ok(),
        "literal rules alone pass a hostname"
    );
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(cfg);
    h.sink.push(Ok(resp));
    h.d.start();
    let version = h.d.probe_config.version;
    let spawned = h.prober.spawn_count();
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, version, "the config was refused");
    assert_eq!(
        h.prober.spawn_count(),
        spawned,
        "no rebuild, nothing probed"
    );
    assert!(
        !h.prober.keys().contains(&"tcp-internal".to_string()),
        "the internal host was never probed"
    );
    assert_eq!(h.d.store.meta_get(META_PROBE_CONFIG).unwrap(), None);
}

/// Security review S12: an edge target this machine reaches directly on its
/// own network is a neighbour, not the ISP's edge. It is not probed and the
/// rest are; on another network, where the same address is beyond the
/// router, it is probed again at the rebuild the change makes.
#[test]
fn an_edge_target_on_this_machines_own_network_is_not_probed() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.net
        .lan
        .borrow_mut()
        .insert("203.0.113.10".parse().unwrap());
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(config_v(2, "198.51.100.9", true));
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, 2);
    let keys = h.prober.keys();
    assert!(
        !keys.contains(&"icmp-edge".to_string()),
        "the neighbour is not probed: {keys:?}"
    );
    assert!(
        keys.contains(&"tcp-anchor".to_string()),
        "the rest still run: {keys:?}"
    );

    h.net.lan.borrow_mut().clear();
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    let before = h.prober.spawn_count();
    h.run_for(61.0, replies); // the route change rebuilds the probes
    let after: Vec<String> = h
        .prober
        .spawned
        .borrow()
        .iter()
        .skip(before)
        .map(|s| s.key.clone())
        .collect();
    assert!(
        after.contains(&"icmp-edge".to_string()),
        "beyond the router on this network: probed again {after:?}"
    );
}

#[test]
fn targets_are_re_vetted_on_every_rebuild_and_a_turned_name_is_left_out() {
    // A name that vetted clean at apply time later resolves to a private
    // address: at the next rebuild that instrument is not started, the
    // rest are.
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.net.set_dns("pool.example", &["203.0.113.40"]);
    let mut cfg = config_v(6, "198.51.100.9", false);
    cfg.internet.push(InstrumentCfg {
        sni: None,
        path: None,
        observed: false,
        key: "tcp-pool".into(),
        kind: Kind::Tcp,
        target: "pool.example".into(),
        port: Some(443),
    });
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(cfg);
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, 6);
    let last = h
        .prober
        .spawned
        .borrow()
        .iter()
        .rev()
        .find(|s| s.key == "tcp-pool")
        .cloned()
        .expect("started while clean");
    assert_eq!(
        last.target, "203.0.113.40:443",
        "the handshake goes to the vetted address, not the name"
    );
    // DNS turns: the same name now answers with a private address.
    h.net.set_dns("pool.example", &["10.0.0.7"]);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    let before = h.prober.spawn_count();
    h.run_for(61.0, replies); // the route change rebuilds the probes
    assert!(h.prober.spawn_count() > before, "rebuilt");
    let after: Vec<String> = h
        .prober
        .spawned
        .borrow()
        .iter()
        .skip(before)
        .map(|s| s.key.clone())
        .collect();
    assert!(after.contains(&"icmp-anchor".to_string()), "{after:?}");
    assert!(
        !after.contains(&"tcp-pool".to_string()),
        "the turned name is left out at the rebuild: {after:?}"
    );
    assert_eq!(h.d.probe_config.version, 6, "the config itself is kept");
}

#[test]
fn a_config_beyond_the_instrument_cap_is_refused_before_any_thread_is_spawned() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let mut cfg = config_v(7, "198.51.100.9", false);
    for i in 0..20 {
        cfg.internet.push(InstrumentCfg {
            sni: None,
            path: None,
            observed: false,
            key: format!("flood-{i}"),
            kind: Kind::Tcp,
            target: format!("203.0.113.{}", 50 + i),
            port: Some(443),
        });
    }
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(cfg);
    h.sink.push(Ok(resp));
    h.d.start();
    let spawned = h.prober.spawn_count();
    h.run_for(0.5, replies);
    assert_eq!(h.prober.spawn_count(), spawned);
    assert!(h.prober.keys().iter().all(|k| !k.starts_with("flood-")));
}

// ------------------------------------------------- sink unreachable notice

#[test]
fn more_than_three_consecutive_failures_say_sink_unreachable_since_when() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    // A sink that does not answer. (A 503 with Retry-After stood in here
    // until 2026-09-13; that is a sink answering, and no longer counts.)
    for _ in 0..5 {
        h.sink
            .push(Err(WireError::Network("connection refused".into())));
    }
    h.d.start();
    let mut first_failure_at = None;
    for attempt in 1..=5 {
        let due = f64::max(
            h.d.upload_not_before,
            h.d.last_upload_try + h.d.upload_limits.interval_s as f64,
        );
        if due > h.now() {
            h.clock.set(due);
        }
        h.clock.advance(TICK_S);
        let t = h.now();
        h.d.tick(t);
        if attempt == 1 {
            first_failure_at = Some(t);
        }
        assert_eq!(h.d.upload_failures, attempt);
        if attempt <= UNREACHABLE_AFTER_FAILURES {
            assert_eq!(h.d.unreachable_note(), None, "not yet at {attempt}");
        } else {
            let note = h.d.unreachable_note().expect("past the threshold");
            assert!(note.starts_with("sink unreachable since "), "{note}");
            assert!(
                note.ends_with(&format!("({attempt} failed uploads)")),
                "{note}"
            );
        }
    }
    assert_eq!(
        h.d.upload_failing_since, first_failure_at,
        "since the first failure, not the fourth"
    );
    // Persisted for `status`, and on the tray's snapshot.
    assert_eq!(
        h.d.store.meta_get(META_UPLOAD_FAILURES).unwrap().as_deref(),
        Some("5")
    );
    h.run_for(2.0, replies);
    assert!(h.shared.snapshot().unreachable.is_some());
    // One success clears it.
    let due = f64::max(h.d.upload_not_before, h.d.last_upload_try + 60.0) + TICK_S;
    h.clock.set(due);
    h.d.tick(due);
    assert_eq!(h.d.upload_failures, 0);
    assert_eq!(h.d.unreachable_note(), None);
    assert_eq!(
        h.d.store.meta_get(META_UPLOAD_FAILURES).unwrap().as_deref(),
        Some("0")
    );
    assert_eq!(
        unreachable_text(18 * 3600 + 48 * 60 + 7, 5),
        "sink unreachable since 18:48 UTC (5 failed uploads)"
    );
}

// ----------------------------------------------------- unenrolled notice

#[test]
fn an_unenrolled_start_names_the_state_directory_and_an_enrolled_one_says_nothing() {
    let dir = std::path::Path::new("/home/ana/.local/state/hopsense-typo");
    let named = |name: &str, slug: &str| -> crate::config::Brand {
        toml::from_str(&format!("name = '{name}'\nslug = '{slug}'\n")).unwrap()
    };
    let hopsense = crate::config::Brand {
        home_services: vec![crate::config::HomeService {
            region: "Europe".into(),
            url: "https://eu.acme.example".into(),
            ..Default::default()
        }],
        ..named("HopSense", "hopsense")
    };
    let notice = startup_notice(false, dir, &hopsense, "hopsense-agent")
        .expect("a warning when not enrolled");
    assert_eq!(
        notice,
        (
            true,
            "not enrolled: measuring locally only; enrol with \"hopsense-agent --state-dir /home/ana/.local/state/hopsense-typo enrol --code XXXX-XXXX --sink <url>\"".to_string()
        )
    );
    assert_eq!(startup_notice(true, dir, &hopsense, "hopsense-agent"), None);
    // A brand with nothing to connect to (an engine, design/engine.md)
    // hints at no enrolment, and it is not a warning.
    let engine = crate::config::Brand {
        engine: true,
        ..named("Nexthop", "nexthop-engine")
    };
    assert_eq!(
        startup_notice(false, dir, &engine, "nexthop-engine"),
        Some((false, "not enrolled: measuring locally only".to_string()))
    );
    // A brand with a sink of its own still names the command it was started by.
    let isp = crate::config::Brand {
        default_sink: "https://sink.acme.example".into(),
        ..named("Acme", "acme")
    };
    let (warn, words) = startup_notice(false, dir, &isp, "acme-agent").unwrap();
    assert!(
        warn && words.contains("\"acme-agent --state-dir"),
        "{words}"
    );
    // And the snapshot the tray reads says so too.
    let mut h = harness(false);
    h.run_for(2.5, replies);
    let snap = h.shared.snapshot();
    assert!(!snap.enrolled);
    assert_eq!(snap.last_upload_ts, None);
}

// ------------------------------------------------- what the tray is given

#[test]
fn the_published_snapshot_carries_the_figures_the_tray_draws() {
    // A minute of replies plus a content check: the snapshot should hold an
    // index with its band, the three legs, the loss, and the speed with its
    // age — the four lines' inputs, from the same ported scoring the sink
    // uses.
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.d.start();
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
    let snap = h.shared.snapshot();
    assert!(snap.has_data, "a minute has been measured");
    assert_eq!(
        snap.index,
        Some(100),
        "8 ms of lag with no loss and no outage scores at the top"
    );
    assert_eq!(snap.band.as_deref(), Some("excellent"));
    assert_eq!(snap.legs.local_ms, Some(8.0));
    assert_eq!(snap.legs.isp_ms, None, "no edge instrument configured");
    assert_eq!(
        snap.legs.internet_ms,
        Some(0.0),
        "internet minus a gateway just as fast"
    );
    assert_eq!(snap.loss, Some(0.0));
    assert!(!snap.legs.wireless, "the fake route is ethernet");
    assert_eq!(snap.speed.down_mbps, Some(200.0), "from the content check");
    assert_eq!(snap.speed.up_mbps, Some(40.0));
    assert!(snap.speed.at.is_some());
    assert!(!snap.speed.scored, "one check is under the sample floor");

    // And the lines the tray would draw from it.
    let lines: Vec<String> = crate::tray::info_lines(&snap, false)
        .into_iter()
        .map(|(_, l)| l)
        .collect();
    // A 100 index: nothing to explain, so nothing is blamed, whatever
    // the split says.
    assert_eq!(lines[0], "Your connection is fine");
    assert_eq!(lines[1], "Router 8.0 ms", "the fake route is ethernet");
    assert_eq!(
        lines[2], "Past router 0.0 ms",
        "no edge instrument, no ISP hop: everything past the router"
    );
    assert_eq!(
        lines[3], "Round trip 8.0 ms",
        "the internet's median, the loss over budget"
    );
    assert_eq!(lines[4].chars().count(), 20, "twenty blocks: {}", lines[4]);
    assert!(
        lines[4].chars().all(|c| c == '\u{2581}' || c == ' '),
        "a steady hour is flat, and an unmeasured bucket is a space: {}",
        lines[4]
    );
    // The caption moved to the tooltip on 2026-09-10 and the speed on
    // 2026-09-14, so the sparkline is the last line; the check still
    // reaches the tooltip.
    assert_eq!(lines.len(), 5, "{lines:?}");
    assert!(
        crate::tray::speed_long(&snap).starts_with("Speed 200 \u{2193} / 40 \u{2191} Mbps"),
        "{}",
        crate::tray::speed_long(&snap)
    );

    // An outage withholds the index rather than scoring the window before it.
    h.run_for(12.0, |_| None);
    let down = h.shared.snapshot();
    assert_eq!(down.state, "local-down");
    assert_eq!(down.index, None, "withheld while a leg is confirmed down");
    assert_eq!(crate::tray::experience_line(&down), "Router unreachable");
    assert!(
        down.outage_since.is_some(),
        "the onset is published so a wan outage can say since when"
    );
}

// ------------------------------------ live.json and the tray agree

#[test]
fn the_operators_window_and_the_tray_never_disagree() {
    // One fake state, two surfaces: `live.json` and the tray model must
    // say the same things about the same running agent. They drifted once
    // because each read the store separately.
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_TENANT, "Example ISP").unwrap();
        s.meta_set(META_DASHBOARD_URL, "http://127.0.0.1:1/d/abc")
            .unwrap();
        s.queue_push(TS, "x").unwrap();
    });
    h.d.start();
    h.run_for(95.0, replies);

    let live: crate::live::Live =
        serde_json::from_str(&std::fs::read_to_string(h._dir.path().join("live.json")).unwrap())
            .unwrap();
    let snap = h.shared.snapshot();

    // The enrolment details reach both.
    assert!(live.tray.enrolled);
    assert_eq!(live.tray.enrolled, snap.enrolled);
    assert_eq!(live.tray.device_id, snap.device_id);
    assert_eq!(live.tray.tenant.as_deref(), Some("Example ISP"));
    assert_eq!(live.tray.tenant, snap.tenant);
    assert_eq!(
        live.tray.dashboard_url.as_deref(),
        Some("http://127.0.0.1:1/d/abc"),
        "the field that was null while `status` had it"
    );
    assert_eq!(live.tray.dashboard_url, snap.dashboard_url);

    // The score and the words.
    assert_eq!(live.tray.index, snap.index);
    assert!(
        live.tray.index.is_some(),
        "an enrolled, measuring agent has one"
    );
    assert_eq!(live.tray.band, snap.band);
    assert_eq!(live.tray.paused, snap.paused);
    assert_eq!(live.tray.sink_unreachable, snap.unreachable);
    assert_eq!(live.tray.verdict, crate::tray::experience_line(&snap));
    assert_eq!(
        live.tray.tooltip,
        crate::tray::model(
            &snap,
            &crate::config::brand().name,
            crate::daemon::AGENT_VERSION,
            crate::tray::Caps::NONE
        )
        .tooltip,
        "the whole hover surface, not a sentence rebuilt here"
    );
    assert!(live.tray.tooltip.contains('\n'), "{:?}", live.tray.tooltip);

    // And every menu line, in order, in their long forms: an assistant
    // reads them, and no menu.
    let lines: Vec<String> = crate::tray::info_lines(&snap, true)
        .into_iter()
        .map(|(_, l)| l)
        .collect();
    assert_eq!(live.tray.lines, lines);
    assert_eq!(live.tray.lines[0], live.tray.verdict);
    assert!(live.tray.lines.len() >= 5, "{:?}", live.tray.lines);

    // The keys that were there before are still there.
    assert!(live.internet.count > 0);
    assert!(live.upload.enrolled);
    assert_eq!(live.probe_config_version, h.d.probe_config.version);
}

// ------------------------------------- the two labels beside the identity

/// A body the trace path really answers with, address from RFC 5737.
const TRACE_BODY: &str =
    "fl=123f45\nh=speed.cloudflare.com\nip=203.0.113.9\nts=1757300100.12\ncolo=BOM\nloc=IN\n";

fn traced(started: f64) -> ContentResult {
    ContentResult {
        trace: hopsense_core::trace::parse_trace(TRACE_BODY),
        ..FakeContent::ok(200.0, 20.0, started)
    }
}

#[test]
fn the_gateway_address_rides_along_with_the_fingerprint() {
    // A label for the person reading their own page and for a support
    // desk to read out loud. The fingerprint stays the identity.
    let mut h = harness(true);
    h.run_for(135.0, replies);
    let line = h.minute_lines().into_iter().next().unwrap();
    assert!(line.contains("\"gateway\":\"192.168.1.1\""), "{line}");
    assert!(line.contains("\"fingerprint\":"), "{line}");
    // And it follows the route rather than being remembered. The route is
    // re-read at a flush and the row written there still describes the
    // samples it holds, so the new address appears one minute later.
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.run_for(121.0, replies);
    let last = h.minute_lines().pop().unwrap();
    assert!(last.contains("\"gateway\":\"10.0.0.1\""), "{last}");
}

#[test]
fn the_public_address_is_absent_until_a_trace_confirms_it() {
    // The fetch fails (the fake answers no trace by default): the field is
    // simply not on the wire. Nothing is invented, and no address the sink
    // observed is echoed back at it.
    let mut h = harness(true);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 60.0, replies);
    assert_eq!(h.content.count(), 1, "the check ran");
    for line in h.uploaded_lines() {
        assert!(!line.contains("\"public\""), "{line}");
    }
    assert!(h.d.public.is_none());
}

#[test]
fn a_confirmed_trace_becomes_the_public_label_on_the_next_row() {
    let mut h = harness(true);
    h.content.push(traced(T0 + CONTENT_AFTER_NETWORK_CHANGE_S));
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 120.0, replies);
    let line = h.minute_lines().pop().unwrap();
    assert!(
        line.contains("\"public\":{\"ip\":\"203.0.113.9\",\"country\":\"IN\",\"colo\":\"BOM\"}"),
        "{line}"
    );
}

/// design/dns.md: the check's first request reaches the
/// test record by phase, and a connect a SYN retransmit rescued withholds
/// every figure it is inside while the lookup stands.
#[test]
fn the_first_request_phases_ride_on_the_test_record_and_a_rescued_connect_is_withheld() {
    let phases = |connect_ms: f64| hopsense_core::content::RequestPhases {
        dns_ms: 18.4,
        http: hopsense_core::probe::http::Phases {
            connect_ms,
            tls_ms: 24.0,
            wait_ms: 38.5,
            total_ms: connect_ms + 62.5,
        },
    };
    let mut h = harness(true);
    h.content.push(ContentResult {
        first_request: Some(phases(9.1)),
        ..FakeContent::ok(200.0, 20.0, T0 + CONTENT_AFTER_NETWORK_CHANGE_S)
    });
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 60.0, replies);
    let test = h
        .uploaded_lines()
        .into_iter()
        .chain(h.queued_lines())
        .find(|l| l.starts_with("{\"type\":\"test\""))
        .expect("a test record");
    for field in [
        "\"dns_ms\":18.4",
        "\"connect_ms\":9.1",
        "\"tls_ms\":24.0",
        "\"wait_ms\":38.5",
        "\"ttfb_ms\":71.6",
    ] {
        assert!(test.contains(field), "{field} in {test}");
    }

    // The pool answers in 8 ms; a 1009 ms connect is a timer.
    let mut h = harness(true);
    h.content.push(ContentResult {
        first_request: Some(phases(1009.0)),
        ..FakeContent::ok(200.0, 20.0, T0 + CONTENT_AFTER_NETWORK_CHANGE_S)
    });
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 60.0, replies);
    let test = h
        .uploaded_lines()
        .into_iter()
        .chain(h.queued_lines())
        .find(|l| l.starts_with("{\"type\":\"test\""))
        .expect("a test record");
    assert!(test.contains("\"dns_ms\":18.4"), "{test}");
    for field in ["connect_ms", "tls_ms", "wait_ms", "ttfb_ms"] {
        assert!(!test.contains(field), "{field} withheld: {test}");
    }
}

#[test]
fn a_failed_trace_leaves_the_last_answer_standing_and_a_new_network_drops_it() {
    // The reference's rule: a check that could not prove the internet
    // leaves the last address standing, and the route is what invalidates
    // it. Here the second check answers nothing, and the third runs on a
    // different network.
    let mut h = harness(true);
    h.content.push(traced(T0 + CONTENT_AFTER_NETWORK_CHANGE_S));
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 120.0, replies);
    let seen = |h: &mut Harness| -> bool {
        h.minute_lines()
            .pop()
            .is_some_and(|l| l.contains("203.0.113.9"))
    };
    assert!(seen(&mut h));

    // An hour on, a check whose trace fetch failed.
    h.run_for(3600.0, replies);
    assert_eq!(h.content.count(), 2);
    assert!(seen(&mut h), "the last answer still describes this network");

    // A different gateway is a different network: the address goes at once,
    // without waiting for a check to confirm the new one.
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.run_for(121.0, replies);
    assert!(!seen(&mut h), "a new route invalidates the address");
    assert!(
        h.d.public.is_some(),
        "kept against the old fingerprint, published on no network"
    );
}

#[test]
fn nothing_scored_or_tagged_reads_the_public_address() {
    // It is a label, never an input. The sink decides on-net from the
    // source address it observed, server-side, because a client-claimed
    // address must not be able to move a device into a tenant's view.
    // This is a source check rather than a behaviour one: the rule is
    // "no reader", and a reader that appeared would otherwise only show
    // up as a wrong number much later.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    let scoring = [
        "model/src/score.rs",
        "core/src/minute.rs",
        "model/src/leg.rs",
        "model/src/merged.rs",
        "model/src/series.rs",
        "model/src/load.rs",
        "model/src/bench.rs",
        "core/src/fingerprint.rs",
        "agent/src/reportbuild.rs",
    ];
    for rel in scoring {
        let path = root.join(rel);
        let src = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        for (n, line) in src.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            // A read is a field access or the type; writing `public: None`
            // in a record literal is not one.
            assert!(
                !code.contains(".public") && !code.contains("PublicAddr"),
                "{rel}:{} reads the public address: {line}",
                n + 1
            );
        }
    }
}

/// The fault this catches: a Mac subscriber enrols from the tray's
/// dialog, and the loop keeps the identity it read when the process
/// started. It goes on measuring into a local history nobody reads, the
/// icon stays grey, and the only cure is to quit a menu-bar app and find
/// it again in Applications. Nobody would; the enrolment would look
/// broken.
///
/// The dialog writes the identity and asks the loop to re-read it. This
/// is the loop's half, on a fake clock with no network in it.
#[test]
fn enrolling_while_the_loop_runs_is_picked_up_on_the_next_tick() {
    let mut h = harness(false);
    assert!(!h.d.identity.enrolled(), "starts unenrolled");
    assert!(h.d.deps.sink.is_none());
    // A first tick takes the loop's own look at the file (IDENTITY_POLL_S),
    // so what follows is the tray's immediate path, not the poll.
    h.d.tick(h.now());

    // What the dialog does: enrol (here, straight to the identity file
    // and the store, which is what `enrol::perform` leaves behind), then
    // ask the loop to catch up.
    {
        let mut id = Identity::load_or_create(h._dir.path()).unwrap();
        id.set_enrolment("d_from_dialog", "http://127.0.0.1:1")
            .unwrap();
        let cfg = ProbeConfig {
            version: 7,
            ..ProbeConfig::default()
        };
        let _ =
            h.d.store
                .meta_set(META_PROBE_CONFIG, &serde_json::to_string(&cfg).unwrap());
        let limits = UploadLimits {
            interval_s: 30,
            max_lines: 500,
            max_body_bytes: 100_000,
        };
        let _ =
            h.d.store
                .meta_set(META_UPLOAD_LIMITS, &serde_json::to_string(&limits).unwrap());
    }
    // Nothing has changed for the loop until it is told.
    h.d.tick(h.now());
    assert!(
        !h.d.identity.enrolled(),
        "the loop does not re-read the identity on every tick: that would be a \
         file read twice a second for the life of the process (it looks every \
         IDENTITY_POLL_S, and the tray asks at once)"
    );

    h.shared.request_identity_reload();
    h.d.tick(h.now());
    assert!(h.d.identity.enrolled(), "the loop is enrolled now");
    assert_eq!(h.d.identity.device_id.as_deref(), Some("d_from_dialog"));
    assert!(
        h.d.deps.sink.is_some(),
        "and it has somewhere to upload to, which is the whole point"
    );
    assert_eq!(
        h.d.probe_config.version, 7,
        "the sink's probe config, written by the enrolment, is applied"
    );
    assert_eq!(
        h.d.upload_limits.interval_s, 30,
        "and so are its upload limits"
    );

    // The flag is one-shot: a second tick must not rebuild anything.
    assert!(
        !h.shared.control().reload_identity,
        "the request is taken, not left set for every later tick"
    );
    assert!(
        !h.d.reload_identity(),
        "an already-enrolled loop has nothing to reload"
    );
}

/// f.x3me.dev, 2026-09-14: a headless Linux server. install.sh started the
/// service, then `hopsense-agent enrol --link …` ran in a terminal, another
/// process, with no tray to tell the loop. The loop kept measuring into its
/// queue (35 minutes of it) and never uploaded, while `doctor`, reading the
/// file, said enrolled. An unenrolled loop now finds such an enrolment
/// within IDENTITY_POLL_S, and does not read the file on every tick.
#[test]
fn an_enrolment_by_another_process_is_found_without_the_tray() {
    let mut h = harness(false);
    h.d.tick(h.now());
    assert!(!h.d.identity.enrolled());
    {
        // What `hopsense-agent enrol` leaves behind, from its own process.
        let mut id = Identity::load_or_create(h._dir.path()).unwrap();
        id.set_enrolment("d_from_terminal", "http://127.0.0.1:1")
            .unwrap();
    }
    let enrolled_at = h.now();
    h.clock.set(enrolled_at + 1.0);
    h.d.tick(h.now());
    assert!(
        !h.d.identity.enrolled(),
        "not on the next tick: that would be a file read twice a second"
    );
    h.clock.set(enrolled_at + IDENTITY_POLL_S + 0.5);
    h.d.tick(h.now());
    assert!(
        h.d.identity.enrolled(),
        "found within the poll interval, with no request"
    );
    assert_eq!(h.d.identity.device_id.as_deref(), Some("d_from_terminal"));
    assert!(h.d.deps.sink.is_some(), "and it has somewhere to upload to");

    // Once enrolled it stops looking.
    let checked = h.d.identity_checked_at;
    h.clock.set(enrolled_at + 10.0 * IDENTITY_POLL_S);
    h.d.tick(h.now());
    assert_eq!(
        h.d.identity_checked_at, checked,
        "an enrolled loop never re-reads the file"
    );
}

/// Security review S13: upload limits on disk that the agent's own bounds
/// refuse are not used. Written by a sink before the bounds existed, or by
/// a hostile one: a zero interval, and batches as large as `usize` holds.
#[test]
fn stored_upload_limits_outside_the_agents_bounds_are_not_used() {
    let mut h = harness(false);
    h.d.tick(h.now());
    let before = h.d.upload_limits.clone();
    {
        let mut id = Identity::load_or_create(h._dir.path()).unwrap();
        id.set_enrolment("d_from_dialog", "http://127.0.0.1:1")
            .unwrap();
        let _ = h.d.store.meta_set(
            META_UPLOAD_LIMITS,
            r#"{"interval_s":0,"max_lines":18446744073709551615,"max_body_bytes":18446744073709551615}"#,
        );
    }
    h.shared.request_identity_reload();
    h.d.tick(h.now());
    assert!(h.d.identity.enrolled(), "the enrolment itself is taken");
    assert_eq!(h.d.upload_limits, before, "the limits it came with are not");
    assert_eq!(h.d.upload_batch_lines, before.max_lines);
}

/// An asked-for reload with nothing on disk must leave the loop exactly
/// as it was, rather than dropping the sink it already had.
#[test]
fn a_reload_with_no_enrolment_on_disk_changes_nothing() {
    let mut h = harness(false);
    h.shared.request_identity_reload();
    h.d.tick(h.now());
    assert!(!h.d.identity.enrolled());
    assert!(h.d.deps.sink.is_none());

    let mut e = harness(true);
    let before = e.d.probe_config.version;
    assert!(!e.d.reload_identity(), "already enrolled: nothing to do");
    assert!(e.d.deps.sink.is_some(), "the fake sink is not replaced");
    assert_eq!(e.d.probe_config.version, before);
}

// ------------------------------------------------------------- absences
//
// A machine that stops reporting owes the sink a reason. These are the
// tests that keep the two halves of that honest: the return, which always
// gets out and carries the interval, and the gasp, which may not and
// carries only the reason.

#[test]
fn a_wake_never_opens_a_connection_event_inside_its_window_and_does_after() {
    // The bug this exists for: a laptop wakes, the radio takes ten seconds
    // to reassociate, every probe fails, and the arbiter charges the
    // subscriber's provider for an outage that was the laptop waking up.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.away_for(8.0 * 3600.0);

    // Everything dark for most of the window — many times over the four
    // seconds that would normally be an outage.
    h.run_for(away::WAKE_SUPPRESS_S - 5.0, |_| None);
    assert!(
        h.events().iter().all(|e| e.kind != "outage"),
        "an outage inside the wake window: {:?}",
        h.events()
    );
    assert_ne!(
        h.d.state(),
        "local-down",
        "and the state must not say down either"
    );

    // Still dark well past it: that is a real outage and it is reported.
    let window_closed = h.now() + 5.0;
    h.run_for(20.0, |_| None);
    let outages: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| e.kind == "outage")
        .collect();
    assert_eq!(
        outages.len(),
        1,
        "an outage that outlives the window is real"
    );
    assert!(
        outages[0].ts as f64 >= window_closed - 1.0,
        "the outage is dated from when we started watching again ({}), not from inside \
         the window ({window_closed})",
        outages[0].ts
    );
}

#[test]
fn a_wake_that_recovers_inside_the_window_costs_nothing_at_all() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.away_for(600.0);
    h.run_for(10.0, |_| None); // the radio is still reassociating
    h.run_for(20.0, replies); // and then it is back
    assert!(
        h.events()
            .iter()
            .all(|e| e.kind != "outage" && e.kind != "disruption"),
        "nothing about the connection was learnt here: {:?}",
        h.events()
    );
}

#[test]
fn no_minute_is_invented_for_the_time_the_machine_was_away() {
    let mut h = harness(false);
    h.run_for(105.0, replies);
    let before: Vec<i64> =
        h.d.store
            .minutes_since(0)
            .unwrap()
            .into_iter()
            .map(|r| r.ts)
            .collect();
    assert_eq!(before.len(), 1);
    let left = h.now();
    h.away_for(8.0 * 3600.0);
    let back = h.now();
    h.run_for(160.0, replies);
    let rows = h.d.store.minutes_since(0).unwrap();
    for r in &rows {
        assert!(
            !(r.ts as f64 > left && (r.ts as f64) < back),
            "a minute row at {} lands inside an absence that ran {left}..{back}",
            r.ts
        );
    }
    // And the first row after the return is a whole minute of measuring,
    // not the handful of seconds either side of a seam: the flush clock is
    // pushed out with everything else the absence invalidated.
    let first = rows
        .iter()
        .find(|r| (r.ts as f64) >= back - 60.0)
        .expect("measuring resumed");
    assert!(
        first.local.count >= 100,
        "the first row after the return holds {} samples; a full minute at 2 Hz is 120, and \
         a row built from a few seconds after a resume is a row about nothing",
        first.local.count
    );
}

#[test]
fn a_return_does_not_publish_a_rate_measured_across_the_sleep() {
    // The counters do not reset over a suspend, so the window would span
    // the whole night: a laptop's day of traffic reported as an idle link.
    let mut h = harness(false);
    h.net.add_bytes(2_000_000, 400_000);
    h.run_for(5.0, replies);
    assert!(h.d.rates.0.is_some(), "a rate before the absence");
    h.away_for(8.0 * 3600.0);
    assert_eq!(
        h.d.rates,
        (None, None),
        "a rate across an absence is not a rate"
    );
    assert_eq!(h.d.packet_rates, (None, None));
    // And it comes back once there is a window again.
    h.net.add_bytes(1_000_000, 200_000);
    h.run_for(5.0, replies);
    assert!(h.d.rates.0.is_some(), "and it refills once we are watching");
}

#[test]
fn an_unannounced_absence_is_reported_with_no_reason_rather_than_a_guess() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    let left = h.now();
    h.away_for(3600.0);
    let evs = h.away_events();
    assert_eq!(evs.len(), 1, "one away: {evs:?}");
    assert_eq!(evs[0].severity, "ok", "an absence is not a fault");
    assert_eq!(evs[0].leg, "", "an away is about no leg");
    assert!((evs[0].ts as f64 - left).abs() <= away::HEARTBEAT_EVERY_S + 1.0);
    assert_eq!(evs[0].ended_ts, Some(h.now() as i64));
    let line = &h.away_lines()[0];
    assert!(line.contains("\"reason\":\"unknown\""), "{line}");
    assert!(
        !line.contains("\"leg\""),
        "no leg on the wire either: {line}"
    );
}

#[test]
fn a_short_unannounced_gap_explains_no_minute_and_so_is_not_a_record() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.away_for(away::AWAY_AFTER_S - 5.0);
    assert!(
        h.away_events().is_empty(),
        "there is no empty minute to explain: {:?}",
        h.away_events()
    );
}

#[test]
fn an_announced_departure_is_reported_at_any_length_and_dated_from_the_gasp() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.announce(Departure::Sleep);
    let left = h.now();
    // Ten seconds: below AWAY_AFTER_S, so an unannounced gap this long
    // would be no record at all. A known departure is a fact.
    h.away_for(10.0);
    let evs = h.away_events();
    assert_eq!(evs.len(), 1, "a known departure is a fact, not a guess");
    assert_eq!(evs[0].ts, left as i64, "dated from the gasp, not the beat");
    assert!(h.away_lines()[0].contains("\"reason\":\"sleep\""));
}

#[test]
fn the_ticks_between_the_gasp_and_the_suspend_are_not_an_absence() {
    // The gasp fires *before* the machine suspends, and the loop keeps
    // ticking in between. Treating the announcement itself as a departure
    // reported half a second away while the machine was still awake, and
    // spent the reason the real absence needed.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.announce(Departure::Sleep);
    h.run_for(2.0, replies);
    assert!(
        h.away_events().is_empty(),
        "we have not gone yet: {:?}",
        h.away_events()
    );
    h.away_for(3600.0);
    let evs = h.away_events();
    assert_eq!(evs.len(), 1, "one absence, not two");
    assert!(
        h.away_lines()[0].contains("\"reason\":\"sleep\""),
        "and the reason survived to explain it: {:?}",
        h.away_lines()
    );
}

#[test]
fn the_gasp_and_the_return_are_one_row_the_sink_can_close() {
    // The open half the gasp sends and the closed half the return sends
    // must key the same: `(kind, ts)`. Two rows would read as two
    // absences, one of them never ending.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.announce(Departure::Shutdown);
    let left = h.now() as i64;
    let open = serde_json::to_string(&hopsense_core::away::gasp_record(
        hopsense_core::away::Departed {
            at: left as f64,
            why: Departure::Shutdown,
        },
    ))
    .unwrap();
    h.away_for(600.0);
    let closed = h.away_lines()[0].clone();
    let a: serde_json::Value = serde_json::from_str(&open).unwrap();
    let b: serde_json::Value = serde_json::from_str(&closed).unwrap();
    assert_eq!((&a["kind"], &a["ts"]), (&b["kind"], &b["ts"]));
    assert!(a["ended_ts"].is_null(), "the gasp knows no end: {open}");
    assert!(b["ended_ts"].is_i64(), "the return does: {closed}");
    assert_eq!(a["reason"], b["reason"]);
}

#[test]
fn a_departure_the_sink_will_no_longer_accept_is_not_queued() {
    // The sink rejects a record whose `ts` is older than its replay
    // horizon, and the agent's queue keeps the same seven days. A machine
    // that has been off for a fortnight should not spend an upload finding
    // that out — and its own history prunes the row on the same schedule
    // as every other record that old, which is why this asserts about the
    // queue and not about the local table.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    let queued = h.away_lines().len();
    h.away_for(30.0 * 86400.0);
    assert_eq!(
        h.away_lines().len(),
        queued,
        "an absence the sink would only reject was queued anyway: {:?}",
        h.away_lines()
    );

    // Just inside the horizon it is queued, so the guard is a horizon and
    // not a blanket refusal to report a long absence. An unenrolled agent's
    // queue keeps three days, so the horizon is three days here — the same
    // number the prune uses, which is the point.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.away_for(2.0 * 86400.0);
    assert_eq!(h.away_lines().len(), 1, "two days is inside the horizon");
}

#[test]
fn the_heartbeat_survives_a_restart_and_the_next_run_names_the_interval() {
    // The half that must never be lost: no gasp, no in-process resume, a
    // brand new process — and the interval still has two ends.
    let dir = tempfile::tempdir().unwrap();
    let t0 = T0;
    {
        let store = Store::open(&dir.path().join("history.db")).unwrap();
        store.meta_set(META_LAST_ALIVE, &t0.to_string()).unwrap();
    }
    let clock = FakeClock::new(t0 + 4.0 * 3600.0);
    let deps = Deps {
        clock: clock.clone(),
        net: FakeNet::new(),
        prober: FakeProber::new(),
        sink: None,
        content: FakeContent::new(clock.clone()),
        capacity: FakeCapacity::new(clock.clone()),
        trace: FakeTrace::new(clock.clone()),
        server_mode: false,
        upload: FakeUpload::new(),
        feed: None,
        notifier: FakeNotifier::new(),
        sink_for: Rc::new(|_: &str| -> Arc<dyn crate::deps::Sink> { unreachable!("no move here") }),
    };
    let mut d = Daemon::with_deps(
        AgentConfig::default(),
        dir.path(),
        Arc::new(AtomicBool::new(true)),
        deps,
        Shared::new(),
    )
    .unwrap();
    d.start();
    d.tick(clock.now());
    let evs: Vec<_> = d
        .store
        .events(1e9, 100, clock.now())
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "away")
        .collect();
    assert_eq!(evs.len(), 1, "a fresh process still owes the interval");
    assert_eq!(evs[0].ts, t0 as i64);
    assert_eq!(evs[0].ended_ts, Some(clock.now() as i64));
}

#[test]
fn a_first_run_on_a_new_machine_owes_no_absence() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    assert!(
        h.away_events().is_empty(),
        "there is no earlier moment to claim: {:?}",
        h.away_events()
    );
}

// ------------------------------------------- absences with an event open
//
// The half the wake window was written without: what happens to a
// connection event that was ALREADY OPEN when the machine went away. The
// window is about opening; these are about closing, and they are the
// scenario and not the unit, because the unit tests all passed while a
// live laptop showed "Router unreachable" for forty minutes with the
// router answering at 2.2 ms.

#[test]
fn an_outage_open_when_the_machine_left_does_not_outlive_the_return() {
    // A development laptop, 2026-09-10 03:32:33 IST. An outage opened; two
    // seconds later the machine went away for 31 s; it came back to a
    // router answering perfectly and the tray said "Router unreachable"
    // for the next forty minutes, three lines above "Wi-Fi 9.2 ms".
    //
    // The mechanism: the return resets `LegWatch`, so `down_since` is gone
    // and no `Move::Up` is ever emitted — while `LegArbiter` still holds
    // the open row. Nothing else ever closes it.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.run_for(6.0, |_| None);
    assert_eq!(h.d.state(), "local-down", "an outage is open when we leave");
    let seam = h.now();

    h.away_for(31.0);
    h.run_for(away::WAKE_SUPPRESS_S + 30.0, replies);

    assert_ne!(
        h.d.state(),
        "local-down",
        "the router is answering and the agent still says it is unreachable"
    );
    let open: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| e.ended_ts.is_none())
        .collect();
    assert!(
        open.is_empty(),
        "an event survived the return with no end: {open:?}"
    );
    let outages: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| e.kind == "outage")
        .collect();
    assert_eq!(outages.len(), 1, "one outage, and it ended: {outages:?}");
    let ended = outages[0].ended_ts.expect("it ended");
    assert!(
        ended <= seam as i64 + 1,
        "the outage is recorded as ending at {ended}, after the last moment the agent was \
         watching ({seam}); we do not know when the router came back because we were not there"
    );
    assert!(
        outages[0].detail.contains("not known"),
        "an end we did not see must say so rather than read as a measured one: {:?}",
        outages[0]
    );
}

#[test]
fn a_leg_still_down_after_a_return_is_not_given_a_recovery_it_never_had() {
    // The mirror of the one above, and the reason "close it on the way
    // back" is not enough on its own: closing must never be mistaken for
    // recovering. Nothing answers before the absence and nothing answers
    // after it, so nobody may be told the network came back — and the
    // outage that is still running is reported again, from the moment we
    // started watching, never from before.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.run_for(11.0, |_| None); // long enough to alarm
    assert_eq!(h.d.state(), "local-down");
    assert_eq!(h.d.notifications.len(), 1, "the alarm fired");
    let seam = h.now();

    h.away_for(31.0);
    let back = h.now();
    h.run_for(away::WAKE_SUPPRESS_S + 30.0, |_| None);

    assert!(
        h.d.notifications
            .iter()
            .all(|n| n.summary != "Local network recovered"),
        "nothing answered, so nothing recovered: {:?}",
        h.d.notifications
    );
    let outages: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| e.kind == "outage")
        .collect();
    assert_eq!(
        outages.len(),
        2,
        "the one we watched and the one we came back to: {outages:?}"
    );
    let first = outages.iter().min_by_key(|e| e.ts).unwrap();
    let second = outages.iter().max_by_key(|e| e.ts).unwrap();
    assert!(
        first.ended_ts.is_some_and(|e| e <= seam as i64 + 1),
        "the first ends where we stopped watching: {first:?}"
    );
    assert!(
        second.ts as f64 >= back,
        "the second is dated from when we started watching again, not from inside the \
         absence: {second:?} (back at {back})"
    );
    assert_eq!(
        h.d.state(),
        "local-down",
        "and it is still down, truthfully"
    );
}

#[test]
fn a_router_answering_again_is_not_held_down_by_the_wake_window() {
    // A gap too short to be worth a record (under AWAY_AFTER_S) still arms
    // the window, and the window used to refuse everything — closes as
    // well as opens. So a router that came back one second after the gap
    // stayed "unreachable" on screen for the full minute.
    //
    // Revised 2026-09-13 (`design/unwatched-time.md`). This test
    // used to assert that the outage open across the gap was CLOSED when the
    // replies came back — one row spanning 25 s nobody watched, the carried
    // behaviour itself. The gap is a seam: the outage ends where watching
    // stopped, says its end is not known, and the router answering after it
    // is simply a router answering.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.run_for(6.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    let seam = h.now();

    h.away_for(away::AWAY_AFTER_S - 5.0);
    assert!(
        h.away_events().is_empty(),
        "a gap this short owes no record: {:?}",
        h.away_events()
    );
    assert!(h.d.away.suppressed(h.now()), "but it does arm the window");

    // The router answers from the first tick back.
    h.run_for(3.0, replies);
    assert_eq!(
        h.d.state(),
        "ok",
        "the router is answering inside the window and the agent still says it is down"
    );
    let outage = h
        .events()
        .into_iter()
        .find(|e| e.kind == "outage")
        .expect("the outage was real");
    let ended = outage.ended_ts.expect("and it ended");
    assert!(
        ended as f64 <= seam + 1.0,
        "it ends where watching stopped, not across the gap: {outage:?} (seam {seam})"
    );
    assert!(
        outage.detail.ends_with(leg::ENDED_UNKNOWN),
        "and it says its end was not seen: {outage:?}"
    );
    assert!(
        h.d.notifications
            .iter()
            .all(|n| n.summary != LOCAL.recovered.0),
        "nothing was seen to recover, so nothing says it did"
    );
}

#[test]
fn the_agent_never_queues_a_connection_event_the_sink_cannot_close() {
    // The sink has no reaper. An event that arrives with `ended_ts: null`
    // and is never closed reads as "ongoing" for ever on the device page,
    // and `scorer.stateAt` calls every later minute down — and a device
    // uninstalled mid-outage would never send the close.
    //
    // `protocol-v1.md` does permit re-sending an open outage once a minute
    // while it runs, and nothing implements that. So the agent's actual
    // rule is the stricter one and it is worth pinning: a connection event
    // reaches the wire only once it has an end. The single open record the
    // agent ever sends is the dying gasp's `away`, which goes out on the
    // gasp's own path, is closed by the very next return, and is not a
    // fault if it never is.
    let mut h = harness(false);
    h.run_for(5.0, replies);
    // A quiet router, an outage, a recovery, a disruption, an absence with
    // an event open across it: one of everything this agent can write.
    h.run_for(8.0, |key| if key == "local" { None } else { Some(8.0) });
    h.run_for(8.0, |_| None);
    h.run_for(5.0, replies);
    h.run_for(2.0, |_| None);
    h.run_for(5.0, replies);
    h.run_for(8.0, |_| None);
    h.away_for(31.0);
    h.run_for(away::WAKE_SUPPRESS_S + 10.0, replies);

    let events: Vec<String> = h
        .queued_lines()
        .into_iter()
        .filter(|l| l.contains("\"type\":\"event\""))
        .collect();
    assert!(events.len() >= 4, "not enough happened here: {events:?}");
    for line in &events {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(
            !v["ended_ts"].is_null(),
            "a record the sink can never close reached the queue: {line}"
        );
    }
}

#[test]
fn an_outage_never_ends_at_a_moment_the_agent_was_not_watching() {
    // The invariant behind all three: whatever the length of the hole, no
    // event is left open across it and no event is given an end that falls
    // inside it. An end inside a hole is a time we invented.
    for gap in [away::RESUME_AFTER_S + 1.0, 12.0, 31.0, 600.0, 8.0 * 3600.0] {
        let mut h = harness(false);
        h.run_for(5.0, replies);
        h.run_for(6.0, |_| None);
        assert_eq!(h.d.state(), "local-down", "gap {gap}");
        let seam = h.now();
        h.away_for(gap);
        let back = h.now();
        h.run_for(away::WAKE_SUPPRESS_S + 30.0, replies);

        for e in h.events().into_iter().filter(|e| e.kind != "away") {
            assert!(
                e.ended_ts.is_some(),
                "gap {gap}: an event left open across a hole: {e:?}"
            );
            let ended = e.ended_ts.unwrap() as f64;
            assert!(
                ended <= seam + 1.0 || ended >= back,
                "gap {gap}: {e:?} ends at {ended}, inside the hole {seam}..{back} — a moment \
                 nothing was measured"
            );
            // Strengthened 2026-09-13: an end on the far side is not enough.
            // A row that began before the hole and ended after it claims the
            // whole hole was watched, which is the overcharge itself.
            assert!(
                !((e.ts as f64) < seam && ended >= back),
                "gap {gap}: {e:?} spans the hole {seam}..{back}"
            );
        }
    }
}

/// A gateway MAC we could not read is not a different network.
///
/// The fingerprint hashes the gateway's MAC, and `network()` hashes an
/// absent one as the empty string — which is a fine key for the networks
/// list and a wrong answer to "did this change". A roam flushes the ARP
/// entry for a moment, so on 2026-09-10 a laptop moving between two access
/// points of one network announced "Joined a different network" four times
/// in two minutes, which is precisely the confusion this event exists to
/// remove.
#[test]
fn a_gateway_mac_we_could_not_read_is_not_a_different_network() {
    let mut h = harness(false);
    h.run_for(60.0, replies);

    // The roam: same route, same gateway, no MAC for it yet.
    h.net.forget_gateway_macs();
    h.run_for(60.0, replies);
    h.run_for(30.0, replies);
    assert_eq!(
        h.events()
            .iter()
            .filter(|e| e.kind == "network-change")
            .count(),
        0,
        "not knowing the gateway's MAC is not moving to another network"
    );

    // And the entry coming back is not a change either: it is the network
    // we were on all along, which is only true because the fingerprint we
    // compare against was never overwritten with the unknown one.
    h.net
        .remember_gateway_mac("192.168.1.1", "aa:bb:cc:dd:ee:01");
    h.run_for(60.0, replies);
    h.run_for(30.0, replies);
    assert_eq!(
        h.events()
            .iter()
            .filter(|e| e.kind == "network-change")
            .count(),
        0,
        "the ARP entry coming back is the same network, not a second move"
    );

    // A real move, made while the MAC was unreadable, is still caught the
    // moment one can be read — against the last network we were sure of.
    h.net.forget_gateway_macs();
    h.run_for(60.0, replies);
    h.net.set_route("wlan0", "192.168.8.1", "aa:bb:cc:dd:ee:09");
    h.run_for(60.0, replies);
    h.run_for(30.0, replies);
    assert_eq!(
        h.events()
            .iter()
            .filter(|e| e.kind == "network-change")
            .count(),
        1,
        "a move that happened while we could not see is reported once we can"
    );
}

/// A Windows laptop, 2026-09-14: Wi-Fi dropped for a few seconds and came
/// back on 2.4 GHz from the same router, and "Joined a different network"
/// was logged twice a second apart. The neighbour entry still being resolved
/// read as an all-zero address, which is not a router and not a move.
#[test]
fn an_all_zero_gateway_address_while_reconnecting_is_not_a_different_network() {
    let mut h = harness(false);
    h.run_for(60.0, replies);
    let before = h.d.network_fp.clone();
    h.net.gateway_mac_reads.borrow_mut().extend([
        Some("00:00:00:00:00:00".into()),
        Some("ff:ff:ff:ff:ff:ff".into()),
        Some("aa:bb:cc:dd:ee:01".into()),
    ]);
    h.d.watch_network(h.now());
    h.d.watch_network(h.now() + 1.0);
    h.d.watch_network(h.now() + 2.0);
    let changes: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| e.kind == "network-change")
        .collect();
    assert!(
        changes.is_empty(),
        "a zero or broadcast address invented moves: {changes:?}"
    );
    assert_eq!(h.d.network_fp, before);
}

#[test]
fn a_gateway_read_lost_between_checks_does_not_invent_two_network_changes() {
    let mut h = harness(false);
    h.run_for(60.0, replies);
    let before = h.d.network_fp.clone();
    // One successful ARP lookup followed immediately by a transient miss.
    // The route and actual network have not changed.
    h.net
        .gateway_mac_reads
        .borrow_mut()
        .extend([Some("aa:bb:cc:dd:ee:01".into()), None]);
    h.d.watch_network(h.now());
    h.d.watch_network(h.now() + 1.0);
    let changes: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| e.kind == "network-change")
        .collect();
    assert_eq!(
        changes.len(),
        0,
        "Transient lookup failure invented moves: {changes:?}"
    );
    assert_eq!(h.d.network_fp, before);
}

const OUR_LINE: &str = "203.0.113.9";

fn open_on(ip: &str) -> hopsense_core::reach::Reach {
    hopsense_core::reach::Reach {
        verdict: hopsense_core::reach::Verdict::Open,
        proof: Some(hopsense_core::wire::PublicAddr {
            ip: ip.into(),
            country: None,
            colo: None,
        }),
    }
}

/// An agent settled on a network, with its public address proved.
fn settled_on_our_line() -> Harness {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.content.set_reach(open_on(OUR_LINE));
    h.d.captive.request();
    h.run_for(55.0, replies);
    assert_eq!(
        h.d.public.as_ref().map(|(_, a)| a.ip.as_str()),
        Some(OUR_LINE)
    );
    h
}

fn network_changes(h: &Harness) -> Vec<String> {
    h.events()
        .into_iter()
        .filter(|e| e.kind == "network-change")
        .map(|e| e.detail)
        .collect()
}

/// A mesh node answering for the router, once and then for good.
const NODE_MAC: &str = "aa:bb:cc:dd:ee:77";
const ROUTER_MAC: &str = "aa:bb:cc:dd:ee:01";

/// A MacBook Air, 2026-11-04: six events in 47 s at home, each flip gone within
/// five seconds, with the router's address and the interface unchanged.
#[test]
fn a_router_mac_that_flickers_is_not_a_different_network() {
    let mut h = settled_on_our_line();
    let before = h.d.network_fp.clone();
    let checks = h.content.reach_checks();
    for _ in 0..6 {
        h.net.remember_gateway_mac("192.168.1.1", NODE_MAC);
        h.run_for(5.0, replies);
        h.net.remember_gateway_mac("192.168.1.1", ROUTER_MAC);
        h.run_for(3.0, replies);
    }
    h.run_for(60.0, replies);
    assert_eq!(network_changes(&h), Vec::<String>::new());
    assert_eq!(h.d.network_fp, before);
    assert_eq!(h.content.reach_checks(), checks, "a flicker costs no check");
    let rows = minute_rows(&h);
    assert!(
        rows.iter()
            .all(|r| r["network"]["fingerprint"] == rows[0]["network"]["fingerprint"]),
        "every minute stays on the network: {rows:?}"
    );
}

#[test]
fn a_node_that_stays_on_our_public_address_is_our_network_for_good() {
    let mut h = settled_on_our_line();
    let before = h.d.network_fp.clone();
    let checks = h.content.reach_checks();
    h.net.remember_gateway_mac("192.168.1.1", NODE_MAC);
    h.run_for(90.0, replies);
    assert_eq!(network_changes(&h), Vec::<String>::new());
    assert_eq!(h.d.network_fp, before);
    assert_eq!(h.content.reach_checks(), checks + 1, "asked once");
    assert!(h.d.mac_hold.is_none());
    assert_eq!(
        h.d.network().map(|n| n.fingerprint),
        before,
        "the minute rows stay on it"
    );

    // Known now: coming and going asks nothing.
    h.net.remember_gateway_mac("192.168.1.1", ROUTER_MAC);
    h.run_for(30.0, replies);
    h.net.remember_gateway_mac("192.168.1.1", NODE_MAC);
    h.run_for(30.0, replies);
    assert_eq!(h.content.reach_checks(), checks + 1);
    assert_eq!(network_changes(&h), Vec::<String>::new());

    // Nor is it forgotten by a restart that starts on the node.
    let stored = h.d.store.meta_get(META_SAME_NETWORK).unwrap().unwrap();
    let kept = crate::samenetwork::Aliases::parse(&stored);
    let route = h.d.route.clone().unwrap();
    let raw = h.d.gateway_fingerprint(&route, NODE_MAC).unwrap();
    assert_eq!(Some(kept.resolve(&raw).to_string()), before);
}

/// Another house whose router is also 192.168.1.1, on the same interface.
#[test]
fn another_router_on_the_same_address_with_another_public_address_is_a_move() {
    let mut h = settled_on_our_line();
    let before = h.d.network_fp.clone();
    h.content.set_reach(open_on("198.51.100.7"));
    h.net.remember_gateway_mac("192.168.1.1", NODE_MAC);
    h.run_for(9.0, replies);
    assert_eq!(network_changes(&h), Vec::<String>::new(), "still held");
    assert_eq!(h.d.network().map(|n| n.fingerprint), before);
    h.run_for(30.0, replies);
    assert_eq!(network_changes(&h), vec!["Joined a different network"]);
    assert_ne!(h.d.network_fp, before);
    assert_eq!(
        h.d.network().and_then(|n| n.public).map(|a| a.ip),
        Some("198.51.100.7".to_string()),
        "the address the check proved is the new network's"
    );
    h.run_for(60.0, replies);
    assert_eq!(network_changes(&h).len(), 1, "one move, one event");
}

#[test]
fn a_new_mac_stays_quiet_until_the_check_answers() {
    use hopsense_core::reach::{Reach, Verdict};
    let mut h = settled_on_our_line();
    let before = h.d.network_fp.clone();
    h.content.set_reach(Reach {
        verdict: Verdict::Unresolved,
        proof: None,
    });
    h.net.remember_gateway_mac("192.168.1.1", NODE_MAC);
    h.run_for(25.0, replies);
    assert_eq!(network_changes(&h), Vec::<String>::new());
    assert_eq!(h.d.network_fp, before);
    h.content.set_reach(open_on(OUR_LINE));
    h.run_for(60.0, replies);
    assert_eq!(network_changes(&h), Vec::<String>::new());
    assert!(h.d.mac_hold.is_none(), "the next check settled it");
}

#[test]
fn a_new_mac_with_no_address_to_compare_is_a_move_after_the_hold() {
    let mut h = harness(false);
    h.run_for(60.0, replies);
    assert!(h.d.public.is_none());
    h.net.remember_gateway_mac("192.168.1.1", NODE_MAC);
    h.run_for(9.0, replies);
    assert_eq!(network_changes(&h), Vec::<String>::new());
    h.run_for(5.0, replies);
    assert_eq!(network_changes(&h).len(), 1);
}

/// A tunnel's exit stays put wherever the machine goes, so its address
/// would call every router this one.
#[test]
fn an_address_through_a_tunnel_proves_nothing_about_the_line() {
    let mut h = settled_on_our_line();
    h.net.tunnel_everything("wg0", TunnelType::Wireguard);
    h.run_for(5.0, replies);
    assert!(h.d.vpn.is_some(), "measuring through the tunnel");
    // The address a check proved, which is the tunnel's exit.
    let exit = hopsense_core::wire::PublicAddr {
        ip: OUR_LINE.into(),
        country: None,
        colo: None,
    };
    h.d.public = h.d.network_fp.clone().map(|fp| (fp, exit));
    let checks = h.content.reach_checks();
    h.net.remember_gateway_mac("192.168.1.1", NODE_MAC);
    h.run_for(15.0, replies);
    assert_eq!(network_changes(&h).len(), 1);
    assert_eq!(
        h.content.reach_checks(),
        checks + 1,
        "the new network's own"
    );
}

/// A check already out when the machine moved must not prove the old
/// network to itself, and neither must a content check's trace.
#[test]
fn an_address_heard_during_the_hold_is_not_the_old_networks() {
    let mut h = settled_on_our_line();
    h.net.remember_gateway_mac("192.168.1.1", NODE_MAC);
    h.run_for(3.0, replies);
    assert!(h.d.mac_hold.is_some());
    let kept = h.d.public.clone();
    h.content.set_reach(open_on("198.51.100.7"));
    h.d.captive.request();
    h.run_for(3.0, replies);
    assert_eq!(h.d.public, kept, "held, not adopted");
    assert!(network_changes(&h).is_empty());
    h.run_for(30.0, replies);
    assert_eq!(network_changes(&h).len(), 1);
}

/// A move of router address or interface is said at once, as it always was.
#[test]
fn a_new_router_address_is_a_move_without_the_hold() {
    let mut h = settled_on_our_line();
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.run_for(60.0, replies);
    h.run_for(5.0, replies);
    assert_eq!(network_changes(&h).len(), 1);
    assert!(h.d.mac_hold.is_none());
}

/// A roam and a change of network are different facts, and the second is
/// the one that invalidates what came before. It is detected by the network
/// fingerprint rather than by the network's name, because the SSID is never
/// read (location-gated on both desktop platforms).
#[test]
fn a_different_network_is_an_event_and_the_first_one_is_not() {
    let mut h = harness(false);
    h.run_for(60.0, replies);
    assert!(
        !h.events().iter().any(|e| e.kind == "network-change"),
        "the network an agent starts on is not one it moved to: {:?}",
        h.events().iter().map(|e| &e.kind).collect::<Vec<_>>()
    );

    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    // The route is re-read at the minute flush, so the first of these runs
    // reaches the flush and the second gives the loop a tick that can see
    // the new network.
    h.run_for(60.0, replies);
    h.run_for(30.0, replies);
    let changes: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| e.kind == "network-change")
        .collect();
    assert_eq!(changes.len(), 1, "one event for one change");
    let e = &changes[0];
    assert_eq!(e.leg, "local");
    assert_eq!(e.severity, "ok");
    // The harness starts on a cable, so this change is that move.
    assert_eq!(e.detail, "Moved from the cable to Wi-Fi");
    // The wire may never carry a network's name; the fingerprint is the
    // whole point of this event.
    assert!(
        !e.detail.contains(':'),
        "no address or name: {:?}",
        e.detail
    );
    assert!(
        e.ended_ts.is_some(),
        "instantaneous, like the other link events"
    );

    // Staying put says nothing more.
    h.run_for(120.0, replies);
    assert_eq!(
        h.events()
            .iter()
            .filter(|e| e.kind == "network-change")
            .count(),
        1,
        "the same network is not a change"
    );
}

/// A laptop on both a cable and Wi-Fi prefers the cable, and when the cable
/// drops its traffic moves to the Wi-Fi without anyone choosing it: the
/// event says which way it went, both ways, and a change between two
/// networks of the same kind stays "a different network"
/// (decided 2026-10-01).
#[test]
fn a_move_between_the_cable_and_wifi_says_which_way() {
    use hopsense_core::platform::IfaceKind;
    let mut h = harness(false); // on the cable, eth0 to 192.168.1.1
    h.run_for(60.0, replies);
    let step = |h: &mut Harness| {
        h.run_for(60.0, replies);
        h.run_for(30.0, replies);
    };
    // The cable drops and the Wi-Fi, on another router, takes the traffic.
    h.net
        .set_route("wlan0", "192.168.10.1", "aa:bb:cc:dd:ee:10");
    step(&mut h);
    // The cable is back.
    h.net.set_route_on(
        "eth0",
        IfaceKind::Ethernet,
        "192.168.1.1",
        "aa:bb:cc:dd:ee:01",
    );
    step(&mut h);
    // Another cable, another router.
    h.net.set_route_on(
        "eth0",
        IfaceKind::Ethernet,
        "192.168.29.1",
        "aa:bb:cc:dd:ee:29",
    );
    step(&mut h);
    // Wi-Fi to the very router the cable reached: only the interface
    // changed, which is still a move worth saying.
    h.net
        .set_route("wlan0", "192.168.29.1", "aa:bb:cc:dd:ee:29");
    step(&mut h);
    // Another Wi-Fi network altogether.
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    step(&mut h);

    // `events()` is newest first.
    let changes: Vec<String> = h
        .events()
        .into_iter()
        .rev()
        .filter(|e| e.kind == "network-change")
        .map(|e| e.detail)
        .collect();
    assert_eq!(
        changes,
        vec![
            "Moved from the cable to Wi-Fi",
            "Moved from Wi-Fi to the cable",
            "Joined a different network",
            "Moved from the cable to Wi-Fi",
            "Joined a different network",
        ],
        "oldest first"
    );
    assert!(
        !changes.iter().any(|d| d.contains("private")),
        "'private' says nothing a reader can use"
    );
}

// ------------------------------------------------------------ 2026-09-12

/// A Mac Studio: no sleep in six days, dozens of "away for 30 s", each in
/// the same second as "upload: timeout". The upload ran on the measurement
/// thread with a 30 s timeout, and a sink that accepted the connection and
/// then hung stalled the loop for exactly the absence threshold.
#[test]
fn a_hanging_sink_does_not_stall_the_loop_or_invent_an_absence() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.d.start();
    h.upload.defer(); // the call stays out until the test says otherwise,
    h.sink.hang(30.0); // and whoever waits for it pays thirty seconds
    h.run_for(0.5, replies);
    assert_eq!(h.upload.pending(), 1, "the upload left");
    let before = h.now();
    h.run_for(30.0, replies);
    assert_eq!(
        h.now(),
        before + 30.0,
        "the clock moved only by the ticks: the loop waited on nothing"
    );
    assert!(
        h.away_events().is_empty(),
        "the loop ran, so there was no absence: {:?}",
        h.away_events()
    );
    assert!(
        !h.d.away.suppressed(h.now()),
        "and nothing to suppress: the stream never had a hole"
    );
    assert_eq!(
        h.upload.pending(),
        1,
        "one call out at a time; no second upload was started on top of it"
    );
    // The answer arrives: a timeout, as the client reports one.
    h.sink
        .push(Err(WireError::Network("timeout: global".into())));
    assert!(h.upload.run_pending());
    h.run_for(0.5, replies);
    assert_eq!(
        h.d.upload_failures, 1,
        "counted when it is known, not before"
    );
    assert!(
        h.queued_lines().contains(&"x".to_string()),
        "nothing acked on a failure"
    );
    // Every minute measured across the hang has its samples: a loop that
    // had waited thirty seconds would have written one with half of them.
    h.run_for(130.0, replies);
    let rows = h.d.store.minutes_since(0).unwrap();
    assert!(rows.len() >= 2, "{} rows", rows.len());
    for r in &rows {
        assert!(
            r.local.count > 100,
            "minute {} has {} local samples: the loop stood still",
            r.ts,
            r.local.count
        );
    }
    // The sink recovers; the next due upload drains what waited.
    h.sink.hang(0.0);
    h.upload.resume();
    h.run_for(120.0, replies);
    assert!(
        h.uploaded_lines().contains(&"x".to_string()),
        "the queue drained once the sink answered"
    );
}

/// A worker that never answers — nothing the client's own timeout should
/// allow, but nothing the loop may depend on either — is forgotten after
/// [`UPLOAD_INFLIGHT_MAX_S`], counted as a failure, and backed off from.
#[test]
fn an_upload_that_never_answers_is_abandoned_and_backed_off() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.d.start();
    h.upload.defer();
    h.run_for(0.5, replies);
    assert_eq!(h.upload.pending(), 1);
    h.run_for(UPLOAD_INFLIGHT_MAX_S + 1.0, replies);
    assert_eq!(
        h.d.upload_failures, 1,
        "given up on, and counted as a failure"
    );
    assert!(
        h.d.upload_not_before > h.now(),
        "and backed off rather than retried on the next tick"
    );
    assert!(h.away_events().is_empty(), "{:?}", h.away_events());
    // A late answer to an abandoned call changes nothing.
    h.sink.push(Ok(FakeSink::accepted(1)));
    assert!(h.upload.run_pending());
    h.run_for(0.5, replies);
    assert!(
        h.queued_lines().contains(&"x".to_string()),
        "a late answer to an abandoned call acks nothing"
    );
}

/// A MacBook Air, 2026-09-12: sleep announced at 09:23:46 and held off by another
/// client, the machine measuring and uploading every minute — and 142
/// minutes later an `away` for all of it, because the next five-second
/// stall closed the gasp's row with everything since.
#[test]
fn a_departure_the_machine_did_not_act_on_is_withdrawn_from_the_sink() {
    let mut h = harness(true);
    let at = h.now();
    crate::gasp::write_departure(
        h._dir.path(),
        hopsense_core::away::Departed {
            at,
            why: Departure::Sleep,
        },
    )
    .unwrap();
    h.announce(Departure::Sleep);
    h.run_for(120.0, replies);
    assert!(
        h.away_events().is_empty(),
        "the machine never left, so there is no absence: {:?}",
        h.away_events()
    );
    assert!(
        !h._dir.path().join("departure.json").exists(),
        "the departure file is gone, so no later run can spend it"
    );
    let withdrawals: Vec<serde_json::Value> = h
        .uploaded_lines()
        .into_iter()
        .chain(h.queued_lines())
        .filter(|l| l.contains("\"kind\":\"away\""))
        .map(|l| serde_json::from_str(&l).unwrap())
        .collect();
    assert_eq!(withdrawals.len(), 1, "{withdrawals:?}");
    let w = &withdrawals[0];
    assert_eq!(
        w["ts"], w["ended_ts"],
        "zero length: the row the gasp opened is voided"
    );
    assert_eq!(
        w["ts"].as_i64(),
        Some(at as i64),
        "keyed as the gasp keyed it"
    );
    assert_eq!(w["reason"], "sleep");
    assert_eq!(w["detail"], "the machine announced sleep and did not sleep");
    // A later gap is judged on its own. Six seconds is a hole, not an absence,
    h.away_for(6.0);
    assert!(h.away_events().is_empty(), "{:?}", h.away_events());
    // and forty seconds is an absence from the last beat, reason unknown.
    let last = h.now();
    h.away_for(40.0);
    let evs = h.away_events();
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert_eq!(
        evs[0].ts, last as i64,
        "from the last beat, never from the gasp"
    );
    let returned = h
        .away_lines()
        .into_iter()
        .chain(h.uploaded_lines())
        .find(|l| l.contains("\"reason\":\"unknown\""))
        .expect("the return's record is queued or sent");
    assert!(
        returned.contains(&format!("\"ts\":{}", last as i64)),
        "{returned}"
    );
}

/// A MacBook Air, 2026-12-04: macOS announced sleep at 10:46:31,
/// 10:47:03 and 10:47:19, each gasp opened a row on the sink, the return
/// closed only the last, and the two before it stayed open until a silence
/// nine hours later was read as "asleep for 9 h". Every announcement a
/// newer one replaced is withdrawn, the newest is closed by the return, and
/// the departure file left for a later run is the newest one.
#[test]
fn announcements_a_newer_one_replaced_are_withdrawn_from_the_sink() {
    let mut h = harness(true);
    let first = h.now();
    h.announce(Departure::Sleep);
    h.run_for(32.0, replies);
    let second = h.now();
    h.announce(Departure::Sleep);
    h.run_for(16.0, replies);
    let third = h.now();
    // The third reaches the loop only on the far side of the sleep, as it
    // does when the gasp fires on the way down and the loop's next tick is
    // the first one after the wake.
    crate::gasp::write_departure(
        h._dir.path(),
        hopsense_core::away::Departed {
            at: third,
            why: Departure::Sleep,
        },
    )
    .unwrap();
    h.announce(Departure::Sleep);
    h.away_for(300.0);
    let lines: Vec<serde_json::Value> = h
        .uploaded_lines()
        .into_iter()
        .chain(h.queued_lines())
        .filter(|l| l.contains("\"kind\":\"away\""))
        .map(|l| serde_json::from_str(&l).unwrap())
        .collect();
    let voided: Vec<i64> = lines
        .iter()
        .filter(|w| w["ts"] == w["ended_ts"])
        .map(|w| w["ts"].as_i64().unwrap())
        .collect();
    assert_eq!(
        voided,
        vec![first as i64, second as i64],
        "each replaced announcement voided, keyed as its gasp keyed it: {lines:?}"
    );
    let closed: Vec<&serde_json::Value> =
        lines.iter().filter(|w| w["ts"] != w["ended_ts"]).collect();
    assert_eq!(closed.len(), 1, "{lines:?}");
    assert_eq!(
        closed[0]["ts"].as_i64(),
        Some(third as i64),
        "the newest is closed"
    );
    assert_eq!(closed[0]["reason"], "sleep");
}

/// A shutdown the platform announced, then the signal that stops the
/// process: one departure. The loop takes the announcement off the slot
/// within half a second, and `shutdown` read only the slot, so it gasped
/// again ("the agent was being stopped"), overwrote the departure file, and
/// left the shutdown's row open on the sink for good (found in review,
/// 2026-12-04).
#[test]
fn a_stop_after_an_announced_shutdown_is_not_a_second_departure() {
    let mut h = harness(true);
    h.d.gasp = Some(Arc::new(crate::gasp::Gasp::new(
        h._dir.path(),
        h.d.departures.clone(),
        None,
        Arc::new(crate::gasp::WallClock),
        hopsense_core::away::GASP_BUDGET_S,
    )));
    let at = h.now();
    let announced = hopsense_core::away::Departed {
        at,
        why: Departure::Shutdown,
    };
    crate::gasp::write_departure(h._dir.path(), announced).unwrap();
    h.announce(Departure::Shutdown);
    h.run_for(1.0, replies);
    assert!(
        h.d.departures.lock().unwrap().is_empty(),
        "the loop took it"
    );
    h.d.shutdown();
    let left = crate::gasp::read_departure(h._dir.path()).expect("the departure is still on disk");
    assert_eq!(
        left.why,
        Departure::Shutdown,
        "the shutdown, not a second departure"
    );
    let pending = h.d.departures.lock().unwrap().len();
    assert_eq!(pending, 0, "and no second gasp");
}

// ------------------------------------------------------- observed instruments

/// An observed instrument is measured at
/// full cadence and reported in the minute's `observed` map, additive on
/// the wire, and never folded into the internet leg or given a seat.
#[test]
fn an_observed_quic_instrument_reports_in_the_observed_map_and_never_in_the_internet_leg() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let mut cfg = config_v(2, "198.51.100.9", false);
    cfg.internet.push(InstrumentCfg {
        key: "quic-google".into(),
        kind: Kind::Quic,
        target: "198.51.100.53".into(),
        port: Some(443),
        sni: Some("dns.google".into()),
        path: None,
        observed: true,
    });
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(cfg);
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, 2);
    let quic = h
        .prober
        .spawned
        .borrow()
        .iter()
        .rev()
        .find(|s| s.key == "quic-google")
        .cloned()
        .expect("the QUIC instrument was spawned");
    assert_eq!(quic.kind, Kind::Quic);
    assert_eq!(quic.target, "198.51.100.53:443 sni=dns.google");
    assert!(
        (quic.interval_s - TCP_PROBE_INTERVAL_S).abs() < 1e-9,
        "full cadence, never the standby rate: {}",
        quic.interval_s
    );
    assert!(
        !h.d.seated_keys().contains(&"quic-google".to_string()),
        "an observed instrument takes no seat: {:?}",
        h.d.seated_keys()
    );
    // The pool answers in 8 ms, the handshake in 55 ms, for two full minutes.
    h.run_for(120.0, |key| {
        Some(if key == "quic-google" { 55.0 } else { 8.0 })
    });
    let row = h.d.store.last_minute().unwrap().unwrap();
    let obs = row
        .observed
        .get("quic-google")
        .expect("the minute carries the observed instrument by key");
    assert!(
        obs.stats.count >= 50,
        "a minute of handshakes, got {}",
        obs.stats.count
    );
    assert_eq!(obs.stats.p50, Some(55.0));
    assert_eq!(obs.stats.loss, Some(0.0));
    assert!(obs.phases.is_empty(), "a quic entry carries no phases");
    assert_eq!(
        row.internet.p50,
        Some(8.0),
        "the internet leg never saw the 55 ms handshake"
    );
    assert_eq!(row.observed.len(), 1, "seated instruments are not observed");
    let line = h.minute_lines().last().cloned().unwrap();
    assert!(
        line.contains("\"observed\":{\"quic-google\":{"),
        "additive on the wire: {line}"
    );
    // The panel's live view carries the same map, keyed the same way.
    let live = h.d.compose_live(h.now());
    assert_eq!(live.observed["quic-google"].p50, Some(55.0));
    assert_eq!(live.internet.p50, Some(8.0));
}

/// 2026-10-03, a development laptop: `dns-common`, observed and in no leg, read
/// blocked (its pool sat on an IPv6 resolver with no route), and because
/// the wire's `blocked` list named every instrument of the internet list
/// as the internet leg's, the device page said "Blocked on this machine"
/// on a leg answering in 4 ms and that "those legs have no readings". An
/// observed instrument's refusal is not a leg's: it stays off the wire's
/// list, and the panel's list still names it for whoever diagnoses.
#[test]
fn an_observed_instruments_refusal_is_no_legs_on_the_wire() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let mut cfg = config_v(2, "198.51.100.9", false);
    cfg.internet.push(InstrumentCfg {
        key: "dns-resolver".into(),
        kind: Kind::Dns,
        target: "dns.example".into(),
        port: None,
        sni: None,
        path: None,
        observed: true,
    });
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(cfg);
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, 2);
    {
        let p =
            h.d.internet
                .iter()
                .find(|i| i.cfg.key == "dns-resolver")
                .and_then(|i| i.probe.as_ref())
                .expect("the observed instrument runs");
        let t = h.clock.now();
        p.control()
            .refused(t, "Network is unreachable (os error 101)");
        p.control()
            .refused(t, "Network is unreachable (os error 101)");
        assert!(p.blocked().is_some());
    }
    let before = h.uploaded_lines().len();
    h.run_for(135.0, replies);
    let minutes: Vec<serde_json::Value> = h.uploaded_lines()[before..]
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v["type"] == "minute")
        .collect();
    let last = minutes.last().expect("a minute was uploaded");
    assert!(
        last["blocked"].is_null(),
        "no leg is blocked when only an observed instrument is: {}",
        last["blocked"]
    );
    let live = h.d.compose_live(h.now());
    assert!(
        live.blocked.iter().any(|b| b.key == "dns-resolver"),
        "the panel's list still names it: {:?}",
        live.blocked
    );
}

/// design/dns.md: an `http` target must be the name its
/// certificate is for; a configuration naming an address is refused whole
/// and nothing of it starts.
#[test]
fn an_http_target_that_is_an_address_fails_the_whole_config_and_nothing_starts() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let mut cfg = config_v(2, "198.51.100.9", false);
    cfg.internet.push(InstrumentCfg {
        key: "dns-resolver".into(),
        kind: Kind::Dns,
        target: "dns.example".into(),
        port: None,
        sni: None,
        path: None,
        observed: true,
    });
    cfg.internet.push(InstrumentCfg {
        key: "http-trace".into(),
        kind: Kind::Http,
        target: "198.51.100.80".into(),
        port: None,
        sni: None,
        path: Some("/cdn-cgi/trace".into()),
        observed: true,
    });
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(cfg);
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    let spawned = h.prober.spawned.borrow().clone();
    let dns = spawned
        .iter()
        .rev()
        .find(|s| s.key == "dns-resolver")
        .cloned();
    let http = spawned
        .iter()
        .rev()
        .find(|s| s.key == "http-trace")
        .cloned();
    // The http target here is an address, which the agent's own validation
    // refuses (a certificate is for a name): the config is not applied.
    assert!(
        http.is_none() && dns.is_none(),
        "an http target that is an address fails the config"
    );
    assert_ne!(
        h.d.probe_config.version, 2,
        "the previous configuration stands"
    );
}

/// design/dns.md: a `dns` instrument starts with no vetted
/// address (its zone is never resolved at rebuild), an `http` one at its
/// vetted address with its phase series; both are observed, take no seat,
/// and reach the minute's `observed` map, the `http` entry with its phases
/// beside its total.
#[test]
fn a_dns_zone_is_not_resolved_and_an_http_host_is_vetted_before_either_starts() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let mut cfg = config_v(2, "198.51.100.9", false);
    cfg.internet.push(InstrumentCfg {
        key: "dns-resolver".into(),
        kind: Kind::Dns,
        target: "dns.example".into(),
        port: None,
        sni: None,
        path: None,
        observed: true,
    });
    cfg.internet.push(InstrumentCfg {
        key: "http-trace".into(),
        kind: Kind::Http,
        target: "trace.example".into(),
        port: None,
        sni: None,
        path: Some("/cdn-cgi/trace".into()),
        observed: true,
    });
    h.net.dns.borrow_mut().insert(
        "trace.example".into(),
        vec!["198.51.100.80".parse().unwrap()],
    );
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(cfg);
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, 2);
    let spawned = h.prober.spawned.borrow().clone();
    let dns = spawned
        .iter()
        .rev()
        .find(|s| s.key == "dns-resolver")
        .cloned()
        .expect("dns spawned");
    let http = spawned
        .iter()
        .rev()
        .find(|s| s.key == "http-trace")
        .cloned()
        .expect("http spawned");
    assert_eq!(dns.kind, Kind::Dns);
    assert_eq!(dns.target, "dns.example", "the zone, never an address");
    assert_eq!(http.kind, Kind::Http);
    assert_eq!(
        http.target,
        "trace.example/cdn-cgi/trace via 198.51.100.80:443"
    );
    let seated = h.d.seated_keys();
    assert!(
        !seated.contains(&"dns-resolver".to_string())
            && !seated.contains(&"http-trace".to_string()),
        "{seated:?}"
    );
    // Lookups at 24 ms and requests at 96 ms, split 9.5 / 31 / 55.5.
    let feed = |key: &str| match key {
        "dns-resolver" => Some(24.0),
        "http-trace" => Some(96.0),
        _ => Some(8.0),
    };
    for _ in 0..3 {
        let t = h.now();
        h.prober
            .feed_phases("http-trace", t + 0.25, 9.5, 31.0, 55.5);
        h.run_for(60.0, feed);
    }
    let row = h.d.store.last_minute().unwrap().unwrap();
    let dns = row.observed.get("dns-resolver").expect("the dns entry");
    assert_eq!(dns.stats.p50, Some(24.0));
    assert!(dns.phases.is_empty());
    let http = row.observed.get("http-trace").expect("the http entry");
    assert_eq!(http.stats.p50, Some(96.0));
    assert_eq!(http.phases["connect"].p50, Some(9.5));
    assert_eq!(http.phases["tls"].p50, Some(31.0));
    assert_eq!(http.phases["wait"].p50, Some(55.5));
    assert_eq!(
        row.internet.p50,
        Some(8.0),
        "neither touches the internet leg"
    );
    let line = h.minute_lines().last().cloned().unwrap();
    assert!(line.contains("\"phases\":{\"connect\":{"), "{line}");
}

#[test]
fn a_minute_without_an_observed_instrument_carries_no_observed_key_on_the_wire() {
    // Older sinks and older readers see exactly the record they saw before.
    let mut h = harness(true);
    h.run_for(140.0, replies);
    let line = h.minute_lines().last().cloned().unwrap();
    assert!(!line.contains("\"observed\""), "{line}");
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert!(row.observed.is_empty());
}

// ------------------------------------------------ unwatched time and seams
//
// The 2026-09-13 audit of this agent against the reference's issue #6 (a
// laptop's sleep charged as outages): `design/unwatched-time.md`.

impl Harness {
    /// Ticks with nothing fed at all: every instrument silent, not losing.
    fn run_blank(&mut self, seconds: f64) {
        let steps = (seconds / TICK_S).round() as usize;
        for _ in 0..steps {
            self.clock.advance(TICK_S);
            let t = self.now();
            self.d.tick(t);
        }
    }

    /// Every send of `key`'s probe refused from now on, as the kernel does
    /// with no route or a Local Network denial.
    fn refuse(&self, key: &str) {
        let t = self.now();
        let control = if key == "local" {
            self.d.local_probe.as_ref().map(|p| p.control().clone())
        } else {
            self.d
                .internet
                .iter()
                .chain(self.d.edge.iter())
                .find(|i| i.cfg.key == key)
                .and_then(|i| i.probe.as_ref().map(|p| p.control().clone()))
        };
        let c = control.expect("a probe for the key");
        c.refused(t, "No route to host (os error 65)");
        c.refused(t, "No route to host (os error 65)");
    }

    fn unrefuse(&self, key: &str) {
        if key == "local" {
            if let Some(p) = self.d.local_probe.as_ref() {
                p.control().transmitted();
            }
        }
    }

    /// Every probe of the leg-reading instruments: the router probe, each
    /// internet and edge instrument.
    fn controls(&self) -> Vec<hopsense_core::probe::ProbeControl> {
        self.d
            .local_probe
            .iter()
            .chain(
                self.d
                    .internet
                    .iter()
                    .chain(self.d.edge.iter())
                    .filter_map(|i| i.probe.as_ref()),
            )
            .map(|p| p.control().clone())
            .collect()
    }

    /// Every probe's sends refused for `seconds` in the system's `reason`,
    /// at the loop's tick: what the probe threads do while the kernel has
    /// no way out, each calling `refused` at its cadence. A fresh-name
    /// lookup (`dns`) and a request (`http`) have no refusal to report:
    /// their loops record a failed lookup or connect as a lost one, at
    /// their own cadence, and so they do here.
    fn run_refusing(&mut self, seconds: f64, reason: &str) {
        self.run_refusing_but(seconds, reason, &[]);
    }

    /// [`Harness::run_refusing`], with the instruments in `answering`
    /// answering in 8 ms at every tick throughout.
    fn run_refusing_but(&mut self, seconds: f64, reason: &str, answering: &[&str]) {
        let steps = (seconds / TICK_S).round() as usize;
        for _ in 0..steps {
            self.clock.advance(TICK_S);
            let t = self.now();
            for (key, kind, c) in self.probes() {
                if answering.contains(&key.as_str()) {
                    c.transmitted();
                    c.add(t, Some(8.0));
                } else if matches!(kind, Kind::Dns | Kind::Http) {
                    let every = c.interval();
                    if (t / every).floor() != ((t - TICK_S) / every).floor() {
                        c.add(t, None);
                    }
                } else {
                    c.refused(t, reason);
                }
            }
            self.d.tick(t);
        }
    }

    /// Every probe with its key and kind: the router probe, each internet
    /// and edge instrument.
    fn probes(&self) -> Vec<(String, Kind, hopsense_core::probe::ProbeControl)> {
        self.d
            .local_probe
            .iter()
            .chain(
                self.d
                    .internet
                    .iter()
                    .chain(self.d.edge.iter())
                    .filter_map(|i| i.probe.as_ref()),
            )
            .map(|p| (p.key.clone(), p.kind, p.control().clone()))
            .collect()
    }

    /// Sends get out again, on every probe.
    fn transmit_all(&self) {
        for c in self.controls() {
            c.transmitted();
        }
    }

    /// The rows the outage machinery writes: outages, quiet legs and
    /// disruptions. Link events (associations, band changes) are not its.
    fn connection_events(&self) -> Vec<hopsense_core::store::Event> {
        self.events()
            .into_iter()
            .filter(|e| {
                matches!(
                    e.kind.as_str(),
                    "outage" | "gateway-quiet" | "icmp-quiet" | "disruption"
                )
            })
            .collect()
    }
}

/// The index and the Response pillar come from the minute the sink scores,
/// not the live 30 s (scoring-review 11, 2026-09-23): probes lost in a
/// minute's last half read 66 on the panel and 76 on the dashboard. After
/// a flush the published Responsiveness is that minute's; the live `lag`
/// still reads the last 30 s for the line a person watches.
#[test]
fn the_index_is_scored_from_the_minute_the_sink_scores() {
    let mut h = harness(false);
    // Before the first minute the live window scores, and says so.
    h.run_for(20.0, replies);
    let early = h.d.compose_live(h.now());
    assert!(h.d.store.last_minute().unwrap().is_none());
    let from = early
        .scored_from
        .as_ref()
        .expect("the live window's figures");
    assert_eq!((from.window_s, &from.internet), (30.0, &early.internet));
    assert_eq!(early.scored_lag, early.lag);
    h.run_for(70.0, replies);
    // The internet stops answering for most of the next minute's last half.
    let before_flush = 120.0 - h.now().rem_euclid(60.0);
    h.run_for(before_flush.max(1.0) - 25.0, replies);
    h.run_for(24.0, internet_lost);
    h.run_for(2.0, replies);
    let row = h.d.store.last_minute().unwrap().expect("a flushed minute");
    let minute_lag = hopsense_core::score::lag_ms(&row.internet);
    let live = h.d.compose_live(h.now());
    assert_eq!(live.scored_lag, minute_lag, "the index's lag is the row's");
    // And the figures it was folded from are the row's, for the panel's
    // make-up of it (2026-10-12).
    let from = live.scored_from.as_ref().expect("the minute's figures");
    assert_eq!((from.window_s, &from.internet), (60.0, &row.internet));
    assert_ne!(
        live.scored_lag, live.lag,
        "the live window differs here: {live:?}"
    );
    let snap = h.d.shared.snapshot();
    assert_eq!(
        snap.responsiveness,
        minute_lag.map(|l| hopsense_core::score::responsiveness(Some(l)))
    );
}

fn internet_lost(key: &str) -> Option<f64> {
    if key == "local" { Some(2.0) } else { None }
}

/// A clean few seconds with no internet reply while the router answers is
/// stored as the internet side's disruption (Nexthop 0.2.56). The reply that
/// ends a run on the internet leg is one of the seated instruments' own
/// samples, so a reply check closed at its end let every such blip vouch for
/// itself: one sink had router disruptions and internet outages stored but
/// not one internet disruption, ever (2026-09-18).
#[test]
fn a_brief_internet_interruption_is_stored_as_the_internet_sides() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    h.run_for(3.0, internet_lost);
    h.run_for(10.0, replies);
    let events = h.connection_events();
    let blips: Vec<_> = events.iter().filter(|e| e.kind == "disruption").collect();
    assert_eq!(blips.len(), 1, "{events:?}");
    assert_eq!(blips[0].leg, "wan");
    assert!(events.iter().all(|e| e.kind != "outage"), "{events:?}");
}

// -- item 1: an unknown router leg is not an answering one

/// A Mac with Local Network access denied has no router leg, ever. When the
/// home router rebooted, the internet instruments lost for a minute and the
/// agent opened "router answers, nothing past it does" — about a router it
/// had never asked — and charged the ISP.
#[test]
fn a_router_reboot_behind_a_denied_local_network_is_not_charged_to_the_isp() {
    let mut h = harness(false);
    h.refuse("local");
    h.run_for_except(20.0, "local", replies);
    // The router reboots: everything past this machine is silent.
    h.run_for_except(60.0, "local", |_| None);
    h.run_for_except(20.0, "local", replies);
    let events = h.connection_events();
    assert!(
        events.iter().all(|e| e.leg != "wan"),
        "an unknown router leg cannot vouch for the ISP's: {events:?}"
    );
    assert!(
        h.d.notifications.iter().all(|n| n.summary != WAN.alarm.0),
        "nobody is told the ISP is down: {:?}",
        h.d.notifications
    );
}

/// The same with the router leg merely stale (the probe produced nothing for
/// longer than a stream is readable) rather than blocked.
#[test]
fn internet_losses_while_the_router_leg_is_stale_open_nothing() {
    let mut h = harness(false);
    h.run_for(20.0, replies);
    // The gateway probe goes silent — no replies, no losses — while the
    // internet still answers, until its stream is past being readable…
    h.run_for_except(leg::LEG_STALE_S + 4.0, "local", replies);
    // …and only then does the internet stop answering.
    h.run_for_except(40.0, "local", |_| None);
    let events = h.connection_events();
    assert!(
        events.iter().all(|e| e.leg != "wan"),
        "a stale router leg is unknown, not ok: {events:?}"
    );
}

/// The Wi-Fi goes away while awake: no default route, every send refused.
/// The agent said "wan-down" from the route it no longer had.
#[test]
fn a_route_that_disappears_is_no_route_not_the_internet_down() {
    let mut h = harness(false);
    h.run_for(20.0, replies);
    h.net.drop_route();
    for key in h.prober.keys() {
        h.refuse(&key);
    }
    h.run_blank(30.0);
    assert_eq!(h.d.state(), "no-route");
    assert!(
        h.connection_events().iter().all(|e| e.kind != "outage"),
        "{:?}",
        h.connection_events()
    );
    // The same network comes back: no rebuild, and the route is present.
    let spawned = h.prober.spawn_count();
    *h.net.route.borrow_mut() = Some(hopsense_core::platform::Route {
        iface: "eth0".into(),
        iface_index: 2,
        iface_id: "2".into(),
        kind: hopsense_core::platform::IfaceKind::Ethernet,
        gateway: Some("192.168.1.1".parse().unwrap()),
    });
    h.unrefuse("local");
    h.run_for(1.0, replies);
    assert_ne!(h.d.state(), "no-route");
    assert_eq!(
        h.prober.spawn_count(),
        spawned,
        "the same network is not a rebuild"
    );
}

// -- nothing gets out: no network, or a router down behind a mesh node
//
// A test home, 2026-09-28 (design/blocked-and-no-network.md): its mesh
// router rebooted while a MacBook Air stayed associated to a mesh node, and
// macOS refused every send, the router's and the internet's, as
// unreachable. The agent called that this machine refusing, asked for the
// Local Network permission, and stopped watching the router's outage after
// 13 s; two other machines in the home did the same.
//
// Each case runs twice: with the pool alone (`ProbeConfig::default()`, a
// machine that is not enrolled) and with the instruments a sink serves
// every home it enrols. Until 2026-11-11 only the first ran, and the
// second never reached the state at all: its `dns` and `http` instruments
// never report a refusal, and the rule waited for every instrument's.

/// The instruments a sink serves a home: `probeconfig.Household()` with one
/// far target (`probeconfig.Far`). The pool, and beside it the observed
/// instruments: QUIC to two anchors, a fresh-name lookup (`dns`),
/// common-name lookups (`dns-common`), first byte (`http`) and the far
/// target's connection (`http`). Reserved names and addresses stand in for
/// the sink's.
fn served_household() -> ProbeConfig {
    let observed = |key: &str, kind: Kind, target: &str| InstrumentCfg {
        key: key.into(),
        kind,
        target: target.into(),
        port: None,
        sni: None,
        path: None,
        observed: true,
    };
    let mut cfg = ProbeConfig {
        version: 9,
        ..ProbeConfig::default()
    };
    cfg.internet.extend([
        InstrumentCfg {
            port: Some(443),
            sni: Some("quic.example".into()),
            ..observed("quic-google", Kind::Quic, "203.0.113.30")
        },
        InstrumentCfg {
            port: Some(443),
            sni: Some("anchor.example".into()),
            ..observed("quic-anchor", Kind::Quic, "198.51.100.9")
        },
        observed("dns-resolver", Kind::Dns, "dns.example"),
        observed("dns-common", Kind::DnsCommon, ""),
        InstrumentCfg {
            path: Some("/cdn-cgi/trace".into()),
            ..observed("http-trace", Kind::Http, "trace.example")
        },
        InstrumentCfg {
            path: Some("/far".into()),
            ..observed("http-far-one", Kind::Http, "far.example")
        },
    ]);
    cfg
}

/// An enrolled machine running [`served_household`], every instrument of
/// it started.
fn served_harness() -> Harness {
    let json = serde_json::to_string(&served_household()).unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &json).unwrap();
        s.meta_set(META_PROBE_CONFIG_AGENT, AGENT_VERSION).unwrap();
    });
    h.net.set_dns("trace.example", &["198.51.100.80"]);
    h.net.set_dns("far.example", &["198.51.100.81"]);
    h.d.start();
    assert_eq!(h.d.probe_config.version, 9);
    let running: Vec<&str> =
        h.d.internet
            .iter()
            .filter(|i| i.probe.is_some())
            .map(|i| i.cfg.key.as_str())
            .collect();
    assert_eq!(
        running.len(),
        10,
        "every served instrument runs: {running:?}"
    );
    h
}

/// With the Wi-Fi still associated, nothing getting out is the router's
/// outage: watched, stored as lost probes, closed when the router answers.
#[test]
fn a_router_down_behind_a_mesh_node_is_its_outage_not_a_permission() {
    a_router_down_behind_a_mesh_node(harness(true));
}

#[test]
fn a_router_down_behind_a_mesh_node_is_its_outage_with_the_instruments_a_sink_serves() {
    a_router_down_behind_a_mesh_node(served_harness());
}

fn a_router_down_behind_a_mesh_node(mut h: Harness) {
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(30.0, replies);
    h.run_refusing(120.0, "No route to host (os error 65)");
    assert!(h.d.no_network());
    assert!(h.d.refusals_lost, "the Wi-Fi is associated");
    assert_eq!(h.d.router_refusal(), None, "no permission is asked for");
    assert!(h.d.shared.snapshot().router_blocked.is_none());
    let outages: Vec<_> = h
        .connection_events()
        .into_iter()
        .filter(|e| e.kind == "outage")
        .collect();
    assert_eq!(outages.len(), 1, "{outages:?}");
    assert_eq!(outages[0].leg, "local", "the router's, never the ISP's");
    assert!(
        outages[0].ended_ts.is_none(),
        "open while the router is gone"
    );
    assert_eq!(h.d.state(), "local-down");
    // On the wire the minutes are the router's outage, never refusals: a
    // blocked router would have the sink call them unwatched.
    let line = h.minute_lines().last().cloned().expect("a minute");
    let row: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert!(row.get("blocked").is_none(), "{line}");
    assert!(row["local"]["count"].as_u64().unwrap_or(0) > 0, "{line}");
    assert_eq!(row["local"]["loss"].as_f64(), Some(1.0), "{line}");
    // The router answers again.
    h.transmit_all();
    h.run_for(20.0, replies);
    assert!(!h.d.refusals_lost);
    let outages: Vec<_> = h
        .connection_events()
        .into_iter()
        .filter(|e| e.kind == "outage")
        .collect();
    assert_eq!(outages.len(), 1, "{outages:?}");
    assert!(
        outages[0].ended_ts.is_some(),
        "closed on the reply: {outages:?}"
    );
    assert_eq!(h.d.state(), "ok");
}

/// A MacBook Air, 2026-11-08: a mesh node it roamed to was being reflashed,
/// the router's outage opened, and ten seconds later macOS dropped the
/// default route with the Wi-Fi still associated. The state turned
/// `no-route`, which withholds nothing in `score::scored_now`; the router,
/// still on the link, took echoes it never answered, so the window was
/// never empty and its probe never refused: the panel said "No network"
/// beside an index of 94, excellent, built from Reliability and Speed
/// alone, while its events said "router unreachable". No route is nothing
/// measured, and with the router's outage open it is that outage.
#[test]
fn no_route_with_the_wifi_associated_publishes_no_index() {
    let mut h = harness(true);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(90.0, replies);
    // Speed stands on its own checks, as the Air's did: with no Response
    // left, it is what an index would be built from.
    let net = h.d.network().unwrap().fingerprint;
    for i in 0..3 {
        h.d.store
            .put_test(&recorded_check(
                h.now() as i64 - 3000 + i * 900,
                &net,
                240.0,
                60.0,
            ))
            .unwrap();
    }
    h.run_for(5.0, replies);
    let snap = h.shared.snapshot();
    assert!(snap.speed.scored, "three checks set Speed");
    assert!(snap.index.is_some(), "measuring: an index");
    // The default route goes; the router stays on the link, so its echoes
    // still leave and go unanswered, while everything past it is refused.
    h.net.drop_route();
    for key in h.prober.keys().into_iter().filter(|k| k != "local") {
        h.refuse(&key);
    }
    h.run_for(1.0, |_| None);
    assert_eq!(h.d.state(), "no-route", "before the router's outage opens");
    assert!(
        !h.d.router_blocked(),
        "the router's echoes leave and are lost"
    );
    let now = h.now();
    let live = h.d.compose_live(now);
    assert_eq!(
        h.d.score_now(now, &live).0,
        None,
        "no route: nothing is measured, so nothing is scored"
    );
    h.run_for(60.0, |_| None);
    assert_eq!(
        h.d.state(),
        "local-down",
        "the Wi-Fi associated and the router's outage open: that outage"
    );
    assert_eq!(h.shared.snapshot().index, None);
}

/// The Wi-Fi itself gone and every send refused as unreachable: no network,
/// said as such. Not a permission, no outage charged to anyone, and the
/// refusals stay on the wire as what they are.
#[test]
fn every_send_refused_with_the_wifi_gone_is_no_network_and_charges_nothing() {
    every_send_refused_with_the_wifi_gone(harness(true));
}

#[test]
fn every_send_refused_with_the_wifi_gone_is_no_network_with_the_instruments_a_sink_serves() {
    every_send_refused_with_the_wifi_gone(served_harness());
}

fn every_send_refused_with_the_wifi_gone(mut h: Harness) {
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(50.0, replies);
    // The association goes first, long enough to be confirmed.
    h.net.set_link(None);
    h.run_for(
        crate::linkwatch::GAP_SAMPLES as f64 * crate::linkwatch::SAMPLE_S + 2.0,
        replies,
    );
    h.run_refusing(120.0, "Network is unreachable (os error 51)");
    assert!(h.d.no_network());
    assert!(!h.d.refusals_lost);
    assert_eq!(h.d.state(), "no-route");
    assert_eq!(h.d.router_refusal(), None, "no permission is asked for");
    assert!(
        h.connection_events().iter().all(|e| e.kind != "outage"),
        "{:?}",
        h.connection_events()
    );
    let line = h.minute_lines().last().cloned().expect("a minute");
    assert!(line.contains("\"blocked\""), "{line}");
}

/// A refusal is not a sample, so half a minute into no network the live
/// window holds none. The menu's first line then said "No data yet" and
/// the mark turned from the outage cross to the idle ring, while the
/// tooltip and the panel went on saying "No network".
#[test]
fn no_network_is_still_said_and_drawn_once_the_live_window_is_empty() {
    no_network_once_the_live_window_is_empty(harness(true));
}

#[test]
fn no_network_is_still_said_once_the_window_is_empty_with_the_instruments_a_sink_serves() {
    no_network_once_the_live_window_is_empty(served_harness());
}

fn no_network_once_the_live_window_is_empty(mut h: Harness) {
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(30.0, replies);
    h.net.set_link(None);
    h.run_for(
        crate::linkwatch::GAP_SAMPLES as f64 * crate::linkwatch::SAMPLE_S + 2.0,
        replies,
    );
    h.run_refusing(
        LIVE_STATS_WINDOW_S + 10.0,
        "Network is unreachable (os error 51)",
    );
    let snap = h.shared.snapshot();
    assert_eq!(snap.state, "no-route");
    assert!(!snap.has_data, "nothing in the live window");
    assert_eq!(crate::tray::experience_line(&snap), "No network");
    assert_eq!(
        crate::tray::mark_of(&snap, snap.t).state,
        crate::tray::icon::IconState::Outage
    );
}

/// A pause stops the probes, so half a minute into it the live window is
/// empty. The menu's first line then said "No data yet" under "Score —
/// paused", and so did `live.json`'s verdict for the rest of the hour.
#[test]
fn a_pause_is_still_said_once_the_live_window_is_empty() {
    let mut h = harness(true);
    h.run_for(30.0, replies);
    h.shared.pause_for(h.now(), PAUSE_S);
    // The fake prober would go on feeding a stopped probe's series; a
    // stopped probe sends nothing.
    h.run_blank(LIVE_STATS_WINDOW_S + 10.0);
    let snap = h.shared.snapshot();
    assert!(snap.paused);
    assert!(!snap.has_data, "nothing in the live window");
    assert_eq!(crate::tray::experience_line(&snap), "Paused");
    assert_eq!(
        crate::tray::mark_of(&snap, snap.t).state,
        crate::tray::icon::IconState::Paused
    );
}

/// A firewall refusing everything this program sends is this machine's
/// doing, and is still said as a refusal with its advice.
#[test]
fn every_send_refused_for_a_permission_is_still_this_machine_refusing() {
    every_send_refused_for_a_permission(harness(false));
}

#[test]
fn every_send_refused_for_a_permission_is_this_machine_with_the_instruments_a_sink_serves() {
    every_send_refused_for_a_permission(served_harness());
}

fn every_send_refused_for_a_permission(mut h: Harness) {
    h.run_for(30.0, replies);
    h.run_refusing(30.0, "Operation not permitted (os error 1)");
    assert!(!h.d.no_network());
    assert!(!h.d.refusals_lost);
    assert!(h.d.router_refusal().is_some());
    assert_ne!(h.d.state(), "no-route");
    assert!(
        h.connection_events().iter().all(|e| e.kind != "outage"),
        "{:?}",
        h.connection_events()
    );
}

/// A Windows laptop on a phone hotspot, 2026-09-28
/// (design/blocked-and-no-network.md, "Amended"): the hotspot went away, the
/// router's probe was refused as unreachable 14 s before the last internet
/// instrument's, and for those seconds the panel said a firewall on this
/// computer blocked the router. Nothing past the router answered since the
/// refusal began, so nothing says this machine is the one refusing; replies
/// from before it do not count.
#[test]
fn a_router_refused_while_nothing_past_it_answers_is_not_this_machine_refusing() {
    a_router_refused_while_nothing_past_it_answers(harness(true));
}

#[test]
fn a_router_refused_while_nothing_past_it_answers_with_the_instruments_a_sink_serves() {
    a_router_refused_while_nothing_past_it_answers(served_harness());
}

fn a_router_refused_while_nothing_past_it_answers(mut h: Harness) {
    h.run_for(30.0, replies);
    {
        let c =
            h.d.local_probe
                .as_ref()
                .expect("a router probe")
                .control()
                .clone();
        let t = h.now();
        c.refused(t, "Network is unreachable (os error 101)");
        c.refused(t, "Network is unreachable (os error 101)");
    }
    // The internet's probes still go out, and nothing answers them.
    h.run_for_except(14.0, "local", |_| None);
    assert!(h.d.router_blocked());
    assert!(
        !h.d.no_network(),
        "no internet instrument has been refused yet"
    );
    assert_eq!(h.d.router_refusal(), None, "no firewall is blamed");
    h.d.last_live = 0.0;
    h.run_for_except(0.5, "local", |_| None);
    let snap = h.d.shared.snapshot();
    assert_eq!(snap.router_blocked, None);
    assert_eq!(
        snap.index, None,
        "nothing is scored while the router probe is refused, whoever refuses it"
    );
    let notice = crate::tray::router_refused_notice(cfg!(target_os = "macos")).0;
    assert!(
        h.d.notifications.iter().all(|n| n.summary != notice),
        "and nobody is told to allow anything"
    );
    // The internet answers again with the router still refused: that is
    // this machine refusing its router alone, and it is said.
    h.run_for_except(2.0, "local", replies);
    assert_eq!(
        h.d.router_refusal().as_deref(),
        Some("Network is unreachable (os error 101)")
    );
}

/// The state is decided by the instruments that read a leg, the ones the
/// wire's `blocked` list names (2026-10-03): an observed instrument is in
/// no leg, so it neither makes the state nor keeps a machine out of it. A
/// common-name lookup answering while the router and the whole pool are
/// refused does not say the network is there.
#[test]
fn an_observed_instrument_answering_alone_does_not_keep_the_machine_out_of_no_network() {
    let mut h = served_harness();
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(30.0, replies);
    h.run_refusing_but(60.0, "No route to host (os error 65)", &["dns-common"]);
    assert!(h.d.no_network());
    assert!(h.d.refusals_lost, "the Wi-Fi is associated");
    assert_eq!(h.d.router_refusal(), None, "no permission is asked for");
}

/// The test home's shape on 2026-09-28, on the instruments a sink
/// serves: the router gone behind the mesh node, macOS withdrawing the
/// default route with the Wi-Fi still associated, and every send refused
/// as unreachable. The router's outage opens and is stored as lost probes,
/// the headline is that outage, and nothing is scored.
#[test]
fn a_router_down_behind_a_mesh_node_with_the_route_withdrawn_is_its_outage() {
    let mut h = served_harness();
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(30.0, replies);
    h.net.drop_route();
    h.run_refusing(120.0, "No route to host (os error 65)");
    assert!(h.d.no_network());
    assert!(h.d.refusals_lost, "the Wi-Fi is associated");
    assert_eq!(h.d.router_refusal(), None, "no permission is asked for");
    let outages: Vec<_> = h
        .connection_events()
        .into_iter()
        .filter(|e| e.kind == "outage")
        .collect();
    assert_eq!(outages.len(), 1, "{outages:?}");
    assert_eq!(outages[0].leg, "local", "the router's, never the ISP's");
    assert_eq!(h.d.state(), "local-down");
    assert_eq!(h.shared.snapshot().index, None);
    let line = h.minute_lines().last().cloned().expect("a minute");
    let row: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert!(row.get("blocked").is_none(), "{line}");
    assert_eq!(row["local"]["loss"].as_f64(), Some(1.0), "{line}");
}

/// A cable pulled with the route left behind, and every send refused as
/// unreachable, on the instruments a sink serves: no network, said as
/// such. Off Wi-Fi a router down behind a switch reads the same, so the
/// refusals stay refusals and nothing is charged to anyone
/// (design/blocked-and-no-network.md, "What it does not change").
#[test]
fn a_cable_pulled_is_no_network_and_charges_nothing_with_the_instruments_a_sink_serves() {
    let mut h = served_harness();
    h.run_for(50.0, replies);
    h.run_refusing(120.0, "Network is unreachable (os error 101)");
    assert!(h.d.no_network());
    assert!(!h.d.refusals_lost, "not on Wi-Fi");
    assert_eq!(h.d.state(), "no-route");
    assert_eq!(h.d.router_refusal(), None, "no permission is asked for");
    assert!(
        h.connection_events().iter().all(|e| e.kind != "outage"),
        "{:?}",
        h.connection_events()
    );
    let line = h.minute_lines().last().cloned().expect("a minute");
    let row: serde_json::Value = serde_json::from_str(&line).unwrap();
    let blocked: Vec<&str> = row["blocked"]
        .as_array()
        .expect("the refusals on the wire")
        .iter()
        .filter_map(|b| b["instrument"].as_str())
        .collect();
    assert!(blocked.contains(&"tcp-anchor"), "{blocked:?}");
    assert!(
        !blocked
            .iter()
            .any(|k| k.starts_with("quic-") || *k == "dns-common"),
        "an observed instrument's refusal is no leg's: {blocked:?}"
    );
}

// -- item 2: the route is followed on the tick it changes

/// Waking on a different network than the one the machine slept on: the
/// gateway probe kept pinging the old router until the minute flush, and the
/// reference logged a minute of "router unreachable" on ten of ten such
/// wakes. Here the new router answers and the old one never will.
#[test]
fn waking_on_a_different_network_follows_the_new_router_at_once() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.away_for(away::AWAY_AFTER_S + 10.0);
    let gateway = || -> String {
        h.prober
            .spawned
            .borrow()
            .iter()
            .rev()
            .find(|s| s.key == "local")
            .map(|s| s.target.clone())
            .unwrap()
    };
    assert_eq!(gateway(), "10.0.0.1", "rebuilt on the first tick back");
    // Only the new router answers.
    let steps = ((away::WAKE_SUPPRESS_S + 60.0) / TICK_S) as usize;
    for _ in 0..steps {
        h.clock.advance(TICK_S);
        let t = h.now();
        let on_new = gateway() == "10.0.0.1";
        for key in h.prober.keys() {
            let rtt = if key == "local" && !on_new {
                None
            } else {
                Some(3.0)
            };
            h.prober.feed(&key, t, rtt);
        }
        h.d.tick(t);
    }
    assert!(
        h.connection_events().is_empty(),
        "nothing opened against the old router: {:?}",
        h.connection_events()
    );
}

/// Switching networks while awake with an internet outage open: the row is
/// a claim about probes that no longer exist, so it ends at the switch and
/// says its end was not seen, and nothing spans the rebuild.
#[test]
fn an_outage_open_at_a_network_switch_ends_at_the_switch() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.run_for(8.0, internet_lost);
    assert_eq!(h.d.state(), "wan-down");
    let switch = h.now();
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.run_for(40.0, replies);
    let outage = h
        .connection_events()
        .into_iter()
        .find(|e| e.kind == "outage")
        .expect("the outage was real");
    assert!(
        outage.ended_ts.is_some_and(|e| e as f64 <= switch + 1.0),
        "{outage:?} (switch at {switch})"
    );
    assert!(outage.detail.ends_with(leg::ENDED_UNKNOWN), "{outage:?}");
}

// -- item 3: one seam path, on a clock that counts through suspend

/// A run of losses pending when the loop stopped (under the four seconds an
/// outage needs), then a freeze. Below a stream's staleness horizon the
/// stream is still readable and the run carries; at and above the wake
/// window's threshold the freeze is a seam and nothing is dated before it.
#[test]
fn a_run_pending_before_a_freeze_is_never_completed_across_a_seam() {
    for gap in [1.0, 4.9, 6.0, 12.0, 29.0] {
        let mut h = harness(false);
        h.run_for(10.0, replies);
        // Two lost samples on every leg: a run, not yet an outage.
        h.run_for(1.0, |_| None);
        let freeze = h.now();
        h.away_for(gap);
        // The line stays dead after the freeze.
        h.run_for(20.0, |_| None);
        let early: Vec<_> = h
            .connection_events()
            .into_iter()
            .filter(|e| (e.ts as f64) < freeze + 0.5)
            .collect();
        if gap < away::RESUME_AFTER_S {
            assert!(
                !early.is_empty(),
                "gap {gap}: shorter than the stream's horizon, the run was watched and carries"
            );
        } else {
            assert!(
                early.is_empty(),
                "gap {gap}: a run from before a seam completed after it: {early:?}"
            );
        }
    }
}

/// Paused for an hour with the router down: the row used to be closed at
/// the first reply after resuming, as one hour-long outage.
#[test]
fn a_pause_ends_an_open_outage_where_the_pause_began() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.run_for(8.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    let paused_at = h.now();
    h.shared.pause_for(paused_at, 3600.0);
    h.run_blank(3600.0);
    h.shared.resume();
    h.run_for(10.0, replies);
    let outage = h
        .connection_events()
        .into_iter()
        .find(|e| e.kind == "outage")
        .expect("the outage was real");
    let ended = outage.ended_ts.expect("ended");
    assert!(
        ended as f64 <= paused_at + 1.0,
        "{outage:?} (paused at {paused_at})"
    );
    assert!(outage.detail.ends_with(leg::ENDED_UNKNOWN), "{outage:?}");
    assert!(
        h.d.notifications
            .iter()
            .all(|n| n.summary != LOCAL.recovered.0),
        "nothing was seen to recover"
    );
}

/// An internet outage open while the router is judged, then the router's
/// leg goes unknown for longer than a stream is readable, then it comes
/// back with the internet still dead.
#[test]
fn an_internet_outage_is_not_carried_across_a_stretch_the_router_was_unknown() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.run_for(8.0, internet_lost);
    assert_eq!(h.d.state(), "wan-down");
    let judged_until = h.now();
    h.refuse("local");
    h.run_for_except(15.0, "local", |_| None);
    let unknown_until = h.now();
    h.unrefuse("local");
    h.run_for(leg::RESUME_SETTLE_S + 15.0, internet_lost);

    let wan: Vec<_> = h
        .connection_events()
        .into_iter()
        .filter(|e| e.leg == "wan" && e.kind == "outage")
        .collect();
    assert_eq!(wan.len(), 2, "{wan:?}");
    let first = wan.iter().min_by_key(|e| e.ts).unwrap();
    let second = wan.iter().max_by_key(|e| e.ts).unwrap();
    assert!(
        first
            .ended_ts
            .is_some_and(|e| e as f64 <= judged_until + 1.0),
        "the first ends where the internet was last judged: {first:?} ({judged_until})"
    );
    assert!(
        second.ts as f64 >= unknown_until + leg::RESUME_SETTLE_S - 1.0,
        "the second is charged from the settle after the router came back: {second:?} \
         (unknown until {unknown_until})"
    );
}

/// NTP stepping the wall clock during a run, both ways. Forward, the old
/// agent read an hour of time away and a run as long as the step; backward,
/// its heartbeat stayed an hour ahead and it could not see the next absence.
#[test]
fn a_wall_clock_set_during_a_run_is_a_seam_in_either_direction() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.run_for(1.0, |_| None);
    let before = h.now();
    h.clock.step_wall(3600.0);
    h.run_for(10.0, |_| None);
    assert!(
        h.away_events().is_empty(),
        "a clock set forward is not an hour away: {:?}",
        h.away_events()
    );
    assert!(
        h.connection_events()
            .iter()
            .all(|e| !((e.ts as f64) < before + 0.5 && e.kind == "outage")),
        "no outage from before the step: {:?}",
        h.connection_events()
    );

    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.clock.step_wall(-3600.0);
    h.run_for(5.0, replies);
    h.away_for(away::AWAY_AFTER_S + 10.0);
    let away = h.away_events();
    assert_eq!(
        away.len(),
        1,
        "the absence after a backward step is seen: {away:?}"
    );
    let e = &away[0];
    assert_eq!(
        e.ended_ts.unwrap() - e.ts,
        (away::AWAY_AFTER_S + 10.0) as i64,
        "{e:?}"
    );
}

// -- the reference's wake sequence, replayed through this loop

/// The reference's #6 replay (44ffcb5, `test_daemon.py`), in this loop's
/// shape: healthy, then the internet's TCP probes failing half a second
/// before a freeze as the Wi-Fi drops; a freeze too short to be an absence
/// here; then the gateway's losses charged only after their grace period
/// (0.5 × 2.5 + 1 s) while the internet's fail at once, and a line that stays
/// dead past the wake window.
const PING_GRACE_S: f64 = 0.5 * 2.5 + 1.0;

fn replay_wake(
    h: &mut Harness,
    freeze_s: f64,
    wifi_back_after: f64,
    wan_back_after: f64,
) -> (f64, f64) {
    h.prober.late_losses("local", PING_GRACE_S);
    h.run_for(19.5, replies);
    h.run_for(0.5, internet_lost);
    let freeze = h.now();
    h.away_for(freeze_s);
    let wake = h.now();
    let steps = ((away::WAKE_SUPPRESS_S + 40.0) / TICK_S) as usize;
    for _ in 0..steps {
        h.clock.advance(TICK_S);
        let t = h.now();
        let since = t - wake;
        for key in h.prober.keys() {
            let rtt = if key == "local" {
                (since >= wifi_back_after).then_some(2.0)
            } else {
                (since >= wan_back_after).then_some(8.0)
            };
            h.prober.feed(&key, t, rtt);
        }
        h.d.tick(t);
    }
    (freeze, wake)
}

#[test]
fn the_reference_wake_sequence_leaves_no_event_dated_before_the_freeze() {
    let mut h = harness(false);
    let (freeze, _) = replay_wake(&mut h, 20.0, 6.0, away::WAKE_SUPPRESS_S + 15.0);
    let early: Vec<_> = h
        .connection_events()
        .into_iter()
        .filter(|e| (e.ts as f64) <= freeze + 1.0)
        .collect();
    assert!(early.is_empty(), "{early:?}");
    assert!(
        h.connection_events()
            .iter()
            .all(|e| !(e.leg == "local" && e.kind == "outage")),
        "the Wi-Fi re-joining is not the router: {:?}",
        h.connection_events()
    );
}

/// Guard on the replay itself, as the reference guards its own: with this
/// change's machinery switched off the same inputs produce the old
/// artefacts. If this ever stops failing the old way, the test above proves
/// nothing.
#[test]
fn the_wake_replay_reproduces_the_old_artefacts_without_the_seam_machinery() {
    let mut h = harness(false);
    h.d.legacy_seams = true;
    let (freeze, wake) = replay_wake(&mut h, 20.0, 6.0, away::WAKE_SUPPRESS_S + 15.0);
    let events = h.connection_events();
    let wan = events
        .iter()
        .find(|e| e.leg == "wan" && e.kind == "outage")
        .unwrap_or_else(|| panic!("no wan outage in the old behaviour: {events:?}"));
    assert_eq!(wan.detail, WAN.outage_detail, "{wan:?}");
    assert!(
        (wan.ts as f64) < freeze + 1.0,
        "the internet outage dated before the freeze: {wan:?} (freeze {freeze}, wake {wake})"
    );

    // …and the second: a row open across a hole, closed at the first reply
    // as though the hole had been watched.
    let mut h = harness(false);
    h.d.legacy_seams = true;
    h.run_for(5.0, replies);
    h.run_for(8.0, |_| None);
    let seam = h.now();
    h.away_for(20.0);
    let back = h.now();
    h.run_for(5.0, replies);
    let spans = h
        .connection_events()
        .into_iter()
        .any(|e| (e.ts as f64) < seam && e.ended_ts.is_some_and(|x| x as f64 >= back));
    assert!(
        spans,
        "the old behaviour spans the hole: {:?}",
        h.connection_events()
    );
}

// -- item 4: the router's stream in time order

/// A ping the gateway never answered is charged after its grace period,
/// stamped when it was sent, behind the replies that came after it. The leg
/// read that late loss as its newest sample: a fresh reply read as a loss,
/// and a run seeded from it. Since 2026-09-23 the series keeps itself in
/// time order as a sample is added (scoring-review 26), so the late loss
/// lands where its time belongs and is never the newest sample, in either
/// seam mode.
#[test]
fn a_late_charged_ping_behind_newer_replies_is_not_the_newest_sample() {
    for legacy in [false, true] {
        let mut h = harness(false);
        h.d.legacy_seams = legacy;
        h.prober.late_losses("local", PING_GRACE_S);
        h.run_for(10.0, replies);
        // One lost ping, then the router answers again.
        h.run_for(0.5, |key| if key == "local" { None } else { Some(8.0) });
        let mut charged = false;
        for _ in 0..((PING_GRACE_S + 1.0) / TICK_S) as usize {
            h.run_for(0.5, replies);
            let now = h.now();
            let raw = since(&h.d.local, leg::LEG_STREAM_WINDOW_S, now);
            assert!(
                raw.windows(2).all(|w| w[0].t <= w[1].t),
                "the stream is in time order: {raw:?}"
            );
            if raw.iter().any(|s| s.rtt.is_none()) {
                charged = true;
                assert!(
                    raw.last().is_some_and(|s| s.rtt.is_some()),
                    "the late loss is not the newest sample: {raw:?}"
                );
                assert!(
                    h.d.watch_local.run_since.is_none(),
                    "a late loss behind a newer reply seeded a run: {:?}",
                    h.d.watch_local
                );
            }
        }
        assert!(
            charged,
            "the fake charges the loss late, behind newer replies"
        );
    }
}

/// A freeze the wall clock hides: twenty seconds stopped, and the wall clock
/// corrected back by seventeen on waking, so the heartbeat sees three. Only
/// the awake clock can tell this from a slow pass, and before 2026-09-13 the
/// run pending when it froze was completed after it.
#[test]
fn a_freeze_the_wall_clock_hides_is_still_a_seam() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.run_for(1.0, |_| None);
    let freeze = h.now();
    h.clock.advance(20.0);
    h.clock.step_wall(-17.0);
    let t = h.now();
    h.d.tick(t);
    h.run_for(20.0, |_| None);
    let early: Vec<_> = h
        .connection_events()
        .into_iter()
        .filter(|e| (e.ts as f64) < freeze + 0.5)
        .collect();
    assert!(early.is_empty(), "{early:?}");
}

// ------------------------------------------------------------------- vpn
//
// design/vpn.md. The fake follower answers each destination's route
// the way the platforms do: by default through the default route's
// interface, through a tunnel when a test says so. The default route itself
// is always the physical one (`platform::default_route`), which is the
// platform's job and tested there (`platform::linux` route shapes,
// `platform::bsd_route`'s macOS shapes).

use hopsense_core::vpn::{Egress as TunnelEgress, TunnelType};

/// The last address the router probe was started on.
fn router_target(h: &Harness) -> Option<String> {
    h.prober
        .spawned
        .borrow()
        .iter()
        .rev()
        .find(|s| s.key == "local")
        .map(|s| s.target.clone())
}

fn tunnel_events(h: &Harness, kind: &str) -> Vec<hopsense_core::store::Event> {
    h.events().into_iter().filter(|e| e.kind == kind).collect()
}

fn minute_json(h: &Harness) -> serde_json::Value {
    let row = h.d.store.last_minute().unwrap().expect("a minute row");
    serde_json::to_value(&row).unwrap()
}

/// wg-quick with AllowedIPs 0/0: every probe target routes into `wg0`, with
/// no gateway, while the main table's default still names the router. The
/// probes are labelled, the router is still measured on the LAN, a silence
/// through the tunnel is the tunnel's and withholds the index, and nothing
/// stored says `wan`.
#[test]
fn a_full_tunnel_is_labelled_and_its_outage_is_the_tunnels_never_the_isps() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    assert!(h.d.vpn.is_none(), "no tunnel, no label");
    h.net.tunnel_everything("wg0", TunnelType::Wireguard);
    h.run_for(0.5, replies);
    assert!(h.d.vpn.is_none(), "one reading is not enough");
    h.run_for(1.0, replies);
    let v = h.d.vpn.as_ref().expect("measuring through the tunnel");
    assert_eq!(v.sighting.iface, "wg0");
    assert_eq!(v.sighting.scope(), vpn::Scope::Full);
    assert_eq!(
        v.sighting.via,
        ["icmp-anchor", "tcp-anchor", "tcp-cf", "tcp-google"]
    );
    assert_eq!(router_target(&h).as_deref(), Some("192.168.1.1"));
    let vpn_events = tunnel_events(&h, "vpn");
    assert_eq!(vpn_events.len(), 1, "{vpn_events:?}");
    assert_eq!(
        (vpn_events[0].leg.as_str(), vpn_events[0].severity.as_str()),
        ("tunnel", "info")
    );
    assert_eq!(vpn_events[0].detail, "Measured through a VPN (wg0)");
    assert_eq!(vpn_events[0].ended_ts, None, "an interval, open");

    h.run_for(105.0, replies);
    let row = minute_json(&h);
    assert_eq!(row["vpn"]["iface"], "wg0");
    assert_eq!(row["vpn"]["type"], "wireguard");
    assert_eq!(row["vpn"]["scope"], "full");
    assert_eq!(row["vpn"]["via"].as_array().unwrap().len(), 4);
    assert_eq!(row["vpn"]["since"], vpn_events[0].ts);
    assert!(
        row["local"]["count"].as_u64().unwrap() > 0,
        "the router leg is measured"
    );

    // The tunnel goes silent; the router answers.
    h.run_for(12.0, internet_lost);
    assert_eq!(h.d.state(), "tunnel-down");
    let outage = h
        .connection_events()
        .into_iter()
        .find(|e| e.kind == "outage")
        .expect("an outage");
    assert_eq!(outage.leg, "tunnel");
    assert_eq!(outage.detail, "VPN tunnel silent; the router answered");
    assert!(h.connection_events().iter().all(|e| e.leg != "wan"));
    assert_eq!(
        h.d.notifications.last().unwrap().summary,
        "No connection through the VPN"
    );
    h.run_for(4.0, replies);
    assert_eq!(h.d.state(), "ok");
    assert_eq!(
        h.d.notifications.last().unwrap().summary,
        "VPN connection recovered"
    );
    let snap_index_while_down = {
        h.run_for(8.0, internet_lost);
        h.d.last_live = 0.0;
        h.run_for(0.5, internet_lost);
        h.d.shared.snapshot()
    };
    assert_eq!(snap_index_while_down.state, "tunnel-down");
    assert_eq!(
        snap_index_while_down.index, None,
        "withheld as for wan-down"
    );
    h.run_for(4.0, replies);

    // A brief interruption is the tunnel's too, and it is stored: an
    // empty list once passed this vacuously (the reply check, 0.2.56).
    h.run_for(2.0, internet_lost);
    h.run_for(4.0, replies);
    let blips: Vec<_> = h
        .connection_events()
        .into_iter()
        .filter(|e| e.kind == "disruption")
        .collect();
    assert!(!blips.is_empty(), "the interruption was not stored");
    assert!(blips.iter().all(|e| e.leg == "tunnel"), "{blips:?}");

    // The tunnel goes away: the interval closes, the next outage is the WAN's.
    h.net.untunnel();
    h.run_for(1.5, replies);
    assert!(h.d.vpn.is_none());
    let closed = tunnel_events(&h, "vpn");
    assert!(closed[0].ended_ts.is_some(), "{closed:?}");
    h.run_for(12.0, internet_lost);
    assert_eq!(h.d.state(), "wan-down");
    let last = h
        .connection_events()
        .into_iter()
        .filter(|e| e.kind == "outage")
        .max_by_key(|e| e.id)
        .unwrap();
    assert_eq!(last.leg, "wan");
}

/// OpenVPN `redirect-gateway def1`: the probes route via the VPN peer on
/// `tun0`. The router leg keeps the physical router; the peer is never
/// probed as "the router" (the reference's finding).
#[test]
fn openvpn_def1_never_makes_the_vpn_peer_the_router() {
    let mut h = harness(false);
    h.run_for(3.0, replies);
    *h.net.tunnel_all.borrow_mut() = Some(TunnelEgress {
        iface: "tun0".into(),
        index: 41,
        gateway: Some("10.8.0.1".parse().unwrap()),
        tunnel: Some(TunnelType::Tun),
    });
    h.run_for(3.0, replies);
    assert_eq!(h.d.vpn.as_ref().unwrap().sighting.iface, "tun0");
    let spawned = h.prober.spawned.borrow();
    let routers: Vec<&str> = spawned
        .iter()
        .filter(|s| s.key == "local")
        .map(|s| s.target.as_str())
        .collect();
    assert!(routers.len() >= 2, "rebuilt on the tunnel: {routers:?}");
    assert!(routers.iter().all(|t| *t == "192.168.1.1"), "{routers:?}");
}

/// A Tailscale exit node. With LAN access the router is probed as ever;
/// without it the router's own address routes into `tailscale0`, so there is
/// no router probe, the local leg is unknown, and an unknown router judges no
/// internet outage (unknown is not ok) — never "router unreachable".
#[test]
fn a_tailscale_exit_node_without_lan_access_leaves_the_router_unknown_not_down() {
    let mut with_lan = harness(false);
    with_lan
        .net
        .tunnel_everything("tailscale0", TunnelType::Tailscale);
    with_lan.run_for(3.0, replies);
    assert_eq!(
        with_lan.d.vpn.as_ref().unwrap().sighting.tunnel,
        TunnelType::Tailscale
    );
    assert!(with_lan.d.local_probe.is_some());

    let mut h = harness(false);
    h.run_for(3.0, replies);
    let ts = TunnelEgress {
        iface: "tailscale0".into(),
        index: 42,
        gateway: None,
        tunnel: Some(TunnelType::Tailscale),
    };
    *h.net.tunnel_all.borrow_mut() = Some(ts.clone());
    h.net.route_address("192.168.1.1", Some(ts));
    h.run_for(3.0, replies);
    assert!(h.d.gateway_tunnelled);
    assert!(
        h.d.local_probe.is_none(),
        "no router probe through the tunnel"
    );
    h.run_for(20.0, |_| None);
    assert!(
        h.connection_events().is_empty(),
        "nothing judged without a router leg: {:?}",
        h.connection_events()
    );
    assert_ne!(h.d.state(), "local-down");
}

/// The tailnet routes this machine's own LAN: a peer advertises the subnet
/// it stands on, so the router's own address goes into `tailscale0`.
fn lan_into_tailscale(h: &Harness) {
    h.net.route_address(
        "192.168.1.1",
        Some(TunnelEgress {
            iface: "tailscale0".into(),
            index: 42,
            gateway: None,
            tunnel: Some(TunnelType::Tailscale),
        }),
    );
}

/// The newest spawn of `key`: its target and the interface it was pinned to.
fn last_spawn(h: &Harness, key: &str) -> Option<(String, Option<String>)> {
    h.prober
        .spawned
        .borrow()
        .iter()
        .rev()
        .find(|s| s.key == key)
        .map(|s| (s.target.clone(), s.pin.clone()))
}

/// The Zenbook on 2026-10-11: a tailnet peer advertised the LAN it stood
/// on, the router's own address went into `tailscale0`, and the agent left
/// the router unprobed for a day while every internet probe left by the
/// Wi-Fi through that router (11.5 ms to the router through the peer,
/// 2.3 ms pinned to the Wi-Fi). The internet's own routes prove the link,
/// so the router's echo and the pair's are pinned to it; nothing here is a
/// VPN, and the internet's instruments are never pinned.
#[test]
fn a_tunnel_routing_only_the_lan_pins_the_router_to_its_link() {
    let mut h = harness_with(false, T0, |_| {});
    h.prober.with_pairs();
    h.d.start();
    h.run_for(3.0, replies);
    lan_into_tailscale(&h);
    h.run_for(3.0, replies);
    assert!(h.d.gateway_tunnelled);
    assert!(h.d.router_pinned);
    assert!(h.d.vpn.is_none(), "the internet goes direct: no VPN");
    assert!(h.d.local_probe.is_some());
    assert_eq!(
        last_spawn(&h, "local"),
        Some(("192.168.1.1".into(), Some("eth0".into())))
    );
    let (pair, pin) = last_spawn(&h, "pair").expect("the pair runs");
    assert!(pair.starts_with("192.168.1.1 + "), "{pair}");
    assert_eq!(pin.as_deref(), Some("eth0"));
    let pinned_elsewhere: Vec<String> = h
        .prober
        .spawned
        .borrow()
        .iter()
        .filter(|s| s.key != "local" && s.key != "pair" && s.pin.is_some())
        .map(|s| s.key.clone())
        .collect();
    assert!(pinned_elsewhere.is_empty(), "{pinned_elsewhere:?}");
    h.d.last_live = 0.0;
    h.run_for(0.5, replies);
    assert!(!h.d.shared.snapshot().legs.router_unprobed);

    // The peer stops routing the LAN: the router is on its own route again.
    h.net.untunnel();
    h.run_for(3.0, replies);
    assert!(!h.d.gateway_tunnelled && !h.d.router_pinned);
    assert_eq!(last_spawn(&h, "local"), Some(("192.168.1.1".into(), None)));
}

/// Whenever the internet goes through a tunnel too (an exit node without
/// LAN access, a full VPN, a split one), the router stays unprobed as
/// before: going around a tunnel the person asked for is not ours to do,
/// and a firewall dropping the pinned echo would read as Wi-Fi loss.
#[test]
fn with_the_internet_in_a_tunnel_the_router_is_never_pinned() {
    let wg0 = TunnelEgress {
        iface: "wg0".into(),
        index: 43,
        gateway: None,
        tunnel: Some(TunnelType::Wireguard),
    };
    // A full tunnel.
    let mut h = harness(false);
    h.run_for(3.0, replies);
    *h.net.tunnel_all.borrow_mut() = Some(wg0.clone());
    lan_into_tailscale(&h);
    h.run_for(3.0, replies);
    assert!(h.d.gateway_tunnelled && !h.d.router_pinned);
    assert!(h.d.local_probe.is_none());
    // A split one: the anchor alone through the tunnel is enough.
    let mut h = harness(false);
    h.run_for(3.0, replies);
    h.net.route_address("1.1.1.1", Some(wg0));
    lan_into_tailscale(&h);
    h.run_for(3.0, replies);
    assert!(h.d.vpn.is_some());
    assert!(h.d.gateway_tunnelled && !h.d.router_pinned);
    assert!(h.d.local_probe.is_none());
    let pinned = h.prober.spawned.borrow().iter().any(|s| s.pin.is_some());
    assert!(!pinned, "nothing pinned while the internet is tunnelled");
}

/// A machine that cannot pin (Windows, whose ICMP helper has no interface)
/// leaves the router unprobed: the echo is never left to the route the pin
/// was for, which is the tunnel, and whose figure is not the router's.
#[test]
fn a_refused_pin_leaves_the_router_unprobed_never_on_the_tunnel() {
    let mut h = harness_with(false, T0, |_| {});
    h.prober.with_pairs();
    h.prober.no_pins();
    h.d.start();
    h.run_for(3.0, replies);
    let before = h.prober.spawned.borrow().len();
    lan_into_tailscale(&h);
    h.run_for(3.0, replies);
    assert!(h.d.router_pinned, "the condition holds");
    assert!(h.d.local_probe.is_none() && h.d.pair_probe.is_none());
    let routers_since = h.prober.spawned.borrow()[before..]
        .iter()
        .filter(|s| s.key == "local" || s.key == "pair")
        .count();
    assert_eq!(routers_since, 0, "no router echo by the tunnel's route");
    // Nothing asks the router, so nothing may call it silent.
    h.d.last_live = 0.0;
    h.run_for(0.5, replies);
    assert!(h.d.shared.snapshot().legs.router_unprobed);
}

/// A MacBook Air on 2026-09-13: a macOS system VPN on `ppp0` carries every
/// probe, the router stays on `en0`, and Tailscale's `utun8` is up carrying
/// only the tailnet. The VPN is `ppp0`; `utun8` is nothing.
#[test]
fn the_m4_shape_names_ppp0_and_not_the_idle_utun() {
    let mut h = harness_with(false, T0, |_| {});
    h.net.set_route("en0", "192.168.10.1", "aa:bb:cc:dd:ee:10");
    // utun8 routes the tailnet, which no probe targets.
    h.net.route_address(
        "100.100.100.100",
        Some(TunnelEgress {
            iface: "utun8".into(),
            index: 25,
            gateway: None,
            tunnel: Some(TunnelType::Tun),
        }),
    );
    h.d.start();
    h.run_for(5.0, replies);
    assert!(
        h.d.vpn.is_none(),
        "a tunnel carrying no probe route is not a VPN"
    );
    assert!(tunnel_events(&h, "vpn").is_empty());
    *h.net.tunnel_all.borrow_mut() = Some(TunnelEgress {
        iface: "ppp0".into(),
        index: 26,
        gateway: None,
        tunnel: Some(TunnelType::Ppp),
    });
    h.run_for(3.0, replies);
    let v = h.d.vpn.as_ref().unwrap();
    assert_eq!(
        (v.sighting.iface.as_str(), v.sighting.tunnel),
        ("ppp0", TunnelType::Ppp)
    );
    assert_eq!(router_target(&h).as_deref(), Some("192.168.10.1"));
}

/// A split tunnel: only the anchor's routes go into `wg0`. Labelled partial,
/// and a silence on the internet side is still never stored as the ISP's.
#[test]
fn a_split_tunnel_is_partial_and_never_the_isps() {
    let mut h = harness(false);
    h.run_for(3.0, replies);
    h.net.route_address(
        "1.1.1.1",
        Some(TunnelEgress {
            iface: "wg0".into(),
            index: 40,
            gateway: None,
            tunnel: Some(TunnelType::Wireguard),
        }),
    );
    h.run_for(3.0, replies);
    let v = h.d.vpn.as_ref().unwrap();
    assert_eq!(v.sighting.scope(), vpn::Scope::Partial);
    assert_eq!((v.sighting.via.len(), v.sighting.probed), (2, 4));
    assert_eq!(
        tunnel_events(&h, "vpn")[0].detail,
        "Partly measured through a VPN (wg0)"
    );
    h.run_for(12.0, internet_lost);
    let outage = h
        .connection_events()
        .into_iter()
        .find(|e| e.kind == "outage")
        .unwrap();
    assert_eq!(outage.leg, "tunnel");
    // Back to full: the partial interval ends and a full one begins.
    h.run_for(4.0, replies);
    h.net.tunnel_everything("wg0", TunnelType::Wireguard);
    h.run_for(3.0, replies);
    let events = tunnel_events(&h, "vpn");
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(
        events
            .iter()
            .any(|e| e.detail == "Measured through a VPN (wg0)" && e.ended_ts.is_none())
    );
}

/// An interval open when the machine went away ends at the last watched
/// moment and a new one begins when watching does; a pause is the same.
#[test]
fn vpn_and_tether_intervals_end_where_watching_did() {
    let mut h = harness_with(false, T0, |_| {});
    h.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    h.d.start();
    h.net.tunnel_everything("wg0", TunnelType::Wireguard);
    h.run_for(5.0, replies);
    assert_eq!(tunnel_events(&h, "vpn").len(), 1);
    assert_eq!(tunnel_events(&h, "tether").len(), 1);
    let freeze = h.now();
    h.away_for(900.0);
    h.run_for(5.0, replies);
    for kind in ["vpn", "tether"] {
        let events = tunnel_events(&h, kind);
        assert_eq!(events.len(), 2, "{kind}: {events:?}");
        let first = events.iter().min_by_key(|e| e.ts).unwrap();
        let second = events.iter().max_by_key(|e| e.ts).unwrap();
        assert!(
            first.ended_ts.is_some_and(|e| e as f64 <= freeze + 0.5),
            "{kind}: closed at the last watched moment: {first:?} ({freeze})"
        );
        assert!(second.ts as f64 >= freeze + 900.0, "{kind}: {second:?}");
        assert_eq!(second.ended_ts, None);
    }
    // A pause ends them too.
    let paused_at = h.now();
    h.shared.pause_for(paused_at, 600.0);
    h.run_blank(590.0);
    for kind in ["vpn", "tether"] {
        let events = tunnel_events(&h, kind);
        assert!(
            events
                .iter()
                .all(|e| e.ended_ts.is_some_and(|t| t as f64 <= paused_at + 1.0)),
            "{kind}: {events:?}"
        );
    }
    // A rebuild is not a hole in the watching: it closes nothing.
    h.shared.resume();
    h.run_for(5.0, replies);
    let before = tunnel_events(&h, "vpn").len();
    h.d.rebuild_probes();
    h.run_for(5.0, replies);
    assert_eq!(tunnel_events(&h, "vpn").len(), before);
}

/// A run that starts on a hotspot opens the interval; leaving closes it.
/// A metered home network is not a phone.
#[test]
fn a_tether_interval_opens_on_a_hotspot_start_and_closes_on_leaving() {
    let mut h = harness_with(false, T0, |_| {});
    h.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    h.d.start();
    h.run_for(1.0, replies);
    let events = tunnel_events(&h, "tether");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        (events[0].leg.as_str(), events[0].severity.as_str()),
        ("local", "info")
    );
    assert_eq!(events[0].detail, "Measured through a hotspot (iPhone)");
    h.net.set_route("wlan0", "192.168.1.1", "aa:bb:cc:dd:ee:01");
    h.run_for(2.0, replies);
    let events = tunnel_events(&h, "tether");
    assert!(events[0].ended_ts.is_some(), "{events:?}");
    // No route at all is not leaving: reopened only by a phone route.
    h.net.drop_route();
    h.run_for(2.0, replies);
    assert_eq!(tunnel_events(&h, "tether").len(), 1);

    let mut home = harness(false);
    home.net.metered.set(Some(true));
    home.run_for(120.0, replies);
    assert!(
        tunnel_events(&home, "tether").is_empty(),
        "no phone invented"
    );
}

/// On a phone hotspot no alarm names the ISP or a router (2026-11-11):
/// the line is the phone's. A phone that lost its mobile data
/// raised "the fault is on the ISP side", the internet side's alarm on a
/// home network, in the loop's notice after five seconds and on the desktop
/// after two minutes; a phone that went away was "Router unreachable".
/// Leaving the hotspot brings the home network's words back.
#[test]
fn an_outage_on_a_hotspot_names_the_phone_never_the_isp_or_a_router() {
    fn said(h: &Harness, from: usize) -> Vec<String> {
        h.d.notifications[from..]
            .iter()
            .map(|n| format!("{} / {}", n.summary, n.body))
            .collect()
    }
    fn names_neither(lines: &[String]) -> bool {
        lines
            .iter()
            .all(|l| !l.contains("ISP") && !l.to_lowercase().contains("router"))
    }
    let mut h = harness_with(false, T0, |_| {});
    h.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    h.d.start();
    h.run_for(60.0, replies);
    assert_eq!(h.d.network().unwrap().kind.as_str(), "tether");

    // The phone loses its mobile data: it answers, nothing past it does.
    let before = h.d.notifications.len();
    h.run_for(OUTAGE_NOTICE_AFTER_S + 10.0, internet_lost);
    assert_eq!(h.d.state(), "wan-down");
    let down = said(&h, before);
    let alarm = format!("{} / {}", leg::WAN_TETHER.alarm.0, leg::WAN_TETHER.alarm.1);
    assert_eq!(
        down.iter().filter(|l| **l == alarm).count(),
        2,
        "the loop's notice and the desktop's, in the same words: {down:?}"
    );
    assert!(names_neither(&down), "{down:?}");
    let before = h.d.notifications.len();
    h.run_for(10.0, replies);
    let back = said(&h, before);
    assert!(!back.is_empty() && names_neither(&back), "{back:?}");

    // The phone itself goes away.
    let before = h.d.notifications.len();
    h.run_for(30.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    let down = said(&h, before);
    assert!(
        down.iter()
            .any(|l| l.starts_with(leg::LOCAL_TETHER.alarm.0)),
        "{down:?}"
    );
    assert!(names_neither(&down), "{down:?}");
    let before = h.d.notifications.len();
    h.run_for(10.0, replies);
    let back = said(&h, before);
    assert!(!back.is_empty() && names_neither(&back), "{back:?}");

    // Home again: the internet side's alarm is the home network's.
    h.net.set_route("wlan0", "192.168.1.1", "aa:bb:cc:dd:ee:01");
    h.run_for(60.0, replies);
    let before = h.d.notifications.len();
    h.run_for(30.0, internet_lost);
    let down = said(&h, before);
    assert!(
        down.iter().any(|l| l.ends_with(leg::WAN.alarm.1)),
        "{down:?}"
    );
}

/// Content checks through a tunnel run and carry its identity; Speed reads
/// only checks through the same tunnel; a VPN over a hotspot stays paused.
#[test]
fn content_checks_through_a_tunnel_run_and_are_keyed_by_it() {
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
    assert_eq!(h.tests_recorded(), 1, "a home-line check first");
    assert_eq!(h.d.speed_now(h.now()).down_mbps, Some(200.0));
    h.net.tunnel_everything("wg0", TunnelType::Wireguard);
    let mut tunnelled = FakeContent::ok(80.0, 20.0, h.now() + CONTENT_AFTER_NETWORK_CHANGE_S + 1.0);
    tunnelled.trace = hopsense_core::trace::parse_trace("ip=203.0.113.99\nloc=NL\ncolo=AMS\n");
    h.content.push(tunnelled);
    h.run_for(3.0, replies);
    assert!(h.d.vpn.is_some());
    assert_eq!(
        h.d.speed_now(h.now()).down_mbps,
        None,
        "home checks are not the tunnel's"
    );
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
    assert_eq!(
        h.content.count(),
        2,
        "a check after the tunnel came up, not paused"
    );
    let line = h
        .queued_lines()
        .into_iter()
        .rev()
        .find(|l| l.contains("\"type\":\"test\""))
        .unwrap();
    let rec: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(rec["vpn"], "wg0@AMS", "{line}");
    assert_eq!(h.d.speed_now(h.now()).down_mbps, Some(80.0));
    h.net.untunnel();
    h.run_for(2.0, replies);
    assert_eq!(
        h.d.speed_now(h.now()).down_mbps,
        Some(200.0),
        "the home line's own"
    );

    let mut phone = harness_with(false, T0, |_| {});
    phone
        .net
        .set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    phone.d.start();
    phone.net.tunnel_everything("wg0", TunnelType::Wireguard);
    phone.run_for(300.0, replies);
    assert!(phone.d.vpn.is_some());
    assert_eq!(phone.content.count(), 0, "the hotspot pause wins");
}

/// An ISP edge instrument reached through the tunnel is not the ISP's leg:
/// withheld from the minute and the live view.
#[test]
fn an_edge_reached_through_the_tunnel_is_withheld() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_v(2, "198.51.100.9", true));
    h.run_for(101.0, replies);
    assert!(h.d.store.last_minute().unwrap().unwrap().edge.is_some());
    h.net.tunnel_everything("wg0", TunnelType::Wireguard);
    h.run_for(65.0, replies);
    assert!(h.d.edge_tunnelled);
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert!(row.vpn.is_some());
    assert!(row.edge.is_none(), "{:?}", row.edge);
    assert!(h.d.compose_live(h.now()).edge.is_none());
}

/// And on a phone's hotspot: the edge is reached through the phone's
/// mobile network, so its split is the carrier's leg, never the ISP's
/// (scoring-review 5, 2026-09-23). Withheld from the minute and the live
/// view, as through a tunnel.
#[test]
fn an_edge_reached_past_a_phone_is_withheld() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_v(2, "198.51.100.9", true));
    h.run_for(101.0, replies);
    assert!(h.d.store.last_minute().unwrap().unwrap().edge.is_some());
    h.net.set_route("wlan0", "172.20.10.1", "aa:bb:cc:dd:ee:03");
    h.run_for(125.0, replies);
    assert_eq!(h.d.network().unwrap().kind.as_str(), "tether");
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert!(row.edge.is_none(), "{:?}", row.edge);
    assert!(h.d.compose_live(h.now()).edge.is_none());
}

/// design/dns.md: a `dns-common` instrument has no
/// target — its targets are the resolvers read on the device — starts
/// without an address to vet, at its own ten-second cadence, takes no
/// seat, and reports into the minute's `observed` map by its key, the
/// same statistic as the fresh-name instrument, beside it.
#[test]
fn a_dns_common_instrument_starts_without_a_target_and_is_observed_beside_the_fresh_name_one() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let mut cfg = config_v(2, "198.51.100.9", false);
    cfg.internet.push(InstrumentCfg {
        key: "dns-resolver".into(),
        kind: Kind::Dns,
        target: "dns.example".into(),
        port: None,
        sni: None,
        path: None,
        observed: true,
    });
    cfg.internet.push(InstrumentCfg {
        key: "dns-common".into(),
        kind: Kind::DnsCommon,
        target: String::new(),
        port: None,
        sni: None,
        path: None,
        observed: true,
    });
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(cfg);
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    assert_eq!(h.d.probe_config.version, 2);
    let common = h
        .prober
        .spawned
        .borrow()
        .iter()
        .rev()
        .find(|s| s.key == "dns-common")
        .cloned()
        .expect("the common-name instrument was spawned");
    assert_eq!(common.kind, Kind::DnsCommon);
    assert_eq!(common.target, "the system's resolvers");
    assert!(
        (common.interval_s - hopsense_core::probe::dns_common::DNS_COMMON_INTERVAL_S).abs() < 1e-9,
        "its own cadence, never the standby rate: {}",
        common.interval_s
    );
    let seated = h.d.seated_keys();
    assert!(
        !seated.contains(&"dns-common".to_string()),
        "an observed instrument takes no seat: {seated:?}"
    );
    // The pool answers in 8 ms, fresh names in 40 ms, common names in 12
    // ms with one in four lost, for two full minutes.
    let n = std::cell::Cell::new(0u32);
    h.run_for(120.0, |key| match key {
        "dns-common" => {
            n.set(n.get() + 1);
            (n.get() % 4 != 0).then_some(12.0)
        }
        "dns-resolver" => Some(40.0),
        _ => Some(8.0),
    });
    let row = h.d.store.last_minute().unwrap().unwrap();
    let common = row
        .observed
        .get("dns-common")
        .expect("the minute carries the instrument by key");
    assert!(common.stats.count >= 50, "{}", common.stats.count);
    assert_eq!(common.stats.p50, Some(12.0));
    let loss = common.stats.loss.expect("a loss rate");
    assert!((loss - 0.25).abs() < 0.05, "one in four lost: {loss}");
    assert!(common.phases.is_empty(), "no phases: one round trip");
    let fresh = row
        .observed
        .get("dns-resolver")
        .expect("beside the fresh-name one");
    assert_eq!(fresh.stats.p50, Some(40.0));
    assert_eq!(
        row.internet.p50,
        Some(8.0),
        "the internet leg never saw a lookup"
    );
    assert_eq!(row.observed.len(), 2);
    let line = h.minute_lines().last().cloned().unwrap();
    assert!(
        line.contains("\"dns-common\":{"),
        "on the wire by key: {line}"
    );
    let live = h.d.compose_live(h.now());
    assert_eq!(live.observed["dns-common"].p50, Some(12.0));
    assert_eq!(live.internet.p50, Some(8.0));
}

// ------------------------------------------------ name lookups failing

/// An ISP's probe configuration with its lookup instrument.
fn config_with_lookups() -> ProbeConfig {
    let mut cfg = config_v(2, "198.51.100.9", false);
    cfg.internet.push(InstrumentCfg {
        key: "dns-resolver".into(),
        kind: Kind::Dns,
        target: "dns.example".into(),
        port: None,
        sni: None,
        path: None,
        observed: true,
    });
    cfg
}

fn lookup_events(h: &Harness) -> Vec<hopsense_core::store::Event> {
    h.events()
        .into_iter()
        .filter(|e| e.kind == LOOKUPS_KIND)
        .collect()
}

/// design/dns.md: a house whose router and Cloudflare
/// answered while its resolver did not, and a tray that said 95. Names
/// failing while both legs answer open `dns-failing` at the first failed
/// lookup, turn the tray's line and mark, and close at the first answer;
/// the legs and the index are untouched.
#[test]
fn names_failing_while_both_legs_answer_open_an_interval_and_turn_the_tray() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    h.run_for(60.0, replies);
    assert!(lookup_events(&h).is_empty());

    let failed_from = h.now() + TICK_S;
    let names_fail = |key: &str| {
        if key == "dns-resolver" {
            None
        } else {
            Some(8.0)
        }
    };
    h.run_for(9.0, names_fail);
    assert!(lookup_events(&h).is_empty(), "nine seconds is not yet ten");
    h.run_for(6.0, names_fail);
    let events = lookup_events(&h);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].ts, failed_from as i64, "dated on the stream");
    assert_eq!(events[0].ended_ts, None);
    assert_eq!(events[0].leg, "", "about no leg");
    assert_eq!(events[0].severity, "warn");
    assert_eq!(h.d.state(), "ok", "the legs still answer");

    h.clock.advance(1.0);
    h.d.tick(h.now());
    let snap = h.shared.snapshot();
    assert_eq!(snap.lookups_failing_since, Some(failed_from));
    assert!(snap.index.is_some(), "the index is not withheld");
    assert_eq!(
        crate::tray::verdict::case_of(&snap),
        crate::tray::verdict::Case::LookupsFailing
    );
    assert!(
        crate::tray::verdict::verdict_line(&snap).starts_with("Name lookups failing since "),
        "{}",
        crate::tray::verdict::verdict_line(&snap)
    );
    let live: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(h.d.state_dir.join("live.json")).unwrap())
            .unwrap();
    assert_eq!(live["tray"]["lookups_failing_since"], failed_from);

    let answered_at = h.now() + TICK_S;
    h.run_for(5.0, replies);
    let events = lookup_events(&h);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].ended_ts, Some(answered_at as i64));
    h.clock.advance(1.0);
    h.d.tick(h.now());
    assert_eq!(h.shared.snapshot().lookups_failing_since, None);
    let wire: Vec<String> = h
        .queued_lines()
        .into_iter()
        .filter(|l| l.contains("\"kind\":\"dns-failing\""))
        .collect();
    assert!(!wire.is_empty(), "queued for the sink");
    let rec: serde_json::Value = serde_json::from_str(wire.last().unwrap()).unwrap();
    assert!(rec.get("leg").is_none(), "{rec}");
    assert_eq!(
        rec["detail"],
        "Name lookups failed while the router and the internet answered"
    );
}

/// A zone this network's resolver never answers is not names failing: the
/// watch is armed only where lookups have answered.
#[test]
fn a_network_where_lookups_never_answered_says_nothing() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    h.run_for(120.0, |key: &str| {
        if key == "dns-resolver" {
            None
        } else {
            Some(8.0)
        }
    });
    assert!(lookup_events(&h).is_empty());
    assert_eq!(h.shared.snapshot().lookups_failing_since, None);
}

/// Nothing past the router answering is an outage, and names failing
/// inside it are the outage's: no second interval says the same thing.
#[test]
fn lookups_failing_inside_an_outage_are_the_outages() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    h.run_for(60.0, replies);
    h.run_for(40.0, |key: &str| match key {
        "local" => Some(2.0),
        _ => None,
    });
    assert_eq!(h.d.state(), "wan-down");
    assert!(lookup_events(&h).is_empty(), "{:?}", lookup_events(&h));
}

/// A lookup check's answers: one configured server, 10.10.8.1, reached by
/// `egress`, and both public ones answering alike.
fn lookup_check(
    configured: Reply,
    egress: Option<hopsense_core::vpn::Egress>,
    public: Reply,
) -> Check {
    Check {
        configured: vec![Asked {
            resolver: "10.10.8.1".parse().unwrap(),
            reply: configured,
            egress,
        }],
        public: dns_check::public()
            .into_iter()
            .map(|resolver| Asked {
                resolver,
                reply: public,
                egress: None,
            })
            .collect(),
    }
}

/// A test laptop, 2026-11-04: a VPN set a resolver nothing could
/// reach and the tray said only "Name lookups failing". While names fail,
/// a check asks the machine's server and two public ones; where they
/// settle it the tray, the panel's file and the event's detail say whose
/// server is down, again each minute, and nothing is asked once names
/// resolve.
#[test]
fn a_check_names_whose_dns_server_fails_and_the_event_says_so() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    h.content.set_lookup(lookup_check(
        Reply::Silent,
        Some(hopsense_core::vpn::Egress {
            iface: "utun4".into(),
            index: 9,
            gateway: None,
            tunnel: Some(hopsense_core::vpn::TunnelType::Tun),
        }),
        Reply::Answered,
    ));
    h.run_for(60.0, replies);
    assert!(
        h.content.lookup_zones.borrow().is_empty(),
        "names resolve: nothing asked"
    );

    h.run_for(20.0, names_fail);
    assert_eq!(lookup_events(&h).len(), 1);
    assert_eq!(
        *h.content.lookup_zones.borrow(),
        ["dns.example"],
        "one check, about the instrument's zone"
    );
    let snap = h.shared.snapshot();
    let cause = snap.lookups_cause.clone().expect("the check settled it");
    assert_eq!(cause.cause, dns_check::Cause::Silent);
    assert_eq!(cause.whose, dns_check::Whose::Vpn);
    assert_eq!(cause.tunnel.as_deref(), Some("utun4"));
    assert_eq!(cause.public, dns_check::public());
    assert_eq!(
        crate::tray::verdict::case_of(&snap),
        crate::tray::verdict::Case::LookupsFailing
    );
    let line = crate::tray::verdict::verdict_line(&snap);
    assert!(
        line.starts_with("Your VPN's DNS server isn't answering"),
        "{line}"
    );
    assert!(
        !line.contains("1.1.1.1") && !line.contains("8.8.8.8"),
        "{line}"
    );
    let live = live_json(&h);
    assert_eq!(live["tray"]["lookups_cause"]["cause"], "silent");
    assert_eq!(live["tray"]["lookups_cause"]["whose"], "vpn");
    assert_eq!(live["tray"]["lookups_cause"]["resolver"], "10.10.8.1");

    h.run_for(50.0, names_fail);
    assert_eq!(
        h.content.lookup_zones.borrow().len(),
        1,
        "not again within the minute"
    );
    h.run_for(15.0, names_fail);
    assert_eq!(
        h.content.lookup_zones.borrow().len(),
        2,
        "again a minute later"
    );

    h.run_for(10.0, replies);
    let events = lookup_events(&h);
    assert!(events[0].ended_ts.is_some());
    let said = &dns_check::words().event.silent_vpn;
    assert_eq!(&events[0].detail, said);
    let wire: Vec<String> = h
        .queued_lines()
        .into_iter()
        .filter(|l| l.contains("\"kind\":\"dns-failing\""))
        .collect();
    let rec: serde_json::Value = serde_json::from_str(wire.last().unwrap()).unwrap();
    assert_eq!(rec["detail"], said.as_str());
    h.clock.advance(1.0);
    h.d.tick(h.now());
    assert_eq!(h.shared.snapshot().lookups_cause, None);
    h.run_for(180.0, replies);
    assert_eq!(
        h.content.lookup_zones.borrow().len(),
        2,
        "nothing asked once names resolve"
    );
}

/// A server that answers the check directly settles nothing: the words
/// and the event stay the ones names failing always had.
#[test]
fn a_check_that_settles_nothing_leaves_the_words() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    h.content
        .set_lookup(lookup_check(Reply::Answered, None, Reply::Answered));
    h.run_for(60.0, replies);
    h.run_for(20.0, names_fail);
    assert_eq!(h.content.lookup_zones.borrow().len(), 1);
    let snap = h.shared.snapshot();
    assert_eq!(snap.lookups_cause, None);
    assert!(
        crate::tray::verdict::verdict_line(&snap).starts_with("Name lookups failing since "),
        "{}",
        crate::tray::verdict::verdict_line(&snap)
    );
    h.run_for(10.0, replies);
    assert_eq!(
        lookup_events(&h)[0].detail,
        "Name lookups failed while the router and the internet answered"
    );
}

/// The router's own address is the router's server; the check's answer
/// reaches the desktop's notification too, without a public server.
#[test]
fn failing_lookups_name_the_routers_server_on_the_desktop() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    let mut c = lookup_check(Reply::Failed, None, Reply::Answered);
    c.configured[0].resolver = "192.168.1.1".parse().unwrap();
    h.content.set_lookup(c);
    h.run_for(3700.0, replies);
    h.run_for(330.0, names_fail);
    let words = crate::notices::Form::Websites.alert();
    assert_eq!(h.notifier.titles(), [words.title]);
    assert_eq!(
        h.notifier.shown.borrow()[0].1,
        "Your router's DNS server is refusing lookups."
    );
    let snap = h.shared.snapshot();
    assert_eq!(
        crate::tray::state_text(&snap),
        "Router DNS refusing lookups"
    );
}

/// A machine that goes away closes the interval where watching ended.
#[test]
fn an_absence_ends_the_lookup_interval_where_watching_did() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    h.run_for(60.0, replies);
    h.run_for(20.0, |key: &str| {
        if key == "dns-resolver" {
            None
        } else {
            Some(8.0)
        }
    });
    assert_eq!(lookup_events(&h).len(), 1);
    let last_watched = h.now();
    h.away_for(600.0);
    let events = lookup_events(&h);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].ended_ts, Some(last_watched as i64));
}

// ------------------------------------------------------------ recent.json

/// The panel's live chart reads the last half hour at five-second
/// resolution from `recent.json`, written beside `live.json` every five
/// seconds from the streams the loop already holds.
#[test]
fn recent_json_holds_the_last_half_hour_in_five_second_points() {
    let mut h = harness(false);
    h.run_with_window_open(30.0, replies);
    let path = h.d.state_dir.join("recent.json");
    let file: hopsense_core::recent::RecentFile =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file.v, 1);
    assert_eq!(file.bucket_s, 5.0);
    assert_eq!(file.points.len(), 360);
    assert!(
        h.now() - file.t <= 5.0,
        "rewritten every five seconds while the window is open"
    );
    let measured: Vec<_> = file.points.iter().filter(|p| p.total.is_some()).collect();
    assert!(measured.len() >= 4, "{measured:?}");
    for p in &measured {
        assert!(
            p.local.is_some() && p.wan.is_some() && p.loss == Some(0.0),
            "{p:?}"
        );
        assert!(!p.vpn);
    }
    // Everything before the agent started is a gap, not a zero.
    assert!(file.points[0].total.is_none() && file.points[0].loss.is_none());
}

/// Each point carries the Wi-Fi signal: the last reading the link watch took
/// in its five seconds. A signal that
/// changes shows on the points after it, and a link that goes is a gap,
/// never the last value carried on; off Wi-Fi there is none.
#[test]
fn recent_json_carries_the_wifi_signal_the_link_watch_read() {
    let read = |h: &Harness| -> hopsense_core::recent::RecentFile {
        let path = h.d.state_dir.join("recent.json");
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
    };
    let mut h = harness(false);
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_with_window_open(30.0, replies);
    let f = read(&h);
    let sig: Vec<Option<i32>> = f.points.iter().map(|p| p.sig).collect();
    assert_eq!(sig[359], Some(-58), "the newest point has the reading");
    assert!(
        sig[..300].iter().all(Option::is_none),
        "nothing before the agent started"
    );
    // The machine moves farther from its access point.
    h.net.set_link(Some(LinkInfo {
        rssi_dbm: Some(-74),
        ..wifi_link("02:00:00:00:00:01", 400.0)
    }));
    h.run_with_window_open(20.0, replies);
    let f = read(&h);
    assert_eq!(f.points[359].sig, Some(-74));
    assert!(
        f.points.iter().any(|p| p.sig == Some(-58)),
        "the earlier points keep theirs"
    );
    // The link goes: the points after it have no signal.
    h.net.set_link(None);
    h.run_with_window_open(20.0, replies);
    let f = read(&h);
    assert_eq!(f.points[359].sig, None, "no reading is a gap");
    assert!(f.points.iter().any(|p| p.sig == Some(-74)));
}

// -- after the router returns (2026-09-18, Nexthop 0.2.56)

/// A router that restarts, and an internet side that follows it back later
/// (a redial after the reboot). The router's row, then the internet's from
/// the router's return: together exactly the time without internet, no
/// overlap and no gap. The 30 s resume settle, which is for the machine's
/// own absence, used to swallow the redial. The internet's row says "not
/// back yet", because the router's own WAN side reconnecting is not
/// evidence that the fault was upstream.
#[test]
fn an_internet_side_still_down_when_the_router_returns_is_counted_from_its_return() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    h.run_for(20.0, |_| None); // the router restarts
    assert_eq!(h.d.state(), "local-down");
    let alarms_before = h.d.notifications.len();
    h.run_for(15.0, internet_lost); // it answers; nothing past it does yet
    h.run_for(10.0, replies);
    let events = h.connection_events();
    let local = events
        .iter()
        .find(|e| e.kind == "outage" && e.leg == "local")
        .expect("the router's outage");
    let wan = events
        .iter()
        .find(|e| e.kind == "outage" && e.leg == "wan")
        .unwrap_or_else(|| panic!("the redial went uncounted: {events:?}"));
    assert_eq!(wan.detail, leg::NOT_BACK_DETAIL);
    let router_back = local.ended_ts.expect("the router came back");
    assert!(
        (wan.ts - router_back).abs() <= 1,
        "dated from the router's return ({router_back}), not before or after it: {wan:?}"
    );
    let wan_end = wan.ended_ts.expect("the internet came back");
    assert!((13..=16).contains(&(wan_end - wan.ts)), "{wan:?}");
    let alarm = &h.d.notifications[alarms_before..];
    assert!(
        alarm.iter().any(|n| n.summary == leg::NOT_BACK_ALARM.0),
        "the alarm says not back yet, never the ISP: {:?}",
        h.d.notifications
    );
    assert!(alarm.iter().all(|n| n.summary != "No internet"));
}

/// The same restart with a redial of a few seconds: too short for an
/// outage, and before this change inside the settle, so nothing at all.
/// It is a brief interruption on the internet side now.
#[test]
fn a_short_redial_after_the_router_returns_is_a_brief_interruption() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    h.run_for(20.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    h.run_for(3.0, internet_lost);
    h.run_for(10.0, replies);
    let events = h.connection_events();
    assert!(
        events
            .iter()
            .any(|e| e.kind == "disruption" && e.leg == "wan"),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .all(|e| !(e.kind == "outage" && e.leg == "wan")),
        "{events:?}"
    );
}

/// An internet outage that begins after the internet came back is the
/// ordinary one, worded as before.
#[test]
fn an_internet_outage_after_it_came_back_is_worded_as_ever() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    h.run_for(20.0, |_| None);
    h.run_for(10.0, replies); // everything back
    h.run_for(12.0, internet_lost);
    h.run_for(5.0, replies);
    let wan: Vec<_> = h
        .connection_events()
        .into_iter()
        .filter(|e| e.kind == "outage" && e.leg == "wan")
        .collect();
    assert_eq!(wan.len(), 1, "{wan:?}");
    assert_eq!(wan[0].detail, leg::WAN.outage_detail);
}

// -- desktop notifications (2026-09-18)

/// An outage reaches the desktop once it has lasted two minutes, in the
/// arbiter's words, and its end is said with how long it lasted. A blip
/// does not, and a second outage within half an hour does not either.
#[test]
fn only_an_outage_that_lasts_reaches_the_desktop() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.run_for(30.0, |_| None); // a blip: an outage, but a short one
    h.run_for(10.0, replies);
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());

    h.run_for(3000.0, replies); // past the half hour since nothing
    h.run_for(180.0, |_| None);
    assert_eq!(h.notifier.titles(), ["Router unreachable"]);
    h.run_for(10.0, replies);
    let shown = h.notifier.shown.borrow().clone();
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert_eq!(shown[1].0, "Local network recovered");
    assert!(shown[1].1.contains("It was down for 3 min."), "{shown:?}");

    // Another long one within half an hour: the page records it, the
    // desktop is not told again.
    h.run_for(600.0, replies);
    h.run_for(180.0, |_| None);
    h.run_for(10.0, replies);
    assert_eq!(h.notifier.shown.borrow().len(), 2);
}

/// An outage the desktop was told about that ends while nobody watched
/// (the lid closed) is not said to have recovered: nobody saw it recover.
#[test]
fn an_outage_cut_off_by_sleep_is_never_said_to_recover() {
    let mut h = harness(false);
    h.run_for(10.0, replies);
    h.run_for(180.0, |_| None);
    assert_eq!(h.notifier.titles(), ["Router unreachable"]);
    h.away_for(600.0);
    h.run_for(120.0, replies);
    assert_eq!(
        h.notifier.titles(),
        ["Router unreachable"],
        "{:?}",
        h.notifier.shown.borrow()
    );
}

// -- quality alerts and the switches (2026-10-04)

/// Every instrument answers but the resolver.
fn names_fail(key: &str) -> Option<f64> {
    if key == "dns-resolver" {
        None
    } else {
        Some(8.0)
    }
}

/// Seconds this network has been watched, as Reliability counts them.
fn watched_s(h: &Harness) -> f64 {
    h.d.store.reliability(h.now()).unwrap().watched_s
}

/// The panel's request to change the switches.
fn ask_notices(h: &Harness, outages: bool, wifi: bool, quality: bool) {
    let t = h.now();
    std::fs::write(
        h.d.state_dir.join(crate::notices::REQUEST),
        format!(
            r#"{{"kind":"notices","t":{t},"outages":{outages},"wifi":{wifi},"quality":{quality}}}"#
        ),
    )
    .unwrap();
}

/// Desktop alerts: failing lookups held for five
/// minutes on a network watched for an hour reach the desktop in the
/// spec's words, once, and their end two minutes after they are over.
#[test]
fn failing_lookups_held_five_minutes_reach_the_desktop_and_so_does_their_end() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    h.run_for(3700.0, replies);
    assert!(
        watched_s(&h) >= score::RELIABILITY_MIN_WATCHED_S,
        "{}",
        watched_s(&h)
    );
    assert!(h.notifier.titles().is_empty());

    // Ten seconds to open the interval, then four minutes: not yet.
    h.run_for(250.0, names_fail);
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());
    h.run_for(70.0, names_fail);
    let words = crate::notices::Form::Websites.alert();
    assert_eq!(h.notifier.titles(), [words.title]);
    assert_eq!(h.notifier.shown.borrow()[0].1, words.body);
    h.run_for(5.0, names_fail);
    assert_eq!(live_json(&h)["notifications"][0], words.title);
    h.run_for(600.0, names_fail);
    assert_eq!(
        h.notifier.titles().len(),
        1,
        "the trouble going on is not news"
    );

    h.run_for(100.0, replies);
    assert_eq!(h.notifier.titles().len(), 1, "not over until two minutes");
    h.run_for(40.0, replies);
    assert_eq!(
        h.notifier.titles(),
        [
            words.title,
            crate::notices::Form::Websites.recovered().title
        ]
    );
}

/// A machine's first hour on a network is not yet its normal.
#[test]
fn no_quality_alert_before_an_hour_on_the_network() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    h.run_for(600.0, replies);
    h.run_for(900.0, names_fail);
    assert!(watched_s(&h) < score::RELIABILITY_MIN_WATCHED_S);
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());
}

/// The panel's Internet quality switch, through the request file: taken
/// once, saved, shown back in `live.json`, and the websites alert not
/// shown.
#[test]
fn the_quality_switch_from_the_panel_silences_the_websites_alert() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_with_lookups());
    h.run_for(5.0, replies);
    assert_eq!(
        live_json(&h)["notices"],
        serde_json::json!({ "outages": true, "wifi": true, "quality": true }),
        "all on by default"
    );
    ask_notices(&h, true, true, false);
    h.run_for(5.0, replies);
    assert!(
        !h.d.state_dir.join(crate::notices::REQUEST).exists(),
        "taken once"
    );
    assert_eq!(
        live_json(&h)["notices"],
        serde_json::json!({ "outages": true, "wifi": true, "quality": false })
    );
    assert!(
        !crate::notices::NoticeSettings::load(&h.d.store).quality,
        "saved"
    );

    h.run_for(3700.0, replies);
    h.run_for(900.0, names_fail);
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());
}

/// The Outages switch gates the outage notices, which had none.
#[test]
fn the_outages_switch_silences_outage_notices() {
    let mut h = harness(false);
    h.run_for(5.0, replies);
    ask_notices(&h, false, true, true);
    h.run_for(5.0, replies);
    h.run_for(180.0, |_| None);
    h.run_for(10.0, replies);
    assert!(h.notifier.titles().is_empty(), "{:?}", h.notifier.titles());
    assert!(
        h.events().iter().any(|e| e.kind == "outage"),
        "still recorded"
    );

    // Turned off during an outage that was announced: its end is not said.
    ask_notices(&h, true, true, true);
    h.run_for(3000.0, replies);
    h.run_for(180.0, |_| None);
    assert_eq!(h.notifier.titles(), ["Router unreachable"]);
    ask_notices(&h, false, true, true);
    h.run_for(5.0, |_| None);
    h.run_for(10.0, replies);
    assert_eq!(h.notifier.titles(), ["Router unreachable"]);
}

// -- "Run a speed check" from the panel (2026-09-18)

/// The panel's request file was written and never read: the button did
/// nothing. It starts a check now, is taken once, and `live.json` says what
/// became of it. A request left from long ago is not someone waiting, and
/// a paused agent says so instead of leaving the button waiting.
/// A MacBook Air, 2026-09-23: asleep overnight, it woke for well under a
/// minute at a time, and the overdue hourly check ran in each wake — on the
/// radio the sleeping machine kept, cut short by the next sleep, in minutes
/// nothing else was recorded for. Four such checks set Speed to 21 on a
/// 196 Mbps line. A scheduled check now waits for a machine that has been
/// awake `CONTENT_AWAKE_BEFORE_S`; one the person asks for does not.
#[test]
fn an_overdue_check_waits_for_a_machine_that_stays_awake() {
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 60.0, replies);
    assert_eq!(h.content.count(), 1, "the first check of the run");

    // Asleep two hours, awake for less than the wait: nothing runs.
    h.away_for(2.0 * 3600.0);
    h.run_for(CONTENT_AWAKE_BEFORE_S - 10.0, replies);
    assert_eq!(h.content.count(), 1, "not in a brief wake");
    // Still awake past it: the overdue check runs.
    h.run_for(20.0, replies);
    assert_eq!(h.content.count(), 2, "once the machine has stayed awake");

    // A person asking is not held back.
    h.away_for(2.0 * 3600.0);
    let t = h.now();
    std::fs::write(
        h.d.state_dir.join("panel-request.json"),
        format!(r#"{{"kind":"content-check","t":{t}}}"#),
    )
    .unwrap();
    h.run_for(5.0, replies);
    assert_eq!(h.content.count(), 3, "asked for, so run at once");
    // Its record says it was asked for, seconds after the wake.
    h.run_for(30.0, replies);
    let rec = last_test_record(&h);
    assert_eq!(rec["asked"], serde_json::Value::Bool(true), "{rec}");
    assert!(rec["awake_s"].as_u64().expect("awake_s") < 10, "{rec}");
}

/// The newest test record the agent queued for the sink, parsed.
fn last_test_record(h: &Harness) -> serde_json::Value {
    let line = h
        .queued_lines()
        .into_iter()
        .rev()
        .find(|l| l.contains("\"type\":\"test\""))
        .expect("a test record was queued");
    serde_json::from_str(&line).unwrap()
}

#[test]
fn run_a_check_from_the_panel_starts_one_and_says_what_became_of_it() {
    let mut h = harness(false);
    h.run_for(150.0, replies); // past the first check of the run
    let before = h.content.count();
    let request = h.d.state_dir.join("panel-request.json");
    let ask = |h: &Harness, t: f64| {
        std::fs::write(
            h.d.state_dir.join("panel-request.json"),
            format!(r#"{{"kind":"content-check","t":{t}}}"#),
        )
        .unwrap();
    };

    let asked = h.now();
    ask(&h, asked);
    h.run_for(0.5, replies);
    assert!(!request.exists(), "taken once");
    h.run_for(5.0, replies);
    assert_eq!(h.content.count(), before + 1, "a check ran");
    let live = h.d.compose_live(h.now());
    let outcome = live.content.outcome.clone().expect("what became of it");
    assert_eq!((outcome.asked, outcome.result.as_str()), (asked, "ok"));
    assert_eq!(live.content.asked, None);
    assert_eq!(live.content.waiting_for, None);

    // Left from an hour ago: ignored.
    ask(&h, h.now() - 3600.0);
    h.run_for(5.0, replies);
    assert_eq!(h.content.count(), before + 1);
    assert_eq!(h.d.compose_live(h.now()).content.outcome, Some(outcome));

    // Paused: said at once, nothing run.
    h.shared.pause_for(h.now(), 3600.0);
    h.run_for(1.0, replies);
    let paused_at = h.now();
    ask(&h, paused_at);
    h.run_for(1.0, replies);
    let o =
        h.d.compose_live(h.now())
            .content
            .outcome
            .expect("an answer");
    assert_eq!((o.asked, o.result.as_str()), (paused_at, "paused"));
    assert_eq!(h.content.count(), before + 1);
}

// ------------------------------------------------------------ sign-in pages

/// The same router with a different line behind it is the one thing the
/// fingerprint cannot see, so a changed public address on an unchanged
/// network books a fresh check (2026-09-21). A rotation under carrier-grade
/// NAT looks the same, which is why it books a check and never discards a
/// baseline.
#[test]
fn a_new_address_on_the_same_network_is_a_new_line_and_a_new_network_is_not() {
    use hopsense_core::wire::PublicAddr;
    let addr = |ip: &str| PublicAddr {
        ip: ip.into(),
        country: Some("IN".into()),
        colo: Some("DEL".into()),
    };
    let seen = ("home".to_string(), addr("203.0.113.10"));

    // The line behind the router changed.
    assert!(super::line_changed(
        Some(&seen),
        "home",
        &addr("198.51.100.10")
    ));
    // The same address on the same network is nothing.
    assert!(!super::line_changed(
        Some(&seen),
        "home",
        &addr("203.0.113.10")
    ));
    // A different network is the network change's business.
    assert!(!super::line_changed(
        Some(&seen),
        "cafe",
        &addr("198.51.100.10")
    ));
    // A first sighting is not a change.
    assert!(!super::line_changed(None, "home", &addr("203.0.113.10")));
}

fn captive_events(h: &Harness) -> Vec<hopsense_core::store::Event> {
    h.events()
        .into_iter()
        .filter(|e| e.kind == CAPTIVE_KIND)
        .collect()
}

fn reach(verdict: hopsense_core::reach::Verdict) -> hopsense_core::reach::Reach {
    hopsense_core::reach::Reach {
        verdict,
        proof: None,
    }
}

fn live_json(h: &Harness) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(h.d.state_dir.join("live.json")).unwrap())
        .unwrap()
}

/// The minute rows an unenrolled agent has queued, as the wire will carry
/// them.
fn minute_rows(h: &Harness) -> Vec<serde_json::Value> {
    h.d.store
        .minutes_since(0)
        .unwrap()
        .into_iter()
        .map(|r| serde_json::to_value(&r).unwrap())
        .collect()
}

/// An aircraft's Wi-Fi, not signed in (a MacBook Air, 2026-09-19 04:46 IST,
/// design/sign-in-pages.md): the gateway refused every ping, its
/// proxy answered for the internet at 10 ms, and the index said 89. Two
/// checks that cannot prove the internet answered, thirty seconds apart,
/// make it a sign-in page: said above the leg verdicts, the index withheld,
/// the interval open and dated from the confirming check, the minute row
/// marked. A check the internet answers ends it, and proves the address.
#[test]
fn a_gateway_refusing_pings_and_a_proxy_answering_the_anchor_is_a_sign_in_page() {
    use hopsense_core::reach::Verdict;
    let mut h = harness(false);
    h.content.set_reach(reach(Verdict::Silent));
    let portal = |key: &str| if key == "local" { None } else { Some(10.0) };
    h.run_for(20.0, portal);
    assert_eq!(
        h.content.reach_checks(),
        1,
        "one check at the first tick, the next thirty seconds on"
    );
    assert_eq!(h.d.state(), "ok", "one failed fetch is a failed fetch");
    assert!(captive_events(&h).is_empty());
    h.run_for(15.0, portal);
    assert_eq!(h.content.reach_checks(), 2);
    assert_eq!(h.d.state(), "captive");
    let events = captive_events(&h);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].ended_ts, None);
    assert_eq!(events[0].leg, "", "about no leg");
    assert_eq!(events[0].severity, "warn");
    assert_eq!(events[0].detail, "A sign-in page answered for the internet");
    let snap = h.shared.snapshot();
    assert_eq!(snap.state, "captive");
    assert_eq!(snap.index, None, "the figures are the sign-in page's");
    let since = snap.captive_since.expect("dated from the confirming check");
    assert_eq!(events[0].ts, since as i64);
    assert_eq!(
        crate::tray::verdict::case_of(&snap),
        crate::tray::verdict::Case::Captive
    );
    let line = crate::tray::verdict::verdict_line(&snap);
    assert!(line.starts_with("Sign-in required since "), "{line}");
    assert_eq!(crate::tray::state_text(&snap), "Sign-in required");
    let live = live_json(&h);
    assert_eq!(live["state"], "captive");
    assert_eq!(live["reach"]["verdict"], "silent");
    assert_eq!(live["reach"]["captive"], true);
    assert_eq!(live["tray"]["captive_since"], since);
    assert!(live["tray"]["index"].is_null(), "{}", live["tray"]);

    // The minute that closes while it stands says so on the wire.
    h.run_for(75.0, portal);
    let rows = minute_rows(&h);
    assert!(!rows.is_empty());
    assert_eq!(rows.last().unwrap()["captive"], true, "{:?}", rows.last());

    // Signed in: the next check is the internet's own answer.
    h.content.set_reach(hopsense_core::reach::Reach {
        verdict: Verdict::Open,
        proof: Some(hopsense_core::wire::PublicAddr {
            ip: "203.0.113.9".into(),
            country: Some("IN".into()),
            colo: Some("BOM".into()),
        }),
    });
    h.run_for(15.0, portal);
    assert_eq!(h.d.state(), "ok");
    let events = captive_events(&h);
    assert_eq!(events.len(), 1);
    assert!(events[0].ended_ts.is_some(), "closed at the answer");
    let snap = h.shared.snapshot();
    assert_eq!(snap.captive_since, None);
    assert!(snap.index.is_some(), "scored again");
    assert_eq!(
        h.d.public.as_ref().map(|(_, a)| a.ip.as_str()),
        Some("203.0.113.9"),
        "the address the check proved"
    );
    let live = live_json(&h);
    assert_eq!(live["reach"]["verdict"], "open");
    assert_eq!(live["reach"]["captive"], false);
    h.run_for(60.0, portal);
    let rows = minute_rows(&h);
    assert!(
        rows.last().unwrap().get("captive").is_none(),
        "absent once signed in: {:?}",
        rows.last()
    );
    let wire: Vec<String> = h
        .queued_lines()
        .into_iter()
        .filter(|l| l.contains("\"kind\":\"captive\""))
        .collect();
    assert!(!wire.is_empty(), "queued for the sink");
    let rec: serde_json::Value = serde_json::from_str(wire.last().unwrap()).unwrap();
    assert!(rec.get("leg").is_none(), "{rec}");
    assert_eq!(rec["detail"], "A sign-in page answered for the internet");
}

/// Nothing answering is an outage, which the arbiters call; it is never a
/// sign-in page, and no check even runs while it lasts. When the internet
/// comes back — or something answering for it does — the question is
/// asked at once rather than at the hour.
#[test]
fn nothing_answering_is_an_outage_never_a_sign_in_page_and_a_return_asks_again() {
    use hopsense_core::reach::Verdict;
    let mut h = harness(false);
    h.run_for(60.0, replies);
    assert_eq!(
        h.content.reach_checks(),
        1,
        "the internet answered: the next check is an hour away"
    );
    h.content.set_reach(reach(Verdict::Silent));
    h.run_for(
        40.0,
        |key: &str| if key == "local" { Some(2.0) } else { None },
    );
    assert_eq!(h.d.state(), "wan-down");
    assert_eq!(
        h.content.reach_checks(),
        1,
        "no check while nothing answers"
    );
    assert!(captive_events(&h).is_empty());
    assert_eq!(h.shared.snapshot().captive_since, None);
    // Back, through a proxy that answers for it.
    h.run_for(10.0, replies);
    assert_eq!(h.content.reach_checks(), 2, "asked as soon as it came back");
    h.run_for(31.0, replies);
    assert_eq!(h.d.state(), "captive");
}

/// A new network is a new question: the claim ends with the network it was
/// about, and the new one earns its own two checks.
#[test]
fn a_new_network_ends_the_sign_in_claim_and_asks_afresh() {
    use hopsense_core::reach::Verdict;
    let mut h = harness(false);
    h.content.set_reach(reach(Verdict::Silent));
    let portal = |key: &str| if key == "local" { None } else { Some(10.0) };
    h.run_for(35.0, portal);
    assert_eq!(h.d.state(), "captive");
    h.net
        .macs
        .borrow_mut()
        .insert("192.168.1.1".into(), "aa:bb:cc:dd:ee:99".into());
    // Only the MAC moved, with no address to compare: the hold, then a move.
    h.run_for(11.0, portal);
    assert_eq!(h.d.state(), "ok", "the claim was about the old network");
    let events = captive_events(&h);
    assert_eq!(events.len(), 1);
    assert!(events[0].ended_ts.is_some());
    // The new network is a sign-in page too: two more checks, a new interval.
    h.run_for(35.0, portal);
    assert_eq!(h.d.state(), "captive");
    assert_eq!(captive_events(&h).len(), 2);
}

/// A machine that goes away closes the interval where watching ended and
/// asks again when it is back: a sign-in page confirmed before a seam is a
/// claim about a network nobody watched across it.
#[test]
fn an_absence_ends_the_sign_in_interval_where_watching_did() {
    use hopsense_core::reach::Verdict;
    let mut h = harness(false);
    h.content.set_reach(reach(Verdict::Silent));
    let portal = |key: &str| if key == "local" { None } else { Some(10.0) };
    h.run_for(35.0, portal);
    assert_eq!(captive_events(&h).len(), 1);
    let last_watched = h.now();
    h.away_for(600.0);
    let events = captive_events(&h);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].ended_ts, Some(last_watched as i64));
    assert_eq!(h.d.state(), "ok", "not carried across the hole");
}

/// A content check as the store keeps it, for seeding a line's history
/// without waiting an hour of simulated time per check.
fn recorded_check(ts: i64, network: &str, down: f64, up: f64) -> hopsense_core::wire::TestRecord {
    hopsense_core::wire::TestRecord {
        kind_tag: "test".into(),
        kind: "content".into(),
        ts,
        engine: "cloudflare".into(),
        down_mbps: Some(down),
        up_mbps: Some(up),
        ping_idle: None,
        ping_loaded: None,
        jitter: None,
        bytes: Some(14_000_000),
        ok: true,
        network: hopsense_core::wire::Network::new(
            network,
            hopsense_core::wire::NetworkKind::Private,
        ),
        dns_ms: None,
        connect_ms: None,
        tls_ms: None,
        wait_ms: None,
        ttfb_ms: None,
        vpn: None,
        quiet_s: None,
        awake_s: None,
        asked: false,
        failure: None,
        band_mhz: None,
    }
}

/// A Windows laptop, 2026-09-24: sized from its newest reading, a slow check
/// made the next one smaller, which read low again (four 3.3 MB streams
/// read 72 Mbps where four 25 MB streams read 106 on the same line). The
/// next check is sized from this network's own best, not its newest.
#[test]
fn the_next_check_is_sized_from_the_networks_best_not_its_newest() {
    let mut h = harness(false);
    h.run_for(95.0, replies);
    let net = h.d.network().unwrap().fingerprint;
    let start = h.now() as i64 - 30 * 3600;
    for i in 0..20 {
        h.d.store
            .put_test(&recorded_check(
                start + i * 3600,
                &net,
                90.0 + i as f64 * 4.5,
                48.0,
            ))
            .unwrap();
    }
    // The newest reading is the slow one.
    h.d.store
        .put_test(&recorded_check(h.now() as i64 + 5, &net, 20.0, 47.0))
        .unwrap();
    h.run_for(10.0, replies);
    h.d.content.last_test = h.now() - 3601.0;
    h.run_for(5.0, replies);
    let started = h.content.started.borrow();
    let sizes = started.last().expect("a check started");
    let down = sizes.down_hint_mbps.expect("sized from history");
    assert!(
        down > 150.0,
        "sized from the line's best, not its newest 20: {down}"
    );
}

/// A MacBook Air, 2026-09-22. A MacBook fell back to a 2.4 GHz link
/// overnight and its checks collapsed from ~190 Mbps to under 20. The
/// agent published 59 while the sink stored 32 for the same minute and
/// the same three checks, because the agent passed no baseline into
/// `score::speed` and so never charged the degradation penalty that the
/// sink charges. The behaviour spec had asked for the baseline all along
/// (`content_check.BASELINE_*`); only the agent had never read one.
#[test]
fn a_degraded_line_is_charged_against_its_own_normal() {
    let mut h = harness(false);
    h.run_for(95.0, replies);
    let net = h.d.network().unwrap().fingerprint;
    let start = h.now() as i64 - 20 * 3600;

    // This line being itself, often enough to have a normal.
    for i in 0..6 {
        h.d.store
            .put_test(&recorded_check(start + i * 3600, &net, 190.0, 80.0))
            .unwrap();
    }
    // Then the night on 2.4 GHz: the last three checks are the slow ones.
    for (i, down) in [6.6, 18.9, 19.0].iter().enumerate() {
        h.d.store
            .put_test(&recorded_check(
                h.now() as i64 + 10 + i as i64,
                &net,
                *down,
                23.8,
            ))
            .unwrap();
    }

    let speed = h.d.speed_now(h.now() + 60.0);
    assert_eq!(speed.down_mbps, Some(18.9), "the median of the last three");
    let baseline = speed.baseline_down.expect("this line has a normal by now");
    assert_eq!(baseline, 190.0);

    let plain = hopsense_core::score::speed_absolute(speed.down_mbps, speed.up_mbps).unwrap();
    let charged = speed.score.expect("an eligible figure scores");
    assert!(
        charged < plain,
        "a line at a tenth of its normal is charged for it: {charged} against {plain}"
    );
    // And charged exactly as the sink charges it, from the same inputs.
    assert_eq!(
        charged,
        hopsense_core::score::speed(speed.down_mbps, speed.up_mbps, 0.0, 0.0, Some(baseline),)
            .unwrap()
    );
}

/// A line with too little history has no normal, so nothing is charged
/// against a guess. A fresh install is never penalised for a slow first
/// hour it had nothing to compare against.
#[test]
fn a_line_with_no_history_is_charged_no_penalty() {
    let mut h = harness(false);
    h.run_for(95.0, replies);
    let net = h.d.network().unwrap().fingerprint;
    for i in 0..3 {
        h.d.store
            .put_test(&recorded_check(h.now() as i64 + 10 + i, &net, 20.0, 20.0))
            .unwrap();
    }
    let speed = h.d.speed_now(h.now() + 60.0);
    assert_eq!(speed.baseline_down, None, "four checks are not a normal");
    assert_eq!(
        speed.score,
        hopsense_core::score::speed_absolute(speed.down_mbps, speed.up_mbps),
        "the absolute curve, with no penalty"
    );
}

/// With an ISP-edge instrument the tray's far leg is the one past the edge.
/// It used to be router→internet, which already holds the ISP's share, so
/// the ISP was counted twice in the arithmetic that decides whom to blame
/// and could never be named (2026-09-23). Dormant until a tenant configures
/// an edge target, which is an ISP's three-leg plan.
#[test]
fn with_an_edge_the_trays_far_leg_is_past_the_edge_not_past_the_router() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    let mut resp = FakeSink::accepted(1);
    resp.probe_config = Some(config_v(2, "198.51.100.9", true));
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(40.0, |key: &str| match key {
        "local" => Some(2.0),
        "icmp-edge" => Some(30.0),
        _ => Some(32.0),
    });
    let legs = h.d.shared.snapshot().legs;
    let isp = legs
        .isp_ms
        .expect("an edge leg once the edge instrument runs");
    let far = legs.internet_ms.expect("a far leg");
    assert!((isp - 28.0).abs() < 0.5, "router → edge: {isp}");
    assert!(
        (far - 2.0).abs() < 0.5,
        "edge → internet, not router → internet: {far}"
    );
}

/// The latency around the last check describes the network it ran on. It
/// used to follow the machine to the next network indefinitely, so the
/// panel could say latency "rose under the last check" about a line that
/// check never touched (2026-09-23).
#[test]
fn the_last_checks_latency_is_only_published_on_its_own_network() {
    let mut h = harness(false);
    h.run_for(CONTENT_AFTER_NETWORK_CHANGE_S + 5.0, replies);
    assert_eq!(h.tests_recorded(), 1, "a check on the first network");
    let live = h.d.compose_live(h.now());
    assert!(live.content.last_ping_idle_ms.is_some(), "published here");

    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.run_for(2.0, replies);
    let live = h.d.compose_live(h.now());
    assert_eq!(
        live.content.last_ping_idle_ms, None,
        "another network: the pair is not this line's"
    );
    assert_eq!(live.content.last_ping_loaded_ms, None);
}

/// A minute flushed while a confirmed outage is still open says which leg
/// is down, so the sink can withhold it before the outage's event arrives.
/// The event itself still reaches the wire only once it has an end: the
/// sink has no reaper (`the_agent_never_queues_a_connection_event_the_sink_cannot_close`).
#[test]
fn a_minute_flushed_during_an_outage_carries_its_leg() {
    let mut h = harness(false);
    h.run_for(105.0, replies);
    assert_eq!(h.d.store.last_minute().unwrap().unwrap().outage, None);

    // The router answers and nothing past it does.
    h.run_for(70.0, |key| if key == "local" { Some(2.0) } else { None });
    assert_eq!(h.d.state(), "wan-down");
    let row = h.d.store.last_minute().unwrap().unwrap();
    assert_eq!(row.outage.as_deref(), Some("wan"), "{row:?}");

    h.run_for(70.0, replies);
    assert_eq!(
        h.d.store.last_minute().unwrap().unwrap().outage,
        None,
        "recovered"
    );
}

/// Paused, the agent publishes no index. It used to build one from
/// Reliability and Speed alone: the tray hid it, the panel drew it under a
/// headline saying "Paused", and the sink had no minutes to score at all
/// (2026-09-23).
#[test]
fn a_paused_agent_publishes_no_index() {
    let mut h = harness_with(true, T0, |s| s.queue_push(TS, "x").unwrap());
    h.d.start();
    h.run_for(60.5, replies);
    assert!(h.shared.snapshot().index.is_some(), "measuring: an index");
    h.shared.pause_for(h.now(), PAUSE_S);
    h.run_for(40.0, replies);
    assert!(h.d.paused);
    assert_eq!(
        h.shared.snapshot().index,
        None,
        "paused: nothing is measured"
    );
    h.shared.resume();
    h.run_for(40.0, replies);
    assert!(h.shared.snapshot().index.is_some(), "measuring again");
}

/// "Congested" is what the line is doing now, from enough of it to mean
/// something. One loaded sample in five minutes used to turn the tray amber,
/// and load that had ended four minutes earlier still did (2026-09-23).
#[test]
fn congestion_needs_real_load_and_clears_within_a_minute_of_it_ending() {
    let mut h = harness(false);
    h.run_for(300.0, replies);
    // The busy floor scales with the line's own speed (a tenth of it once a
    // check has run), so the fake load here is ~35 Mbps against a 200 Mbps
    // line: busy by that rule, not merely above the radio's floor.
    let state = |h: &mut Harness| h.d.compose_live(h.now()).pressure.state;

    // One busy tick answered slowly: a sample, not congestion.
    h.net.add_bytes(2_000_000, 200_000);
    h.run_for(0.5, |_| Some(60.0));
    assert_ne!(
        state(&mut h).as_deref(),
        Some("congested"),
        "one loaded sample"
    );

    // Sustained load answered slowly: congestion.
    for _ in 0..30 {
        h.net.add_bytes(2_000_000, 200_000);
        h.run_for(0.5, |_| Some(60.0));
    }
    assert_eq!(
        state(&mut h).as_deref(),
        Some("congested"),
        "fifteen seconds of it"
    );

    // The load ends; within a minute and a bit the tray stops saying so.
    h.run_for(70.0, replies);
    assert_ne!(
        state(&mut h).as_deref(),
        Some("congested"),
        "load ended 70 s ago"
    );
}

/// A minute written while the gateway's MAC was unreadable is still on the
/// network the machine was on (design/reliability-per-network.md).
/// Reliability counts only this network's minutes, so a row hashed as some
/// other network during a roam or a dropout would have taken its outage out
/// of the reckoning: the network that failed would read cleaner than it was.
#[test]
fn a_minute_with_the_gateway_mac_unreadable_stays_on_its_network() {
    let mut h = harness(false);
    h.run_for(120.0, replies);
    let before = h.d.store.last_minute().unwrap().unwrap();
    let home = before.network.expect("a network").fingerprint;

    h.net.forget_gateway_macs();
    h.run_for(120.0, replies);
    let during = h.d.store.last_minute().unwrap().unwrap();
    assert!(
        during.ts > before.ts,
        "a minute was written while the MAC was unknown"
    );
    assert_eq!(
        during.network.expect("still a network").fingerprint,
        home,
        "an unreadable MAC on the same route hashed as another network"
    );

    // Reliability on it is home's, with home's minutes on both sides.
    let rel = h.d.store.reliability(h.now()).unwrap();
    assert!(
        rel.watched_s >= 180.0,
        "the minutes either side of the flicker are one network's: watched {}",
        rel.watched_s
    );
}

#[test]
fn total_since_sort_handles_non_finite_timestamps_without_panicking() {
    let mut samples = vec![
        Sample::new(12.0, Some(5.0), false),
        Sample::new(f64::NAN, Some(6.0), false),
        Sample::new(10.0, Some(4.0), false),
        Sample::new(f64::NEG_INFINITY, Some(3.0), false),
    ];
    sort_samples_by_time(&mut samples);
    assert_eq!(samples[0].t, f64::NEG_INFINITY);
    assert_eq!(samples[1].t, 10.0);
    assert_eq!(samples[2].t, 12.0);
    assert!(samples[3].t.is_nan());

    // End-to-end through `total_since` (Series::since also filters out NaN).
    let h = harness(false);
    let now = h.now();
    h.d.internet[0]
        .series
        .lock()
        .unwrap()
        .add(now - 2.0, Some(8.0), false);
    h.d.internet[0]
        .series
        .lock()
        .unwrap()
        .add(f64::NAN, Some(9.0), false);
    h.d.internet[1]
        .series
        .lock()
        .unwrap()
        .add(now - 5.0, Some(7.0), false);
    let pooled = h.d.total_since(60.0, now);
    assert_eq!(pooled.len(), 2);
    assert_eq!(pooled[0].t, now - 5.0);
    assert_eq!(pooled[1].t, now - 2.0);
}

/// DIAGR-3 (2026-12-05): flushing on each wall-clock minute boundary rather
/// than `now - last >= 60.0` never drifts across a second boundary and never
/// skips a minute label over 24 hours of jittered ticks.
#[test]
fn minute_flushes_never_skip_a_label_over_24_hours_of_jittered_ticks() {
    let start = 1_000_020.0; // exact minute boundary (16667 * 60)
    let mut h = harness_with(false, start, |_| {});
    h.d.start();
    // Deterministic jitter below RESUME_AFTER_S (5 s) and UNWATCHED_AFTER_S (6 s),
    // so no absence/seam triggers over the 24-hour run.
    let steps = [4.13, 4.87, 3.89, 4.71, 4.91, 3.63, 4.57];
    let end = start + 86_400.0 + 10.0;
    let mut i = 0usize;
    while h.now() < end {
        let dt = steps[i % steps.len()];
        i += 1;
        h.clock.advance(dt);
        let t = h.now();
        h.d.local.lock().unwrap().add(t, Some(2.0), false);
        h.d.tick(t);
    }
    let rows = h.d.store.minutes_since(0).unwrap();
    let tss: Vec<i64> = rows.iter().map(|r| r.ts).collect();
    let gaps: Vec<(i64, i64)> = tss
        .windows(2)
        .filter(|w| w[1] - w[0] != 60)
        .map(|w| (w[0], w[1]))
        .collect();
    assert!(
        gaps.is_empty(),
        "skipped or duplicated minute labels ({} rows, {} gaps, first={:?})",
        tss.len(),
        gaps.len(),
        gaps.first()
    );
    assert_eq!(tss.first().copied(), Some(1_000_020));
    assert_eq!(tss.len(), 1440, "expected 1440 labels over 24 h");
}

/// DIAGR-3 (2026-12-05): a row stamped `T` holds samples from `[T, T+60)`
/// only, and after start, absence, seam, or pause mid-minute the first row
/// flushed is the first whole wall-clock minute.
#[test]
fn a_minute_row_stamped_t_holds_only_samples_from_half_open_t_to_t_plus_60() {
    // T0 = 1_000_040 is 20 s inside minute 1_000_020; first whole minute is 1_000_080.
    let mut h = harness_with(false, T0, |_| {});
    h.d.start();
    let add_sample = |h: &mut Harness, t: f64, rtt: f64| {
        h.d.local.lock().unwrap().add(t, Some(rtt), false);
        h.d.internet[0]
            .series
            .lock()
            .unwrap()
            .add(t, Some(rtt + 5.0), false);
    };
    // Run to 1_000_205 in jittered steps, tagging each sample with its minute bucket.
    let rtt_for = |t: f64| -> f64 {
        let b = (t.floor() as i64).div_euclid(60) * 60;
        match b {
            1_000_020 => 11.0,
            1_000_080 => 22.0,
            1_000_140 => 33.0,
            _ => 44.0,
        }
    };
    while h.now() < 1_000_205.0 {
        h.clock.advance(2.3);
        let t = h.now();
        // On the flush tick just past a boundary (e.g. 1_000_140.x), the sample
        // added at `t` belongs to the NEW minute, never the one closing now.
        add_sample(&mut h, t, rtt_for(t));
        h.d.tick(t);
    }
    let rows = h.d.store.minutes_since(0).unwrap();
    let tss: Vec<i64> = rows.iter().map(|r| r.ts).collect();
    assert_eq!(tss, vec![1_000_080, 1_000_140], "rows: {tss:?}");
    assert_eq!(
        (rows[0].local.p50, rows[0].local.max),
        (Some(22.0), Some(22.0)),
        "minute 1_000_080 leaked outside [1_000_080, 1_000_140): {:?}",
        rows[0].local
    );
    assert_eq!(
        (rows[1].local.p50, rows[1].local.max),
        (Some(33.0), Some(33.0)),
        "minute 1_000_140 leaked outside [1_000_140, 1_000_200): {:?}",
        rows[1].local
    );

    // Pause and resume mid-minute (inside 1_000_200): first row after resume
    // must be 1_000_260 (first whole minute), not partial 1_000_200.
    h.d.set_paused(true);
    h.clock.advance(10.0);
    h.d.tick(h.now());
    h.d.set_paused(false);
    while h.now() < 1_000_325.0 {
        h.clock.advance(2.0);
        let t = h.now();
        add_sample(&mut h, t, 55.0);
        h.d.tick(t);
    }
    let after_pause: Vec<i64> =
        h.d.store
            .minutes_since(1_000_200)
            .unwrap()
            .iter()
            .map(|r| r.ts)
            .collect();
    assert_eq!(
        after_pause,
        vec![1_000_260],
        "partial minute flushed after pause: {after_pause:?}"
    );

    // Gap seam mid-minute (inside 1_000_320, jumping 10 s inside 1_000_320):
    // first row after seam must be 1_000_380, not partial 1_000_320.
    h.clock.advance(10.0); // > UNWATCHED_AFTER_S (6 s) -> Seam::Gap at ~1_000_335
    h.d.tick(h.now());
    while h.now() < 1_000_445.0 {
        h.clock.advance(2.0);
        let t = h.now();
        add_sample(&mut h, t, 66.0);
        h.d.tick(t);
    }
    let after_gap: Vec<i64> =
        h.d.store
            .minutes_since(1_000_320)
            .unwrap()
            .iter()
            .map(|r| r.ts)
            .collect();
    assert_eq!(
        after_gap,
        vec![1_000_380],
        "partial minute flushed after gap seam: {after_gap:?}"
    );
}

/// DIAGS-3 (2026-12-05): with probes that record losses at `pending_grace_s`
/// (ICMP: 2.25 s) and `CONNECT_TIMEOUT_S` (TCP: 2.0 s) like the real probes,
/// dropping everything for 3 s or 5 s must record only a `local` event, never
/// a `wan` disruption or outage beside it.
#[test]
fn wifi_drop_with_delayed_loss_recording_never_opens_a_wan_event() {
    use hopsense_core::probe::pending_grace_s;
    use hopsense_core::probe::tcp::CONNECT_TIMEOUT_S;

    let run_delayed =
        |drop_s: f64, wan_stays_down_s: f64| -> Vec<(String, String, i64, Option<i64>)> {
            let mut h = harness(false);
            let t_start = h.now();
            let mut pending: Vec<(f64, &str, f64)> = Vec::new(); // (due_at, key, send_t)
            let mut next_local = t_start;
            let mut next_icmp = t_start + 0.25;
            let mut next_tcp = t_start + 0.4;
            let drop_from = t_start + 10.0;
            let local_until = drop_from + drop_s;
            let wan_until = local_until + wan_stays_down_s;
            let end = wan_until + 10.0;
            let icmp_grace = pending_grace_s(0.5);

            let record = |h: &Harness, key: &str, send_t: f64, rtt: Option<f64>| {
                if key == "local" {
                    h.d.local.lock().unwrap().add(send_t, rtt, false);
                } else if let Some(inst) = h.d.internet.iter().find(|i| i.cfg.key == key) {
                    inst.series.lock().unwrap().add(send_t, rtt, false);
                }
            };

            while h.now() < end {
                h.clock.advance(0.1);
                let now = h.now();
                let mut still = Vec::new();
                for item in pending.drain(..) {
                    if item.0 <= now {
                        record(&h, item.1, item.2, None);
                    } else {
                        still.push(item);
                    }
                }
                pending = still;

                let local_dropped = now >= drop_from && now < local_until;
                let wan_dropped = now >= drop_from && now < wan_until;
                while next_local <= now {
                    if local_dropped {
                        pending.push((next_local + icmp_grace, "local", next_local));
                    } else {
                        record(&h, "local", next_local, Some(2.0));
                    }
                    next_local += 0.5;
                }
                while next_icmp <= now {
                    if wan_dropped {
                        pending.push((next_icmp + icmp_grace, "icmp-anchor", next_icmp));
                    } else {
                        record(&h, "icmp-anchor", next_icmp, Some(12.0));
                    }
                    next_icmp += 0.5;
                }
                while next_tcp <= now {
                    if wan_dropped {
                        pending.push((next_tcp + CONNECT_TIMEOUT_S, "tcp-anchor", next_tcp));
                        next_tcp += CONNECT_TIMEOUT_S;
                    } else {
                        record(&h, "tcp-anchor", next_tcp, Some(15.0));
                        next_tcp += 1.0;
                    }
                }
                if (((now - t_start) * 10.0).round() as i64) % 5 == 1 {
                    h.d.tick(now);
                }
            }
            h.connection_events()
                .into_iter()
                .map(|e| (e.kind, e.leg, e.ts, e.ended_ts))
                .collect()
        };

    // Pure Wi-Fi drops of 3 s, 3.5 s, and 5 s must never open a `wan` event.
    for drop_s in [3.0_f64, 3.5_f64, 5.0_f64] {
        let evs = run_delayed(drop_s, 0.0);
        assert!(
            evs.iter().all(|(_, leg, _, _)| leg != "wan"),
            "drop_s={drop_s}: false wan event beside local drop: {evs:?}"
        );
        if drop_s >= 3.5 {
            assert_eq!(
                evs.len(),
                1,
                "drop_s={drop_s}: expected one local event, got {evs:?}"
            );
            assert_eq!(evs[0].1, "local");
        }
    }

    // Router comes back after 5 s, internet genuinely stays down another 8 s:
    // the `wan` outage still opens, dated from the router's return (1_000_055),
    // not back into the local outage (1_000_050).
    let both = run_delayed(5.0, 8.0);
    let wan = both
        .iter()
        .find(|(k, l, _, _)| k == "outage" && l == "wan")
        .expect("real post-router wan outage must still open");
    assert!(
        wan.2 >= 1_000_055,
        "wan outage must be dated from router return, got {both:?}"
    );
    assert!(
        both.iter()
            .any(|(k, l, _, _)| k == "outage" && l == "local"),
        "local outage recorded too: {both:?}"
    );

    // An already-open `wan` outage across a short 3 s local blip must still
    // close cleanly when the internet recovers (never stranded open).
    let mut h = harness(false);
    h.run_for(5.0, replies);
    h.run_for(6.0, |k| if k == "local" { Some(2.0) } else { None });
    assert_eq!(h.d.state(), "wan-down");
    h.run_for(3.0, |_| None); // brief router blip while wan is already down
    h.run_for(3.0, replies);
    assert_eq!(h.d.state(), "ok", "open wan outage must not be stranded");
    assert!(
        h.connection_events().iter().all(|e| e.ended_ts.is_some()),
        "every outage closed: {:?}",
        h.connection_events()
    );
}

/// R1 (2026-12-06): short drops whose lost samples land after recovery at
/// `pending_grace_s` must still record one disruption once the grace period
/// expires, for both legs, without duplicating immediate events or firing
/// across a seam.
#[test]
fn delayed_loss_disruptions_are_recorded_after_grace_and_cancelled_on_seam() {
    use hopsense_core::probe::pending_grace_s;
    use hopsense_core::probe::tcp::CONNECT_TIMEOUT_S;

    #[derive(Clone, Copy)]
    enum SeamKind {
        Pause,
        Rebuild,
    }

    let run = |drop_local: bool,
               drop_wan: bool,
               include_tcp: bool,
               icmp_offset_s: f64,
               drop_s: f64,
               seam: Option<(f64, SeamKind)>|
     -> Vec<(String, String, i64, Option<i64>)> {
        let mut h = harness(false);
        let t_start = h.now();
        let mut pending: Vec<(f64, &str, f64)> = Vec::new();
        let mut next_local = t_start;
        let mut next_icmp = t_start + icmp_offset_s;
        let mut next_tcp = t_start + 0.4;
        let drop_from = t_start + 10.0;
        let drop_until = drop_from + drop_s;
        let end = drop_until + 12.0;
        let icmp_grace = pending_grace_s(0.5);
        let mut did_seam = false;

        let record = |h: &Harness, key: &str, send_t: f64, rtt: Option<f64>| {
            if key == "local" {
                h.d.local.lock().unwrap().add(send_t, rtt, false);
            } else if let Some(inst) = h.d.internet.iter().find(|i| i.cfg.key == key) {
                inst.series.lock().unwrap().add(send_t, rtt, false);
            }
        };

        let mut step = 0i64;
        while h.now() < end {
            step += 1;
            let target = t_start + step as f64 * 0.1;
            h.clock.advance(target - h.now());
            let now = h.now();
            if let Some((after, kind)) = seam {
                if !did_seam && now >= drop_until + after {
                    did_seam = true;
                    match kind {
                        SeamKind::Pause => {
                            h.d.set_paused(true);
                            h.d.tick(now);
                            h.d.set_paused(false);
                        }
                        SeamKind::Rebuild => {
                            h.d.rebuild_probes();
                        }
                    }
                }
            }
            let mut still = Vec::new();
            for item in pending.drain(..) {
                if item.0 <= now {
                    record(&h, item.1, item.2, None);
                } else {
                    still.push(item);
                }
            }
            pending = still;

            let in_drop = now + 1e-9 >= drop_from && now + 1e-9 < drop_until;
            while next_local <= now + 1e-9 {
                if drop_local && in_drop {
                    pending.push((next_local + icmp_grace, "local", next_local));
                } else {
                    record(&h, "local", next_local, Some(2.0));
                }
                next_local += 0.5;
            }
            while next_icmp <= now + 1e-9 {
                if drop_wan && in_drop {
                    pending.push((next_icmp + icmp_grace, "icmp-anchor", next_icmp));
                } else {
                    record(&h, "icmp-anchor", next_icmp, Some(12.0));
                }
                next_icmp += 0.5;
            }
            if include_tcp {
                while next_tcp <= now + 1e-9 {
                    if drop_wan && in_drop {
                        pending.push((next_tcp + CONNECT_TIMEOUT_S, "tcp-anchor", next_tcp));
                        next_tcp += CONNECT_TIMEOUT_S;
                    } else {
                        record(&h, "tcp-anchor", next_tcp, Some(15.0));
                        next_tcp += 1.0;
                    }
                }
            }
            if step % 5 == 1 {
                h.d.tick(now);
            }
        }
        h.connection_events()
            .into_iter()
            .map(|e| (e.kind, e.leg, e.ts, e.ended_ts))
            .collect()
    };

    // 1. Router/Wi-Fi drops: 1.0 s is below DISRUPTION_AFTER_S (1.5 s) -> none;
    //    2.0 s (zero losses expired at recovery), 3.0 s (1 loss expired at
    //    recovery), 3.5 s (immediate path, no duplicate) -> one local disruption;
    //    5.0 s -> one local outage. Never a wan event.
    assert_eq!(
        run(true, true, true, 0.25, 1.0, None),
        vec![],
        "1.0 s drop < 1.5 s"
    );
    for (drop_s, want_kind, want_end) in [
        (2.0, "disruption", 1_000_052),
        (3.0, "disruption", 1_000_053),
        (3.5, "disruption", 1_000_053),
        (5.0, "outage", 1_000_055),
    ] {
        let evs = run(true, true, true, 0.25, drop_s, None);
        assert_eq!(
            evs,
            vec![(
                want_kind.to_string(),
                "local".to_string(),
                1_000_050,
                Some(want_end),
            )],
            "wifi drop_s={drop_s}: got {evs:?}"
        );
    }

    // 2. Quiet gateway: router drops pings for 3.0 s while internet answers -> none.
    assert_eq!(
        run(true, false, true, 0.25, 3.0, None),
        vec![],
        "router silence while internet answers must not record a disruption"
    );

    // 3. Internet-only drops with router answering: pooled ICMP+TCP (2.0 s via
    //    delayed re-check, 3.0 s via immediate path with no duplicate) and
    //    single ICMP anchor (3.0 s via run_since Some -> None delayed re-check).
    for (include_tcp, offset, drop_s, want_end) in [
        (true, 0.25, 2.0, 1_000_052),
        (true, 0.25, 3.0, 1_000_053),
        (false, 0.0, 3.0, 1_000_053),
    ] {
        let evs = run(false, true, include_tcp, offset, drop_s, None);
        assert_eq!(
            evs,
            vec![(
                "disruption".to_string(),
                "wan".to_string(),
                1_000_050,
                Some(want_end),
            )],
            "internet-only include_tcp={include_tcp} drop_s={drop_s}: got {evs:?}"
        );
    }

    // 4. Seams inside the re-check window (1.0 s after recovery, before
    //    pending_grace_s + TICK_S = 2.75 s) cancel pending disruptions on both
    //    legs (pause and leg rebuild).
    assert_eq!(
        run(true, true, true, 0.25, 3.0, Some((1.0, SeamKind::Pause))),
        vec![],
        "pause seam inside grace window must cancel local pending disruption"
    );
    assert_eq!(
        run(true, true, true, 0.25, 3.0, Some((1.0, SeamKind::Rebuild))),
        vec![],
        "rebuild seam inside grace window must cancel local pending disruption"
    );
    assert_eq!(
        run(false, true, true, 0.25, 2.0, Some((1.0, SeamKind::Pause))),
        vec![],
        "pause seam inside grace window must cancel pooled wan pending disruption"
    );
    assert_eq!(
        run(false, true, false, 0.0, 3.0, Some((1.0, SeamKind::Pause))),
        vec![],
        "pause seam inside grace window must cancel icmp-only wan pending disruption"
    );

    // 5. Faster internet losses racing ahead of the router ICMP grace period
    //    must not record a spurious immediate wan disruption during a Wi-Fi drop.
    {
        let mut h = harness(false);
        let t0 = h.now();
        h.d.local.lock().unwrap().add(t0, Some(2.0), false);
        h.d.internet
            .iter()
            .find(|i| i.cfg.key == "tcp-anchor")
            .unwrap()
            .series
            .lock()
            .unwrap()
            .add(t0, Some(15.0), false);
        h.d.tick(t0);

        // Two internet timeouts land at t0 + 2.1 while local's losses for
        // [t0 + 0.5, t0 + 1.5] are still in flight (grace 2.25 s).
        h.clock.advance(2.1);
        let tcp =
            h.d.internet
                .iter()
                .find(|i| i.cfg.key == "tcp-anchor")
                .unwrap()
                .series
                .clone();
        tcp.lock().unwrap().add(t0 + 0.1, None, false);
        tcp.lock().unwrap().add(t0 + 0.2, None, false);
        h.d.tick(h.now());

        // Recovery replies arrive before any local loss expires, with local
        // replying at t0 + 2.1 (inside [t0 + 0.1, t0 + 2.2)) so only the
        // unconfirmed 2.1 s gap flags the missing local samples.
        h.clock.advance(0.15);
        h.d.local.lock().unwrap().add(t0 + 2.1, Some(2.0), false);
        tcp.lock().unwrap().add(t0 + 2.2, Some(15.0), false);
        h.d.tick(h.now());
        assert!(
            h.connection_events().iter().all(|e| e.leg != "wan"),
            "wan must defer while local has an unconfirmed reply gap"
        );

        // Local's delayed losses expire after recovery.
        for offset in [0.5, 1.0, 1.5] {
            h.d.local.lock().unwrap().add(t0 + offset, None, false);
        }
        h.clock.advance(3.0);
        h.d.local.lock().unwrap().add(h.now(), Some(2.0), false);
        tcp.lock().unwrap().add(h.now(), Some(15.0), false);
        h.d.tick(h.now());
        let evs: Vec<_> = h
            .connection_events()
            .into_iter()
            .map(|e| (e.kind, e.leg))
            .collect();
        assert_eq!(
            evs,
            vec![("disruption".to_string(), "local".to_string())],
            "only the local disruption may be recorded once local losses expire: {evs:?}"
        );
    }

    // 6. Deduplication: a pre-existing disruption covering the interval prevents
    //    the delayed re-check from writing a duplicate row.
    {
        let mut h = harness(false);
        let t0 = h.now();
        h.d.local.lock().unwrap().add(t0, Some(2.0), false);
        h.d.tick(t0);
        h.clock.advance(2.5);
        h.d.local.lock().unwrap().add(t0 + 2.5, Some(2.0), false);
        h.d.tick(h.now());
        for offset in [0.5, 1.0, 1.5, 2.0] {
            h.d.local.lock().unwrap().add(t0 + offset, None, false);
        }
        let id =
            h.d.store
                .open_event(t0 as i64, "disruption", "warn", "local", "existing")
                .unwrap();
        h.d.store.close_event(id, (t0 + 3.0) as i64).unwrap();
        h.clock.advance(3.0);
        h.d.local.lock().unwrap().add(h.now(), Some(2.0), false);
        h.d.tick(h.now());
        assert_eq!(
            h.connection_events().len(),
            1,
            "pending re-check must not duplicate an overlapping event"
        );
    }
}

/// DIAGS-5 (2026-12-05): an ISP-edge instrument whose probes are all lost
/// (no median) falls back to the two-hop `wan` leg on the live snapshot and
/// minute tails instead of withholding the far leg.
#[test]
fn silent_edge_falls_back_to_two_hop_wan_leg() {
    let mut h = harness(false);
    h.d.apply_probe_config(config_v(2, "198.51.100.9", true));
    let edge_key = h.d.edge[0].cfg.key.clone();
    h.run_for(105.0, |key| {
        if key == "local" {
            Some(2.0)
        } else if key == edge_key {
            None
        } else {
            Some(14.0)
        }
    });
    let live = h.d.compose_live(h.now());
    assert!(
        live.edge
            .as_ref()
            .is_some_and(|e| e.count > 0 && e.p50.is_none()),
        "edge must have all-lost samples: {:?}",
        live.edge
    );
    let snap = h.d.shared.snapshot();
    assert_eq!(snap.legs.isp_ms, None);
    assert_eq!(
        snap.legs.internet_ms,
        Some(12.0),
        "all-lost edge must fall back to two-hop wan leg, got {:?}",
        snap.legs
    );
    let row = h.d.store.last_minute().unwrap().unwrap();
    let tails = minute_tails(&row);
    assert_eq!(tails[1], None);
    assert_eq!(
        tails[2],
        Some(12.0),
        "minute_tails must fall back to two-hop far leg, got {tails:?}"
    );
}

#[test]
fn live_json_cadence_follows_panel_marker_and_writes_on_case_change() {
    use crate::tray::verdict::{Case, case_of};
    let mut h = harness(false);
    let ok = |key: &str| {
        if key == "local" {
            Some(2.0)
        } else {
            Some(14.0)
        }
    };
    let live_path = h.d.state_dir.join("live.json");
    let marker = h.d.state_dir.join(hopsense_core::recent::PANEL_OPEN_FILE);

    // Written immediately on the first tick at start.
    h.run_for(0.5, ok);
    assert!(live_path.exists(), "live.json must be written at start");
    assert_eq!(live_json(&h)["t"].as_f64(), Some(h.now()));

    // Warm up so the tray settles on Healthy.
    h.run_for(10.0, ok);
    assert_eq!(case_of(&h.d.shared.snapshot()), Case::Healthy);
    let mut last_t = live_json(&h)["t"].as_f64().unwrap();
    // Advance until right on an unwatched write so the 60 s count starts clean.
    for _ in 0..20 {
        h.run_for(0.5, ok);
        let t = live_json(&h)["t"].as_f64().unwrap();
        if t > last_t {
            last_t = t;
            break;
        }
    }

    // 60 s unwatched steady state: every 10 s -> 6 writes (12 at 5 s until
    // 2026-12-13, 30 at 2 s before that).
    let mut unwatched_times = Vec::new();
    for _ in 0..120 {
        h.run_for(0.5, ok);
        let t = live_json(&h)["t"].as_f64().unwrap();
        if t > last_t {
            unwatched_times.push(t - last_t);
            last_t = t;
        }
    }
    assert_eq!(
        unwatched_times.len(),
        6,
        "60 s unwatched should write live.json every 10 s (6 times), got {} ({unwatched_times:?})",
        unwatched_times.len()
    );
    assert!(
        unwatched_times
            .iter()
            .all(|&dt| (dt - LIVE_UNWATCHED_EVERY_S).abs() < 1e-6),
        "expected 10 s gaps while unwatched, got {unwatched_times:?}"
    );

    // With the panel-open marker fresh: every 2 s -> 10 writes in 20 s.
    let mut watched_times = Vec::new();
    for _ in 0..40 {
        std::fs::write(&marker, format!("{}", h.now())).unwrap();
        h.run_for(0.5, ok);
        let t = live_json(&h)["t"].as_f64().unwrap();
        if t > last_t {
            watched_times.push(t - last_t);
            last_t = t;
        }
    }
    assert_eq!(
        watched_times.len(),
        10,
        "20 s with panel open should write live.json every 2 s (10 times), got {} ({watched_times:?})",
        watched_times.len()
    );

    // Close the panel and settle onto an unwatched write.
    let _ = std::fs::remove_file(&marker);
    h.run_for(2.0, ok);
    last_t = live_json(&h)["t"].as_f64().unwrap();
    for _ in 0..20 {
        h.run_for(0.5, ok);
        let t = live_json(&h)["t"].as_f64().unwrap();
        if t > last_t {
            last_t = t;
            break;
        }
    }
    // Start dropping 2.0 s into the 10 s window, so LocalOutage opens at
    // about t+7, three seconds before the next periodic write.
    h.run_for(2.0, ok);
    let mut saw_early_case_write = false;
    for _ in 0..30 {
        h.run_for(0.5, |_| None);
        let t = live_json(&h)["t"].as_f64().unwrap();
        let snap = h.d.shared.snapshot();
        if t > last_t {
            let dt = t - last_t;
            last_t = t;
            if case_of(&snap) == Case::LocalOutage {
                assert_eq!(
                    t, snap.t,
                    "live.json must carry the snapshot that changed case"
                );
                assert!(
                    dt < LIVE_UNWATCHED_EVERY_S,
                    "case change must flush live.json before the 10 s cadence (dt={dt})"
                );
                saw_early_case_write = true;
                break;
            }
        } else if case_of(&snap) == Case::LocalOutage {
            panic!(
                "snapshot flipped to LocalOutage at {} without writing live.json (last_t={last_t})",
                snap.t
            );
        }
    }
    assert!(saw_early_case_write, "never reached LocalOutage");
}

/// A check someone asked for is in `live.json` at the next composition,
/// not ten seconds on: `hopsense-agent mcp`'s `run_speed_check` waits on
/// it with the details window closed (2026-12-13).
#[test]
fn an_asked_check_reaches_live_json_at_once_while_unwatched() {
    let mut h = harness(false);
    h.run_for(30.0, replies);
    let mut last = live_json(&h)["t"].as_f64().unwrap();
    for _ in 0..40 {
        h.run_for(0.5, replies);
        let t = live_json(&h)["t"].as_f64().unwrap();
        if t > last {
            last = t;
            break;
        }
    }
    let asked = h.now();
    std::fs::write(
        h.d.state_dir.join("panel-request.json"),
        format!(r#"{{"kind":"content-check","t":{asked}}}"#),
    )
    .unwrap();
    h.run_for(LIVE_EVERY_S + TICK_S, replies);
    let live = live_json(&h);
    assert!(
        live["t"].as_f64().unwrap() > last,
        "written within a composition of the ask, not at the next ten seconds"
    );
    let content = &live["content"];
    assert!(
        content["asked"].as_f64() == Some(asked)
            || content["outcome"]["asked"].as_f64() == Some(asked),
        "the ask is there: {content}"
    );
}

#[test]
fn refused_router_with_silent_internet_says_no_internet_for_forty_minutes_uncharged() {
    use crate::tray::{
        Colour, colour_of, experience_line, experience_sentence, router_refused_line, state_text,
    };
    let mut h = harness(true);
    h.run_for(20.0, replies);
    // Simulate macOS Local Network refusal ("No route to host", no permission
    // words), while the internet still answers so `router_refusal()` is active.
    {
        let c = h.d.local_probe.as_ref().unwrap().control().clone();
        let t = h.now();
        c.refused(t, "No route to host (os error 65)");
        c.refused(t, "No route to host (os error 65)");
    }
    h.run_for_except(10.0, "local", replies);
    let snap = h.d.shared.snapshot();
    assert!(snap.router_blocked.is_some());
    assert_eq!(
        experience_line(&snap),
        router_refused_line(cfg!(target_os = "macos"))
    );

    let events_before = h.events().len();
    let watched_before = h.d.store.reliability(h.now()).unwrap().watched_s;
    let notes_before = h.d.notifications.len();

    // Brief loss (< OUTAGE_AFTER_S = 4 s): not "No internet" yet.
    h.run_for_except(2.0, "local", |_| None);
    let early = h.d.shared.snapshot();
    assert_eq!(
        experience_line(&early),
        router_refused_line(cfg!(target_os = "macos"))
    );

    // Sustained all-loss across the internet (sent and lost, NOT refused) for
    // 40 minutes (> 1830 s Series window): tray and live.json (panel headline)
    // must say "No internet" throughout — never "Measuring" — with no event,
    // no minute state change, no Reliability charge, and no desktop alert.
    let step = 2.0;
    let mut saw_router_blocked_while_down = false;
    let mut saw_router_blocked_expired = false;
    for i in 1..=1200 {
        h.clock.advance(step);
        let t = h.now();
        for key in h.prober.keys() {
            if key == "local" {
                continue;
            }
            h.prober.feed(&key, t, None);
        }
        h.d.tick(t);
        let elapsed_s = 2.0 + i as f64 * step;
        if elapsed_s >= 8.0 && (i <= 10 || i % 30 == 0) {
            let snap = h.d.shared.snapshot();
            assert_eq!(
                experience_line(&snap),
                "No internet",
                "at +{elapsed_s}s: short line"
            );
            assert_eq!(
                experience_sentence(&snap),
                "No internet",
                "at +{elapsed_s}s: sentence"
            );
            assert_eq!(state_text(&snap), "No internet", "at +{elapsed_s}s: state");
            assert_eq!(
                colour_of(&snap),
                Colour::NoData,
                "at +{elapsed_s}s: never green"
            );
            assert_eq!(snap.outage_since, None, "at +{elapsed_s}s: no 'since'");
            assert_eq!(snap.index, None, "at +{elapsed_s}s: index withheld");
            assert_eq!(
                snap.reliability, None,
                "at +{elapsed_s}s: reliability withheld"
            );
            assert_eq!(h.d.state(), "ok", "at +{elapsed_s}s: state unchanged");
            let live = live_json(&h);
            assert_eq!(live["tray"]["verdict"], "No internet", "at +{elapsed_s}s");
            assert_eq!(
                live["tray"]["verdict_long"], "No internet",
                "at +{elapsed_s}s"
            );
            if snap.router_blocked.is_some() {
                saw_router_blocked_while_down = true;
            } else if elapsed_s > 1900.0 {
                saw_router_blocked_expired = true;
            }
        }
    }
    assert!(
        saw_router_blocked_while_down,
        "router_refusal active before 1830 s"
    );
    assert!(
        saw_router_blocked_expired,
        "router_refusal must NOT be latched past the 1830 s window (2026-09-28 rule)"
    );
    assert_eq!(
        h.events().len(),
        events_before,
        "no outage or disruption events opened"
    );
    let rows = h.d.store.minutes_since(0).unwrap();
    assert!(!rows.is_empty());
    assert!(
        rows.iter().all(|r| r.outage.is_none()),
        "minute rows must carry no outage: {:?}",
        rows.iter().map(|r| &r.outage).collect::<Vec<_>>()
    );
    assert_eq!(
        h.d.store.reliability(h.now()).unwrap().watched_s,
        watched_before,
        "nothing charged to Reliability"
    );
    assert_eq!(
        h.d.notifications.len(),
        notes_before,
        "no desktop alert raised: {:?}",
        &h.d.notifications[notes_before..]
    );

    // When the internet answers again (router still refused), permission line returns.
    h.run_for_except(6.0, "local", replies);
    let back = h.d.shared.snapshot();
    assert!(back.router_blocked.is_some());
    assert_eq!(
        experience_line(&back),
        router_refused_line(cfg!(target_os = "macos"))
    );
}

/// The Wi-Fi network's name and the person's access point names reach this
/// computer's `live.json` and history, and no record the sink is sent:
/// neither, nor the access point's address (design/wifi-names.md).
#[test]
fn the_networks_and_access_points_names_stay_on_this_computer() {
    let mut h = harness(true);
    std::fs::write(
        h.d.state_dir
            .join(hopsense_core::wifinames::ACCESS_POINTS_FILE),
        "bssid,ap_name\n02:00:00:00:00:01,Kitchen\n02:00:00:00:00:02,Upstairs hallway\n",
    )
    .unwrap();
    let named = |bssid: &str| LinkInfo {
        ssid: Some("HomeNet-5G".into()),
        ..wifi_link(bssid, 400.0)
    };
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(named("02:00:00:00:00:01")));
    h.run_for(66.0, replies);
    h.net.set_link(Some(named("02:00:00:00:00:02")));
    h.run_for(130.0, replies);

    let live: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(h.d.state_dir.join("live.json")).unwrap())
            .unwrap();
    assert_eq!(live["link_names"]["ssid"], "HomeNet-5G");
    assert_eq!(live["link_names"]["ap_name"], "Upstairs hallway");
    assert!(
        live["link"].get("ssid").is_none(),
        "the minute row's link has no name"
    );
    let roam = h
        .events()
        .into_iter()
        .find(|e| e.kind == "roam")
        .expect("a roam");
    assert_eq!(
        roam.ap.and_then(|a| a.clause()).as_deref(),
        Some("Kitchen \u{2192} Upstairs hallway")
    );

    let sent = h.uploaded_lines();
    assert!(
        sent.iter().any(|l| l.contains("\"type\":\"minute\"")),
        "minutes were uploaded"
    );
    assert!(
        sent.iter().any(|l| l.contains("\"kind\":\"roam\"")),
        "the roam was uploaded"
    );
    for line in sent.iter().chain(h.queued_lines().iter()) {
        for secret in [
            "HomeNet",
            "Kitchen",
            "Upstairs",
            "02:00:00:00:00",
            "ssid",
            "ap_name",
            "bssid",
        ] {
            assert!(!line.contains(secret), "{secret} on the wire: {line}");
        }
    }
}

/// An engine's yield gate (design/engine.md) over a HopSense lock of its
/// own folder, and that lock held as a running agent holds it, or not.
pub(super) struct Yield {
    pub gate: Arc<crate::yielding::Gate>,
    pub running: Arc<AtomicBool>,
    pub yielded: Arc<AtomicBool>,
    pub state: std::path::PathBuf,
    lock: std::path::PathBuf,
    held: Option<Box<dyn std::any::Any>>,
    _dir: tempfile::TempDir,
}

impl Yield {
    pub fn new() -> Yield {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("hopsense").join("agent.lock");
        let state = dir.path().join("engine");
        std::fs::create_dir_all(&state).unwrap();
        let running = Arc::new(AtomicBool::new(true));
        let yielded = Arc::new(AtomicBool::new(false));
        let gate = Arc::new(crate::yielding::Gate::new(
            vec![crate::yielding::Target {
                name: "HopSense".into(),
                slug: "hopsense".into(),
                lock: lock.clone(),
            }],
            state.join("agent.lock"),
            state.clone(),
            "Nexthop".into(),
            running.clone(),
            yielded.clone(),
        ));
        Yield {
            gate,
            running,
            yielded,
            state,
            lock,
            held: None,
            _dir: dir,
        }
    }

    /// HopSense starts: its lock taken and its pid written.
    pub fn hold(&mut self) {
        use std::io::Write;
        std::fs::create_dir_all(self.lock.parent().unwrap()).unwrap();
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&self.lock)
            .unwrap();
        let lock = Box::leak(Box::new(fd_lock::RwLock::new(f)));
        let mut guard = lock.try_write().unwrap();
        writeln!(&mut *guard, "4242").unwrap();
        self.held = Some(Box::new(guard));
    }

    pub fn gave_way(&self) -> bool {
        self.yielded.load(std::sync::atomic::Ordering::SeqCst)
            && !self.running.load(std::sync::atomic::Ordering::SeqCst)
            && self.state.join(crate::yielding::RECORD_FILE).exists()
    }
}
