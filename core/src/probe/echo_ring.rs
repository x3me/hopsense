//! The requests the system's ICMP helper holds for the single ICMP probe on
//! Windows (`IcmpSendEcho2`, `icmp_windows`), as bookkeeping with no system
//! call in it, so that it compiles and is tested on every platform.
//!
//! Each request has a slot: on Windows its own event and reply buffer, which
//! the system writes into when it completes the request. Two things are kept
//! apart, as in the paired probe's Windows loop (`pair`): whether a
//! request's sample is decided, and whether its slot is free. The sample is
//! decided by the answer, by a failure, or by the reference's grace running
//! out (a loss, stamped at the send). The slot is free only once the system
//! has completed the request, or once the slot is retired with a new event
//! and a new buffer. So a slot the system may still write into is never
//! handed to the next request: with none free the tick is skipped, which is
//! neither a sample nor a loss.

use std::time::{Duration, Instant};

use crate::round::round_half_even;

/// The timeout handed to the system with a request, from the reference's
/// grace for a pending probe at the interval in force at that send: a
/// quarter second inside it, so the system answers or times out the request
/// before the grace closes its sample without it, and never under half a
/// second. The single probe and the paired probe both send with it.
pub fn helper_timeout_ms(grace_s: f64) -> u32 {
    ((grace_s - 0.25).max(0.5) * 1000.0) as u32
}

/// Requests in flight at once: enough for one request a tick at the fastest
/// cadence (`PING_INTERVAL_FLOOR_S`, 0.2 s) while each is held for its
/// grace (1.5 s there), a second past it ([`HELD_PAST_GRACE_S`]) and one
/// wait of the loop ([`super::REPLY_WAIT_MAX`]), with the tick being sent:
/// fifteen, so sixteen. Whatever the interval was at the thread's start,
/// since a benched instrument is sped up when it is seated.
/// `WaitForMultipleObjects` takes up to 64.
pub const SLOTS: usize = 16;

/// A reply buffer in 8-byte words, so `ICMP_ECHO_REPLY` is read aligned.
/// Microsoft's page for `IcmpSendEcho2` asks for at least one reply, the
/// request's data and 8 bytes for an ICMP error (80 bytes here); 256 leaves
/// room to spare.
pub const REPLY_WORDS: usize = 32;

/// How long past the grace a request the system still holds is kept before
/// its slot is let go (`retire`). The system's own timeout ends before the
/// grace ([`helper_timeout_ms`]), so this is for a request it never
/// completes. The documentation promises the event when an answer arrives
/// and says nothing of a timeout.
pub const HELD_PAST_GRACE_S: f64 = 1.0;

/// How far our own clock may run ahead of the system's round trip before the
/// difference is a freeze of this thread rather than scheduling.
pub const STALL_SLACK_MS: f64 = 500.0;

/// The round trip to publish. Ours, to the tenth of a millisecond, unless it
/// ran past the system's own `RoundTripTime` (whole milliseconds, taken when
/// the reply arrived) by more than [`STALL_SLACK_MS`]: then this thread read
/// the reply late, and our figure is the freeze, not the network.
pub fn reply_rtt_ms(measured_ms: f64, system_ms: Option<f64>) -> f64 {
    match system_ms {
        Some(sys) if measured_ms > sys + STALL_SLACK_MS => sys,
        _ => measured_ms,
    }
}

/// How a request the system completed ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    /// An echo reply, with the system's own round trip in milliseconds.
    Echo { system_ms: f64 },
    /// A timeout, an ICMP error about the echo, or no answer attached.
    NoEcho,
}

/// What a request writes into the series: `(time, round trip or None)`.
pub type Sample = (f64, Option<f64>);

#[derive(Clone, Copy, Debug)]
struct Flight {
    sent: Instant,
    wall: f64,
    /// Its sample is still to be decided.
    open: bool,
}

/// The slots and the requests in them.
#[derive(Debug)]
pub struct Ring {
    slots: [Option<Flight>; SLOTS],
}

