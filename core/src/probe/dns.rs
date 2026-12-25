//! A name lookup through the system resolver, timed (`dns`, 2026-09-13).
//!
//! Every sample asks for a name nobody has asked for before — a random
//! label under a zone the operator controls — through the same call
//! applications use (`getaddrinfo`, behind `ToSocketAddrs`), so the figure
//! is the subscriber's resolver actually resolving: the router's forwarder,
//! the ISP's recursive server, the walk to the zone's authoritative
//! servers. Timing a popular name mostly times a cache. The instrument is
//! observed only and enters no leg, pillar or index
//! (`design/dns.md`).
//!
//! What counts:
//!
//! - **A reply** is an answer inside the documentation ranges the zone's
//!   wildcard is published with (192.0.2.0/24, 2001:db8::/32). The resolver
//!   found the zone and the name, and the time is the lookup alone.
//! - **A loss** is no answer by [`DNS_TIMEOUT_S`], a failure, or an answer
//!   outside those ranges: a resolver or a captive portal that rewrites
//!   answers has not resolved *this* name, however fast it was.
//! - **A lookup a timer rescued** is a loss, by the TCP instrument's own
//!   relative rule (`tcp::Retransmits`): stub resolvers retry on fixed
//!   timers of a second or more, and a reply that came back on the second
//!   attempt is the timer plus a round trip, not the resolver's speed.
//!
//! - **A lookup still out** at the next sample is a loss too (2026-09-14).
//!   The lookup runs on a helper thread and is abandoned at the deadline,
//!   because the platform call cannot be cancelled and may block for many
//!   seconds; while it is still out no new one is started, and each sample
//!   it covers is recorded as lost: the resolver has left a question
//!   unanswered past the deadline, which is the resolver not resolving.
//!   Until 2026-09-14 those samples recorded nothing, and on a house whose
//!   resolver stopped answering for eight minutes four of the minutes read
//!   as no readings rather than as lookups failing
//!   (`design/dns.md`).
//!
//! [`FailWatch`] reads the recorded series for the `dns-failing` event: name
//! lookups failing while the router and the internet answer.

use std::net::{IpAddr, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rand::Rng;

use super::tcp::{Retransmits, Verdict};
use super::{ProbeControl, wall_now};
use crate::series::Sample;

/// One lookup every five seconds: twelve a minute, enough for a median and
/// a 95th percentile per minute, and a load on the subscriber's resolver
/// and the zone's authoritative servers far below what one page load does.
pub const DNS_PROBE_INTERVAL_S: f64 = 5.0;
/// A lookup still out after this is a loss. Below the interval, so one slow
/// lookup cannot swallow the next sample's slot on its own.
pub const DNS_TIMEOUT_S: f64 = 4.0;
/// The random label: 16 hex characters, 64 bits, so no two lookups across
/// every device ever share a name and no cache can hold the answer.
pub const LABEL_HEX: usize = 16;
/// The longest zone that still leaves room for the label and its dot in a
/// 253-character name.
pub const MAX_ZONE_LEN: usize = 253 - LABEL_HEX - 1;

/// A fresh label.
pub fn label() -> String {
    let mut rng = rand::thread_rng();
    let n: u64 = rng.r#gen();
    format!("{n:016x}")
}

/// The name one sample looks up.
pub fn query_name(label: &str, zone: &str) -> String {
    format!("{label}.{}", zone.trim_end_matches('.'))
}

/// Why a zone cannot carry the instrument, or `Ok`: a hostname of at least
/// two labels, letters, digits and hyphens, no label longer than 63 or
/// starting or ending with a hyphen, short enough for the label in front,
/// and never an address.
pub fn valid_zone(zone: &str) -> Result<(), &'static str> {
    let zone = zone.trim_end_matches('.');
    if zone.parse::<IpAddr>().is_ok() {
        return Err("an address is not a zone");
    }
    if zone.is_empty() || zone.len() > MAX_ZONE_LEN {
        return Err("a zone is 1 to 236 characters");
    }
    let labels: Vec<&str> = zone.split('.').collect();
    if labels.len() < 2 {
        return Err("a zone has at least two labels");
    }
    for l in labels {
        if l.is_empty() || l.len() > 63 {
            return Err("a label is 1 to 63 characters");
        }
        if l.starts_with('-') || l.ends_with('-') {
            return Err("a label cannot start or end with a hyphen");
        }
        if !l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err("a label is letters, digits and hyphens");
        }
    }
    Ok(())
}

