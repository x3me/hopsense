//! `hopsense-agent peak`: press for a peak test from a terminal, the
//! Omarchy plugin's button and middle-click (design/modules.md).
//!
//! The command measures nothing itself. It leaves the running agent a
//! press (`hopsense_core::peak`'s `peak-request.json`) and, unless told not
//! to wait, follows what `live.json`'s `modules.peak` says about it until
//! its outcome: what it waits for, the part running, then the figures or
//! why there are none. Every platform: the engine is the agent's own.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use hopsense_core::peak::{self as p, Live};

/// How long the command waits for the running loop to take its press: the
/// loop looks once a second.
pub const PICKUP_S: f64 = 10.0;
/// And for the press to end: its wait, then two parts of about ten
/// seconds each, with room.
pub const RUN_S: f64 = p::WAIT_MAX_S + 120.0;
pub const POLL: Duration = Duration::from_millis(250);

/// The terminal, as `peak` sees it.
pub struct Console<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

/// Everything outside the decision: the clock, the wait, whether an agent
/// runs on this state folder, and its `modules.peak` now (`None` when the
/// snapshot is missing, stale or carries none).
pub struct World<'a> {
    pub now: &'a mut dyn FnMut() -> f64,
    pub sleep: &'a mut dyn FnMut(Duration),
    pub running: &'a mut dyn FnMut(&Path) -> bool,
    pub live: &'a mut dyn FnMut(&Path) -> Option<Live>,
}

/// The arguments after `peak`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// Leave the press and return at once.
    pub no_wait: bool,
}

/// What `live.json` says about the peak test now: its `modules.peak`,
/// when the snapshot is fresh.
pub fn live_now(state_dir: &Path) -> Option<Live> {
    let live = hopsense_core::reportfile::read_live(state_dir).ok()??;
    let t = live.get("t")?.as_f64()?;
    let now = hopsense_core::probe::wall_now();
    if (now - t).max(0.0) > hopsense_core::reportfile::STALE_AFTER_S {
        return None;
    }
    serde_json::from_value(live.get("modules")?.get("peak")?.clone()).ok()
}

/// The words for what a press waits for.
fn waiting_words(why: &str) -> &'static str {
    match why {
        "outage" => "Waiting for the connection to come back…",
        "sign-in" => "Waiting for the network's sign-in page…",
        "paused" => "Waiting: measuring is paused…",
        "check" => "Waiting for a speed check to finish…",
        "no-network" => "Waiting for a network…",
        _ => "Starting…",
    }
}

