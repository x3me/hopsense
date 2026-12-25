//! Are we behind a sign-in page rather than on the internet? Port of
//! `nexthopd/daemon.py::CaptiveWatch` (`design/sign-in-pages.md`).
//!
//! A probe reply proves a packet came back; it does not prove what sent it.
//! So this asks for two things at once and only claims interception when it
//! has both: something IS answering our probes, and the reachability check
//! (`hopsense_core::reach`) cannot prove the real internet answered.
//! Packets going somewhere, but not to the internet, is what a captive
//! portal looks like from here.
//!
//! Neither half is enough alone. Probes answering with no check is the
//! state we were in, and it read as a healthy internet (an aircraft's
//! gateway, index 89). A failed check with nothing answering is simply no
//! internet, which the leg arbiters already handle; calling that captive
//! would put a sign-in prompt in front of a person whose line is down.
//!
//! Confirmation takes two consecutive checks, because one failed fetch is a
//! failed fetch. The decision itself is pure so it can be argued with and
//! tested; only the fetching is not, and it runs off the loop through a
//! ticket, like the version check: `tick` starts a check when one is due
//! and collects the result on a later tick; it never waits. A check on
//! every new network and whenever the internet comes back; every 30 s only
//! while the last answer was not proof of the internet; hourly once it was.
//! That hourly check is also where the public address comes from.

use hopsense_core::reach::{Reach, Verdict};
use hopsense_core::wire::PublicAddr;

use crate::deps::ReachTicket;

/// While a sign-in page is suspected, re-check soon.
pub const CHECK_EVERY_S: f64 = 30.0;
/// Once the real internet has answered, once an hour keeps the address
/// fresh and would notice a portal that appears mid-session.
pub const RECHECK_OPEN_S: f64 = 3600.0;
pub const CONFIRM_AFTER: u32 = 2;
/// A check that has not answered in this long is read as silence: the
/// fetch's own timeout is five seconds, and a worker that went away must
/// not hold the watch open for ever.
pub const INFLIGHT_MAX_S: f64 = 20.0;

/// Is a failed check just names failing to resolve, not a portal?
///
/// A resolver dying on a working line gives the watch both of its halves:
/// probes answering by address, the fetch failing on the name. Two cases
/// say it is not a portal. The name not resolving (`Unresolved`) on a
/// network where names HAVE resolved, or where a lookup failure is already
/// open: a portal that blocks DNS does so from the moment you join, before
/// anything answers. And silence while a lookup failure is open, which is
/// also what a lookup stuck in a dead resolver looks like. An
/// `Intercepted` answer is never explained: a name resolved and something
/// that is not the internet answered it.
pub fn explained_by_names(verdict: Verdict, names_answered: bool, names_failing: bool) -> bool {
    match verdict {
        Verdict::Unresolved => names_answered || names_failing,
        Verdict::Silent => names_failing,
        Verdict::Open | Verdict::Intercepted => false,
    }
}

/// The whole claim, in one place: replies but no proof of internet.
pub fn captive(
    verdict: Option<Verdict>,
    probes_answering: bool,
    strikes: u32,
    names_answered: bool,
    names_failing: bool,
) -> bool {
    let Some(v) = verdict else {
        return false;
    };
    probes_answering
        && matches!(
            v,
            Verdict::Intercepted | Verdict::Silent | Verdict::Unresolved
        )
        && strikes >= CONFIRM_AFTER
        && !explained_by_names(v, names_answered, names_failing)
}

/// What `live.json` carries once a check has answered.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReachView {
    pub verdict: String,
    pub captive: bool,
    pub checked_ts: i64,
}

#[derive(Default)]
pub struct CaptiveWatch {
    /// The last check's verdict; `None` until one has answered.
    verdict: Option<Verdict>,
    checked_ts: Option<i64>,
    /// An address proven by the last `Open` answer, not yet adopted.
    fresh_proof: Option<PublicAddr>,
    strikes: u32,
    /// When the next check may start.
    next: f64,
    confirmed: bool,
    /// The first confirmed tick, while confirmed.
    since: Option<f64>,
    /// Bumped by `request()`: a result for an earlier generation answered a
    /// question we stopped asking, and is dropped.
    generation: u64,
    inflight: Option<(u64, ReachTicket, f64)>,
    /// (names answered on this network, names failing now), as of the
    /// last tick.
    names: (bool, bool),
}

impl CaptiveWatch {
    pub fn new() -> CaptiveWatch {
        CaptiveWatch::default()
    }

    pub fn confirmed(&self) -> bool {
        self.confirmed
    }

    /// When the current confirmation began.
    pub fn since(&self) -> Option<f64> {
        self.since
    }

    /// A new network, or the internet just came back: start over. The old
    /// verdict described a different situation, and a check still in flight
    /// for it must not be mistaken for an answer about this one.
    pub fn request(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.inflight = None;
        self.next = 0.0;
        self.verdict = None;
        self.checked_ts = None;
        self.fresh_proof = None;
        self.strikes = 0;
        self.set_confirmed(false, 0.0);
    }

