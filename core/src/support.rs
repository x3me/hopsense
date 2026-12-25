//! On-demand diagnostics shared by the agent and panel. Collection is local,
//! bounded and read-only. Sending is a separate explicit operation, only to the
//! identity's assigned sink. Arbitrary log messages never enter an export.

use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::identity::Identity;
use crate::wire;

pub const MAX_BYTES: usize = 256 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub version: u32,
    pub id: String,
    pub created_at: i64,
    pub from: i64,
    pub to: i64,
    pub category: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub device_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<Agent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<Browser>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    pub version: String,
    pub spec_version: String,
    pub os: String,
    pub arch: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub live: Option<Live>,
    pub events: Vec<Event>,
    pub files: Vec<FileStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panic: Option<Panic>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Live {
    pub ts: i64,
    pub state: String,
    pub fresh: bool,
    pub paused: bool,
    pub queue_len: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_upload: Option<i64>,
    pub upload_failures: u32,
    pub revoked: bool,
    pub too_old: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_p50: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_p95: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internet_p50: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub internet_p95: Option<f64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub ts: i64,
    pub level: String,
    pub component: String,
    pub kind: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileStatus {
    pub name: String,
    pub status: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Panic {
    pub ts: i64,
    pub component: String,
    pub source: String,
    pub line: u32,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Browser {
    pub build: String,
    pub page: String,
    pub errors: Vec<BrowserError>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserError {
    pub ts: i64,
    pub kind: String,
    pub status: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub request_id: String,
}

fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}
pub fn valid_id(s: &str) -> bool {
    s.len() == 35
        && s.starts_with("sr_")
        && s[3..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn member(s: &str, choices: &[&str]) -> bool {
    choices.contains(&s)
}
fn device_id(s: &str) -> bool {
    s.is_empty()
        || (s.starts_with("d_")
            && s.len() > 2
            && s.len() <= 66
            && s[2..].bytes().all(|b| b.is_ascii_alphanumeric()))
}

impl Report {
    pub fn validate(&self, now: i64) -> Result<(), String> {
        let invalid =
            || "The report is invalid, too old or contains unsupported fields.".to_owned();
        if self.version != 1
            || !valid_id(&self.id)
            || self.created_at < now.saturating_sub(7 * 86400)
            || self.created_at > now.saturating_add(300)
            || self.from <= 0
            || self.to < self.from
            || self.to > self.created_at
            || self.to - self.from > 86400
            || self.created_at - self.from > 7 * 86400
            || !device_id(&self.device_id)
        {
            return Err(invalid());
        }
        if !member(
            &self.category,
            &["installation", "app", "connection", "dashboard", "other"],
        ) || self.description.trim().len() < 5
            || self.description.len() > 4000
            || self
                .description
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
            || (self.agent.is_none() && self.browser.is_none())
        {
            return Err(invalid());
        }
        if let Some(a) = &self.agent {
            if !identifier(&a.version)
                || !identifier(&a.spec_version)
                || !member(&a.os, &["windows", "macos", "linux", "unknown"])
                || !member(&a.arch, &["x86_64", "aarch64", "x86", "arm", "unknown"])
                || a.events.len() > 500
                || a.files.len() > 8
            {
                return Err(invalid());
            }
            for f in &a.files {
                if !member(&f.name, &["live", "logs", "identity", "panic"])
                    || !member(
                        &f.status,
                        &["included", "missing", "unreadable", "truncated", "invalid"],
                    )
                {
                    return Err(invalid());
                }
            }
            for e in &a.events {
                if e.ts < self.from
                    || e.ts > self.to
                    || !member(&e.level, &["error", "warn", "info"])
                    || !member(
                        &e.component,
                        &[
                            "agent",
                            "upload",
                            "enrolment",
                            "startup",
                            "network",
                            "panel",
                            "other",
                        ],
                    )
                    || !member(
                        &e.kind,
                        &[
                            "upload_failed",
                            "enrolment_failed",
                            "startup_failed",
                            "permission_denied",
                            "network_change",
                            "stopped",
                            "started",
                            "error",
                            "warning",
                            "notice",
                        ],
                    )
                {
                    return Err(invalid());
                }
            }
            if let Some(l) = &a.live {
                if l.ts <= 0
                    || l.ts > self.created_at + 300
                    || l.queue_len < 0
                    || l.queue_len > 1_000_000_000
                    || !member(
                        &l.state,
                        &[
                            "ok",
                            "local-down",
                            "wan-down",
                            "tunnel-down",
                            "no-route",
                            "starting",
                            "unknown",
                        ],
                    )
                    || l.last_upload
                        .is_some_and(|v| v < 0 || v > self.created_at + 300)
                {
                    return Err(invalid());
                }
                if [l.local_p50, l.local_p95, l.internet_p50, l.internet_p95]
                    .into_iter()
                    .flatten()
                    .any(|v| !v.is_finite() || !(0.0..=1_000_000.0).contains(&v))
                {
                    return Err(invalid());
                }
            }
            if let Some(p) = &a.panic {
                if p.ts < self.from
                    || p.ts > self.to
                    || !member(&p.component, &["agent", "panel"])
                    || !member(
                        &p.source,
                        &["daemon", "network", "upload", "startup", "panel", "other"],
                    )
                {
                    return Err(invalid());
                }
            }
        }
        if let Some(b) = &self.browser {
            if !identifier(&b.build)
                || !member(&b.page, &["home", "device", "fleet", "support", "other"])
                || b.errors.len() > 30
            {
                return Err(invalid());
            }
            for e in &b.errors {
                if e.ts < self.from
                    || e.ts > self.to
                    || !member(&e.kind, &["javascript", "unhandled-promise", "request"])
                    || e.status > 599
                    || (!e.request_id.is_empty()
                        && (e.request_id.len() != 32
                            || !e
                                .request_id
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))))
                {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
    pub fn bytes(&self, now: i64) -> Result<Vec<u8>, String> {
        self.validate(now)?;
        let raw = serde_json::to_vec_pretty(self).map_err(|_| "Cannot encode report.")?;
        if raw.len() > MAX_BYTES {
            return Err("Reports are limited to 256 KiB.".into());
        }
        Ok(raw)
    }
    pub fn parse(raw: &[u8], now: i64) -> Result<Self, String> {
        if raw.len() > MAX_BYTES {
            return Err("Reports are limited to 256 KiB.".into());
        }
        let r: Self =
            serde_json::from_slice(raw).map_err(|_| "This is not a supported JSON report.")?;
        r.validate(now)?;
        Ok(r)
    }
}

/// One of the agent's state files read whole, for a reader outside the
/// agent (`hopsense-agent stream`, spec/local-v1.md): through
/// [`read_file`]'s door, so a symbolic link, a FIFO, a folder or a file
/// longer than `max` bytes is refused rather than followed, waited on or
/// read in full. `Ok(None)` when the file is not there.
pub fn read_state_file(path: &Path, max: usize) -> Result<Option<Vec<u8>>, &'static str> {
    match read_file(path, max, false) {
        Ok((raw, false)) => Ok(Some(raw)),
        Ok((_, true)) => Err("invalid"),
        Err("missing") => Ok(None),
        Err(e) => Err(e),
    }
}

// Check the opened handle, not a pre-open stat. Never read a FIFO or follow
// a report-source symlink. Reading the last bounded part of a rotated log
// avoids spending minutes or memory on a corrupted/unbounded file. The
// report file's collector (`reportfile::gather`) reads `live.json` and
// `recent.json` through the same door (2026-09-28).
pub(crate) fn read_file(
    path: &Path,
    max: usize,
    tail: bool,
) -> Result<(Vec<u8>, bool), &'static str> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
    let mut file = options.open(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "missing"
        } else {
            "unreadable"
        }
    })?;
    let meta = file.metadata().map_err(|_| "unreadable")?;
    if !meta.is_file() {
        return Err("invalid");
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err("invalid");
        }
    }
    let truncated = meta.len() > max as u64;
    if truncated && !tail {
        return Err("invalid");
    }
    if truncated {
        file.seek(SeekFrom::End(-(max as i64)))
            .map_err(|_| "unreadable")?;
    }
    let mut raw = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut raw)
        .map_err(|_| "unreadable")?;
    let over = raw.len() > max;
    raw.truncate(max);
    if truncated {
        if let Some(i) = raw.iter().position(|b| *b == b'\n') {
            raw.drain(..=i);
        } else {
            raw.clear();
        }
    }
    Ok((raw, truncated || over))
}

fn component(target: &str) -> &'static str {
    match target.rsplit("::").next().unwrap_or("") {
        "daemon" => "agent",
        "wire" => "upload",
        "enrol" | "enroldialog" => "enrolment",
        "autostart" => "startup",
        "linkwatch" | "power" | "probe" => "network",
        "panel" => "panel",
        _ => "other",
    }
}
fn log_event(line: &str, from: i64, to: i64) -> Option<Event> {
    if line.len() > 8192 {
        return None;
    }
    let mut parts = line.splitn(4, ' ');
    let ts = parts.next()?.parse::<i64>().ok()?;
    if ts < from || ts > to {
        return None;
    }
    // The logger pads the level to five columns; parse the remaining words
    // without ever exporting the arbitrary message after the target.
    let rest = line.split_once(' ')?.1.trim_start();
    let (level, rest) = rest.split_once(' ')?;
    let level = match level {
        "ERROR" => "error",
        "WARN" => "warn",
        "INFO" => "info",
        _ => return None,
    };
    let (target, message) = rest.trim_start().split_once(": ")?;
    let component = component(target);
    let kind = if message.starts_with("upload") && level != "info" {
        "upload_failed"
    } else if component == "enrolment" && level != "info" {
        "enrolment_failed"
    } else if component == "startup" && level != "info" {
        "startup_failed"
    } else if message.contains("Permission denied") || message.contains("Access is denied") {
        "permission_denied"
    } else if message.starts_with("route changed") || message.starts_with("network changed") {
        "network_change"
    } else if message.starts_with("stopping")
        || message.starts_with("stopped")
        || message.starts_with("shutting down")
    {
        "stopped"
    } else if message.starts_with("starting") {
        "started"
    } else {
        match level {
            "error" => "error",
            "warn" => "warning",
            _ => "notice",
        }
    };
    Some(Event {
        ts,
        level: level.into(),
        component: component.into(),
        kind: kind.into(),
    })
}
fn number(v: &Value, path: &str) -> Option<f64> {
    v.pointer(path)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite() && (0.0..=1_000_000.0).contains(n))
}
fn live_summary(v: &Value, now: i64) -> Option<Live> {
    let ts = v.get("t")?.as_f64()?;
    if !ts.is_finite() || ts <= 0.0 || ts > now as f64 + 300.0 {
        return None;
    }
    let state = v
        .get("state")
        .and_then(Value::as_str)
        .filter(|s| {
            member(
                s,
                &[
                    "ok",
                    "local-down",
                    "wan-down",
                    "tunnel-down",
                    "no-route",
                    "starting",
                ],
            )
        })
        .unwrap_or("unknown");
    Some(Live {
        ts: ts as i64,
        state: state.into(),
        fresh: (0.0..=30.0).contains(&(now as f64 - ts)),
        paused: v["paused"].as_bool()?,
        queue_len: v
            .pointer("/upload/queue_len")
            .and_then(Value::as_i64)
            .filter(|n| (0..=1_000_000_000).contains(n))?,
        last_upload: v
            .pointer("/upload/last_upload_ts")
            .and_then(Value::as_i64)
            .filter(|t| *t >= 0 && *t <= now + 300),
        upload_failures: v
            .pointer("/upload/failures")
            .and_then(Value::as_u64)
            .filter(|n| *n <= u32::MAX as u64)? as u32,
        revoked: v.pointer("/upload/revoked").and_then(Value::as_bool)?,
        too_old: v.pointer("/upload/too_old").and_then(Value::as_bool)?,
        local_p50: number(v, "/local/p50"),
        local_p95: number(v, "/local/p95"),
        internet_p50: number(v, "/internet/p50"),
        internet_p95: number(v, "/internet/p95"),
    })
}

