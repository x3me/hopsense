//! Golden vectors for the near leg's loss (`score::local_loss`,
//! `design/wifi-loss.md`), written by this test and read by both
//! runtimes: the agent's tray and panel say it from these minutes, and the
//! sink's device page colours the LOCAL segment from the same minutes, so
//! the two must not disagree about whether this Wi-Fi is losing packets.
//!
//! Regenerate with `tools/gen-local-loss-vectors.sh` and commit the result
//! with the change that needed it.

use std::path::PathBuf;

use hopsense_core::score::{self, LossMinute};
use serde_json::{Value, json};

fn vectors_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/local-loss-vectors.json")
}

/// Minute-aligned, far from zero.
const NOW: f64 = 8_640_000.0;
const HOME: &str = "fp-home";

/// `n` minutes back from the newest closed one, each with 120 pairs of
/// which `router_lost` lost the router's echo and `anchor_lost` the anchor's.
fn minutes(n: usize, router_lost: usize, anchor_lost: usize) -> Vec<LossMinute> {
    (1..=n)
        .map(|k| minute(k, router_lost, Some(anchor_lost)))
        .collect()
}

fn minute(back: usize, router_lost: usize, anchor_lost: Option<usize>) -> LossMinute {
    LossMinute {
        ts: NOW as i64 - 60 * back as i64,
        network: Some(HOME.into()),
        pairs: anchor_lost.map(|al| (120, router_lost, al)),
    }
}

type Case = (&'static str, Vec<LossMinute>, Option<&'static str>);

fn cases() -> Vec<Case> {
    let mut out: Vec<Case> = vec![
        ("nothing measured yet", vec![], Some(HOME)),
        (
            "seven minutes say nothing, however lossy",
            minutes(7, 10, 10),
            Some(HOME),
        ),
        ("eight minutes are enough", minutes(8, 0, 0), Some(HOME)),
        ("a clean link", minutes(10, 0, 0), Some(HOME)),
        // A MacBook Air on the night of 2026-10-13: about 4 % to the router
        // and a little more past it.
        ("a lossy Wi-Fi is red", minutes(10, 5, 6), Some(HOME)),
        (
            "one lost echo a minute is amber",
            minutes(10, 1, 1),
            Some(HOME),
        ),
        (
            "a router dropping only its own echoes is not a lossy link",
            minutes(10, 4, 0),
            Some(HOME),
        ),
        (
            "loss past the router alone is not the link's",
            minutes(10, 0, 6),
            Some(HOME),
        ),
    ];
    // Thresholds, on the value as computed: 6 of 1,200 is exactly 0.5 %
    // and amber; 5 of 1,200 is under it. 36 of 1,200 is exactly 3 %.
    let spread = |lost: usize| -> Vec<LossMinute> {
        (1..=10)
            .map(|k| {
                let l = lost / 10 + usize::from(k <= lost % 10);
                minute(k, l, Some(l))
            })
            .collect()
    };
    out.push(("exactly half a percent is amber", spread(6), Some(HOME)));
    out.push(("just under half a percent is fine", spread(5), Some(HOME)));
    out.push(("exactly three percent is red", spread(36), Some(HOME)));
    out.push(("just under three percent is amber", spread(35), Some(HOME)));
    out.push((
        "the figure is rounded to four places",
        spread(1),
        Some(HOME),
    ));
    // A router that answered nothing in a minute has no reading there.
    let mut silent = minutes(10, 1, 1);
    for m in silent.iter_mut().take(2) {
        m.pairs = Some((120, 120, 3));
    }
    out.push((
        "a silent router's minutes are no reading",
        silent,
        Some(HOME),
    ));
    let mut no_echoes = minutes(10, 3, 3);
    for m in no_echoes.iter_mut().take(2) {
        m.pairs = None;
    }
    out.push((
        "a minute the paired probe did not run is no reading",
        no_echoes,
        Some(HOME),
    ));
    // An older agent sends no pair counts: its minutes say nothing.
    out.push((
        "an agent without pair counts says nothing",
        (1..=10).map(|k| minute(k, 5, None)).collect(),
        Some(HOME),
    ));
    // Another network's minutes are not this one's (2026-09-24).
    let mut moved = minutes(10, 5, 5);
    for m in moved.iter_mut().skip(4) {
        m.network = Some("fp-cafe".into());
    }
    out.push((
        "another network's minutes are not this one's",
        moved,
        Some(HOME),
    ));
    let mut mixed = minutes(10, 0, 0);
    for m in mixed.iter_mut().take(2) {
        m.network = Some("fp-cafe".into());
        m.pairs = Some((120, 60, 60));
    }
    out.push(("only this network's minutes are summed", mixed, Some(HOME)));
    // The window: the minute that closed ten minutes ago is the oldest in it.
    let mut old = minutes(11, 0, 0);
    if let Some(m) = old.last_mut() {
        m.pairs = Some((120, 60, 60));
    }
    out.push((
        "the eleventh minute back is outside the window",
        old,
        Some(HOME),
    ));
    // A minute with no gateway has no network, and is not this network's.
    let mut gatewayless = minutes(10, 2, 2);
    for m in gatewayless.iter_mut().take(2) {
        m.network = None;
    }
    out.push((
        "a minute with no network is not this network's",
        gatewayless,
        Some(HOME),
    ));
    out
}