/// Whether an answer is the zone's own wildcard: every published record is
/// in a documentation range, so an address outside them came from somewhere
/// else. One answer inside is enough — a dual-stack lookup may return both.
pub fn answer_is_ours(addrs: &[IpAddr]) -> bool {
    addrs.iter().any(|a| match a {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 192 && o[1] == 0 && o[2] == 2
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            s[0] == 0x2001 && s[1] == 0x0db8
        }
    })
}

/// What one lookup came to, before the timer rule.
#[derive(Debug, Clone, PartialEq)]
pub enum Lookup {
    /// Answered with the zone's own records in this many milliseconds.
    Answered(f64),
    /// Answered, but not with the zone's records.
    Foreign,
    /// Failed, or no answer by the deadline.
    Lost,
    /// A previous lookup is still out past its deadline: the resolver has
    /// not answered it, so nothing new was asked and this sample is lost.
    Busy,
    /// No helper thread could be started: nothing was asked, and the
    /// failure is this machine's, not the resolver's.
    NotAsked,
}

/// Classify one completed lookup. `ms` is the lookup's own duration.
pub fn outcome(result: Option<std::io::Result<Vec<IpAddr>>>, ms: f64) -> Lookup {
    match result {
        None => Lookup::Lost,
        Some(Err(_)) => Lookup::Lost,
        Some(Ok(addrs)) if addrs.is_empty() => Lookup::Lost,
        Some(Ok(addrs)) if !answer_is_ours(&addrs) => Lookup::Foreign,
        Some(Ok(_)) => Lookup::Answered(ms),
    }
}

/// The platform resolver, one name, every address.
pub fn system_lookup(name: &str) -> std::io::Result<Vec<IpAddr>> {
    Ok((name, 0u16).to_socket_addrs()?.map(|a| a.ip()).collect())
}

struct Job {
    name: String,
    lookup: fn(&str) -> std::io::Result<Vec<IpAddr>>,
    reply: mpsc::SyncSender<(std::io::Result<Vec<IpAddr>>, f64)>,
}

struct ClearOnDrop(Arc<AtomicBool>);

impl Drop for ClearOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// One reusable parked thread for [`ask`]. Healthy lookups share the same
/// worker without spawning; if a lookup runs past its timeout, the worker's
/// channel is dropped (so it exits once the OS call returns) and further
/// lookups return [`Lookup::Busy`] while it is still stuck, capping wedged
/// threads at one. Once it finishes, the next lookup spawns a replacement
/// (2026-12-05).
#[derive(Default)]
pub struct Worker {
    active: Option<(mpsc::SyncSender<Job>, Arc<AtomicBool>)>,
    wedged: Option<Arc<AtomicBool>>,
}

impl Worker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_busy(&self) -> bool {
        self.wedged
            .as_ref()
            .is_some_and(|w| w.load(Ordering::SeqCst))
    }

    fn ensure_active(&mut self) -> Option<&(mpsc::SyncSender<Job>, Arc<AtomicBool>)> {
        if self.active.is_none() {
            let (tx, rx) = mpsc::sync_channel::<Job>(1);
            let busy = Arc::new(AtomicBool::new(false));
            let flag = busy.clone();
            std::thread::Builder::new()
                .name("dns-lookup".into())
                .spawn(move || {
                    while let Ok(job) = rx.recv() {
                        let clear = ClearOnDrop(flag.clone());
                        let t0 = Instant::now();
                        let r = (job.lookup)(&job.name);
                        let ms = t0.elapsed().as_secs_f64() * 1000.0;
                        // Cleared before handing back the answer so a following
                        // lookup never sees `busy` still set behind one that
                        // already returned.
                        drop(clear);
                        let _ = job.reply.send((r, ms));
                    }
                })
                .ok()?;
            self.active = Some((tx, busy));
        }
        self.active.as_ref()
    }
}

