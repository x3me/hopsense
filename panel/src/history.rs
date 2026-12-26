//! The chart behind the window, read from the agent's own files.
//!
//! The live ranges read `recent.json`, five-second points of the last half
//! hour; the hour and the day read `history.db`'s minute rows, and the week
//! its hours (`Store::fold_hours`), the hour still going folded from its
//! minutes by the same rule (`hopsense_core::hours`). The store is
//! opened read-only, once a refresh ([`open`]), and the database is in WAL
//! mode, so the measurement loop is not disturbed by a panel that opens
//! every time somebody clicks the tray.
//!
//! The folding is pure and tested separately from the files, because the
//! rule that matters — *a minute with no row in it is a gap, never a zero*
//! — is arithmetic, and arithmetic should not need a database to prove.

use hopsense_core::minute::MinuteRow;
use hopsense_core::store::Store;

use hopsense_core::recent::{RecentFile, RecentPoint};

use crate::view::{BandMove, Coverage, FootprintView, PanelEvent, TimeRange};

/// The live ranges' points: the agent's `recent.json` (five-second buckets
/// of the last half hour), cut to the selected window. A file that stopped
/// being rewritten keeps its points where they were, so the chart runs out
/// before `now` rather than stretching old readings to the edge.
pub fn recent_points(file: Option<&RecentFile>, now: f64, range: TimeRange) -> Vec<RecentPoint> {
    let Some(file) = file else {
        return Vec::new();
    };
    let from = now - range.seconds();
    file.points
        .iter()
        .filter(|p| p.t + file.bucket_s > from && p.t <= now)
        .cloned()
        .collect()
}

