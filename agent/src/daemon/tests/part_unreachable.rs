//! Part of the internet not answering (`part-unreachable`,
//! since 2026-11-15): every destination of one
//! network the agent already asks goes silent while another network
//! answers. Before this, one of the two scored networks gone took the index
//! to about 31 and the tray said "Everything past your router is slow" for
//! the five or six minutes the bench takes to seat a standby that answers;
//! then every surface said "fine" while that network was as unreachable as
//! before. The state is on no leg and never touches the index, as
//! `dns-failing` is.

use super::*;
use crate::tray::verdict::{self, Case};

/// The kind as the wire carries it, written out so the tests read the
/// protocol's name rather than the code's.
const KIND: &str = "part-unreachable";

/// Cloudflare's destinations in [`two_networks`]: the seated pair's
/// address, its sibling, QUIC to the anchor and the trace page.
const CLOUDFLARE: [&str; 5] = [
    "icmp-anchor",
    "tcp-anchor",
    "tcp-cf",
    "quic-anchor",
    "http-trace",
];
/// Google's: the pool's handshake and QUIC, both by name.
const GOOGLE: [&str; 2] = ["tcp-google", "quic-google"];
/// The far target's connection, a host of the service's operator.
const FAR: &str = "http-far-one";

/// The pool every hosted home is served (`probeconfig.Household`), with
/// its real targets, so each destination falls in the group it would on a
/// subscriber's machine, and a far target beside it.
fn two_networks() -> ProbeConfig {
    let observed = |key: &str, kind: Kind, target: &str| InstrumentCfg {
        key: key.into(),
        kind,
        target: target.into(),
        port: None,
        sni: None,
        path: None,
        observed: true,
    };
    let google = ["dns", "google"].join(".");
    let trace = ["one"; 4].join(".");
    let mut cfg = ProbeConfig {
        version: 9,
        ..ProbeConfig::default()
    };
    cfg.internet.extend([
        InstrumentCfg {
            port: Some(443),
            sni: Some(google.clone()),
            ..observed("quic-google", Kind::Quic, &google)
        },
        InstrumentCfg {
            port: Some(443),
            sni: Some("1.1.1.1".into()),
            ..observed("quic-anchor", Kind::Quic, "1.1.1.1")
        },
        observed("dns-resolver", Kind::Dns, "dns.example"),
        InstrumentCfg {
            path: Some("/cdn-cgi/trace".into()),
            ..observed("http-trace", Kind::Http, &trace)
        },
        InstrumentCfg {
            path: Some("/far".into()),
            ..observed(FAR, Kind::Http, "far.example")
        },
    ]);
    cfg
}

/// An enrolled machine running `cfg`, every instrument started.
fn harness_on(cfg: &ProbeConfig) -> Harness {
    harness_paired_on(cfg, false)
}

/// [`harness_on`], with the paired probe when `pairs`.
fn harness_paired_on(cfg: &ProbeConfig, pairs: bool) -> Harness {
    let json = serde_json::to_string(cfg).unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.meta_set(META_PROBE_CONFIG, &json).unwrap();
        s.meta_set(META_PROBE_CONFIG_AGENT, AGENT_VERSION).unwrap();
    });
    h.net.set_dns(&["one"; 4].join("."), &["198.51.100.80"]);
    h.net.set_dns("far.example", &["198.51.100.81"]);
    if pairs {
        h.prober.with_pairs();
    }
    h.d.start();
    let idle: Vec<&str> =
        h.d.internet
            .iter()
            .filter(|i| i.probe.is_none())
            .map(|i| i.cfg.key.as_str())
            .collect();
    assert!(idle.is_empty(), "not started: {idle:?}");
    h
}

/// [`harness_on`] [`two_networks`], watched for an hour with three passed
/// speed checks: an index, Reliability and Speed, everything answering.
fn watched_for_an_hour_on(cfg: &ProbeConfig) -> Harness {
    watched_for_an_hour_paired_on(cfg, false, replies)
}