    /// One pass. `start` runs a check off the loop when one is due.
    pub fn tick(
        &mut self,
        now: f64,
        probes_answering: bool,
        names_answered: bool,
        names_failing: bool,
        start: impl FnOnce() -> ReachTicket,
    ) {
        self.names = (names_answered, names_failing);
        self.collect(now);
        if !probes_answering {
            // Nothing is answering at all: not our verdict to make. Drop the
            // suspicion rather than carrying it into a real outage.
            self.strikes = 0;
            self.set_confirmed(false, now);
            return;
        }
        if self.inflight.is_some() || now < self.next {
            let c = captive(
                self.verdict,
                probes_answering,
                self.strikes,
                names_answered,
                names_failing,
            );
            self.set_confirmed(c, now);
            return;
        }
        self.inflight = Some((self.generation, start(), now));
        // A ticket answered at once (the tests' fake) lands on this tick; a
        // thread's answer lands on a later one.
        self.collect(now);
    }

    /// The address the last `Open` answer proved, once.
    pub fn take_proof(&mut self) -> Option<PublicAddr> {
        self.fresh_proof.take()
    }

    pub fn snapshot(&self) -> Option<ReachView> {
        Some(ReachView {
            verdict: self.verdict?.as_str().into(),
            captive: self.confirmed,
            checked_ts: self.checked_ts?,
        })
    }

    fn collect(&mut self, now: f64) {
        let Some((generation, ticket, started)) = self.inflight.take() else {
            return;
        };
        let result = match ticket.try_take() {
            Some(r) => r,
            None if now - started > INFLIGHT_MAX_S => Reach {
                verdict: Verdict::Silent,
                proof: None,
            },
            None => {
                self.inflight = Some((generation, ticket, started));
                return;
            }
        };
        if generation != self.generation {
            return; // answered a question we stopped asking
        }
        self.verdict = Some(result.verdict);
        self.checked_ts = Some(now as i64);
        if result.verdict == Verdict::Open {
            self.strikes = 0;
            self.fresh_proof = result.proof;
        } else if !explained_by_names(result.verdict, self.names.0, self.names.1) {
            self.strikes += 1;
        }
        self.next = now
            + if result.verdict == Verdict::Open {
                RECHECK_OPEN_S
            } else {
                CHECK_EVERY_S
            };
        let c = captive(self.verdict, true, self.strikes, self.names.0, self.names.1);
        self.set_confirmed(c, now);
    }