impl Default for Ring {
    fn default() -> Self {
        Self::new()
    }
}

impl Ring {
    pub fn new() -> Ring {
        Ring {
            slots: [None; SLOTS],
        }
    }

    /// A slot no request is held in, or `None`: every slot is still the
    /// system's, and the tick is skipped.
    pub fn free(&self) -> Option<usize> {
        self.slots.iter().position(Option::is_none)
    }

    /// The request in slot `i` reached the system at `sent` (`wall` on the
    /// wall clock). A refused send is never recorded here: it holds no slot
    /// and writes no sample.
    pub fn sent(&mut self, i: usize, sent: Instant, wall: f64) {
        self.slots[i] = Some(Flight {
            sent,
            wall,
            open: true,
        });
    }

    /// The slots whose requests the system holds, to wait on.
    pub fn held(&self) -> Vec<usize> {
        (0..SLOTS).filter(|&i| self.slots[i].is_some()).collect()
    }

    /// Requests whose sample is still to be decided.
    pub fn open(&self) -> usize {
        self.slots.iter().flatten().filter(|f| f.open).count()
    }

    /// The system completed the request in slot `i`, read at `at` (`wall`
    /// on the wall clock). The slot is free again. The sample, if the
    /// request's was still open: an answer is timed from its own send to
    /// `at` ([`reply_rtt_ms`]) and stamped `wall`; anything else is a loss
    /// stamped at the send.
    pub fn completed(
        &mut self,
        i: usize,
        at: Instant,
        wall: f64,
        outcome: Outcome,
    ) -> Option<Sample> {
        let f = self.slots[i].take()?;
        if !f.open {
            return None;
        }
        Some(match outcome {
            Outcome::Echo { system_ms } => {
                let ours = at.saturating_duration_since(f.sent).as_secs_f64() * 1000.0;
                let rtt = reply_rtt_ms(ours, Some(system_ms));
                (wall, Some(round_half_even(rtt, 3)))
            }
            Outcome::NoEcho => (f.wall, None),
        })
    }

    /// The reference's grace rule: every open request older than `grace_s`
    /// is a loss, stamped at its send. Its slot stays the system's until it
    /// completes the request or the slot is retired.
    pub fn expire(&mut self, now: Instant, grace_s: f64) -> Vec<f64> {
        let mut lost = Vec::new();
        for f in self.slots.iter_mut().flatten() {
            if f.open && now.saturating_duration_since(f.sent).as_secs_f64() > grace_s {
                f.open = false;
                lost.push(f.wall);
            }
        }
        lost
    }

    /// When the oldest open request's grace runs out and [`Ring::expire`]
    /// calls it lost: how long an answer is worth waiting for.
    pub fn next_expiry(&self, grace_s: f64) -> Option<Instant> {
        let grace = Duration::from_secs_f64(grace_s.max(0.0));
        self.slots
            .iter()
            .flatten()
            .filter(|f| f.open)
            .map(|f| f.sent + grace)
            .min()
    }

    /// Slots still held [`HELD_PAST_GRACE_S`] past the grace: the system
    /// has not completed their requests and they are to be retired. A slot
    /// stays held until [`Ring::retired`] or [`Ring::completed`] says
    /// otherwise.
    pub fn overdue(&self, now: Instant, grace_s: f64) -> Vec<usize> {
        (0..SLOTS)
            .filter(|&i| {
                self.slots[i].is_some_and(|f| {
                    now.saturating_duration_since(f.sent).as_secs_f64()
                        > grace_s + HELD_PAST_GRACE_S
                })
            })
            .collect()
    }

    /// Slot `i` has a new event and a new buffer: free, and its old request
    /// writes no sample (an open one is a loss, stamped at its send).
    pub fn retired(&mut self, i: usize) -> Option<f64> {
        let f = self.slots[i].take()?;
        f.open.then_some(f.wall)
    }

