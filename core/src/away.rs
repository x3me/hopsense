//! Departures and returns: why a machine stopped reporting, and how long it
//! was gone.
//!
//! A machine that stops reporting owes the sink a reason. Without one, an
//! overnight sleep, a crashed agent and a real outage all arrive as the same
//! thing — nothing — and the strip can only say "unmonitored". Two records
//! close that, and they are deliberately unequal in weight:
//!
//! * **The return is the reliable half.** When the agent comes back the
//!   network is back by definition, so the record always gets out, and it
//!   carries the *interval*: from the last moment the agent knows it was
//!   alive to the moment it noticed it was alive again. That interval comes
//!   from a heartbeat the agent persists as it runs, so it survives a power
//!   cut, a crash and a kill -9.
//! * **The dying gasp is the belt to its braces.** Before sleep or shutdown
//!   the platform gives the agent a short window; it spends it recording a
//!   *reason* and, best effort, telling the sink. It is what covers the
//!   machine that never comes back. Losing it costs the reason and never the
//!   interval, because the interval was never the gasp's to carry.
//!
//! The other half of the job is arbitration. On resume the world reappears
//! all at once, and the leg arbiter cannot otherwise tell the internet
//! returning from the observer returning: a laptop whose Wi-Fi takes eight
//! seconds to reassociate would open an outage on the ISP's ledger for
//! having been asleep. [`AwayWatch::suppressed`] is the gate that stops it —
//! it refuses to let a connection event open for a window after a return,
//! and it refuses it in the direction that undercharges, which is the safe
//! one: a real outage that outlives the window is still reported, from the
//! moment we started watching again, never from before.
//!
//! Everything here is a pure state machine over an injected clock. The
//! platform hooks (`agent/src/power`) and the transport (`agent/src/gasp`)
//! sit on top of it.

use serde::{Deserialize, Serialize};

use crate::wire::EventRecord;

/// The event kind both records share. One kind, because they are one fact —
/// this machine was not measuring between these two times — and the reason
/// is a field beside it rather than a vocabulary of near-synonyms.
pub const AWAY_KIND: &str = "away";

/// A gap between two heartbeats at least this long means the loop did not
/// run: the machine slept, the process was stopped, or the scheduler starved
/// it. Whatever the cause, no samples were taken, so the arbiter's view of
/// the stream has a hole in it and must not be trusted across the seam. It
/// arms the wake suppression.
///
/// Ten missed ticks (`TICK_S` is 0.5 s), just under
/// [`crate::leg::LEG_STALE_S`] (6 s). An earlier comment here claimed a gap
/// shorter than that "cannot produce a false outage, because the arbiter is
/// already refusing to speak". It can: a stream is still readable across a
/// gap shorter than its staleness horizon, and a watch remembers the first
/// loss of a run across any gap, so a pending run from before a freeze was
/// completed after it (`design/unwatched-time.md`). Since
/// 2026-09-13 every gap that arms suppression is also a seam in the loop
/// (`Daemon::lose_sight`), and the awake clock catches the ones the wall
/// clock cannot ([`crate::seam`]).
pub const RESUME_AFTER_S: f64 = 5.0;

/// An absence *nobody announced* is only worth a record once it is this
/// long. Below half a minute there is no empty minute row on the strip to
/// explain, and a busy machine can lose several seconds of ticks without
/// having been away in any sense a subscriber would recognise.
///
/// An absence the agent *did* announce is reported at any length past
/// [`RESUME_AFTER_S`], because a known departure is a fact and not a guess.
/// Below that the loop never stopped running, so there was no absence to
/// report whatever the platform said it was about to do.
pub const AWAY_AFTER_S: f64 = 30.0;

/// No connection event may open for this long after a return.
///
/// One minute. It has to cover what a machine does in the seconds after it
/// wakes and none of which is the ISP's doing: the radio reassociating, DHCP,
/// a VPN redialling, the resolver refilling. Ten seconds is common, thirty
/// happens on a busy access point. A minute is also exactly one row on the
/// strip, so the whole cost of the window is the minute that was already
/// half asleep. The price of it is that a genuine outage which began while
/// the machine was waking is reported up to a minute late; that is the
/// undercharging direction, and it is the one to be wrong in.
pub const WAKE_SUPPRESS_S: f64 = 60.0;

/// The longest "still here" goes unpersisted. The beat rides on each
/// minute's close, the tick that writes the minute's row (see
/// [`AwayWatch::beat_due`]); this bound only matters on the first tick and
/// after a return.
///
/// It bounds how much of a gap's leading edge is guesswork across a
/// restart: an absence nobody announced (a crash, a kill, a power cut) is
/// reported as beginning at the last beat, so up to a minute before it
/// really did. That is where the stored minutes end anyway, since the
/// minute in progress dies with the process. A departure the platform
/// announced (the gasp) replaces the guess with the exact moment, and a
/// gap the running loop sees is measured from its own last tick.
///
/// Ten seconds until 2026-12-14: six commits a minute were about a third
/// of an idle agent's write-ahead log, and each one made the details
/// window reread its history.
pub const HEARTBEAT_EVERY_S: f64 = 60.0;

