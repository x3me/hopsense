//! `hopsense-agent doctor`: what this machine can and cannot measure, as
//! JSON, the first thing to ask someone for when something is off.
//! Reads local state only (creates nothing on disk); on the network it sends
//! a short ICMP probe burst to the default gateway and `GET /healthz` on the
//! enrolled sink without following redirects.

use std::net::IpAddr;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hopsense_core::identity::Identity;
use hopsense_core::platform;
use hopsense_core::probe::{self, SharedSeries};
use hopsense_core::series::Series;
use hopsense_core::store::Store;

use crate::autostart;
use crate::config::brand;
use crate::daemon::{AGENT_VERSION, META_DASHBOARD_URL, META_LAST_UPLOAD, META_TENANT};
use crate::version::UpdateNotice;

/// How long `doctor` actually probes the gateway for. Long enough for
/// several probes at the floor cadence, short enough not to stall the
/// command.
const ICMP_TRY_MS: u64 = 1_500;

/// Can this machine measure with ICMP, and — the question that matters —
/// does anything come back?
///
/// A socket that opens proves nothing. On a Mac where Local Network privacy
/// denies the app, this socket opens, `sendto` to the gateway is refused
/// with EHOSTUNREACH, and `/sbin/ping` on the same machine reaches the same
/// router with zero loss. Reporting `available: true` there sends a support
/// desk looking at the subscriber's router. So the check sends: it reports
/// what was transmitted, what came back, and whose fault the silence is.
fn icmp_path(gateway: Option<IpAddr>) -> serde_json::Value {
    let mut out = serde_json::Map::new();
    #[cfg(windows)]
    {
        out.insert("mechanism".into(), "IcmpSendEcho2".into());
        out.insert("socket".into(), true.into());
    }
    #[cfg(unix)]
    {
        use socket2::{Domain, Protocol, Socket, Type};
        match Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4)) {
            Ok(_) => {
                out.insert("mechanism".into(), "icmp datagram socket".into());
                out.insert("socket".into(), true.into());
            }
            Err(e) => {
                let mech = if cfg!(target_os = "linux") {
                    "ping(8) fallback"
                } else {
                    "none"
                };
                out.insert("mechanism".into(), mech.into());
                out.insert("socket".into(), false.into());
                out.insert("datagram_socket_error".into(), e.to_string().into());
                out.insert("available".into(), cfg!(target_os = "linux").into());
                return serde_json::Value::Object(out);
            }
        }
    }
    let Some(gw) = gateway else {
        // Nothing to probe: say so rather than claiming a working path.
        out.insert("available".into(), serde_json::Value::Null);
        out.insert("reason".into(), "no default gateway to probe".into());
        return serde_json::Value::Object(out);
    };
    let series: SharedSeries = Arc::new(Mutex::new(Series::new(60.0)));
    let loaded = Arc::new(AtomicBool::new(false));
    let handle = match probe::spawn_icmp("doctor", gw, None, series.clone(), 0.2, loaded) {
        Ok(h) => h,
        Err(e) => {
            out.insert("available".into(), false.into());
            out.insert("spawn_error".into(), e.to_string().into());
            return serde_json::Value::Object(out);
        }
    };
    std::thread::sleep(Duration::from_millis(ICMP_TRY_MS));
    let blocked = handle.blocked();
    drop(handle);
    let samples = series
        .lock()
        .map(|s| s.since(3600.0, probe::wall_now()))
        .unwrap_or_default();
    let replies = samples.iter().filter(|s| s.rtt.is_some()).count();
    out.insert("target".into(), gw.to_string().into());
    out.insert("samples".into(), samples.len().into());
    out.insert("replies".into(), replies.into());
    match blocked {
        // Nothing was put on the wire, so nothing here is about the
        // subscriber's network.
        Some(b) => {
            out.insert("available".into(), false.into());
            out.insert("send_refused".into(), b.reason.clone().into());
            out.insert(
                "detail".into(),
                serde_json::Value::String(format!(
                    "the kernel refused every send to {gw} ({}); nothing reached the wire, so the \
                     local leg is unknown rather than lost{}",
                    b.reason,
                    if cfg!(target_os = "macos") {
                        ". On macOS a refusal to an on-link address while the internet keeps \
                         working is what Local Network privacy looks like: check System Settings \
                         > Privacy & Security > Local Network"
                    } else {
                        ""
                    }
                )),
            );
        }
        None if replies > 0 => {
            out.insert("available".into(), true.into());
        }
        None => {
            out.insert("available".into(), false.into());
            out.insert(
                "detail".into(),
                format!("probes were sent to {gw} and nothing answered").into(),
            );
        }
    }
    serde_json::Value::Object(out)
}