    /// This thread stalled: nobody watched the open requests' grace, so
    /// they are neither answered nor lost and write nothing. Their slots
    /// stay held until the system completes them.
    pub fn forget(&mut self) -> usize {
        let mut n = 0;
        for f in self.slots.iter_mut().flatten() {
            if f.open {
                f.open = false;
                n += 1;
            }
        }
        n
    }

    /// The probe stops: every open request is lost, as on every other
    /// backend. The slots stay held; their buffers are the system's.
    pub fn stop(&mut self) -> Vec<f64> {
        let mut lost = Vec::new();
        for f in self.slots.iter_mut().flatten() {
            if f.open {
                f.open = false;
                lost.push(f.wall);
            }
        }
        lost
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PING_INTERVAL_FLOOR_S, REPLY_WAIT_MAX, pending_grace_s};
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn full(t0: Instant) -> Ring {
        let mut r = Ring::new();
        for k in 0..SLOTS {
            let i = r.free().expect("a free slot");
            r.sent(i, t0 + ms(k as u64), k as f64);
        }
        r
    }

    /// The single probe handed every request a 1,000 ms timeout, so an echo
    /// answered after 1.4 s was a loss on Windows and a round trip on every
    /// other backend and in the paired probe.
    #[test]
    fn a_reply_at_1400_ms_at_the_default_cadence_is_inside_the_timeout() {
        let t = helper_timeout_ms(pending_grace_s(0.5));
        assert_eq!(t, 2000, "the grace, 2.25 s, less a quarter second");
        assert!(t > 1400);
        // Every cadence an ICMP instrument runs at, seated or benched.
        let mut interval = PING_INTERVAL_FLOOR_S;
        while interval <= 20.0 {
            let grace = pending_grace_s(interval);
            let t = helper_timeout_ms(grace) as f64;
            assert!(t >= 500.0, "{interval}: {t}");
            assert!(t < grace * 1000.0, "{interval}: the system ends first");
            interval += 0.1;
        }
    }

    #[test]
    fn the_ring_holds_every_request_in_flight_at_the_fastest_cadence() {
        let floor = PING_INTERVAL_FLOOR_S;
        let held_s =
            pending_grace_s(floor) + HELD_PAST_GRACE_S + REPLY_WAIT_MAX.as_secs_f64() + floor;
        let need = (held_s / floor).ceil() as usize;
        assert!(SLOTS >= need, "{SLOTS} slots for {need} requests");
        const { assert!(SLOTS <= 64, "WaitForMultipleObjects takes 64") };
    }

    /// One request a tick for a minute, started benched at ten times the
    /// fastest cadence and seated at it after ten seconds, the loop passing
    /// at each send or one wait later. Whether the system never completes a
    /// request or completes each at its timeout, no tick is skipped, and
    /// every request is a loss exactly once or still open.
    #[test]
    fn no_tick_is_skipped_at_the_fastest_cadence_whatever_the_system_holds() {
        for completes in [false, true] {
            let t0 = Instant::now();
            let mut ring = Ring::new();
            let mut due: Vec<(usize, u64)> = Vec::new();
            let (mut t, mut next_send) = (0u64, 0u64);
            let (mut sends, mut lost, mut skipped) = (0usize, 0usize, 0usize);
            while t < 60_000 {
                let interval = if t < 10_000 {
                    PING_INTERVAL_FLOOR_S * 10.0
                } else {
                    PING_INTERVAL_FLOOR_S
                };
                let grace = pending_grace_s(interval);
                let now = t0 + ms(t);
                if t >= next_send {
                    match ring.free() {
                        Some(i) => {
                            ring.sent(i, now, t as f64);
                            sends += 1;
                            due.push((i, t + helper_timeout_ms(grace) as u64));
                        }
                        None => skipped += 1,
                    }
                    next_send = t + (interval * 1000.0) as u64;
                }
                if completes {
                    for &(i, at) in due.iter().filter(|d| d.1 <= t) {
                        if ring
                            .completed(i, t0 + ms(at), at as f64, Outcome::NoEcho)
                            .is_some()
                        {
                            lost += 1;
                        }
                    }
                    due.retain(|d| d.1 > t);
                }
                lost += ring.expire(now, grace).len();
                for i in ring.overdue(now, grace) {
                    due.retain(|d| d.0 != i);
                    lost += usize::from(ring.retired(i).is_some());
                }
                t = next_send.min(t + REPLY_WAIT_MAX.as_millis() as u64);
            }
            assert_eq!(skipped, 0, "completes {completes}");
            assert_eq!(sends, lost + ring.open(), "completes {completes}");
        }
    }