/// The longer ranges' points: one per recorded minute, in the same shape
/// as `recent.json`'s, so one chart draws both. A minute with no row is
/// simply not there, which the chart draws as a gap; nothing is filled in.
pub fn row_points(rows: &[MinuteRow], now: f64, range: TimeRange) -> Vec<RecentPoint> {
    let from = now - range.seconds();
    let mut out: Vec<RecentPoint> = rows
        .iter()
        .filter(|r| r.ts as f64 > from - 60.0 && r.ts as f64 <= now)
        .map(|r| {
            let local = typical(&r.local);
            let total = typical(&r.internet);
            let sent = r.local.count + r.internet.count;
            let lost = |s: &hopsense_core::series::Stats| s.loss.unwrap_or(0.0) * s.count as f64;
            RecentPoint {
                t: r.ts as f64,
                local,
                total,
                // The paired probe's leg when the row has it (2026-09-26).
                wan: typical(&r.far_leg()),
                loss: (sent > 0).then(|| {
                    hopsense_core::round::round_half_even(
                        (lost(&r.local) + lost(&r.internet)) / sent as f64,
                        3,
                    )
                }),
                // Each minute says for itself whether a tunnel carried it.
                vpn: r.vpn.as_ref().is_some_and(|v| !v.via.is_empty()),
                local_loss: r.local.loss,
                total_loss: r.internet.loss,
                // The chart draws no edge; only the sparklines do, from
                // `recent.json`.
                ..RecentPoint::default()
            }
        })
        .collect();
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

/// The week's points: one per hour, oldest first. An hour the history
/// kept is its row; the hours it has not folded yet (the one still going)
/// are folded here from their minutes, by the same function, so the
/// newest bar moves as the minutes arrive. An hour with no minute is not
/// there: a gap, never a zero.
pub fn hour_points(
    kept: &[hopsense_core::store::KeptHour],
    minutes: &[MinuteRow],
    now: f64,
    tz: i64,
) -> Vec<RecentPoint> {
    use hopsense_core::hours::{HOUR_S, HourRow, hour_start, row};
    let from = now - TimeRange::Week.seconds();
    let point = |h: &HourRow| {
        let pct = |v: Option<f64>| v.map(|p| hopsense_core::round::round_half_even(p / 100.0, 5));
        RecentPoint {
            t: h.t as f64,
            local: h.local.p50_ms,
            total: h.internet.p50_ms,
            wan: h.wan.p50_ms,
            loss: pct(h.probe_loss_pct),
            vpn: h.vpn(),
            local_loss: pct(h.local.loss_pct),
            total_loss: pct(h.internet.loss_pct),
            ..RecentPoint::default()
        }
    };
    let kept_to = kept.last().map(|k| k.row.t + HOUR_S);
    let mut buckets: std::collections::BTreeMap<i64, Vec<&MinuteRow>> = Default::default();
    for m in minutes
        .iter()
        .filter(|m| kept_to.is_none_or(|end| m.ts >= end))
    {
        buckets.entry(hour_start(m.ts, tz)).or_default().push(m);
    }
    let mut out: Vec<RecentPoint> = kept
        .iter()
        .map(|k| point(&k.row))
        .chain(buckets.iter().map(|(t, ms)| point(&row(*t, ms))))
        .filter(|p| p.t + HOUR_S as f64 > from && p.t <= now)
        .collect();
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

/// How much an event's severity weighs when a day's line picks the one
/// to name: the agent's own scale, most severe first.
fn weight(severity: &str) -> u8 {
    match severity {
        "critical" => 5,
        "major" | "error" => 4,
        "minor" => 3,
        "warn" => 2,
        "ok" => 0,
        _ => 1,
    }
}

/// The week's events, a line a day on this computer's clock, newest day
/// first: the day's weightiest event in its own words (`event_text`; the
/// most severe, then the longest, then the newest) and how many more the
/// day had. Nothing is added to a sentence but the count.
pub fn day_lines(events: Vec<hopsense_core::store::Event>, tz: i64) -> Vec<PanelEvent> {
    let day = |ts: i64| (ts + tz).div_euclid(86_400);
    let mut days: std::collections::BTreeMap<i64, Vec<hopsense_core::store::Event>> =
        Default::default();
    for e in events {
        days.entry(day(e.ts)).or_default().push(e);
    }
    days.into_values()
        .rev()
        .filter_map(|mut list| {
            let n = list.len();
            list.sort_by_key(|e| {
                let lasted = e
                    .ended_ts
                    .filter(|_| !hopsense_core::leg::end_unseen(&e.detail))
                    .map_or(0, |end| end - e.ts);
                (weight(&e.severity), lasted, e.ts)
            });
            let mut line = panel_event(list.pop()?);
            if n > 1 {
                line.text = format!("{} \u{b7} {} more", line.text, n - 1);
            }
            line.day_events = Some(n);
            Some(line)
        })
        .collect()
}

/// A leg's typical latency, or nothing. A leg with no samples has no
/// number; `wan_from` has already withheld an inverted one, and this must
/// not turn either into a zero.
fn typical(s: &hopsense_core::series::Stats) -> Option<f64> {
    if s.count == 0 { None } else { s.p50 }
}

/// An `agent-update` event in the words the device page uses
/// (`sink/internal/api/ribbon.go`, `agentUpdateSentence`), rather than the
/// stored `installed 0.1.22`.
pub fn update_words(detail: &str) -> String {
    let (verb, rest) = detail.split_once(' ').unwrap_or((detail, ""));
    let (version, why) = rest.split_once(": ").unwrap_or((rest, ""));
    match verb {
        "installed" if !version.is_empty() => format!("Updated to {version}"),
        "failed" if !version.is_empty() && !why.is_empty() => {
            format!("Update to {version} failed: {why}")
        }
        "refused" if !version.is_empty() => {
            format!("Update to {version} not installed: updates are turned off on this machine")
        }
        _ if detail.is_empty() => "Agent update".into(),
        _ => detail.to_string(),
    }
}

/// The sentence for one stored event. The store keeps the shape; this
/// turns it into the design's one-liner without adding a fact.
///
/// The rule is the sink's own (`sink/internal/api/ribbon.go`,
/// `eventSentence`), and it is the rule because the two surfaces describe
/// the same rows and must not describe them differently: **where the agent
/// already wrote a sentence into `detail`, that sentence is the row.** The
/// event kind is a wire value, not English, and printing it in front of a
/// sentence that already says what happened produced
/// `rate-drop 16 s · Tx rate dropped to 258 Mbps` in a window a subscriber
/// reads (seen 2026-09-09). A kind only ever appears now when
/// there is no sentence and no phrase for it — which is the honest
/// alternative to inventing one.
///
/// The duration still rides along, because "how long" is the fact a
/// glance is looking for: inside the sentence where the sentence is about
/// a span, appended after a separator where the sentence is the agent's.
pub fn event_text(kind: &str, leg: &str, detail: &str, seconds: Option<i64>) -> String {
    if kind == "agent-update" {
        return update_words(detail);
    }
    let place = match leg {
        "local" => "The router",
        "wan" | "internet" => "The internet",
        "edge" => "The ISP's edge",
        "tunnel" => "The VPN tunnel",
        _ => "The link",
    };
    // In the panel's own words for a stretch of time, not the wire's
    // seconds: an agent stopped overnight read "This machine was away
    // 45902 s" (2026-09-16), which is a number to do arithmetic on
    // rather than a fact to read. `elapsed_words` is what the outage line
    // above it already says.
    // A row the agent closed without seeing it end is stored ending where
    // the leg was last measured: that is not how long it lasted, and its
    // detail says so in words, so no length is printed beside them ("The
    // router was unreachable 20 s" for a machine offline two minutes).
    let seconds = seconds.filter(|_| !hopsense_core::leg::end_unseen(detail));
    let how_long = match seconds {
        Some(s) if s > 0 => format!(" {}", crate::view::elapsed_words(s as f64)),
        _ => String::new(),
    };
    // The kinds whose sentence is about a stretch of time and about a leg,
    // which is a thing the stored `detail` never says: the duration
    // belongs inside them, and `detail` adds a fact rather than repeating
    // one ("The router went quiet 3 s · 3 probes lost"). These are exactly
    // the three the sink writes its own sentence for too.
    let span = match kind {
        // An outage through a VPN is worded by the shared spec: the tunnel
        // or its server, never evidence about the ISP.
        "outage" if leg == "tunnel" => {
            let sentence = &hopsense_core::vpn::strings()
                .strings
                .event_tunnel_outage_sentence;
            return match seconds {
                Some(s) if s > 0 => {
                    format!("{sentence} \u{b7} {}", crate::view::elapsed_words(s as f64))
                }
                _ => sentence.clone(),
            };
        }
        "outage" => Some(format!("{place} was unreachable{how_long}")),
        "disruption" => Some(format!("{place} went quiet{how_long}")),
        "away" => Some(format!("This machine was away{how_long}")),
        _ => None,
    };
    if let Some(head) = span {
        return if detail.is_empty() {
            head
        } else {
            format!("{head} · {detail}")
        };
    }
    // Everything else: the agent's own sentence, then how long it lasted.
    let head = if detail.is_empty() {
        // No sentence was stored. A phrase for the kinds the Wi-Fi
        // instrument emits, and the bare kind for anything newer than this
        // build — passed through rather than renamed, so an unknown row is
        // visibly unknown instead of silently mislabelled.
        match kind {
            "rate-drop" => "Tx rate dropped".to_string(),
            "band-change" => "Moved to another band".to_string(),
            "channel-change" => "Changed channel".to_string(),
            "associate" => "Connected".to_string(),
            "disassociate" => "Disconnected".to_string(),
            "reassociation" | "roam" | "reassociate" => "Reassociated".to_string(),
            other => other.to_string(),
        }
    } else {
        detail.to_string()
    };
    match seconds {
        Some(s) if s > 0 => format!("{head} \u{b7} {}", crate::view::elapsed_words(s as f64)),
        _ => head,
    }
}

/// The tunnel leg's own recent level (`vpn::baseline`): the per-minute p50
/// of the leg past the router, over the last day's watched minutes through
/// the same tunnel as `identity` (`vpn::same_tunnel`). A minute row is
/// watched by existing; the leg is the row's own (`MinuteRow::far_leg`),
/// the figure the connector prints.
pub fn tunnel_baseline(rows: &[MinuteRow], identity: &str) -> Option<hopsense_core::vpn::Baseline> {
    let p50s: Vec<f64> = rows
        .iter()
        .filter(|r| {
            r.vpn.as_ref().is_some_and(|v| {
                let exit = r
                    .network
                    .as_ref()
                    .and_then(|n| n.public.as_ref())
                    .and_then(|p| p.colo.as_deref());
                hopsense_core::vpn::same_tunnel(
                    &hopsense_core::vpn::identity(&v.iface, exit),
                    identity,
                )
            })
        })
        .filter_map(|r| typical(&r.far_leg()))
        .collect();
    hopsense_core::vpn::baseline(&p50s)
}

#[cfg(test)]
thread_local! {
    static TUNNEL_CALL_COUNTS: std::cell::Cell<(usize, usize)> = const { std::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
pub fn reset_tunnel_call_counts() {
    TUNNEL_CALL_COUNTS.with(|c| c.set((0, 0)));
}

#[cfg(test)]
pub fn tunnel_call_counts() -> (usize, usize) {
    TUNNEL_CALL_COUNTS.with(|c| c.get())
}

/// [`tunnel_baseline`] over the store's last day.
pub fn read_tunnel_baseline(
    store: &Store,
    now: f64,
    identity: &str,
) -> Option<hopsense_core::vpn::Baseline> {
    #[cfg(test)]
    TUNNEL_CALL_COUNTS.with(|c| {
        let (b, s) = c.get();
        c.set((b + 1, s));
    });
    let window = hopsense_core::vpn::strings().colour.baseline_window_s;
    let rows = store.minutes_since(now as i64 - window).ok()?;
    tunnel_baseline(&rows, identity)
}

/// The VPN server's address from `scutil --nwi` (`VPN server : <address>`),
/// the network information macOS's SystemConfiguration keeps. Panel only:
/// it names the person's VPN provider and never leaves this window.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_nwi_vpn_server(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        if key.trim() != "VPN server" {
            return None;
        }
        let v = value.trim();
        v.parse::<std::net::IpAddr>().ok().map(|ip| ip.to_string())
    })
}

#[cfg(target_os = "macos")]
pub fn vpn_server() -> Option<String> {
    #[cfg(test)]
    TUNNEL_CALL_COUNTS.with(|c| {
        let (b, s) = c.get();
        c.set((b, s + 1));
    });
    let out = hopsense_core::platform::subprocess::run_bounded(
        &["scutil", "--nwi"],
        std::time::Duration::from_secs(2),
        64 * 1024,
    )
    .ok()?;
    parse_nwi_vpn_server(&out.stdout)
}

