//! This computer's own traffic beside the line
//! (design/own-traffic.md).
//!
//! A slow evening is sometimes this machine's own download. The agent has
//! counted this machine's bytes since the first release, for the load tag;
//! this module turns them into one signal every surface reads:
//!
//! * the rate each way over [`WINDOW_S`], on the interface the default
//!   route leaves by (the physical one: through a VPN the tunnel's bytes
//!   are already in it, so they are counted once);
//! * the line: the newest passed speed check on this network that Speed
//!   would still count (`score::speed_from_history`'s window: the last
//!   three hours and since the last band change), kept past the three
//!   hours only through a transfer that began while it was fresh and put
//!   off the check that would have replaced it ([`BusyStretch`]);
//! * each direction's share of the line, and a level: `busy` at a tenth of
//!   the line, `most` at [`most_share`] of it. With no line there is no
//!   share and no `most`, only a rate above [`NO_LINE_FLOOR_MBPS`].
//!
//! The agent's own speed check is not this computer's traffic for this
//! purpose: the daemon takes no reading while one runs and starts the
//! window again after it, so its bytes are never inside a difference.
//!
//! Pure, so every rule is a unit test; the daemon feeds it counters and
//! the store's checks.

use std::collections::VecDeque;

use hopsense_core::leg::UNWATCHED_AFTER_S;
use hopsense_core::load;
use hopsense_core::platform::Counters;
use hopsense_core::score::{SPEED_FRESH_S, SpeedCheck};
use serde::{Deserialize, Serialize};

/// The window the rates are taken over. Long enough that a page load or a
/// short burst (a second at the line's full rate) is not "busy", short
/// enough that a download shows within a dozen seconds of starting and
/// goes soon after it stops. Four of the load tag's three-second windows.
pub const WINDOW_S: f64 = 12.0;
/// With no line to compare with, a direction is busy from this rate: one
/// 1080p stream, the published requirement on both large services, which
/// is the streaming profile's own `fail` anchor (`spec/apps.json`). Below
/// it a computer is doing something, and nothing that fills a line.
pub const NO_LINE_FLOOR_MBPS: f64 = 5.0;
/// How many counter readings the window keeps at most: a tick is half a
/// second, so this is twice the window and never grows without bound.
const MAX_SAMPLES: usize = 64;

/// The share of the line at which this computer is using most of it, from
/// `verdict.json`'s `own_traffic` block, since it decides a sentence.
pub fn most_share() -> f64 {
    crate::tray::verdict::spec().own_traffic.most_share
}

/// How long `most` must have held before the tray names this computer as
/// the cause: the minute the index's latency is read from.
pub fn sustained_s() -> f64 {
    crate::tray::verdict::spec().own_traffic.sustained_s
}

/// The line this computer's traffic is compared with: the newest passed
/// check on this network that Speed would still count, each direction.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Line {
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    /// When the check that gave `down_mbps` ran.
    pub at: Option<f64>,
}

/// The line from a network's passed checks, newest first, as
/// `Store::speed_history` returns them. Only checks Speed would still
/// count: none older than `SPEED_FRESH_S`, and none made on another link
/// than this one, by Speed's own rule (`score::speed_check_on_link`: the
/// band the check ran on against the band now, or for a check that says
/// no band, not from before `link_since`, the last band change). A check
/// from another link described a line this machine is no longer on, and a
/// share of it would be a share of the wrong thing.
///
/// `busy_since` is the start of this computer's unbroken traffic once a
/// check has been put off for it ([`BusyStretch::since`]). A check still
/// fresh when that stretch began stays the line while it lasts: no
/// scheduled check runs over this computer's own traffic, so during a long
/// transfer nothing newer can replace it, and losing the line then would
/// hand the delay the transfer causes to a hop. Only this rule reads it;
/// Speed still counts nothing past its three hours.
pub fn line_of(
    history: &[SpeedCheck],
    now: f64,
    link_since: Option<f64>,
    band_now: Option<u32>,
    busy_since: Option<f64>,
) -> Line {
    let fresh_from = match busy_since {
        Some(since) => f64::min(now, since) - SPEED_FRESH_S,
        None => now - SPEED_FRESH_S,
    };
    let mut fresh = history.iter().filter(|c| {
        c.ts >= fresh_from
            && c.ts <= now
            && hopsense_core::score::speed_check_on_link(c, link_since, band_now)
    });
    let Some(newest) = fresh.clone().next() else {
        return Line::default();
    };
    Line {
        down_mbps: Some(newest.down_mbps).filter(|m| *m > 0.0),
        up_mbps: fresh.find_map(|c| c.up_mbps).filter(|m| *m > 0.0),
        at: Some(newest.ts),
    }
}