/// How long a machine may keep ticking after it announced a departure
/// before the announcement is stale.
///
/// A gasp fires when the platform says the machine is about to go, and the
/// machine goes when the platform has finished asking everyone else. macOS
/// gives every client registered with `IORegisterForSystemPower` up to
/// thirty seconds to answer `kIOMessageSystemWillSleep` with
/// `IOAllowPowerChange` before it proceeds (Apple, IOKit power management:
/// `IORegisterForSystemPower` and `IOAllowPowerChange` in `IOPMLib.h`);
/// this agent answers at once, and its loop keeps beating while slower
/// clients take their time. Windows suspends within seconds of
/// `PBT_APMSUSPEND` and logind's `InhibitDelayMaxSec` defaults to five, both
/// far inside. Forty-five seconds is macOS's thirty, ten seconds of slack
/// for the last beat to land, and a margin. A beat that lags the last tick
/// only makes a fresh departure easier to believe, never harder.
///
/// Past it the machine did not act on what it announced, and the reason is
/// dropped rather than pinned on whatever absence came later. Under the
/// previous rule of one heartbeat, 317 of one sink's 354 absences read
/// "unknown" with the gasp on record to the second (2026-09-12).
pub const DEPARTURE_FRESH_S: f64 = 45.0;

/// The whole dying gasp, from the platform's notification to releasing it.
///
/// Chosen by the tightest platform window, not the widest: macOS allows
/// about thirty seconds after `kIOMessageSystemWillSleep`, logind's
/// `InhibitDelayMaxSec` defaults to five, and Windows historically gives
/// applications about two seconds after `PBT_APMSUSPEND` before it suspends
/// them anyway. A budget that does not fit inside the smallest of those is
/// not a budget. One and a half seconds fits inside all three with room to
/// spare, and — the constraint that actually matters — nobody can see their
/// laptop take a second and a half longer to close.
///
/// It is a hard deadline, not a timeout on one operation: if the record is
/// not out by then it is not sent, the departure stays in the local file,
/// and the gap is explained on the next return instead.
pub const GASP_BUDGET_S: f64 = 1.5;

/// Why the machine left, where it said.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Departure {
    /// The platform said it is about to suspend.
    Sleep,
    /// The platform said it is about to power off or restart.
    Shutdown,
    /// This process was asked to stop (a signal, or the tray's Quit).
    AgentStop,
}

/// What a return says when nothing announced the departure. It is not a
/// guess dressed as a reason: it is the absence of one.
pub const REASON_UNKNOWN: &str = "unknown";

impl Departure {
    pub fn as_str(self) -> &'static str {
        match self {
            Departure::Sleep => "sleep",
            Departure::Shutdown => "shutdown",
            Departure::AgentStop => "agent-stop",
        }
    }

    pub fn parse(s: &str) -> Option<Departure> {
        match s {
            "sleep" => Some(Departure::Sleep),
            "shutdown" => Some(Departure::Shutdown),
            "agent-stop" => Some(Departure::AgentStop),
            _ => None,
        }
    }

    /// The sentence the record carries. It says what happened and nothing
    /// about what it means for the connection, because it means nothing
    /// about the connection.
    pub fn detail(self) -> &'static str {
        match self {
            Departure::Sleep => "the machine was going to sleep",
            Departure::Shutdown => "the machine was shutting down",
            Departure::AgentStop => "the agent was being stopped",
        }
    }

    /// The sentence a withdrawal carries: the platform announced this and
    /// the machine then did not do it within [`DEPARTURE_FRESH_S`].
    pub fn withdrawn_detail(self) -> &'static str {
        match self {
            Departure::Sleep => "the machine announced sleep and did not sleep",
            Departure::Shutdown => "the machine announced a shutdown and did not shut down",
            Departure::AgentStop => "the agent announced a stop and did not stop",
        }
    }
}

/// Every value `reason` can take on the wire, in the order the protocol
/// document lists them. The sink pins itself to this list.
pub const REASONS: [&str; 4] = ["sleep", "shutdown", "agent-stop", REASON_UNKNOWN];

/// The detail for a return nobody announced. "Not running" is all we know:
/// the agent has no record of the seconds in question, and it will not
/// invent a story for them.
pub const UNKNOWN_DETAIL: &str = "the agent was not running";

/// A departure the agent wrote down before it went, read back on return.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Departed {
    /// When the platform told us, to the second the agent's clock read.
    pub at: f64,
    pub why: Departure,
}

/// The interval a return owes the sink.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Return {
    /// The last moment the agent knows it was measuring.
    pub from: f64,
    /// When it noticed it was measuring again.
    pub to: f64,
    /// The departure, if one was announced.
    pub why: Option<Departure>,
}

impl Return {
    pub fn reason(&self) -> &'static str {
        match self.why {
            Some(d) => d.as_str(),
            None => REASON_UNKNOWN,
        }
    }

    pub fn detail(&self) -> &'static str {
        match self.why {
            Some(d) => d.detail(),
            None => UNKNOWN_DETAIL,
        }
    }

    pub fn seconds(&self) -> f64 {
        self.to - self.from
    }

    /// The closed record. `ts` is the departure and `ended_ts` the return,
    /// so the sink's `(device, kind, ts)` key is the same one the gasp used
    /// and closing is an update, not a second row.
    ///
    /// The span is floored to one whole second: an event that ended in the
    /// same second it began would read as an instant, and this one was not.
    pub fn record(&self) -> EventRecord {
        let from = self.from as i64;
        let to = i64::max(self.to as i64, from + 1);
        EventRecord::away(from, Some(to), self.reason(), self.detail())
    }
}