fn watched_for_an_hour_paired_on(
    cfg: &ProbeConfig,
    pairs: bool,
    feed: impl Fn(&str) -> Option<f64> + Copy,
) -> Harness {
    let mut h = harness_paired_on(cfg, pairs);
    h.run_calm_for(3700.0, 2.0, feed);
    let net = h.d.network().unwrap().fingerprint;
    for i in 0..3 {
        h.d.store
            .put_test(&recorded_check(
                h.now() as i64 - 3000 + i * 900,
                &net,
                240.0,
                60.0,
            ))
            .unwrap();
    }
    h.run_for(5.0, feed);
    let snap = h.shared.snapshot();
    assert!(snap.index.is_some(), "measuring: an index");
    assert_eq!(
        verdict::case_of(&snap),
        Case::Healthy,
        "a healthy line first"
    );
    h
}

fn watched_for_an_hour() -> Harness {
    watched_for_an_hour_on(&two_networks())
}

/// Every destination answers but those in `silent`.
fn all_but(silent: &'static [&'static str]) -> impl Fn(&str) -> Option<f64> {
    move |key| (!silent.contains(&key)).then_some(8.0)
}

fn part_events(h: &Harness) -> Vec<hopsense_core::store::Event> {
    h.events().into_iter().filter(|e| e.kind == KIND).collect()
}

/// Whether the tray names a hop for the slowdown.
fn blames_a_hop(case: Case) -> bool {
    matches!(case, Case::Local | Case::Isp | Case::Beyond)
}

/// Cloudflare's network gone while Google's answers: the seated pair is
/// Cloudflare's, so the merged loss and the index fall, and the tray named
/// the leg past the router for it. The state is said instead, and no hop.
#[test]
fn one_network_silent_while_the_other_answers_is_said_and_no_hop_is_blamed() {
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&CLOUDFLARE));
    let rows = part_events(&h);
    assert_eq!(rows.len(), 1, "{:?}", h.events());
    assert_eq!(rows[0].ended_ts, None, "still open");
    assert_eq!(rows[0].leg, "", "on no leg");
    let snap = h.shared.snapshot();
    assert_eq!(snap.state, "ok", "no outage: Google answers");
    let case = verdict::case_of(&snap);
    assert!(!blames_a_hop(case), "blamed {case:?}");
    assert_ne!(case, Case::Healthy);
    assert_eq!(
        verdict::verdict_short(&snap),
        verdict::spec().sentences_short.part_unreachable
    );
}

/// Google's network gone while the seated pair, Cloudflare's, answers: the
/// index never moves and every surface said "fine".
#[test]
fn a_network_outside_the_seats_gone_is_not_fine() {
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&GOOGLE));
    assert_eq!(part_events(&h).len(), 1, "{:?}", h.events());
    let snap = h.shared.snapshot();
    assert_ne!(verdict::case_of(&snap), Case::Healthy, "said fine");
}

/// Google's network for both seats' standbys: once the bench has seated
/// around a dead Cloudflare the index is back to good and the merged loss
/// to nothing, and the tray said "fine" with that network as unreachable
/// as before. The state holds through the reseat.
#[test]
fn the_bench_seating_around_the_dead_network_does_not_make_it_fine() {
    let mut cfg = two_networks();
    cfg.internet.insert(
        4,
        InstrumentCfg {
            key: "icmp-google".into(),
            kind: Kind::Icmp,
            target: "8.8.8.8".into(),
            port: None,
            sni: None,
            path: None,
            observed: false,
        },
    );
    let mut h = watched_for_an_hour_on(&cfg);
    h.run_for(600.0, all_but(&CLOUDFLARE));
    let seated = h.d.seated_keys();
    assert!(
        seated.iter().all(|k| k.ends_with("google")),
        "the bench seated around it: {seated:?}"
    );
    let snap = h.shared.snapshot();
    assert_eq!(snap.state, "ok");
    let rows = part_events(&h);
    assert_eq!(rows.len(), 1, "{:?}", h.events());
    assert_eq!(rows[0].ended_ts, None, "held through the reseat");
    let case = verdict::case_of(&snap);
    assert_ne!(case, Case::Healthy, "said fine after the reseat");
    assert!(!blames_a_hop(case), "blamed {case:?}");
}

