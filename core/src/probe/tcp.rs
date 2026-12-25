//! Port of `probes.TcpProbe` (0.2.34): connect-time RTT to the target's TLS
//! port. One connection per sample, opened and closed — no payload, no TLS,
//! nothing kept. The SYN has to reach a listener that completes it, so its
//! round trip is the one applications experience.
//!
//! # A handshake rescued by a timer is not a latency measurement
//!
//! `connect()` returns one RTT after the SYN that survives. When the first
//! SYN is lost the kernel retransmits it after its initial RTO — 1000 ms on
//! Linux, macOS and Windows alike — so a rescued handshake completes at
//! **1000 ms plus the path's own RTT**. That number is a kernel constant
//! with a round trip on top of it, and recording it as latency puts a
//! timer in a percentile.
//!
//! On 2026-09-10 that scored a healthy link 33 "poor": internet
//! p95 sat at 1044.5, 1039.9, 1006.0, 1039.1 … constant to within 1 %,
//! which is what a constant looks like, while ICMP to the same address in
//! the same minutes reported 0 % loss and a 6 ms tail. The Lag statistic
//! read 429.7 ms — thirty-four times the p75 it was computed from, and so
//! not a percentile of anything.
//!
//! **The boundary already existed and was in the wrong place.** Two
//! retransmits wait 1 s + 2 s, exceed [`CONNECT_TIMEOUT_S`], and were
//! already recorded as loss. One retransmit came back inside the timeout
//! and was recorded as latency: the same event, accounted two opposite
//! ways, with the dividing line falling wherever the timeout constant
//! happened to sit. This moves that boundary somewhere defensible rather
//! than inventing a rule.
//!
//! The rule is **relative**, not a fixed cutoff, and the difference is not
//! academic. A fixed 900 ms would call a 1045 ms sample on a 150 ms path a
//! lost packet, when a genuine retransmit there lands at 1150 ms and 1045
//! is 895 ms of congestion. A subscriber in India reaching a US or EU
//! endpoint sits at 150–250 ms routinely, so a fixed cutoff's misfire band
//! is centred on ordinary intercontinental traffic rather than on an edge
//! case.

use std::collections::VecDeque;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use super::{ProbeControl, wall_now};

pub const CONNECT_TIMEOUT_S: f64 = 2.0;

/// Past the connect timeout by more than this, a completed handshake was
/// measured across a freeze of this thread rather than a network round trip.
pub const FREEZE_SLACK_MS: f64 = 500.0;

/// One initial RTO, with slop for timer granularity and scheduling, and a
/// long way above any plausible path jitter.
pub const RETRANSMIT_MARGIN_MS: f64 = 900.0;

/// The window the baseline is taken over, and the number of replies it
/// needs before it is trusted.
///
/// Both are deliberately the bench's own ranking window and sample floor
/// rather than numbers of their own, so "recent" means one thing across the
/// daemon. `the_window_matches_what_the_bench_ranks_on` asserts the
/// relationship by name: aliasing makes drift impossible today, and the
/// test is what catches someone replacing an alias with a literal.
pub const RETRANSMIT_WINDOW_S: f64 = crate::bench::WINDOW_S;
pub const RETRANSMIT_MIN_SAMPLES: usize = crate::bench::MIN_SAMPLES;

/// A memory bound on the deque, not the window. The 300 s is the window;
/// this only stops an instrument at an absurd cadence growing without
/// limit.
const RECENT_CAP: usize = 1024;

/// Number of recent handshakes inside [`RETRANSMIT_WINDOW_S`] checked before
/// re-baselining after a sustained RTT step change (2026-12-05: a review
/// found the classifier latched into 100 % "loss" for about five minutes
/// after such a step).
///
/// With independent SYN loss probability `p` (and `CONNECT_TIMEOUT_S = 2.0 s`
/// allowing one initial-RTO rescue at ~1 s before timing out), a handshake is:
/// - clean first-SYN reply with probability `1 - p`,
/// - single-SYN rescue (`Retransmit`) with probability `p(1 - p) <= 1/4`
///   (maximized at `p = 0.50`, where `p(1 - p) = 0.25`),
/// - double-SYN loss (`Timeout`) with probability `p^2` (`0.25` at `p = 0.50`).
///
/// Requiring `retx * 3 >= K * 2` (>= two thirds rescued, i.e. `>= 20` of `30`)
/// AND `timeouts * 10 <= K` (<= 10 % timed out, i.e. `<= 3`) over
/// **non-overlapping** windows of `K = 30` handshakes inside
/// [`RETRANSMIT_WINDOW_S`] (when a full window does not fire, `attempts` is
/// cleared so consecutive decisions never share attempts; 2026-12-06). All
/// figures below assume independent SYN loss:
/// - exact multinomial `P(retx >= 20, timeouts <= 3)` for a single 30-attempt
///   window is at most `1.16e-6` over all `p in [0, 1]` (peaking at
///   `p ≈ 0.466`, ~298 days at 1 Hz sustained; `8.86e-8` at `p = 0.30`,
///   `2.73e-7` at `p = 0.34`, `6.97e-10` at `p = 0.20`); factoring in that
///   re-baselining runs only when the 30th attempt is `Retransmit`
///   (`retx / 30`), at most `7.84e-7` per window (~443 days at 1 Hz);
/// - a real step change fires in its first 30-attempt window (with 10 %
///   genuine loss at the new level where only double loss times out,
///   `P(timeouts <= 3) = 0.9998`; if a single SYN loss at the new level
///   exceeds `CONNECT_TIMEOUT_S`, `0.647` per window). From the worst phase
///   (11 replies + 19 retransmits cleared, then 30 fresh retransmits), a
///   clean step change fires on the 49th post-step attempt (`<= 60`), and
///   `K = 30` fits inside the 300 s window at every probe cadence up to 10 s.
pub const REBASELINE_ATTEMPTS: usize = 30;
const REBASELINE_MIN_RETX_NUM: usize = 2;
const REBASELINE_MIN_RETX_DENOM: usize = 3;
const REBASELINE_MAX_TIMEOUT_DENOM: usize = 10;

