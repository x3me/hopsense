//! The plain-text report: what an ISP asks for, built entirely from what
//! is already on this machine. No sink, no network, no identity key.
//!
//! Pure over stored rows so every line is unit-tested. The privacy rules
//! are the product's: the network's name and the access point's address
//! are never held in the first place, the network is a salted fingerprint,
//! and no public address of the user appears: the agent reads one from the
//! content check's trace (`wire::PublicAddr`), and this text never prints it.
//!
//! Per-minute percentiles cannot be averaged into a window percentile, so
//! the window's figures are means of the minutes' own percentiles and the
//! header says so, the way the reference labels its hourly rollups.

use crate::minute::MinuteRow;
use crate::score;
use crate::series::Stats;
use crate::store::Event;
use crate::wire::TestRecord;

/// Everything the text is built from.
pub struct ReportInputs<'a> {
    pub brand: &'a str,
    pub agent_version: &'a str,
    pub spec_version: &'a str,
    /// Wall clock, and the device's own UTC offset, so the times read the
    /// way the person's clock does.
    pub now: f64,
    pub tz_offset_s: i32,
    pub window_s: f64,
    pub enrolled: bool,
    pub device_id: Option<&'a str>,
    pub tenant: Option<&'a str>,
    /// The window's minute rows, oldest first.
    pub minutes: &'a [MinuteRow],
    /// The window's events, newest first (the store's order).
    pub events: &'a [Event],
    /// The recent content checks, newest first.
    pub tests: &'a [TestRecord],
    pub index: Option<i64>,
    pub responsiveness: Option<f64>,
    pub reliability: Option<f64>,
    /// The seconds of the window Reliability was charged against (spec
    /// 1.2.0); `None` when the caller did not say.
    pub reliability_watched_s: Option<f64>,
    /// Outages and disruptions charged in that window: what the first hour
    /// on a network says in place of a figure.
    pub reliability_dropouts: i64,
    pub speed: Option<f64>,
    /// How many checks `speed` is the median of: the last few on this
    /// network from the last [`score::SPEED_FRESH_S`].
    pub speed_checks: i64,
    /// Whether `speed` set the index. A figure from too few checks is
    /// shown and says it was not counted, as every other surface does.
    pub speed_counted: bool,
    /// Why the index is withheld, in words, when it is: the router probe
    /// refused, a sign-in page answering. `None` falls back to "nothing
    /// measured yet".
    pub withheld: Option<&'a str>,
}

fn clock(ts: f64, tz_offset_s: i32) -> String {
    let local = ts as i64 + tz_offset_s as i64;
    let secs = local.rem_euclid(86400);
    format!("{:02}:{:02}", secs / 3600, (secs % 3600) / 60)
}

/// `HH:MM` when `ts` falls on the same local day as `now`, else
/// `MM-DD HH:MM`. A check from another day printed as a bare time reads as
/// today's (2026-09-23).
fn day_clock(ts: f64, now: f64, tz_offset_s: i32) -> String {
    let day = |t: f64| (t as i64 + tz_offset_s as i64).div_euclid(86400);
    if day(ts) == day(now) {
        return clock(ts, tz_offset_s);
    }
    let days = day(ts);
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{m:02}-{d:02} {}", clock(ts, tz_offset_s))
}

fn duration(seconds: f64) -> String {
    let s = seconds.round().max(0.0) as i64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}

fn mean(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        None
    } else {
        Some(values.iter().sum::<f64>() / values.len() as f64)
    }
}

fn num(v: Option<f64>, decimals: usize) -> String {
    match v {
        Some(v) => format!("{v:.decimals$}"),
        None => "\u{2014}".into(),
    }
}

/// One leg's figures over the window: means of the minutes' percentiles,
/// and the loss over the same minutes.
struct LegSummary {
    p50: Option<f64>,
    p95: Option<f64>,
    loss: Option<f64>,
    minutes: usize,
}

fn summarise(rows: &[MinuteRow], pick: impl Fn(&MinuteRow) -> Option<&Stats>) -> LegSummary {
    let stats: Vec<&Stats> = rows
        .iter()
        .filter_map(&pick)
        .filter(|s| s.count > 0)
        .collect();
    LegSummary {
        p50: mean(&stats.iter().filter_map(|s| s.p50).collect::<Vec<_>>()),
        p95: mean(&stats.iter().filter_map(|s| s.p95).collect::<Vec<_>>()),
        loss: mean(&stats.iter().filter_map(|s| s.loss).collect::<Vec<_>>()),
        minutes: stats.len(),
    }
}

