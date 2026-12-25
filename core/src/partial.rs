//! Part of the internet not answering (`part-unreachable`, 2026-11-15).
//!
//! The scored internet leg asks two networks, Cloudflare's and Google's,
//! and the agent also asks a far target of the service's operator and
//! sends its uploads to the service. When every destination of one of
//! those networks stops answering while another answers, the line is up
//! and part of the internet is not: the merged loss went to a half, the
//! tray blamed the leg past the router for it, and once the bench had
//! seated around the silent network every surface said "fine". This
//! module is the rule, pure: which destinations are one group, when a
//! group has failed, and when the state holds. It reads only figures the
//! agent already holds; it asks nothing.
//!
//! * **Groups** (`group_of`): by the configured target, through a small
//!   table of the hosts and addresses the served configurations use; a far
//!   target by its key, as the sink names it (`probeconfig.FarKeyPrefix`);
//!   a target the table does not know is a group of its own, never
//!   compared. Seated, benched and observed instruments all count; the ISP
//!   edge is not the internet and is never passed here, nor a lookup
//!   instrument, which asks a resolver rather than a network.
//! * **Failed** (`Destination::failed`): not answered for
//!   [`FAILED_FOR_S`], asked at least [`ASKED_AT_LEAST`] times in it; a
//!   destination asked once a minute (an `http` instrument, the upload)
//!   after [`FAILURES_IN_A_ROW`] failures in a row. A name that did not
//!   resolve was not asked: every instrument connects to the address vetted
//!   at its last rebuild, so a resolver failing then leaves it unstarted
//!   and with no samples, and an upload whose name did not resolve is
//!   [`Reach::NotAsked`].
//! * **Armed per network**: a destination counts only once it has answered
//!   on this network since the agent joined it, as `dns-failing` is armed.
//!   A move, a sleep or a pause starts again.
//! * **Begins** when all of Cloudflare's or all of Google's destinations
//!   have failed while the other's answer, or when the upload and the far
//!   target have both failed while a scored destination answers. Never on
//!   the far target or the upload alone: a host of ours that is down is our
//!   fault, not the internet's. Never while the caller says the state is
//!   excluded (an outage, no network, a sign-in page, this computer
//!   refusing the internet's probes, names failing): those keep their own
//!   words. Not inside the wake window.
//! * **Ends** when the failed group answers again, when the other network
//!   goes silent too (that is the whole internet, the outage's to say),
//!   when an exclusion begins, or at a seam where watching stopped.

use std::collections::HashSet;

use crate::bench::Kind;
use crate::probe::http;
use crate::series::{SINCE_FUTURE_S, Sample};
use crate::wire::WireError;

/// How long every destination of a group goes unanswered before the group
/// has failed: the design's minute, which four weeks of late uploads on
/// the three sinks set.
pub const FAILED_FOR_S: f64 = 60.0;
/// The fewest times a destination must have been asked in that minute for
/// its silence to count: the lookup watch's three, past the one or two a
/// blip takes (`probe::dns::FAILING_MIN_LOSSES`).
pub const ASKED_AT_LEAST: usize = crate::probe::dns::FAILING_MIN_LOSSES;
/// Failures in a row before a destination asked once a minute has failed:
/// one lost probe is never an event, at any cadence
/// (`leg::MIN_LOST_SAMPLES`).
pub const FAILURES_IN_A_ROW: usize = crate::leg::MIN_LOST_SAMPLES;
/// How old the newest request of a destination asked once a minute may be
/// for it to say anything now: two intervals and one request's deadlines
/// (the connect and two reads), as the lookup watch's staleness is two
/// intervals and a deadline.
pub const SPARSE_STALE_S: f64 = FAILURES_IN_A_ROW as f64 * http::HTTP_PROBE_INTERVAL_S
    + http::CONNECT_TIMEOUT.as_secs_f64()
    + 2.0 * http::IO_TIMEOUT.as_secs_f64();

/// Whose network a destination is on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    /// Cloudflare's: its resolver's two addresses, and the name its trace
    /// page is asked by.
    Cloudflare,
    /// Google's: its resolver, by name and by address.
    Google,
    /// A far target: a host of the service's operator outside the large
    /// content networks.
    Far,
    /// A target the table does not know: a group of its own, by its
    /// target, never one of the two compared.
    Other(String),
}