/// The heartbeat, the resume detector and the suppression window.
///
/// Constructed from what the agent persisted: the last heartbeat it wrote
/// and the departure file, if either survived.
#[derive(Clone, Debug, PartialEq)]
pub struct AwayWatch {
    /// The last moment the agent recorded being alive. `None` on a machine
    /// that has never run one.
    last_alive: Option<f64>,
    /// What the gasp wrote, still unspent.
    departed: Option<Departed>,
    /// The previous tick on both clocks, for [`AwayWatch::alive_at`].
    clocks_at: Option<(f64, f64)>,
    /// Connection events are refused until this time.
    suppress_until: f64,
    /// When the heartbeat was last handed out for persisting.
    beat_at: f64,
    /// Departures the machine did not act on, oldest first, each waiting
    /// for the loop to tell the sink the row it opened is void. More than
    /// one when a newer announcement replaced an unspent one.
    withdrawn: Vec<Departed>,
}

impl AwayWatch {
    /// `last_alive` and `departed` are what was read back from disk; both
    /// are `None` on a machine's first run.
    pub fn new(last_alive: Option<f64>, departed: Option<Departed>) -> AwayWatch {
        AwayWatch {
            last_alive,
            departed,
            clocks_at: None,
            suppress_until: f64::NEG_INFINITY,
            beat_at: f64::NEG_INFINITY,
            withdrawn: Vec::new(),
        }
    }

    /// The heartbeat as it stands, for persisting.
    pub fn last_alive(&self) -> Option<f64> {
        self.last_alive
    }

    /// [`AwayWatch::alive`] with the awake clock beside the wall clock.
    ///
    /// A wall clock that was *set* between two ticks is not an absence, in
    /// either direction. Forward, `alive` alone would report the step as
    /// time away; backward, it keeps the heartbeat at the old, later value
    /// and is blind to every real absence until the wall clock catches up.
    /// When the two clocks disagree by more than [`crate::seam::CLOCK_STEP_S`]
    /// the heartbeat is re-anchored on the new wall clock, at the moment of
    /// the previous tick as the awake clock measures it, and the tick is
    /// then judged as usual — a suspend that also stepped the clock is still
    /// the length the awake clock says.
    pub fn alive_at(&mut self, now: f64, awake: f64) -> Option<Return> {
        if let Some((prev_wall, prev_awake)) = self.clocks_at {
            let elapsed = awake - prev_awake;
            let step = (now - prev_wall) - elapsed;
            if step.abs() > crate::seam::CLOCK_STEP_S {
                if let Some(last) = self.last_alive {
                    // Where the last beat sits on the new wall clock.
                    self.last_alive = Some(now - elapsed - (prev_wall - last).max(0.0));
                }
            }
        }
        self.clocks_at = Some((now, awake));
        self.alive(now)
    }

    /// The departure still waiting to be explained, if any.
    pub fn departed(&self) -> Option<Departed> {
        self.departed
    }

    /// Called every tick. Returns the interval the agent owes the sink, and
    /// arms the suppression window when the loop has plainly not been
    /// running.
    ///
    /// Three things happen here and they are not the same thing:
    ///
    /// * the heartbeat moves forward, always;
    /// * a gap wide enough to mean "the loop did not run" arms suppression,
    ///   whatever its cause and whether or not it is worth a record;
    /// * a gap is turned into a record only when it was announced, or when
    ///   it was long enough to have cost a minute row.
    ///
    /// A clock that steps *backwards* is not an absence, and the heartbeat
    /// never moves backwards with it: stepping back an hour and forward
    /// again would otherwise read as an hour away, which it was not.
    pub fn alive(&mut self, now: f64) -> Option<Return> {
        let Some(last) = self.last_alive else {
            // First tick of a machine that has never run the agent. There
            // is no interval, because there is no earlier moment to claim.
            self.last_alive = Some(now);
            return None;
        };
        self.last_alive = Some(f64::max(last, now));
        let gap = now - last;
        if gap < RESUME_AFTER_S {
            // An ordinary tick, and the departure — if one was announced —
            // stays where it is. A gasp fires *before* the machine
            // suspends, and several ticks usually run between the two:
            // treating the announcement itself as the absence would report
            // half a second away while the machine was still awake, and
            // would then have spent the reason the real absence needed.
            //
            // Unless the machine has now been ticking for longer than the
            // platform's window since the announcement. Then it did not
            // go: a sleep held off by another client, a shutdown that was
            // cancelled. The departure is withdrawn — the sink is told the
            // row the gasp opened is void — and NOT kept for the next gap
            // to spend, which is how a MacBook Air came to be written up as
            // 142 minutes away on a morning it uploaded every one of
            // them (2026-09-12).
            if let Some(d) = self.departed {
                if now - d.at > DEPARTURE_FRESH_S {
                    self.departed = None;
                    self.withdrawn.push(d);
                }
            }
            return None;
        }
        // The loop did not run.
        self.suppress_until = now + WAKE_SUPPRESS_S;
        // A departure explains *this* seam only if it sits at it: announced
        // no earlier than the platform's sleep window before the last beat
        // (`DEPARTURE_FRESH_S`), and not in the future. A gasp the machine
        // then did not act on — it stayed awake for minutes, and the beat
        // moved on — is stale, and a stale reason is worse than none: it
        // would name a cause for an absence it had nothing to do with.
        let announced = match self.departed.take() {
            // Announced after this tick by the wall clock, which was set
            // back: it explains nothing here, and its row is withdrawn
            // rather than left open with nothing that will ever close it.
            Some(d) if d.at > now => {
                self.withdrawn.push(d);
                None
            }
            other => other,
        };
        // Two different questions, and conflating them left rows open on
        // the sink for hours (2026-09-10). A departure earns the right to
        // NAME the absence only if it sits at this seam; but the gasp has
        // already sent the sink an open row keyed on `d.at`, and only a
        // record carrying that same `d.at` will ever close it. So the key
        // is kept whenever a gasp was spent, and the reason is kept only
        // when it is still believable.
        let fresh = announced.is_some_and(|d| d.at >= last - DEPARTURE_FRESH_S);
        let (from, why) = match announced {
            Some(d) if fresh => (f64::min(d.at, now), Some(d.why)),
            // Stale: the machine did not act on it when it said it would.
            // It is withdrawn — the sink's open row is voided separately,
            // never closed with an interval the machine spent awake — and
            // this gap is judged on its own, from the last beat.
            Some(d) => {
                self.withdrawn.push(d);
                (last, None)
            }
            None => (last, None),
        };
        if why.is_none() && gap < AWAY_AFTER_S {
            // Short, and nobody announced it: the arbiter is protected,
            // and there is no empty minute on the strip to explain. A gasp
            // that WAS announced and is fresh carries `why`, and is always
            // reported however short the gap, because something has to
            // close what it opened.
            return None;
        }
        // Beat at once: until the return is on disk, a crash would make
        // the next start report this absence again from the same beat, its
        // record running on over the time since.
        self.beat_at = f64::NEG_INFINITY;
        Some(Return { from, to: now, why })
    }