pub fn collect(
    state_dir: &Path,
    log_dir: &Path,
    version: &str,
    category: &str,
    description: &str,
    hours: u32,
    now: i64,
) -> Result<Report, String> {
    if ![1, 6, 24].contains(&hours) {
        return Err("Choose 1, 6 or 24 hours.".into());
    }
    let mut random = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut random);
    let mut r = Report {
        version: 1,
        id: format!("sr_{}", hex::encode(random)),
        created_at: now,
        from: now - i64::from(hours) * 3600,
        to: now,
        category: category.into(),
        description: description.into(),
        device_id: String::new(),
        agent: None,
        browser: None,
    };
    let mut a = Agent {
        version: version.into(),
        spec_version: crate::SPEC_VERSION.into(),
        os: std::env::consts::OS.into(),
        arch: std::env::consts::ARCH.into(),
        live: None,
        events: vec![],
        files: vec![],
        panic: None,
    };
    if !member(&a.os, &["windows", "macos", "linux"]) {
        a.os = "unknown".into();
    }
    if !member(&a.arch, &["x86_64", "aarch64", "x86", "arm"]) {
        a.arch = "unknown".into();
    }
    let mut add_status = |name: &str, status: &str| {
        a.files.push(FileStatus {
            name: name.into(),
            status: status.into(),
        })
    };
    // Only metadata is needed for the preview. The private key is not even
    // opened until the customer explicitly sends a report.
    match read_file(&state_dir.join("identity.json"), 16 * 1024, false) {
        Ok((raw, _)) => match serde_json::from_slice::<Value>(&raw) {
            Ok(v) => {
                r.device_id = v["device_id"]
                    .as_str()
                    .filter(|s| device_id(s))
                    .unwrap_or_default()
                    .into();
                add_status("identity", "included");
            }
            Err(_) => add_status("identity", "invalid"),
        },
        Err(s) => add_status("identity", s),
    }
    let live_path = crate::statedir::live_dir(state_dir).join(crate::statedir::LIVE_FILE);
    match read_file(&live_path, 256 * 1024, false) {
        Ok((raw, _)) => {
            a.live = serde_json::from_slice::<Value>(&raw)
                .ok()
                .and_then(|v| live_summary(&v, now));
            add_status(
                "live",
                if a.live.is_some() {
                    "included"
                } else {
                    "invalid"
                },
            );
        }
        Err(s) => add_status("live", s),
    }
    let mut log_status = "missing";
    for name in ["agent.log.3", "agent.log.2", "agent.log.1", "agent.log"] {
        match read_file(&log_dir.join(name), 512 * 1024, true) {
            Ok((raw, truncated)) => {
                if log_status != "truncated" {
                    log_status = if truncated { "truncated" } else { "included" };
                }
                for line in String::from_utf8_lossy(&raw).lines() {
                    if let Some(e) = log_event(line, r.from, r.to) {
                        a.events.push(e);
                    }
                }
            }
            Err(s) => {
                if log_status == "missing" {
                    log_status = s;
                }
            }
        }
    }
    a.events.sort_by_key(|e| e.ts);
    if a.events.len() > 500 {
        a.events.drain(..a.events.len() - 500);
        log_status = "truncated";
    }
    add_status("logs", log_status);
    match read_file(&state_dir.join("support-panic.json"), 4096, false) {
        Ok((raw, _)) => {
            a.panic = serde_json::from_slice::<Panic>(&raw).ok().filter(|p| {
                p.ts >= r.from
                    && p.ts <= r.to
                    && member(&p.component, &["agent", "panel"])
                    && member(
                        &p.source,
                        &["daemon", "network", "upload", "startup", "panel", "other"],
                    )
            });
            add_status(
                "panic",
                if a.panic.is_some() {
                    "included"
                } else {
                    "invalid"
                },
            );
        }
        Err(s) => add_status("panic", s),
    }
    r.agent = Some(a);
    r.validate(now)?;
    Ok(r)
}