    fn set_confirmed(&mut self, confirmed: bool, now: f64) {
        if confirmed && !self.confirmed {
            self.since = Some(now);
        }
        if !confirmed {
            self.since = None;
        }
        self.confirmed = confirmed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn silent() -> Reach {
        Reach {
            verdict: Verdict::Silent,
            proof: None,
        }
    }
    fn intercepted() -> Reach {
        Reach {
            verdict: Verdict::Intercepted,
            proof: None,
        }
    }
    fn unresolved() -> Reach {
        Reach {
            verdict: Verdict::Unresolved,
            proof: None,
        }
    }
    fn open() -> Reach {
        Reach {
            verdict: Verdict::Open,
            proof: Some(PublicAddr {
                ip: "203.0.113.9".into(),
                country: Some("IN".into()),
                colo: Some("BOM".into()),
            }),
        }
    }

    /// The reference's decision table, exactly.
    #[test]
    fn the_claim_needs_both_halves_two_strikes_and_no_dns_excuse() {
        use Verdict::*;
        // Neither half alone.
        assert!(
            !captive(Some(Silent), false, 5, false, false),
            "nothing answering"
        );
        assert!(!captive(None, true, 5, false, false), "no check yet");
        assert!(
            !captive(Some(Open), true, 5, false, false),
            "the internet answered"
        );
        // Two strikes.
        assert!(!captive(Some(Silent), true, 1, false, false));
        assert!(captive(Some(Silent), true, 2, false, false));
        assert!(captive(Some(Intercepted), true, 2, false, false));
        // Names explain unresolved where they have answered, or fail now.
        assert!(
            captive(Some(Unresolved), true, 2, false, false),
            "a portal that blocks DNS from the start"
        );
        assert!(!captive(Some(Unresolved), true, 2, true, false));
        assert!(!captive(Some(Unresolved), true, 2, false, true));
        // Silence is explained only by an open lookup failure.
        assert!(!captive(Some(Silent), true, 2, false, true));
        assert!(captive(Some(Silent), true, 2, true, false));
        // An intercepted answer is never explained.
        assert!(captive(Some(Intercepted), true, 2, true, true));
    }

    #[test]
    fn two_silent_checks_confirm_and_an_open_one_clears() {
        let mut w = CaptiveWatch::new();
        let mut t = 100.0;
        w.tick(t, true, false, false, || ReachTicket::ready(silent()));
        assert!(!w.confirmed(), "one failed fetch is a failed fetch");
        assert_eq!(w.snapshot().map(|s| s.verdict), Some("silent".into()));
        // Not due again for 30 s: no second check on the next tick.
        t += 1.0;
        w.tick(t, true, false, false, || panic!("not due"));
        assert!(!w.confirmed());
        t += CHECK_EVERY_S;
        w.tick(t, true, false, false, || ReachTicket::ready(silent()));
        assert!(w.confirmed());
        assert_eq!(w.since(), Some(t));
        assert_eq!(w.snapshot().map(|s| s.captive), Some(true));
        // Signed in: the internet answers, the claim ends, the address is
        // proven, and the next check is an hour away.
        t += CHECK_EVERY_S;
        w.tick(t, true, false, false, || ReachTicket::ready(open()));
        assert!(!w.confirmed());
        assert_eq!(w.since(), None);
        assert_eq!(w.take_proof().map(|p| p.ip), Some("203.0.113.9".into()));
        assert_eq!(w.take_proof(), None, "taken once");
        t += CHECK_EVERY_S;
        w.tick(t, true, false, false, || {
            panic!("open: hourly, not every 30 s")
        });
        t += RECHECK_OPEN_S;
        w.tick(t, true, false, false, || ReachTicket::ready(open()));
        assert!(!w.confirmed());
    }

    #[test]
    fn nothing_answering_drops_the_suspicion_rather_than_carrying_it_into_an_outage() {
        let mut w = CaptiveWatch::new();
        w.tick(100.0, true, false, false, || {
            ReachTicket::ready(intercepted())
        });
        w.tick(131.0, true, false, false, || {
            ReachTicket::ready(intercepted())
        });
        assert!(w.confirmed());
        w.tick(132.0, false, false, false, || {
            panic!("no check while nothing answers")
        });
        assert!(!w.confirmed(), "an outage is the arbiters' to call");
        // Back, and the strikes start over: one more silent check is not
        // yet a portal.
        w.tick(162.0, true, false, false, || {
            ReachTicket::ready(intercepted())
        });
        assert!(!w.confirmed());
    }

    #[test]
    fn a_new_network_starts_over_and_an_answer_to_the_old_question_is_dropped() {
        let mut w = CaptiveWatch::new();
        w.tick(100.0, true, false, false, || ReachTicket::ready(silent()));
        w.tick(131.0, true, false, false, || ReachTicket::ready(silent()));
        assert!(w.confirmed());
        // A check still out for the old network, answered after the move.
        let (tx, ticket) = ReachTicket::pending();
        w.request();
        assert!(!w.confirmed());
        assert_eq!(
            w.snapshot(),
            None,
            "the old verdict described another network"
        );
        w.tick(132.0, true, false, false, || ticket);
        let _ = tx.send(silent());
        w.tick(133.0, true, false, false, || panic!("one in flight"));
        // The stale answer counted for nothing: still one strike short even
        // after the next fresh one.
        w.tick(163.0, true, false, false, || ReachTicket::ready(silent()));
        assert_eq!(w.snapshot().map(|s| s.verdict), Some("silent".into()));
        w.tick(194.0, true, false, false, || ReachTicket::ready(silent()));
        assert!(w.confirmed());
    }

    #[test]
    fn names_failing_explain_silence_and_a_name_that_will_not_resolve_where_names_answered() {
        let mut w = CaptiveWatch::new();
        // A resolver dying on a working line: names answered here before.
        w.tick(
            100.0,
            true,
            true,
            false,
            || ReachTicket::ready(unresolved()),
        );
        w.tick(
            131.0,
            true,
            true,
            false,
            || ReachTicket::ready(unresolved()),
        );
        assert!(!w.confirmed(), "DNS, not a portal");
        // A portal that blocks DNS from the moment you join: names never
        // answered on this network.
        let mut p = CaptiveWatch::new();
        p.tick(100.0, true, false, false, || {
            ReachTicket::ready(unresolved())
        });
        p.tick(131.0, true, false, false, || {
            ReachTicket::ready(unresolved())
        });
        assert!(p.confirmed());
        // Silence while a lookup failure is open is the resolver's.
        let mut s = CaptiveWatch::new();
        s.tick(100.0, true, true, true, || ReachTicket::ready(silent()));
        s.tick(131.0, true, true, true, || ReachTicket::ready(silent()));
        assert!(!s.confirmed());
    }

    #[test]
    fn a_check_that_never_answers_is_read_as_silence_after_its_budget() {
        let mut w = CaptiveWatch::new();
        let (_tx, ticket) = ReachTicket::pending();
        w.tick(100.0, true, false, false, || ticket);
        w.tick(110.0, true, false, false, || panic!("still in flight"));
        assert_eq!(w.snapshot(), None);
        w.tick(100.0 + INFLIGHT_MAX_S + 1.0, true, false, false, || {
            panic!("collected first")
        });
        assert_eq!(w.snapshot().map(|s| s.verdict), Some("silent".into()));
    }
}