#[derive(Debug, Clone, Copy)]
enum Attempt {
    Reply,
    Retransmit(f64),
    Timeout,
}

/// What a completed handshake actually was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// A round trip. Recorded as latency and remembered as baseline.
    Reply,
    /// A packet the kernel had to send twice. Recorded as loss.
    Retransmit,
    /// Past the floor with no baseline to judge it against. Recorded as
    /// **neither**: inventing a loss and publishing a suspect latency are
    /// both claims, and this repository scores `None` rather than invent.
    Unknown,
}

/// The per-instrument baseline the classifier judges against.
///
/// Its own deque, never the merged series: a merged series pools several
/// instruments and so cannot answer "what does THIS path usually do", which
/// is the only question here. It holds `(t, rtt)` rather than bare RTTs
/// because a benched instrument probes at a fraction of the rate — a bare
/// count would silently change what "recent" means.
#[derive(Debug, Default)]
pub struct Retransmits {
    recent: VecDeque<(f64, f64)>,
    /// Last [`REBASELINE_ATTEMPTS`] handshake outcomes inside
    /// [`RETRANSMIT_WINDOW_S`] for step-change re-baselining (2026-12-05).
    attempts: VecDeque<(f64, Attempt)>,
    retransmits: u64,
    unclassified: u64,
}

impl Retransmits {
    pub fn new() -> Retransmits {
        Retransmits::default()
    }

    /// Handshakes reclassified as loss, and samples that arrived before
    /// there was a baseline to judge them by.
    ///
    /// Internal to the probe on purpose. The moment either reaches the wire
    /// it needs a migration and a place on the device page (a measurement
    /// that reaches the wire reaches a person, or says why not), so that is a
    /// deliberate step and not a side effect of this one.
    pub fn retransmits(&self) -> u64 {
        self.retransmits
    }
    pub fn unclassified(&self) -> u64 {
        self.unclassified
    }

    /// The median of the replies still inside the window, or `None` while
    /// there are fewer than [`RETRANSMIT_MIN_SAMPLES`] of them.
    ///
    /// The median of an even count is the mean of the middle two, matching
    /// `statistics.median` in the reference.
    pub fn baseline_ms(&self, now: f64) -> Option<f64> {
        let mut inside: Vec<f64> = self
            .recent
            .iter()
            .filter(|(t, _)| now - *t <= RETRANSMIT_WINDOW_S)
            .map(|(_, rtt)| *rtt)
            .collect();
        if inside.len() < RETRANSMIT_MIN_SAMPLES {
            return None;
        }
        inside.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let n = inside.len();
        Some(if n % 2 == 1 {
            inside[n / 2]
        } else {
            (inside[n / 2 - 1] + inside[n / 2]) / 2.0
        })
    }

    /// What this handshake was, without recording anything.
    pub fn classify(&self, now: f64, rtt_ms: f64) -> Verdict {
        // Below the floor we never even consult the baseline. On a slow
        // path `baseline + margin` is large, and an ordinary sample must
        // not be dragged through that comparison.
        if rtt_ms < RETRANSMIT_MARGIN_MS {
            return Verdict::Reply;
        }
        let Some(baseline) = self.baseline_ms(now) else {
            return Verdict::Unknown;
        };
        if rtt_ms >= baseline + RETRANSMIT_MARGIN_MS {
            Verdict::Retransmit
        } else {
            Verdict::Reply
        }
    }