pub fn load_report(path: &Path, now: i64) -> Result<Report, String> {
    let (raw, _) =
        read_file(path, MAX_BYTES, false).map_err(|_| "Cannot read this report file.")?;
    Report::parse(&raw, now)
}
pub fn save(report: &Report, path: &Path, now: i64) -> Result<(), String> {
    let raw = report.bytes(now)?;
    crate::atomic::write(path, &raw, crate::atomic::Claim::Exclusive)
        .map_err(|_| "Cannot save the report here; choose a new file name.".into())
}

/// A minimal Rust panic record, without the panic payload or process memory.
/// This does not claim to capture native crashes, hangs, power loss or OS kills.
pub fn install_panic_record(state_dir: std::path::PathBuf, component: &'static str) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let source = info.location().map(|l| l.file()).unwrap_or("");
        let source = if source.ends_with("daemon.rs") {
            "daemon"
        } else if source.contains("/probe/") {
            "network"
        } else if source.ends_with("wire.rs") {
            "upload"
        } else if source.ends_with("autostart.rs") {
            "startup"
        } else if component == "panel" {
            "panel"
        } else {
            "other"
        };
        let p = Panic {
            ts: wire::unix_now(),
            component: component.into(),
            source: source.into(),
            line: info.location().map(|l| l.line()).unwrap_or(0),
        };
        if let Ok(raw) = serde_json::to_vec(&p) {
            let _ = crate::atomic::write(
                &state_dir.join("support-panic.json"),
                &raw,
                crate::atomic::Claim::Replace,
            );
        }
        previous(info);
    }));
}