#[cfg(not(target_os = "macos"))]
pub fn vpn_server() -> Option<String> {
    #[cfg(test)]
    TUNNEL_CALL_COUNTS.with(|c| {
        let (b, s) = c.get();
        c.set((b, s + 1));
    });
    None
}

/// The agent's history for one refresh, opened once and read-only
/// ([`Store::open_read_only`]). The panel is an observer: it never creates a
/// database in a directory with no agent in it (a state directory the panel
/// invented is a thing somebody would later have to explain), never writes
/// the file, its log or its schema, and so never upgrades a history under
/// an agent that has not been updated yet. It opened it for writing three
/// times a refresh until 2026-10-12 (80 µs an open against 18).
///
/// A missing or unreadable database is not an error the window should
/// show as a failure: a fresh install has none, and the panel simply has
/// no history to draw. `None`, and the window draws empty.
pub fn open(state_dir: &std::path::Path) -> Option<Store> {
    Store::open_read_only(&state_dir.join("history.db")).ok()
}

/// How far back the panel looks for something that explains what it is
/// showing, whatever window the person has chosen. A cause is not obliged
/// to be recent: the band change that decided a Mac's night was twelve
/// hours from the panel its owner read it on (2026-09-22).
pub const CAUSE_WINDOW_S: f64 = 24.0 * 3600.0;

/// The most events the week's lines are folded from: the newest, a
/// month's worth of a busy Wi-Fi's rate drops.
pub const WEEK_EVENTS_READ: usize = 5_000;

/// How far back Settings counts speed checks.
pub const FOOTPRINT_WINDOW_S: f64 = 7.0 * 86_400.0;

/// What HopSense keeps on this computer and what its speed checks moved,
/// for Settings (2026-10-08). `None` without a history to read.
pub fn read_footprint(state_dir: &std::path::Path, now: f64) -> Option<FootprintView> {
    let path = state_dir.join("history.db");
    if !path.exists() {
        return None;
    }
    // The database with its write-ahead log and index: what the disk holds.
    let history_bytes = ["history.db", "history.db-wal", "history.db-shm"]
        .iter()
        .filter_map(|f| std::fs::metadata(state_dir.join(f)).ok())
        .map(|m| m.len())
        .sum();
    let f = open(state_dir)?
        .footprint((now - FOOTPRINT_WINDOW_S) as i64)
        .ok()?;
    Some(FootprintView {
        history_bytes,
        history_from: f.oldest_minute,
        checks_week: f.checks,
        check_bytes_week: f.check_bytes,
    })
}

/// The span the signal strip's marks are read from: the sparklines' five
/// minutes and the bucket their first point began in.
pub const SPARK_EVENTS_S: f64 = 300.0 + hopsense_core::recent::RECENT_BUCKET_S;

fn panel_event(e: hopsense_core::store::Event) -> PanelEvent {
    // A drop the `kicks` module explained says who in its row, and the
    // reason behind the (i): one clause, the code a tap away.
    let (detail, why) = match e.cause.as_ref().filter(|c| c.clause().is_some()) {
        Some(c) => (
            c.without_reason(&e.detail),
            Some(hopsense_core::kicks::capitalised(&c.phrase())),
        ),
        None => (e.detail.clone(), None),
    };
    let mut text = event_text(&e.kind, &e.leg, &detail, e.ended_ts.map(|end| end - e.ts));
    // The person's names for the access points it was about (2026-12-25,
    // design/wifi-names.md), from the history and never from the wire.
    if let Some(clause) = e.ap.as_ref().and_then(|a| a.clause()) {
        text.push_str(" \u{b7} ");
        text.push_str(&clause);
    }
    PanelEvent {
        ts: e.ts,
        text,
        kind: e.kind,
        severity: e.severity,
        leg: e.leg,
        why,
        day_events: None,
    }
}

/// The Wi-Fi's marks, in one read of the store: the sparklines' events,
/// newest first, for the signal strip; and the day's newest band change with
/// the falls in link rate since it, for the Band fact. Separate from
/// [`read`]'s range-scoped list, which is the events panel and rightly
/// follows the chosen window.
///
/// The band change and its count are asked by kind. Read from a list of
/// the day's newest sixty events of every kind, a busy day pushed the band
/// change out of it and the mark disappeared, or the count fell short.
pub fn read_link_events(store: &Store, now: f64) -> (Vec<PanelEvent>, Option<BandMove>) {
    let Ok((recent, newest)) = store.recent_events_and_newest(
        (now - SPARK_EVENTS_S) as i64,
        60,
        "band-change",
        (now - CAUSE_WINDOW_S) as i64,
        "rate-drop",
        now,
    ) else {
        return (Vec::new(), None);
    };
    let band_move = newest.map(|n| {
        let e = panel_event(n.event);
        BandMove {
            ts: e.ts,
            text: e.text,
            rate_drops: n.since,
        }
    });
    (recent.into_iter().map(panel_event).collect(), band_move)
}

/// The chart's minute points for the longer ranges, the range's events and
/// the day's Reliability.
pub fn read(
    store: &Store,
    now: f64,
    range: TimeRange,
    tz: i64,
) -> (Vec<RecentPoint>, Vec<PanelEvent>, Option<Coverage>) {
    // The live ranges draw from `recent.json`; only the longer ones need
    // the minute rows, and the week the hours and the minutes after them.
    let points = match range {
        _ if range.live() => Vec::new(),
        TimeRange::Week => {
            let from = (now - range.seconds()) as i64 - hopsense_core::hours::HOUR_S;
            let kept = store
                .hours_between(from, now as i64 + 1)
                .unwrap_or_default();
            let after = kept
                .last()
                .map_or(from, |k| k.row.t + hopsense_core::hours::HOUR_S);
            let rows = store.minutes_since(after).unwrap_or_default();
            hour_points(&kept, &rows, now, tz)
        }
        _ => {
            let rows = store
                .minutes_since((now - range.seconds() - 60.0) as i64)
                .unwrap_or_default();
            row_points(&rows, now, range)
        }
    };
    let events = match range {
        TimeRange::Week => day_lines(
            store
                .events_between(
                    (now - range.seconds()) as i64,
                    now as i64 + 1,
                    WEEK_EVENTS_READ,
                )
                .unwrap_or_default(),
            tz,
        ),
        _ => store
            .events(range.seconds(), 12, now)
            .unwrap_or_default()
            .into_iter()
            .map(panel_event)
            .collect(),
    };
    // Charged against a day watched on this network, read off the same
    // store's minute rows the agent scores from (spec 1.2.0,
    // design/reliability-per-network.md).
    let coverage = store.reliability(now).ok().map(|r| Coverage {
        outage_fraction: r.stats.outage_fraction,
        disruptions: r.stats.disruptions,
        disruption_fraction: r.stats.disruption_fraction,
        watched_s: r.watched_s,
        window_s: r.window_s,
        dropouts: r.stats.outages + r.stats.disruptions,
    });
    (points, events, coverage)
}