/// The served configurations' hosts and addresses on Cloudflare's network
/// (`sink/internal/probeconfig`: `Default` and `Household`). Declared
/// destinations already (`probe/EGRESS.md`); nothing here is contacted.
const CLOUDFLARE: [&str; 3] = ["1.1.1.1", "1.0.0.1", "one.one.one.one"];
/// And on Google's.
const GOOGLE: [&str; 2] = ["dns.google", "8.8.8.8"];
/// How the sink names a far target's instrument: a connection
/// (`http-far-<name>`) since 2026-10-17, an echo (`icmp-far-<name>`)
/// before.
const FAR_KEY_PREFIXES: [&str; 2] = ["http-far-", "icmp-far-"];

/// The group an internet instrument's destination is in, or `None` for one
/// that asks a resolver rather than a network (`dns`, `dns-common`).
pub fn group_of(key: &str, kind: Kind, target: &str) -> Option<Group> {
    if kind.unaddressed() {
        return None;
    }
    if FAR_KEY_PREFIXES.iter().any(|p| key.starts_with(p)) {
        return Some(Group::Far);
    }
    let t = target.trim().trim_end_matches('.').to_ascii_lowercase();
    Some(if CLOUDFLARE.contains(&t.as_str()) {
        Group::Cloudflare
    } else if GOOGLE.contains(&t.as_str()) {
        Group::Google
    } else {
        Group::Other(t)
    })
}

/// What one destination's newest samples say: how often it was asked in
/// the last [`FAILED_FOR_S`] and whether it answered, and its newest
/// [`FAILURES_IN_A_ROW`] samples, newest first, as (sent, answered).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tally {
    pub asked: usize,
    pub answered: bool,
    pub newest: [Option<(f64, bool)>; FAILURES_IN_A_ROW],
}

impl Tally {
    /// From a series' samples newest first. The walk stops at the window's
    /// start once the newest few are read, so it reads a minute of samples
    /// and never copies them; a sample stamped in the future of `now` (a
    /// clock set back) is not read, as [`crate::series::Series::since`]
    /// does not read it.
    pub fn of<'a>(newest_first: impl Iterator<Item = &'a Sample>, now: f64) -> Tally {
        let from = now - FAILED_FOR_S;
        let ceiling = now + SINCE_FUTURE_S;
        let mut t = Tally::default();
        let mut kept = 0;
        for s in newest_first {
            if s.t > ceiling {
                continue;
            }
            if kept < FAILURES_IN_A_ROW {
                t.newest[kept] = Some((s.t, s.rtt.is_some()));
                kept += 1;
            }
            if s.t < from {
                if kept == FAILURES_IN_A_ROW {
                    break;
                }
                continue;
            }
            t.asked += 1;
            t.answered |= s.rtt.is_some();
        }
        t
    }
}

/// One destination the agent asks, as the rule reads it.
#[derive(Clone, Debug)]
pub struct Destination<'a> {
    /// The instrument's key: what is armed.
    pub key: &'a str,
    pub group: Group,
    /// Asked once a minute (an `http` instrument): judged by its newest
    /// requests rather than by a minute's count.
    pub sparse: bool,
    /// Seated or benched, not observed: a destination the internet leg is
    /// scored from.
    pub scored: bool,
    pub tally: Tally,
}

impl Destination<'_> {
    fn fresh(&self, now: f64) -> bool {
        self.tally.newest[0].is_some_and(|(t, _)| now - t <= SPARSE_STALE_S)
    }

    /// It answered just now.
    pub fn answering(&self, now: f64) -> bool {
        if self.sparse {
            self.fresh(now) && self.tally.newest[0].is_some_and(|(_, a)| a)
        } else {
            self.tally.answered
        }
    }

    /// It has failed: asked and never answered for a minute, or, asked
    /// once a minute, its newest requests all failed.
    pub fn failed(&self, now: f64) -> bool {
        if self.sparse {
            self.fresh(now) && self.tally.newest.iter().all(|n| n.is_some_and(|(_, a)| !a))
        } else {
            self.tally.asked >= ASKED_AT_LEAST && !self.tally.answered
        }
    }

    /// An answer is among what was read: what arms it on this network.
    fn heard(&self) -> bool {
        self.tally.answered || self.tally.newest.iter().flatten().any(|(_, a)| *a)
    }
}

/// What one upload says about reaching the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The service answered: any HTTP answer, a refusal or an error
    /// included, is the service reached.
    Answered,
    /// Nothing answered: a timeout, a refused or reset connection.
    NoAnswer,
    /// Nothing was asked, or what happened is not known: the service's
    /// name did not resolve, the send never left this computer, a TLS
    /// failure, a call abandoned. Neither a failure nor an answer.
    NotAsked,
}