/// This computer's own traffic without a break, as the content check's
/// deferral judges it (above the busy floor within its quiet time), and
/// whether a check was put off for it. What lets [`line_of`] keep a line
/// past its three hours, and nothing else.
///
/// A break ends it: the machine going quiet, a look missed for longer than
/// `leg::UNWATCHED_AFTER_S` (a sleep, a gap, a pause, which runs no
/// looks), the clock stepping back, or another network. The deferral
/// giving up every half hour is not a break: the traffic it gave up on is
/// still the same traffic.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BusyStretch(Option<Stretch>);

#[derive(Clone, Debug, PartialEq)]
struct Stretch {
    since: f64,
    /// The last look that saw it.
    seen: f64,
    network: Option<String>,
    /// A due check was put off for this traffic.
    put_off: bool,
}

impl Stretch {
    fn watched(&self, now: f64) -> bool {
        now >= self.seen && now - self.seen <= UNWATCHED_AFTER_S
    }
}

impl BusyStretch {
    /// One look: `busy` is the deferral's own test, on `network`.
    pub fn observe(&mut self, now: f64, busy: bool, network: Option<&str>) {
        match self.0.as_mut() {
            Some(s) if busy && s.watched(now) && s.network.as_deref() == network => s.seen = now,
            _ => {
                self.0 = busy.then(|| Stretch {
                    since: now,
                    seen: now,
                    network: network.map(str::to_owned),
                    put_off: false,
                })
            }
        }
    }

    /// A due check was put off for this computer's traffic.
    pub fn put_off(&mut self) {
        if let Some(s) = self.0.as_mut() {
            s.put_off = true;
        }
    }

    /// Since when this computer has been busy without a break, once a
    /// check has been put off for it and while the stretch is still being
    /// looked at.
    pub fn since(&self, now: f64) -> Option<f64> {
        self.0
            .as_ref()
            .filter(|s| s.put_off && s.watched(now))
            .map(|s| s.since)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    #[default]
    Quiet,
    Busy,
    Most,
}

/// This computer's traffic as `live.json` carries it (`own_traffic`) and
/// the snapshot hands the tray.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// The seconds the rates were taken over.
    pub window_s: f64,
    /// Megabits a second each way, on the physical interface.
    pub down_mbps: f64,
    pub up_mbps: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_down_mbps: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_up_mbps: Option<f64>,
    /// When the check that gave the line ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_at: Option<f64>,
    /// Each direction's rate over its line, when there is a line that way.
    /// Above 1 is possible and honest: a line faster now than its check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub down_share: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub up_share: Option<f64>,
    /// Which directions are busy, so a surface names only those.
    pub down_busy: bool,
    pub up_busy: bool,
    pub level: Level,
    /// Since when `most` has held without a break, judged at each reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub most_since: Option<f64>,
}