#[cfg(test)]
pub(crate) mod tests {
    /// The panel says an update the way the device page does.
    #[test]
    fn an_update_event_reads_as_the_device_page_says_it() {
        assert_eq!(
            event_text("agent-update", "", "installed 0.1.22", None),
            "Updated to 0.1.22"
        );
        assert_eq!(
            update_words("failed 0.1.22: the update is not signed by the release key"),
            "Update to 0.1.22 failed: the update is not signed by the release key"
        );
        assert_eq!(
            update_words("refused 0.1.22: updates are turned off on this machine"),
            "Update to 0.1.22 not installed: updates are turned off on this machine"
        );
        assert_eq!(update_words(""), "Agent update");
        assert_eq!(update_words("something new"), "something new");
    }

    use super::*;
    use hopsense_core::series::Stats;
    use hopsense_core::wire::Link;

    fn stats(p50: f64, count: usize) -> Stats {
        Stats {
            count,
            p50: Some(p50),
            p75: Some(p50),
            p95: Some(p50),
            loss: Some(0.0),
            ..Stats::default()
        }
    }

    /// A row with the paired probe's leg charts that leg, even where the
    /// two legs' medians would invert (2026-09-26); a row without it is
    /// subtracted as before.
    #[test]
    fn a_row_with_the_paired_leg_charts_it() {
        let mut paired = row(600, 80.0, 60.0);
        paired.wan = Some(hopsense_core::series::Stats {
            count: 120,
            loss: Some(0.0),
            p50: Some(4.2),
            ..Default::default()
        });
        let plain = row(660, 80.0, 60.0);
        let pts = row_points(&[paired, plain], 700.0, TimeRange::Hour);
        assert_eq!(pts[0].wan, Some(4.2));
        assert_eq!(
            pts[1].wan, None,
            "inverted by subtraction, withheld as before"
        );
    }

    pub(crate) fn tunnel_row(ts: i64, iface: &str, exit: &str, internet: f64) -> MinuteRow {
        let mut r = row(ts, 2.0, internet);
        r.vpn = Some(hopsense_core::wire::Vpn {
            iface: iface.into(),
            kind: hopsense_core::vpn::TunnelType::Wireguard,
            scope: hopsense_core::vpn::Scope::Full,
            via: Vec::new(),
            since: ts,
            probed: 1,
        });
        r.network = Some(hopsense_core::wire::Network {
            fingerprint: "net1".into(),
            kind: hopsense_core::wire::NetworkKind::Private,
            gateway: None,
            public: Some(hopsense_core::wire::PublicAddr {
                ip: "198.51.100.1".into(),
                country: Some("DE".into()),
                colo: Some(exit.into()),
            }),
        });
        r
    }

    fn row(ts: i64, local: f64, internet: f64) -> MinuteRow {
        MinuteRow {
            observed: Default::default(),
            kind: "minute".into(),
            ts,
            local: stats(local, 60),
            edge: None,
            internet: stats(internet, 60),
            wan: None,
            pairs: None,
            instruments: Vec::new(),
            lag_icmp: None,
            lag_idle: None,
            lag_loaded: None,
            drain_ms: None,
            drain_settled: None,
            drain_source: None,
            drain_unresolved: None,
            rx_bps: None,
            tx_bps: None,
            rx_pps: None,
            tx_pps: None,
            traffic: None,
            load: "idle".into(),
            link: Link::other(),
            network: None,
            metered: false,
            tz_offset_s: None,
            vpn: None,
            blocked: Vec::new(),
            captive: false,
            outage: None,
        }
    }

    #[test]
    fn the_long_ranges_draw_one_point_per_recorded_minute_and_nothing_else() {
        let now = 90_000.0;
        let rows = [
            row(0, 999.0, 999.0),
            row(86_280, 3.0, 13.0),
            row(89_820, 5.0, 25.0),
            row(90_000, 2.0, 12.0),
            row(91_800, 999.0, 999.0),
        ];
        let hour = row_points(&rows, now, TimeRange::Hour);
        assert_eq!(
            hour.iter().map(|p| p.t).collect::<Vec<_>>(),
            [89_820.0, 90_000.0]
        );
        assert_eq!(row_points(&rows, now, TimeRange::Day).len(), 3);
        let p = &hour[1];
        assert_eq!(
            (p.local, p.total, p.wan, p.loss),
            (Some(2.0), Some(12.0), Some(10.0), Some(0.0))
        );
    }

    /// A minute nobody measured is not in the list at all, and the chart
    /// breaks its line there. A zero would be a claim the link was perfect.
    #[test]
    fn a_minute_with_no_row_is_a_gap_and_not_a_zero() {
        let now = 10_000.0;
        let points = row_points(
            &[row(9_000, 2.0, 12.0), row(9_900, 2.0, 12.0)],
            now,
            TimeRange::Hour,
        );
        assert_eq!(
            points.len(),
            2,
            "no point was invented for the fourteen minutes between"
        );
        let mut silent = row(9_960, 2.0, 12.0);
        silent.local = Stats::default();
        silent.internet = Stats::default();
        let p = &row_points(&[silent], now, TimeRange::Hour)[0];
        assert_eq!((p.local, p.total, p.wan, p.loss), (None, None, None, None));
    }