    /// A departure the machine did not act on, once each, oldest first.
    /// The caller tells the sink the row the gasp opened is void
    /// ([`withdrawal_record`]) and removes the departure file if it still
    /// holds this one; nothing is recorded locally, because there was no
    /// absence to record.
    pub fn take_withdrawal(&mut self) -> Option<Departed> {
        if self.withdrawn.is_empty() {
            None
        } else {
            Some(self.withdrawn.remove(0))
        }
    }

    /// Record a departure. The caller persists it and then spends whatever
    /// is left of the budget trying to tell the sink.
    pub fn depart(&mut self, now: f64, why: Departure) -> Departed {
        let d = Departed { at: now, why };
        self.announce(d);
        d
    }

    /// Take a departure someone else recorded: the gasp runs on the
    /// platform's own notification thread, and the loop learns of it here.
    ///
    /// A newer announcement replaces an unspent one, and the one replaced is
    /// withdrawn: its gasp may already have opened a row on the sink, and
    /// only a record keyed on its own moment will ever remove it. macOS can
    /// say "will sleep" three times in a minute (a MacBook Air,
    /// 2026-12-04: 10:46:31, 10:47:03, 10:47:19); the return closes the
    /// newest, and the two before it stayed open on the sink until a later
    /// silence was read as "asleep for 9 h" from one of them.
    ///
    /// Two announcements in the same second are one row on the sink, which
    /// keys an absence by its whole second: withdrawing the older would
    /// delete the newer's row and its departure file, so the newer simply
    /// takes its place (found in review, 2026-12-04).
    pub fn announce(&mut self, d: Departed) {
        if let Some(old) = self.departed {
            if old.at as i64 != d.at as i64 {
                self.withdrawn.push(old);
            }
        }
        self.departed = Some(d);
    }

    /// True while a connection event must not be opened.
    pub fn suppressed(&self, now: f64) -> bool {
        now < self.suppress_until
    }

    /// The oldest sample an arbiter may read.
    ///
    /// Suppression alone is not enough. When the window closes, the last
    /// twelve seconds of the probe stream are still samples taken while the
    /// machine was finding its feet, and a leg watch reading them would
    /// open an outage *dated inside the window* — undoing the very thing
    /// the window is for, and charging a subscriber's provider for their
    /// laptop waking up. So the floor stays where the window ended: an
    /// outage that outlives it is reported from the moment we started
    /// watching again and never from before, which undercharges, which is
    /// the direction to be wrong in.
    ///
    /// Before any absence this is negative infinity, which keeps every
    /// sample; afterwards it slides out of the stream window on its own.
    pub fn event_floor(&self) -> f64 {
        self.suppress_until
    }

    /// True when the heartbeat is due; marks it written. Kept separate from
    /// [`AwayWatch::alive`] so the caller decides how to persist it and a
    /// failed write does not silently move the beat forward.
    ///
    /// `minute` is true on the tick that closes a minute, whose row the
    /// caller has just written: the beat rides on it, so the store takes
    /// one burst of writes a minute and not two (2026-12-14). Otherwise it
    /// is due once [`HEARTBEAT_EVERY_S`] has passed, which is the first
    /// tick and the one after a return; a minute closes on every tick the
    /// loop runs past a boundary, paused or not, so the floor is never
    /// reached between them.
    pub fn beat_due(&mut self, now: f64, minute: bool) -> bool {
        if !minute && now - self.beat_at < HEARTBEAT_EVERY_S {
            return false;
        }
        self.beat_at = now;
        true
    }
}

/// The record that voids a gasp the machine did not act on: the same
/// `(kind, ts)` the gasp opened, closed at its own instant. A zero-length
/// away is not an absence, and the sink removes the row rather than keep
/// it; the detail says what happened for anyone reading the wire.
pub fn withdrawal_record(d: Departed) -> EventRecord {
    let ts = d.at as i64;
    EventRecord::away(ts, Some(ts), d.why.as_str(), d.why.withdrawn_detail())
}