/// A failed upload's reach. The client's transport error is the only text
/// the agent has for it (`WireError::Network`, the HTTP client's words),
/// so it is read for the few words a failure to reach the service is
/// written in, a lookup's words first: a name that did not resolve was not
/// asked. Every other error is an HTTP answer.
pub fn upload_reach(e: &WireError) -> Reach {
    let WireError::Network(why) = e else {
        return Reach::Answered;
    };
    let why = why.to_ascii_lowercase();
    // A lookup that failed, in each platform's words: the HTTP client's
    // own, Linux's and macOS's `getaddrinfo`, and Windows' WSA codes.
    const LOOKUP: [&str; 10] = [
        "host not found",
        "lookup address",
        "name resolution",
        "name or service not known",
        "nodename nor servname",
        "no such host",
        "os error 11001",
        "os error 11002",
        "os error 11003",
        "os error 11004",
    ];
    if LOOKUP.iter().any(|w| why.contains(w)) {
        return Reach::NotAsked;
    }
    // A request that left and met nothing, or a connection the far end or
    // a box on the way refused or cut: Linux's and macOS's words, and
    // Windows' (timed out 10060, refused 10061, reset 10054, aborted 10053).
    const NO_ANSWER: [&str; 11] = [
        "timeout",
        "timed out",
        "refused",
        "reset",
        "connection failed",
        "broken pipe",
        "aborted",
        "forcibly closed",
        "did not properly respond",
        "os error 10053",
        "os error 10054",
    ];
    if NO_ANSWER.iter().any(|w| why.contains(w)) {
        return Reach::NoAnswer;
    }
    Reach::NotAsked
}

/// Which part did not answer: for the agent's own log only. The wire's
/// detail names no host, address or company.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Which {
    Cloudflare,
    Google,
    /// The service's own and the far target, both of the operator's.
    Ours,
}

impl Which {
    pub fn as_str(self) -> &'static str {
        match self {
            Which::Cloudflare => "Cloudflare's network",
            Which::Google => "Google's network",
            Which::Ours => "the service and the far target",
        }
    }
}

/// An edge of the interval, at the time it belongs to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PartChange {
    Open { at: f64, which: Which },
    Close(f64),
}

/// What a group says now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// Nothing of it has answered on this network: it says nothing.
    Unarmed,
    Answering,
    Failed,
    /// Neither: asked too little to say, or some failed and some not.
    Unsettled,
}

/// The upload's run on this network.
#[derive(Clone, Copy, Debug, Default)]
struct UploadRun {
    armed: bool,
    answered: bool,
    failures: usize,
}

/// The rule's memory: what has answered on this network, the upload's
/// run, and the open interval.
#[derive(Debug, Default)]
pub struct PartWatch {
    network: Option<String>,
    armed: HashSet<String>,
    upload: UploadRun,
    /// The last moment the state could not have held: an exclusion, a
    /// move, a seam. An interval is never dated before it.
    floor: Option<f64>,
    open: Option<(f64, Which)>,
}

impl PartWatch {
    pub fn new() -> PartWatch {
        PartWatch::default()
    }

    /// When the open interval began, or `None`.
    pub fn since(&self) -> Option<f64> {
        self.open.map(|(at, _)| at)
    }

    /// Which part the open interval is about.
    pub fn which(&self) -> Option<Which> {
        self.open.map(|(_, w)| w)
    }

    /// Joined `network`: what answered elsewhere says nothing here.
    fn join(&mut self, network: Option<&str>, at: f64) {
        self.network = network.map(str::to_string);
        self.armed.clear();
        self.upload = UploadRun::default();
        self.floor = Some(at);
    }

    /// One upload's outcome, on `network`.
    pub fn note_upload(&mut self, network: Option<&str>, reach: Reach, at: f64) {
        if network != self.network.as_deref() {
            self.join(network, at);
        }
        match reach {
            Reach::Answered => {
                self.upload = UploadRun {
                    armed: true,
                    answered: true,
                    failures: 0,
                }
            }
            Reach::NoAnswer => {
                self.upload.answered = false;
                self.upload.failures += 1;
            }
            // Asked nothing: the run neither grows nor ends.
            Reach::NotAsked => {}
        }
    }