/// Uploads that cannot reach the service while the far target's connection
/// fails too, with both scored networks answering: a part of the internet
/// past the large content networks is gone.
#[test]
fn the_upload_and_the_far_connection_failing_together_is_said() {
    let mut h = watched_for_an_hour();
    for _ in 0..20 {
        h.sink.push(Err(WireError::Network(
            "io: Connection timed out (os error 110)".into(),
        )));
    }
    h.run_for(300.0, all_but(&[FAR]));
    assert!(h.d.upload_failures >= 2, "{}", h.d.upload_failures);
    assert_eq!(part_events(&h).len(), 1, "{:?}", h.events());
    let snap = h.shared.snapshot();
    assert_eq!(
        verdict::verdict_short(&snap),
        verdict::spec().sentences_short.part_unreachable
    );
}

/// The router 3 ms away, each pair's far leg 10 ms, the internet 13 ms.
fn split(key: &str) -> Option<f64> {
    Some(match key {
        "local" => 3.0,
        "pair" => 10.0,
        _ => 13.0,
    })
}

/// [`split`], with every destination in `silent` gone.
fn split_but(silent: &'static [&'static str]) -> impl Fn(&str) -> Option<f64> + Copy {
    move |key| {
        if silent.contains(&key) {
            None
        } else {
            split(key)
        }
    }
}

/// The pool seated across both networks, as the bench leaves it after it
/// has once moved a seat: one Cloudflare seat, one Google seat, and the
/// paired probe on Cloudflare's anchor. Google's network gone takes half
/// the merged loss with it, and the far leg the pairs measure is fine, so
/// the tray named "Everything past your router" for a network it could
/// not reach.
#[test]
fn a_seat_on_the_silent_network_is_not_blamed_on_the_leg_past_the_router() {
    let mut cfg = two_networks();
    let google = cfg.internet.remove(3);
    cfg.internet.insert(1, google);
    let mut h = watched_for_an_hour_paired_on(&cfg, true, split);
    assert_eq!(h.d.seated_keys(), ["icmp-anchor", "tcp-google"]);
    h.run_for(150.0, split_but(&GOOGLE));
    let snap = h.shared.snapshot();
    assert_eq!(part_events(&h).len(), 1, "{:?}", h.events());
    let case = verdict::case_of(&snap);
    assert!(!blames_a_hop(case), "blamed {case:?}");
}

/// The interval is dated from the minute that made it a failure, so it
/// begins about where the network went silent, never before.
#[test]
fn it_is_dated_where_the_network_went_silent() {
    let mut h = watched_for_an_hour();
    let gone = h.now();
    h.run_for(90.0, all_but(&CLOUDFLARE));
    let rows = part_events(&h);
    assert_eq!(rows.len(), 1, "{:?}", h.events());
    assert!(
        (gone as i64..=gone as i64 + 2).contains(&rows[0].ts),
        "{} vs {gone}",
        rows[0].ts
    );
    let since = h.shared.snapshot().part_unreachable_since;
    assert_eq!(since.map(|t| t as i64), Some(rows[0].ts), "the snapshot's");
}

/// The network answers again: the row closes there, its end seen, and the
/// tray says what it said before.
#[test]
fn the_network_answering_again_ends_it_where_it_answered() {
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&CLOUDFLARE));
    let back = h.now();
    h.run_for(30.0, replies);
    let rows = part_events(&h);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let ended = rows[0].ended_ts.expect("closed when Cloudflare answered");
    assert!(
        (back as i64..=back as i64 + 2).contains(&ended),
        "{ended} vs {back}"
    );
    assert!(!hopsense_core::leg::end_unseen(&rows[0].detail));
    let snap = h.shared.snapshot();
    assert_eq!(snap.part_unreachable_since, None);
    assert_ne!(verdict::case_of(&snap), Case::PartUnreachable);
}