/// Ask once, reusing `worker`'s parked helper thread, and wait no longer than
/// `timeout`. Spawns a replacement only after a lookup wedges past `timeout`,
/// keeping at most one wedged thread running.
pub fn ask(
    name: String,
    worker: &mut Worker,
    lookup: fn(&str) -> std::io::Result<Vec<IpAddr>>,
    timeout: Duration,
) -> Lookup {
    if let Some(w) = &worker.wedged {
        if w.load(Ordering::SeqCst) {
            return Lookup::Busy;
        }
        worker.wedged = None;
    }
    let Some((tx, busy)) = worker.ensure_active() else {
        return Lookup::NotAsked;
    };
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    busy.store(true, Ordering::SeqCst);
    if tx
        .send(Job {
            name,
            lookup,
            reply: reply_tx,
        })
        .is_err()
    {
        busy.store(false, Ordering::SeqCst);
        worker.active = None;
        return Lookup::NotAsked;
    }
    match reply_rx.recv_timeout(timeout) {
        Ok((r, ms)) if ms <= timeout.as_secs_f64() * 1000.0 => outcome(Some(r), ms),
        Ok(_) => Lookup::Lost,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // Detach the wedged thread: dropping `tx` makes it exit when its
            // blocking lookup returns; `wedged` caps stuck threads at one.
            if let Some((_, flag)) = worker.active.take() {
                worker.wedged = Some(flag);
            }
            Lookup::Lost
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            worker.active = None;
            Lookup::Lost
        }
    }
}

/// What the series receives for one lookup: a latency, a loss, or nothing.
pub fn record(seen: &mut Retransmits, t: f64, lookup: &Lookup) -> Option<Option<f64>> {
    match lookup {
        Lookup::NotAsked => None,
        Lookup::Lost => {
            seen.observe_timeout(t);
            Some(None)
        }
        Lookup::Foreign | Lookup::Busy => Some(None),
        Lookup::Answered(ms) => {
            let ms = crate::round::round_half_even(*ms, 2);
            match seen.observe(t, ms) {
                Verdict::Reply => Some(Some(ms)),
                Verdict::Retransmit => Some(None),
                Verdict::Unknown => None,
            }
        }
    }
}

/// How many lookups in a row must fail before names are said to be failing.
/// Three at the five-second cadence: one lookup the resolver dropped, or
/// two, is a blip a browser retries through; three is ten seconds of every
/// fresh name failing.
pub const FAILING_MIN_LOSSES: usize = 3;
/// And the run must span at least this, first failed lookup to last, so a
/// burst of samples cannot open the event in less time than three honest
/// intervals take.
pub const FAILING_AFTER_S: f64 = 2.0 * DNS_PROBE_INTERVAL_S;
/// A run whose newest sample is older than this is no longer being watched:
/// two missed intervals and a deadline. An open event closes at its last
/// failed lookup rather than being carried across samples nobody took.
pub const FAILING_STALE_S: f64 = 2.0 * DNS_PROBE_INTERVAL_S + DNS_TIMEOUT_S;

/// An edge of the `dns-failing` interval, at the time it belongs to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FailChange {
    /// Names started failing at the run's first failed lookup.
    Open(f64),
    /// Names answer again (the first answered lookup), or the interval
    /// ended where watching it did.
    Close(f64),
}