    /// Classify a handshake and do the bookkeeping it implies.
    ///
    /// The asymmetry between the two non-reply verdicts is load-bearing and
    /// easy to get backwards:
    ///
    /// - `Unknown` **does** feed the deque. Without it a link whose real
    ///   RTT is past the floor has every sample land unclassified, the
    ///   deque never reaches [`RETRANSMIT_MIN_SAMPLES`], the baseline never
    ///   forms, and the instrument is silent and unrankable for ever — the
    ///   bench cannot seat it or declare it dead because its count never
    ///   moves. Reproduced in the reference before it was fixed: 40
    ///   handshakes at 1200 ms, all unknown, deque empty.
    /// - `Retransmit` does **not**. Feeding those back raises the very
    ///   threshold that caught them, and the rule quietly stops firing
    ///   exactly where it is needed.
    pub fn observe(&mut self, now: f64, rtt_ms: f64) -> Verdict {
        let verdict = self.classify(now, rtt_ms);
        match verdict {
            Verdict::Reply => {
                self.remember(now, rtt_ms);
                self.record_attempt(now, Attempt::Reply);
                self.retire_full_window();
                Verdict::Reply
            }
            Verdict::Unknown => {
                self.unclassified = self.unclassified.saturating_add(1);
                self.remember(now, rtt_ms);
                self.record_attempt(now, Attempt::Reply);
                self.retire_full_window();
                Verdict::Unknown
            }
            Verdict::Retransmit => {
                self.record_attempt(now, Attempt::Retransmit(rtt_ms));
                if self.try_rebaseline(now) {
                    return Verdict::Reply;
                }
                self.retransmits = self.retransmits.saturating_add(1);
                Verdict::Retransmit
            }
        }
    }

    /// Record a connect attempt that reached the wire and timed out or failed
    /// without completing, so step-change re-baselining distinguishes a true
    /// RTT jump (few timeouts) from heavy SYN loss (`p^2` timeouts).
    pub fn observe_timeout(&mut self, now: f64) {
        self.record_attempt(now, Attempt::Timeout);
        self.retire_full_window();
    }

    /// Retire a full window that did not re-baseline so consecutive decisions
    /// are disjoint (non-overlapping) and never share attempts (2026-12-06).
    fn retire_full_window(&mut self) {
        if self.attempts.len() >= REBASELINE_ATTEMPTS {
            self.attempts.clear();
        }
    }

    fn record_attempt(&mut self, t: f64, a: Attempt) {
        self.attempts.push_back((t, a));
        while self
            .attempts
            .front()
            .is_some_and(|(front, _)| t - *front > RETRANSMIT_WINDOW_S)
        {
            self.attempts.pop_front();
        }
        while self.attempts.len() > REBASELINE_ATTEMPTS {
            self.attempts.pop_front();
        }
    }

    fn try_rebaseline(&mut self, now: f64) -> bool {
        let k = self.attempts.len();
        if k < REBASELINE_ATTEMPTS {
            return false;
        }
        let mut retx = 0usize;
        let mut timeouts = 0usize;
        for &(_, a) in &self.attempts {
            match a {
                Attempt::Retransmit(_) => retx += 1,
                Attempt::Timeout => timeouts += 1,
                Attempt::Reply => {}
            }
        }
        if retx * REBASELINE_MIN_RETX_DENOM < k * REBASELINE_MIN_RETX_NUM
            || timeouts * REBASELINE_MAX_TIMEOUT_DENOM > k
        {
            // Non-overlapping windows: discard this failed full window so the
            // next decision uses `REBASELINE_ATTEMPTS` fresh attempts.
            self.attempts.clear();
            return false;
        }
        // Replace the stale baseline with the new level's samples (`retx >= 20`
        // satisfies `RETRANSMIT_MIN_SAMPLES`) and reset the attempt window.
        let promoted: Vec<(f64, f64)> = self
            .attempts
            .drain(..)
            .filter_map(|(t, a)| match a {
                Attempt::Retransmit(rtt) => Some((t, rtt)),
                _ => None,
            })
            .collect();
        self.recent.clear();
        for (t, rtt) in promoted {
            self.remember(t, rtt);
        }
        self.record_attempt(now, Attempt::Reply);
        true
    }

    fn remember(&mut self, t: f64, rtt_ms: f64) {
        self.recent.push_back((t, rtt_ms));
        while self
            .recent
            .front()
            .is_some_and(|(front, _)| t - *front > RETRANSMIT_WINDOW_S)
        {
            self.recent.pop_front();
        }
        while self.recent.len() > RECENT_CAP {
            self.recent.pop_front();
        }
    }
}

pub fn run(target: &str, port: u16, control: ProbeControl) {
    // One baseline per instrument, living as long as the probe thread.
    let mut seen = Retransmits::new();
    while !control.stopped() {
        let t0 = Instant::now();
        once(target, port, &control, &mut seen);
        let interval = control.interval();
        let elapsed = t0.elapsed().as_secs_f64();
        control.sleep(Duration::from_secs_f64(f64::max(0.0, interval - elapsed)));
    }
}

/// What one handshake attempt came to, before the retransmit rule.
#[derive(Debug, Clone, PartialEq)]
pub enum Handshake {
    /// The name did not resolve. Nothing was put on the wire, so it is a
    /// refusal, not a loss (2026-09-13, `design/unwatched-time.md`).
    Unresolved,
    /// This machine refused the connect before a SYN left it: no route, no
    /// usable source address, the network down, a firewall. The operating
    /// system's words for it. Recorded as a refusal, never as a loss.
    Refused(String),
    /// A SYN went out and the connect failed or timed out: a loss.
    Failed,
    /// The handshake completed in this many milliseconds, **resolution not
    /// included**.
    Completed(f64),
}