fn leg_line(name: &str, s: &LegSummary) -> String {
    if s.minutes == 0 {
        return format!("  {name:<12} not measured");
    }
    format!(
        "  {name:<12} p50 {} ms   p95 {} ms   loss {}%   ({} min)",
        num(s.p50, 1),
        num(s.p95, 1),
        num(s.loss.map(|l| l * 100.0), 2),
        s.minutes
    )
}

/// The report, as the tray copies it and `hopsense-agent report` prints it.
pub fn report(inp: ReportInputs<'_>) -> String {
    let mut out = String::new();
    let line = |out: &mut String, s: &str| {
        out.push_str(s);
        out.push('\n');
    };

    line(
        &mut out,
        &format!("{} report \u{b7} agent {}", inp.brand, inp.agent_version),
    );
    line(
        &mut out,
        &format!(
            "Taken {} local time, window {}",
            clock(inp.now, inp.tz_offset_s),
            duration(inp.window_s)
        ),
    );
    match (inp.enrolled, inp.device_id, inp.tenant) {
        (true, Some(id), Some(tenant)) => line(
            &mut out,
            &format!("Device {} \u{b7} {tenant}", short_id(id)),
        ),
        (true, Some(id), None) => line(&mut out, &format!("Device {}", short_id(id))),
        _ => line(&mut out, "Not enrolled (measuring locally only)"),
    }
    line(&mut out, &format!("Spec {}", inp.spec_version));
    line(&mut out, "");

    // The path.
    // Each figure is a round trip from this machine, not a hop: the edge
    // and the internet include the Wi-Fi leg before them. The labels used
    // to read "Router→ISP" and "→Internet", which read as the next hop
    // along and were not (2026-09-23).
    line(
        &mut out,
        "Path, round trips from this machine (means of the minutes' own percentiles)",
    );
    let local = summarise(inp.minutes, |r| Some(&r.local));
    let edge = summarise(inp.minutes, |r| r.edge.as_ref());
    let internet = summarise(inp.minutes, |r| Some(&r.internet));
    line(&mut out, &leg_line("You→Router", &local));
    if edge.minutes > 0 {
        line(&mut out, &leg_line("You→ISP edge", &edge));
    }
    line(&mut out, &leg_line("You→Internet", &internet));
    // A span measured through a VPN says whose figures they are before any
    // of them is read as the ISP line's (`spec/vpn.json` `report_vpn_span`).
    for (start, end, iface) in vpn_spans(inp.minutes) {
        line(
            &mut out,
            &crate::vpn::strings()
                .strings
                .report_vpn_span
                .replace("{start}", &clock(start as f64, inp.tz_offset_s))
                .replace("{end}", &clock(end as f64, inp.tz_offset_s))
                .replace("{iface}", &iface),
        );
    }
    line(&mut out, "");

    // The score. Each figure says the span it was taken over, because the
    // three are not taken over one: Responsiveness is the window's own
    // minutes, Reliability the day watched on this network and Speed the
    // last three hours' checks, whatever the window. A headline saying
    // "over 24 h" claimed the day for a Speed of the last three hours.
    line(
        &mut out,
        &format!(
            "Experience: {}{}",
            match inp.index {
                Some(i) => i.to_string(),
                None => "\u{2014}".into(),
            },
            match inp.index {
                Some(i) => format!(" ({})", score::band(Some(i as f64))),
                None => format!(" ({})", inp.withheld.unwrap_or("nothing measured yet")),
            }
        ),
    );
    let figure = |name: &str, v: Option<f64>, span: Option<String>| match span {
        Some(span) => format!("  {name} {} \u{b7} {span}", num(v, 1)),
        None => format!("  {name} {}", num(v, 1)),
    };
    line(
        &mut out,
        &figure(
            "Responsiveness",
            inp.responsiveness,
            inp.responsiveness
                .map(|_| format!("over {}", hours_words(inp.window_s))),
        ),
    );
    line(
        &mut out,
        &figure(
            "Reliability",
            inp.reliability,
            inp.reliability_watched_s.and_then(|w| {
                reliability_span(w, inp.reliability.is_some(), inp.reliability_dropouts)
            }),
        ),
    );
    line(
        &mut out,
        &format!(
            "{}{}",
            figure(
                "Speed",
                inp.speed,
                inp.speed.map(|_| {
                    let checks = if inp.speed_checks == 1 {
                        "1 check".to_string()
                    } else {
                        format!("{} checks", inp.speed_checks)
                    };
                    format!("{checks} in the last {}", hours_words(score::SPEED_FRESH_S))
                }),
            ),
            if inp.speed.is_some() && !inp.speed_counted {
                " (too few checks, not counted)"
            } else {
                ""
            }
        ),
    );
    line(&mut out, "");

    // Speed checks.
    line(&mut out, "Speed checks");
    if inp.tests.is_empty() {
        line(&mut out, "  none in this window");
    } else {
        for t in inp.tests.iter().take(5) {
            line(
                &mut out,
                &format!(
                    "  {}  {} down / {} up Mbps{}",
                    day_clock(t.ts as f64, inp.now, inp.tz_offset_s),
                    num(t.down_mbps, 0),
                    num(t.up_mbps, 0),
                    if t.vpn.is_some() {
                        crate::vpn::strings().strings.band_suffix.as_str()
                    } else {
                        ""
                    }
                ),
            );
        }
    }
    line(&mut out, "");

    // The network and the link, as the last row saw them.
    line(&mut out, "Network");
    match inp.minutes.last() {
        Some(row) => {
            match &row.network {
                Some(n) => line(
                    &mut out,
                    &format!("  fingerprint {} \u{b7} {}", n.fingerprint, n.kind.as_str()),
                ),
                None => line(&mut out, "  no gateway known"),
            }
            let l = &row.link;
            let mut parts = vec![format!("  {}", l.kind)];
            if let Some(b) = l.band_mhz {
                parts.push(format!("{} MHz", b));
            }
            if let Some(w) = l.width_mhz {
                parts.push(format!("{w} MHz wide"));
            }
            if let Some(r) = l.rssi_dbm {
                parts.push(format!("{r} dBm"));
            }
            if let Some(n) = l.noise_dbm {
                parts.push(format!("noise {n} dBm"));
            }
            if let Some(t) = l.tx_rate_mbps {
                parts.push(format!("{t} Mbps"));
            }
            if let Some(p) = &l.phy {
                parts.push(format!("802.11{p}"));
            }
            line(&mut out, &parts.join(" \u{b7} "));
            // The last minute's traffic, whole, when the agent had it: the
            // bytes, the mean over the seconds it watched, the busiest window.
            if let Some(t) = &row.traffic {
                let peak = |p: Option<f64>| p.map_or("\u{2014}".to_string(), mbit);
                line(
                    &mut out,
                    &format!(
                        "  traffic {} down / {} up over {:.0} s \u{b7} mean {} / {} \u{b7} peak {} / {}",
                        bytes(t.rx_bytes),
                        bytes(t.tx_bytes),
                        t.span_s,
                        mbit(t.rx_mean_bps),
                        mbit(t.tx_mean_bps),
                        peak(t.rx_peak_bps),
                        peak(t.tx_peak_bps)
                    ),
                );
            }
        }
        None => line(&mut out, "  no minutes measured in this window"),
    }
    line(&mut out, "");

    // Events, oldest first, as the events list words them.
    line(&mut out, "Events");
    if inp.events.is_empty() {
        line(&mut out, "  none");
    } else {
        let mut events: Vec<&Event> = inp.events.iter().collect();
        events.sort_by_key(|e| e.ts);
        for e in events {
            let when = clock(e.ts as f64, inp.tz_offset_s);
            // A row whose end was not seen says so in its own words, and
            // its stored end is where the leg was last measured: no length.
            let lasted = match e.ended_ts {
                Some(_) if crate::leg::end_unseen(&e.detail) => String::new(),
                Some(end) if end > e.ts => format!(" ({})", duration((end - e.ts) as f64)),
                Some(_) => String::new(),
                None => " (ongoing)".into(),
            };
            line(
                &mut out,
                &format!("  {when}  {:<14} {}{lasted}", e.kind, e.detail),
            );
        }
    }
    out
}

