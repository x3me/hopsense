//! Port of the outage machinery in `nexthopd/daemon.py`: `leg_state`,
//! `LegWatch`, `LegArbiter` and its two wordings (0.2.15 / 0.2.16).
//!
//! Silence is measured in seconds on the stream itself, from the first
//! sample that did not come back; a leg is only down if nothing beyond it
//! answers; and escalation from "quiet" to "outage" is one-way.

use serde::{Deserialize, Serialize};

use crate::series::Sample;

/// A run of silence this long is an outage.
pub const OUTAGE_AFTER_S: f64 = 4.0;
/// A run of silence shorter than an outage but longer than noise: an
/// interruption the user may well have felt, recorded at recovery.
pub const DISRUPTION_AFTER_S: f64 = 1.5;
/// One lost probe is never an event, at any cadence.
pub const MIN_LOST_SAMPLES: usize = 2;
/// A stream whose newest sample is older than this has stopped talking —
/// a dead probe, which is not an outage.
pub const LEG_STALE_S: f64 = 6.0;
/// How far back to read a leg's stream for the start of the current run.
pub const LEG_STREAM_WINDOW_S: f64 = 12.0;
/// An outage alarms only once it has lasted this long.
pub const NOTIFY_AFTER_S: f64 = 5.0;

/// More than this between two passes of the outage watch, on a clock that
/// keeps counting through suspend (`hopsense_core::awake`), and the agent was not
/// watching: the machine slept, the process was stopped, a VM was paused.
///
/// Mirrored from the reference's uncommitted 0.2.43 (`UNWATCHED_AFTER_S =
/// LEG_STALE_S`, its issue #6): a stream's own staleness horizon applied to
/// the watcher. Not in `behavior-spec.json`, which is generated from the
/// pinned 0.2.26; see `design/unwatched-time.md`.
pub const UNWATCHED_AFTER_S: f64 = LEG_STALE_S;

/// After a seam, losses do not count until the leg has answered once or this
/// long has passed: the first silence after waking is the machine re-joining
/// its own network, not the network failing.
///
/// The reference's figure and evidence (0.2.43): Wi-Fi came back 3 to 26 s
/// after resume across twenty wakes, median 5. A line that really is dead on
/// waking is charged from the end of the settle, which undercharges by at
/// most this much — the direction to be wrong in.
pub const RESUME_SETTLE_S: f64 = 30.0;

/// What every withdrawn row's detail ends with, whatever the reason it was
/// withdrawn ([`Unseen`]). A reader that asks whether a row's end was seen
/// (the store, the MCP, the reports, the sink) matches this and never a
/// whole sentence, so a row stored with any form, today's or an older
/// agent's, reads the same. The rows already stored end with these exact
/// words: it is never changed. The sink holds its copy equal to this one
/// (`sink/internal/api` `endedTail`, pinned by a test that reads this file).
pub const ENDED_TAIL: &str = ", so when it ended is not known";

/// What is added to a connection event's detail when the agent stopped
/// measuring while that event was open ([`Unseen::Seam`]).
///
/// Such an event has an end nobody saw. Closing it at the moment the agent
/// came back would claim the leg stayed down for the whole hole, which is
/// the overcharging direction and a claim we cannot support; closing it at
/// the last moment we were watching claims only what we watched, which is
/// the direction to be wrong in. But a bare timestamp reads as a measured
/// recovery at that second, and it is not one — so the row says so in
/// words, the way `hopsense_core::away::UNKNOWN_DETAIL` does for an absence
/// nobody announced.
pub const ENDED_UNKNOWN: &str =
    " · the agent stopped measuring while this was open, so when it ended is not known";

/// [`Unseen::Refused`]'s words.
pub const ENDED_REFUSED: &str =
    " · this computer could no longer send probes, so when it ended is not known";

/// [`Unseen::RouterSilent`]'s words.
pub const ENDED_ROUTER_SILENT: &str =
    " · the router stopped answering too, so when it ended is not known";

/// [`Unseen::Unprobed`]'s words.
pub const ENDED_UNPROBED: &str = " · its probes stopped reporting, so when it ended is not known";

/// Why a row was withdrawn rather than closed: what kept its end from
/// being seen. The words name the reason, because "the agent stopped
/// measuring" read by a support desk is "the agent was off", and a leg
/// can go unsampled while the agent runs every second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unseen {
    /// The agent stopped watching: a sleep, a gap in the loop, the wall
    /// clock set, a pause, a rebuild, a new probe configuration, a process
    /// that stopped with the row open.
    Seam,
    /// The leg's sends were refused by this computer: the route went (a
    /// Wi-Fi gone, a cable pulled, a mesh moving the machine with the link
    /// down), or something on the machine refuses them.
    Refused,
    /// The internet side, not judged because the router stopped answering:
    /// nothing past a silent router can be told apart from it.
    RouterSilent,
    /// The leg's probes produced nothing, neither a reply, a loss nor a
    /// refusal, while the loop ran.
    Unprobed,
}

impl Unseen {
    /// What the withdrawn row's detail is given after its own words.
    pub fn words(self) -> &'static str {
        match self {
            Unseen::Seam => ENDED_UNKNOWN,
            Unseen::Refused => ENDED_REFUSED,
            Unseen::RouterSilent => ENDED_ROUTER_SILENT,
            Unseen::Unprobed => ENDED_UNPROBED,
        }
    }

    /// Every reason, for the tests that hold each form to the tail.
    pub const ALL: [Unseen; 4] = [
        Unseen::Seam,
        Unseen::Refused,
        Unseen::RouterSilent,
        Unseen::Unprobed,
    ];
}

/// Whether a stored detail says its row's end was not seen.
pub fn end_unseen(detail: &str) -> bool {
    detail.ends_with(ENDED_TAIL)
}

/// Port of `daemon.LegState`: what a leg's probe stream says right now.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LegState {
    /// The newest sample is a reply.
    pub ok: bool,
    /// Timestamp of the newest sample.
    pub ts: f64,
    /// First lost sample of the trailing run; `None` when ok.
    pub run_since: Option<f64>,
    /// Lost samples in that run; 0 when ok.
    pub lost: usize,
}

/// Port of `daemon.leg_state` (0.2.26): read a leg's recent samples, or
/// `None` when the stream is empty or stale.
pub fn leg_state(samples: &[Sample], now: f64) -> Option<LegState> {
    let last = samples.last()?;
    let ts = last.t;
    if now - ts > LEG_STALE_S {
        return None;
    }
    let mut lost = 0;
    let mut run_since = None;
    for smp in samples.iter().rev() {
        if smp.rtt.is_some() {
            break;
        }
        lost += 1;
        run_since = Some(smp.t);
    }
    if lost == 0 {
        return Some(LegState {
            ok: true,
            ts,
            run_since: None,
            lost: 0,
        });
    }
    Some(LegState {
        ok: false,
        ts,
        run_since,
        lost,
    })
}