/// How soon a "no route to host" must come back to be this machine's own
/// refusal rather than a router's reply. A synchronous refusal returns in
/// microseconds; an ICMP host-unreachable from anywhere past the first hop
/// takes a round trip.
pub const REFUSED_FAST_MS: f64 = 20.0;

/// Whether a failed connect never reached the wire.
///
/// Unreachable, down, no source address and permission (a firewall, a
/// sandbox) are the kernel refusing the connect outright: on Linux and macOS
/// `connect()` fails synchronously with ENETUNREACH / ENETDOWN /
/// EADDRNOTAVAIL / EACCES / EPERM when there is no route or address, and on
/// Windows the WSA equivalents map to the same `ErrorKind`s. "No route to
/// host" is what macOS says when the network went away, and it is also
/// what a router may answer; it counts only when it came back faster than
/// any round trip. Everything else — a timeout, a reset, a refused port —
/// is the network answering and stays a loss.
pub fn never_reached_the_wire(e: &std::io::Error, elapsed_ms: f64) -> bool {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NetworkUnreachable | K::NetworkDown | K::AddrNotAvailable | K::PermissionDenied => true,
        K::HostUnreachable => elapsed_ms < REFUSED_FAST_MS,
        _ => false,
    }
}

/// Resolve, then time the connect alone.
///
/// The reference resolves inside `socket.create_connection` and so starts
/// its clock before the lookup; this port did the same until 2026-09-13
/// (`design/dns.md`). A resolver cache miss then read as
/// handshake latency, a DNS delay published under the internet leg. The
/// daemon hands this function the vetted IP literal, which never touches
/// the resolver, so no published figure carried it; a name passed here, by any
/// caller, now cannot either. The name is still resolved on every sample,
/// so a target that moves is followed; one that stops resolving put nothing
/// on the wire and is [`Handshake::Unresolved`]. `now_ms` is a monotonic
/// clock in milliseconds, injected so the exclusion is tested without a
/// network or a sleep.
pub fn handshake(
    target: &str,
    port: u16,
    resolve: &dyn Fn(&str, u16) -> Option<SocketAddr>,
    connect: &dyn Fn(&SocketAddr) -> std::io::Result<()>,
    now_ms: &dyn Fn() -> f64,
) -> Handshake {
    let Some(addr) = resolve(target, port) else {
        return Handshake::Unresolved;
    };
    let t0 = now_ms();
    match connect(&addr) {
        Ok(()) => Handshake::Completed(now_ms() - t0),
        Err(e) if never_reached_the_wire(&e, now_ms() - t0) => Handshake::Refused(e.to_string()),
        Err(_) => Handshake::Failed,
    }
}