pub fn destination(state_dir: &Path) -> Option<String> {
    let (raw, _) = read_file(&state_dir.join("identity.json"), 16 * 1024, false).ok()?;
    let v: Value = serde_json::from_slice(&raw).ok()?;
    let url = v["sink_url"].as_str()?;
    safe_destination(url).ok()?;
    Some(url.trim_end_matches('/').into())
}
fn safe_destination(url: &str) -> Result<(), String> {
    wire::check_sink_url(url).map_err(|_| "The assigned sink address is invalid.".to_owned())?;
    let authority = url
        .split_once("://")
        .ok_or("The assigned sink address is invalid.")?
        .1
        .trim_end_matches('/');
    if authority.is_empty()
        || authority.contains(['@', '?', '#', '/', '\\'])
        || authority.chars().any(char::is_whitespace)
    {
        return Err("The assigned sink address is invalid.".into());
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Receipt {
    pub id: String,
    pub expires_at: String,
}

pub fn send(report: &Report, state_dir: &Path, now: i64) -> Result<Receipt, String> {
    let identity = Identity::load(state_dir)
        .map_err(|_| "Cannot read this device's enrollment.")?
        .filter(Identity::enrolled)
        .ok_or(
            "This device is not enrolled. Save the report and attach it in your home dashboard.",
        )?;
    if identity.device_id.as_deref() != Some(report.device_id.as_str()) {
        return Err("This report belongs to a different device. Attach it through the matching home dashboard.".into());
    }
    let base = identity.sink_url.as_deref().ok_or("No assigned sink.")?;
    safe_destination(base)?;
    let raw = report.bytes(now)?;
    let path = "/support/v1/reports";
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(15)))
        .build();
    let client: ureq::Agent = config.into();
    let mut response = client
        .post(format!("{}{path}", base.trim_end_matches('/')))
        .header("Content-Type", "application/json")
        .header("X-Device-Id", &report.device_id)
        .header("X-Timestamp", now.to_string())
        .header(
            "X-Signature",
            wire::signature_header(&identity, "POST", path, now, &raw),
        )
        .send(&raw)
        .map_err(|_| "Could not confirm delivery. Retry the same report or save it for later.")?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(match status{401|403=>"The sink refused this device's enrollment. Save the report and attach it in your home dashboard.",404=>"This sink does not support reports yet. Save the report for now.",409=>"This report ID was already used. Prepare a new report.",429=>"Too many reports. Keep this report and try again later.",400|413=>"The sink could not accept this report. Save it and contact support.",_=>"Could not confirm delivery. Retry the same report or save it for later."}.into());
    }
    let (raw, over) = wire::read_capped(&mut response.body_mut().as_reader(), 16 * 1024)
        .map_err(|_| "Could not confirm delivery. Retry the same report.")?;
    if over {
        return Err("Could not confirm delivery. Retry the same report.".into());
    }
    let receipt: Receipt = serde_json::from_slice(&raw)
        .map_err(|_| "Could not confirm delivery. Retry the same report.")?;
    if receipt.id != report.id || receipt.expires_at.len() > 64 {
        return Err("Could not confirm delivery. Retry the same report.".into());
    }
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::fs;
    const NOW: i64 = 1_800_000_000;

    #[test]
    fn collecting_without_an_agent_never_initializes_or_rekeys_state() {
        let temp = tempfile::tempdir().unwrap();
        let absent = temp.path().join("not-created");
        let r = collect(
            &absent,
            &absent,
            "0.1.8",
            "installation",
            "Cannot start the app",
            1,
            NOW,
        )
        .unwrap();
        assert!(!absent.exists());
        assert!(r.device_id.is_empty());
        assert!(r.agent.unwrap().files.iter().all(|f| f.status == "missing"));
    }
    #[test]
    fn diagnostic_exports_discard_keys_urls_network_names_and_arbitrary_log_text() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join("identity.json"), br#"{"device_id":"d_ABC","sink_url":"https://secret.example","dashboard_url":"secret-token","private_key":"DO-NOT-EXPORT"}"#).unwrap();
        fs::write(dir.join("identity.key"), "DO-NOT-READ").unwrap();
        fs::write(dir.join("agent.log"), format!("{} WARN  hopsense_agent::daemon: upload failed https://secret.example?token=SECRET user=PrivateName\n{} INFO  hopsense_agent::daemon: stopping\n",NOW-10,NOW-1)).unwrap();
        fs::write(dir.join("live.json"), format!(r#"{{"t":{},"state":"ok","paused":false,"upload":{{"queue_len":4,"failures":2,"revoked":false,"too_old":false,"sink":"SECRET"}},"link":{{"ssid":"PrivateName"}},"local":{{"p50":2.5}}}}"#,NOW)).unwrap();
        let r = collect(
            dir,
            dir,
            "0.1.8",
            "connection",
            "Something went wrong",
            1,
            NOW,
        )
        .unwrap();
        assert_eq!(r.device_id, "d_ABC");
        let a = r.agent.as_ref().unwrap();
        assert_eq!(a.events[0].kind, "upload_failed");
        assert_eq!(a.events[1].kind, "stopped");
        assert_eq!(a.live.as_ref().unwrap().queue_len, 4);
        assert_eq!(a.live.as_ref().unwrap().local_p50, Some(2.5));
        let raw = String::from_utf8(r.bytes(NOW).unwrap()).unwrap();
        for secret in [
            "SECRET",
            "DO-NOT",
            "PrivateName",
            "secret.example",
            "secret-token",
            "private_key",
        ] {
            assert!(!raw.contains(secret), "leaked {secret}");
        }
        let path = dir.join("report.json");
        save(&r, &path, NOW).unwrap();
        assert!(save(&r, &path, NOW).is_err());
        assert_eq!(load_report(&path, NOW).unwrap().id, r.id);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
    #[test]
    fn missing_upload_fields_are_not_invented_as_a_successful_empty_queue() {
        assert!(live_summary(&serde_json::json!({"t":NOW,"state":"ok"}), NOW).is_none());
    }
    #[test]
    fn oversized_files_and_log_histories_stay_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join("identity.json"), vec![b'x'; 16 * 1024 + 1]).unwrap();
        let line = format!("{} ERROR hopsense_agent::daemon: error SECRET\n", NOW - 1);
        fs::write(dir.join("agent.log"), line.repeat(20_000)).unwrap();
        let r = collect(dir, dir, "0.1.8", "app", "App stopped unexpectedly", 1, NOW).unwrap();
        let a = r.agent.as_ref().unwrap();
        assert_eq!(a.events.len(), 500);
        assert!(
            a.files
                .iter()
                .any(|f| f.name == "logs" && f.status == "truncated")
        );
        assert!(
            a.files
                .iter()
                .any(|f| f.name == "identity" && f.status == "invalid")
        );
        assert!(r.bytes(NOW).unwrap().len() < MAX_BYTES);
        assert!(Report::parse(&vec![b' '; MAX_BYTES + 1], NOW).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn collection_does_not_follow_a_swapped_symlink_or_open_a_fifo() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let source = dir.join("secret");
        fs::write(&source, "secret").unwrap();
        symlink(source, dir.join("identity.json")).unwrap();
        let fifo = std::ffi::CString::new(dir.join("agent.log").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let r = collect(dir, dir, "0.1.8", "other", "Some details here", 1, NOW).unwrap();
        let a = r.agent.unwrap();
        assert!(
            a.files
                .iter()
                .any(|f| f.name == "identity" && f.status == "unreadable")
        );
        assert!(
            a.files
                .iter()
                .any(|f| f.name == "logs" && f.status == "invalid")
        );
    }
    #[test]
    fn reports_cannot_be_redirected_to_another_sink_or_device() {
        for url in [
            "https://sink.example/path",
            "https://user:secret@sink.example",
            "https://sink.example?key=x",
            "https://sink.example#fragment",
            "http://public.example",
        ] {
            assert!(safe_destination(url).is_err());
        }
        assert!(safe_destination("https://sink.example").is_ok());
        let dir = tempfile::tempdir().unwrap();
        let r = collect(
            dir.path(),
            dir.path(),
            "0.1.8",
            "other",
            "Some details here",
            1,
            NOW,
        )
        .unwrap();
        assert!(
            send(&r, dir.path(), NOW)
                .unwrap_err()
                .contains("not enrolled")
        );
        assert!(!dir.path().join("identity.key").exists());
    }
    #[test]
    fn support_transport_signs_the_exact_preview_and_never_follows_redirects() {
        use std::io::Write;
        use std::net::TcpListener;
        for redirect in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let forbidden = TcpListener::bind("127.0.0.1:0").unwrap();
            forbidden.set_nonblocking(true).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let mut identity = Identity::load_or_create(dir.path()).unwrap();
            identity
                .set_enrolment(
                    "d_ABC",
                    &format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port()),
                )
                .unwrap();
            let report = collect(
                dir.path(),
                dir.path(),
                "0.1.8",
                "app",
                "The app stopped",
                1,
                NOW,
            )
            .unwrap();
            let expected = report.bytes(NOW).unwrap();
            let receipt =
                serde_json::json!({"id":report.id,"expires_at":"2027-01-22T00:00:00Z"}).to_string();
            let response = if redirect {
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{}/leak\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    forbidden.local_addr().unwrap().port()
                )
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    receipt.len(),
                    receipt
                )
            };
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut raw = Vec::new();
                let mut buf = [0; 4096];
                let (header_end, len) = loop {
                    let n = stream.read(&mut buf).unwrap();
                    assert!(n > 0);
                    raw.extend_from_slice(&buf[..n]);
                    assert!(raw.len() < MAX_BYTES + 4096);
                    if let Some(i) = raw.windows(4).position(|v| v == b"\r\n\r\n") {
                        let header = String::from_utf8_lossy(&raw[..i]).to_lowercase();
                        let len: usize = header
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .unwrap()
                            .trim()
                            .parse()
                            .unwrap();
                        break (i + 4, len);
                    }
                };
                while raw.len() < header_end + len {
                    let n = stream.read(&mut buf).unwrap();
                    assert!(n > 0);
                    raw.extend_from_slice(&buf[..n]);
                }
                let header = String::from_utf8_lossy(&raw[..header_end]);
                assert!(header.starts_with("POST /support/v1/reports HTTP/1.1"));
                let sig = header
                    .lines()
                    .find_map(|l| {
                        l.split_once(':')
                            .filter(|(k, _)| k.eq_ignore_ascii_case("x-signature"))
                            .map(|(_, v)| v.trim())
                    })
                    .unwrap();
                assert_eq!(&raw[header_end..], expected);
                assert!(wire::verify_signature(
                    &identity.public_key_str(),
                    "POST",
                    "/support/v1/reports",
                    NOW,
                    &expected,
                    sig
                ));
                stream.write_all(response.as_bytes()).unwrap();
            });
            let result = send(&report, dir.path(), NOW);
            server.join().unwrap();
            assert_eq!(result.is_ok(), !redirect);
            assert_eq!(
                forbidden.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }

    proptest! {
        #[test]
        fn arbitrary_report_bytes_never_panic_or_bypass_limits(raw in prop::collection::vec(any::<u8>(),0..270_000)) {
            if let Ok(r)=Report::parse(&raw,NOW) { prop_assert!(raw.len()<=MAX_BYTES);prop_assert!(r.validate(NOW).is_ok()); }
        }
        #[test]
        fn arbitrary_log_lines_export_only_the_fixed_vocabulary(line in ".{0,9000}") {
            if let Some(e)=log_event(&line,NOW-3600,NOW) { prop_assert!(e.kind.len()<32);prop_assert!(e.component.len()<16);prop_assert!(e.ts>=NOW-3600 && e.ts<=NOW); }
        }
    }
}