impl Reading {
    /// The reading for these rates against this line. `most_since` is the
    /// previous reading's, carried while `most` holds and dropped the
    /// moment it does not.
    pub fn new(
        now: f64,
        (down_mbps, up_mbps): (f64, f64),
        line: Line,
        most_since: Option<f64>,
    ) -> Reading {
        let (down_share, down_busy) = direction(down_mbps, line.down_mbps);
        let (up_share, up_busy) = direction(up_mbps, line.up_mbps);
        let most_of = |share: Option<f64>| share.is_some_and(|s| s >= most_share());
        let (down_most, up_most) = (most_of(down_share), most_of(up_share));
        let most = down_most || up_most;
        // Most of a line under the fixed floor (a line slower than about
        // 1.4 Mbps) is still busy that way, so a surface has a direction
        // to name.
        let (down_busy, up_busy) = (down_busy || down_most, up_busy || up_most);
        let level = if most {
            Level::Most
        } else if down_busy || up_busy {
            Level::Busy
        } else {
            Level::Quiet
        };
        Reading {
            window_s: WINDOW_S,
            down_mbps,
            up_mbps,
            line_down_mbps: line.down_mbps,
            line_up_mbps: line.up_mbps,
            line_at: line.at,
            down_share,
            up_share,
            down_busy,
            up_busy,
            level,
            most_since: if most {
                Some(most_since.unwrap_or(now))
            } else {
                None
            },
        }
    }

    /// Anything worth saying: busy or most.
    pub fn busy(&self) -> bool {
        self.level != Level::Quiet
    }

    /// Most of the line, held without a break for `sustained_s` at `now`:
    /// what the tray's case and nothing else waits for.
    pub fn most_sustained(&self, now: f64) -> bool {
        self.level == Level::Most && self.most_since.is_some_and(|t| now - t >= sustained_s())
    }
}

/// One direction: its share of the line when there is a line, and whether
/// it is busy. With a line, busy from a tenth of it and never below the
/// fixed floor, which is `load::busy_floor_bps` per direction: the same
/// "carrying traffic" the load tag already uses. Without one, from
/// [`NO_LINE_FLOOR_MBPS`], and no share at all.
fn direction(mbps: f64, line: Option<f64>) -> (Option<f64>, bool) {
    match line.filter(|l| *l > 0.0) {
        Some(line) => {
            let floor_mbps = load::busy_floor_bps(Some(line)) * 8.0 / 1_000_000.0;
            (Some(mbps / line), mbps >= floor_mbps)
        }
        None => (None, mbps >= NO_LINE_FLOOR_MBPS),
    }
}

/// The counter readings of the last [`WINDOW_S`], and the rate over them
/// once the window is full.
#[derive(Debug, Default)]
pub struct Window {
    samples: VecDeque<(f64, Counters)>,
}

impl Window {
    /// Start over: nothing before this moment may be in a difference.
    pub fn reset(&mut self) {
        self.samples.clear();
    }