/// Every network silent is the internet's outage, which keeps its words; a
/// row already open closes when it is confirmed.
#[test]
fn a_real_internet_outage_is_the_outage_not_a_part() {
    let silent: &[&str] = &[
        "icmp-anchor",
        "tcp-anchor",
        "tcp-cf",
        "tcp-google",
        "quic-google",
        "quic-anchor",
        "http-trace",
        FAR,
        "dns-resolver",
    ];
    let silent: &'static [&'static str] = Box::leak(silent.to_vec().into_boxed_slice());
    let mut h = watched_for_an_hour();
    h.run_for(300.0, all_but(silent));
    assert_eq!(h.d.state(), "wan-down");
    assert!(part_events(&h).is_empty(), "{:?}", h.events());

    // Open first, then the rest of the internet goes too.
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&CLOUDFLARE));
    assert_eq!(part_events(&h).len(), 1);
    h.run_for(60.0, all_but(silent));
    assert_eq!(h.d.state(), "wan-down");
    let rows = part_events(&h);
    let ended = rows[0].ended_ts.expect("closed by the outage");
    let outage = h
        .events()
        .into_iter()
        .find(|e| e.kind == "outage")
        .expect("the outage's own row");
    // Closed when the outage was confirmed, a few seconds into it.
    assert!(
        (outage.ts..=outage.ts + 10).contains(&ended),
        "{ended} vs {}",
        outage.ts
    );
    assert_eq!(
        verdict::case_of(&h.shared.snapshot()),
        Case::WanOutage,
        "the outage's words"
    );
}

/// The router down is the router's outage, and a router that only stops
/// answering pings is no part of the internet either.
#[test]
fn the_router_down_is_the_routers_outage_not_a_part() {
    let mut h = watched_for_an_hour();
    h.run_for(300.0, |_| None);
    assert_eq!(h.d.state(), "local-down");
    assert!(part_events(&h).is_empty(), "{:?}", h.events());

    let mut h = watched_for_an_hour();
    h.run_for(300.0, all_but(&["local"]));
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
}

/// No network at all keeps its words.
#[test]
fn no_network_is_no_network_not_a_part() {
    let mut h = watched_for_an_hour();
    h.net.drop_route();
    h.run_refusing(300.0, "Network is unreachable (os error 101)");
    assert_eq!(h.d.state(), "no-route");
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
}

/// Names failing while every network answers is `dns-failing`'s alone.
#[test]
fn failing_lookups_with_every_network_answering_say_only_that() {
    let mut h = watched_for_an_hour();
    h.run_for(300.0, all_but(&["dns-resolver"]));
    assert!(
        h.events().iter().any(|e| e.kind == LOOKUPS_KIND),
        "{:?}",
        h.events()
    );
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
}

/// The resolver down, Cloudflare answering by address and Google, asked by
/// name, silent with it: two machines read exactly so for up to six
/// hours. It is the resolver,
/// and nothing is said but failing lookups.
#[test]
fn a_resolver_down_with_google_silent_says_only_failing_lookups() {
    const NAMES: [&str; 3] = ["dns-resolver", "tcp-google", "quic-google"];
    let mut h = watched_for_an_hour();
    h.run_for(600.0, all_but(&NAMES));
    let snap = h.shared.snapshot();
    assert!(snap.lookups_failing_since.is_some(), "{:?}", h.events());
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
    assert_eq!(verdict::case_of(&snap), Case::LookupsFailing);
}

/// A name that did not resolve at a rebuild leaves its instrument
/// unstarted: it was not asked, and its silence is no network's, even with
/// the lookup instrument answering.
#[test]
fn a_name_that_did_not_resolve_at_a_rebuild_was_not_asked() {
    let mut h = watched_for_an_hour();
    h.net.set_dns(&["dns", "google"].join("."), &[]);
    h.d.rebuild_probes();
    let google: Vec<bool> =
        h.d.internet
            .iter()
            .filter(|i| GOOGLE.contains(&i.cfg.key.as_str()))
            .map(|i| i.probe.is_some())
            .collect();
    assert_eq!(google, [false, false], "not started without an address");
    h.run_for(600.0, replies);
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
}

/// While names fail an open row closes: that state says it better.
#[test]
fn names_starting_to_fail_close_an_open_row() {
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&CLOUDFLARE));
    assert_eq!(part_events(&h).len(), 1);
    const BOTH: [&str; 6] = [
        "icmp-anchor",
        "tcp-anchor",
        "tcp-cf",
        "quic-anchor",
        "http-trace",
        "dns-resolver",
    ];
    h.run_for(60.0, all_but(&BOTH));
    let rows = part_events(&h);
    assert!(rows[0].ended_ts.is_some(), "{rows:?}");
    assert_eq!(rows.len(), 1, "not opened again while names fail");
}

/// The far target alone failing is the far target's, a host of ours.
#[test]
fn the_far_target_failing_alone_says_nothing() {
    let mut h = watched_for_an_hour();
    h.run_for(900.0, all_but(&[FAR]));
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
    assert_eq!(verdict::case_of(&h.shared.snapshot()), Case::Healthy);
}