    fn state(&self, group: &Group, dests: &[Destination<'_>], now: f64) -> State {
        let mut armed = false;
        let mut all_failed = true;
        for d in dests.iter().filter(|d| &d.group == group) {
            if d.answering(now) {
                return State::Answering;
            }
            if !self.armed.contains(d.key) {
                continue;
            }
            armed = true;
            all_failed &= d.failed(now);
        }
        match (armed, all_failed) {
            (false, _) => State::Unarmed,
            (true, true) => State::Failed,
            (true, false) => State::Unsettled,
        }
    }

    fn upload_state(&self) -> State {
        let u = &self.upload;
        if !u.armed {
            State::Unarmed
        } else if u.answered {
            State::Answering
        } else if u.failures >= FAILURES_IN_A_ROW {
            State::Failed
        } else {
            State::Unsettled
        }
    }

    /// Whether a scored destination answers, and whether every scored one
    /// that has answered here has failed.
    fn scored(&self, dests: &[Destination<'_>], now: f64) -> (bool, bool) {
        let scored = || dests.iter().filter(|d| d.scored);
        let answering = scored().any(|d| d.answering(now));
        let mut armed = scored().filter(|d| self.armed.contains(d.key)).peekable();
        let silent = armed.peek().is_some() && armed.all(|d| d.failed(now));
        (answering, silent)
    }

    /// The part that has failed while the rest answers, if one has.
    fn begins(&self, dests: &[Destination<'_>], now: f64) -> Option<Which> {
        let cf = self.state(&Group::Cloudflare, dests, now);
        let g = self.state(&Group::Google, dests, now);
        if cf == State::Failed && g == State::Answering {
            return Some(Which::Cloudflare);
        }
        if g == State::Failed && cf == State::Answering {
            return Some(Which::Google);
        }
        let far = self.state(&Group::Far, dests, now);
        let (scored_answering, _) = self.scored(dests, now);
        (far == State::Failed && self.upload_state() == State::Failed && scored_answering)
            .then_some(Which::Ours)
    }

    /// Whether the open interval still holds: its part has not answered
    /// again, still counts here, and the rest has not gone silent with it.
    fn holds(&self, which: Which, dests: &[Destination<'_>], now: f64) -> bool {
        let gone = |s: State| matches!(s, State::Answering | State::Unarmed);
        match which {
            Which::Cloudflare | Which::Google => {
                let (part, other) = if which == Which::Cloudflare {
                    (Group::Cloudflare, Group::Google)
                } else {
                    (Group::Google, Group::Cloudflare)
                };
                !gone(self.state(&part, dests, now))
                    && self.state(&other, dests, now) != State::Failed
            }
            Which::Ours => {
                !gone(self.state(&Group::Far, dests, now))
                    && !gone(self.upload_state())
                    && !self.scored(dests, now).1
            }
        }
    }

    /// One look at every destination, on `network`. `excluded`: something
    /// that keeps its own words holds now. `may_open`: outside the wake
    /// window. `floor`: no interval is dated before it (the wake window's
    /// end).
    pub fn observe(
        &mut self,
        now: f64,
        network: Option<&str>,
        dests: &[Destination<'_>],
        excluded: bool,
        may_open: bool,
        floor: f64,
    ) -> Vec<PartChange> {
        let mut out = Vec::new();
        if network != self.network.as_deref() {
            if let Some(at) = self.close(now) {
                out.push(PartChange::Close(at));
            }
            self.join(network, now);
        }
        for d in dests.iter().filter(|d| d.heard()) {
            if !self.armed.contains(d.key) {
                self.armed.insert(d.key.to_string());
            }
        }
        if excluded {
            self.floor = Some(now);
            if let Some(at) = self.close(now) {
                out.push(PartChange::Close(at));
            }
            return out;
        }
        match self.open {
            Some((_, which)) => {
                if !self.holds(which, dests, now) {
                    if let Some(at) = self.close(now) {
                        out.push(PartChange::Close(at));
                    }
                }
            }
            None if may_open => {
                if let Some(which) = self.begins(dests, now) {
                    // From the minute that made it a failure, never before
                    // the last moment it could not have held.
                    let at = (now - FAILED_FOR_S)
                        .max(self.floor.unwrap_or(f64::MIN))
                        .max(floor)
                        .min(now);
                    self.open = Some((at, which));
                    out.push(PartChange::Open { at, which });
                }
            }
            None => {}
        }
        out
    }

    /// Close the open interval at `at`, never before it began.
    fn close(&mut self, at: f64) -> Option<f64> {
        self.open.take().map(|(began, _)| at.max(began))
    }

    /// Watching stopped at `at`: a seam, a pause. What answered before it
    /// is not carried across, and an open interval ends there.
    pub fn lost_sight(&mut self, at: f64) -> Option<f64> {
        let closed = self.close(at);
        let network = self.network.take();
        self.join(network.as_deref(), at);
        closed
    }
}

#[cfg(test)]
mod tests;