fn encode(l: &Option<score::LocalLoss>) -> Value {
    match l {
        None => Value::Null,
        Some(l) => json!({
            "loss": l.loss,
            "band": l.band,
            "minutes": l.minutes,
            "router": l.router,
            "anchor": l.anchor,
        }),
    }
}

fn built() -> Value {
    let cases: Vec<Value> = cases()
        .into_iter()
        .map(|(name, minutes, here)| {
            let got = score::local_loss(&minutes, here, NOW);
            json!({
                "name": name,
                "now": NOW,
                "here": here,
                "minutes": minutes,
                "expect": encode(&got),
            })
        })
        .collect();
    json!({
        "note": "The near leg's loss over the last ten minutes on this network \
                 (design/wifi-loss.md). Written by \
                 probe/core/tests/local_loss_vectors.rs; verified by the Go sink. \
                 Regenerate with tools/gen-local-loss-vectors.sh.",
        "window_s": score::LOCAL_LOSS_WINDOW_S,
        "min_minutes": score::LOCAL_LOSS_MIN_MINUTES,
        "warn": score::LOCAL_LOSS_WARN,
        "bad": score::LOCAL_LOSS_BAD,
        "cases": cases,
    })
}

#[test]
fn local_loss_vectors_match() {
    let built = built();
    let path = vectors_path();
    if std::env::var("HOPSENSE_WRITE_LOCAL_LOSS_VECTORS").is_ok() {
        let mut out = serde_json::to_string_pretty(&built).unwrap();
        out.push('\n');
        std::fs::write(&path, out).unwrap();
        return;
    }
    let on_disk: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("local-loss-vectors.json"))
            .unwrap();
    assert_eq!(
        on_disk, built,
        "the vectors and this implementation disagree; \
         regenerate with tools/gen-local-loss-vectors.sh and say why a figure moved"
    );
}

/// Each case's expectation, said in words, so a regenerated file that
/// moved a verdict is caught here too and not only by a diff nobody reads.
#[test]
fn local_loss_cases_say_what_their_names_say() {
    let band = |name: &str| -> Option<String> {
        let (_, m, here) = cases().into_iter().find(|c| c.0 == name).unwrap();
        score::local_loss(&m, here, NOW).map(|l| l.band)
    };
    assert_eq!(band("nothing measured yet"), None);
    assert_eq!(band("seven minutes say nothing, however lossy"), None);
    assert_eq!(band("eight minutes are enough").as_deref(), Some("ok"));
    assert_eq!(band("a lossy Wi-Fi is red").as_deref(), Some("bad"));
    assert_eq!(
        band("one lost echo a minute is amber").as_deref(),
        Some("warn")
    );
    assert_eq!(
        band("a router dropping only its own echoes is not a lossy link").as_deref(),
        Some("ok")
    );
    assert_eq!(
        band("loss past the router alone is not the link's").as_deref(),
        Some("ok")
    );
    assert_eq!(
        band("exactly half a percent is amber").as_deref(),
        Some("warn")
    );
    assert_eq!(
        band("just under half a percent is fine").as_deref(),
        Some("ok")
    );
    assert_eq!(band("exactly three percent is red").as_deref(), Some("bad"));
    assert_eq!(
        band("just under three percent is amber").as_deref(),
        Some("warn")
    );
    assert_eq!(band("an agent without pair counts says nothing"), None);
    assert_eq!(band("another network's minutes are not this one's"), None);
    assert_eq!(
        band("only this network's minutes are summed"),
        Some("ok".into())
    );
    assert_eq!(
        band("the eleventh minute back is outside the window").as_deref(),
        Some("ok")
    );
}