/// The most of `live.json` this command reads.
const LIVE_MAX_BYTES: u64 = 1024 * 1024;

/// What the running agent says it cannot send, from its own `live.json`:
/// read only if it is a regular file, and no further than [`LIVE_MAX_BYTES`].
/// `None` when there is no running agent or its snapshot cannot be read.
fn running_blocked(state_dir: &Path) -> Option<Vec<serde_json::Value>> {
    use std::io::Read;
    let live = hopsense_core::statedir::live_dir(state_dir);
    let f = std::fs::File::open(live.join(hopsense_core::statedir::LIVE_FILE)).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > LIVE_MAX_BYTES {
        return None;
    }
    let mut buf = Vec::new();
    f.take(LIVE_MAX_BYTES).read_to_end(&mut buf).ok()?;
    let live: serde_json::Value = serde_json::from_slice(&buf).ok()?;
    let list = live.get("blocked")?.as_array()?;
    Some(
        list.iter()
            .map(|b| {
                serde_json::json!({
                    "key": b.get("key"),
                    "target": b.get("target"),
                    "reason": b.get("reason"),
                    "since": b.get("since"),
                })
            })
            .collect(),
    )
}

/// The icmp check runs in this command's own process, and on macOS a
/// process started from a terminal carries the terminal's Local Network
/// permission. So a check that gets replies says the network works, not
/// that the running agent may use it (2026-09-18: on a Mac whose agent had
/// every router ping refused for two days, this command got 8 of 8).
/// When the running agent reports its router probe refused while this check
/// was answered, the difference is a permission of the app's own.
fn permission_diagnosis(
    icmp: &serde_json::Value,
    running: Option<&[serde_json::Value]>,
) -> Option<String> {
    let answered = icmp.get("replies").and_then(|v| v.as_u64()).unwrap_or(0) > 0;
    let refused = running?
        .iter()
        .find(|b| b.get("key").and_then(|k| k.as_str()) == Some("local"))?;
    if !answered {
        return None;
    }
    let reason = refused
        .get("reason")
        .and_then(|r| r.as_str())
        .unwrap_or("refused");
    Some(if cfg!(target_os = "macos") {
        let name = &brand().name;
        format!(
            "the running agent's pings to the router are refused ({reason}) while this check, \
             run from a terminal, reached the router: the app's own permission is missing. Quit \
             {name}, open it from Applications and click Allow when macOS asks; if {name} is \
             already listed in System Settings > Privacy & Security > Local Network, turn it off \
             and on there. A firewall with rules per app, such as Little Snitch or LuLu, can do \
             the same"
        )
    } else {
        format!(
            "the running agent's pings to the router are refused ({reason}) while this check \
             reached the router: something applies to the agent's process and not to this one, \
             such as a firewall rule per program"
        )
    })
}