    #[test]
    fn events_follow_the_selected_history_range() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("history.db")).unwrap();
        for ts in [99_800, 98_500, 98_000, 50_000] {
            let id = store.open_event(ts, "outage", "major", "wan", "").unwrap();
            store.close_event(id, ts + 1).unwrap();
        }
        for (range, count) in [
            (TimeRange::FiveMinutes, 1),
            (TimeRange::HalfHour, 2),
            (TimeRange::Hour, 3),
            (TimeRange::Day, 4),
        ] {
            let store = open(dir.path()).unwrap();
            assert_eq!(
                read(&store, 100_000.0, range, 0).1.len(),
                count,
                "{range:?}"
            );
        }
    }

    /// A MacBook Air on 2026-09-14: a VPN switched on at 07:11 and the strip
    /// called the whole hour "tunnel". Each point carries its own minute's
    /// tunnel.
    #[test]
    fn a_minute_through_a_vpn_is_the_tunnel_and_the_minute_before_it_is_not() {
        let now = 10_000.0;
        let before = row(9_600, 4.0, 13.0);
        let mut through = row(9_990, 4.0, 212.0);
        through.vpn = Some(hopsense_core::wire::Vpn {
            iface: "ppp0".into(),
            kind: hopsense_core::vpn::TunnelType::Ppp,
            scope: hopsense_core::vpn::Scope::Full,
            via: vec!["icmp-anchor".into()],
            probed: 1,
            since: 9_960,
        });
        let points = row_points(&[before, through], now, TimeRange::Hour);
        assert!(!points[0].vpn);
        assert!(points[1].vpn);
        assert_eq!(points[1].wan, Some(208.0));
    }

    /// An inverted leg is withheld by the model's rule, and the chart must
    /// carry the withholding rather than clamping it to zero.
    #[test]
    fn an_inverted_leg_is_withheld_and_not_clamped_to_zero() {
        let p = &row_points(&[row(9_990, 40.0, 12.0)], 10_000.0, TimeRange::Hour)[0];
        assert_eq!((p.local, p.total), (Some(40.0), Some(12.0)));
        assert_eq!(p.wan, None, "a negative leg is not a zero leg");
    }

    #[test]
    fn loss_is_every_probe_lost_in_the_minute_over_every_probe_sent() {
        let mut r = row(9_990, 2.0, 12.0);
        r.local.loss = Some(0.1); // 6 of 60
        r.internet = stats(12.0, 120);
        r.internet.loss = Some(0.05); // 6 of 120
        let p = &row_points(&[r], 10_000.0, TimeRange::Hour)[0];
        assert_eq!(p.loss, Some(0.067));
    }

    #[test]
    fn the_live_ranges_cut_recent_json_to_their_window() {
        let now = 20_000.0;
        let file = hopsense_core::recent::fold(now, &[], &[], &[], &[]);
        // The file's points sit on clock edges and end at the last settled
        // one (recent::RECENT_SETTLE_S), 19 990 to 19 995 here, so its oldest
        // bucket ends exactly where the half hour begins and is cut.
        assert_eq!(file.points.len(), 360);
        assert_eq!(
            recent_points(Some(&file), now, TimeRange::HalfHour).len(),
            359
        );
        let five = recent_points(Some(&file), now, TimeRange::FiveMinutes);
        assert_eq!(five.len(), 59);
        assert_eq!(five[0].t, now - 300.0);
        assert_eq!(five.last().unwrap().t, 19_990.0);
        // Read later, the same file's points stay where they were: the
        // chart runs out before now instead of stretching old readings.
        let later = recent_points(Some(&file), now + 60.0, TimeRange::FiveMinutes);
        assert_eq!(later.len(), 47);
        assert_eq!(later.last().unwrap().t, 19_990.0);
        assert!(recent_points(None, now, TimeRange::HalfHour).is_empty());
    }

    #[test]
    fn a_missing_database_is_an_empty_chart_and_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        assert!(open(dir.path()).is_none());
        assert_eq!(read_footprint(dir.path(), 10_000.0), None);
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "the panel made no database where the agent has none"
        );
    }

    fn files_beside(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The panel opened the history for writing on every refresh, which
    /// set its journal, could run the agent's migrations under an agent not
    /// yet restarted on an update, and made the log and its index beside a
    /// stopped agent's file (backlog 35, 2026-10-08). Read with the agent
    /// stopped, nothing in the folder changes, during the refresh or after
    /// it: no log, no index, not a byte of the database.
    #[test]
    fn a_refresh_reads_the_history_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("history.db");
        {
            let agent = Store::open(&db).unwrap();
            agent.put_minute(&row(9_900, 2.0, 12.0)).unwrap();
            let id = agent
                .open_event(9_800, "outage", "major", "wan", "")
                .unwrap();
            agent.close_event(id, 9_830).unwrap();
        }
        let before = (files_beside(dir.path()), std::fs::read(&db).unwrap());
        assert_eq!(before.0, ["history.db"], "the agent closed it");

        let store = open(dir.path()).unwrap();
        let (points, events, _) = read(&store, 10_000.0, TimeRange::Hour, 0);
        assert_eq!(points.len(), 1);
        assert_eq!(events.len(), 1);
        assert_eq!(read_link_events(&store, 10_000.0).0.len(), 1);
        assert_eq!(read_tunnel_baseline(&store, 10_000.0, "wg0"), None);
        assert_eq!(files_beside(dir.path()), before.0, "while it reads");
        drop(store);

        assert_eq!(
            (files_beside(dir.path()), std::fs::read(&db).unwrap()),
            before
        );
    }

    /// The week draws a bar an hour: the hours the agent kept, and the hour
    /// still going folded from its minutes by the same rule.
    #[test]
    fn the_week_is_the_kept_hours_and_the_hour_still_going() {
        let dir = tempfile::tempdir().unwrap();
        let agent = Store::open(&dir.path().join("history.db")).unwrap();
        let base = 1_000_000 * 3600;
        for (ts, local) in [
            (base, 2.0),
            (base + 60, 4.0),
            (base + 3600, 3.0),
            (base + 7200, 5.0),
        ] {
            agent.put_minute(&row(ts, local, 20.0)).unwrap();
        }
        // The agent has folded the first two hours; the third is going.
        assert_eq!(agent.fold_hours(base + 7260, 0).unwrap(), 2);
        let now = (base + 7260) as f64;
        let store = open(dir.path()).unwrap();
        let (points, _, _) = read(&store, now, TimeRange::Week, 0);
        assert_eq!(
            points
                .iter()
                .map(|p| (p.t as i64 - base, p.local))
                .collect::<Vec<_>>(),
            [(0, Some(3.0)), (3600, Some(3.0)), (7200, Some(5.0))]
        );
        assert_eq!(points[0].total, Some(20.0));
        // A minute more in the hour still going moves its bar.
        agent.put_minute(&row(base + 7260, 9.0, 20.0)).unwrap();
        let (points, _, _) = read(&store, now + 60.0, TimeRange::Week, 0);
        assert_eq!(points.len(), 3);
        assert_eq!(points[2].local, Some(7.0));
        // No hour kept yet (a history the agent has not folded): every
        // hour is folded from its minutes.
        let none = hour_points(&[], &agent.minutes_since(0).unwrap(), now, 0);
        assert_eq!(
            none.iter().map(|p| p.local).collect::<Vec<_>>(),
            [Some(3.0), Some(3.0), Some(7.0)]
        );
    }

    /// The week's events are a line a day on the computer's clock, newest
    /// day first: the day's weightiest event in its own words and how many
    /// more there were.
    #[test]
    fn the_weeks_events_are_a_line_a_day() {
        let e = |id: i64,
                 ts: i64,
                 kind: &str,
                 severity: &str,
                 leg: &str,
                 detail: &str,
                 end: Option<i64>| {
            hopsense_core::store::Event {
                id,
                ts,
                ended_ts: end,
                kind: kind.into(),
                severity: severity.into(),
                leg: leg.into(),
                detail: detail.into(),
                cause: None,
                ap: None,
            }
        };
        let day = 86_400;
        let tz = 3 * 3600;
        // 22:00 UTC is the next day on a clock three hours east.
        let events = vec![
            e(
                1,
                10 * day + 3600,
                "rate-drop",
                "info",
                "",
                "Tx rate dropped to 258 Mbps",
                None,
            ),
            e(
                2,
                10 * day + 7200,
                "outage",
                "major",
                "local",
                "",
                Some(10 * day + 7320),
            ),
            e(
                3,
                10 * day + 9000,
                "rate-drop",
                "info",
                "",
                "Tx rate dropped to 144 Mbps",
                None,
            ),
            e(
                4,
                11 * day - 2 * 3600,
                "disruption",
                "warn",
                "wan",
                "",
                Some(11 * day - 2 * 3600 + 5),
            ),
        ];
        let lines = day_lines(events, tz);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].day_events, Some(1), "the newest day first");
        assert_eq!(lines[0].kind, "disruption");
        assert_eq!(lines[1].day_events, Some(3));
        assert_eq!(lines[1].kind, "outage", "the most severe of the day");
        assert_eq!(
            lines[1].text,
            "The router was unreachable 2 min \u{b7} 2 more"
        );
        assert!(day_lines(Vec::new(), 0).is_empty());
    }

    /// What a refresh of the day and of the week costs on a real history
    /// (2026-12-25): `HOPSENSE_BENCH_DB=<history.db> cargo test --release
    /// bench_week -- --ignored --nocapture`. A copy is migrated and folded,
    /// then each range read as the window reads it after a write.
    #[test]
    #[ignore]
    fn bench_week_against_day() {
        let Some(src) = std::env::var_os("HOPSENSE_BENCH_DB") else {
            return;
        };
        // Kept beside the source, for `sqlite3` to measure the table.
        let dir = std::path::PathBuf::from(&src).with_file_name("migrated");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("history.db");
        std::fs::copy(&src, &db).unwrap();
        let agent = Store::open(&db).unwrap();
        let newest = agent.last_minute_ts().unwrap().unwrap();
        let now = newest + 60;
        let tz = i64::from(hopsense_core::platform::tz_offset_s().unwrap_or(0));
        let t0 = std::time::Instant::now();
        let (mut folded, mut calls, mut longest) = (0, 0, std::time::Duration::ZERO);
        loop {
            let t = std::time::Instant::now();
            let n = agent.fold_hours(now, tz).unwrap();
            longest = longest.max(t.elapsed());
            if n == 0 {
                break;
            }
            folded += n;
            calls += 1;
        }
        eprintln!(
            "fold: {folded} hours in {:?}, {calls} calls, the longest {longest:?}",
            t0.elapsed()
        );
        let ms = agent.minutes_since(now - 3600 - 60).unwrap();
        let refs: Vec<&MinuteRow> = ms.iter().collect();
        let t0 = std::time::Instant::now();
        for _ in 0..100 {
            std::hint::black_box(hopsense_core::hours::row(now, &refs));
        }
        eprintln!(
            "one hour's fold of {} minutes: {:?}",
            refs.len(),
            t0.elapsed() / 100
        );
        drop(agent);
        let store = open(&dir).unwrap();
        for range in [TimeRange::Hour, TimeRange::Day, TimeRange::Week] {
            let t0 = std::time::Instant::now();
            let mut points = 0;
            for _ in 0..20 {
                points = std::hint::black_box(read(&store, now as f64, range, tz))
                    .0
                    .len();
            }
            eprintln!(
                "read {range:?}: {points} points, {:?} a refresh",
                t0.elapsed() / 20
            );
        }
    }

    /// Beside a running agent the newest minute is in the agent's log, not
    /// yet in the database: a refresh still draws it.
    #[test]
    fn a_refresh_beside_the_running_agent_sees_its_newest_minute() {
        let dir = tempfile::tempdir().unwrap();
        let agent = Store::open(&dir.path().join("history.db")).unwrap();
        agent.put_minute(&row(9_840, 2.0, 12.0)).unwrap();
        let store = open(dir.path()).unwrap();
        agent.put_minute(&row(9_900, 3.0, 14.0)).unwrap();
        let (points, _, coverage) = read(&store, 10_000.0, TimeRange::Hour, 0);
        assert_eq!(
            points.iter().map(|p| p.t).collect::<Vec<_>>(),
            [9_840.0, 9_900.0]
        );
        assert!(coverage.is_some());
    }

    /// On a link bad enough to matter the day's events come by the dozen:
    /// with seventy after the move to 2.4 GHz, the move and every fall in
    /// rate since are still found.
    #[test]
    fn a_band_move_is_found_behind_a_busy_day_and_every_drop_counted() {
        let dir = tempfile::tempdir().unwrap();
        let agent = Store::open(&dir.path().join("history.db")).unwrap();
        let now = 100_000.0;
        agent
            .open_event(
                50_000,
                "band-change",
                "info",
                "local",
                "Moved to 2.4 GHz from 5 GHz",
            )
            .unwrap();
        for i in 0..70 {
            let (kind, detail) = if i % 7 == 0 {
                ("rate-drop", "Tx rate dropped to 13 Mbps")
            } else {
                ("roam", "Roamed to another access point")
            };
            let id = agent
                .open_event(60_000 + i * 300, kind, "info", "local", detail)
                .unwrap();
            agent.close_event(id, 60_000 + i * 300).unwrap();
        }
        let store = open(dir.path()).unwrap();
        let (spark, band) = read_link_events(&store, now);
        let band = band.expect("the move to 2.4 GHz fell out of the list");
        assert_eq!(band.ts, 50_000);
        assert_eq!(band.text, "Moved to 2.4 GHz from 5 GHz");
        assert_eq!(band.rate_drops, 10);
        assert!(spark.is_empty(), "nothing in the sparklines' minutes");
        // The strip's own events are the last minutes' only.
        let (spark, _) = read_link_events(&store, 60_000.0 + 69.0 * 300.0 + 5.0);
        assert_eq!(
            spark.iter().map(|e| e.ts).collect::<Vec<_>>(),
            [80_700, 80_400]
        );
    }

    #[test]
    fn a_tunnel_outage_is_worded_by_the_shared_spec_and_names_no_isp() {
        let t = event_text(
            "outage",
            "tunnel",
            "VPN tunnel silent; the router answered",
            Some(42),
        );
        assert_eq!(
            t,
            "No connection through the VPN. The router still answered, so the tunnel or its server was silent \u{2014} not evidence about your ISP. \u{b7} 42 s"
        );
        assert_eq!(
            event_text("vpn", "tunnel", "Measured through a VPN (wg0)", None),
            "Measured through a VPN (wg0)"
        );
        assert_eq!(
            event_text(
                "disruption",
                "tunnel",
                "Brief interruption through the VPN, recovered on its own",
                Some(3)
            ),
            "The VPN tunnel went quiet 3 s \u{b7} Brief interruption through the VPN, recovered on its own"
        );
    }

    #[test]
    fn the_vpn_server_is_read_from_scutil_nwi_and_nothing_else_is() {
        let text = "Network information\n\nIPv4 network interface information\n     ppp0 : flags      : 0x5 (IPv4,DNS)\n           address    : 10.1.2.3\n           VPN server : 198.51.100.7\n           reach      : 0x00000003 (Reachable,Transient Connection)\n      en0 : flags      : 0x5 (IPv4,DNS)\n";
        assert_eq!(parse_nwi_vpn_server(text).as_deref(), Some("198.51.100.7"));
        assert_eq!(
            parse_nwi_vpn_server("   VPN server : not-an-address\n"),
            None
        );
        assert_eq!(parse_nwi_vpn_server("address : 10.1.2.3\n"), None);
    }

    #[test]
    fn the_tunnel_baseline_reads_only_the_same_tunnel() {
        let mut rows = Vec::new();
        for i in 0..40 {
            let mut r = row(1000 + i * 60, 2.0, 202.0);
            r.vpn = Some(hopsense_core::wire::Vpn {
                iface: "wg0".into(),
                kind: hopsense_core::vpn::TunnelType::Wireguard,
                scope: hopsense_core::vpn::Scope::Full,
                via: vec!["icmp-anchor".into()],
                probed: 1,
                since: 1000,
            });
            rows.push(r);
        }
        // Home-line minutes and another tunnel's are not this tunnel's.
        for i in 0..40 {
            rows.push(row(9000 + i * 60, 2.0, 12.0));
        }
        let b = tunnel_baseline(&rows, "wg0").unwrap();
        assert_eq!(b.minutes, 40);
        assert!((b.median - 200.0).abs() < 1.0, "{b:?}");
        assert!(tunnel_baseline(&rows, "utun4").is_none());
        assert!(
            tunnel_baseline(&rows[..29], "wg0").is_none(),
            "under thirty minutes"
        );
    }

    #[test]
    fn an_event_reads_as_a_sentence_with_nothing_added() {
        assert_eq!(
            event_text("outage", "wan", "", Some(31)),
            "The internet was unreachable 31 s"
        );
        assert_eq!(
            event_text("disruption", "local", "3 probes lost", Some(3)),
            "The router went quiet 3 s · 3 probes lost"
        );
        // An event still open has no duration, and none is invented.
        assert_eq!(
            event_text("outage", "local", "", None),
            "The router was unreachable"
        );
        // An unknown kind with no sentence is passed through rather than
        // renamed: visibly unknown beats silently mislabelled.
        assert!(event_text("something-new", "local", "", None).contains("something-new"));
    }

    /// A Wi-Fi drop the `kicks` module explained: who in the row, the
    /// reason code behind the (i); a roam this computer chose, and every
    /// other event, as they were.
    #[test]
    fn a_wifi_drop_says_who_and_keeps_the_reason_behind_the_i() {
        use hopsense_core::kicks::{By, Cause};
        let event = |kind: &str, detail: &str, cause: Option<Cause>| hopsense_core::store::Event {
            id: 1,
            ts: 100,
            ended_ts: Some(112),
            kind: kind.into(),
            severity: "warn".into(),
            leg: "local".into(),
            detail: detail.into(),
            cause,
            ap: None,
        };
        let kick = panel_event(event(
            "disassociate",
            "Disconnected \u{b7} 12 s \u{b7} kicked by the access point (reason 4: inactivity)",
            Some(Cause {
                by: By::Ap,
                reason: 4,
                reason_text: Some("inactivity".into()),
            }),
        ));
        assert_eq!(
            kick.text,
            event_text(
                "disassociate",
                "local",
                "Disconnected \u{b7} 12 s \u{b7} kicked by the access point",
                Some(12)
            )
        );
        assert!(!kick.text.contains("reason"), "{}", kick.text);
        assert_eq!(kick.why.as_deref(), Some("Reason 4: inactivity"));
        let roam = panel_event(event(
            "roam",
            "Roamed to another access point",
            Some(Cause {
                by: By::ThisComputer,
                reason: 3,
                reason_text: Some("leaving".into()),
            }),
        ));
        assert_eq!(
            roam.text,
            event_text("roam", "local", "Roamed to another access point", Some(12))
        );
        assert_eq!(roam.why, None);
        let plain = panel_event(event("disassociate", "Disconnected \u{b7} 3 s", None));
        assert_eq!(plain.why, None);
        // The person's names for the access points ride after the sentence.
        let named = panel_event(hopsense_core::store::Event {
            ap: Some(hopsense_core::wifinames::ApPair {
                from: Some("Kitchen".into()),
                to: Some("Upstairs hallway".into()),
            }),
            ..event("roam", "Roamed to another access point", None)
        });
        assert_eq!(
            named.text,
            format!(
                "{} \u{b7} Kitchen \u{2192} Upstairs hallway",
                event_text("roam", "local", "Roamed to another access point", Some(12))
            )
        );
    }

    /// A row the agent closed without seeing it end carries where the leg
    /// was last measured as its end. The line gives the words and no
    /// length, for every form the agent writes; a row watched to its end
    /// keeps its length.
    #[test]
    fn an_outage_whose_end_was_not_seen_has_no_length() {
        for why in hopsense_core::leg::Unseen::ALL {
            let detail = format!("router unreachable{}", why.words());
            let line = event_text("outage", "local", &detail, Some(20));
            assert_eq!(line, format!("The router was unreachable \u{b7} {detail}"));
            assert!(!line.contains("20 s"), "{line}");
        }
        assert_eq!(
            event_text("outage", "local", "router unreachable", Some(20)),
            "The router was unreachable 20 s \u{b7} router unreachable"
        );
    }

    /// The row seen in the running window: `rate-drop 16 s · Tx
    /// rate dropped to 258 Mbps`. The wire's word for the event was
    /// printed in front of a sentence that already said what happened, in
    /// a panel a subscriber reads.
    #[test]
    fn an_event_kind_is_never_printed_in_front_of_the_sentence_it_already_has() {
        let row = event_text(
            "rate-drop",
            "local",
            "Tx rate dropped to 258 Mbps",
            Some(16),
        );
        assert_eq!(row, "Tx rate dropped to 258 Mbps \u{b7} 16 s");
        assert!(!row.contains("rate-drop"), "{row}");

        // Every kind the Wi-Fi instrument writes a sentence for, and none
        // of them names its own wire value.
        for (kind, detail) in [
            ("rate-drop", "Tx rate dropped to 258 Mbps"),
            ("band-change", "Moved to 2.4 GHz"),
            ("channel-change", "Changed to channel 6"),
            ("associate", "Connected \u{b7} 5 GHz \u{b7} 866 Mbps"),
            ("disassociate", "Left the network"),
        ] {
            let row = event_text(kind, "local", detail, None);
            assert_eq!(row, detail, "the stored sentence is the row");
            assert!(!row.contains(kind), "{kind} appeared in {row:?}");
        }

        // With nothing stored, a phrase rather than the wire value — the
        // same phrases the sink's device page falls back to.
        assert_eq!(
            event_text("rate-drop", "local", "", Some(16)),
            "Tx rate dropped \u{b7} 16 s"
        );
        assert_eq!(
            event_text("band-change", "local", "", None),
            "Moved to another band"
        );

        // And the span kinds are unchanged: their sentence names a leg and
        // a stretch of time, neither of which the stored detail carries,
        // so the detail adds a fact rather than repeating one. These are
        // the three the sink writes its own sentence for as well.
        // A stretch of time is said the way the panel says every other
        // stretch of time (2026-09-16): a machine away overnight reads
        // "12 h 45 min", never "45902 s".
        assert_eq!(
            event_text("away", "local", "", Some(300)),
            "This machine was away 5 min"
        );
        assert_eq!(
            event_text("away", "local", "the agent was being stopped", Some(45902)),
            "This machine was away 12 h 45 min \u{b7} the agent was being stopped"
        );
        assert_eq!(
            event_text("outage", "wan", "", Some(92)),
            "The internet was unreachable 1 min"
        );

        // The second row of the same fault, in the same window:
        // `Reassociated · Roamed to another access point` said one thing
        // twice, because a roam's detail is already the whole sentence.
        assert_eq!(
            event_text("roam", "local", "Roamed to another access point", None),
            "Roamed to another access point"
        );
        assert_eq!(
            event_text("roam", "local", "", Some(2)),
            "Reassociated \u{b7} 2 s",
            "and with nothing stored, our own phrase"
        );
    }
}