/// The upload alone failing is the service's: the uploads are late on
/// most machines now and then with everything else answering.
#[test]
fn the_upload_failing_alone_says_nothing() {
    let mut h = watched_for_an_hour();
    for _ in 0..40 {
        h.sink.push(Err(WireError::Network(
            "io: Connection refused (os error 111)".into(),
        )));
    }
    h.run_for(900.0, replies);
    assert!(h.d.upload_failures >= 2);
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
    assert_eq!(verdict::case_of(&h.shared.snapshot()), Case::Healthy);
}

/// An upload whose name did not resolve asked nothing, so the far target
/// failing beside it is the far target alone.
#[test]
fn an_upload_whose_name_did_not_resolve_is_no_failure_of_the_service() {
    let mut h = watched_for_an_hour();
    for _ in 0..40 {
        h.sink.push(Err(WireError::Network(
            "io: failed to lookup address information: Temporary failure in name resolution".into(),
        )));
    }
    h.run_for(600.0, all_but(&[FAR]));
    assert!(h.d.upload_failures >= 2);
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
}

/// A network that has not answered since the agent joined this one is no
/// part that went silent: an office firewall, a country.
#[test]
fn a_network_that_never_answered_here_says_nothing() {
    let mut h = harness_on(&two_networks());
    h.run_calm_for(1800.0, 2.0, all_but(&GOOGLE));
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
    assert_ne!(
        verdict::case_of(&h.shared.snapshot()),
        Case::PartUnreachable
    );
}

/// One destination of a network failing while its siblings answer is that
/// destination's: four Indian machines had QUIC to Cloudflare silent while
/// every other request to it answered.
#[test]
fn one_destination_failing_while_its_siblings_answer_says_nothing() {
    let mut h = watched_for_an_hour();
    h.run_for(900.0, all_but(&["quic-anchor"]));
    h.run_for(900.0, all_but(&["tcp-cf"]));
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
}

/// A healthy line says nothing.
#[test]
fn a_healthy_line_says_nothing() {
    let mut h = watched_for_an_hour();
    h.run_for(900.0, replies);
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
    let snap = h.shared.snapshot();
    assert_eq!(snap.part_unreachable_since, None);
    assert_eq!(verdict::case_of(&snap), Case::Healthy);
}

/// A configuration with one network the table knows has nothing to compare
/// it with: an ISP's own addresses beside Cloudflare's are groups of their
/// own, never one of the two compared.
#[test]
fn a_configuration_with_one_known_network_never_says_it() {
    let isp = |key: &str, target: &str| InstrumentCfg {
        key: key.into(),
        kind: Kind::Icmp,
        target: target.into(),
        port: None,
        sni: None,
        path: None,
        observed: false,
    };
    let cfg = ProbeConfig {
        version: 9,
        internet: vec![
            isp("icmp-anchor", "1.1.1.1"),
            isp("icmp-isp-a", "203.0.113.40"),
            isp("icmp-isp-b", "203.0.113.41"),
        ],
        ..ProbeConfig::default()
    };
    let mut h = harness_on(&cfg);
    h.run_calm_for(600.0, 2.0, replies);
    h.run_for(600.0, all_but(&["icmp-anchor"]));
    assert!(part_events(&h).is_empty(), "{:?}", h.events());
}

/// A sleep with the row open ends it where watching stopped, in the words
/// every unseen end carries, and what answered before is not carried
/// across: a network silent since the wake has not answered here since.
#[test]
fn a_sleep_ends_the_row_unseen_and_starts_again() {
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&CLOUDFLARE));
    let slept = h.now();
    h.away_for(away::AWAY_AFTER_S + 600.0);
    h.run_for(away::WAKE_SUPPRESS_S + 120.0, all_but(&CLOUDFLARE));
    let rows = part_events(&h);
    // Newest first.
    let before = rows.last().unwrap();
    let ended = before.ended_ts.expect("closed at the seam");
    assert!(ended <= slept as i64, "{ended} after {slept}");
    assert_eq!(
        before.detail,
        format!(
            "{}{}",
            verdict::spec().part.event,
            hopsense_core::leg::ENDED_UNKNOWN
        )
    );
    // Cloudflare has not answered since the wake: nothing new opens.
    assert_eq!(rows.len(), 1, "{rows:?}");
}