/// Name lookups failing while the legs answer (`dns-failing`, 2026-09-14).
///
/// Fed the `dns` instrument's recorded samples in order. A run of failed
/// lookups opens the interval at its first failure once it holds
/// [`FAILING_MIN_LOSSES`] and spans [`FAILING_AFTER_S`]; the first answered
/// lookup closes it at that lookup's time. Three conditions are the
/// caller's, because only the daemon knows them:
///
/// - `armed`: this instrument has answered on this network before. A zone
///   a network's resolver never answers (a filter on documentation-range
///   answers, a resolver that cannot reach the zone at all) would otherwise
///   read as a permanent failure, which is a result wrong in direction.
///   Not knowing is withheld: a machine that starts during a failure says
///   nothing until names have worked once.
/// - `legs_up`: neither leg is in a confirmed outage. A lookup that fails
///   while nothing past the router answers is the outage's, already said;
///   the run is dropped rather than dated back into it.
/// - `may_open`: not inside the wake window, where nothing opens.
#[derive(Debug, Default, Clone)]
pub struct FailWatch {
    run_start: Option<f64>,
    run_losses: usize,
    last_loss: Option<f64>,
    newest: Option<f64>,
    open: Option<f64>,
}

impl FailWatch {
    pub fn new() -> FailWatch {
        FailWatch::default()
    }

    /// When the open interval began, or `None`.
    pub fn since(&self) -> Option<f64> {
        self.open
    }

    fn reset_run(&mut self) {
        self.run_start = None;
        self.run_losses = 0;
        self.last_loss = None;
    }

    /// Read the samples newer than the last call, then decide.
    pub fn observe(
        &mut self,
        samples: &[Sample],
        now: f64,
        armed: bool,
        legs_up: bool,
        may_open: bool,
    ) -> Vec<FailChange> {
        let mut out = Vec::new();
        for s in samples {
            if self.newest.is_some_and(|n| s.t <= n) {
                continue;
            }
            self.newest = Some(s.t);
            match s.rtt {
                Some(_) => {
                    if self.open.take().is_some() {
                        out.push(FailChange::Close(s.t));
                    }
                    self.reset_run();
                }
                None => {
                    self.run_start.get_or_insert(s.t);
                    self.run_losses += 1;
                    self.last_loss = Some(s.t);
                }
            }
        }
        if !legs_up {
            if self.open.take().is_some() {
                out.push(FailChange::Close(now));
            }
            self.reset_run();
            return out;
        }
        if let Some(last) = self.last_loss.filter(|l| now - l > FAILING_STALE_S) {
            if self.open.take().is_some() {
                out.push(FailChange::Close(last));
            }
            self.reset_run();
            return out;
        }
        if self.open.is_none() && armed && may_open && self.run_losses >= FAILING_MIN_LOSSES {
            if let (Some(start), Some(last)) = (self.run_start, self.last_loss) {
                if last - start >= FAILING_AFTER_S {
                    self.open = Some(start);
                    out.push(FailChange::Open(start));
                }
            }
        }
        out
    }

    /// Whether names are failing by this watch's own rule at `now`, the
    /// interval open or not: a run of failed lookups long enough to open
    /// it and still being watched, whether or not this network is armed or
    /// the wake window lets it open. Asked by the part-of-the-internet
    /// watch (`crate::partial`), which says nothing while names would
    /// explain it.
    pub fn failing(&self, now: f64) -> bool {
        if self.open.is_some() {
            return true;
        }
        match (self.run_start, self.last_loss) {
            (Some(start), Some(last)) => {
                self.run_losses >= FAILING_MIN_LOSSES
                    && last - start >= FAILING_AFTER_S
                    && now - last <= FAILING_STALE_S
            }
            _ => false,
        }
    }

    /// Watching stopped at `at` (a gap, a pause, a rebuild that dropped
    /// the series): an open interval ends there and no run carries over.
    pub fn lost_sight(&mut self, at: f64) -> Option<FailChange> {
        self.reset_run();
        self.newest = None;
        self.open.take().map(|_| FailChange::Close(at))
    }
}