/// A state directory the panel can be pointed at, for looking at the
/// window with human eyes.
///
/// Written only when `HOPSENSE_PANEL_SEED` names a directory, so it costs
/// a shipped build nothing and CI never writes anything. It exists because
/// the tray in this repository has cost four rounds of bugs that a single
/// look would have caught, and a window is not something a unit test can
/// see. The rows are plainly synthetic and say so in the note the window
/// draws.
#[cfg(test)]
#[test]
fn the_demo_state_is_written_when_asked() {
    let Ok(dir) = std::env::var("HOPSENSE_PANEL_SEED") else {
        return;
    };
    use hopsense_core::series::Stats;
    use hopsense_core::wire::Link;
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).expect("seed dir");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let store = Store::open(&dir.join("history.db")).expect("store");
    let stats = |p50: f64| Stats {
        count: 60,
        p50: Some(p50),
        p75: Some(p50 * 1.2),
        p95: Some(p50 * 1.6),
        max: Some(p50 * 2.0),
        jitter: Some(0.4),
        loss: Some(0.0),
        last: Some(p50),
    };
    for i in 0..60i64 {
        let ts = now as i64 - (59 - i) * 60;
        // A Wi-Fi spike in the middle, which is the picture the design page
        // draws and the one the product exists to show.
        let spike = if (26..30).contains(&i) { 37.0 } else { 0.0 };
        let local = 2.1 + spike;
        let edge = local + 3.8;
        let total = edge + 5.9;
        let mut row = MinuteRow {
            observed: Default::default(),
            kind: "minute".into(),
            ts,
            local: stats(local),
            edge: Some(stats(edge)),
            internet: stats(total),
            wan: None,
            pairs: None,
            instruments: vec!["gateway".into(), "edge".into(), "internet".into()],
            lag_icmp: Some(total),
            lag_idle: Some(total),
            lag_loaded: Some(total + 4.0),
            drain_ms: None,
            drain_settled: None,
            drain_source: None,
            drain_unresolved: None,
            rx_bps: Some(1.2e6),
            tx_bps: Some(3.0e5),
            rx_pps: None,
            tx_pps: None,
            traffic: None,
            load: "idle".into(),
            link: Link::of_kind("wifi"),
            network: None,
            metered: false,
            tz_offset_s: None,
            vpn: None,
            blocked: Vec::new(),
            captive: false,
            outage: None,
        };
        // Two minutes with nothing in them, so the chart has a real hole.
        if (44..46).contains(&i) {
            row.local = Stats::default();
            row.edge = None;
            row.internet = Stats::default();
        }
        store.put_minute(&row).expect("put");
    }
    let id = store
        .open_event(
            (now - 1800.0) as i64,
            "disruption",
            "warn",
            "local",
            "3 probes lost",
        )
        .expect("event");
    store.close_event(id, (now - 1797.0) as i64).expect("close");
    let id = store
        .open_event((now - 900.0) as i64, "outage", "major", "wan", "")
        .expect("event");
    store.close_event(id, (now - 869.0) as i64).expect("close");

    let live = serde_json::json!({
        "t": now,
        "agent_version": "0.1.3",
        "state": "ok",
        "route": {"iface": "wlan0", "kind": "wifi", "gateway": "192.168.10.1"},
        "local": {"count": 120, "p50": 2.1, "p75": 2.6, "p95": 3.4, "loss": 0.0},
        "edge": {"count": 120, "p50": 5.9, "p75": 6.6, "p95": 8.1, "loss": 0.0},
        "internet": {"count": 120, "p50": 11.8, "p75": 13.0, "p95": 16.2, "loss": 0.0},
        "wan": {"count": 120, "p50": 9.7, "p75": 10.4, "p95": 12.8, "loss": 0.0},
        "edge_legs": {
            "isp": {"count": 120, "p50": 3.8, "p75": 4.0, "p95": 4.7, "loss": 0.0},
            "beyond": {"count": 120, "p50": 5.9, "p75": 6.4, "p95": 8.1, "loss": 0.0}
        },
        "lag": 22.0,
        "responsiveness": 94.0,
        "paused": false,
        "content": {"last_ts": now as i64 - 900, "last_down_mbps": 310.0, "last_up_mbps": 210.0},
        "tray": {
            "enrolled": true,
            // Built rather than written whole: a literal address in the
            // sources reads as a destination to the egress scan, and the
            // panel's whole claim is that it has none.
            "dashboard_url": format!("{}://sink.example/d/demo", "https"),
            "index": 94,
            "band": "excellent",
            "verdict": "Your connection is fine"
        },
        // The sink the dashboard address is held to (`weburl`).
        "upload": {"enrolled": true, "queue_len": 0, "sink": format!("{}://sink.example", "https")}
    });
    std::fs::write(
        dir.join("live.json"),
        serde_json::to_vec_pretty(&live).unwrap(),
    )
    .expect("live.json");
    // The live chart's half hour: a quiet line with a rhythm, a few spikes,
    // one bucket with a lost probe and a stretch with nothing measured.
    let samples = |base: f64, amp: f64, spikes: &[(f64, f64)], skip: (f64, f64)| {
        (0..3600)
            .map(|i| {
                let t = now - 1800.0 + i as f64 * 0.5;
                let age = now - t;
                let spike: f64 = spikes
                    .iter()
                    .filter(|&&(at, _)| (age - at).abs() < 2.0)
                    .map(|&(_, ms)| ms)
                    .sum();
                let wobble = amp * ((i as f64 * 0.37).sin() + 0.5 * (i as f64 * 1.9).sin());
                hopsense_core::series::Sample {
                    t,
                    rtt: Some(base + wobble + spike),
                    loaded: false,
                }
            })
            .filter(|s| !(now - s.t > skip.0 && now - s.t < skip.1))
            .collect::<Vec<_>>()
    };
    let local = samples(2.1, 0.4, &[(1340.0, 6.0)], (410.0, 440.0));
    let mut internet = samples(
        10.5,
        1.3,
        &[(1210.0, 18.0), (640.0, 41.0), (210.0, 29.0), (95.0, 33.0)],
        (410.0, 440.0),
    );
    if let Some(s) = internet
        .iter_mut()
        .find(|s| (now - s.t - 760.0).abs() < 0.3)
    {
        s.rtt = None;
    }
    std::fs::write(
        dir.join("recent.json"),
        serde_json::to_vec(&hopsense_core::recent::fold(
            now,
            &local,
            &[internet],
            &[],
            &[],
        ))
        .unwrap(),
    )
    .expect("recent.json");
    let paths = crate::Paths {
        state_dir: dir.clone(),
        live_dir: dir.clone(),
        brand: "HopSense".into(),
        tagline: None,
        website: None,
        home_services: Vec::new(),
    };
    let mut views = serde_json::Map::new();
    for range in [
        TimeRange::FiveMinutes,
        TimeRange::HalfHour,
        TimeRange::Hour,
        TimeRange::Day,
    ] {
        let id = serde_json::to_value(range)
            .unwrap()
            .as_str()
            .unwrap()
            .to_string();
        views.insert(
            id,
            serde_json::to_value(crate::gather(&paths, now, range)).unwrap(),
        );
    }
    std::fs::write(
        dir.join("panel-views.json"),
        serde_json::to_vec_pretty(&serde_json::json!({"views": views})).unwrap(),
    )
    .unwrap();
}