    /// With every slot still the system's, nothing is taken from a request
    /// in flight to make room: the tick is skipped, no loss is written, and
    /// each request keeps its slot and its answer.
    #[test]
    fn with_no_slot_free_the_tick_is_skipped_and_nothing_is_lost() {
        let t0 = Instant::now();
        let mut r = full(t0);
        assert_eq!(r.free(), None);
        assert!(r.expire(t0 + ms(100), pending_grace_s(0.5)).is_empty());
        assert_eq!(r.held().len(), SLOTS);
        assert_eq!(r.open(), SLOTS);
        let answer = r.completed(0, t0 + ms(40), 9.0, Outcome::Echo { system_ms: 40.0 });
        assert_eq!(
            answer,
            Some((9.0, Some(40.0))),
            "the oldest kept its answer"
        );
        assert_eq!(r.free(), Some(0), "and its slot is free once answered");
    }

    #[test]
    fn a_reply_is_timed_from_its_own_send() {
        let t0 = Instant::now();
        let mut r = Ring::new();
        r.sent(0, t0, 1.0);
        r.sent(1, t0 + ms(200), 1.2);
        let b = r.completed(1, t0 + ms(250), 2.0, Outcome::Echo { system_ms: 50.0 });
        let a = r.completed(0, t0 + ms(300), 2.1, Outcome::Echo { system_ms: 300.0 });
        assert_eq!(b, Some((2.0, Some(50.0))));
        assert_eq!(a, Some((2.1, Some(300.0))));
    }

    /// An echo answered after 1.4 s at the default cadence is a round trip.
    #[test]
    fn an_answer_after_a_second_is_a_round_trip_not_a_loss() {
        let t0 = Instant::now();
        let grace = pending_grace_s(0.5);
        let mut r = Ring::new();
        r.sent(0, t0, 1.0);
        assert!(r.expire(t0 + ms(1400), grace).is_empty());
        let s = r.completed(0, t0 + ms(1400), 2.4, Outcome::Echo { system_ms: 1400.0 });
        assert_eq!(s, Some((2.4, Some(1400.0))));
    }

    /// Past the grace the request is a loss, once; the system's answer or
    /// timeout after it writes nothing and frees the slot.
    #[test]
    fn past_the_grace_a_request_is_lost_once_and_keeps_its_slot() {
        let t0 = Instant::now();
        let grace = pending_grace_s(0.5);
        let mut r = Ring::new();
        r.sent(0, t0, 1.0);
        assert_eq!(r.next_expiry(grace), Some(t0 + ms(2250)));
        assert_eq!(r.expire(t0 + ms(2300), grace), vec![1.0]);
        assert!(r.expire(t0 + ms(2400), grace).is_empty(), "once");
        assert_eq!(r.next_expiry(grace), None, "nothing open to wait for");
        assert_eq!(r.held(), vec![0], "still the system's");
        assert_ne!(r.free(), Some(0));
        let late = r.completed(0, t0 + ms(2500), 3.5, Outcome::Echo { system_ms: 2500.0 });
        assert_eq!(late, None);
        assert_eq!(r.free(), Some(0));
    }