/// The dashboard link carries an unguessable per-device token in its path,
/// and `doctor` output is pasted into support tickets. Keep only the origin
/// (`scheme://host[:port]`, omitting default ports); return `"(set)"` when
/// the stored value does not parse, so no fragment of a token is echoed
/// (2026-12-05).
fn dashboard_origin(raw: &str) -> String {
    match hopsense_core::weburl::parse(raw) {
        Ok(u) => {
            let o = u.origin();
            let default_port = match o.scheme() {
                hopsense_core::weburl::Scheme::Http => 80,
                hopsense_core::weburl::Scheme::Https => 443,
            };
            if o.port() == default_port {
                format!("{}://{}", o.scheme().as_str(), o.host())
            } else {
                format!("{}://{}:{}", o.scheme().as_str(), o.host(), o.port())
            }
        }
        Err(_) => "(set)".to_string(),
    }
}

/// Whether an agent holds `state_dir`'s lock (`agent.lock`, taken by `run`
/// for as long as it runs). Opened read-only with no create, so a missing
/// file never writes anything; mirrors `launcher::agent_running` and
/// `updateask::agent_running`, which are gated to subsets of platforms.
pub(crate) fn agent_running(state_dir: &Path) -> bool {
    let Ok(file) = std::fs::File::open(state_dir.join("agent.lock")) else {
        return false;
    };
    let mut lock = fd_lock::RwLock::new(file);
    matches!(lock.try_write(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

fn sink_reachable(url: &str) -> serde_json::Value {
    let cfg = ureq::Agent::config_builder()
        .http_status_as_error(false)
        // A misconfigured or compromised sink must not steer doctor's probe
        // to another host, matching every other HTTP caller in core (2026-12-05).
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(5)))
        .build();
    let agent: ureq::Agent = cfg.into();
    match agent
        .get(format!("{}/healthz", url.trim_end_matches('/')))
        .call()
    {
        Ok(resp) => serde_json::json!({"reachable": true, "status": resp.status().as_u16()}),
        Err(e) => serde_json::json!({"reachable": false, "error": e.to_string()}),
    }
}

pub fn report(state_dir: &Path, exe: &Path) -> serde_json::Value {
    let b = brand();
    let route = platform::default_route().ok().flatten();
    let gateway_mac = route.as_ref().and_then(platform::gateway_mac);
    let counters = route.as_ref().and_then(platform::counters);
    let metered = route.as_ref().and_then(platform::metered);
    let wifi = route.as_ref().and_then(platform::wifi_link);
    // Never mint a key or create history.db: doctor only inspects existing
    // state (2026-12-05).
    let identity = Identity::load(state_dir).ok().flatten();
    let store = Store::open_read_only(&state_dir.join("history.db")).ok();
    let meta = |k: &str| {
        store
            .as_ref()
            .and_then(|s| s.meta_get(k).ok().flatten())
            .filter(|v| !v.is_empty())
    };
    let (autostart_code, autostart_lines) = autostart::run(
        autostart::Verb::Status,
        &b.name,
        &b.slug,
        exe,
        Some(state_dir),
    );
    let sink = identity.as_ref().and_then(|i| i.sink_url.clone());
    let icmp = icmp_path(route.as_ref().and_then(|r| r.gateway));
    let running = running_blocked(state_dir);
    let diagnosis = permission_diagnosis(&icmp, running.as_deref());
    serde_json::json!({
        "brand": b.name,
        "agent_version": AGENT_VERSION,
        "spec_version": hopsense_core::SPEC_VERSION,
        "platform": {
            "os": platform::os_name(),
            "os_version": platform::os_version(),
            "arch": platform::arch(),
        },
        "route": route.as_ref().map(|r| serde_json::json!({
            "iface": r.iface, "kind": r.kind.as_str(), "gateway": r.gateway.map(|g| g.to_string()),
        })),
        "gateway_mac_known": gateway_mac.is_some(),
        "counters_available": counters.is_some(),
        "metered": metered,
        "icmp": icmp,
        // What the running agent itself cannot send, which this command's
        // own check (above) cannot see when their permissions differ.
        "running_blocked": running,
        "diagnosis": diagnosis,
        "wifi": wifi.as_ref().map(|w| serde_json::json!({
            "source": w.source, "rssi_dbm": w.rssi_dbm, "freq_mhz": w.freq_mhz,
            "width_mhz": w.width_mhz, "tx_mbps": w.tx_mbps, "phy": w.phy,
        })),
        "state_dir": state_dir,
        "live_dir": hopsense_core::statedir::live_dir(state_dir),
        "enrolled": identity.as_ref().is_some_and(|i| i.enrolled()),
        "device_id": identity.as_ref().and_then(|i| i.device_id.clone()),
        "tenant": meta(META_TENANT),
        "dashboard_url": meta(META_DASHBOARD_URL).map(|u| dashboard_origin(&u)),
        "sink": sink.as_ref().map(|u| serde_json::json!({"url": u, "healthz": sink_reachable(u)})),
        "queue_len": store.as_ref().and_then(|s| s.queue_len().ok()),
        "last_upload_ts": meta(META_LAST_UPLOAD).and_then(|s| s.parse::<i64>().ok()),
        "update": store.as_ref().and_then(UpdateNotice::load),
        "autostart": {"exit": autostart_code, "detail": autostart_lines},
        // Ask the live process lock rather than live.json, which lingers
        // after an ungraceful exit (2026-12-05).
        "running": agent_running(state_dir),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live_with(dir: &Path, blocked: serde_json::Value) {
        std::fs::write(
            dir.join("live.json"),
            serde_json::json!({ "t": 1.0, "blocked": blocked }).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn the_running_agents_refusals_are_read_from_its_own_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(running_blocked(dir.path()), None, "no agent running");
        live_with(
            dir.path(),
            serde_json::json!([{"key":"local","target":"10.10.0.1","reason":"No route to host (os error 65)","since":1.0}]),
        );
        let got = running_blocked(dir.path()).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["key"], "local");
        live_with(dir.path(), serde_json::json!([]));
        assert_eq!(running_blocked(dir.path()), Some(vec![]));

        // Not a regular file, and not an unbounded one: nothing is read.
        let odd = tempfile::tempdir().unwrap();
        std::fs::create_dir(odd.path().join("live.json")).unwrap();
        assert_eq!(running_blocked(odd.path()), None);
        let big = tempfile::tempdir().unwrap();
        std::fs::write(
            big.path().join("live.json"),
            vec![b' '; LIVE_MAX_BYTES as usize + 1],
        )
        .unwrap();
        assert_eq!(running_blocked(big.path()), None);
    }

    #[test]
    fn a_refused_agent_beside_an_answered_check_is_named_a_permission() {
        let refused =
            vec![serde_json::json!({"key":"local","reason":"No route to host (os error 65)"})];
        let answered = serde_json::json!({"replies": 8, "samples": 8});
        let d = permission_diagnosis(&answered, Some(&refused))
            .expect("a refused router beside an answered check");
        assert!(d.contains("No route to host (os error 65)"), "{d}");
        assert!(!d.contains("  "), "one line, no runs of spaces: {d}");
        if cfg!(target_os = "macos") {
            assert!(d.contains("Local Network"), "{d}");
        }
        // Nothing to say when the check was not answered either (the
        // network), when the agent is not refused, or when it is refused
        // on an instrument that is not the router's.
        assert_eq!(
            permission_diagnosis(&serde_json::json!({"replies": 0}), Some(&refused)),
            None
        );
        assert_eq!(permission_diagnosis(&answered, Some(&[])), None);
        assert_eq!(permission_diagnosis(&answered, None), None);
        let other = vec![serde_json::json!({"key":"icmp-anchor","reason":"x"})];
        assert_eq!(permission_diagnosis(&answered, Some(&other)), None);
    }

    #[test]
    fn doctor_is_read_only_redacts_dashboard_token_and_reads_agent_lock() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("absent");
        let empty = report(&missing, Path::new("hopsense-agent"));
        assert!(!missing.exists(), "doctor created a missing state dir");
        assert_eq!(empty["enrolled"], false);
        assert_eq!(empty["dashboard_url"], serde_json::Value::Null);
        assert_eq!(empty["running"], false);

        // An existing empty folder must not gain identity.key or history.db.
        let bare = root.path().join("bare");
        std::fs::create_dir(&bare).unwrap();
        let _ = report(&bare, Path::new("hopsense-agent"));
        let created: Vec<_> = std::fs::read_dir(&bare)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        assert!(created.is_empty(), "doctor wrote files: {created:?}");

        // Populated state: dashboard link token is stripped to origin, and a
        // stale live.json with no lock does not read as running.
        let populated = root.path().join("populated");
        std::fs::create_dir(&populated).unwrap();
        let secret = "SECRETTOKEN0123456789";
        let store = Store::open(&populated.join("history.db")).unwrap();
        store
            .meta_set(
                META_DASHBOARD_URL,
                &format!("https://sink.example/d/{secret}?x=1"),
            )
            .unwrap();
        drop(store);
        live_with(&populated, serde_json::json!([]));
        let stale = report(&populated, Path::new("hopsense-agent"));
        assert_eq!(stale["dashboard_url"], "https://sink.example");
        assert!(
            !stale.to_string().contains(secret),
            "doctor leaked dashboard token: {stale}"
        );
        assert_eq!(
            stale["running"], false,
            "stale live.json without agent.lock is not running"
        );
        // Opening read-only beside a closed DB must not leave -wal/-shm behind.
        assert!(!populated.join("history.db-wal").exists());
        assert!(!populated.join("history.db-shm").exists());

        // Holding agent.lock reads as running.
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(populated.join("agent.lock"))
            .unwrap();
        let mut lock = fd_lock::RwLock::new(lock_file);
        let _guard = lock.try_write().unwrap();
        let held = report(&populated, Path::new("hopsense-agent"));
        assert_eq!(held["running"], true, "held agent.lock reads as running");
    }

    #[test]
    fn sink_reachable_does_not_follow_redirects() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let target_hits = Arc::new(AtomicUsize::new(0));
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_port = target.local_addr().unwrap().port();
        target.set_nonblocking(true).unwrap();
        let hits = target_hits.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let target_thread = std::thread::spawn(move || {
            while !stop_t.load(Ordering::Relaxed) {
                if let Ok((mut s, _)) = target.accept() {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        let redir = TcpListener::bind("127.0.0.1:0").unwrap();
        let redir_port = redir.local_addr().unwrap().port();
        let redir_thread = std::thread::spawn(move || {
            if let Ok((mut s, _)) = redir.accept() {
                let mut buf = [0u8; 512];
                let _ = std::io::Read::read(&mut s, &mut buf);
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/secret\r\nContent-Length: 0\r\n\r\n"
                );
                let _ = s.write_all(resp.as_bytes());
            }
        });

        let out = sink_reachable(&format!("http://127.0.0.1:{redir_port}"));
        let _ = redir_thread.join();
        stop.store(true, Ordering::Relaxed);
        let _ = target_thread.join();

        assert_eq!(
            target_hits.load(Ordering::SeqCst),
            0,
            "doctor followed redirect: {out}"
        );
        assert_eq!(out["status"], 302, "expected unfollowed 302: {out}");
    }

    #[test]
    fn dashboard_origin_strips_tokens_and_hides_unparseable_values() {
        assert_eq!(
            dashboard_origin("https://sink.example/d/secret-token?k=v#frag"),
            "https://sink.example"
        );
        assert_eq!(
            dashboard_origin("https://sink.example:443/d/secret-token"),
            "https://sink.example"
        );
        assert_eq!(
            dashboard_origin("https://sink.example:8443/d/secret-token"),
            "https://sink.example:8443"
        );
        assert_eq!(
            dashboard_origin("http://[::1]:8080/d/secret-token"),
            "http://[::1]:8080"
        );
        assert_eq!(
            dashboard_origin("https://user:pass@sink.example/d/secret-token"),
            "(set)"
        );
        assert_eq!(dashboard_origin("not-a-url-secret-token"), "(set)");
    }
}