/// A pause stops the watching: the row ends where the pause began, unseen.
#[test]
fn a_pause_ends_the_row_unseen() {
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&CLOUDFLARE));
    let paused = h.now();
    h.shared.pause_for(paused, 600.0);
    h.run_blank(30.0);
    let rows = part_events(&h);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let ended = rows[0].ended_ts.expect("closed at the pause");
    assert!(
        (paused as i64..=paused as i64 + 1).contains(&ended),
        "{ended} vs {paused}"
    );
    assert!(hopsense_core::leg::end_unseen(&rows[0].detail));
    assert_eq!(h.shared.snapshot().part_unreachable_since, None);
}

/// A move to another network starts again: the row closes, and nothing
/// that answered on the last network counts on this one.
#[test]
fn a_move_closes_the_row_and_starts_again() {
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&CLOUDFLARE));
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_for(900.0, all_but(&CLOUDFLARE));
    let rows = part_events(&h);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].ended_ts.is_some());
}

/// It charges nothing: no outage, nothing in Reliability, and the index is
/// whatever was measured.
#[test]
fn it_charges_no_outage_and_leaves_the_index_alone() {
    let mut h = watched_for_an_hour();
    let before = h.shared.snapshot().index;
    h.run_for(600.0, all_but(&GOOGLE));
    assert_eq!(part_events(&h).len(), 1);
    assert!(
        h.connection_events().is_empty(),
        "{:?}",
        h.connection_events()
    );
    let rel = h.d.store.reliability(h.now()).unwrap();
    assert_eq!(rel.stats.outages, 0, "{:?}", rel.stats);
    assert_eq!(
        h.shared.snapshot().index,
        before,
        "Google outside the seats: the index never moved"
    );
}

/// The row reaches the sink once it has closed, on no leg, with the
/// spec's detail, which names no host, address or company.
#[test]
fn the_row_reaches_the_sink_as_one_record_on_no_leg() {
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&CLOUDFLARE));
    h.run_for(90.0, replies);
    let lines: Vec<String> = h
        .uploaded_lines()
        .into_iter()
        .filter(|l| l.contains(r#""kind":"part-unreachable""#))
        .collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let rec: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(rec["type"], "event");
    assert!(rec.get("leg").is_none(), "{}", lines[0]);
    assert_eq!(rec["severity"], "warn");
    let detail = rec["detail"].as_str().unwrap();
    assert_eq!(detail, verdict::spec().part.event);
    for word in ["Cloudflare", "Google", "1.1.1.1", "dns", "far"] {
        assert!(!detail.contains(word), "{detail}");
    }
}

/// A sink that does not know the kind rejects that one record with reason
/// `kind`; the agent drops it and goes on, never retrying it or holding the
/// lines behind it.
#[test]
fn a_record_an_older_sink_rejects_is_dropped_and_the_rest_go() {
    let line = serde_json::to_string(&hopsense_core::wire::EventRecord::new(
        PART_KIND,
        "",
        TS - 600,
        Some(TS - 10),
        "warn",
        &verdict::spec().part.event,
    ))
    .unwrap();
    let mut h = harness_with(true, T0, |s| {
        s.queue_push(TS - 600, &line).unwrap();
        s.queue_push(TS, "after").unwrap();
    });
    let mut resp = FakeSink::accepted(1);
    resp.rejected = vec![hopsense_core::wire::RejectedLine {
        line: 1,
        error: "kind".into(),
    }];
    h.sink.push(Ok(resp));
    h.d.start();
    h.run_for(0.5, replies);
    let first = h.sink.requests()[0].lines.clone();
    assert!(first.contains(&line), "{first:?}");
    assert!(first.iter().any(|l| l == "after"), "held back: {first:?}");
    h.run_for(180.0, replies);
    let resent: Vec<String> = h
        .sink
        .requests()
        .iter()
        .skip(1)
        .flat_map(|r| r.lines.clone())
        .collect();
    assert!(!resent.contains(&line), "retried: {resent:?}");
}

/// A row a previous run left open ends where that run was last alive, as
/// the other intervals do, and says its end was not seen.
#[test]
fn a_row_a_previous_run_left_open_ends_where_it_was_last_alive() {
    let detail = verdict::spec().part.event.clone();
    let h = harness_with(false, T0, |s| {
        s.open_event(TS - 600, PART_KIND, "warn", "", &detail)
            .unwrap();
        s.meta_set(META_LAST_ALIVE, &(TS - 100).to_string())
            .unwrap();
    });
    let rows = part_events(&h);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].ended_ts, Some(TS - 100));
    assert!(hopsense_core::leg::end_unseen(&rows[0].detail));
}