/// The instrument's loop. `resolvers` is the system's configured list
/// (`platform::resolvers` in production), read at the start and every
/// [`super::dns_common::RESOLVERS_REREAD_S`] for one thing only: `note` is
/// told, per recorded sample, the *first* configured server, the one the
/// system resolver asks first (2026-12-10). The lookup itself goes through
/// the system as before, and which upstream it used is not seen here.
pub fn run(
    zone: &str,
    control: ProbeControl,
    resolvers: impl Fn() -> Vec<std::net::SocketAddr>,
    mut note: super::dns_server::Note,
) {
    let mut seen = Retransmits::new();
    let mut worker = Worker::new();
    let timeout = Duration::from_secs_f64(DNS_TIMEOUT_S);
    let mut list = resolvers();
    let mut read_at = Instant::now();
    while !control.stopped() {
        let t0 = Instant::now();
        let started = wall_now();
        if t0.duration_since(read_at).as_secs_f64() >= super::dns_common::RESOLVERS_REREAD_S {
            let fresh = resolvers();
            note.list_read(started, fresh != list);
            (list, read_at) = (fresh, t0);
        }
        let lookup = ask(
            query_name(&label(), zone),
            &mut worker,
            system_lookup,
            timeout,
        );
        if let Some(sample) = record(&mut seen, started, &lookup) {
            control.add(started, sample);
            if let Some(first) = list.first() {
                note.asked(started, first.ip());
            }
        }
        let elapsed = t0.elapsed().as_secs_f64();
        control.sleep(Duration::from_secs_f64(f64::max(
            0.0,
            control.interval() - elapsed,
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn every_label_is_a_fresh_name_of_the_same_shape() {
        let a = label();
        let b = label();
        assert_eq!(a.len(), LABEL_HEX);
        assert!(
            a.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(a, b, "a repeated label would be answered from a cache");
        assert_eq!(query_name("00ff", "dns.example."), "00ff.dns.example");
        assert!(valid_zone(&query_name(&a, "dns.example")).is_ok());
    }

    #[test]
    fn a_zone_is_a_hostname_with_room_for_the_label_and_never_an_address() {
        assert!(valid_zone("dns.example").is_ok());
        assert!(valid_zone("dns.example.").is_ok());
        for bad in [
            "",
            "example",
            "192.0.2.1",
            "2001:db8::1",
            "-dns.example",
            "dns-.example",
            "dns..example",
            "dns_zone.example",
            "dns example",
        ] {
            assert!(valid_zone(bad).is_err(), "{bad:?}");
        }
        let at_limit = format!(
            "{}.{}.{}.{}",
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(MAX_ZONE_LEN - 63 * 3 - 3)
        );
        assert_eq!(at_limit.len(), MAX_ZONE_LEN);
        assert!(valid_zone(&at_limit).is_ok());
        assert!(valid_zone(&format!("e{at_limit}")).is_err(), "one over");
        assert!(
            valid_zone(&format!("{}.example", "a".repeat(64))).is_err(),
            "a 64-character label"
        );
    }

    #[test]
    fn only_the_zones_own_records_count_as_an_answer() {
        let ours4 = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 53));
        let ours6 = IpAddr::V6("2001:db8::53".parse::<Ipv6Addr>().unwrap());
        let portal = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1));
        assert_eq!(outcome(Some(Ok(vec![ours4])), 12.0), Lookup::Answered(12.0));
        assert_eq!(outcome(Some(Ok(vec![ours6])), 12.0), Lookup::Answered(12.0));
        assert_eq!(
            outcome(Some(Ok(vec![portal, ours4])), 12.0),
            Lookup::Answered(12.0)
        );
        // A rewriting resolver or a captive portal: fast, and not a resolution.
        assert_eq!(outcome(Some(Ok(vec![portal])), 3.0), Lookup::Foreign);
        assert_eq!(outcome(Some(Ok(vec![])), 3.0), Lookup::Lost);
        assert_eq!(
            outcome(Some(Err(std::io::Error::other("NXDOMAIN"))), 3.0),
            Lookup::Lost
        );
        assert_eq!(outcome(None, 0.0), Lookup::Lost);
    }

    #[test]
    fn a_foreign_answer_a_timeout_or_a_lookup_still_out_is_a_loss() {
        let mut seen = Retransmits::new();
        assert_eq!(record(&mut seen, 1.0, &Lookup::Foreign), Some(None));
        assert_eq!(record(&mut seen, 1.0, &Lookup::Lost), Some(None));
        // The resolver still holds a question past its deadline: a sample
        // that recorded nothing here read a dead resolver as no readings
        // (2026-09-14).
        assert_eq!(record(&mut seen, 1.0, &Lookup::Busy), Some(None));
        // Only a question this machine never managed to ask is nothing.
        assert_eq!(record(&mut seen, 1.0, &Lookup::NotAsked), None);
        assert_eq!(
            record(&mut seen, 1.0, &Lookup::Answered(18.004)),
            Some(Some(18.0))
        );
    }

    #[test]
    fn a_lookup_the_stub_resolver_retried_is_a_loss_not_a_slow_answer() {
        // Twenty lookups at 18 ms, then one that came back on the second
        // attempt after a one-second retry timer: 1018 ms is a timer.
        let mut seen = Retransmits::new();
        for i in 0..20 {
            assert_eq!(
                record(&mut seen, i as f64 * 5.0, &Lookup::Answered(18.0)),
                Some(Some(18.0))
            );
        }
        assert_eq!(
            record(&mut seen, 100.0, &Lookup::Answered(1018.0)),
            Some(None)
        );
        // A resolver that is just slow — 400 ms — is a measurement.
        assert_eq!(
            record(&mut seen, 105.0, &Lookup::Answered(400.0)),
            Some(Some(400.0))
        );
    }

    fn slow_lookup(_: &str) -> std::io::Result<Vec<IpAddr>> {
        // Blocks until the test releases it; never returns on its own.
        let (lock, cvar) = &*GATE;
        let mut open = lock.lock().unwrap();
        while !*open {
            open = cvar.wait(open).unwrap();
        }
        Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 53))])
    }

    static GATE: std::sync::LazyLock<(std::sync::Mutex<bool>, std::sync::Condvar)> =
        std::sync::LazyLock::new(|| (std::sync::Mutex::new(false), std::sync::Condvar::new()));

    fn quick_lookup(_: &str) -> std::io::Result<Vec<IpAddr>> {
        Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 53))])
    }

    fn loss(t: f64) -> Sample {
        Sample {
            t,
            rtt: None,
            loaded: false,
        }
    }

    fn reply(t: f64) -> Sample {
        Sample {
            t,
            rtt: Some(18.0),
            loaded: false,
        }
    }

    #[test]
    fn three_failed_lookups_over_ten_seconds_open_at_the_first_and_an_answer_closes() {
        let mut w = FailWatch::new();
        let mut series = vec![reply(0.0), loss(5.0), loss(10.0)];
        // Two failures: a blip, nothing said.
        assert!(w.observe(&series, 11.0, true, true, true).is_empty());
        series.push(loss(15.0));
        assert_eq!(
            w.observe(&series, 16.0, true, true, true),
            vec![FailChange::Open(5.0)],
            "dated at the first failed lookup, on the stream"
        );
        assert_eq!(w.since(), Some(5.0));
        series.push(loss(20.0));
        assert!(
            w.observe(&series, 21.0, true, true, true).is_empty(),
            "opens once"
        );
        series.push(reply(25.0));
        assert_eq!(
            w.observe(&series, 26.0, true, true, true),
            vec![FailChange::Close(25.0)]
        );
        assert_eq!(w.since(), None);
    }

    #[test]
    fn names_failing_is_known_before_the_interval_may_open() {
        // Unarmed, in the wake window: nothing opens, and the run is still
        // names failing, which another watch must not read as its own.
        let mut w = FailWatch::new();
        let series = [loss(0.0), loss(5.0), loss(10.0)];
        assert!(w.observe(&series, 11.0, false, true, false).is_empty());
        assert!(w.failing(11.0));
        assert!(!w.failing(11.0 + FAILING_STALE_S), "no longer watched");
        let mut w = FailWatch::new();
        assert!(w.observe(&series[..2], 6.0, true, true, true).is_empty());
        assert!(!w.failing(6.0), "two are a blip");
        let mut w = FailWatch::new();
        w.observe(
            &[loss(0.0), loss(5.0), loss(10.0), reply(15.0)],
            16.0,
            false,
            true,
            true,
        );
        assert!(!w.failing(16.0), "answered again");
    }

    #[test]
    fn a_burst_of_failures_inside_ten_seconds_is_not_yet_a_failure() {
        let mut w = FailWatch::new();
        let series = [loss(1.0), loss(2.0), loss(3.0), loss(4.0)];
        assert!(w.observe(&series, 4.5, true, true, true).is_empty());
    }

    #[test]
    fn a_network_where_names_never_answered_opens_nothing() {
        // Armed only after the instrument has answered on this network: a
        // filtered zone must not read as a permanent failure.
        let mut w = FailWatch::new();
        let series: Vec<Sample> = (0..20).map(|i| loss(i as f64 * 5.0)).collect();
        assert!(w.observe(&series, 96.0, false, true, true).is_empty());
        // Once armed, the run already under way is the failure.
        assert_eq!(
            w.observe(&series, 96.0, true, true, true),
            vec![FailChange::Open(0.0)]
        );
    }

    #[test]
    fn failures_during_an_outage_are_the_outages_and_are_not_dated_back_into_it() {
        let mut w = FailWatch::new();
        let mut series = vec![reply(0.0), loss(5.0), loss(10.0), loss(15.0)];
        assert!(w.observe(&series, 16.0, true, false, true).is_empty());
        // The internet answers again at 20 and names still fail: a new run,
        // from the first failure after the outage.
        series.extend([loss(20.0), loss(25.0)]);
        assert!(w.observe(&series, 26.0, true, true, true).is_empty());
        series.push(loss(30.0));
        assert_eq!(
            w.observe(&series, 31.0, true, true, true),
            vec![FailChange::Open(20.0)]
        );
        // An outage confirmed while open closes it then: the outage says it.
        assert_eq!(
            w.observe(&series, 33.0, true, false, true),
            vec![FailChange::Close(33.0)]
        );
    }

    #[test]
    fn the_wake_window_refuses_opening_and_a_silent_instrument_closes_at_its_last_failure() {
        let mut w = FailWatch::new();
        let series = [reply(0.0), loss(5.0), loss(10.0), loss(15.0)];
        assert!(w.observe(&series, 16.0, true, true, false).is_empty());
        assert_eq!(
            w.observe(&series, 17.0, true, true, true),
            vec![FailChange::Open(5.0)]
        );
        // No new sample for longer than two intervals and a deadline.
        assert!(
            w.observe(&series, 15.0 + FAILING_STALE_S, true, true, true)
                .is_empty()
        );
        assert_eq!(
            w.observe(&series, 15.1 + FAILING_STALE_S, true, true, true),
            vec![FailChange::Close(15.0)]
        );
    }

    #[test]
    fn losing_sight_ends_the_interval_where_watching_did() {
        let mut w = FailWatch::new();
        let series = [reply(0.0), loss(5.0), loss(10.0), loss(15.0)];
        w.observe(&series, 16.0, true, true, true);
        assert_eq!(w.lost_sight(16.0), Some(FailChange::Close(16.0)));
        assert_eq!(w.lost_sight(17.0), None);
        // No run carries across: the same samples read again open nothing
        // until three new failures span ten seconds.
        let after = [loss(30.0), loss(35.0)];
        assert!(w.observe(&after, 36.0, true, true, true).is_empty());
    }

    #[test]
    fn a_lookup_past_the_deadline_is_lost_and_no_second_one_piles_up_behind_it() {
        let mut worker = Worker::new();
        let short = Duration::from_millis(20);
        // The first lookup never returns inside its deadline: a loss.
        assert_eq!(
            ask("a.dns.example".into(), &mut worker, slow_lookup, short),
            Lookup::Lost
        );
        // Still out: the next sample asks nothing rather than start a thread.
        assert_eq!(
            ask("b.dns.example".into(), &mut worker, quick_lookup, short),
            Lookup::Busy
        );
        // Released: the wedged helper clears its flag, exits, and a replacement serves c.
        {
            let (lock, cvar) = &*GATE;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.is_busy() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        assert!(matches!(
            ask(
                "c.dns.example".into(),
                &mut worker,
                quick_lookup,
                Duration::from_secs(5)
            ),
            Lookup::Answered(_)
        ));
    }

    #[test]
    fn healthy_lookups_reuse_one_parked_worker_thread() {
        use std::collections::HashSet;
        static TIDS: std::sync::LazyLock<std::sync::Mutex<HashSet<std::thread::ThreadId>>> =
            std::sync::LazyLock::new(Default::default);
        static WEDGE: std::sync::LazyLock<(std::sync::Mutex<bool>, std::sync::Condvar)> =
            std::sync::LazyLock::new(|| (std::sync::Mutex::new(false), std::sync::Condvar::new()));
        fn recording_lookup(_: &str) -> std::io::Result<Vec<IpAddr>> {
            TIDS.lock().unwrap().insert(std::thread::current().id());
            Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 53))])
        }
        fn wedging_lookup(_: &str) -> std::io::Result<Vec<IpAddr>> {
            TIDS.lock().unwrap().insert(std::thread::current().id());
            let (lock, cvar) = &*WEDGE;
            let mut open = lock.lock().unwrap();
            while !*open {
                open = cvar.wait(open).unwrap();
            }
            Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 0, 2, 53))])
        }
        TIDS.lock().unwrap().clear();
        let mut worker = Worker::new();
        for i in 0..20 {
            let out = ask(
                format!("{i}.dns.example"),
                &mut worker,
                recording_lookup,
                Duration::from_secs(5),
            );
            assert!(matches!(out, Lookup::Answered(_)), "{i}: {out:?}");
        }
        assert_eq!(
            TIDS.lock().unwrap().len(),
            1,
            "20 healthy DNS lookups must share 1 worker thread"
        );
        // Wedge that worker past timeout: returns Lost, next call returns Busy
        // (no 2nd wedged thread spawned).
        assert_eq!(
            ask(
                "wedge.dns.example".into(),
                &mut worker,
                wedging_lookup,
                Duration::from_millis(20),
            ),
            Lookup::Lost
        );
        assert_eq!(
            ask(
                "busy.dns.example".into(),
                &mut worker,
                recording_lookup,
                Duration::from_millis(20),
            ),
            Lookup::Busy
        );
        assert_eq!(TIDS.lock().unwrap().len(), 1, "no replacement while wedged");
        // Unblock wedged worker: next 20 lookups share 1 replacement thread (total 2).
        {
            let (lock, cvar) = &*WEDGE;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while worker.is_busy() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        for i in 0..20 {
            let out = ask(
                format!("after-{i}.dns.example"),
                &mut worker,
                recording_lookup,
                Duration::from_secs(5),
            );
            assert!(matches!(out, Lookup::Answered(_)), "after {i}: {out:?}");
        }
        assert_eq!(
            TIDS.lock().unwrap().len(),
            2,
            "41 lookups with 1 wedge should spawn exactly 2 threads total"
        );
    }
}
