//! Every tuning number in the port equals the one in `spec/behavior-spec.json`.
//! The spec is generated from the reference implementation, so this is what
//! stops the three implementations drifting apart one constant at a time.

use std::path::PathBuf;

use hopsense_core::{bench, leg, load, probe, score, series};
use serde_json::{Value, json};

/// The spec, which lives in this tree beside the test: a file that is
/// missing or does not parse fails the test, it does not skip it.
fn spec() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../spec/behavior-spec.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Find a constant by name anywhere in the spec tree.
fn find<'a>(v: &'a Value, name: &str) -> Option<&'a Value> {
    match v {
        Value::Object(m) => {
            if let Some(x) = m.get(name) {
                return Some(x);
            }
            m.values().find_map(|c| find(c, name))
        }
        _ => None,
    }
}

fn close(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            (x.as_f64().unwrap() - y.as_f64().unwrap()).abs() < 1e-9
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| close(p, q))
        }
        _ => a == b,
    }
}

#[test]
fn constants_match_the_spec() {
    let spec = spec();
    assert_eq!(
        spec["spec_version"].as_str(),
        Some(hopsense_core::SPEC_VERSION)
    );
    assert_eq!(
        spec["reference"]["version"].as_str(),
        Some(hopsense_core::REFERENCE_VERSION)
    );

    let anchors =
        |a: &[(f64, f64)]| json!(a.iter().map(|(x, y)| json!([x, y])).collect::<Vec<_>>());
    let bands = json!(
        score::BANDS
            .iter()
            .map(|(f, n)| json!([f, n]))
            .collect::<Vec<_>>()
    );
    let table: Vec<(&str, Value)> = vec![
        ("LAG_ANCHORS", anchors(&score::LAG_ANCHORS)),
        ("SPEED_ANCHORS", anchors(&score::SPEED_ANCHORS)),
        ("SPEED_ABS_DOWN", anchors(&score::SPEED_ABS_DOWN)),
        ("SPEED_ABS_UP", anchors(&score::SPEED_ABS_UP)),
        ("BANDS", bands),
        ("LOSS_RTO_FLOOR_MS", json!(score::LOSS_RTO_FLOOR_MS)),
        ("LOSS_RTT_MULTIPLIER", json!(score::LOSS_RTT_MULTIPLIER)),
        ("LOSS_STALL_FACTOR", json!(score::LOSS_STALL_FACTOR)),
        ("JITTER_WEIGHT", json!(score::JITTER_WEIGHT)),
        ("ALL_LOST_LAG_MS", json!(score::ALL_LOST_LAG_MS)),
        ("RELIABILITY_WINDOW_S", json!(score::RELIABILITY_WINDOW_S)),
        (
            "RELIABILITY_MIN_WATCHED_S",
            json!(score::RELIABILITY_MIN_WATCHED_S),
        ),
        (
            "UNWATCHED_GAP_S",
            json!(hopsense_core::store::UNWATCHED_GAP_S),
        ),
        (
            "DISRUPTION_TIME_WEIGHT",
            json!(score::DISRUPTION_TIME_WEIGHT),
        ),
        ("DISRUPTION_RECOVERY_S", json!(score::DISRUPTION_RECOVERY_S)),
        (
            "DISRUPTION_MAX_PENALTY",
            json!(score::DISRUPTION_MAX_PENALTY),
        ),
        ("MIN_SPEED_SAMPLES", json!(score::MIN_SPEED_SAMPLES)),
        (
            "PEAK_CONTRADICTION_RATIO",
            json!(score::PEAK_CONTRADICTION_RATIO),
        ),
        (
            "DEGRADATION_THRESHOLD_RATIO",
            json!(score::DEGRADATION_THRESHOLD_RATIO),
        ),
        (
            "DEGRADATION_MAX_PENALTY",
            json!(score::DEGRADATION_MAX_PENALTY),
        ),
        ("SPEED_DOWN_WEIGHT", json!(score::SPEED_DOWN_WEIGHT)),
        ("SPEED_UP_WEIGHT", json!(score::SPEED_UP_WEIGHT)),
        ("INDEX_WORST_WEIGHT", json!(score::INDEX_WORST_WEIGHT)),
        ("OUTAGE_STATES", json!(score::OUTAGE_STATES)),
        (
            "WAN_INVERSION_TOLERANCE_MS",
            json!(score::WAN_INVERSION_TOLERANCE_MS),
        ),
        ("DRAIN_TOLERANCE", json!(score::DRAIN_TOLERANCE)),
        ("DRAIN_MAX_S", json!(score::DRAIN_MAX_S)),
        ("PRESSURE_BUSY_MS", json!(score::PRESSURE_BUSY_MS)),
        ("PRESSURE_CONGESTED_MS", json!(score::PRESSURE_CONGESTED_MS)),
        ("DEAD_PENALTY", json!(bench::DEAD_PENALTY)),
        ("ACTIVE_N", json!(bench::ACTIVE_N)),
        ("WINDOW_S", json!(bench::WINDOW_S)),
        ("RESELECT_EVERY_S", json!(bench::RESELECT_EVERY_S)),
        ("MIN_SAMPLES", json!(bench::MIN_SAMPLES)),
        ("MARGIN", json!(bench::MARGIN)),
        ("CONSECUTIVE_WINS", json!(bench::CONSECUTIVE_WINS)),
        ("FLAP_WINDOW_S", json!(bench::FLAP_WINDOW_S)),
        ("FLAP_LIMIT", json!(bench::FLAP_LIMIT)),
        ("QUARANTINE_S", json!(bench::QUARANTINE_S)),
        ("DEAD_AT", json!(bench::DEAD_AT)),
        ("OUTAGE_AFTER_S", json!(leg::OUTAGE_AFTER_S)),
        ("DISRUPTION_AFTER_S", json!(leg::DISRUPTION_AFTER_S)),
        ("MIN_LOST_SAMPLES", json!(leg::MIN_LOST_SAMPLES)),
        ("LEG_STALE_S", json!(leg::LEG_STALE_S)),
        ("LEG_STREAM_WINDOW_S", json!(leg::LEG_STREAM_WINDOW_S)),
        ("NOTIFY_AFTER_S", json!(leg::NOTIFY_AFTER_S)),
        (
            "MIN_LOAD_SPLIT_SAMPLES",
            json!(load::MIN_LOAD_SPLIT_SAMPLES),
        ),
        (
            "MIN_PLAUSIBLE_INFLATION",
            json!(load::MIN_PLAUSIBLE_INFLATION),
        ),
        ("TRAFFIC_FLOOR_BPS", json!(load::TRAFFIC_FLOOR_BPS)),
        ("CHECK_SETTLE_S", json!(load::CHECK_SETTLE_S)),
        ("CHECK_DEFER_MAX_S", json!(load::CHECK_DEFER_MAX_S)),
        ("PEAK_FRESH_S", json!(load::PEAK_FRESH_S)),
        ("BUFFERBLOAT_WINDOW_S", json!(load::BUFFERBLOAT_WINDOW_S)),
        ("WINDOW_S", json!(series::Series::default().window_s)),
        ("PING_INTERVAL_FLOOR_S", json!(probe::PING_INTERVAL_FLOOR_S)),
        ("TCP_INTERVAL_FLOOR_S", json!(probe::TCP_INTERVAL_FLOOR_S)),
        (
            "TCP_CONNECT_TIMEOUT_S",
            json!(probe::tcp::CONNECT_TIMEOUT_S),
        ),
    ];
    let mut wrong = Vec::new();
    for (name, ours) in &table {
        // `WINDOW_S` exists in two sections with two meanings; look in the
        // section that owns each.
        let theirs = match *name {
            "WINDOW_S" if ours == &json!(bench::WINDOW_S) => spec["bench"].get("WINDOW_S"),
            "WINDOW_S" => spec["series"].get("WINDOW_S"),
            _ => find(&spec, name),
        };
        match theirs {
            None => wrong.push(format!("{name}: not in the spec")),
            Some(t) if !close(t, ours) => wrong.push(format!("{name}: spec {t}, port {ours}")),
            _ => {}
        }
    }
    // Wording, too: the arbiters' strings are part of the contract.
    for (leg_name, w) in [("wan", leg::WAN), ("local", leg::LOCAL)] {
        let l = &spec["leg"];
        if l["QUIET_KIND"][leg_name] != json!(w.quiet_kind)
            || l["QUIET_DETAIL"][leg_name] != json!(w.quiet_detail)
            || l["OUTAGE_DETAIL"][leg_name] != json!(w.outage_detail)
            || l["ALARM"][leg_name] != json!([w.alarm.0, w.alarm.1])
            || l["RECOVERED"][leg_name] != json!([w.recovered.0, w.recovered.1])
        {
            wrong.push(format!(
                "arbiter wording for {leg_name} differs from the spec"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "constants drifted from the spec:\n{}",
        wrong.join("\n")
    );
}