/// Whether a run of `lost` lost samples, from `began` to `ended`, is an
/// interruption a person may well have felt: at least [`MIN_LOST_SAMPLES`]
/// lost over at least [`DISRUPTION_AFTER_S`]. The shortest run
/// [`LegWatch`] records (a disruption, at recovery); an outage passes it
/// too. The web check counts its dropouts by it ([`watch`]), so the two
/// cannot disagree about where a dropout starts.
pub fn felt(lost: usize, began: f64, ended: f64) -> bool {
    lost >= MIN_LOST_SAMPLES && ended - began >= DISRUPTION_AFTER_S
}

/// What a leg's sample stream says about dropouts, and how much time it
/// watched: the web check's internet leg (`check.rs`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Watched {
    pub dropouts: u32,
    /// From the first sample to the last plus one sampler interval, less
    /// the seams; `None` with no sample at all.
    pub covered_s: Option<f64>,
}

/// The dropouts the app would count on these lists: every list's samples
/// in time order as one stream, a run of losses ended by any list
/// answering, and a run counted once it is [`felt`] (an outage is one too).
/// A gap longer than [`UNWATCHED_AFTER_S`] is a seam: the run before it
/// ends there unseen and counts only if it had already been felt, and the
/// gap is time nobody watched. A run still open when the stream ends is
/// read the same way.
pub fn watch(lists: &[Vec<Sample>], interval_s: f64) -> Watched {
    let mut stream: Vec<Sample> = lists.iter().flatten().copied().collect();
    stream.sort_by(|a, b| a.t.total_cmp(&b.t));
    // (first lost, lost, last lost)
    let mut run: Option<(f64, usize, f64)> = None;
    let mut out = Watched {
        dropouts: 0,
        covered_s: None,
    };
    let mut seams = 0.0;
    let count = |run: Option<(f64, usize, f64)>, ended: Option<f64>, out: &mut Watched| {
        if let Some((began, lost, last)) = run {
            if felt(lost, began, ended.unwrap_or(last)) {
                out.dropouts = out.dropouts.saturating_add(1);
            }
        }
    };
    let mut prev: Option<f64> = None;
    for s in &stream {
        if let Some(p) = prev {
            let gap = s.t - p;
            if gap > UNWATCHED_AFTER_S {
                count(run.take(), None, &mut out);
                seams += gap;
            }
        }
        match (s.rtt, &mut run) {
            (None, Some((_, lost, last))) => {
                *lost += 1;
                *last = s.t;
            }
            (None, None) => run = Some((s.t, 1, s.t)),
            (Some(_), _) => count(run.take(), Some(s.t), &mut out),
        }
        prev = Some(s.t);
    }
    count(run.take(), None, &mut out);
    if let (Some(first), Some(last)) = (stream.first(), stream.last()) {
        out.covered_s = Some(f64::max(0.0, last.t - first.t + interval_s - seams));
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Move {
    Down,
    Up,
    Disruption,
}

/// Port of `daemon.LegWatch`: outage state for one leg.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LegWatch {
    pub down_since: Option<f64>,
    /// First lost sample of the current run.
    pub run_since: Option<f64>,
    /// Lost samples seen in that run.
    pub lost: usize,
    /// `(from, to)` of a run that just recovered.
    pub blip: Option<(f64, f64)>,
    /// Set by [`LegWatch::lost_sight`], cleared by the first reply after it.
    pub resumed_at: Option<f64>,
    /// Until when silence after a seam is not counted.
    pub settle_until: Option<f64>,
}

impl LegWatch {
    pub fn new() -> LegWatch {
        LegWatch::default()
    }

    /// Watching stopped and has just started again (the reference's 0.2.43
    /// `LegWatch.lost_sight`).
    ///
    /// Forget the run in progress: the silence before the seam and the
    /// silence after it are not one run, because nobody saw what lay
    /// between — the memory of a run's first loss surviving a suspend is how
    /// a ten-hour sleep became an outage dated before the lid closed.
    /// Returns whether the leg had been declared down, so the caller can end
    /// that row where watching stopped.
    pub fn lost_sight(&mut self, resumed_at: f64) -> bool {
        let was_down = self.down_since.is_some();
        self.down_since = None;
        self.run_since = None;
        self.blip = None;
        self.lost = 0;
        self.resumed_at = Some(resumed_at);
        self.settle_until = Some(resumed_at + RESUME_SETTLE_S);
        was_down
    }

    /// Watching resumes on a leg the machine never stopped attending to:
    /// the internet side after the router's own outage was confirmed
    /// (Nexthop 0.2.56). Forget the run as [`LegWatch::lost_sight`] does,
    /// and date anything from `resumed_at`, but add no settle of its own.
    /// [`RESUME_SETTLE_S`] is for the machine's own absence, the radio
    /// re-joining after a lid opens; here the person was present and had no
    /// internet the whole time, and an internet side still coming back
    /// after the router (a redial after a reboot) is outage time, not
    /// something to leave uncounted. The zero-length settle still dates a
    /// run that began while the leg was unwatched from `resumed_at`.
    pub fn resume(&mut self, resumed_at: f64) -> bool {
        let was_down = self.lost_sight(resumed_at);
        self.settle_until = Some(resumed_at);
        was_down
    }

    /// Whether anything is pending on this watch: a run, a declared outage
    /// or an unconsumed blip.
    pub fn busy(&self) -> bool {
        self.down_since.is_some() || self.run_since.is_some() || self.blip.is_some()
    }

    /// Port of `LegWatch.sample` (0.2.26), with the 0.2.43 resume gate.
    /// Returns the transition, if any.
    pub fn sample(&mut self, state: &LegState, now: f64) -> Option<Move> {
        let mut gated = *state;
        if let (Some(resumed), Some(settle)) = (self.resumed_at, self.settle_until) {
            if state.ts < resumed {
                // Nothing from this side of the seam yet.
                return None;
            }
            if state.ok {
                self.resumed_at = None;
                self.settle_until = None;
            } else if now < settle {
                // Still re-joining; see RESUME_SETTLE_S.
                return None;
            } else {
                // Never answered since the seam. Count it, from the end of
                // the settle rather than from samples taken while re-joining.
                gated.run_since = state.run_since.map(|r| f64::max(r, settle));
            }
        }
        let state = &gated;
        if state.ok {
            let began = self.run_since.take();
            let lost = std::mem::take(&mut self.lost);
            if self.down_since.is_some() {
                self.down_since = None;
                return Some(Move::Up);
            }
            if let Some(began) = began {
                if felt(lost, began, state.ts) {
                    self.blip = Some((began, state.ts));
                    return Some(Move::Disruption);
                }
            }
            return None;
        }
        // The run began when the packets started going missing, not when
        // we noticed: keep the earliest start seen for this run.
        match (self.run_since, state.run_since) {
            (None, s) => self.run_since = s,
            (Some(mine), Some(theirs)) if theirs < mine => self.run_since = Some(theirs),
            _ => {}
        }
        self.lost = self.lost.max(state.lost);
        if self.down_since.is_none() && self.lost >= MIN_LOST_SAMPLES {
            if let Some(since) = self.run_since {
                if now - since >= OUTAGE_AFTER_S {
                    self.down_since = Some(since);
                    return Some(Move::Down);
                }
            }
        }
        None
    }
}

/// The side effects an arbiter has: writing events and notifying. A trait
/// so the arbiter is testable and vectorable without a store.
pub trait ArbiterSink {
    fn open_event(&mut self, ts: i64, kind: &str, severity: &str, leg: &str, detail: &str) -> i64;
    fn close_event(&mut self, event_id: i64, ended_ts: i64);
    /// Close an event whose end was never observed, replacing its detail
    /// with one that says so and why ([`Unseen`], ending [`ENDED_TAIL`]).
    ///
    /// Deliberately not the same call as [`ArbiterSink::close_event`]:
    /// "it ended here" and "it was open when we stopped looking" are
    /// different claims about the same row, and a reader who is shown the
    /// first when the second is true has been told something we did not
    /// measure.
    fn withdraw_event(&mut self, event_id: i64, ended_ts: i64, detail: &str);
    fn notify(&mut self, summary: &str, body: &str, urgent: bool);
}

/// The two legs differ only in wording.
#[derive(Clone, Copy, Debug)]
pub struct Wording {
    pub leg: &'static str,
    pub quiet_kind: &'static str,
    pub quiet_detail: &'static str,
    pub outage_detail: &'static str,
    pub alarm: (&'static str, &'static str),
    /// The alarm in place of `alarm` for an outage dated from the near
    /// stop's own return ([`NOT_BACK_DETAIL`]). A field and not one
    /// constant because it names the near stop, which on a phone hotspot
    /// is the phone ([`WAN_TETHER`]).
    pub not_back_alarm: (&'static str, &'static str),
    pub recovered: (&'static str, &'static str),
    /// The recovery notice when an alarmed outage turns out to be a quiet
    /// leg: traffic beyond it again, in words that do not claim the leg
    /// itself answered (2026-09-19, spec 1.2.2).
    pub quiet_recovered: (&'static str, &'static str),
    /// The stored detail of a self-healed interruption on this leg.
    pub disruption_detail: &'static str,
}

/// Port of `daemon.WanEventArbiter`'s wording.
pub const WAN: Wording = Wording {
    leg: "wan",
    quiet_kind: "icmp-quiet",
    quiet_detail: "Scored probes went quiet; another instrument on the same path kept answering",
    outage_detail: "router answers, nothing past it does",
    alarm: (
        "No internet",
        "The router answers but nothing past it does — the fault is on the ISP side.",
    ),
    not_back_alarm: NOT_BACK_ALARM,
    recovered: ("Internet recovered", "Replies from the internet again."),
    quiet_recovered: ("Internet recovered", "Replies from the internet again."),
    disruption_detail: DISRUPTION_DETAIL,
};

/// Port of `Daemon.record_disruption`'s detail.
pub const DISRUPTION_DETAIL: &str = "brief interruption, recovered on its own";

/// The detail of an internet outage dated from the router's own return
/// (2026-09-18, both products): the router came back and nothing past it
/// has answered since. The router's own WAN side (a PPPoE redial, DHCP) is
/// on this side of the split, so the time is the internet's, but it is not
/// evidence that the fault was upstream, and the words do not say it was.
pub const NOT_BACK_DETAIL: &str = "internet not back yet after the router returned";

/// The alarm for [`NOT_BACK_DETAIL`], in place of [`WAN`]'s.
pub const NOT_BACK_ALARM: (&str, &str) = (
    "No internet yet",
    "The router is back, but nothing past it answers yet.",
);

/// The internet side while the probes' routes leave through a VPN
/// (`hopsense_core::vpn`, `spec/vpn.json`). The same arbitration as [`WAN`] — the
/// router answered, nothing past it did — stored on leg `tunnel` and worded
/// so that nothing names the ISP: the tunnel or its server went silent, and
/// that is not evidence about the line underneath. The quiet wording is the
/// WAN's, unchanged, as the shared spec says.
pub const TUNNEL: Wording = Wording {
    leg: "tunnel",
    quiet_kind: "icmp-quiet",
    quiet_detail: WAN.quiet_detail,
    outage_detail: "VPN tunnel silent; the router answered",
    alarm: (
        "No connection through the VPN",
        "The router answers; the tunnel or its server does not.",
    ),
    not_back_alarm: NOT_BACK_ALARM,
    recovered: (
        "VPN connection recovered",
        "Replies through the tunnel again.",
    ),
    quiet_recovered: (
        "VPN connection recovered",
        "Replies through the tunnel again.",
    ),
    disruption_detail: "Brief interruption through the VPN, recovered on its own",
};

/// Port of `daemon.LocalEventArbiter`'s wording.
pub const LOCAL: Wording = Wording {
    leg: "local",
    quiet_kind: "gateway-quiet",
    quiet_detail: "Router stopped answering pings; traffic through it kept working",
    outage_detail: "router unreachable",
    alarm: (
        "Router unreachable",
        "Nothing on the local network is answering.",
    ),
    // Never raised: only the internet side is dated from the router's return.
    not_back_alarm: NOT_BACK_ALARM,
    recovered: ("Local network recovered", "The router is answering again."),
    quiet_recovered: (
        "Internet back through the router",
        "Traffic flows through the router again; it still does not answer pings.",
    ),
    disruption_detail: DISRUPTION_DETAIL,
};

/// The internet side on a phone hotspot. [`WAN`]'s leg, kinds and stored
/// details, so the history and the sink read it as they always have; only
/// the words said to the person differ. Past a phone is the phone's mobile
/// connection, which is not the line the subscriber pays an ISP for, and
/// the near stop is a phone, not a router: no sentence on a hotspot names
/// either. [`WAN`]'s alarm said "the fault is on the ISP side" when a
/// phone lost its mobile data (2026-11-11).
pub const WAN_TETHER: Wording = Wording {
    alarm: (
        "No internet",
        "Your phone answers, but nothing past it does.",
    ),
    not_back_alarm: (
        "No internet yet",
        "Your phone is back, but nothing past it answers yet.",
    ),
    ..WAN
};

/// The near leg on a phone hotspot: [`LOCAL`]'s leg, kinds and stored
/// details, and the phone named where [`LOCAL`] says the router. The
/// alarm's title is the tray's own short form for the same moment.
pub const LOCAL_TETHER: Wording = Wording {
    alarm: ("Phone unreachable", "Your phone is not answering."),
    // Never raised, as on [`LOCAL`]; the phone's all the same.
    not_back_alarm: WAN_TETHER.not_back_alarm,
    recovered: ("Phone reachable again", "Your phone is answering again."),
    quiet_recovered: (
        "Internet back through your phone",
        "Traffic flows through your phone again; it still does not answer pings.",
    ),
    ..LOCAL
};

/// Port of `daemon.LegArbiter` (0.2.16): what a leg going quiet MEANS, given
/// whether anything beyond it answered.
#[derive(Clone, Debug)]
pub struct LegArbiter {
    pub wording: Wording,
    pub event_id: Option<i64>,
    /// `quiet_kind` or `"outage"` while down.
    pub kind: Option<String>,
    /// When the alarm becomes due, if an outage is open.
    pub notify_at: Option<f64>,
    /// Whether the alarm actually fired.
    pub notified: bool,
    /// The open outage is dated from the router's return and nothing past
    /// it answered since ([`LegArbiter::down_not_back`]).
    pub not_back: bool,
    /// When nothing beyond the leg was last judged to answer. A quiet leg
    /// escalates to an outage only after [`OUTAGE_AFTER_S`] of it, the bar
    /// for declaring an outage at all (spec 1.3.1, quiet-escalation-v1).
    /// It is the open row's: cleared when a row ends or a new one begins
    /// (spec 1.3.5, quiet-escalation-reset-v1), since `tick` runs only while
    /// the leg is down and nothing else would clear it.
    pub beyond_silent_since: Option<f64>,
}

impl LegArbiter {
    pub fn new(wording: Wording) -> LegArbiter {
        LegArbiter {
            wording,
            event_id: None,
            kind: None,
            notify_at: None,
            notified: false,
            not_back: false,
            beyond_silent_since: None,
        }
    }

    pub fn real_outage(&self) -> bool {
        self.kind.as_deref() == Some("outage")
    }

    /// Whether this leg has a row open.
    pub fn open(&self) -> bool {
        self.event_id.is_some()
    }

    /// The detail the open row is carrying, from the wording and the kind.
    fn open_detail(&self) -> &'static str {
        if self.real_outage() && self.not_back {
            NOT_BACK_DETAIL
        } else if self.real_outage() {
            self.wording.outage_detail
        } else {
            self.wording.quiet_detail
        }
    }

    /// Close the open row at `ended_ts` because the leg stopped being
    /// watched, not because it came back; `why` is what stopped it.
    ///
    /// A connection event is a claim about a stretch of time, and it is only
    /// worth what was measured across that stretch. When the loop stops —
    /// a suspend, a resume, a hole wide enough that the arbiter's own stream
    /// is no longer readable across it — the claim stops with it, and so it
    /// does when the leg itself goes unsampled while the loop runs (its
    /// sends refused, the router's own silence). The row is ended at the
    /// last moment the leg was measured and its detail says why, ending
    /// [`ENDED_TAIL`]; nobody is told the network recovered, because nobody
    /// saw it recover. The reason changes the words only: where the row
    /// ends, and what is announced, are the same for every one.
    ///
    /// This is the same rule the probe series already gets at a seam ("a
    /// reply from before a hole says nothing about the window after it").
    /// Applying it to the series and not to the events is what let a
    /// `local` outage opened at 03:32:33 stand for forty minutes while the
    /// router answered at 2.2 ms.
    pub fn withdraw<S: ArbiterSink>(&mut self, ended_ts: f64, why: Unseen, sink: &mut S) {
        // Before the return below: `down` starts every row here, open one
        // or not, so no row inherits an earlier row's silence (2026-10-14).
        self.beyond_silent_since = None;
        let Some(id) = self.event_id.take() else {
            return;
        };
        let detail = format!("{}{}", self.open_detail(), why.words());
        sink.withdraw_event(id, ended_ts as i64, &detail);
        self.kind = None;
        self.notify_at = None;
        self.notified = false;
        self.not_back = false;
    }

    /// `since` is when the silence began; the row carries the onset.
    pub fn down<S: ArbiterSink>(
        &mut self,
        now: f64,
        beyond_ok: bool,
        since: Option<f64>,
        sink: &mut S,
    ) {
        // Never open a second row over an open one. The first would be left
        // with no end at all, which is the shape of the bug this file's
        // `withdraw` exists for — and a leg cannot be down twice at once.
        // A row still open here keeps the seam's words, as it always has:
        // nothing at this point knows a more exact reason.
        self.withdraw(now, Unseen::Seam, sink);
        let began = since.unwrap_or(now) as i64;
        let w = self.wording;
        if beyond_ok {
            self.kind = Some(w.quiet_kind.to_string());
            self.event_id =
                Some(sink.open_event(began, w.quiet_kind, "warn", w.leg, w.quiet_detail));
            return;
        }
        self.kind = Some("outage".to_string());
        self.event_id = Some(sink.open_event(began, "outage", "critical", w.leg, w.outage_detail));
        // Logged now, alarmed only if it lasts.
        self.notify_at = Some(now + NOTIFY_AFTER_S);
        self.notified = false;
        self.not_back = false;
    }

    /// An outage past the router dated from the router's own return, with
    /// nothing past it heard since: [`NOT_BACK_DETAIL`] and its alarm
    /// instead of the wording's. Otherwise exactly [`LegArbiter::down`]
    /// with nothing beyond answering.
    pub fn down_not_back<S: ArbiterSink>(&mut self, now: f64, since: f64, sink: &mut S) {
        self.withdraw(now, Unseen::Seam, sink);
        let w = self.wording;
        self.kind = Some("outage".to_string());
        self.event_id =
            Some(sink.open_event(since as i64, "outage", "critical", w.leg, NOT_BACK_DETAIL));
        self.notify_at = Some(now + NOTIFY_AFTER_S);
        self.notified = false;
        self.not_back = true;
    }

    pub fn tick<S: ArbiterSink>(&mut self, now: f64, beyond_ok: bool, sink: &mut S) {
        if beyond_ok {
            self.beyond_silent_since = None;
        } else if self.beyond_silent_since.is_none() {
            self.beyond_silent_since = Some(now);
        }
        if self.real_outage() && beyond_ok {
            // The reverse move (2026-09-19, an airport's Wi-Fi): an outage
            // declared while nothing beyond answered stops being one the
            // moment something beyond answers through this leg. Until now
            // it closed only when the leg itself answered again, which a
            // gateway that never answers pings never does, so "Router
            // unreachable" stood for an hour over a working internet. The
            // outage row closes here — its end is observed, this is the
            // second traffic was heard past it — and the quiet row opens in
            // its place, dated from now; the alarm, if it fired, gets its
            // recovery.
            if let Some(id) = self.event_id.take() {
                sink.close_event(id, now as i64);
                if self.notified {
                    let (title, body) = self.wording.quiet_recovered;
                    sink.notify(title, body, false);
                }
            }
            let w = self.wording;
            self.kind = Some(w.quiet_kind.to_string());
            self.event_id =
                Some(sink.open_event(now as i64, w.quiet_kind, "warn", w.leg, w.quiet_detail));
            self.notify_at = None;
            self.notified = false;
            self.not_back = false;
            return;
        }
        if self.kind.as_deref() == Some(self.wording.quiet_kind) && !beyond_ok {
            // The one-way escalation from quiet to outage, once beyond has
            // been silent for OUTAGE_AFTER_S, the bar for declaring an
            // outage at all (spec 1.3.1). With the router refusing pings and
            // something beyond answering every few seconds, `beyond_ok`
            // flickers with the liveness window, and escalating on the first
            // false tick flipped quiet and outage back and forth, one event
            // row per flip: 22 in a minute (2026-09-23). Since `beyond_ok`
            // already reads a 4 s liveness window, this makes the quiet case
            // about 8 s, deliberately (decided 2026-09-23); the reference
            // keeps 4 s.
            let since = self.beyond_silent_since.unwrap_or(now);
            if now - since < OUTAGE_AFTER_S {
                return;
            }
            // The quiet row's end IS observed — the second the silence began
            // — so it closes rather than being withdrawn, and it is taken
            // here so `down` does not withdraw it underneath us. The outage
            // is dated from the same second: the row carries the onset, not
            // the tick that crossed the threshold.
            if let Some(id) = self.event_id.take() {
                sink.close_event(id, since as i64);
            }
            self.down(now, false, Some(since), sink);
            return;
        }
        if self.real_outage() && !self.notified {
            if let Some(at) = self.notify_at {
                if now >= at {
                    self.notified = true;
                    let (title, body) = if self.not_back {
                        self.wording.not_back_alarm
                    } else {
                        self.wording.alarm
                    };
                    sink.notify(title, body, true);
                }
            }
        }
    }

    pub fn up<S: ArbiterSink>(&mut self, now: f64, sink: &mut S) {
        if let Some(id) = self.event_id {
            sink.close_event(id, now as i64);
            // Only say it came back if we said it went away.
            if self.real_outage() && self.notified {
                sink.notify(self.wording.recovered.0, self.wording.recovered.1, false);
            }
        }
        self.event_id = None;
        self.kind = None;
        self.notify_at = None;
        self.notified = false;
        self.not_back = false;
        self.beyond_silent_since = None;
    }
}