/// Runs of consecutive minutes through the same tunnel interface, as
/// `(first minute, end of last minute, interface)`. A missing minute or a
/// different interface ends a run.
fn vpn_spans(rows: &[MinuteRow]) -> Vec<(i64, i64, String)> {
    let mut out: Vec<(i64, i64, String)> = Vec::new();
    for r in rows {
        let Some(v) = &r.vpn else { continue };
        match out.last_mut() {
            Some((_, end, iface)) if *iface == v.iface && *end == r.ts => *end = r.ts + 60,
            _ => out.push((r.ts, r.ts + 60, v.iface.clone())),
        }
    }
    out
}

/// Bytes as a person reads them: MB above a megabyte, kB above a kilobyte.
fn bytes(b: u64) -> String {
    if b >= 1_000_000 {
        format!("{:.1} MB", b as f64 / 1e6)
    } else if b >= 1_000 {
        format!("{:.0} kB", b as f64 / 1e3)
    } else {
        format!("{b} B")
    }
}

/// A rate in bytes per second, said in bits: the unit the line is sold in.
fn mbit(bytes_per_s: f64) -> String {
    let bits = bytes_per_s * 8.0;
    if bits >= 1e6 {
        format!("{:.1} Mbit/s", bits / 1e6)
    } else if bits >= 1e3 {
        format!("{:.0} kbit/s", bits / 1e3)
    } else {
        format!("{bits:.0} bit/s")
    }
}