/// Returns the process's exit code: 0 when the press measured both ways
/// (or, with `--no-wait`, was left for the agent), 1 otherwise.
pub fn peak(
    state_dir: &Path,
    brand: &str,
    args: Args,
    c: &mut Console<'_>,
    w: &mut World<'_>,
) -> i32 {
    if !(w.running)(state_dir) {
        let _ = writeln!(
            c.err,
            "{brand} is not running, so no peak test ran. Start it and run this again."
        );
        return 1;
    }
    if (w.live)(state_dir).is_none() {
        let _ = writeln!(
            c.err,
            "The peak test is off. Turn it on with: {} modules on peak",
            crate::config::command_name()
        );
        return 1;
    }
    let started = (w.now)();
    let req = match p::write_request(state_dir, "cli", started as i64) {
        Ok(r) => r,
        Err(e) => {
            let _ = writeln!(c.err, "The press could not be left for the agent: {e}");
            return 1;
        }
    };
    if args.no_wait {
        let _ = writeln!(c.out, "Asked for a peak test.");
        return 0;
    }
    let mut said = String::new();
    loop {
        (w.sleep)(POLL);
        let elapsed = (w.now)() - started;
        let live = (w.live)(state_dir);
        if let Some(o) = live
            .as_ref()
            .and_then(|l| l.outcome.as_ref())
            .filter(|o| o.id == req.id)
        {
            let _ = writeln!(c.out, "{}", o.message);
            if let Some(f) = live
                .as_ref()
                .and_then(|l| l.last_failure.as_deref())
                .filter(|_| o.result == "failed")
            {
                let _ = writeln!(c.err, "Why: {f}");
            }
            // The press's round trips (2026-12-26): the newest press's,
            // which an `ok` or `failed` outcome is.
            if let Some(l) = live
                .as_ref()
                .and_then(|l| l.last_lag.as_ref())
                .filter(|_| matches!(o.result.as_str(), "ok" | "failed"))
            {
                if let Some(line) = p::lag::lag_line(l) {
                    let _ = writeln!(c.out, "{line}");
                }
                for line in p::lag::lag_details(l) {
                    let _ = writeln!(c.out, "  {line}");
                }
            }
            return if o.result == "ok" { 0 } else { 1 };
        }
        let taken = p::pending(state_dir).is_none_or(|r| r.id != req.id);
        if !taken {
            if elapsed > PICKUP_S && p::withdraw(state_dir, &req.id) {
                let _ = writeln!(
                    c.err,
                    "{brand} did not take the press. Is it running, with the peak test on?"
                );
                return 1;
            }
            continue;
        }
        let now_saying = match &live {
            None => String::new(),
            Some(l) if l.running => match l.phase.as_deref() {
                Some("upload") => "Measuring the upload…".into(),
                _ => "Measuring the download…".into(),
            },
            Some(l) => l
                .waiting_for
                .as_deref()
                .map(waiting_words)
                .unwrap_or_default()
                .into(),
        };
        if !now_saying.is_empty() && now_saying != said {
            let _ = writeln!(c.err, "{now_saying}");
            said = now_saying;
        }
        if elapsed > RUN_S {
            let _ = writeln!(c.err, "No answer from {brand} about the peak test.");
            return 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    struct Out {
        code: i32,
        out: String,
        err: String,
    }

    /// Runs `peak` against a scripted agent: `script` is called each poll
    /// with the press it found (taking it from the folder as the loop
    /// would) and the seconds since the start, and answers `live.json`.
    fn run(
        args: Args,
        running: bool,
        mut script: impl FnMut(Option<&p::Request>, f64) -> Option<Live>,
    ) -> Out {
        let dir = tempfile::tempdir().unwrap();
        let clock = Cell::new(1_798_137_000.0);
        let taken: RefCell<Option<p::Request>> = RefCell::new(None);
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let path = dir.path().to_path_buf();
        let code = peak(
            dir.path(),
            "HopSense",
            args,
            &mut Console {
                out: &mut out,
                err: &mut err,
            },
            &mut World {
                now: &mut || clock.get(),
                sleep: &mut |d| clock.set(clock.get() + d.as_secs_f64()),
                running: &mut |_| running,
                live: &mut |_| {
                    if let p::Taken::Request(r) = p::take(&path, clock.get() as i64) {
                        *taken.borrow_mut() = Some(r);
                    }
                    script(taken.borrow().as_ref(), clock.get() - 1_798_137_000.0)
                },
            },
        );
        Out {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }

    fn on() -> Live {
        Live::default()
    }

    #[test]
    fn with_no_agent_or_the_test_off_nothing_is_pressed() {
        let r = run(Args::default(), false, |_, _| Some(on()));
        assert_eq!(r.code, 1);
        assert!(r.err.contains("is not running"), "{}", r.err);
        let r = run(Args::default(), true, |_, _| None);
        assert_eq!(r.code, 1);
        assert!(r.err.contains("modules on peak"), "{}", r.err);
    }

    #[test]
    fn a_press_is_followed_to_its_figures() {
        let r = run(Args::default(), true, |req, t| {
            let Some(req) = req else { return Some(on()) };
            Some(if t < 2.0 {
                Live {
                    asked: Some(req.at),
                    waiting_for: Some("check".into()),
                    ..on()
                }
            } else if t < 5.0 {
                Live {
                    running: true,
                    phase: Some("download".into()),
                    asked: Some(req.at),
                    ..on()
                }
            } else if t < 8.0 {
                Live {
                    running: true,
                    phase: Some("upload".into()),
                    asked: Some(req.at),
                    ..on()
                }
            } else {
                Live {
                    outcome: Some(p::Outcome {
                        id: req.id.clone(),
                        asked: req.at,
                        at: req.at + 22,
                        result: "ok".into(),
                        cap: String::new(),
                        message: "Peak: 244 Mbit/s down · 38.2 up".into(),
                    }),
                    ..on()
                }
            })
        });
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(r.out, "Peak: 244 Mbit/s down · 38.2 up\n");
        assert_eq!(
            r.err,
            "Waiting for a speed check to finish…\nMeasuring the download…\nMeasuring the upload…\n"
        );
    }

    /// The figures come with the round trip under load (2026-12-26), each
    /// part's legs indented under it, and the share lost under load with
    /// which leg lost it (2026-12-27); a part withheld says why.
    #[test]
    fn the_figures_come_with_the_round_trip_under_load() {
        use hopsense_core::wire::{LegLag, PeakLag};
        let leg = |idle: f64, loaded: f64| LegLag {
            idle_n: 60,
            idle_p50_ms: Some(idle),
            loaded_n: 18,
            loaded_p50_ms: Some(loaded),
            rise_ms: Some(((loaded - idle) * 100.0).round() / 100.0),
            ..LegLag::default()
        };
        let lag = p::lag::PressLag {
            down: Some(PeakLag {
                idle_s: 30.0,
                loaded_s: 9.0,
                internet: leg(9.6, 38.4),
                local: leg(2.1, 2.6),
                ..PeakLag::default()
            }),
            up: Some(PeakLag {
                idle_s: 30.0,
                loaded_s: 3.5,
                withheld: Some("few-seconds".into()),
                ..PeakLag::default()
            }),
        };
        // Two of the download's probes to the internet lost (2026-12-27).
        let mut lag = lag;
        lag.down.as_mut().unwrap().internet.loaded_lost = 2;
        let r = run(Args::default(), true, |req, t| {
            let Some(req) = req else { return Some(on()) };
            Some(if t < 2.0 {
                Live {
                    running: true,
                    asked: Some(req.at),
                    ..on()
                }
            } else {
                Live {
                    last_lag: Some(lag.clone()),
                    outcome: Some(p::Outcome {
                        id: req.id.clone(),
                        result: "ok".into(),
                        message: "Peak: 244 Mbit/s down · 38.2 up".into(),
                        ..Default::default()
                    }),
                    ..on()
                }
            })
        });
        assert_eq!(r.code, 0, "{}", r.err);
        assert_eq!(
            r.out,
            "Peak: 244 Mbit/s down · 38.2 up\n\
             Round trip under load: +29 ms down · up not measured · 10 % of probes lost\n  \
             Download, 9.0 s under load: internet 9.6 → 38 ms · router 2.1 → 2.6 ms\n  \
             Download, lost under load: internet 2 of 20\n  \
             Upload: not measured, it did not fill the line long enough\n"
        );
    }

    #[test]
    fn a_cap_is_said_and_is_not_a_success() {
        let r = run(Args::default(), true, |req, _| {
            let Some(req) = req else { return Some(on()) };
            Some(Live {
                outcome: Some(p::Outcome {
                    id: req.id.clone(),
                    asked: req.at,
                    at: req.at,
                    result: "cap".into(),
                    cap: "hourly".into(),
                    message: "Three peak tests an hour at most: the next can run at 11:00.".into(),
                }),
                ..on()
            })
        });
        assert_eq!(r.code, 1);
        assert_eq!(
            r.out,
            "Three peak tests an hour at most: the next can run at 11:00.\n"
        );
    }

    /// A press nobody takes is withdrawn, and an outcome for another press
    /// is not this one's.
    #[test]
    fn a_press_nobody_takes_is_withdrawn() {
        let dir_had_one = Cell::new(false);
        let r = {
            let dir = tempfile::tempdir().unwrap();
            let clock = Cell::new(1_798_137_000.0);
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = peak(
                dir.path(),
                "HopSense",
                Args::default(),
                &mut Console {
                    out: &mut out,
                    err: &mut err,
                },
                &mut World {
                    now: &mut || clock.get(),
                    sleep: &mut |d| clock.set(clock.get() + d.as_secs_f64()),
                    running: &mut |_| true,
                    live: &mut |d| {
                        dir_had_one.set(p::pending(d).is_some());
                        Some(Live {
                            outcome: Some(p::Outcome {
                                id: "someone-elses".into(),
                                result: "ok".into(),
                                ..Default::default()
                            }),
                            ..Live::default()
                        })
                    },
                },
            );
            assert!(p::pending(dir.path()).is_none(), "withdrawn");
            Out {
                code,
                out: String::from_utf8(out).unwrap(),
                err: String::from_utf8(err).unwrap(),
            }
        };
        assert!(dir_had_one.get(), "the press was left until withdrawn");
        assert_eq!(r.code, 1);
        assert!(r.out.is_empty());
        assert!(r.err.contains("did not take the press"), "{}", r.err);
    }

    #[test]
    fn without_waiting_the_press_is_left_and_nothing_more() {
        let dir = tempfile::tempdir().unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = peak(
            dir.path(),
            "HopSense",
            Args { no_wait: true },
            &mut Console {
                out: &mut out,
                err: &mut err,
            },
            &mut World {
                now: &mut || 1_798_137_000.0,
                sleep: &mut |_| panic!("no wait"),
                running: &mut |_| true,
                live: &mut |_| Some(Live::default()),
            },
        );
        assert_eq!(code, 0);
        assert!(p::pending(dir.path()).is_some());
    }
}