fn once(target: &str, port: u16, control: &ProbeControl, seen: &mut Retransmits) {
    let started = wall_now();
    let origin = Instant::now();
    let resolve = |host: &str, port: u16| -> Option<SocketAddr> {
        (host, port)
            .to_socket_addrs()
            .ok()
            .and_then(|mut it| it.next())
    };
    let connect = |addr: &SocketAddr| -> std::io::Result<()> {
        TcpStream::connect_timeout(addr, Duration::from_secs_f64(CONNECT_TIMEOUT_S)).map(drop)
    };
    let now_ms = || origin.elapsed().as_secs_f64() * 1000.0;
    match handshake(target, port, &resolve, &connect, &now_ms) {
        // Nothing left this machine: no sample, and the instrument says it
        // cannot send (`ProbeControl::blocked`), as ICMP and QUIC already
        // do. A route that vanished used to read as the internet going
        // silent at 2 Hz, and with the router's own leg unknown the arbiter
        // opened "router answers, nothing past it does" about a machine
        // that had simply lost its Wi-Fi (2026-09-13).
        Handshake::Unresolved => {
            if control.refused(started, "the name did not resolve") {
                log::warn!("tcp probe to {target}:{port}: the name does not resolve; not a loss");
            }
        }
        Handshake::Refused(why) => {
            if control.refused(started, &why) {
                log::warn!(
                    "tcp probe to {target}:{port}: the connect was refused before it left this \
                     machine ({why}); the leg reads unknown, not lost"
                );
            }
        }
        Handshake::Failed => {
            control.transmitted();
            seen.observe_timeout(started);
            control.add(started, None);
        }
        Handshake::Completed(rtt) if rtt > CONNECT_TIMEOUT_S * 1000.0 + FREEZE_SLACK_MS => {
            // Longer than the connect was allowed to take: the thread was
            // frozen while the kernel finished the handshake, and the time
            // measured is the freeze (a stopped process, a paused VM). Not a
            // round trip and not a loss: nothing is recorded.
            control.transmitted();
            log::debug!("tcp probe to {target}:{port}: {rtt:.0} ms spans a freeze; dropped");
        }
        Handshake::Completed(rtt) => {
            control.transmitted();
            let rtt = crate::round::round_half_even(rtt, 2);
            match seen.observe(started, rtt) {
                Verdict::Reply => control.add(started, Some(rtt)),
                Verdict::Retransmit => control.add(started, None),
                // Neither. This shrinks the window's sample count, which
                // reaches the wire as `internet.count`: an operator's
                // figure rather than a subscriber's, but a wire-visible
                // effect of a probe-level change all the same.
                Verdict::Unknown => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fill a baseline: `n` replies at `rtt`, one second apart, ending at
    /// `now`.
    fn seeded(n: usize, rtt: f64, now: f64) -> Retransmits {
        let mut s = Retransmits::new();
        for i in 0..n {
            let t = now - (n - i) as f64;
            assert_eq!(s.observe(t, rtt), Verdict::Reply, "seeding at {rtt} ms");
        }
        s
    }

    #[test]
    fn a_rescued_handshake_on_a_fast_path_is_loss_not_latency() {
        // The episode that started this: p50 8.5 ms, samples at 1004–1046.
        let now = 1_000.0;
        let mut s = seeded(20, 8.5, now);
        assert_eq!(s.baseline_ms(now), Some(8.5));
        for rtt in [1004.0, 1035.0, 1045.92] {
            assert_eq!(s.observe(now, rtt), Verdict::Retransmit, "{rtt} ms");
        }
        assert_eq!(s.retransmits(), 3);
        // And the ordinary samples around them are untouched.
        assert_eq!(s.observe(now, 12.46), Verdict::Reply);
    }

    #[test]
    fn a_congestion_spike_on_a_distant_path_stays_a_measurement() {
        // The case a fixed 900 ms cutoff gets wrong, and the reason the
        // rule is relative. A genuine retransmit on a 150 ms path lands at
        // ~1150 ms; 1045 ms there is 895 ms of congestion, which is a fault
        // with a different owner and a different fix.
        let now = 1_000.0;
        let mut s = seeded(20, 150.0, now);
        assert_eq!(s.baseline_ms(now), Some(150.0));
        assert_eq!(
            s.observe(now, 1045.0),
            Verdict::Reply,
            "895 ms of delay is delay"
        );
        assert_eq!(s.retransmits(), 0);
        // A real retransmit on that same path still is one.
        assert_eq!(s.observe(now, 1150.0), Verdict::Retransmit);
    }

    #[test]
    fn a_satellite_link_is_never_reclassified_by_this_rule() {
        // p50 600 ms: the threshold is 1500 ms, so the 1045 ms sample that
        // is poison on a fast path is an ordinary reading here. This is the
        // guard against the fix flattering a bad line — loss costs the
        // model far less than a 1000 ms percentile, so reclassifying real
        // seconds would score a slow link BETTER than it is.
        let now = 1_000.0;
        let mut s = seeded(20, 600.0, now);
        assert_eq!(s.classify(now, 1045.0), Verdict::Reply);
        assert_eq!(s.classify(now, 1499.0), Verdict::Reply);
        assert_eq!(
            s.observe(now, 1500.0),
            Verdict::Retransmit,
            "one RTO above 600"
        );
    }

    #[test]
    fn a_slow_path_bootstraps_instead_of_going_silent() {
        // The hazard in the third verdict. If unclassified samples did not
        // feed the deque, a link whose real RTT is past the floor would
        // never accumulate a baseline: every sample unclassified, the
        // deque empty, the instrument silent and unrankable for ever
        // because its count never moves.
        let mut s = Retransmits::new();
        let mut t = 0.0;
        for _ in 0..RETRANSMIT_MIN_SAMPLES {
            t += 1.0;
            assert_eq!(s.observe(t, 1200.0), Verdict::Unknown);
        }
        assert_eq!(s.unclassified(), RETRANSMIT_MIN_SAMPLES as u64);
        // The baseline has formed from exactly those samples...
        assert_eq!(s.baseline_ms(t), Some(1200.0));
        // ...so the instrument starts reporting rather than staying mute.
        t += 1.0;
        assert_eq!(s.observe(t, 1200.0), Verdict::Reply);
        // And a genuine retransmit on that slow path is still caught.
        t += 1.0;
        assert_eq!(s.observe(t, 2100.0), Verdict::Retransmit);
    }

    #[test]
    fn retransmits_do_not_raise_the_bar_that_catches_them() {
        // The ratchet. Feeding reclassified samples back into the baseline
        // would lift the threshold on the instrument's own retransmits
        // until the rule stopped firing. Interleave them with fast replies at
        // the peak single-SYN rescue rate (1 in 4 = 25%, p(1-p) <= 1/4): fifty
        // retransmits never move the baseline (while an uninterrupted run of
        // >50% with few timeouts is a step change, tested below).
        let now = 1_000.0;
        let mut s = seeded(20, 8.5, now);
        let mut t = now;
        for i in 0..50 {
            for _ in 0..3 {
                assert_eq!(s.observe(t, 8.5), Verdict::Reply);
                t += 1.0;
            }
            assert_eq!(s.observe(t, 1035.0), Verdict::Retransmit, "{i}");
            t += 1.0;
        }
        assert_eq!(
            s.baseline_ms(t),
            Some(8.5),
            "the baseline is still the path, not the timer"
        );
    }

    #[test]
    fn the_baseline_window_is_a_duration_not_a_count() {
        // A benched instrument probes at a fraction of the rate, so a bare
        // count would silently change what "recent" means.
        let mut s = Retransmits::new();
        for i in 0..20 {
            s.observe(i as f64, 8.5);
        }
        assert_eq!(s.baseline_ms(19.0), Some(8.5));
        // Every one of those is now outside the window.
        let later = 19.0 + RETRANSMIT_WINDOW_S + 1.0;
        assert_eq!(
            s.baseline_ms(later),
            None,
            "nothing recent is nothing to judge by"
        );
        assert_eq!(
            s.classify(later, 1035.0),
            Verdict::Unknown,
            "and a sample past the floor with no baseline is neither"
        );
    }

    #[test]
    fn the_window_matches_what_the_bench_ranks_on() {
        // Deliberately equal, so "recent" means one thing across the
        // daemon. Aliased today, which makes drift impossible; this is what
        // catches someone replacing an alias with a literal.
        assert_eq!(RETRANSMIT_WINDOW_S, crate::bench::WINDOW_S);
        assert_eq!(RETRANSMIT_MIN_SAMPLES, crate::bench::MIN_SAMPLES);
    }

    #[test]
    fn the_floor_is_consulted_before_the_baseline_ever_is() {
        // Below the floor the baseline is not even read. On a slow path
        // `baseline + margin` is large and an ordinary sample must not be
        // dragged through that comparison.
        let s = Retransmits::new();
        assert_eq!(s.baseline_ms(0.0), None, "no baseline at all");
        assert_eq!(
            s.classify(0.0, 899.9),
            Verdict::Reply,
            "still a measurement"
        );
        assert_eq!(
            s.classify(0.0, 900.0),
            Verdict::Unknown,
            "at the floor, unjudgeable"
        );
    }

    #[test]
    fn a_baseline_needs_the_full_count_and_not_one_fewer() {
        let now = 1_000.0;
        let short = seeded(RETRANSMIT_MIN_SAMPLES - 1, 8.5, now);
        assert_eq!(short.baseline_ms(now), None);
        assert_eq!(
            short.classify(now, 1035.0),
            Verdict::Unknown,
            "no baseline, no verdict"
        );
        let full = seeded(RETRANSMIT_MIN_SAMPLES, 8.5, now);
        assert!(full.baseline_ms(now).is_some());
        assert_eq!(full.classify(now, 1035.0), Verdict::Retransmit);
    }

    #[test]
    fn the_deque_is_bounded_however_long_the_probe_runs() {
        let mut s = Retransmits::new();
        // A cadence absurd enough that the window alone would not bound it.
        for i in 0..(RECENT_CAP * 3) {
            s.observe(i as f64 / 1000.0, 8.5);
        }
        assert!(s.recent.len() <= RECENT_CAP, "{}", s.recent.len());
    }

    #[test]
    fn a_slow_name_lookup_is_never_counted_as_handshake_latency() {
        // A resolver cache miss that takes 480 ms, then an 8 ms handshake:
        // the sample is 8 ms. Before 2026-09-13 the clock started before the
        // lookup and this read 488 ms under the internet leg.
        use std::cell::Cell;
        let clock = Cell::new(1_000.0);
        let resolve = |_: &str, port: u16| {
            clock.set(clock.get() + 480.0);
            Some(SocketAddr::from(([203, 0, 113, 9], port)))
        };
        let connect = |_: &SocketAddr| {
            clock.set(clock.get() + 8.0);
            Ok(())
        };
        let now = || clock.get();
        assert_eq!(
            handshake("anchor.example", 443, &resolve, &connect, &now),
            Handshake::Completed(8.0)
        );
    }

    #[test]
    fn a_name_that_stops_resolving_never_connects() {
        use std::cell::Cell;
        let tried = Cell::new(false);
        let resolve = |_: &str, _: u16| None;
        let connect = |_: &SocketAddr| {
            tried.set(true);
            Ok(())
        };
        assert_eq!(
            handshake("gone.example", 443, &resolve, &connect, &|| 0.0),
            Handshake::Unresolved
        );
        assert!(!tried.get(), "nothing to connect to");
        let timed_out = |_: &SocketAddr| Err(std::io::Error::from(std::io::ErrorKind::TimedOut));
        let found = |_: &str, p: u16| Some(SocketAddr::from(([203, 0, 113, 9], p)));
        assert_eq!(
            handshake("anchor.example", 443, &found, &timed_out, &|| 0.0),
            Handshake::Failed
        );
    }

    /// The Wi-Fi going away while the agent is awake: the kernel refuses
    /// every connect at once with "Network is unreachable", and those used
    /// to be recorded as internet losses at 2 Hz (2026-09-13).
    #[test]
    fn a_connect_the_kernel_refuses_is_a_refusal_and_a_timeout_or_reset_is_a_loss() {
        use std::io::{Error, ErrorKind as K};
        let found = |_: &str, p: u16| Some(SocketAddr::from(([203, 0, 113, 9], p)));
        for kind in [
            K::NetworkUnreachable,
            K::NetworkDown,
            K::AddrNotAvailable,
            K::PermissionDenied,
        ] {
            let c = move |_: &SocketAddr| Err(Error::from(kind));
            assert!(
                matches!(
                    handshake("a.example", 443, &found, &c, &|| 0.0),
                    Handshake::Refused(_)
                ),
                "{kind:?}"
            );
        }
        for kind in [
            K::TimedOut,
            K::ConnectionRefused,
            K::ConnectionReset,
            K::WouldBlock,
        ] {
            let c = move |_: &SocketAddr| Err(Error::from(kind));
            assert_eq!(
                handshake("a.example", 443, &found, &c, &|| 0.0),
                Handshake::Failed,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn no_route_to_host_is_ours_only_when_it_came_back_faster_than_a_round_trip() {
        use std::cell::Cell;
        use std::io::{Error, ErrorKind as K};
        let found = |_: &str, p: u16| Some(SocketAddr::from(([203, 0, 113, 9], p)));
        let clock = Cell::new(0.0);
        let now = || clock.get();
        let fast = |_: &SocketAddr| {
            clock.set(clock.get() + 0.2);
            Err(Error::from(K::HostUnreachable))
        };
        assert!(matches!(
            handshake("a.example", 443, &found, &fast, &now),
            Handshake::Refused(_)
        ));
        let slow = |_: &SocketAddr| {
            clock.set(clock.get() + 45.0);
            Err(Error::from(K::HostUnreachable))
        };
        assert_eq!(
            handshake("a.example", 443, &found, &slow, &now),
            Handshake::Failed
        );
    }

    #[test]
    fn an_even_count_takes_the_mean_of_the_middle_two() {
        // `statistics.median` in the reference, matched so the two
        // runtimes cannot disagree about a baseline.
        let mut s = Retransmits::new();
        for (i, rtt) in [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 100.0]
            .iter()
            .enumerate()
        {
            s.observe(i as f64, *rtt);
        }
        assert_eq!(s.baseline_ms(7.0), Some(4.5));
    }

    #[test]
    fn a_step_change_to_1200_ms_rebaselines_while_syn_loss_never_does() {
        // 1. Real step change from 8.5 ms to 1200 ms: every handshake completes
        //    at ~1200 ms with no timeouts. Before Arch P0-2 the baseline stayed
        //    latched at 8.5 ms for the full 300 s window. `seeded(30, ...)`
        //    retired its full baseline window, so this fires in one 30-attempt
        //    window (index 29).
        let now = 1_000.0;
        let mut s = seeded(30, 8.5, now);
        let mut rebaselined_at = None;
        for i in 0..REBASELINE_ATTEMPTS {
            let t = now + i as f64;
            if s.observe(t, 1200.0) == Verdict::Reply {
                rebaselined_at = Some(i);
                break;
            }
        }
        assert_eq!(
            rebaselined_at,
            Some(REBASELINE_ATTEMPTS - 1),
            "step change to 1200 ms must re-baseline in one 30-attempt window (baseline {:?})",
            s.baseline_ms(now + REBASELINE_ATTEMPTS as f64)
        );
        let at = now + rebaselined_at.unwrap() as f64;
        assert_eq!(s.baseline_ms(at), Some(1200.0));
        // Further 1200 ms samples are replies, while a genuine retransmit on
        // the new slow path (+900 ms) is still caught.
        assert_eq!(s.observe(at + 1.0, 1205.0), Verdict::Reply);
        assert_eq!(s.observe(at + 2.0, 2105.0), Verdict::Retransmit);

        // 2. Step change with occasional (<= 10%) timeouts still re-baselines.
        let mut s_lossy = seeded(30, 8.5, now);
        let mut rebaselined = false;
        for i in 0..REBASELINE_ATTEMPTS {
            let t = now + i as f64;
            if i % 15 == 5 {
                s_lossy.observe_timeout(t);
            } else if s_lossy.observe(t, 1200.0) == Verdict::Reply {
                rebaselined = true;
                break;
            }
        }
        assert!(
            rebaselined,
            "step change with mild timeouts must re-baseline in one window"
        );

        // 3. Even >= 2/3 rescued samples NEVER re-baseline when accompanied by
        //    heavy timeouts (> 10%): that is loss, not a step change.
        let mut heavy = seeded(30, 8.5, now);
        for i in 0..60 {
            let t = now + i as f64;
            if i % 5 == 0 {
                heavy.observe_timeout(t); // 20% timeouts
            } else {
                assert_eq!(
                    heavy.observe(t, 1008.5),
                    Verdict::Retransmit,
                    "high-timeout stream re-baselined at {i}"
                );
            }
        }
        assert_eq!(heavy.baseline_ms(now + 60.0), Some(8.5));

        // 4. Deterministic 30% and 47% (worst-case peak false-rebaseline rate)
        //    independent SYN-loss streams over 1,800 handshakes (30 min at
        //    1 Hz): neither ever re-baselines.
        for (loss_permille, label, seed) in [
            (300u64, "30%", 0x9e37_79b9_7f4a_7c15u64),
            (470u64, "47%", 0xd1b5_4a32_d192_ed03u64),
        ] {
            let mut lossy = seeded(30, 8.5, now);
            let mut state = seed;
            let mut next_u = || {
                state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = state;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                (z ^ (z >> 31)) % 1000
            };
            let (mut clean, mut rescued, mut timeouts) = (0usize, 0usize, 0usize);
            for i in 0..1_800 {
                let t = now + i as f64;
                let syn1_lost = next_u() < loss_permille;
                if !syn1_lost {
                    clean += 1;
                    assert_eq!(lossy.observe(t, 8.5), Verdict::Reply);
                } else if next_u() < loss_permille {
                    timeouts += 1;
                    lossy.observe_timeout(t);
                } else {
                    rescued += 1;
                    assert_eq!(
                        lossy.observe(t, 1008.5),
                        Verdict::Retransmit,
                        "{label} SYN loss falsely re-baselined at handshake {i}"
                    );
                }
            }
            assert!(
                clean > 800 && rescued > 300 && timeouts > 100,
                "{label} counts: clean={clean} rescued={rescued} timeouts={timeouts}"
            );
            assert_eq!(lossy.baseline_ms(now + 1_800.0), Some(8.5));
        }
    }

    #[test]
    fn a_failed_full_window_is_not_reused_for_the_next_attempt() {
        let now = 1_000.0;
        // 11 replies + 19 retransmits fills a 30-attempt window without
        // reaching two thirds (19/30 < 20/30). With non-overlapping windows
        // that failed window is discarded, so the 31st attempt alone cannot
        // tip it to 20/30; re-baselining waits for 30 fresh attempts (49th
        // post-step attempt, within 60).
        let mut s = seeded(11, 8.5, now);
        for i in 0..19 {
            assert_eq!(
                s.observe(now + i as f64, 1200.0),
                Verdict::Retransmit,
                "attempt {} inside first window must not fire at < 20/30",
                12 + i
            );
        }
        assert_eq!(
            s.observe(now + 19.0, 1200.0),
            Verdict::Retransmit,
            "31st attempt must not reuse the failed full window"
        );
        assert_eq!(s.baseline_ms(now + 19.0), Some(8.5));

        let mut fired_at = None;
        for i in 20..60 {
            if s.observe(now + i as f64, 1200.0) == Verdict::Reply {
                fired_at = Some(i);
                break;
            }
        }
        assert_eq!(
            fired_at,
            Some(48),
            "expected re-baseline after 30 fresh attempts"
        );
        assert_eq!(s.baseline_ms(now + 48.0), Some(1200.0));

        // Exactly 20/30 rescued (10 replies + 20 retransmits, 0 timeouts) DOES
        // re-baseline on the 30th attempt.
        let mut exact = seeded(10, 8.5, now);
        for i in 0..19 {
            assert_eq!(exact.observe(now + i as f64, 1200.0), Verdict::Retransmit);
        }
        assert_eq!(
            exact.observe(now + 19.0, 1200.0),
            Verdict::Reply,
            "20/30 rescued must re-baseline on the 30th attempt"
        );
        assert_eq!(exact.baseline_ms(now + 19.0), Some(1200.0));

        // Same when the 30th attempt of the failed window is a Reply rather
        // than a Retransmit: attempt 31 (Retransmit) must not slide out an
        // earlier Reply and fire on an overlapping window.
        let mut end_reply = seeded(10, 8.5, now);
        for i in 0..19 {
            assert_eq!(
                end_reply.observe(now + i as f64, 1200.0),
                Verdict::Retransmit
            );
        }
        assert_eq!(end_reply.observe(now + 19.0, 8.5), Verdict::Reply);
        assert_eq!(
            end_reply.observe(now + 20.0, 1200.0),
            Verdict::Retransmit,
            "31st attempt must not reuse a failed window that ended in Reply"
        );
        assert_eq!(end_reply.baseline_ms(now + 20.0), Some(8.5));

        // And when the 30th attempt is a Timeout.
        let mut end_timeout = seeded(10, 8.5, now);
        for i in 0..19 {
            assert_eq!(
                end_timeout.observe(now + i as f64, 1200.0),
                Verdict::Retransmit
            );
        }
        end_timeout.observe_timeout(now + 19.0);
        assert_eq!(
            end_timeout.observe(now + 20.0, 1200.0),
            Verdict::Retransmit,
            "31st attempt must not reuse a failed window that ended in Timeout"
        );
        assert_eq!(end_timeout.baseline_ms(now + 20.0), Some(8.5));
    }
}