    /// A slot is let go only a second past the grace, and then holds
    /// nothing: an answer for its old request finds no request.
    #[test]
    fn a_slot_is_retired_only_a_second_past_the_grace() {
        let t0 = Instant::now();
        let grace = pending_grace_s(0.5);
        let mut r = Ring::new();
        r.sent(3, t0, 1.0);
        assert!(r.overdue(t0 + ms(3200), grace).is_empty());
        assert_eq!(r.overdue(t0 + ms(3300), grace), vec![3]);
        assert_eq!(r.held(), vec![3], "overdue is not freed");
        assert_eq!(r.retired(3), Some(1.0), "an open request is a loss");
        assert_eq!(r.free(), Some(0));
        assert!(r.held().is_empty());
        let stale = r.completed(3, t0 + ms(3400), 4.4, Outcome::Echo { system_ms: 9.0 });
        assert_eq!(stale, None);
        r.sent(4, t0, 1.0);
        r.expire(t0 + ms(2300), grace);
        assert_eq!(r.retired(4), None, "a loss already written");
    }

    /// A stall of this thread is a seam, never loss: what was open writes
    /// nothing, at the grace or at its answer, and the slots stay the
    /// system's until it completes them.
    #[test]
    fn a_stall_forgets_the_samples_and_keeps_the_slots() {
        let t0 = Instant::now();
        let grace = pending_grace_s(0.5);
        let mut r = Ring::new();
        r.sent(0, t0, 1.0);
        r.sent(1, t0, 1.0);
        assert_eq!(r.forget(), 2);
        assert!(r.expire(t0 + ms(9000), grace).is_empty());
        assert_eq!(r.held(), vec![0, 1]);
        assert_eq!(r.free(), Some(2));
        let s = r.completed(0, t0 + ms(9000), 10.0, Outcome::Echo { system_ms: 8.0 });
        assert_eq!(s, None);
        assert_eq!(r.completed(1, t0 + ms(9000), 10.0, Outcome::NoEcho), None);
        assert!(r.held().is_empty());
    }

    /// A send the system refused never reached the wire: it holds no slot
    /// and writes nothing (design/blocked-and-no-network.md).
    #[test]
    fn a_refused_send_holds_no_slot_and_writes_nothing() {
        let t0 = Instant::now();
        let mut r = Ring::new();
        let i = r.free().unwrap();
        // The send is refused: `sent` is never called.
        assert_eq!(r.free(), Some(i));
        assert!(r.expire(t0 + ms(60_000), 2.25).is_empty());
        assert!(r.stop().is_empty());
        assert!(r.held().is_empty());
    }

    #[test]
    fn a_failure_is_a_loss_stamped_at_its_send() {
        let t0 = Instant::now();
        let mut r = Ring::new();
        r.sent(0, t0, 1.0);
        assert_eq!(
            r.completed(0, t0 + ms(30), 1.03, Outcome::NoEcho),
            Some((1.0, None))
        );
    }

    #[test]
    fn at_a_stop_what_is_open_is_lost_and_what_is_held_stays_held() {
        let t0 = Instant::now();
        let mut r = Ring::new();
        r.sent(0, t0, 1.0);
        r.sent(1, t0, 1.5);
        r.forget();
        r.sent(2, t0, 2.0);
        assert_eq!(r.stop(), vec![2.0]);
        assert_eq!(r.held(), vec![0, 1, 2]);
    }

    #[test]
    fn a_reply_read_after_a_freeze_takes_the_systems_round_trip() {
        assert_eq!(reply_rtt_ms(8.37, Some(8.0)), 8.37, "ours, normally");
        assert_eq!(
            reply_rtt_ms(9_412.0, Some(9.0)),
            9.0,
            "the freeze is not latency"
        );
        assert_eq!(reply_rtt_ms(400.0, None), 400.0);
        let t0 = Instant::now();
        let mut r = Ring::new();
        r.sent(0, t0, 1.0);
        let s = r.completed(0, t0 + ms(9412), 10.4, Outcome::Echo { system_ms: 9.0 });
        assert_eq!(s, Some((10.4, Some(9.0))));
    }
}