/// The open record a gasp sends: the departure, with no end, because the
/// machine does not know when it will be back and will not pretend to.
pub fn gasp_record(d: Departed) -> EventRecord {
    EventRecord::away(d.at as i64, None, d.why.as_str(), d.why.detail())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The fake clock every test here runs on: nothing sleeps, nothing
    /// reads the wall.
    struct Fake(f64);
    impl Fake {
        fn tick(&mut self, w: &mut AwayWatch, dt: f64) -> Option<Return> {
            self.0 += dt;
            w.alive(self.0)
        }
    }

    #[test]
    fn an_ordinary_run_owes_nothing_and_suppresses_nothing() {
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        assert_eq!(w.alive(c.0), None, "the first tick has nothing to claim");
        for _ in 0..200 {
            assert_eq!(c.tick(&mut w, 0.5), None);
        }
        assert!(!w.suppressed(c.0));
        assert_eq!(w.last_alive(), Some(c.0));
    }

    #[test]
    fn a_long_gap_nobody_announced_is_an_away_with_no_reason() {
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        c.tick(&mut w, 0.5);
        let r = c
            .tick(&mut w, 8.0 * 3600.0)
            .expect("eight hours is an absence");
        assert_eq!(r.from, 1_000.5);
        assert_eq!(r.to, 1_000.5 + 8.0 * 3600.0);
        assert_eq!(r.reason(), "unknown", "we were told nothing, so we say so");
        assert_eq!(r.detail(), UNKNOWN_DETAIL);
        assert!(w.suppressed(r.to));
    }

    #[test]
    fn a_short_gap_suppresses_but_is_not_a_record() {
        // Between RESUME_AFTER_S and AWAY_AFTER_S: enough to have holed the
        // probe stream, not enough to have cost a minute row.
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        assert_eq!(
            c.tick(&mut w, 12.0),
            None,
            "twelve seconds explains no empty minute, so it is no record"
        );
        assert!(
            w.suppressed(c.0),
            "but the arbiter must still not read across the hole"
        );
    }

    #[test]
    fn a_gasp_is_not_itself_an_absence() {
        // The bug this is named for: the gasp fires *before* the machine
        // suspends, and the loop keeps ticking for a second or two after
        // it. Treating the announcement as the departure would report half
        // a second away while the machine was still awake — and would have
        // spent the reason, so the real absence that followed would read
        // as unknown.
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        w.depart(c.0 + 0.2, Departure::Sleep);
        for _ in 0..4 {
            assert_eq!(c.tick(&mut w, 0.5), None, "we have not gone yet");
        }
        assert!(!w.suppressed(c.0), "and nothing is suppressed yet either");
        assert!(
            w.departed().is_some(),
            "the reason is still owed to the sink"
        );
        // Now it actually sleeps, and the reason is there for it.
        let r = c.tick(&mut w, 3_600.0).expect("an hour away");
        assert_eq!(r.reason(), "sleep");
        assert_eq!(r.from, 1_000.2, "from the gasp's moment, not the heartbeat");
    }

    #[test]
    fn a_gasp_the_machine_never_acted_on_does_not_explain_a_later_absence() {
        // Announced, then the machine stayed awake for minutes, then went
        // for some other reason entirely. Naming the old reason would be a
        // cause invented for an absence it had nothing to do with.
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        w.depart(c.0, Departure::Sleep);
        for _ in 0..600 {
            c.tick(&mut w, 0.5); // five minutes of ordinary running
        }
        let r = c.tick(&mut w, 3_600.0).expect("an hour away");
        assert_eq!(
            r.reason(),
            "unknown",
            "a stale reason is worse than none: {r:?}"
        );
    }

    #[test]
    fn a_gasp_the_platform_took_twenty_five_seconds_to_honour_keeps_its_reason() {
        // macOS asks every client and waits up to thirty seconds for the
        // slowest; this agent answers at once and keeps ticking meanwhile.
        // A MacBook Air, 2026-09-12: the gasp on record to the second, and the
        // reason dropped, because the rule allowed ten seconds.
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        w.depart(c.0 + 0.2, Departure::Sleep);
        for _ in 0..50 {
            assert_eq!(c.tick(&mut w, 0.5), None, "still awake, still ticking");
        }
        let r = c.tick(&mut w, 8_521.0).expect("hours away");
        assert_eq!(r.reason(), "sleep", "{r:?}");
        assert_eq!(r.from, 1_000.2, "from the gasp's moment");
    }

    #[test]
    fn a_gasp_is_fresh_for_exactly_the_window_and_withdrawn_a_tick_later() {
        // Ninety ticks: the last beat is 45.0 s after the gasp, inside the
        // window, and the absence that follows is the sleep it announced.
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        w.depart(c.0 + 0.2, Departure::Sleep);
        for _ in 0..90 {
            c.tick(&mut w, 0.5);
        }
        let r = c.tick(&mut w, 3_600.0).expect("an hour away");
        assert_eq!(r.reason(), "sleep", "{r:?}");
        assert_eq!(r.from, 1_000.2, "from the gasp's moment");
        assert_eq!(w.take_withdrawal(), None);
        // Ninety-one: the machine ticked past the window, the announcement
        // is withdrawn there and then, and the later absence is its own.
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        w.depart(c.0 + 0.2, Departure::Sleep);
        for _ in 0..91 {
            c.tick(&mut w, 0.5);
        }
        assert_eq!(
            w.take_withdrawal(),
            Some(Departed {
                at: 1_000.2,
                why: Departure::Sleep
            })
        );
        let r = c.tick(&mut w, 3_600.0).expect("an hour away");
        assert_eq!(r.reason(), "unknown", "{r:?}");
        assert_eq!(
            r.from, 1_045.5,
            "from the last beat, not the withdrawn gasp"
        );
    }

    #[test]
    fn a_second_announcement_withdraws_the_first() {
        // A MacBook Air, 2026-12-03 and 2026-12-04: macOS said "will
        // sleep" at 10:46:31, again at 10:47:03 and again at 10:47:19, and
        // every gasp opened a row on the sink. The last one was closed on
        // the return; the two before it were overwritten here, never closed
        // and never withdrawn, and nine hours later the page read a silence
        // as "asleep" from the 10:47:03 row.
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        let first = w.depart(c.0 + 0.2, Departure::Sleep);
        for _ in 0..20 {
            c.tick(&mut w, 0.5);
        }
        let second = w.depart(c.0 + 0.2, Departure::Sleep);
        for _ in 0..10 {
            c.tick(&mut w, 0.5);
        }
        let third = w.depart(c.0 + 0.2, Departure::Sleep);
        assert_eq!(w.take_withdrawal(), Some(first), "the first, as keyed");
        assert_eq!(w.take_withdrawal(), Some(second), "then the second");
        assert_eq!(w.take_withdrawal(), None, "each once");
        let r = c.tick(&mut w, 600.0).expect("ten minutes away");
        assert_eq!(r.reason(), "sleep");
        assert_eq!(
            r.from, third.at,
            "the newest announcement closes its own row"
        );
        assert_eq!(w.take_withdrawal(), None);
        // The same departure announced twice (the loop reading back what it
        // already holds) is one departure, not a withdrawal of itself.
        let mut w = AwayWatch::new(None, None);
        let d = w.depart(1_000.0, Departure::Sleep);
        w.announce(d);
        assert_eq!(w.take_withdrawal(), None);
        assert_eq!(w.departed(), Some(d));
        // Two in one second are one row on the sink: withdrawing the first
        // would delete the second's. The second takes its place.
        let mut w = AwayWatch::new(None, None);
        w.depart(1_000.1, Departure::Sleep);
        let later = w.depart(1_000.8, Departure::Shutdown);
        assert_eq!(w.take_withdrawal(), None, "one row, nothing to withdraw");
        assert_eq!(w.departed(), Some(later));
    }

    #[test]
    fn a_departure_dated_after_the_tick_by_a_clock_set_back_is_withdrawn() {
        let mut w = AwayWatch::new(None, None);
        w.alive(2_000.0);
        let d = w.depart(2_000.2, Departure::Sleep);
        // The wall clock is set back an hour, and the machine is gone ten
        // minutes by it: the departure sits after this tick.
        w.last_alive = Some(1_000.0);
        let r = w.alive(1_600.0).expect("ten minutes away");
        assert_eq!(
            r.reason(),
            "unknown",
            "a reason from the future explains nothing"
        );
        assert_eq!(
            w.take_withdrawal(),
            Some(d),
            "and its row is withdrawn, not left open"
        );
    }

    #[test]
    fn a_gasp_followed_by_a_minute_of_ticking_is_stale() {
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        w.depart(c.0 + 0.2, Departure::Sleep);
        for _ in 0..120 {
            c.tick(&mut w, 0.5);
        }
        let r = c.tick(&mut w, 3_600.0).expect("an hour away");
        assert_eq!(r.reason(), "unknown", "{r:?}");
    }

    #[test]
    fn a_gasp_the_machine_did_not_act_on_is_withdrawn_and_the_next_gap_is_its_own() {
        // A MacBook Air, 2026-09-12: a sleep announced at 09:23:46 and held off by
        // another client; the machine stayed, measured and uploaded every
        // minute; the next five-second stall closed the gasp's row with
        // 142 minutes of awake time. The departure must be withdrawn once
        // the window has passed, and a later gap judged from the last beat.
        let mut w = AwayWatch::new(None, None);
        let mut c = Fake(1_000.0);
        w.alive(c.0);
        w.depart(c.0 + 0.2, Departure::Sleep);
        for _ in 0..120 {
            assert_eq!(c.tick(&mut w, 0.5), None, "a minute of ordinary ticks");
        }
        assert_eq!(
            w.take_withdrawal(),
            Some(Departed {
                at: 1_000.2,
                why: Departure::Sleep
            }),
            "the announcement is withdrawn, keyed as the gasp keyed it"
        );
        assert!(
            w.departed().is_none(),
            "and nothing is left for a later gap to spend"
        );
        assert_eq!(w.take_withdrawal(), None, "once");
        // A six-second stall: a hole, but not an absence, and not the gasp's.
        assert_eq!(c.tick(&mut w, 6.0), None);
        assert!(w.suppressed(c.0));
        let last = c.0;
        for _ in 0..10 {
            c.tick(&mut w, 0.5);
        }
        let last = last + 5.0;
        // A forty-second stall: an absence, from the last beat, reason unknown.
        let r = c.tick(&mut w, 40.0).expect("forty seconds is an absence");
        assert_eq!(r.reason(), "unknown");
        assert_eq!(
            r.from, last,
            "from the last beat and never from the gasp: {r:?}"
        );
        assert_eq!(w.take_withdrawal(), None);
    }

    #[test]
    fn a_departure_read_back_from_a_run_that_kept_going_is_withdrawn_at_the_seam() {
        // The other route to a stale gasp: the file survived a run that
        // ticked on for an hour after writing it, and the next run reads
        // both the file and a heartbeat from long after it.
        let mut w = AwayWatch::new(
            Some(2_000.0),
            Some(Departed {
                at: 1_000.0,
                why: Departure::Shutdown,
            }),
        );
        let r = w.alive(2_100.0).expect("a hundred seconds is an absence");
        assert_eq!(r.reason(), "unknown");
        assert_eq!(r.from, 2_000.0, "from the heartbeat, not the hour-old gasp");
        assert_eq!(
            w.take_withdrawal(),
            Some(Departed {
                at: 1_000.0,
                why: Departure::Shutdown
            })
        );
    }

    #[test]
    fn a_withdrawal_is_the_gasps_row_closed_at_its_own_instant() {
        let rec = withdrawal_record(Departed {
            at: 1_757_300_161.7,
            why: Departure::Sleep,
        });
        assert_eq!(rec.kind, AWAY_KIND);
        assert_eq!(rec.ts, 1_757_300_161);
        assert_eq!(rec.ended_ts, Some(1_757_300_161), "zero length: no absence");
        assert_eq!(
            rec.reason.as_deref(),
            Some("sleep"),
            "a reason the sink already knows"
        );
        assert_eq!(rec.detail, "the machine announced sleep and did not sleep");
        assert_eq!(rec.leg, "", "about the machine, not a leg");
    }

    #[test]
    fn the_gasp_supplies_the_reason_and_the_heartbeat_the_interval() {
        // The two halves are independent by construction: losing the gasp
        // must cost the reason and never the interval.
        let mut with = AwayWatch::new(
            Some(1_000.0),
            Some(Departed {
                at: 1_003.0,
                why: Departure::Shutdown,
            }),
        );
        let a = with.alive(9_000.0).unwrap();
        let mut without = AwayWatch::new(Some(1_000.0), None);
        let b = without.alive(9_000.0).unwrap();
        assert_eq!(a.to, b.to);
        assert_eq!(a.reason(), "shutdown");
        assert_eq!(b.reason(), "unknown");
        assert!(
            (a.from - b.from).abs() <= HEARTBEAT_EVERY_S,
            "the interval survives the loss of the gasp to within one heartbeat: {a:?} {b:?}"
        );
    }

    #[test]
    fn suppression_ends_exactly_at_the_window_and_not_before() {
        let mut w = AwayWatch::new(Some(1_000.0), None);
        let r = w.alive(5_000.0).unwrap();
        assert!(w.suppressed(r.to));
        assert!(w.suppressed(r.to + WAKE_SUPPRESS_S - 0.001));
        assert!(!w.suppressed(r.to + WAKE_SUPPRESS_S));
        assert!(!w.suppressed(r.to + WAKE_SUPPRESS_S + 1.0));
    }

    #[test]
    fn a_clock_that_steps_back_is_not_an_absence() {
        let mut w = AwayWatch::new(Some(10_000.0), None);
        assert_eq!(
            w.alive(6_400.0),
            None,
            "an hour backwards is not an hour away"
        );
        assert_eq!(
            w.last_alive(),
            Some(10_000.0),
            "and the heartbeat does not follow it down"
        );
        assert_eq!(
            w.alive(10_000.4),
            None,
            "so stepping back and forward again owes nothing"
        );
    }

    #[test]
    fn the_heartbeat_is_due_once_per_interval() {
        let mut w = AwayWatch::new(None, None);
        assert!(w.beat_due(1_000.0, false), "the first tick beats");
        assert!(!w.beat_due(1_000.0 + HEARTBEAT_EVERY_S - 0.1, false));
        assert!(w.beat_due(1_000.0 + HEARTBEAT_EVERY_S, false));
    }

    #[test]
    fn the_heartbeat_rides_on_the_minute() {
        let mut w = AwayWatch::new(None, None);
        assert!(w.beat_due(1_000.0, false));
        assert!(
            w.beat_due(1_012.0, true),
            "the minute's close beats at once"
        );
        assert!(
            !w.beat_due(1_012.0 + HEARTBEAT_EVERY_S - 0.5, false),
            "and the floor counts from it, so it never beats between minutes"
        );
        assert!(w.beat_due(1_072.0, true));
    }

    #[test]
    fn a_return_beats_at_once() {
        let mut w = AwayWatch::new(Some(1_000.0), None);
        assert!(w.beat_due(1_000.5, false));
        assert!(!w.beat_due(1_001.0, false));
        let r = w.alive(5_000.0).expect("an hour away");
        assert_eq!(r.from, 1_000.0);
        assert!(
            w.beat_due(5_000.0, false),
            "the return is on disk before a second crash could report it again"
        );
        // A tick that is not a return leaves the floor alone.
        assert_eq!(w.alive(5_000.5), None);
        assert!(!w.beat_due(5_000.5, false));
    }

    /// The live fault, 2026-09-10: the sink held `away` rows open for
    /// hours because the gasp had sent them and the return, judging the
    /// departure stale, filed its own record under the heartbeat's
    /// timestamp instead. Nothing then carried the gasp's key, so nothing
    /// ever closed it. The reason may be dropped; the key may not.
    ///
    /// Amended 2026-09-12: closing the gasp's row with the whole awake
    /// stretch since it was the next fault (the MacBook Air's 142 minutes). The key
    /// is still carried — by the withdrawal, which voids the row at its
    /// own instant — and the absence, if there is one, is the heartbeat's.
    #[test]
    fn a_stale_gasp_still_closes_the_row_it_opened() {
        // Alive at 1000, a gasp announced long before that (so its reason
        // is not believable at this seam), then a gap the loop did not run.
        let mut w = AwayWatch::new(Some(1_000.0), None);
        w.announce(Departed {
            at: 900.0,
            why: Departure::Sleep,
        });
        let r = w.alive(1_100.0).expect("a hundred seconds is an absence");
        assert_eq!(
            r.from, 1_000.0,
            "the absence is the heartbeat's, never the awake stretch since the gasp"
        );
        assert!(
            r.why.is_none(),
            "and a stale announcement does not get to name it"
        );
        let d = w
            .take_withdrawal()
            .expect("the gasp's row is still owed a close");
        let rec = withdrawal_record(d);
        assert_eq!(rec.ts, 900, "the key the sink matches on");
        assert_eq!(
            rec.ended_ts,
            Some(900),
            "closed at its own instant: no absence"
        );
    }

    #[test]
    fn the_records_share_one_key_so_a_return_closes_the_gasp() {
        let d = Departed {
            at: 1_757_300_100.0,
            why: Departure::Sleep,
        };
        let open = gasp_record(d);
        let closed = Return {
            from: d.at,
            to: d.at + 3600.0,
            why: Some(d.why),
        }
        .record();
        assert_eq!(open.kind, AWAY_KIND);
        assert_eq!(
            (open.kind.clone(), open.ts),
            (closed.kind.clone(), closed.ts)
        );
        assert_eq!(open.ended_ts, None);
        assert_eq!(closed.ended_ts, Some(d.at as i64 + 3600));
        assert_eq!(open.reason.as_deref(), Some("sleep"));
        assert_eq!(closed.reason.as_deref(), Some("sleep"));
        assert!(open.leg.is_empty(), "an away is not on a leg");
    }

    #[test]
    fn a_departure_in_the_future_never_makes_a_negative_interval() {
        // A clock that stepped back between the gasp and the return would
        // otherwise produce an event that ended before it began.
        let mut w = AwayWatch::new(
            Some(1_000.0),
            Some(Departed {
                at: 9_999.0,
                why: Departure::Sleep,
            }),
        );
        let r = w.alive(2_000.0).unwrap();
        assert!(r.from <= r.to, "{r:?}");
        let rec = r.record();
        assert!(rec.ended_ts.unwrap() > rec.ts, "{rec:?}");
    }

    /// With the awake clock beside it, a wall clock that was set is never an
    /// absence and never blinds the watch to one (2026-09-13).
    #[test]
    fn a_wall_clock_set_forward_is_not_time_away() {
        let mut w = AwayWatch::new(None, None);
        assert!(w.alive_at(1_000.0, 50.0).is_none());
        assert!(w.alive_at(1_000.5, 50.5).is_none());
        // NTP steps the clock an hour forward while half a second passes.
        assert!(
            w.alive_at(4_601.0, 51.0).is_none(),
            "a step is not an hour away"
        );
        assert!(!w.suppressed(4_601.0), "and it arms nothing");
        assert!(w.alive_at(4_601.5, 51.5).is_none());
    }

    #[test]
    fn a_wall_clock_set_backward_does_not_blind_the_watch() {
        let mut w = AwayWatch::new(None, None);
        w.alive_at(10_000.0, 50.0);
        w.alive_at(10_000.5, 50.5);
        // An hour back. `alive` alone keeps the beat at 10 000.5 and would
        // see no absence until the wall clock reached it again.
        assert!(w.alive_at(6_401.0, 51.0).is_none());
        assert!(w.alive_at(6_401.5, 51.5).is_none());
        // Then a real 40 s sleep, on both clocks.
        let r = w
            .alive_at(6_441.5, 91.5)
            .expect("a sleep after a backward step is still a sleep");
        assert_eq!(r.to - r.from, 40.0, "{r:?}");
        assert_eq!(r.from, 6_401.5, "the last beat, on the new clock");
    }

    #[test]
    fn a_sleep_that_also_stepped_the_clock_is_as_long_as_the_awake_clock_says() {
        let mut w = AwayWatch::new(None, None);
        w.alive_at(1_000.0, 50.0);
        // 120 s asleep, and NTP corrected the wall clock by +300 s on waking.
        let r = w.alive_at(1_420.0, 170.0).expect("the sleep is reported");
        assert_eq!(r.to - r.from, 120.0, "{r:?}");
    }

    #[test]
    fn every_reason_the_wire_can_carry_is_in_the_list() {
        for d in [Departure::Sleep, Departure::Shutdown, Departure::AgentStop] {
            assert!(REASONS.contains(&d.as_str()), "{d:?} is not in REASONS");
            assert_eq!(Departure::parse(d.as_str()), Some(d));
            assert!(!d.detail().is_empty());
        }
        assert!(REASONS.contains(&REASON_UNKNOWN));
        assert_eq!(Departure::parse(REASON_UNKNOWN), None);
        assert_eq!(REASONS.len(), 4);
    }
}