/// A recording sink for tests and vectors.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum Call {
    OpenEvent {
        /// The id the store handed back.
        id: i64,
        ts: i64,
        kind: String,
        severity: String,
        leg: String,
        detail: String,
    },
    CloseEvent {
        event_id: i64,
        ended_ts: i64,
    },
    WithdrawEvent {
        event_id: i64,
        ended_ts: i64,
        detail: String,
    },
    Notify {
        summary: String,
        body: String,
        urgent: bool,
    },
}

#[derive(Clone, Debug, Default)]
pub struct RecordingSink {
    pub calls: Vec<Call>,
    next_id: i64,
}

impl ArbiterSink for RecordingSink {
    fn open_event(&mut self, ts: i64, kind: &str, severity: &str, leg: &str, detail: &str) -> i64 {
        self.next_id += 1;
        self.calls.push(Call::OpenEvent {
            id: self.next_id,
            ts,
            kind: kind.into(),
            severity: severity.into(),
            leg: leg.into(),
            detail: detail.into(),
        });
        self.next_id
    }
    fn close_event(&mut self, event_id: i64, ended_ts: i64) {
        self.calls.push(Call::CloseEvent { event_id, ended_ts });
    }
    fn withdraw_event(&mut self, event_id: i64, ended_ts: i64, detail: &str) {
        self.calls.push(Call::WithdrawEvent {
            event_id,
            ended_ts,
            detail: detail.into(),
        });
    }
    fn notify(&mut self, summary: &str, body: &str, urgent: bool) {
        self.calls.push(Call::Notify {
            summary: summary.into(),
            body: body.into(),
            urgent,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hotspot's wordings differ from the home network's only in what a
    /// person is told: what is stored and uploaded (the leg, the kinds, the
    /// details) is the home network's, so nothing that reads the history
    /// has two shapes to know. And they name neither an ISP nor a router.
    #[test]
    fn a_hotspots_wordings_change_what_is_said_and_nothing_that_is_stored() {
        for (tether, home) in [(WAN_TETHER, WAN), (LOCAL_TETHER, LOCAL)] {
            assert_eq!(tether.leg, home.leg);
            assert_eq!(tether.quiet_kind, home.quiet_kind);
            assert_eq!(tether.quiet_detail, home.quiet_detail);
            assert_eq!(tether.outage_detail, home.outage_detail);
            assert_eq!(tether.disruption_detail, home.disruption_detail);
            for (title, body) in [
                tether.alarm,
                tether.not_back_alarm,
                tether.recovered,
                tether.quiet_recovered,
            ] {
                for said in [title, body] {
                    assert!(!said.contains("ISP"), "{said}");
                    assert!(!said.to_lowercase().contains("router"), "{said}");
                }
            }
        }
        // The home network's own are untouched.
        assert!(WAN.alarm.1.contains("ISP"));
        assert_eq!(WAN.not_back_alarm, NOT_BACK_ALARM);
        assert_eq!(TUNNEL.not_back_alarm, NOT_BACK_ALARM);
    }

    #[test]
    fn a_run_is_felt_from_two_lost_over_a_second_and_a_half() {
        assert!(felt(2, 10.0, 11.5));
        assert!(felt(30, 10.0, 40.0), "an outage is felt too");
        assert!(!felt(2, 10.0, 11.4), "too short");
        assert!(!felt(1, 10.0, 20.0), "one lost probe is never an event");
    }

    fn stream(spec: &[(f64, bool)]) -> Vec<Sample> {
        spec.iter()
            .map(|&(t, ok)| Sample::new(t, if ok { Some(5.0) } else { None }, false))
            .collect()
    }

    #[test]
    fn stale_stream_is_unknown_not_down() {
        let s = stream(&[(0.0, false), (0.5, false)]);
        assert_eq!(leg_state(&s, 10.0), None);
        assert_eq!(leg_state(&[], 10.0), None);
    }

    #[test]
    fn run_counted_from_first_loss() {
        let s = stream(&[(0.0, true), (0.5, false), (1.0, false), (1.5, false)]);
        let st = leg_state(&s, 2.0).unwrap();
        assert!(!st.ok);
        assert_eq!(st.run_since, Some(0.5));
        assert_eq!(st.lost, 3);
    }

    #[test]
    fn watch_down_then_up_then_disruption() {
        let mut w = LegWatch::new();
        let down = LegState {
            ok: false,
            ts: 4.0,
            run_since: Some(0.0),
            lost: 8,
        };
        assert_eq!(w.sample(&down, 3.0), None);
        assert_eq!(w.sample(&down, 4.0), Some(Move::Down));
        assert_eq!(w.down_since, Some(0.0));
        let up = LegState {
            ok: true,
            ts: 5.0,
            run_since: None,
            lost: 0,
        };
        assert_eq!(w.sample(&up, 5.0), Some(Move::Up));
        // A 2 s blip of 4 lost samples is a disruption, reported at recovery.
        let blip = LegState {
            ok: false,
            ts: 11.5,
            run_since: Some(10.0),
            lost: 4,
        };
        assert_eq!(w.sample(&blip, 11.5), None);
        let back = LegState {
            ok: true,
            ts: 12.0,
            run_since: None,
            lost: 0,
        };
        assert_eq!(w.sample(&back, 12.0), Some(Move::Disruption));
        assert_eq!(w.blip, Some((10.0, 12.0)));
        // One lost sample is never an event.
        let one = LegState {
            ok: false,
            ts: 20.0,
            run_since: Some(20.0),
            lost: 1,
        };
        assert_eq!(w.sample(&one, 30.0), None);
    }

    #[test]
    fn arbiter_quiet_escalates_one_way() {
        let mut sink = RecordingSink::default();
        let mut a = LegArbiter::new(WAN);
        a.down(10.0, true, Some(6.0), &mut sink);
        assert_eq!(a.kind.as_deref(), Some("icmp-quiet"));
        a.tick(12.0, true, &mut sink);
        assert_eq!(sink.calls.len(), 1);
        a.tick(13.0, false, &mut sink); // everything stopped: not yet an outage
        assert!(
            !a.real_outage(),
            "a silence shorter than OUTAGE_AFTER_S does not escalate (spec 1.3.1)"
        );
        assert_eq!(sink.calls.len(), 1);
        a.tick(17.0, false, &mut sink); // OUTAGE_AFTER_S of silence: escalate
        assert!(a.real_outage());
        assert_eq!(sink.calls.len(), 3);
        a.tick(21.0, false, &mut sink); // NOTIFY_AFTER_S not reached
        assert_eq!(sink.calls.len(), 3);
        a.tick(22.5, false, &mut sink);
        assert!(matches!(
            sink.calls.last(),
            Some(Call::Notify { urgent: true, .. })
        ));
        a.up(25.0, &mut sink);
        assert!(matches!(
            sink.calls.last(),
            Some(Call::Notify { urgent: false, .. })
        ));
        assert_eq!(a.kind, None);
    }

    /// An airport's Wi-Fi, 2026-09-19: the gateway never answers a ping, and
    /// in the first minute nothing past it answered either, so a router
    /// outage was rightly declared. Then the internet answered through that
    /// router, and the outage stood: it could only close on the router's
    /// own reply. An outage with something beyond answering is a quiet
    /// router, not an unreachable one; the row closes and the quiet row
    /// opens, and the move back is still one-way escalation when needed.
    #[test]
    fn an_outage_becomes_quiet_the_moment_something_beyond_answers() {
        let mut sink = RecordingSink::default();
        let mut a = LegArbiter::new(LOCAL);
        a.down(10.0, false, Some(6.0), &mut sink);
        assert!(a.real_outage());
        a.tick(18.5, false, &mut sink); // the alarm fires
        assert!(matches!(
            sink.calls.last(),
            Some(Call::Notify { urgent: true, .. })
        ));
        let before = sink.calls.len();
        a.tick(20.0, true, &mut sink); // traffic through the router again
        assert!(!a.real_outage());
        assert_eq!(a.kind.as_deref(), Some(LOCAL.quiet_kind));
        assert!(a.open(), "the quiet row is open in the outage's place");
        let new: Vec<&Call> = sink.calls[before..].iter().collect();
        assert!(
            matches!(new[0], Call::CloseEvent { ended_ts: 20, .. }),
            "the outage's end is observed, not unknown: {new:?}"
        );
        assert!(
            matches!(new[1], Call::Notify { urgent: false, .. }),
            "an alarm that fired gets its recovery: {new:?}"
        );
        assert!(
            matches!(new[2], Call::OpenEvent { ts: 20, kind, severity, .. } if kind == LOCAL.quiet_kind && severity == "warn"),
            "{new:?}"
        );
        // Everything beyond falls silent again: the one-way escalation still
        // holds, once the silence has lasted OUTAGE_AFTER_S (spec 1.3.1).
        a.tick(30.0, false, &mut sink);
        assert!(!a.real_outage(), "not on the first silent tick");
        a.tick(34.0, false, &mut sink);
        assert!(a.real_outage());
        // The router itself answering closes whatever is open, as before.
        a.tick(31.0, true, &mut sink);
        a.up(32.0, &mut sink);
        assert_eq!(a.kind, None);
        assert!(!a.open());
    }

    #[test]
    fn a_withdrawn_outage_ends_where_we_stopped_watching_and_says_it_is_unknown() {
        let mut sink = RecordingSink::default();
        let mut a = LegArbiter::new(LOCAL);
        a.down(10.0, false, Some(6.0), &mut sink);
        a.tick(16.0, false, &mut sink); // alarmed
        assert!(a.notified);
        sink.calls.clear();

        a.withdraw(17.0, Unseen::Seam, &mut sink);
        match sink.calls.as_slice() {
            [
                Call::WithdrawEvent {
                    event_id,
                    ended_ts,
                    detail,
                },
            ] => {
                assert_eq!(*event_id, 1);
                assert_eq!(*ended_ts, 17, "the last moment we were watching");
                assert!(
                    detail.starts_with(LOCAL.outage_detail) && detail.ends_with(ENDED_UNKNOWN),
                    "{detail}"
                );
            }
            other => panic!("a withdrawal is one call and it is not a close: {other:?}"),
        }
        assert!(!a.open(), "and nothing is left open");
        assert!(!a.real_outage());
        assert!(!a.notified);
    }

    #[test]
    fn withdrawing_never_tells_anyone_the_network_came_back() {
        // The mirror of the recovery notice: `up` may say "recovered"
        // because a reply was seen; a withdrawal saw nothing at all.
        let mut sink = RecordingSink::default();
        let mut a = LegArbiter::new(WAN);
        a.down(10.0, false, Some(6.0), &mut sink);
        a.tick(16.0, false, &mut sink);
        sink.calls.clear();
        a.withdraw(17.0, Unseen::RouterSilent, &mut sink);
        assert!(
            !sink.calls.iter().any(|c| matches!(c, Call::Notify { .. })),
            "{:?}",
            sink.calls
        );
    }

    #[test]
    fn a_leg_is_never_down_twice_at_once() {
        // `down` over an open row used to orphan the first one: no end, for
        // ever. Whatever the caller does, one leg has at most one open row.
        let mut sink = RecordingSink::default();
        let mut a = LegArbiter::new(LOCAL);
        a.down(10.0, false, Some(6.0), &mut sink);
        let first = a.event_id;
        a.down(30.0, false, Some(26.0), &mut sink);
        assert_ne!(a.event_id, first, "the second row is a new row");
        let withdrawn: Vec<_> = sink
            .calls
            .iter()
            .filter_map(|c| match c {
                Call::WithdrawEvent { event_id, .. } => Some(*event_id),
                _ => None,
            })
            .collect();
        assert_eq!(withdrawn, vec![1], "the first row was ended, not orphaned");
    }

    #[test]
    fn escalating_from_quiet_to_outage_is_still_one_close_not_a_withdrawal() {
        // The quiet row's end IS observed: it is the second the leg stopped
        // being merely quiet. Making `down` total must not turn that into
        // an "end unknown".
        let mut sink = RecordingSink::default();
        let mut a = LegArbiter::new(WAN);
        a.down(10.0, true, Some(6.0), &mut sink);
        sink.calls.clear();
        a.tick(13.0, false, &mut sink);
        assert!(!a.real_outage(), "not yet: spec 1.3.1");
        a.tick(17.0, false, &mut sink);
        assert!(a.real_outage());
        // Closed where the silence began, not where it was confirmed, and
        // the outage opened from the same second: the row carries the onset.
        assert!(
            sink.calls
                .iter()
                .any(|c| matches!(c, Call::OpenEvent { ts: 13, kind, .. } if kind == "outage")),
            "{:?}",
            sink.calls
        );
        assert!(
            matches!(
                sink.calls.first(),
                Some(Call::CloseEvent {
                    event_id: 1,
                    ended_ts: 13
                })
            ),
            "{:?}",
            sink.calls
        );
        assert!(
            !sink
                .calls
                .iter()
                .any(|c| matches!(c, Call::WithdrawEvent { .. })),
            "{:?}",
            sink.calls
        );
    }

    /// An Asus laptop, 2026-10-14: an outage at 07:50 timed the silence
    /// beyond the router from 07:50:12 and was withdrawn when the route went
    /// away. At 18:47 the router stopped answering pings with traffic still
    /// going through it, and the quiet row's first silent tick read the
    /// morning's time: eleven hours past OUTAGE_AFTER_S, so it escalated at
    /// once, closed the quiet row at 07:50:12, before it had opened, and
    /// opened an outage from 07:50:12 that the router's next reply closed
    /// at 18:47:53. Reliability read 54.6 for a day that was 99.8. Silence
    /// beyond is timed for the row it belongs to, however that row ended.
    #[test]
    fn a_quiet_row_times_its_own_silence_not_an_earlier_rows() {
        for end in ["up", "withdraw"] {
            let mut sink = RecordingSink::default();
            let mut a = LegArbiter::new(LOCAL);
            a.down(100.0, false, Some(96.0), &mut sink);
            a.tick(101.0, false, &mut sink); // nothing beyond since 101
            match end {
                "up" => a.up(130.0, &mut sink),
                _ => a.withdraw(130.0, Unseen::Refused, &mut sink),
            }
            a.down(40_000.0, true, Some(39_995.0), &mut sink);
            sink.calls.clear();
            a.tick(40_001.0, false, &mut sink);
            assert!(
                !a.real_outage() && sink.calls.is_empty(),
                "{end}: escalated on the quiet row's first silent tick: {:?}",
                sink.calls
            );
            a.tick(40_005.0, false, &mut sink); // OUTAGE_AFTER_S of its own
            assert_eq!(
                sink.calls,
                vec![
                    Call::CloseEvent {
                        event_id: 2,
                        ended_ts: 40_001
                    },
                    Call::OpenEvent {
                        id: 3,
                        ts: 40_001,
                        kind: "outage".into(),
                        severity: "critical".into(),
                        leg: LOCAL.leg.into(),
                        detail: LOCAL.outage_detail.into(),
                    },
                ],
                "{end}: the quiet row ends, and the outage begins, where this silence began"
            );
        }
    }

    #[test]
    fn no_detail_the_arbiter_can_write_overruns_the_wire() {
        // The sink rejects an event whose `detail` is over 500 bytes
        // (`ingest.validateEvent`), and a rejected event is one nobody ever
        // sees. The withdrawal suffix is the longest thing this file adds
        // to a detail, so it is the one worth pinning.
        for w in [LOCAL, WAN, TUNNEL] {
            for base in [
                w.outage_detail,
                w.quiet_detail,
                w.disruption_detail,
                NOT_BACK_DETAIL,
            ] {
                for why in Unseen::ALL {
                    let full = format!("{base}{}", why.words());
                    assert!(full.len() <= 500, "{} bytes: {full}", full.len());
                }
            }
        }
    }

    #[test]
    fn withdrawing_nothing_is_nothing() {
        let mut sink = RecordingSink::default();
        let mut a = LegArbiter::new(LOCAL);
        a.withdraw(10.0, Unseen::Seam, &mut sink);
        assert!(sink.calls.is_empty(), "{:?}", sink.calls);
    }
    fn st(ok: bool, ts: f64, run_since: Option<f64>, lost: usize) -> LegState {
        LegState {
            ok,
            ts,
            run_since,
            lost,
        }
    }

    // The reference's 0.2.43 `LegWatch.lost_sight` cases (44ffcb5,
    // test/test_daemon.py), one for one.

    #[test]
    fn samples_from_before_the_gap_cannot_start_the_next_run() {
        let mut w = LegWatch::new();
        w.sample(&st(false, 100.0, Some(99.5), 2), 100.0);
        w.lost_sight(110.0);
        // A read that still reaches back past the gap sees only old samples.
        assert_eq!(w.sample(&st(false, 100.0, Some(99.5), 2), 110.5), None);
        assert_eq!(w.run_since, None);
    }

    #[test]
    fn a_reply_from_before_the_gap_does_not_end_the_settle() {
        // A connect that straddled the freeze reports after waking, stamped
        // when it was sent. It says nothing about the network now.
        let mut w = LegWatch::new();
        w.lost_sight(110.0);
        w.sample(&st(true, 109.9, None, 0), 110.5);
        assert_eq!(w.resumed_at, Some(110.0));
    }

    #[test]
    fn losing_sight_forgets_a_pending_disruption_and_a_declared_outage() {
        let mut w = LegWatch::new();
        w.blip = Some((1.0, 3.0));
        assert!(!w.lost_sight(50.0));
        assert_eq!(w.blip, None);
        let mut w = LegWatch::new();
        w.sample(&st(false, 4.0, Some(0.0), 8), 4.0);
        assert!(w.down_since.is_some());
        assert!(w.lost_sight(50.0), "it says it had been down");
        assert!(!w.busy());
    }

    #[test]
    fn silence_while_re_joining_is_not_counted_and_a_reply_ends_the_settle() {
        let mut w = LegWatch::new();
        w.lost_sight(100.0);
        // 26 s of losses after waking: the slowest Wi-Fi rejoin the
        // reference saw. Nothing.
        for i in 1..=52 {
            let t = 100.0 + i as f64 * 0.5;
            assert_eq!(w.sample(&st(false, t, Some(100.5), i), t), None, "at {t}");
        }
        assert_eq!(w.sample(&st(true, 126.5, None, 0), 126.5), None);
        assert_eq!(w.resumed_at, None, "a reply ends the gating");
        // From here a run counts again.
        w.sample(&st(false, 127.0, Some(127.0), 1), 127.0);
        assert_eq!(
            w.sample(&st(false, 131.0, Some(127.0), 9), 131.0),
            Some(Move::Down)
        );
        assert_eq!(w.down_since, Some(127.0));
    }

    #[test]
    fn a_line_dead_on_waking_is_charged_from_the_end_of_the_settle() {
        let mut w = LegWatch::new();
        w.lost_sight(100.0);
        let settle = 100.0 + RESUME_SETTLE_S;
        let mut moved = None;
        let mut t = 100.5;
        while t < settle + 10.0 {
            if let Some(m) = w.sample(&st(false, t, Some(100.5), 200), t) {
                moved = Some((m, t));
                break;
            }
            t += 0.5;
        }
        let (m, at) = moved.expect("a dead line is still an outage");
        assert_eq!(m, Move::Down);
        assert_eq!(
            w.down_since,
            Some(settle),
            "from the settle, never from before it"
        );
        assert!(at >= settle + OUTAGE_AFTER_S, "{at}");
    }

    /// `resume` (2026-09-18): no settle, but a run that began while the leg
    /// was unwatched (the internet silent through the router's outage) is
    /// dated from the resume, never from before it.
    #[test]
    fn a_resume_counts_from_its_own_moment_without_a_settle() {
        let mut w = LegWatch::new();
        w.sample(&st(false, 90.0, Some(60.0), 60), 90.0);
        w.resume(100.0);
        assert!(!w.busy(), "the run from before is forgotten");
        assert_eq!(w.sample(&st(false, 100.5, Some(60.0), 80), 100.5), None);
        assert_eq!(
            w.sample(&st(false, 104.0, Some(60.0), 88), 104.0),
            Some(Move::Down),
            "an outage after OUTAGE_AFTER_S, not after RESUME_SETTLE_S"
        );
        assert_eq!(w.down_since, Some(100.0), "from the resume");
    }

    /// Every form a withdrawal can write ends with the one tail, so a reader
    /// matching the tail reads every row, and the tail is the words the
    /// rows already stored end with: changing it would make every older
    /// row read as an end that was seen. The sink holds its own copy equal
    /// to this constant (`endedTail`, by a test that reads this file).
    #[test]
    fn every_withdrawn_form_ends_with_the_tail_the_stored_rows_end_with() {
        assert_eq!(ENDED_TAIL, ", so when it ended is not known");
        for why in Unseen::ALL {
            let words = why.words();
            assert!(words.ends_with(ENDED_TAIL), "{why:?}: {words}");
            assert!(words.starts_with(" \u{b7} "), "{why:?}: {words}");
            assert!(end_unseen(&format!("router unreachable{words}")), "{why:?}");
        }
        assert!(!end_unseen("router unreachable"));
        assert!(
            !end_unseen(
                "Disconnected \u{b7} the agent stopped watching before it came back, so how \
                 long is not known"
            ),
            "a disconnection carries its own sentence and is not a withdrawn row"
        );
    }

    /// The seam keeps its sentence word for word; every other reason is a
    /// leg that went unsampled while the agent ran, and says nothing about
    /// the agent stopping.
    #[test]
    fn only_a_seam_says_the_agent_stopped_measuring() {
        assert_eq!(
            Unseen::Seam.words(),
            " \u{b7} the agent stopped measuring while this was open, so when it ended is not \
             known"
        );
        for why in Unseen::ALL.into_iter().filter(|w| *w != Unseen::Seam) {
            assert!(!why.words().contains("agent"), "{why:?}: {}", why.words());
        }
        let distinct: std::collections::HashSet<_> =
            Unseen::ALL.iter().map(|w| w.words()).collect();
        assert_eq!(distinct.len(), Unseen::ALL.len(), "one form a reason");
    }

    /// The reason changes the words and nothing else: the same row ends at
    /// the same second with the same calls, nobody told it recovered,
    /// whichever reason withdrew it.
    #[test]
    fn a_withdrawals_reason_changes_its_words_only() {
        let run = |why: Unseen| {
            let mut sink = RecordingSink::default();
            let mut a = LegArbiter::new(LOCAL);
            a.down(10.0, false, Some(6.0), &mut sink);
            a.tick(16.0, false, &mut sink); // alarmed
            sink.calls.clear();
            a.withdraw(17.0, why, &mut sink);
            assert!(!a.open() && !a.notified && a.notify_at.is_none());
            sink.calls
        };
        for why in Unseen::ALL {
            assert_eq!(
                run(why),
                vec![Call::WithdrawEvent {
                    event_id: 1,
                    ended_ts: 17,
                    detail: format!("{}{}", LOCAL.outage_detail, why.words()),
                }],
                "{why:?}"
            );
        }
    }
}
