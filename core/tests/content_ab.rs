//! Development-only A/B: the agent's content check against the reference
//! implementation's `nexthopd.speedtest.content_test()`, run alternately,
//! back to back, on the same line. Ignored by default (it moves ~32 MB per
//! run and needs the reference checkout); run with
//!
//!     HOPSENSE_REFERENCE=../../reference/nexthop \
//!       cargo test --release -p hopsense-core --test content_ab -- --ignored --nocapture
//!
//! Nothing here is part of the product; it names only the public reference
//! implementation.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use hopsense_core::content::{HttpTransfer, Sizes, Transfer, content_test};
use hopsense_core::probe::wall_now;

fn reference_dir() -> PathBuf {
    std::env::var("HOPSENSE_REFERENCE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../reference/nexthop")
        })
}

/// The reference's check, as a subprocess: `(down_mbps, up_mbps, bytes, seconds)`.
fn reference_check(dir: &PathBuf) -> (Option<f64>, Option<f64>, u64, f64) {
    let started = std::time::Instant::now();
    let out = Command::new("python3")
        .current_dir(dir)
        .args([
            "-c",
            "import json; from nexthopd import speedtest; r = speedtest.content_test(); print(json.dumps(r))",
        ])
        .output()
        .expect("python3 with the reference on sys.path");
    let secs = started.elapsed().as_secs_f64();
    let text = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value =
        serde_json::from_str(text.trim()).expect("the reference prints JSON");
    (
        v["down_mbps"].as_f64(),
        v["up_mbps"].as_f64(),
        v["bytes"].as_u64().unwrap_or(0),
        secs,
    )
}

#[test]
#[ignore = "moves ~84 MB over the real line; development only"]
fn alternating_against_the_reference() {
    let dir = reference_dir();
    assert!(
        dir.join("nexthopd/speedtest.py").exists(),
        "reference at {}",
        dir.display()
    );
    let transfer: Arc<dyn Transfer> = Arc::new(HttpTransfer::new("hopsense-agent/ab (dev)"));
    let mut ours = Vec::new();
    let mut theirs = Vec::new();
    for round in 1..=3 {
        let r = content_test(&transfer, Sizes::default(), &wall_now);
        eprintln!(
            "round {round} agent:     down {:?} up {:?} Mbps, {} bytes, {:.2} s",
            r.down_mbps,
            r.up_mbps,
            r.bytes,
            r.ended - r.started
        );
        ours.push((r.down_mbps, r.up_mbps));
        let (d, u, b, s) = reference_check(&dir);
        eprintln!(
            "round {round} reference: down {d:?} up {u:?} Mbps, {b} bytes, {s:.2} s (incl. python start)"
        );
        theirs.push((d, u));
    }
    eprintln!("agent:     {ours:?}");
    eprintln!("reference: {theirs:?}");
}

/// One check as a person's computer sends it, then one with a server's caps
/// sized from what the first read (2026-12-11): the server's streams
/// carried as requests of at most 8 MB on kept-alive connections. Run with
///
///     cargo test --release -p hopsense-core --test content_ab \
///       one_check_with_a_servers_caps -- --ignored --nocapture
#[test]
#[ignore = "moves up to ~1.2 GB over the real line; development only"]
fn one_check_with_a_servers_caps() {
    let transfer: Arc<dyn Transfer> = Arc::new(HttpTransfer::new("hopsense-agent/ab (dev)"));
    let person = content_test(&transfer, Sizes::default(), &wall_now);
    eprintln!(
        "person: down {:?} up {:?} Mbps, {} bytes, {:.2} s, failure {:?}",
        person.down_mbps,
        person.up_mbps,
        person.bytes,
        person.ended - person.started,
        person.failure
    );
    let sizes = Sizes {
        down_hint_mbps: person.down_mbps,
        up_hint_mbps: person.up_mbps,
        ..Sizes::server()
    };
    let server = content_test(&transfer, sizes, &wall_now);
    eprintln!(
        "server: down {:?} up {:?} Mbps, {} bytes, {:.2} s, failure {:?}",
        server.down_mbps,
        server.up_mbps,
        server.bytes,
        server.ended - server.started,
        server.failure
    );
    assert!(server.ok, "{server:?}");
}