    /// Take a reading. The rates each way in megabits a second, once the
    /// readings span the whole window; `None` until then, and from a fresh
    /// start after a counter that went backwards (an interface that
    /// bounced), rather than a spike from the difference.
    pub fn sample(&mut self, now: f64, c: Counters) -> Option<(f64, f64)> {
        if let Some((_, last)) = self.samples.back() {
            if c.rx_bytes < last.rx_bytes || c.tx_bytes < last.tx_bytes {
                self.samples.clear();
            }
        }
        self.samples.push_back((now, c));
        // Keep the newest reading at or before the window's start, so the
        // difference spans the whole window.
        while self.samples.len() > 2 && self.samples[1].0 <= now - WINDOW_S {
            self.samples.pop_front();
        }
        while self.samples.len() > MAX_SAMPLES {
            self.samples.pop_front();
        }
        let (t0, a) = *self.samples.front()?;
        let dt = now - t0;
        // A quarter second of slack for a tick that lands early.
        if dt < WINDOW_S - 0.25 {
            return None;
        }
        let mbps = |now: u64, before: u64| (now - before) as f64 * 8.0 / dt / 1_000_000.0;
        Some((mbps(c.rx_bytes, a.rx_bytes), mbps(c.tx_bytes, a.tx_bytes)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(ts: f64, down: f64, up: Option<f64>) -> SpeedCheck {
        SpeedCheck {
            ts,
            down_mbps: down,
            up_mbps: up,
            band_mhz: None,
        }
    }

    /// The line is a check made on the band the link is on now, as Speed
    /// counts it: a mesh that moved the laptop to 2.4 GHz and back two
    /// minutes ago cut every check at that band change, and with no line
    /// "most of your line" could not be said until two new checks had run.
    #[test]
    fn the_line_is_a_check_made_on_the_band_the_link_is_on_now() {
        let now = 1_000_000.0;
        let on = |ts: f64, down: f64, band: u32| SpeedCheck {
            band_mhz: Some(band),
            ..check(ts, down, Some(20.0))
        };
        // Newest first: one made on 2.4 GHz during the excursion, one on
        // 5 GHz before it. The band last changed two minutes ago.
        let history = [on(now - 200.0, 30.0, 2437), on(now - 1_800.0, 200.0, 5180)];
        let back = Some(now - 120.0);
        // Back on 5 GHz: the 5 GHz check is the line, not the 2.4 GHz one.
        let l = line_of(&history, now, back, Some(5180), None);
        assert_eq!((l.down_mbps, l.at), (Some(200.0), Some(now - 1_800.0)));
        // Still on 2.4 GHz: only the check made there.
        let l = line_of(&history, now, back, Some(2437), None);
        assert_eq!((l.down_mbps, l.at), (Some(30.0), Some(now - 200.0)));
        // A link that says no band (a cable) keeps the cut at the change.
        assert_eq!(line_of(&history, now, back, None, None), Line::default());
        // And a check that says no band is cut there whatever the link says.
        let old = [check(now - 1_800.0, 200.0, Some(20.0))];
        assert_eq!(line_of(&old, now, back, Some(5180), None), Line::default());
    }

    fn line(down: f64, up: f64) -> Line {
        Line {
            down_mbps: Some(down),
            up_mbps: Some(up),
            at: Some(0.0),
        }
    }

    fn counters(rx: u64, tx: u64) -> Counters {
        Counters {
            rx_bytes: rx,
            tx_bytes: tx,
            ..Counters::default()
        }
    }

    /// The share is per direction, against that direction's line; busy is
    /// a tenth of it, most is seven tenths of it in either direction.
    #[test]
    fn the_share_decides_busy_and_most_each_way() {
        let line = line(100.0, 20.0);
        let quiet = Reading::new(0.0, (5.0, 1.0), line, None);
        assert_eq!(quiet.level, Level::Quiet, "5 % down, 5 % up");
        assert_eq!(quiet.down_share, Some(0.05));
        assert_eq!(quiet.up_share, Some(0.05));
        assert!(!quiet.busy());

        let busy = Reading::new(0.0, (12.0, 0.5), line, None);
        assert_eq!(busy.level, Level::Busy, "12 % of the line down");
        assert!(busy.down_busy && !busy.up_busy);

        let most = Reading::new(0.0, (82.0, 0.5), line, None);
        assert_eq!(most.level, Level::Most, "82 % of the line down");
        assert_eq!(most.most_since, Some(0.0));

        // Most is either direction: a backup filling the upload.
        let backup = Reading::new(0.0, (1.0, 15.0), line, None);
        assert_eq!(backup.level, Level::Most, "75 % of the upload");
        assert!(backup.up_busy && !backup.down_busy);

        // A line faster now than its check: a share above one is still most.
        let over = Reading::new(0.0, (130.0, 0.0), line, None);
        assert_eq!(over.level, Level::Most);
        assert!(over.down_share.unwrap() > 1.0);

        // The edges themselves count.
        assert_eq!(
            Reading::new(0.0, (10.0, 0.0), line, None).level,
            Level::Busy
        );
        assert_eq!(
            Reading::new(0.0, (70.0, 0.0), line, None).level,
            Level::Most
        );
        assert_eq!(
            Reading::new(0.0, (9.9, 0.0), line, None).level,
            Level::Quiet
        );
    }

    /// A tenth of a slow line is not a load: the fixed floor (1 Mbps) holds
    /// under it, as it does for the load tag.
    #[test]
    fn a_slow_line_keeps_the_fixed_floor() {
        let slow = line(5.0, 1.0);
        assert_eq!(
            Reading::new(0.0, (0.8, 0.0), slow, None).level,
            Level::Quiet,
            "16 % of a 5 Mbps line is under a megabit"
        );
        assert_eq!(Reading::new(0.0, (1.2, 0.0), slow, None).level, Level::Busy);
        assert_eq!(Reading::new(0.0, (4.0, 0.0), slow, None).level, Level::Most);
        // Most of a line under a megabit and a half is under the floor, and
        // still names its direction.
        let crawl = Reading::new(0.0, (0.0, 0.8), line(1.0, 1.0), None);
        assert_eq!(crawl.level, Level::Most);
        assert!(crawl.up_busy && !crawl.down_busy);
    }

    /// No line means no share and no most, whatever the rate: only the
    /// absolute floor says busy.
    #[test]
    fn no_line_means_no_share_and_no_most() {
        let none = Line::default();
        let r = Reading::new(0.0, (400.0, 50.0), none, None);
        assert_eq!(r.level, Level::Busy, "a lot of traffic, but of what?");
        assert_eq!(r.down_share, None);
        assert_eq!(r.up_share, None);
        assert_eq!(r.most_since, None);
        assert!(!r.most_sustained(1_000.0));
        assert_eq!(
            Reading::new(0.0, (4.9, 4.9), none, None).level,
            Level::Quiet,
            "under one HD stream each way"
        );
        assert_eq!(Reading::new(0.0, (0.0, 5.0), none, None).level, Level::Busy);
        // A line one way only: that way has a share, the other the floor.
        let down_only = Line {
            down_mbps: Some(100.0),
            up_mbps: None,
            at: Some(0.0),
        };
        let r = Reading::new(0.0, (2.0, 30.0), down_only, None);
        assert_eq!(r.down_share, Some(0.02));
        assert_eq!(r.up_share, None);
        assert_eq!(r.level, Level::Busy, "30 Mbps up is busy, and of no line");
    }

    /// Most is judged without a break: a dip below it starts the clock
    /// again, and the case waits for the minute.
    #[test]
    fn most_must_hold_for_the_minute() {
        let line = line(100.0, 20.0);
        let a = Reading::new(100.0, (80.0, 0.0), line, None);
        let b = Reading::new(130.0, (80.0, 0.0), line, a.most_since);
        assert_eq!(b.most_since, Some(100.0));
        assert!(!b.most_sustained(130.0), "half a minute");
        let c = Reading::new(160.0, (80.0, 0.0), line, b.most_since);
        assert!(c.most_sustained(160.0), "a minute");
        let dip = Reading::new(162.0, (60.0, 0.0), line, c.most_since);
        assert_eq!(dip.level, Level::Busy);
        assert_eq!(dip.most_since, None);
        let back = Reading::new(164.0, (80.0, 0.0), line, dip.most_since);
        assert_eq!(back.most_since, Some(164.0), "the clock starts again");
        assert!(!back.most_sustained(200.0));
    }

    /// The line is the newest check Speed would still count: three hours,
    /// and nothing from before the band change.
    #[test]
    fn the_line_is_the_newest_check_speed_would_count() {
        let now = 50_000.0;
        let history = [
            check(now - 600.0, 180.0, None),
            check(now - 4_000.0, 200.0, Some(40.0)),
            check(now - 20_000.0, 90.0, Some(30.0)),
        ];
        let l = line_of(&history, now, None, None, None);
        assert_eq!(l.down_mbps, Some(180.0), "the newest down");
        assert_eq!(
            l.up_mbps,
            Some(40.0),
            "the newest up, from a check with one"
        );
        assert_eq!(l.at, Some(now - 600.0));
        // Nothing fresh: no line, not the old one.
        assert_eq!(
            line_of(&history[2..], now, None, None, None),
            Line::default()
        );
        // A band change since the newest: no line until a check runs.
        assert_eq!(
            line_of(&history, now, Some(now - 300.0), None, None),
            Line::default()
        );
        // A band change between them: only the newer counts.
        let l = line_of(&history, now, Some(now - 1_000.0), None, None);
        assert_eq!(l.down_mbps, Some(180.0));
        assert_eq!(l.up_mbps, None, "the upload came from before the change");
        // A check from the future (a clock set back) is not the line.
        assert_eq!(
            line_of(
                &[check(now + 60.0, 100.0, Some(10.0))],
                now,
                None,
                None,
                None
            ),
            Line::default()
        );
    }

    /// Through a transfer that began while the newest check was fresh, and
    /// put a check off, that check stays the line past its three hours;
    /// one that was already stale when the transfer began does not come
    /// back, and the band change still cuts it.
    #[test]
    fn a_transfer_keeps_the_line_it_began_with() {
        let now = 50_000.0;
        let history = [
            check(now - 4.0 * 3600.0, 200.0, Some(40.0)),
            check(now - 9.0 * 3600.0, 90.0, Some(30.0)),
        ];
        assert_eq!(line_of(&history, now, None, None, None), Line::default());
        // Busy since an hour after the check, fresh then.
        let kept = line_of(&history, now, None, None, Some(now - 3.0 * 3600.0));
        assert_eq!(kept.down_mbps, Some(200.0));
        assert_eq!(kept.up_mbps, Some(40.0));
        assert_eq!(kept.at, Some(now - 4.0 * 3600.0));
        // Busy since just after it went stale: nothing.
        assert_eq!(
            line_of(&history, now, None, None, Some(now - 0.9 * 3600.0)),
            Line::default()
        );
        // The check older still is never revived by a long stretch: the
        // newest check is the line, whatever its age.
        let long = line_of(&history, now, None, None, Some(now - 6.5 * 3600.0));
        assert_eq!(long.at, Some(now - 4.0 * 3600.0));
        // A band change since the check: no line, transfer or not.
        assert_eq!(
            line_of(
                &history,
                now,
                Some(now - 3.5 * 3600.0),
                None,
                Some(now - 3.0 * 3600.0)
            ),
            Line::default()
        );
        // A fresh check is the line as before.
        let fresh = [check(now - 600.0, 180.0, None)];
        assert_eq!(
            line_of(&fresh, now, None, None, Some(now - 3.0 * 3600.0)),
            line_of(&fresh, now, None, None, None)
        );
    }

    /// The stretch counts only once a check was put off for it, survives
    /// the deferral's half-hourly give-up (nothing here resets on it), and
    /// ends at a quiet look, a missed look, a clock stepped back and
    /// another network.
    #[test]
    fn a_busy_stretch_ends_at_any_break() {
        let start = 1_000.0;
        let run = |b: &mut BusyStretch, from: f64, to: f64, net: &str| {
            let mut t = from;
            while t <= to {
                b.observe(t, true, Some(net));
                t += 0.5;
            }
        };
        let mut b = BusyStretch::default();
        run(&mut b, start, start + 60.0, "a");
        assert_eq!(b.since(start + 60.0), None, "no check put off yet");
        b.put_off();
        assert_eq!(b.since(start + 60.0), Some(start));
        // Hours of looks, unbroken: the same start.
        run(&mut b, start + 60.5, start + 4.0 * 3600.0, "a");
        assert_eq!(b.since(start + 4.0 * 3600.0), Some(start));
        // Unlooked at for longer than a look may be missed: not since.
        assert_eq!(
            b.since(start + 4.0 * 3600.0 + UNWATCHED_AFTER_S + 1.0),
            None
        );

        // Quiet.
        let mut q = b.clone();
        q.observe(start + 4.0 * 3600.0 + 0.5, false, Some("a"));
        assert_eq!(q, BusyStretch::default());
        // A gap, then busy again: a new stretch, no check put off for it.
        let mut g = b.clone();
        g.observe(start + 4.0 * 3600.0 + 30.0, true, Some("a"));
        assert_eq!(g.since(start + 4.0 * 3600.0 + 30.0), None);
        g.put_off();
        assert_eq!(
            g.since(start + 4.0 * 3600.0 + 30.0),
            Some(start + 4.0 * 3600.0 + 30.0)
        );
        // The clock stepped back.
        let mut c = b.clone();
        c.observe(start + 4.0 * 3600.0 - 10.0, true, Some("a"));
        c.put_off();
        assert_eq!(
            c.since(start + 4.0 * 3600.0 - 10.0),
            Some(start + 4.0 * 3600.0 - 10.0)
        );
        // Another network.
        let mut n = b.clone();
        n.observe(start + 4.0 * 3600.0 + 0.5, true, Some("b"));
        assert_eq!(n.since(start + 4.0 * 3600.0 + 0.5), None);
        // Putting off with no stretch open opens nothing.
        let mut e = BusyStretch::default();
        e.put_off();
        assert_eq!(e, BusyStretch::default());
    }

    /// The window publishes only once it is full, and spans all of it.
    #[test]
    fn the_window_needs_its_whole_length() {
        let mut w = Window::default();
        let mut rx = 0u64;
        let mut t = 0.0;
        // 1.25 MB a second down: 10 Mbps.
        let mut last = None;
        for _ in 0..40 {
            last = w.sample(t, counters(rx, 0));
            if t < WINDOW_S - 0.25 {
                assert_eq!(last, None, "not yet a window at {t}");
            }
            rx += 625_000;
            t += 0.5;
        }
        let (down, up) = last.expect("a full window");
        assert!((down - 10.0).abs() < 0.01, "{down}");
        assert_eq!(up, 0.0);
        assert!(
            w.samples.len() <= 27,
            "the window does not grow: {}",
            w.samples.len()
        );
    }

    /// A burst is diluted over the window: one second at 200 Mbps is not a
    /// computer using the line.
    #[test]
    fn a_burst_is_not_busy() {
        let mut w = Window::default();
        let mut rx = 0u64;
        let mut out = None;
        for i in 0..=24 {
            if i == 20 || i == 21 {
                rx += 12_500_000; // 25 MB in a second
            }
            out = w.sample(i as f64 * 0.5, counters(rx, 0));
        }
        let (down, _) = out.unwrap();
        let r = Reading::new(12.0, (down, 0.0), line(300.0, 30.0), None);
        assert!(down < 20.0, "{down}");
        assert_eq!(r.level, Level::Quiet);
    }

    /// A counter that goes backwards starts the window over: no reading
    /// until it is full again, and never a spike.
    #[test]
    fn a_bounced_interface_starts_the_window_over() {
        let mut w = Window::default();
        for i in 0..30 {
            w.sample(i as f64 * 0.5, counters(10_000_000 + i * 100_000, 0));
        }
        assert!(w.sample(15.0, counters(100, 0)).is_none(), "reset");
        assert!(
            w.sample(20.0, counters(200, 0)).is_none(),
            "five seconds in"
        );
        assert!(w.sample(27.0, counters(300, 0)).is_some(), "full again");
        w.reset();
        assert!(w.sample(28.0, counters(400, 0)).is_none());
    }
}