/// The wire's conformance fixture carries the agent's own detail, so the
/// sink is checked against the words the agent sends.
#[test]
fn the_conformance_fixture_carries_the_agents_detail() {
    let fixture = include_str!("../../../../spec/conformance/records.ndjson");
    let details: Vec<String> = fixture
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|r| r["kind"] == PART_KIND)
        .filter_map(|r| r["detail"].as_str().map(str::to_string))
        .collect();
    let event = &verdict::spec().part.event;
    assert_eq!(
        details,
        [
            event.clone(),
            format!("{event}{}", hopsense_core::leg::ENDED_UNKNOWN)
        ]
    );
}

/// Five minutes of it raise one alert, with the websites alert's timing
/// and switch, in the form for the link: Wi-Fi here.
#[test]
fn five_minutes_of_it_raise_the_alert_in_the_links_words() {
    let mut h = harness_on(&two_networks());
    h.net.set_route("wlan0", "10.0.0.1", "aa:bb:cc:dd:ee:02");
    h.net.set_link(Some(wifi_link("02:00:00:00:00:01", 400.0)));
    h.run_calm_for(3700.0, 2.0, replies);
    let words = &verdict::spec().notices;
    h.run_for(
        60.0 + crate::notices::WEBSITES_AFTER_S - 30.0,
        all_but(&GOOGLE),
    );
    assert!(
        !h.notifier.titles().contains(&words.part.alert.0),
        "too soon: {:?}",
        h.notifier.titles()
    );
    h.run_for(60.0, all_but(&GOOGLE));
    let shown = h.notifier.shown.borrow().clone();
    assert!(shown.contains(&words.part.alert.clone()), "{shown:?}");
    // Once, however long it lasts.
    h.run_for(600.0, all_but(&GOOGLE));
    let alerts = h
        .notifier
        .titles()
        .iter()
        .filter(|t| **t == words.part.alert.0)
        .count();
    assert_eq!(alerts, 1);
    // And its end once it has been over two minutes.
    h.run_for(crate::notices::RECOVERED_AFTER_S + 10.0, replies);
    assert!(
        h.notifier.titles().contains(&words.part.recovered.0),
        "{:?}",
        h.notifier.titles()
    );
}

/// The quality switch turned off holds it, as it holds the websites alert.
#[test]
fn the_quality_switch_holds_the_alert() {
    let mut h = watched_for_an_hour();
    h.d.notice_settings.quality = false;
    h.run_for(900.0, all_but(&GOOGLE));
    assert!(part_events(&h).len() == 1);
    let words = &verdict::spec().notices;
    assert!(
        !h.notifier.titles().contains(&words.part.alert.0),
        "{:?}",
        h.notifier.titles()
    );
}

/// What the tray draws while it holds: the short line in the menu and the
/// state, the long one in the tooltip and the panel's headline, amber.
#[test]
fn the_tray_says_it_in_amber() {
    let mut h = watched_for_an_hour();
    h.run_for(150.0, all_but(&GOOGLE));
    let snap = h.shared.snapshot();
    let sp = verdict::spec();
    assert_eq!(
        verdict::verdict_short(&snap),
        sp.sentences_short.part_unreachable
    );
    assert_eq!(verdict::verdict_line(&snap), sp.sentences.part_unreachable);
    assert_eq!(
        crate::tray::state_text(&snap),
        sp.sentences_short.part_unreachable
    );
    assert_eq!(crate::tray::colour_of(&snap), crate::tray::Colour::Degraded);
    let file: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(h.d.state_dir.join("live.json")).unwrap())
            .unwrap();
    assert!(
        file["tray"]["part_unreachable_since"].as_f64().is_some(),
        "{}",
        file["tray"]
    );
}
