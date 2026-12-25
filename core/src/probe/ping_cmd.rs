//! Development fallback on Linux hosts whose `ping_group_range` excludes us:
//! the reference implementation's own mechanism, one long-lived
//! `ping -n -O -D -i <interval> -W 1 <target>` whose output is parsed line
//! by line. Port of `PingProbe._consume` / `_expire` / `_run_once` (0.2.26).
//!
//! Deviation from the reference, on purpose: a sequence that the grace rule
//! already expired and that `ping` later reports as Unreachable is counted
//! ONCE here; the reference counts it twice.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader};
use std::net::IpAddr;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::{Pin, ProbeControl, pending_grace_s};

/// What one `ping -O -D` line says.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Reply { t: f64, seq: u32, rtt_ms: f64 },
    Pending { t: f64, seq: u32 },
    Unreachable { t: f64, seq: u32 },
    Other,
}

fn field_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let start = line.find(key)? + key.len();
    let rest = &line[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

/// Port of `RE_REPLY`, `RE_PENDING`, `RE_UNREACH`.
pub fn parse_line(line: &str) -> Line {
    let line = line.trim_end();
    let Some(rest) = line.strip_prefix('[') else {
        return Line::Other;
    };
    let Some(close) = rest.find(']') else {
        return Line::Other;
    };
    let Ok(t) = rest[..close].parse::<f64>() else {
        return Line::Other;
    };
    let body = &rest[close + 1..];
    let seq = field_after(body, "icmp_seq=").and_then(|s| s.parse::<u32>().ok());
    if let Some(seq) = seq {
        if let Some(rtt) = field_after(body, "time=").and_then(|s| s.parse::<f64>().ok()) {
            if body.contains("icmp_seq=") && body.contains(" ms") {
                return Line::Reply {
                    t,
                    seq,
                    rtt_ms: rtt,
                };
            }
        }
        if body.contains("no answer yet for icmp_seq=") {
            return Line::Pending { t, seq };
        }
        if body.contains("Unreachable") || body.contains("unreachable") {
            return Line::Unreachable { t, seq };
        }
    }
    Line::Other
}

/// The parser's state: pending sequence numbers and the grace rule.
pub struct Parser {
    interval_s: f64,
    /// seq -> timestamp first seen unanswered.
    pending: HashMap<u32, f64>,
    /// Sequences the grace rule already charged, so a later Unreachable
    /// line for the same probe is not charged again (bounded).
    expired: Vec<u32>,
}

impl Parser {
    pub fn new(interval_s: f64) -> Parser {
        Parser {
            interval_s,
            pending: HashMap::new(),
            expired: Vec::new(),
        }
    }

    fn remember_expired(&mut self, seq: u32) {
        if self.expired.len() >= 64 {
            self.expired.remove(0);
        }
        self.expired.push(seq);
    }

    /// Port of `_expire`: a pending seq is only counted as lost once it is
    /// too old to come back.
    fn expire(&mut self, now: f64, control: &ProbeControl) {
        let grace = pending_grace_s(self.interval_s);
        let old: Vec<(u32, f64)> = self
            .pending
            .iter()
            .filter(|(_, t)| now - **t > grace)
            .map(|(s, t)| (*s, *t))
            .collect();
        for (seq, t) in old {
            self.pending.remove(&seq);
            self.remember_expired(seq);
            control.add(t, None);
        }
    }

    /// Port of `_consume`.
    pub fn consume(&mut self, line: &str, control: &ProbeControl) {
        match parse_line(line) {
            Line::Reply { t, seq, rtt_ms } => {
                self.pending.remove(&seq);
                control.add(t, Some(rtt_ms));
                self.expire(t, control);
            }
            Line::Unreachable { t, seq } => {
                self.pending.remove(&seq);
                if let Some(pos) = self.expired.iter().position(|&s| s == seq) {
                    // Already charged by the grace rule: once is enough.
                    self.expired.remove(pos);
                } else {
                    control.add(t, None);
                }
                self.expire(t, control);
            }
            Line::Pending { t, seq } => {
                self.pending.entry(seq).or_insert(t);
                self.expire(t, control);
            }
            Line::Other => {}
        }
    }

    /// `ping` exited: whatever was outstanding never arrived.
    pub fn flush(&mut self, control: &ProbeControl) {
        for (_, t) in self.pending.drain() {
            control.add(t, None);
        }
    }
}

pub fn run(target: IpAddr, pin: Option<&Pin>, control: &ProbeControl) -> io::Result<()> {
    let interval = control.interval();
    let mut ping = Command::new("ping");
    ping.args(args(target, pin, interval));
    run_command(ping, interval, control)
}

/// `ping`'s arguments: the reference's, and `-I` with the interface name
/// when the probe is pinned, so the fallback leaves by the same link the
/// socket would have.
fn args(target: IpAddr, pin: Option<&Pin>, interval: f64) -> Vec<String> {
    let mut out: Vec<String> = ["-n", "-O", "-D", "-i", &format!("{interval}"), "-W", "1"]
        .iter()
        .map(|a| a.to_string())
        .collect();
    if let Some(p) = pin {
        out.push("-I".into());
        out.push(p.iface.clone());
    }
    out.push(target.to_string());
    out
}

/// Run a `ping`-shaped command until it exits or the probe stops.
fn run_command(mut command: Command, interval: f64, control: &ProbeControl) -> io::Result<()> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let child = Arc::new(Mutex::new(Some(child)));
    // Set when the reader below has finished, however it finished.
    let done = Arc::new(AtomicBool::new(false));
    // A watcher kills `ping` when the probe is stopped or its interval
    // changes, which unblocks the line reader below. It also has to notice
    // `ping` exiting on its own: until 2026-09-13 it only watched the stop
    // flag and the interval, so after `ping` exited the `join` below waited
    // for ever, this instrument never restarted, and the gateway leg went
    // stale — unknown — until the next rebuild.
    let watcher = {
        let child = child.clone();
        let control = control.clone();
        let done = done.clone();
        std::thread::spawn(move || {
            while !control.stopped()
                && !done.load(Ordering::Relaxed)
                && (control.interval() - interval).abs() < 1e-9
            {
                std::thread::sleep(Duration::from_millis(100));
            }
            if let Some(c) = child.lock().unwrap().as_mut() {
                let _ = c.kill();
            }
        })
    };
    let mut parser = Parser::new(interval);
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                if line.len() > 1024 {
                    continue; // bounded: no line ping prints is this long
                }
                parser.consume(&line, control);
            }
        }
    }
    parser.flush(control);
    done.store(true, Ordering::Relaxed);
    if let Some(mut c) = child.lock().unwrap().take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    let _ = watcher.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::series::Series;
    use std::sync::atomic::AtomicBool;

    fn control(interval: f64) -> ProbeControl {
        ProbeControl::new(
            Arc::new(Mutex::new(Series::default())),
            interval,
            Arc::new(AtomicBool::new(false)),
        )
    }

    /// The reference's arguments unpinned; a pinned fallback names its
    /// interface before the target, so it leaves by the same link.
    #[test]
    fn a_pinned_fallback_names_its_interface() {
        let ip: IpAddr = "192.168.10.1".parse().unwrap();
        assert_eq!(
            args(ip, None, 0.5),
            ["-n", "-O", "-D", "-i", "0.5", "-W", "1", "192.168.10.1"]
        );
        let pin = Pin {
            iface: "wlo1".into(),
            index: 3,
        };
        assert_eq!(
            args(ip, Some(&pin), 0.5),
            [
                "-n",
                "-O",
                "-D",
                "-i",
                "0.5",
                "-W",
                "1",
                "-I",
                "wlo1",
                "192.168.10.1"
            ]
        );
    }

    /// A `ping` that exits on its own must end the run, so the probe loop
    /// restarts it. Before 2026-09-13 the watcher thread never noticed and
    /// the run waited on it for ever.
    #[test]
    fn a_ping_that_exits_on_its_own_ends_the_run() {
        let c = control(0.5);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = run_command(Command::new("true"), 0.5, &c);
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(Duration::from_secs(5)).is_ok(),
            "the run is still waiting on its watcher"
        );
    }

    #[test]
    fn reply_lines_from_fixture() {
        let text = include_str!("../../tests/fixtures/ping-replies.txt");
        let hits: Vec<(f64, u32, f64)> = text
            .lines()
            .filter_map(|l| match parse_line(l) {
                Line::Reply { t, seq, rtt_ms } => Some((t, seq, rtt_ms)),
                _ => None,
            })
            .collect();
        assert_eq!(hits.len(), 5);
        assert_eq!(hits[0], (1787562260.703963, 1, 9.13));
        assert_eq!(hits[2].2, 11.3);
    }

    #[test]
    fn loss_lines_from_fixture() {
        let text = include_str!("../../tests/fixtures/ping-losses.txt");
        let (mut pending, mut unreach) = (0, 0);
        for l in text.lines() {
            match parse_line(l) {
                Line::Pending { .. } => pending += 1,
                Line::Unreachable { .. } => unreach += 1,
                _ => {}
            }
        }
        assert_eq!((pending, unreach), (6, 1));
    }

    #[test]
    fn pending_then_unreachable_is_one_loss() {
        let c = control(0.5);
        let mut p = Parser::new(0.5);
        p.consume("[100.0] no answer yet for icmp_seq=1\n", &c);
        p.consume("[100.5] no answer yet for icmp_seq=1\n", &c);
        p.consume(
            "[101.0] From 10.0.0.1 icmp_seq=1 Destination Host Unreachable\n",
            &c,
        );
        let st = Series::stats(&c.series.lock().unwrap().all());
        assert_eq!((st.count, st.loss), (1, Some(1.0)));
    }

    #[test]
    fn silent_loss_expires_once_even_if_reported_unreachable_later() {
        let c = control(0.5);
        let mut p = Parser::new(0.5);
        p.consume("[100.0] no answer yet for icmp_seq=7\n", &c);
        p.consume(
            "[200.0] 64 bytes from 1.1.1.1: icmp_seq=9 ttl=60 time=5.0 ms\n",
            &c,
        );
        let st = Series::stats(&c.series.lock().unwrap().all());
        assert_eq!((st.count, st.loss), (2, Some(0.5)));
        // The reference would add a third sample here; we count seq 7 once.
        p.consume(
            "[200.1] From 10.0.0.1 icmp_seq=7 Destination Host Unreachable\n",
            &c,
        );
        let st = Series::stats(&c.series.lock().unwrap().all());
        assert_eq!(st.count, 2);
    }
}