fn short_id(id: &str) -> String {
    let tail: String = id
        .chars()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("\u{2026}{tail}")
}

/// The span Reliability was taken over, in its caption's words
/// (`score::watched_words`): "watched 14 of 24 h", and "watched 24 of
/// 24 h" for a whole day, where the caption says nothing because the
/// surface it captions already names the day; under the floor, what was
/// seen instead. A withheld figure says only the latter.
fn reliability_span(watched_s: f64, figure: bool, dropouts: i64) -> Option<String> {
    let window = score::RELIABILITY_WINDOW_S;
    if !figure && watched_s >= score::RELIABILITY_MIN_WATCHED_S {
        return None;
    }
    score::watched_words(watched_s, window, dropouts).or_else(|| {
        let hours = |s: f64| (crate::round::round_half_even(s / 3600.0, 0) as i64).to_string();
        Some(
            score::watched_words_spec()
                .short
                .replace("{watched}", &hours(watched_s.min(window)))
                .replace("{window}", &hours(window)),
        )
    })
}

/// A window in whole hours when it is one ("24 h"), else its duration.
fn hours_words(window_s: f64) -> String {
    if window_s >= 3600.0 && (window_s % 3600.0).abs() < 1.0 {
        format!("{} h", (window_s / 3600.0).round() as i64)
    } else {
        duration(window_s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{Link, Network, NetworkKind};

    fn stats(p50: f64) -> Stats {
        Stats {
            count: 120,
            loss: Some(0.0),
            p50: Some(p50),
            p75: Some(p50 + 0.5),
            p95: Some(p50 + 3.0),
            max: Some(p50 + 10.0),
            jitter: Some(0.4),
            last: Some(p50),
        }
    }

    fn row(ts: i64, edge: bool) -> MinuteRow {
        MinuteRow {
            observed: Default::default(),
            kind: "minute".into(),
            ts,
            local: stats(4.3),
            edge: edge.then(|| stats(8.0)),
            internet: stats(12.0),
            wan: None,
            pairs: None,
            instruments: vec!["icmp-anchor".into(), "tcp-anchor".into()],
            lag_icmp: Some(12.4),
            lag_idle: Some(11.9),
            lag_loaded: None,
            drain_ms: None,
            drain_settled: None,
            drain_source: None,
            drain_unresolved: None,
            rx_bps: Some(184_000.0),
            tx_bps: Some(22_000.0),
            rx_pps: Some(152.0),
            tx_pps: Some(31.0),
            traffic: None,
            load: "idle".into(),
            link: Link {
                kind: "wifi".into(),
                rssi_dbm: Some(-53),
                noise_dbm: Some(-95),
                band_mhz: Some(5745),
                width_mhz: Some(80),
                tx_rate_mbps: Some(866),
                rx_rate_mbps: None,
                phy: Some("ax".into()),
                retry_pct: None,
                ack_failure_pct: None,
                fcs_error_pct: None,
                ap_load_pct: None,
                ap_stations: None,
                co_channel_aps: None,
                co_channel_best_pct: None,
            },
            network: Some(Network {
                fingerprint: "3f9a1c0e7b2d4a61".into(),
                kind: NetworkKind::Private,
                gateway: None,
                public: None,
            }),
            metered: false,
            tz_offset_s: Some(19800),
            vpn: None,
            blocked: Vec::new(),
            captive: false,
            outage: None,
        }
    }

    fn inputs<'a>(
        minutes: &'a [MinuteRow],
        events: &'a [Event],
        tests: &'a [TestRecord],
        enrolled: bool,
    ) -> ReportInputs<'a> {
        ReportInputs {
            brand: "HopSense",
            agent_version: "0.1.0",
            spec_version: "1.0.0",
            now: 1_788_900_600.0,
            tz_offset_s: 19800,
            window_s: 86400.0,
            enrolled,
            device_id: enrolled.then_some("d_01ABCDEFGHIJ"),
            tenant: enrolled.then_some("Example ISP"),
            minutes,
            events,
            tests,
            index: Some(94),
            responsiveness: Some(96.2),
            reliability: Some(100.0),
            reliability_watched_s: Some(86400.0),
            reliability_dropouts: 0,
            speed: Some(88.4),
            speed_checks: 3,
            speed_counted: true,
            withheld: None,
        }
    }

    fn event(ts: i64, ended: Option<i64>, kind: &str, detail: &str, severity: &str) -> Event {
        Event {
            id: 1,
            ts,
            ended_ts: ended,
            kind: kind.into(),
            severity: severity.into(),
            leg: "local".into(),
            detail: detail.into(),
            cause: None,
            ap: None,
        }
    }

    #[test]
    fn a_healthy_window_reads_as_a_report_an_isp_can_act_on() {
        let rows: Vec<MinuteRow> = (0..60)
            .map(|i| row(1_788_897_000 + i * 60, false))
            .collect();
        let text = report(inputs(&rows, &[], &[], true));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "HopSense report \u{b7} agent 0.1.0");
        assert_eq!(lines[1], "Taken 02:20 local time, window 24 h 0 min");
        assert_eq!(lines[2], "Device \u{2026}EFGHIJ \u{b7} Example ISP");
        assert_eq!(lines[3], "Spec 1.0.0");
        assert_eq!(
            lines[5],
            "Path, round trips from this machine (means of the minutes' own percentiles)"
        );
        assert_eq!(
            lines[6],
            "  You→Router   p50 4.3 ms   p95 7.3 ms   loss 0.00%   (60 min)"
        );
        assert_eq!(
            lines[7],
            "  You→Internet p50 12.0 ms   p95 15.0 ms   loss 0.00%   (60 min)"
        );
        assert_eq!(lines[9], "Experience: 94 (excellent)");
        assert_eq!(lines[10], "  Responsiveness 96.2 \u{b7} over 24 h");
        assert_eq!(lines[11], "  Reliability 100.0 \u{b7} watched 24 of 24 h");
        assert_eq!(lines[12], "  Speed 88.4 \u{b7} 3 checks in the last 3 h");
        assert_eq!(lines[14], "Speed checks");
        assert_eq!(lines[15], "  none in this window");
        assert_eq!(lines[17], "Network");
        assert_eq!(lines[18], "  fingerprint 3f9a1c0e7b2d4a61 \u{b7} private");
        assert_eq!(
            lines[19],
            "  wifi \u{b7} 5745 MHz \u{b7} 80 MHz wide \u{b7} -53 dBm \u{b7} noise -95 dBm \u{b7} 866 Mbps \u{b7} 802.11ax"
        );
        assert_eq!(lines[21], "Events");
        assert_eq!(lines[22], "  none");
        // The ISP leg appears only when it is measured.
        let with_edge: Vec<MinuteRow> = (0..5).map(|i| row(1_788_897_000 + i * 60, true)).collect();
        let text = report(inputs(&with_edge, &[], &[], true));
        assert!(text.contains("  You→ISP edge p50 8.0 ms"), "{text}");
    }

    #[test]
    fn an_outage_and_a_band_change_are_listed_with_their_durations() {
        let rows: Vec<MinuteRow> = (0..10)
            .map(|i| row(1_788_897_000 + i * 60, false))
            .collect();
        let events = [
            event(
                1_788_897_600,
                Some(1_788_897_712),
                "outage",
                "router unreachable",
                "critical",
            ),
            event(
                1_788_898_000,
                Some(1_788_898_000),
                "band-change",
                "Moved to 2.4 GHz from 5 GHz",
                "info",
            ),
            event(1_788_898_400, None, "disassociate", "Disconnected", "warn"),
        ];
        let text = report(inputs(&rows, &events, &[], true));
        assert!(
            text.contains("  01:30  outage         router unreachable (1 min 52 s)"),
            "{text}"
        );
        assert!(
            text.contains("  01:36  band-change    Moved to 2.4 GHz from 5 GHz\n"),
            "an instant event has no duration: {text}"
        );
        assert!(
            text.contains("  01:43  disassociate   Disconnected (ongoing)"),
            "{text}"
        );
        // Oldest first, whatever order the store returned.
        let outage_at = text.find("outage").unwrap();
        let band_at = text.find("band-change").unwrap();
        assert!(outage_at < band_at);
    }

    #[test]
    fn a_span_through_a_vpn_says_its_figures_are_the_tunnels() {
        let mut rows: Vec<MinuteRow> = (0..5).map(|i| row(1_000_020 + i * 60, false)).collect();
        for r in rows.iter_mut().skip(2) {
            r.vpn = Some(crate::wire::Vpn {
                iface: "wg0".into(),
                kind: crate::vpn::TunnelType::Wireguard,
                scope: crate::vpn::Scope::Full,
                via: vec!["icmp-anchor".into()],
                probed: 1,
                since: 1_000_140,
            });
        }
        assert_eq!(
            vpn_spans(&rows),
            vec![(1_000_140, 1_000_320, "wg0".to_string())]
        );
        assert!(vpn_spans(&rows[..2]).is_empty());
    }

    /// A check from another day carries its date: printed as a bare time
    /// under a "window 24 h" header, it read as today's (2026-09-23).
    #[test]
    fn a_check_from_another_day_carries_its_date() {
        let now = 1_788_900_600.0; // 2026-09-09 02:20 IST
        assert_eq!(day_clock(now - 600.0, now, 19800), "02:10");
        assert_eq!(day_clock(now - 86_400.0, now, 19800), "09-08 02:20");
    }

    /// The index is withheld with the reason the other surfaces give, not
    /// "a leg is down", which this report never actually checked.
    #[test]
    fn a_withheld_index_says_why() {
        let mut inp = inputs(&[], &[], &[], true);
        inp.index = None;
        inp.withheld = Some("withheld: the router probe is refused");
        let text = report(inp);
        assert!(
            text.contains("Experience: \u{2014} (withheld: the router probe is refused)"),
            "{text}"
        );
        assert!(!text.contains("a leg is down"), "{text}");
    }

    /// A Speed from too few checks is shown and says it was not counted.
    #[test]
    fn a_speed_that_did_not_set_the_index_says_so() {
        let mut inp = inputs(&[], &[], &[], true);
        inp.speed_counted = false;
        inp.speed_checks = 1;
        let text = report(inp);
        assert!(
            text.contains(
                "  Speed 88.4 \u{b7} 1 check in the last 3 h (too few checks, not counted)\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_window_with_nothing_in_it_says_so_rather_than_printing_zeros() {
        let text = report(inputs(&[], &[], &[], true));
        assert!(text.contains("  You→Router   not measured"), "{text}");
        assert!(text.contains("  You→Internet not measured"), "{text}");
        assert!(
            text.contains("  no minutes measured in this window"),
            "{text}"
        );
        assert!(text.contains("  none"), "{text}");
        assert!(!text.contains("0.0 ms"), "no invented zeros: {text}");
        // And with no score at all the line says why.
        let mut inp = inputs(&[], &[], &[], true);
        inp.index = None;
        inp.responsiveness = None;
        inp.reliability = None;
        inp.speed = None;
        let text = report(inp);
        assert!(
            text.contains("Experience: \u{2014} (nothing measured yet)"),
            "{text}"
        );
        assert!(
            text.contains("  Responsiveness \u{2014}\n  Reliability \u{2014}\n  Speed \u{2014}\n"),
            "an absent figure claims no span: {text}"
        );
    }

    #[test]
    fn a_report_says_what_reliability_was_charged_against_when_short_of_the_window() {
        let mut inp = inputs(&[], &[], &[], true);
        inp.reliability_watched_s = Some(14.0 * 3600.0);
        assert!(report(inp).contains("  Reliability 100.0 \u{b7} watched 14 of 24 h\n"));
        let mut inp = inputs(&[], &[], &[], true);
        inp.reliability = None;
        inp.reliability_watched_s = Some(1200.0);
        let text = report(inp);
        assert!(
            text.contains("  Reliability \u{2014} \u{b7} no dropouts so far \u{b7} 20 min\n"),
            "{text}"
        );
        // Withheld for another reason after a day watched: the figure is
        // absent and claims no span.
        let mut inp = inputs(&[], &[], &[], true);
        inp.reliability = None;
        let text = report(inp);
        assert!(text.contains("  Reliability \u{2014}\n"), "{text}");
    }

    #[test]
    fn before_enrolment_it_says_so_and_names_no_device() {
        let rows: Vec<MinuteRow> = (0..3).map(|i| row(1_788_897_000 + i * 60, false)).collect();
        let text = report(inputs(&rows, &[], &[], false));
        assert!(
            text.contains("Not enrolled (measuring locally only)"),
            "{text}"
        );
        assert!(!text.contains("EFGHIJ"), "no device id: {text}");
        assert!(!text.contains("Example ISP"), "no tenant: {text}");
    }

    #[test]
    fn no_network_name_address_or_key_can_appear_in_the_text() {
        let rows: Vec<MinuteRow> = (0..5).map(|i| row(1_788_897_000 + i * 60, true)).collect();
        let events = [
            event(
                1_788_897_600,
                Some(1_788_897_660),
                "roam",
                "Roamed to another access point",
                "info",
            ),
            event(
                1_788_897_700,
                Some(1_788_897_700),
                "associate",
                "Connected \u{b7} 5 GHz \u{b7} 866 Mbps",
                "info",
            ),
        ];
        let tests = [TestRecord {
            kind_tag: "test".into(),
            kind: "content".into(),
            ts: 1_788_897_900,
            engine: "cloudflare".into(),
            down_mbps: Some(234.9),
            up_mbps: Some(67.6),
            ping_idle: Some(7.8),
            ping_loaded: Some(41.0),
            jitter: Some(1.2),
            bytes: Some(14_000_000),
            ok: true,
            dns_ms: None,
            connect_ms: None,
            tls_ms: None,
            wait_ms: None,
            ttfb_ms: None,
            vpn: None,
            quiet_s: None,
            awake_s: None,
            asked: false,
            failure: None,
            band_mhz: None,
            network: Network {
                fingerprint: "3f9a1c0e7b2d4a61".into(),
                kind: NetworkKind::Private,
                gateway: None,
                public: None,
            },
        }];
        let text = report(inputs(&rows, &events, &tests, true));
        assert!(text.contains("  01:35  235 down / 68 up Mbps"), "{text}");
        // Nothing that identifies the network or the machine to a reader.
        for forbidden in ["ssid", "SSID", "HomeNet", "02:00", "bssid", "BSSID"] {
            assert!(
                !text.contains(forbidden),
                "{forbidden} in the report: {text}"
            );
        }
        // No address shape at all: no dotted quad, no colon-separated hex.
        let looks_like_ip = regex_lite_ipv4(&text);
        assert!(!looks_like_ip, "an address-like string appeared: {text}");
        // The fingerprint is the only network identifier, and it is salted
        // per device, so it names nothing outside this machine.
        assert!(text.contains("fingerprint 3f9a1c0e7b2d4a61"));
    }

    /// A dotted quad anywhere in the text, without pulling in a regex.
    fn regex_lite_ipv4(text: &str) -> bool {
        text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .any(|w| {
                let parts: Vec<&str> = w.split('.').collect();
                parts.len() == 4
                    && parts
                        .iter()
                        .all(|p| !p.is_empty() && p.parse::<u8>().is_ok())
            })
    }

    /// A row withdrawn without a seen end is listed with its words, which
    /// say so, and with no length: its stored end is where the leg was
    /// last measured, not a recovery anybody saw.
    #[test]
    fn a_withdrawn_outage_is_listed_with_its_words_and_no_length() {
        let rows: Vec<MinuteRow> = (0..10)
            .map(|i| row(1_788_897_000 + i * 60, false))
            .collect();
        for why in crate::leg::Unseen::ALL {
            let detail = format!("router unreachable{}", why.words());
            let events = [event(
                1_788_897_600,
                Some(1_788_897_620),
                "outage",
                &detail,
                "critical",
            )];
            let text = report(inputs(&rows, &events, &[], true));
            assert!(
                text.contains(&format!("  01:30  outage         {detail}\n")),
                "{why:?}: {text}"
            );
            assert!(!text.contains("(20 s)"), "{why:?}: {text}");
        }
    }
}
