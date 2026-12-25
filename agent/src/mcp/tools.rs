//! The tools `hopsense-agent mcp` offers, and how each reads the agent's
//! files: `live.json` for the reading now, `history.db` opened read-only
//! for everything past, and the report file's own builder for the
//! verdicts. A tool's description is what an assistant reads to choose it
//! and its arguments, so it says what the answer holds; the answer is
//! compact JSON whose keys carry their units.
//!
//! Every answer is bounded twice: each tool caps its rows and every
//! sentence it copies out of the agent's files, and the text as a whole is
//! held under [`MAX_TEXT_CHARS`] by leaving out the oldest rows and saying
//! so. A public address is masked the way the device page masks one. The
//! agent's files name no network and no access point, and nothing here
//! adds a name: a network is `n1`, `n2`, … numbered when the history first
//! stored it, the same in every answer (`Directory`), and its fingerprint
//! stays on this computer.
//!
//! One tool acts: `run_speed_check` asks the running agent for a speed
//! check by the panel's own request file, and waits for it. Every other
//! tool only reads.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use hopsense_core::apps::{self, Leg};
use hopsense_core::minute::MinuteRow;
use hopsense_core::probe::dns_check;
use hopsense_core::reportfile::{self, LegLatency, NetworkEntry, fmt_duration};
use hopsense_core::round::{median, round_half_even};
use hopsense_core::score::{self, EdgeLegs};
use hopsense_core::series::Stats;
use hopsense_core::store::{self, Store};
use hopsense_core::wire::{Link, NetworkKind, TestRecord};
use serde::Serialize;
use serde_json::{Map, Value, json};

use super::clock;
use crate::config::brand;
use crate::daemon::{AGENT_VERSION, META_LAST_UPLOAD, META_TENANT};
use crate::version::UpdateNotice;

/// The most characters one answer holds, about eight thousand tokens: a
/// day of history in quarter hours fits with room, and a week in hours.
pub const MAX_TEXT_CHARS: usize = 30_000;
/// How far back the agent keeps its history: `history_days`, seven, which
/// is what `Store::prune` leaves.
pub(crate) const KEPT_S: i64 = 7 * 86_400;
/// The most rows `history` returns; a finer bucket is made coarser.
const MAX_ROWS: i64 = 180;
/// The most events and checks one answer lists, newest first.
const MAX_EVENTS: usize = 100;
const MAX_CHECKS: usize = 100;
/// The most events read for one answer: a busy week is hundreds.
pub(crate) const EVENTS_READ: usize = 5_000;
/// The most stretches without a measurement `history` lists, newest first.
const MAX_GAPS: usize = 20;
/// The longest sentence copied out of the agent's files.
const MAX_FIELD_CHARS: usize = 300;

const READ_ERROR: &str = "This computer's HopSense history cannot be read.";

/// Where and when a tool call reads.
pub struct Ctx<'a> {
    pub state_dir: &'a Path,
    pub now: f64,
    pub tz_offset_s: i32,
    pub max_chars: usize,
    /// How long `run_speed_check` waits for the check it asked for.
    pub check_wait: Duration,
}

/// How long `run_speed_check` waits: a check runs for some seconds once
/// the link has settled, and some clients give up on a tool call after a
/// minute.
pub const CHECK_WAIT: Duration = Duration::from_secs(45);
/// Within this long of a check, `run_speed_check` gives that check rather
/// than asking for another: one more adds little, costs tens of megabytes,
/// and the speed service limits requests per address.
const CHECK_GAP_S: f64 = 120.0;

impl Ctx<'_> {
    fn at(&self, ts: i64) -> String {
        clock::iso(ts, self.tz_offset_s)
    }

    fn now_s(&self) -> i64 {
        self.now.floor() as i64
    }
}

type Args = Map<String, Value>;

struct Tool {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    schema: fn() -> Value,
    run: fn(&Ctx<'_>, &Args) -> Result<String, String>,
    /// Reads and nothing else. `run_speed_check` is the one that acts.
    read_only: bool,
}

pub const NAMES: [&str; 6] = [
    "status",
    "history",
    "events",
    "speed_checks",
    "report",
    "run_speed_check",
];

/// The tools that only read: everything but `run_speed_check`.
#[cfg(test)]
pub const READ_ONLY: [&str; 5] = ["status", "history", "events", "speed_checks", "report"];

const TOOLS: [Tool; 6] = [
    Tool {
        name: "status",
        title: "Connection now",
        description: "What HopSense on this computer says about the internet connection right \
now, as its tray and panel show it: the quality index (0 to 100) and its band, the verdict \
sentence and the three pillars behind the index; each leg's latency and loss over the last \
30 seconds (this computer to the router over Wi-Fi or a cable, past the router, the \
provider's edge when it is measured, the whole trip); the network it is on (`network`, its \
id in every answer) and the Wi-Fi link; whether video calls, gaming, browsing and streaming \
work over the last hour, with the reason when one cannot be answered yet (`report` with \
`include_figures` gives them over 6 or 24 hours); `speed`, the Speed figure now with the \
checks it was taken from, the rule that chose it and this network's own normal it is judged \
against; the latest speed check on any network; anything going on now (an outage, a VPN, a \
phone's hotspot, a sign-in page, failing name lookups, this computer's own traffic filling \
the line, an update); recent desktop notices; whether this computer reports to a HopSense \
service or measures on its own; and how fresh the reading is. Start here.",
        schema: no_arguments,
        run: status,
        read_only: true,
    },
    Tool {
        name: "history",
        title: "Latency and loss over time",
        description: "Each leg's latency, loss and jitter over a past period, in time buckets \
chosen from its length so the answer stays small (1 minute up to 1 hour), with this \
computer's own traffic and the network it was on. Each of `rows` follows `columns`: \
`start` is when its bucket begins, `minutes` how many were measured in it, `router_*` is \
this computer to its router (the Wi-Fi or the cable), `past_router_*` the \
router to the internet (the provider and beyond), `isp_*` and `beyond_isp_*` that split at \
the provider's edge when it is measured, `internet_*` the whole trip, `own_down_mbps` and \
`own_up_mbps` this computer's own traffic (its speed checks included), `network` the network \
it was on, by its id in every answer (`networks` lists each, with when the history first and \
last measured it). A bucket's p50 is the median of its minutes' medians, p95 the mean of \
their 95th percentiles, loss the mean of their loss, jitter the median of their jitter. A \
bucket with nothing measured is left out, never zero, and `coverage` lists when nothing was \
measured (asleep, switched off). Give `span` back from now, or `from` and `to`; the agent \
keeps 7 days.",
        schema: history_schema,
        run: history,
        read_only: true,
    },
    Tool {
        name: "events",
        title: "What happened",
        description: "What happened to the connection over a period (the last 24 hours unless \
asked, at most 7 days), newest first, each with its local times, how long it lasted, the \
network it happened on (its id in every answer; `networks` lists each with how many events it \
had) and the agent's own sentence. At most 100 are listed: past that, outages and \
disruptions are kept first, then failed name lookups and part of the internet not answering, \
rate drops and quiet probes are left out first, and `notes` says what was left out. Kinds: outage (the router unreachable, or \
nothing past \
it answering), disruption (a brief interruption), gateway-quiet and icmp-quiet (probes went \
quiet while traffic still flowed, so not an outage), disassociate and associate (the Wi-Fi \
dropped and came back), roam (another access point), band-change, channel-change, rate-drop \
(the Wi-Fi's transmit rate fell), network-change (a different network), vpn and tether \
(measured through a VPN or a phone's hotspot), captive (a sign-in page stood in for the \
internet), dns-failing (name lookups failed while the internet answered), part-unreachable \
(every destination of one network the agent asks stopped answering while another network \
answered: part of the internet, not this computer's line), no-route (off \
Wi-Fi, this computer had no route to a router, as when a cable is pulled: nothing was measured \
and nothing is charged for it), away (the agent \
was not measuring: asleep or stopped, so on no known network), agent-update. Filter with \
`kinds`. This computer's \
own traffic is not an event: `history` has it per bucket and `status` says when it fills \
the line now.",
        schema: events_schema,
        run: events,
        read_only: true,
    },
    Tool {
        name: "speed_checks",
        title: "Speed checks",
        description: "The speed checks this computer ran over a period (the last 7 days unless \
asked), newest first and at most 100: download and upload in Mbps, latency idle and while \
the check loaded the line, the network it ran on (its id in every answer), whether it ran \
through a VPN or because the person asked for it, and for a check that failed, why. \
`typical` is the lower middle of the passed checks on the network with the most of them, \
outside any VPN, over the whole period; the Speed figure now is in `status`. The agent \
checks about once an hour by default, never over this computer's own traffic, and a check \
describes only the network it ran on.",
        schema: period_schema,
        run: speed_checks,
        read_only: true,
    },
    Tool {
        name: "report",
        title: "Support report summary",
        description: "HopSense's own reading of the last 1, 6 or 24 hours: the summary of the \
report file a provider's support desk reads. `fault` says where the problem was (none, \
unknown, home-wifi, home-network, router, past-router, isp, beyond-isp, spread, phone, \
tunnel, machine), then a sentence for the customer, a headline for the support desk, the \
evidence, what the provider should check, what to ask the customer and the caveats. \
`include_figures` adds the numbers behind the sentences. Nothing is saved or sent.",
        schema: report_schema,
        run: report,
        read_only: true,
    },
    Tool {
        name: "run_speed_check",
        title: "Run a speed check",
        description: "Ask HopSense on this computer to run a speed check now, as the panel's \
\"Run a speed check\" does, and wait up to 45 seconds for its result: download and upload in \
Mbps, and latency idle and while the check loaded the line. A check moves tens of megabytes \
over several seconds and fills the line while it runs, so run one when the person asks for a \
fresh measurement, not to answer what `status` or `speed_checks` already holds. The agent \
runs it only when it can (measuring, on a network with no outage, not a phone's hotspot or a \
metered connection) and the answer says why not; within 2 minutes of a check, that check is \
given instead of a new one. The only tool that acts; every other one only reads.",
        schema: no_arguments,
        run: run_speed_check,
        read_only: false,
    },
];

/// The tools as `tools/list` gives them. `title` arrived in the 2025-06-18
/// revision and `annotations` in 2025-03-26; an older client gets neither.
pub fn list(version: &str) -> Vec<Value> {
    TOOLS
        .iter()
        .map(|t| {
            let mut v = json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": (t.schema)(),
            });
            if version >= "2025-06-18" {
                v["title"] = json!(t.title);
            }
            if version >= "2025-03-26" {
                // A check reaches the speed service on the internet and is a
                // new measurement each time: a client asks the person first.
                v["annotations"] = json!({
                    "title": t.title,
                    "readOnlyHint": t.read_only,
                    "destructiveHint": false,
                    "idempotentHint": t.read_only,
                    "openWorldHint": !t.read_only,
                });
            }
            v
        })
        .collect()
}

/// Run a tool: `None` when there is no tool of that name, else its answer
/// or a sentence saying why there is none. An argument the tool does not
/// take is refused with the ones it does, so the model can try again.
pub fn call(name: &str, args: &Args, ctx: &Ctx<'_>) -> Option<Result<String, String>> {
    let tool = TOOLS.iter().find(|t| t.name == name)?;
    let schema = (tool.schema)();
    let known: Vec<&str> = schema["properties"]
        .as_object()
        .map(|p| p.keys().map(String::as_str).collect())
        .unwrap_or_default();
    if let Some(odd) = args.keys().find(|k| !known.contains(&k.as_str())) {
        return Some(Err(if known.is_empty() {
            format!("{} takes no arguments, and was given {odd:?}.", tool.name)
        } else {
            format!(
                "{} takes no argument {odd:?}; it takes {}.",
                tool.name,
                known.join(", ")
            )
        }));
    }
    Some((tool.run)(ctx, args))
}

// ---------------------------------------------------------------- schemas

fn no_arguments() -> Value {
    json!({ "type": "object", "properties": {}, "additionalProperties": false })
}

fn period_properties() -> Map<String, Value> {
    let Value::Object(p) = json!({
        "span": {
            "type": "string",
            "description": "How long a period: back from now, or on from `from`. A number \
    and a unit, m, h or d, such as \"90m\", \"24h\" or \"7d\".",
        },
        "from": {
            "type": "string",
            "description": "Its start, ISO 8601 such as \"2026-10-05T14:00\": this \
    computer's clock unless it carries an offset.",
        },
        "to": {
            "type": "string",
            "description": "Its end, written the same way; now when left out.",
        },
    }) else {
        unreachable!("an object literal")
    };
    p
}

fn period_schema() -> Value {
    json!({ "type": "object", "properties": period_properties(), "additionalProperties": false })
}

const BUCKETS: [(i64, &str); 9] = [
    (60, "1m"),
    (300, "5m"),
    (600, "10m"),
    (900, "15m"),
    (1800, "30m"),
    (3600, "1h"),
    (3 * 3600, "3h"),
    (6 * 3600, "6h"),
    (86_400, "1d"),
];

fn history_schema() -> Value {
    let mut p = period_properties();
    p.insert(
        "bucket".into(),
        json!({
            "type": "string",
            "enum": BUCKETS.iter().map(|(_, name)| *name).collect::<Vec<_>>(),
            "description": "How long each row is; chosen from the period when left out.",
        }),
    );
    json!({ "type": "object", "properties": p, "additionalProperties": false })
}

const EVENT_KINDS: [&str; 19] = [
    "outage",
    "disruption",
    "gateway-quiet",
    "icmp-quiet",
    "disassociate",
    "associate",
    "roam",
    "band-change",
    "channel-change",
    "rate-drop",
    "network-change",
    "vpn",
    "tether",
    "captive",
    "dns-failing",
    "part-unreachable",
    "no-route",
    "away",
    "agent-update",
];

fn events_schema() -> Value {
    let mut p = period_properties();
    p.insert(
        "kinds".into(),
        json!({
            "type": "array",
            "items": { "type": "string", "enum": EVENT_KINDS },
            "description": "Only these kinds; every kind when left out.",
        }),
    );
    json!({ "type": "object", "properties": p, "additionalProperties": false })
}

fn report_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "hours": {
                "type": "integer",
                "enum": reportfile::HOURS,
                "default": reportfile::HOURS[0],
                "description": "How many hours back from now: 1, 6 or 24.",
            },
            "include_figures": {
                "type": "boolean",
                "default": false,
                "description": "Add the figures behind the sentences.",
            },
        },
        "additionalProperties": false,
    })
}

// ---------------------------------------------------------------- arguments

fn text_arg<'a>(args: &'a Args, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("`{key}` must be a string.")),
    }
}

fn bool_arg(args: &Args, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(_) => Err(format!("`{key}` must be true or false.")),
    }
}

/// A period the tools read: `[from, to)` in epoch seconds, and what was
/// changed from what was asked.
struct Period {
    from: i64,
    to: i64,
    notes: Vec<String>,
}

/// The period an assistant asked for: `span` back from `to` (now unless
/// given), or `from` to `to`, or `span` on from `from`. Never later than
/// now and never further back than the agent keeps, and either limit is
/// said when it was reached.
fn period(args: &Args, ctx: &Ctx<'_>, default_span: i64) -> Result<Period, String> {
    let tz = ctx.tz_offset_s;
    let span = text_arg(args, "span")?.map(clock::parse_span).transpose()?;
    let from = text_arg(args, "from")?
        .map(|t| clock::parse_time(t, tz))
        .transpose()?;
    let to = text_arg(args, "to")?
        .map(|t| clock::parse_time(t, tz))
        .transpose()?;
    let now = ctx.now_s();
    let (from, to) = match (from, to, span) {
        (Some(_), Some(_), Some(_)) => {
            return Err("Give `span` with `from` or with `to`, not with both.".into());
        }
        (Some(f), Some(t), None) => (f, t),
        (Some(f), None, s) => (f, s.map_or(now, |s| f.saturating_add(s))),
        (None, t, s) => {
            let t = t.unwrap_or(now);
            (t.saturating_sub(s.unwrap_or(default_span)), t)
        }
    };
    if from >= to {
        return Err(format!(
            "The period's start, {}, must come before its end, {}.",
            ctx.at(from),
            ctx.at(to)
        ));
    }
    let mut notes = Vec::new();
    let to = if to > now {
        notes.push("The period ends now: nothing is measured ahead of time.".to_string());
        now
    } else {
        to
    };
    // Checked again once the end is cut to now: a period that starts after
    // now would otherwise run backwards, a span below zero.
    if from >= to {
        return Err(format!(
            "The period starts at {}, which is ahead of now: nothing is measured ahead of time.",
            ctx.at(from)
        ));
    }
    let oldest = now - KEPT_S;
    if to <= oldest {
        return Err(format!(
            "The agent keeps seven days, back to {}, and that period is older.",
            ctx.at(oldest)
        ));
    }
    let from = if from < oldest {
        notes.push(format!(
            "The agent keeps seven days, so the period starts at {}.",
            ctx.at(oldest)
        ));
        oldest
    } else {
        from
    };
    Ok(Period { from, to, notes })
}

// ---------------------------------------------------------------- reading

/// The agent's history, read-only, when it is there: never created and
/// never reached through a link. A state directory with no agent in it
/// has none, which is an empty history, not an error.
pub(crate) fn open_history(state_dir: &Path) -> Result<Option<Store>, String> {
    let path = state_dir.join("history.db");
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(READ_ERROR.into()),
        Ok(m) if !m.file_type().is_file() => {
            Err("The history is not a regular file, so it was not read.".into())
        }
        Ok(_) => Store::open_read_only(&path).map(Some).map_err(|e| {
            log::warn!("mcp: history: {e}");
            READ_ERROR.to_string()
        }),
    }
}

pub(crate) fn read_error<E: std::fmt::Display>(e: E) -> String {
    log::warn!("mcp: history: {e}");
    READ_ERROR.to_string()
}

fn at_path<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |cur, key| cur.get(key))
}

fn num(v: &Value, path: &[&str]) -> Option<f64> {
    at_path(v, path)
        .and_then(Value::as_f64)
        .filter(|x| x.is_finite())
}

fn words<'a>(v: &'a Value, path: &[&str]) -> Option<&'a str> {
    at_path(v, path)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

fn flag(v: &Value, path: &[&str]) -> bool {
    at_path(v, path).and_then(Value::as_bool).unwrap_or(false)
}

/// A sentence out of the agent's files, as an answer carries it: one line,
/// and never longer than [`MAX_FIELD_CHARS`].
pub(crate) fn clip(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let flat = flat.trim();
    let mut out: String = flat.chars().take(MAX_FIELD_CHARS).collect();
    if flat.chars().count() > MAX_FIELD_CHARS {
        out.push('\u{2026}');
    }
    out
}

fn r1(v: f64) -> f64 {
    round_half_even(v, 1)
}

/// `n` seconds as the report file says a duration: `44 s`, `2 min 10 s`.
fn lasted(seconds: f64) -> String {
    fmt_duration(seconds.max(0.0).round() as i64)
}

/// The agent's snapshot is fresh: written within the panel's staleness
/// bound, so the agent is running.
fn fresh(live: Option<&Value>, now: f64) -> bool {
    live.and_then(|l| num(l, &["t"]))
        .is_some_and(|t| (now - t).max(0.0) <= reportfile::STALE_AFTER_S)
}

/// A public address as the device page shows one (the sink's `maskIP`):
/// the first two parts, never the whole, because what an assistant is told
/// can travel. Anything that is not an address is withheld.
pub(crate) fn mask_public(ip: &str) -> String {
    let four = |v4: std::net::Ipv4Addr| {
        let o = v4.octets();
        format!("{}.{}.\u{2026}", o[0], o[1])
    };
    match ip.trim().parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => four(v4),
        Ok(IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
            Some(v4) => four(v4),
            None => {
                let text = v6.to_string();
                let mut parts = text.split(':');
                match (parts.next(), parts.next()) {
                    (Some(a), Some(b)) => format!("{a}:{b}:\u{2026}"),
                    _ => "\u{2026}".into(),
                }
            }
        },
        Err(_) => "\u{2026}".into(),
    }
}

// ---------------------------------------------------------------- answers

/// The whole answer, or a sentence saying it is too long. For answers with
/// no list to shorten: each of their parts is capped already.
fn whole<T: Serialize>(answer: &T, max: usize) -> Result<String, String> {
    fit(0, max, |_| answer)
}

/// The answer within `max` characters, keeping as many of its `total`
/// entries as fit: `build(k)` makes it with the newest `k` and says what it
/// left out when `k` is less than `total`.
fn fit<T: Serialize>(
    total: usize,
    max: usize,
    build: impl Fn(usize) -> T,
) -> Result<String, String> {
    let fits = |k: usize| -> Result<Option<String>, String> {
        let text = serde_json::to_string(&build(k))
            .map_err(|_| "The answer could not be written.".to_string())?;
        Ok((text.chars().count() <= max).then_some(text))
    };
    if let Some(text) = fits(total)? {
        return Ok(text);
    }
    let too_long = || {
        format!(
            "The answer would be longer than the {max} characters this server returns; \
             ask for a shorter period."
        )
    };
    let Some(mut best) = (if total > 0 { fits(0)? } else { None }) else {
        return Err(too_long());
    };
    // The most entries that still fit: `lo` fits, `hi + 1` does not.
    let (mut lo, mut hi) = (0, total - 1);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        match fits(mid)? {
            Some(text) => {
                best = text;
                lo = mid;
            }
            None => hi = mid - 1,
        }
    }
    Ok(best)
}

fn left_out(kept: usize, total: usize, what: &str, max: usize) -> Option<String> {
    (kept < total).then(|| {
        format!(
            "The {} oldest of {total} {what} are left out to keep this answer under {max} \
             characters; ask for a shorter period.",
            total - kept
        )
    })
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Every network the history holds, named once for every answer by the
/// number the history gave it when it was first stored (`n1`, `n2`, …), so
/// a network has the same id from every tool, every period and every day.
/// Each answer used to number its own networks by its own counts, and the
/// same `n3` was a cable network in one answer and a Wi-Fi one in the next;
/// then numbered from the days kept, the network a computer was on was `n1`
/// at 13:14 and `n7` at 18:46, after a day was pruned (2026-10-06).
struct Directory {
    by_fingerprint: BTreeMap<String, Known>,
}

struct Known {
    id: String,
    first: i64,
    last: i64,
    public: Option<(String, Option<String>)>,
}

impl Directory {
    fn of(store: Option<&Store>) -> Result<Directory, String> {
        let kept = match store {
            Some(s) => s.kept_networks().map_err(read_error)?,
            None => Vec::new(),
        };
        Ok(Directory {
            by_fingerprint: kept
                .into_iter()
                .map(|n| {
                    (
                        n.fingerprint,
                        Known {
                            id: format!("n{}", n.number),
                            first: n.first,
                            last: n.last,
                            public: n.public_ip.map(|ip| (ip, n.country)),
                        },
                    )
                })
                .collect(),
        })
    }

    fn id(&self, fingerprint: &str) -> Option<&str> {
        self.by_fingerprint.get(fingerprint).map(|k| k.id.as_str())
    }

    /// A network as an answer lists it: the directory's id, when it was
    /// first and last measured, and the newest public address read on it,
    /// whatever period the answer covers.
    fn net(
        &self,
        fingerprint: &str,
        kind: NetworkKind,
        current: Option<&str>,
        ctx: &Ctx<'_>,
    ) -> NetOut {
        let known = self.by_fingerprint.get(fingerprint);
        NetOut {
            id: known.map_or_else(|| "n?".to_string(), |k| k.id.clone()),
            kind: kind_words(kind),
            link: None,
            minutes: None,
            checks: None,
            events: None,
            first_seen: known.map(|k| ctx.at(k.first)),
            last_seen: known.map(|k| ctx.at(k.last)),
            public_address: known
                .and_then(|k| k.public.as_ref())
                .map(|(ip, _)| mask_public(ip)),
            country: known
                .and_then(|k| k.public.as_ref())
                .and_then(|(_, c)| c.clone()),
            current: current == Some(fingerprint),
        }
    }
}

/// A network as an answer names it: by the directory's id, the same in
/// every answer.
#[derive(Clone, Serialize)]
struct NetOut {
    id: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<String>,
    /// Minutes measured on it in this answer's period.
    #[serde(skip_serializing_if = "Option::is_none")]
    minutes: Option<u32>,
    /// Checks run on it in this answer's period.
    #[serde(skip_serializing_if = "Option::is_none")]
    checks: Option<usize>,
    /// Events on it in this answer's period, listed or not.
    #[serde(skip_serializing_if = "Option::is_none")]
    events: Option<usize>,
    /// When the history first and last measured it, over all it keeps.
    #[serde(skip_serializing_if = "Option::is_none")]
    first_seen: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_seen: Option<String>,
    /// The newest read on it, masked: the first two parts.
    #[serde(skip_serializing_if = "Option::is_none")]
    public_address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    country: Option<String>,
    /// The network of the newest measurement: the one this computer is on,
    /// or was on when the agent stopped.
    #[serde(skip_serializing_if = "is_false")]
    current: bool,
}

fn kind_words(kind: NetworkKind) -> &'static str {
    match kind {
        NetworkKind::Private => "a router",
        NetworkKind::Tether => "a phone's hotspot",
        NetworkKind::Public => "a router with a public address",
    }
}

impl NetOut {
    /// A network of a period's minutes (`reportfile::networks_of`), under
    /// the directory's id rather than the period's own.
    fn of_minutes(
        n: &NetworkEntry,
        dir: &Directory,
        current: Option<&str>,
        ctx: &Ctx<'_>,
    ) -> NetOut {
        NetOut {
            link: Some(n.link.clone()),
            minutes: Some(n.minutes),
            ..dir.net(&n.fingerprint, n.kind, current, ctx)
        }
    }
}

/// The network of the newest minute the agent measured.
pub(crate) fn current_network(store: Option<&Store>) -> Option<String> {
    store?
        .last_minute()
        .ok()
        .flatten()?
        .network
        .map(|n| n.fingerprint)
}

// ---------------------------------------------------------------- status

#[derive(Serialize)]
struct LegOut {
    leg: &'static str,
    what: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    p50_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    p95_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loss_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    jitter_ms: Option<f64>,
    probes: usize,
}

fn leg_out(leg: &'static str, what: &'static str, s: &Stats) -> LegOut {
    let some = s.count > 0;
    let ms = |v: Option<f64>| v.filter(|x| some && x.is_finite()).map(r1);
    LegOut {
        leg,
        what,
        p50_ms: ms(s.p50),
        p95_ms: ms(s.p95),
        loss_pct: s
            .loss
            .filter(|x| some && x.is_finite())
            .map(|l| round_half_even(l * 100.0, 2)),
        jitter_ms: ms(s.jitter),
        probes: s.count,
    }
}

/// The legs of a fresh snapshot, in the tray's order and its words.
fn legs_of(live: &Value) -> Vec<LegOut> {
    let stats = |key: &str| -> Stats {
        live.get(key)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default()
    };
    let tether = words(live, &["route", "network_kind"]) == Some("tether");
    let vpn = live.get("vpn").is_some_and(|v| !v.is_null());
    let wireless = words(live, &["link", "kind"]) == Some("wifi");
    let near = match (tether, wireless) {
        (true, _) => "this computer to the phone sharing its connection",
        (false, true) => "this computer to the router, over Wi-Fi",
        (false, false) => "this computer to the router, over a cable",
    };
    let mut out = vec![leg_out("router", near, &stats("local"))];
    let edge: Option<EdgeLegs> = live
        .get("edge_legs")
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    match edge {
        // A tunnel or a phone carries the edge probe too, so its split
        // says nothing about the provider: the tray drops it as well.
        Some(e) if !vpn && !tether => {
            out.push(leg_out("isp", "the router to the provider's edge", &e.isp));
            out.push(leg_out(
                "beyond_isp",
                "the provider's edge to the internet",
                &e.beyond,
            ));
        }
        _ => out.push(leg_out(
            "past_router",
            match (vpn, tether) {
                (true, _) => "the router to the internet, through the VPN",
                (false, true) => "past the phone: its mobile network and the internet",
                (false, false) => "the router to the internet: the provider and beyond",
            },
            &stats("wan"),
        )),
    }
    out.push(leg_out(
        "internet",
        if vpn {
            "this computer to the internet, the whole trip, through the VPN"
        } else {
            "this computer to the internet, the whole trip"
        },
        &stats("internet"),
    ));
    out
}

#[derive(Serialize)]
struct LinkOut {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    signal_dbm: Option<i32>,
    /// The panel's zones: weak below -75 dBm, fair to -67, good above.
    #[serde(skip_serializing_if = "Option::is_none")]
    signal: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    band: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    channel_width_mhz: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    send_rate_mbps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    receive_rate_mbps: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    standard: Option<String>,
}

fn band_words(mhz: u32) -> Option<&'static str> {
    match mhz {
        2400..=2500 => Some("2.4 GHz"),
        4900..=5899 => Some("5 GHz"),
        5925..=7125 => Some("6 GHz"),
        _ => None,
    }
}

fn link_of(live: &Value) -> Option<LinkOut> {
    let link: Link = serde_json::from_value(live.get("link")?.clone()).ok()?;
    let rules = &reportfile::words().rules;
    Some(LinkOut {
        signal: link.rssi_dbm.map(|r| {
            if r < rules.weak_dbm {
                "weak"
            } else if r < rules.fair_dbm {
                "fair"
            } else {
                "good"
            }
        }),
        signal_dbm: link.rssi_dbm,
        band: link.band_mhz.and_then(band_words),
        channel_width_mhz: link.width_mhz,
        send_rate_mbps: link.tx_rate_mbps,
        receive_rate_mbps: link.rx_rate_mbps,
        standard: link.phy.as_deref().map(clip),
        kind: clip(&link.kind),
    })
}

#[derive(Serialize)]
struct AppOut {
    app: String,
    level: &'static str,
    verdict: String,
    because: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<&'static str>,
}

#[derive(Serialize)]
struct AppWithheld {
    app: String,
    why: String,
}

#[derive(Serialize)]
struct AppsOut {
    /// What the verdicts read: their own window only. Streaming said "the
    /// speed figure is shown but not counted" over an hour holding one
    /// check, beside an index whose Speed counted that hour's check and an
    /// earlier one (2026-10-06): both right, and unexplained.
    reads: String,
    answered: Vec<AppOut>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    not_answered: Vec<AppWithheld>,
}

/// The per-app verdicts of a built report, in the device page's words,
/// with the reason for each profile it could not answer.
fn apps_of(r: &reportfile::Report, ctx: &Ctx<'_>) -> AppsOut {
    let checks = r.summary.figures.speed.as_ref().map_or(0, |s| s.checks);
    let reads = format!(
        "{} to {}: the minutes and the speed checks in that window only ({checks} \
         {}). The index's Speed reads the last {} hours (`speed`).",
        ctx.at(r.window.from),
        ctx.at(r.window.to),
        if checks == 1 { "check" } else { "checks" },
        (score::SPEED_FRESH_S / 3600.0).round()
    );
    let split = r.summary.figures.latency.isp.is_some();
    let answered = r
        .summary
        .figures
        .apps
        .iter()
        .map(|v| AppOut {
            app: v.name.clone(),
            level: v.level.as_str(),
            verdict: v.sentence.clone(),
            because: apps::because(v),
            cause: v.blame.map(|leg| match leg {
                Leg::Local => "inside the home: this computer's Wi-Fi or cable to the router",
                Leg::Isp => "the provider's network, between the router and its edge",
                Leg::Beyond if split => "past the provider's edge",
                Leg::Beyond => "past the router",
            }),
        })
        .collect();
    let min_basis = apps::spec().coverage.min_basis_minutes;
    let not_answered = apps::withheld(&reportfile::apps_measured(r))
        .iter()
        .map(|w| AppWithheld {
            app: w.name.clone(),
            why: apps::withheld_text(w, min_basis, apps::BasisUnit::Minutes),
        })
        .collect();
    AppsOut {
        reads,
        answered,
        not_answered,
    }
}

#[derive(Serialize)]
struct SpeedOut {
    at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    down_mbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    up_mbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_latency_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loaded_latency_ms: Option<f64>,
    /// A check through a VPN measured the tunnel, not the line.
    #[serde(skip_serializing_if = "is_false")]
    through_vpn: bool,
    /// This line's normal download, which the Speed pillar judges against.
    #[serde(skip_serializing_if = "Option::is_none")]
    normal_down_mbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    running_now: Option<String>,
}

/// What a person reads for a check's failure, said of that check rather
/// than of the newest one (`spec/check-failures.json` words it as "last
/// check ...").
fn failure_words(code: &str) -> Option<String> {
    hopsense_core::figures::failure_words(code).map(|w| {
        w.strip_prefix("last check ")
            .map(str::to_string)
            .unwrap_or(w)
    })
}

/// A sentence about a failed check: `lead` and its reason after a colon.
/// A failure with no words of its own (`reset`, `empty`, `other`) has the
/// spec's fallback, which is the word "failed" and says nothing `lead`
/// does not: "The check failed: failed." is said "The check failed.".
fn failed_sentence(lead: &str, why: Option<&str>) -> String {
    match why {
        Some(w) if failure_words("down:other").as_deref() == Some(w) => format!("{lead}."),
        Some(w) => format!("{lead}: {w}."),
        None => format!("{lead}: no reason was recorded."),
    }
}

#[derive(Serialize)]
struct Versions {
    #[serde(skip_serializing_if = "Option::is_none")]
    running_agent: Option<String>,
    this_program: &'static str,
}

#[derive(Serialize)]
struct Status {
    as_of: String,
    reading: String,
    headline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    index: Option<i64>,
    band: String,
    pillars: Vec<reportfile::Pillar>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tray: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    now: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    legs_last_30s: Vec<LegOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    network: Option<NetOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    link: Option<LinkOut>,
    apps_last_hour: AppsOut,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<SpeedNow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_speed_check: Option<SpeedOut>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    recent_notices: Vec<String>,
    service: String,
    versions: Versions,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
}

/// A tray line that is a picture rather than words: the sparkline.
fn is_sparkline(line: &str) -> bool {
    line.chars()
        .all(|c| ('\u{2581}'..='\u{2588}').contains(&c) || c.is_whitespace())
}

/// Since when a condition has held, in words: `since 21:04 (12 min)`.
fn since(ctx: &Ctx<'_>, t: Option<f64>) -> String {
    match t {
        Some(t) if t > 0.0 => format!(", since {} ({})", ctx.at(t as i64), lasted(ctx.now - t)),
        _ => String::new(),
    }
}

/// What is going on now, from a fresh snapshot, one sentence each.
fn conditions(live: &Value, ctx: &Ctx<'_>) -> Vec<String> {
    let mut out = Vec::new();
    if flag(live, &["paused"]) {
        out.push("Measuring is paused.".to_string());
    }
    let outage_since = num(live, &["tray", "outage_since"]);
    match words(live, &["state"]) {
        Some("local-down") => out.push(format!(
            "The router is not answering{}.",
            since(ctx, outage_since)
        )),
        Some("wan-down") => out.push(format!(
            "The router answers and nothing past it does{}.",
            since(ctx, outage_since)
        )),
        Some("tunnel-down") => out.push(format!(
            "The VPN tunnel is silent while the router answers{}.",
            since(ctx, outage_since)
        )),
        Some("no-route") => out.push("This computer has no network.".to_string()),
        _ => {}
    }
    if words(live, &["state"]) == Some("captive") || num(live, &["tray", "captive_since"]).is_some()
    {
        out.push(format!(
            "A sign-in page is standing in for the internet{}.",
            since(ctx, num(live, &["tray", "captive_since"]))
        ));
    }
    if let Some(t) = num(live, &["tray", "lookups_failing_since"]) {
        out.push(format!(
            "Name lookups are failing while the router and the internet answer{}.",
            since(ctx, Some(t))
        ));
        // Which DNS server, when a check settled it (2026-11-04): the
        // panel's headline and the lines behind its (i), public servers
        // included, since the person is asking about this computer.
        if let Some(mut f) = live
            .get("tray")
            .and_then(|t| t.get("lookups_cause"))
            .and_then(|v| serde_json::from_value::<dns_check::Finding>(v.clone()).ok())
        {
            f.tunnel = f.tunnel.as_deref().map(clip);
            out.push(format!("{} ({}).", f.sentence(), f.resolver));
            out.extend(f.tip());
        }
    }
    if let Some(t) = num(live, &["tray", "part_unreachable_since"]) {
        out.push(format!(
            "Part of the internet isn't answering{}: some destinations cannot be reached from \
             this network while others answer, so the fault is past the router.",
            since(ctx, Some(t))
        ));
    }
    if let Some(iface) = words(live, &["vpn", "iface"]) {
        out.push(format!(
            "Measuring through a VPN ({}): past the router is the tunnel, not the provider.",
            clip(iface)
        ));
    }
    if words(live, &["route", "network_kind"]) == Some("tether") {
        out.push(
            "Measuring through a phone's hotspot: past the phone is its mobile network, \
             not a home line."
                .to_string(),
        );
    }
    if let Some(why) = words(live, &["tray", "router_blocked"]) {
        out.push(format!(
            "This computer refuses the probe to its router: {}.",
            clip(why)
        ));
    }
    if let Some(why) = words(live, &["tray", "internet_blocked"]) {
        out.push(format!(
            "This computer refuses the probes to the internet, so the internet is not measured: {}.",
            clip(why)
        ));
    }
    if let Some(Value::Array(blocked)) = live.get("blocked") {
        for b in blocked.iter().take(4) {
            if let (Some(key), Some(reason)) = (words(b, &["key"]), words(b, &["reason"])) {
                out.push(format!(
                    "This computer refuses the {} probe: {}.",
                    clip(key),
                    clip(reason)
                ));
            }
        }
    }
    if let Some(own) = live.get("own_traffic").filter(|v| !v.is_null()) {
        let level = words(own, &["level"]).unwrap_or("quiet");
        if level != "quiet" {
            let mbps = |key: &str| num(own, &[key]).map(|v| r1(v).to_string());
            let share = num(own, &["down_share"])
                .map(|s| format!(", {}% of the line's download", (s * 100.0).round()))
                .unwrap_or_default();
            out.push(format!(
                "This computer's own traffic is {} the line: {} Mbps down and {} Mbps up over \
                 the last {} s{share}.",
                if level == "most" {
                    "most of"
                } else {
                    "a good share of"
                },
                mbps("down_mbps").unwrap_or_else(|| "?".into()),
                mbps("up_mbps").unwrap_or_else(|| "?".into()),
                num(own, &["window_s"]).unwrap_or(12.0)
            ));
        }
    }
    if let Some(why) = words(live, &["tray", "sink_unreachable"]) {
        out.push(clip(why));
    }
    out
}

fn update_line(live: &Value) -> Option<String> {
    let notice: UpdateNotice = serde_json::from_value(live.get("update")?.clone()).ok()?;
    let running = words(live, &["agent_version"])?;
    notice.available(running).then(|| {
        format!(
            "An update is available: {} (the agent runs {}).",
            clip(&notice.latest),
            clip(running)
        )
    })
}

/// Said after the service a computer reports to: an assistant took the
/// service's name for the provider of the network the computer was on
/// ("Past the router (<the service's name> and beyond)", 2026-10-06), and the agent
/// knows no network's provider.
const NOT_THE_PROVIDER: &str = " That is where this computer is enrolled, not necessarily who \
provides the network it is on: the agent here does not know a network's provider.";

/// Whether this computer reports to a service, in one sentence: from a
/// fresh snapshot, else from what the history's own records say.
fn service_line(live: Option<&Value>, fresh: bool, store: Option<&Store>, ctx: &Ctx<'_>) -> String {
    if let (Some(l), true) = (live, fresh) {
        let enrolled = flag(l, &["upload", "enrolled"]) || flag(l, &["tray", "enrolled"]);
        if !enrolled {
            // Removed by the sink (2026-10-09): why, in the panel's words,
            // before what it means.
            let why = l
                .get("upload")
                .and_then(|u| u.get("removed"))
                .and_then(|r| {
                    serde_json::from_value::<hopsense_core::leave::Removal>(r.clone()).ok()
                })
                .map(|r| format!("{} ", r.note()))
                .unwrap_or_default();
            return format!(
                "{why}Measures on its own: nothing is uploaded, and the history stays on this \
                 computer."
            );
        }
        if flag(l, &["upload", "revoked"]) {
            return "The provider's service has stopped this device: nothing is uploaded.".into();
        }
        let whose = reportfile::enrolment_from_live(Some(l))
            .map(|e| format!("{}'s", e.provider))
            .unwrap_or_else(|| "a provider's".into());
        let last = num(l, &["upload", "last_upload_ts"])
            .map(|t| format!("; the last upload was {} ago", lasted(ctx.now - t)))
            .unwrap_or_default();
        return format!(
            "Reports to {whose} HopSense service: the agent uploads a summary of each \
             minute there{last}.{NOT_THE_PROVIDER}"
        );
    }
    let meta = |key: &str| {
        store
            .and_then(|s| s.meta_get(key).ok().flatten())
            .filter(|v| !v.trim().is_empty())
    };
    match meta(META_TENANT) {
        Some(tenant) => {
            let last = meta(META_LAST_UPLOAD)
                .and_then(|v| v.parse::<f64>().ok())
                .map(|t| format!(" The last upload was {} ago.", lasted(ctx.now - t)))
                .unwrap_or_default();
            format!(
                "Enrolled with {}'s HopSense service, by its history; with the agent \
                 not running, nothing is uploading now.{last}{NOT_THE_PROVIDER}",
                clip(&tenant)
            )
        }
        None => "No service is recorded in its history, so as far as it shows it measures \
                 on its own and uploads nothing."
            .into(),
    }
}

fn last_check(
    store: Option<&Store>,
    live: Option<&Value>,
    fresh: bool,
    ctx: &Ctx<'_>,
) -> Option<SpeedOut> {
    let now = ctx.now_s();
    let check = store?
        .tests_between(now - KEPT_S, now + 1)
        .ok()?
        .into_iter()
        .rev()
        .find(|t| t.kind == "content")?;
    let content = live.filter(|_| fresh).and_then(|l| l.get("content"));
    let running = content
        .filter(|c| flag(c, &["running"]))
        .map(|c| match words(c, &["phase"]) {
            Some(phase) => format!("A speed check is running now ({}).", clip(phase)),
            None => "A speed check is running now.".to_string(),
        });
    Some(SpeedOut {
        at: ctx.at(check.ts),
        down_mbps: check.down_mbps.filter(|v| v.is_finite()).map(r1),
        up_mbps: check.up_mbps.filter(|v| v.is_finite()).map(r1),
        failed: check.failure.as_deref().and_then(failure_words),
        idle_latency_ms: check.ping_idle.filter(|v| v.is_finite()).map(r1),
        loaded_latency_ms: check.ping_loaded.filter(|v| v.is_finite()).map(r1),
        through_vpn: check.vpn.is_some(),
        normal_down_mbps: content
            .and_then(|c| num(c, &["baseline_down_mbps"]))
            .map(r1),
        running_now: running,
    })
}

#[derive(Serialize)]
struct CheckBrief {
    at: String,
    down_mbps: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    up_mbps: Option<f64>,
}

/// The Speed figure now, the checks it was taken from and the rules that
/// chose it and judge it. Without them two assistants called a figure
/// "stale" that was the lower of two checks by rule, and one said this
/// network's own normal was another network's (2026-10-06).
#[derive(Serialize)]
struct SpeedNow {
    #[serde(skip_serializing_if = "Option::is_none")]
    down_mbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    up_mbps: Option<f64>,
    counts_for_the_index: bool,
    taken_from: Vec<CheckBrief>,
    rule: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    usual_down_mbps: Option<f64>,
    usual: String,
}

/// Speed as the agent takes it for the network this computer is on, by
/// the same shared function (`score::speed_from_history`) over the same
/// rows: this network's passed checks, measured the way the newest check
/// behind the figure was (outside any VPN, or through the same one), on
/// the Wi-Fi band the link is on now, or, for a check that does not say
/// its band, from the Wi-Fi's last band change on.
fn speed_now(
    store: Option<&Store>,
    live: Option<&Value>,
    network: Option<&str>,
    ctx: &Ctx<'_>,
) -> Option<SpeedNow> {
    let (store, fingerprint) = (store?, network?);
    let now = ctx.now;
    let vpn = live
        .and_then(|l| num(l, &["content", "score_at"]))
        .and_then(|at| store.tests_between(at as i64, at as i64 + 1).ok())
        .and_then(|tests| tests.into_iter().find(|t| t.kind == "content"))
        .and_then(|t| t.vpn);
    let history = store
        .speed_history(fingerprint, vpn.as_deref(), now)
        .map_err(read_error)
        .ok()?;
    let link_since = store
        .last_event_ts("band-change", now)
        .map_err(read_error)
        .ok()?;
    // The band the link is on now, as the agent last published it.
    let band_now = live
        .and_then(|l| num(l, &["link", "band_mhz"]))
        .filter(|b| *b >= 0.0 && *b <= f64::from(u32::MAX))
        .map(|b| b as u32);
    let pick = score::speed_from_history(&history, &history, now, None, link_since, band_now);
    let taken_from = history
        .iter()
        .filter(|c| score::speed_check_counts(c, now, link_since, band_now))
        .take(usize::try_from(pick.samples).unwrap_or(0))
        .map(|c| CheckBrief {
            at: ctx.at(c.ts as i64),
            down_mbps: r1(c.down_mbps),
            up_mbps: c.up_mbps.filter(|v| v.is_finite()).map(r1),
        })
        .collect();
    let how = if vpn.is_some() {
        "through the same VPN"
    } else {
        "outside any VPN"
    };
    Some(SpeedNow {
        down_mbps: pick.down_mbps.map(r1),
        up_mbps: pick.up_mbps.map(r1),
        counts_for_the_index: pick.scored,
        taken_from,
        rule: format!(
            "The lower middle of this network's newest passed checks, {how}: at most {}, \
             from the last {} hours and on the Wi-Fi band this computer is on now (a check \
             that does not say its band counts only since the Wi-Fi last changed band). Of \
             two it is the lower, so one good check cannot flatter the line. It counts for \
             the index from {} checks.",
            score::SPEED_MEDIAN_OF,
            (score::SPEED_FRESH_S / 3600.0).round(),
            score::MIN_SPEED_SAMPLES
        ),
        usual_down_mbps: pick.baseline_down.map(r1),
        usual: format!(
            "This network's own normal, from its {} passed checks {how} over the last {} \
             days: their {}th percentile, once there are {} of them. A figure under {}% of \
             it costs the Speed pillar up to {} points.",
            history.len(),
            // The rule reads 30 days; this computer keeps 7.
            score::BASELINE_DAYS.min((KEPT_S / 86_400) as f64).round(),
            (score::BASELINE_PERCENTILE * 100.0).round(),
            score::BASELINE_MIN_SAMPLES,
            (score::DEGRADATION_THRESHOLD_RATIO * 100.0).round(),
            score::DEGRADATION_MAX_PENALTY.round()
        ),
    })
}

/// The network this computer is on now, as every answer names it.
fn network_now(
    live: Option<&Value>,
    fingerprint: Option<&str>,
    dir: &Directory,
    ctx: &Ctx<'_>,
) -> Option<NetOut> {
    let fp = fingerprint?;
    let kind = match live.and_then(|l| words(l, &["route", "network_kind"])) {
        Some("tether") => NetworkKind::Tether,
        Some("public") => NetworkKind::Public,
        _ => NetworkKind::Private,
    };
    Some(NetOut {
        link: live.and_then(|l| words(l, &["route", "kind"])).map(clip),
        ..dir.net(fp, kind, Some(fp), ctx)
    })
}

fn status(ctx: &Ctx<'_>, _args: &Args) -> Result<String, String> {
    let mut notes = Vec::new();
    let (live, live_error) = match reportfile::read_live(ctx.state_dir) {
        Ok(v) => (v, None),
        Err(why) => (None, Some(why)),
    };
    let store = open_history(ctx.state_dir).unwrap_or_else(|why| {
        notes.push(why);
        None
    });
    let report = reportfile::build(&reportfile::gather_from(
        store.as_ref(),
        ctx.state_dir,
        reportfile::HOURS[0],
        ctx.now_s(),
        ctx.tz_offset_s,
        AGENT_VERSION,
        &brand().name,
        None,
    )?);
    let live = live.as_ref();
    let is_fresh = fresh(live, ctx.now);
    let age = live.and_then(|l| num(l, &["t"])).map(|t| ctx.now - t);
    let reading = match (live_error, age) {
        (Some(why), _) => why,
        (None, Some(a)) if is_fresh => {
            format!("Live: the agent wrote this reading {} ago.", lasted(a))
        }
        (None, Some(a)) => format!(
            "Stale: the agent last wrote a reading {} ago and has probably stopped, so \
             nothing here is the connection now.",
            lasted(a)
        ),
        (None, None) if live.is_some() => {
            "The live reading carries no time, so it is not used.".into()
        }
        (None, None) => "No live reading: the agent is not running on this computer, or \
                         keeps its files somewhere else. What is here is from the history \
                         it kept while it ran."
            .into(),
    };
    let current = live.filter(|_| is_fresh);
    let mut now_lines = current.map(|l| conditions(l, ctx)).unwrap_or_default();
    now_lines.extend(live.and_then(update_line));
    let dir = Directory::of(store.as_ref()).unwrap_or_else(|why| {
        notes.push(why);
        Directory {
            by_fingerprint: BTreeMap::new(),
        }
    });
    // The network the agent is on now, else the one it last measured.
    let on = current
        .and_then(|l| words(l, &["route", "fingerprint"]))
        .map(str::to_string)
        .or_else(|| current_network(store.as_ref()));
    let answer = Status {
        as_of: ctx.at(ctx.now_s()),
        reading,
        headline: clip(&report.now.headline),
        index: report.now.index,
        band: report.now.band.clone(),
        pillars: report.now.pillars.clone(),
        tray: current
            .and_then(|l| l.get("tray"))
            .and_then(|t| t.get("lines"))
            .and_then(Value::as_array)
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|l| !l.trim().is_empty() && !is_sparkline(l))
                    .take(12)
                    .map(clip)
                    .collect()
            })
            .unwrap_or_default(),
        now: now_lines,
        legs_last_30s: current.map(legs_of).unwrap_or_default(),
        network: network_now(current, on.as_deref(), &dir, ctx),
        link: current.and_then(link_of),
        apps_last_hour: apps_of(&report, ctx),
        speed: speed_now(store.as_ref(), current, on.as_deref(), ctx),
        last_speed_check: last_check(store.as_ref(), live, is_fresh, ctx),
        recent_notices: live
            .and_then(|l| l.get("notifications"))
            .and_then(Value::as_array)
            .map(|n| {
                n.iter()
                    .filter_map(Value::as_str)
                    .take(5)
                    .map(clip)
                    .collect()
            })
            .unwrap_or_default(),
        service: service_line(live, is_fresh, store.as_ref(), ctx),
        versions: Versions {
            running_agent: live.and_then(|l| words(l, &["agent_version"])).map(clip),
            this_program: AGENT_VERSION,
        },
        notes,
    };
    whole(&answer, ctx.max_chars)
}

// ---------------------------------------------------------------- history

#[derive(Clone, Serialize)]
struct GapOut {
    from: String,
    to: String,
    lasted: String,
}

#[derive(Clone, Serialize)]
struct Coverage {
    window_minutes: i64,
    measured_minutes: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    not_measured: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    gaps: Vec<GapOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gaps_left_out: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    through_vpn_minutes: usize,
    #[serde(skip_serializing_if = "is_zero")]
    through_hotspot_minutes: usize,
    #[serde(skip_serializing_if = "is_zero")]
    sign_in_page_minutes: usize,
    #[serde(skip_serializing_if = "is_zero")]
    router_probe_refused_minutes: usize,
    #[serde(skip_serializing_if = "is_zero")]
    outage_minutes: usize,
}

#[derive(Clone, Serialize)]
struct History {
    from: String,
    to: String,
    bucket: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
    coverage: Coverage,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    networks: Vec<NetOut>,
    columns: Vec<&'static str>,
    rows: Vec<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    left_out: Option<String>,
}

/// The bucket for a period of `span` seconds: minutes up to three hours,
/// then five minutes, a quarter of an hour and an hour, so a day is 96
/// rows and a week 168.
fn auto_bucket(span: i64) -> i64 {
    match span {
        s if s <= 3 * 3600 => 60,
        s if s <= 12 * 3600 => 300,
        s if s <= 36 * 3600 => 900,
        _ => 3600,
    }
}

/// How many buckets of `len` seconds it takes to cover `span`.
fn rows_of(span: i64, len: i64) -> i64 {
    (span + len - 1) / len
}

fn bucket_name(len: i64) -> &'static str {
    BUCKETS
        .iter()
        .find(|(l, _)| *l == len)
        .map_or("1d", |(_, name)| name)
}

fn number(v: Option<f64>) -> Value {
    v.filter(|x| x.is_finite())
        .map_or(Value::Null, |x| json!(x))
}

fn median_of(values: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let mut v: Vec<f64> = values.flatten().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(median(&v))
}

/// A leg's p50 and p95 into a row, to a tenth.
fn push_latency(row: &mut Vec<Value>, l: Option<LegLatency>) {
    row.push(number(l.and_then(|l| l.p50).map(r1)));
    row.push(number(l.and_then(|l| l.p95).map(r1)));
}

/// One bucket of minute rows folded as the report file folds minutes: each
/// leg's p50 the median of the minutes' medians and its p95 the mean of
/// their 95th percentiles (`reportfile::leg_latency`), loss the mean of
/// their losses in percent, jitter the median of theirs. The one fold
/// behind `history` here and `hopsense-agent query` (`crate::local`), so
/// an assistant and a local reader are given the same figures.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BucketFigures<K> {
    pub minutes: usize,
    pub local: Option<LegLatency>,
    pub local_loss_pct: Option<f64>,
    pub local_jitter_ms: Option<f64>,
    /// The leg past the router (`MinuteRow::far_leg`).
    pub wan: Option<LegLatency>,
    pub wan_loss_pct: Option<f64>,
    /// With an edge instrument in the bucket: router to edge, edge on.
    pub isp: Option<LegLatency>,
    pub beyond: Option<LegLatency>,
    pub internet: Option<LegLatency>,
    pub internet_loss_pct: Option<f64>,
    pub internet_jitter_ms: Option<f64>,
    /// This computer's own traffic: the bytes over the seconds the minutes
    /// observed, not a mean of their means.
    pub own_down_mbps: Option<f64>,
    pub own_up_mbps: Option<f64>,
    /// The network most of the minutes were on, by its id in `ids`; a tie
    /// goes to the smaller id.
    pub network: Option<K>,
}

pub(crate) fn bucket_figures<K: Ord + Copy>(
    ms: &[&MinuteRow],
    has_edge: bool,
    ids: &BTreeMap<&str, K>,
) -> BucketFigures<K> {
    let edge = |of: &dyn Fn(&MinuteRow, &Stats) -> Stats| {
        if !has_edge {
            return None;
        }
        reportfile::leg_latency(ms.iter().filter_map(|m| m.edge.as_ref().map(|e| of(m, e))))
    };
    let (mut rx, mut tx, mut seconds) = (0.0, 0.0, 0.0);
    for t in ms.iter().filter_map(|m| m.traffic.as_ref()) {
        if t.span_s > 0.0 {
            rx += t.rx_bytes as f64;
            tx += t.tx_bytes as f64;
            seconds += t.span_s;
        }
    }
    let mbps = |bytes: f64| (seconds > 0.0).then(|| r1(bytes * 8.0 / seconds / 1e6));
    let mut votes: BTreeMap<K, usize> = BTreeMap::new();
    for m in ms {
        if let Some(id) = m
            .network
            .as_ref()
            .and_then(|n| ids.get(n.fingerprint.as_str()))
        {
            *votes.entry(*id).or_default() += 1;
        }
    }
    let far: Vec<Stats> = ms.iter().map(|m| m.far_leg()).collect();
    BucketFigures {
        minutes: ms.len(),
        local: reportfile::leg_latency(ms.iter().map(|m| m.local.clone())),
        local_loss_pct: reportfile::loss_pct(ms.iter().map(|m| m.local.loss)),
        local_jitter_ms: median_of(ms.iter().map(|m| m.local.jitter)),
        wan_loss_pct: reportfile::loss_pct(far.iter().map(|s| s.loss)),
        wan: reportfile::leg_latency(far.into_iter()),
        isp: edge(&|m, e| score::wan_from(e, &m.local)),
        beyond: edge(&|m, e| score::wan_from(&m.internet, e)),
        internet: reportfile::leg_latency(ms.iter().map(|m| m.internet.clone())),
        internet_loss_pct: reportfile::loss_pct(ms.iter().map(|m| m.internet.loss)),
        internet_jitter_ms: median_of(ms.iter().map(|m| m.internet.jitter)),
        own_down_mbps: mbps(rx),
        own_up_mbps: mbps(tx),
        network: votes
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(&a.0)))
            .map(|(id, _)| id),
    }
}

/// One bucket's row, in [`history_columns`]' order.
fn bucket_row(
    start: String,
    ms: &[&MinuteRow],
    has_edge: bool,
    ids: &BTreeMap<&str, &str>,
) -> Vec<Value> {
    let f = bucket_figures(ms, has_edge, ids);
    let mut row = vec![json!(start), json!(f.minutes)];
    push_latency(&mut row, f.local);
    row.push(number(f.local_loss_pct));
    row.push(number(f.local_jitter_ms.map(r1)));
    push_latency(&mut row, f.wan);
    if has_edge {
        push_latency(&mut row, f.isp);
        push_latency(&mut row, f.beyond);
    }
    push_latency(&mut row, f.internet);
    row.push(number(f.internet_loss_pct));
    row.push(number(f.internet_jitter_ms.map(r1)));
    row.push(number(f.own_down_mbps));
    row.push(number(f.own_up_mbps));
    row.push(f.network.map_or(Value::Null, |id| json!(id)));
    row
}

fn history_columns(has_edge: bool) -> Vec<&'static str> {
    let mut c = vec![
        "start",
        "minutes",
        "router_p50_ms",
        "router_p95_ms",
        "router_loss_pct",
        "router_jitter_ms",
        "past_router_p50_ms",
        "past_router_p95_ms",
    ];
    if has_edge {
        c.extend([
            "isp_p50_ms",
            "isp_p95_ms",
            "beyond_isp_p50_ms",
            "beyond_isp_p95_ms",
        ]);
    }
    c.extend([
        "internet_p50_ms",
        "internet_p95_ms",
        "internet_loss_pct",
        "internet_jitter_ms",
        "own_down_mbps",
        "own_up_mbps",
        "network",
    ]);
    c
}

fn history(ctx: &Ctx<'_>, args: &Args) -> Result<String, String> {
    let p = period(args, ctx, 86_400)?;
    let mut notes = p.notes;
    let span = p.to - p.from;
    let mut bucket = match text_arg(args, "bucket")? {
        None => auto_bucket(span),
        Some(b) => clock::parse_span(b)
            .ok()
            .filter(|s| BUCKETS.iter().any(|(len, _)| len == s))
            .ok_or_else(|| {
                format!(
                    "`bucket` must be one of {}.",
                    BUCKETS.map(|(_, name)| name).join(", ")
                )
            })?,
    };
    if rows_of(span, bucket) > MAX_ROWS {
        let coarser = BUCKETS
            .iter()
            .map(|(len, _)| *len)
            .find(|len| rows_of(span, *len) <= MAX_ROWS)
            .unwrap_or(86_400);
        notes.push(format!(
            "{} buckets would be more than {MAX_ROWS} rows, so they are {}.",
            bucket_name(bucket),
            bucket_name(coarser)
        ));
        bucket = coarser;
    }
    let store = open_history(ctx.state_dir)?;
    // A minute before the period too: a row proves the minute before its
    // stamp, which is where a gap at the start would end.
    let mut minutes = match &store {
        Some(s) => s
            .minutes_between(p.from - 60, p.to + 1)
            .map_err(read_error)?,
        None => Vec::new(),
    };
    let seen: Vec<i64> = minutes.iter().map(|m| m.ts).collect();
    minutes.retain(|m| m.ts >= p.from && m.ts < p.to);
    let gaps = store::unwatched_of(&seen, span as f64, p.to as f64);
    let gap_total: f64 = gaps.iter().map(|(a, b)| b - a).sum();
    let gaps_shown: Vec<GapOut> = gaps
        .iter()
        .rev()
        .take(MAX_GAPS)
        .rev()
        .map(|&(a, b)| GapOut {
            from: ctx.at(a as i64),
            to: ctx.at(b as i64),
            lasted: lasted(b - a),
        })
        .collect();
    let count = |pick: &dyn Fn(&MinuteRow) -> bool| minutes.iter().filter(|m| pick(m)).count();
    let coverage = Coverage {
        window_minutes: span / 60,
        measured_minutes: minutes.len(),
        not_measured: (gap_total > 0.0).then(|| lasted(gap_total)),
        gaps_left_out: (gaps.len() > MAX_GAPS).then(|| {
            format!(
                "{} older stretches with nothing measured are left out.",
                gaps.len() - MAX_GAPS
            )
        }),
        gaps: gaps_shown,
        through_vpn_minutes: count(&|m| m.vpn.is_some()),
        through_hotspot_minutes: count(&|m| {
            m.network
                .as_ref()
                .is_some_and(|n| n.kind == NetworkKind::Tether)
        }),
        sign_in_page_minutes: count(&|m| m.captive),
        router_probe_refused_minutes: count(&|m| m.blocked.iter().any(|b| b.leg == "local")),
        outage_minutes: count(&|m| m.outage.is_some()),
    };
    let current = current_network(store.as_ref());
    let dir = Directory::of(store.as_ref())?;
    let entries = reportfile::networks_of(
        &minutes,
        &[],
        reportfile::Window {
            from: p.from,
            to: p.to,
            hours: 0,
        },
    );
    let ids: BTreeMap<&str, &str> = entries
        .iter()
        .filter_map(|n| Some((n.fingerprint.as_str(), dir.id(&n.fingerprint)?)))
        .collect();
    let has_edge = minutes.iter().any(|m| m.edge.is_some());
    let tz = i64::from(ctx.tz_offset_s);
    let mut buckets: BTreeMap<i64, Vec<&MinuteRow>> = BTreeMap::new();
    for m in &minutes {
        // On this computer's clock, so an hour is an hour on its clock.
        let start = m.ts - (m.ts + tz).rem_euclid(bucket);
        buckets.entry(start).or_default().push(m);
    }
    let rows: Vec<Vec<Value>> = buckets
        .iter()
        .map(|(start, ms)| bucket_row(ctx.at((*start).max(p.from)), ms, has_edge, &ids))
        .collect();
    if minutes.is_empty() {
        notes.push("Nothing was measured in this period.".into());
    }
    let answer = History {
        from: ctx.at(p.from),
        to: ctx.at(p.to),
        bucket: bucket_name(bucket),
        notes,
        coverage,
        networks: entries
            .iter()
            .map(|n| NetOut::of_minutes(n, &dir, current.as_deref(), ctx))
            .collect(),
        columns: history_columns(has_edge),
        rows: Vec::new(),
        left_out: None,
    };
    let total = rows.len();
    fit(total, ctx.max_chars, |k| {
        let mut h = answer.clone();
        h.rows = rows[total - k..].to_vec();
        h.left_out = left_out(k, total, "rows", ctx.max_chars);
        h
    })
}

// ---------------------------------------------------------------- events

#[derive(Clone, Serialize)]
struct EventOut {
    start: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lasted: Option<String>,
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    leg: Option<&'static str>,
    /// The network it happened on, by its id in every answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    network: Option<String>,
    severity: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    open: Option<&'static str>,
}

#[derive(Clone, Serialize)]
struct Events {
    from: String,
    to: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
    found: usize,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    by_kind: BTreeMap<String, usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    networks: Vec<NetOut>,
    events: Vec<EventOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    left_out: Option<String>,
}

fn leg_words(leg: &str) -> Option<&'static str> {
    match leg {
        "local" => Some("to the router"),
        "wan" | "internet" => Some("past the router"),
        "edge" | "isp" => Some("to the provider's edge"),
        "beyond" => Some("past the provider's edge"),
        "tunnel" => Some("the VPN tunnel"),
        _ => None,
    }
}

fn kinds_arg(args: &Args) -> Result<Option<Vec<String>>, String> {
    let wrong = |k: &str| {
        format!(
            "{k:?} is not a kind of event. The kinds are {}.",
            EVENT_KINDS.join(", ")
        )
    };
    let items: Vec<&Value> = match args.get("kinds") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(items)) => items.iter().collect(),
        // One kind given on its own is what was meant.
        Some(one @ Value::String(_)) => vec![one],
        Some(_) => return Err("`kinds` must be a list of kinds of event.".into()),
    };
    let mut kinds = Vec::new();
    for item in items {
        let k = item
            .as_str()
            .ok_or("`kinds` must be a list of kinds of event.")?;
        if !EVENT_KINDS.contains(&k) {
            return Err(wrong(k));
        }
        kinds.push(k.to_string());
    }
    Ok((!kinds.is_empty()).then_some(kinds))
}

/// Where an answer that cannot list every event puts each kind: first
/// what cut the connection (outages, disruptions), then failed name
/// lookups, part of the internet not answering and a route gone off Wi-Fi
/// (which explains a stretch with no readings, never at an outage's
/// expense), then everything that says where and how it was measured, and
/// last what failed nobody (the Wi-Fi's rate falling, probes gone quiet
/// while traffic flowed). Over a week, 148 rate drops pushed every outage
/// out of the newest 100; ranked with outages, a week's 76 failed lookups
/// pushed out three of them (2026-10-06).
fn listing_rank(kind: &str) -> u8 {
    match kind {
        "outage" | "disruption" => 0,
        "dns-failing" | "part-unreachable" | "no-route" => 1,
        "rate-drop" | "gateway-quiet" | "icmp-quiet" => 3,
        _ => 2,
    }
}

/// The kinds that begin on a network: a move to one, the Wi-Fi coming
/// back, a tether, a tunnel, a sign-in page.
const BEGIN_ON_A_NETWORK: [&str; 5] = ["network-change", "associate", "tether", "vpn", "captive"];

/// How far from an event's start a minute may be and still say which
/// network the event was on.
pub(crate) const EVENT_NETWORK_NEAR_S: i64 = 300;

/// The network an event happened on, which the history does not store
/// with it: that of the minute it started in (the agent stamps a minute
/// with the network it ended on, so a move is on the network moved to),
/// else of the nearest minute within five minutes that names one, looking
/// back, or forward for a kind that begins on a network. An `away`
/// stretch measured nothing and an update is about no network: neither
/// has one.
pub(crate) fn event_network<'a>(
    e: &store::Event,
    minutes: &'a [store::MinuteNetwork],
) -> Option<&'a store::MinuteNetwork> {
    if matches!(e.kind.as_str(), "away" | "agent-update") {
        return None;
    }
    let at = e.ts - e.ts.rem_euclid(60);
    let after = minutes.partition_point(|m| m.ts <= at);
    let back = after
        .checked_sub(1)
        .map(|i| &minutes[i])
        .filter(|m| at - m.ts < EVENT_NETWORK_NEAR_S);
    if let Some(m) = back.filter(|m| m.ts == at) {
        return Some(m);
    }
    let ahead = minutes
        .get(after)
        .filter(|m| m.ts - at <= EVENT_NETWORK_NEAR_S);
    if BEGIN_ON_A_NETWORK.contains(&e.kind.as_str()) {
        ahead.or(back)
    } else {
        back.or(ahead)
    }
}

fn event_out(e: &store::Event, network: Option<String>, running: bool, ctx: &Ctx<'_>) -> EventOut {
    // An event closed for want of an end says so in its detail, and why (a
    // crash, a stop, its sends refused, the router gone too: the detail's
    // own words); its stored end is not a measurement. Every form ends with
    // the same tail, so this matches the tail and reads older rows too.
    let end_seen = !hopsense_core::leg::end_unseen(&e.detail);
    let (end, how_long, open) = match e.ended_ts {
        Some(end) if end_seen && end > e.ts => {
            (Some(ctx.at(end)), Some(lasted((end - e.ts) as f64)), None)
        }
        Some(_) if end_seen => (None, None, None),
        Some(_) => (None, None, Some("its end was not seen")),
        None if running => (
            None,
            Some(format!("{} so far", lasted(ctx.now - e.ts as f64))),
            Some("still going"),
        ),
        None => (None, None, Some("the agent stopped before it ended")),
    };
    EventOut {
        start: ctx.at(e.ts),
        end,
        lasted: how_long,
        kind: clip(&e.kind),
        leg: leg_words(&e.leg),
        network,
        severity: clip(&e.severity),
        detail: clip(&e.detail),
        open,
    }
}

fn events(ctx: &Ctx<'_>, args: &Args) -> Result<String, String> {
    let p = period(args, ctx, 86_400)?;
    let kinds = kinds_arg(args)?;
    let store = open_history(ctx.state_dir)?;
    let read = match &store {
        Some(s) => s
            .events_between(p.from, p.to, EVENTS_READ)
            .map_err(read_error)?,
        None => Vec::new(),
    };
    let mut notes = p.notes;
    if read.len() >= EVENTS_READ {
        notes.push(format!(
            "Only the newest {EVENTS_READ} events of the period were read."
        ));
    }
    let chosen: Vec<&store::Event> = read
        .iter()
        .rev()
        .filter(|e| kinds.as_ref().is_none_or(|k| k.contains(&e.kind)))
        .collect();
    let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
    for e in &chosen {
        *by_kind.entry(clip(&e.kind)).or_default() += 1;
    }
    let running = fresh(
        reportfile::read_live(ctx.state_dir).ok().flatten().as_ref(),
        ctx.now,
    );
    // Each event's network, from the minutes around the events chosen.
    let minutes = match (
        &store,
        chosen.iter().map(|e| e.ts).min(),
        chosen.iter().map(|e| e.ts).max(),
    ) {
        (Some(s), Some(first), Some(last)) => s
            .minute_networks_between(
                first - 60 - EVENT_NETWORK_NEAR_S,
                last + 60 + EVENT_NETWORK_NEAR_S,
            )
            .map_err(read_error)?,
        _ => Vec::new(),
    };
    let on: Vec<Option<&store::MinuteNetwork>> =
        chosen.iter().map(|e| event_network(e, &minutes)).collect();
    let dir = Directory::of(store.as_ref())?;
    let current = current_network(store.as_ref());
    let mut counted: BTreeMap<&str, (usize, NetworkKind)> = BTreeMap::new();
    for m in on.iter().flatten() {
        counted.entry(&m.fingerprint).or_insert((0, m.kind)).0 += 1;
    }
    let mut networks: Vec<NetOut> = counted
        .iter()
        .map(|(fp, &(n, kind))| NetOut {
            events: Some(n),
            ..dir.net(fp, kind, current.as_deref(), ctx)
        })
        .collect();
    networks.sort_by(|a, b| b.events.cmp(&a.events).then_with(|| a.id.cmp(&b.id)));
    // Past the cap, the kinds that matter most are kept: by rank, newest
    // first within each (a stable sort of a newest-first list), and then
    // listed newest first again.
    let mut ranked: Vec<usize> = (0..chosen.len()).collect();
    ranked.sort_by_key(|&i| listing_rank(&chosen[i].kind));
    let (kept, dropped) = ranked.split_at(chosen.len().min(MAX_EVENTS));
    let mut kept = kept.to_vec();
    kept.sort_unstable();
    let listed: Vec<EventOut> = kept
        .iter()
        .map(|&i| {
            let network = on[i]
                .and_then(|m| dir.id(&m.fingerprint))
                .map(str::to_string);
            event_out(chosen[i], network, running, ctx)
        })
        .collect();
    if !dropped.is_empty() {
        let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
        for &i in dropped {
            *kinds.entry(chosen[i].kind.as_str()).or_default() += 1;
        }
        let kinds: Vec<String> = kinds
            .iter()
            .map(|(k, n)| format!("{n} {}", clip(k)))
            .collect();
        notes.push(format!(
            "{} of {} are not listed: {}. Outages and disruptions are listed first, then \
             failed name lookups, then the other kinds, and rate drops and quiet probes last, \
             the newest first within each; `by_kind` counts them all. Ask with `kinds` or for \
             a shorter period for the rest.",
            dropped.len(),
            chosen.len(),
            kinds.join(", ")
        ));
    }
    let answer = Events {
        from: ctx.at(p.from),
        to: ctx.at(p.to),
        notes,
        found: chosen.len(),
        by_kind,
        networks,
        events: Vec::new(),
        left_out: None,
    };
    let total = listed.len();
    fit(total, ctx.max_chars, |k| {
        let mut a = answer.clone();
        a.events = listed[..k].to_vec();
        a.left_out = left_out(k, total, "events", ctx.max_chars);
        a
    })
}

// ---------------------------------------------------------------- speed

#[derive(Clone, Serialize)]
struct CheckOut {
    at: String,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    down_mbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    up_mbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    idle_latency_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    loaded_latency_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    network: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    through_vpn: bool,
    #[serde(skip_serializing_if = "is_false")]
    asked_by_person: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<String>,
}

#[derive(Clone, Serialize)]
struct Typical {
    network: String,
    checks: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    down_mbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    up_mbps: Option<f64>,
}

#[derive(Clone, Serialize)]
struct Checks {
    from: String,
    to: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    notes: Vec<String>,
    total: usize,
    passed: usize,
    failed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    typical: Option<Typical>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    networks: Vec<NetOut>,
    checks: Vec<CheckOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    left_out: Option<String>,
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite())
}

fn check_out(t: &TestRecord, dir: &Directory, ctx: &Ctx<'_>) -> CheckOut {
    CheckOut {
        at: ctx.at(t.ts),
        ok: t.ok,
        down_mbps: finite(t.down_mbps).map(r1),
        up_mbps: finite(t.up_mbps).map(r1),
        idle_latency_ms: finite(t.ping_idle).map(r1),
        loaded_latency_ms: finite(t.ping_loaded).map(r1),
        network: dir.id(&t.network.fingerprint).map(str::to_string),
        through_vpn: t.vpn.is_some(),
        asked_by_person: t.asked,
        why: t.failure.as_deref().and_then(failure_words),
        failure: t.failure.as_deref().map(clip),
    }
}

fn speed_checks(ctx: &Ctx<'_>, args: &Args) -> Result<String, String> {
    let p = period(args, ctx, KEPT_S)?;
    let store = open_history(ctx.state_dir)?;
    let tests: Vec<TestRecord> = match &store {
        Some(s) => s.tests_between(p.from, p.to).map_err(read_error)?,
        None => Vec::new(),
    }
    .into_iter()
    .filter(|t| t.kind == "content")
    .collect();
    // Networks by how many checks ran on each, most first, then newest.
    let mut by: BTreeMap<&str, (usize, i64, &TestRecord)> = BTreeMap::new();
    for t in &tests {
        let e = by
            .entry(t.network.fingerprint.as_str())
            .or_insert((0, t.ts, t));
        e.0 += 1;
        if t.ts >= e.1 {
            e.1 = t.ts;
            e.2 = t;
        }
    }
    let mut ranked: Vec<(&str, (usize, i64, &TestRecord))> = by.into_iter().collect();
    ranked.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(b.1.1.cmp(&a.1.1)).then(a.0.cmp(b.0)));
    let current = current_network(store.as_ref());
    let dir = Directory::of(store.as_ref())?;
    let id_of = |fp: &str| dir.id(fp).unwrap_or("n?").to_string();
    let networks: Vec<NetOut> = ranked
        .iter()
        .map(|(fp, (n, _, newest))| NetOut {
            checks: Some(*n),
            ..dir.net(fp, newest.network.kind, current.as_deref(), ctx)
        })
        .collect();
    let typical = ranked.first().map(|(fp, _)| {
        let passed: Vec<&TestRecord> = tests
            .iter()
            .filter(|t| t.ok && t.vpn.is_none() && t.network.fingerprint == *fp)
            .filter(|t| finite(t.down_mbps).is_some())
            .collect();
        Typical {
            network: id_of(fp),
            checks: passed.len(),
            down_mbps: reportfile::lower_median(
                passed.iter().filter_map(|t| finite(t.down_mbps)).collect(),
            )
            .map(r1),
            up_mbps: reportfile::lower_median(
                passed.iter().filter_map(|t| finite(t.up_mbps)).collect(),
            )
            .map(r1),
        }
    });
    let mut notes = p.notes;
    if tests.len() > MAX_CHECKS {
        notes.push(format!(
            "The newest {MAX_CHECKS} of {} checks are listed; ask for a shorter period for \
             the rest.",
            tests.len()
        ));
    }
    let listed: Vec<CheckOut> = tests
        .iter()
        .rev()
        .take(MAX_CHECKS)
        .map(|t| check_out(t, &dir, ctx))
        .collect();
    let passed = tests.iter().filter(|t| t.ok).count();
    let answer = Checks {
        from: ctx.at(p.from),
        to: ctx.at(p.to),
        notes,
        total: tests.len(),
        passed,
        failed: tests.len() - passed,
        typical: typical.filter(|t| t.checks > 0),
        networks,
        checks: Vec::new(),
        left_out: None,
    };
    let total = listed.len();
    fit(total, ctx.max_chars, |k| {
        let mut a = answer.clone();
        a.checks = listed[..k].to_vec();
        a.left_out = left_out(k, total, "checks", ctx.max_chars);
        a
    })
}

// ---------------------------------------------------------------- report

#[derive(Serialize)]
struct NowOut {
    headline: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    index: Option<i64>,
    band: String,
}

#[derive(Serialize)]
struct ReportOut {
    from: String,
    to: String,
    hours: u32,
    fault: &'static str,
    customer: String,
    headline: String,
    evidence: Vec<String>,
    check: Vec<String>,
    ask: Vec<String>,
    caveats: Vec<String>,
    /// The network the summary reads, the one with the most minutes.
    #[serde(skip_serializing_if = "Option::is_none")]
    reads_network: Option<String>,
    now: NowOut,
    #[serde(skip_serializing_if = "Option::is_none")]
    figures: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    networks: Option<Vec<NetOut>>,
    about: &'static str,
}

fn report(ctx: &Ctx<'_>, args: &Args) -> Result<String, String> {
    let hours = match args.get("hours") {
        None | Some(Value::Null) => reportfile::HOURS[0],
        Some(v) => v
            .as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            .and_then(|h| u32::try_from(h).ok())
            .filter(|h| reportfile::HOURS.contains(h))
            .ok_or("`hours` must be 1, 6 or 24.")?,
    };
    let figures = bool_arg(args, "include_figures")?.unwrap_or(false);
    let store = open_history(ctx.state_dir)?;
    let r = reportfile::build(&reportfile::gather_from(
        store.as_ref(),
        ctx.state_dir,
        hours,
        ctx.now_s(),
        ctx.tz_offset_s,
        AGENT_VERSION,
        &brand().name,
        None,
    )?);
    let current = current_network(store.as_ref());
    let dir = Directory::of(store.as_ref())?;
    let s = &r.summary;
    // The report file numbers its own networks (its contract,
    // `spec/report-v1.md`); an answer here names them as every other does.
    let reads_network = s.network.as_ref().and_then(|id| {
        let n = r.networks.iter().find(|n| &n.id == id)?;
        dir.id(&n.fingerprint).map(str::to_string)
    });
    let answer = ReportOut {
        from: ctx.at(r.window.from),
        to: ctx.at(r.window.to),
        hours,
        fault: s.fault.as_str(),
        customer: s.customer.clone(),
        headline: s.headline.clone(),
        evidence: s.evidence.clone(),
        check: s.check.clone(),
        ask: s.ask.clone(),
        caveats: s.caveats.clone(),
        reads_network,
        now: NowOut {
            headline: clip(&r.now.headline),
            index: r.now.index,
            band: r.now.band.clone(),
        },
        figures: figures
            .then(|| serde_json::to_value(&s.figures).ok())
            .flatten(),
        networks: figures.then(|| {
            r.networks
                .iter()
                .map(|n| NetOut::of_minutes(n, &dir, current.as_deref(), ctx))
                .collect()
        }),
        about: "The summary of the report file `hopsense-agent report` saves for a \
                provider's support desk. Nothing was saved or sent.",
    };
    whole(&answer, ctx.max_chars)
}

// ---------------------------------------------------------------- run a check

#[derive(Serialize)]
struct RunOut {
    asked_at: String,
    /// `measured`, `failed`, `not-run`, `running`, `waiting`, `not-taken`
    /// or `recent` (a check had just run, and is given instead).
    result: &'static str,
    said: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    check: Option<CheckOut>,
}

/// The newest speed check in the history at or after `since`.
fn newest_check(ctx: &Ctx<'_>, since: i64) -> Result<Option<TestRecord>, String> {
    let Some(store) = open_history(ctx.state_dir)? else {
        return Ok(None);
    };
    let tests = store
        .tests_between(since, ctx.now_s() + 3600)
        .map_err(read_error)?;
    Ok(tests.into_iter().rev().find(|t| t.kind == "content"))
}

fn measured_words(c: &CheckOut) -> String {
    let fig = |v: Option<f64>, unit: &str| v.map_or_else(|| "?".into(), |v| format!("{v}{unit}"));
    format!(
        "Measured: {} Mbps down and {} up; latency {} idle and {} while the check loaded the \
         line.",
        fig(c.down_mbps, ""),
        fig(c.up_mbps, ""),
        fig(c.idle_latency_ms, " ms"),
        fig(c.loaded_latency_ms, " ms")
    )
}

/// What an asked-for check is waiting for, as `live.json` names it.
fn waiting_words(why: &str) -> &'static str {
    match why {
        "settling" => "waiting for the Wi-Fi to settle after a recent change",
        "outage" => "waiting for the connection to come back from an outage",
        "no-network" => "waiting for a network",
        "paused" => "waiting: measuring is paused",
        _ => "waiting to start",
    }
}

/// The panel's "Run a speed check", by the panel's own request file
/// (`panel-request.json`, `{"kind": "content-check", "t": …}`, written
/// whole): the agent takes it on its next tick, runs the check when it
/// can, and says in `live.json` what became of it. This waits for that
/// and gives the check; whatever is still under way is said instead.
fn run_speed_check(ctx: &Ctx<'_>, _args: &Args) -> Result<String, String> {
    let live = reportfile::read_live(ctx.state_dir)?
        .filter(|l| fresh(Some(l), ctx.now))
        .ok_or(
            "HopSense is not running on this computer, so it cannot run a check now. Start \
             it, then ask again.",
        )?;
    if flag(&live, &["paused"]) {
        return Err(
            "Measuring is paused on this computer, so no check runs until it \
                    resumes."
                .into(),
        );
    }
    let dir = Directory::of(open_history(ctx.state_dir)?.as_ref())?;
    let running = flag(&live, &["content", "running"]);
    if !running && let Some(t) = newest_check(ctx, (ctx.now - CHECK_GAP_S).floor() as i64)? {
        let check = check_out(&t, &dir, ctx);
        let said = format!(
            "A check finished {} ago, so it is given instead of another this soon. {}",
            lasted(ctx.now - t.ts as f64),
            if t.ok {
                measured_words(&check)
            } else {
                failed_sentence("It failed", check.why.as_deref())
            }
        );
        return whole(
            &RunOut {
                asked_at: ctx.at(ctx.now_s()),
                result: "recent",
                said,
                check: Some(check),
            },
            ctx.max_chars,
        );
    }
    let asked = ctx.now;
    let path = ctx.state_dir.join(crate::daemon::PANEL_REQUEST);
    let body = serde_json::to_vec(&json!({ "kind": "content-check", "t": asked }))
        .map_err(|_| "The request could not be written.".to_string())?;
    hopsense_core::atomic::write(&path, &body, hopsense_core::atomic::Claim::Replace).map_err(
        |e| {
            log::warn!("mcp: run_speed_check: {e}");
            "The request could not be left for the agent in its folder.".to_string()
        },
    )?;
    let answer = |result: &'static str, said: String, check: Option<CheckOut>| {
        whole(
            &RunOut {
                asked_at: ctx.at(asked.floor() as i64),
                result,
                said,
                check,
            },
            ctx.max_chars,
        )
    };
    let is_ours = |v: Option<f64>| v.is_some_and(|t| (t - asked).abs() < 0.01);
    let started = Instant::now();
    let mut content = Value::Null;
    loop {
        std::thread::sleep(Duration::from_millis(250).min(ctx.check_wait));
        if let Ok(Some(l)) = reportfile::read_live(ctx.state_dir) {
            content = l.get("content").cloned().unwrap_or(Value::Null);
        }
        let outcome = content
            .get("outcome")
            .filter(|o| is_ours(num(o, &["asked"])));
        if let Some(o) = outcome {
            let result = words(o, &["result"]).unwrap_or("");
            let check =
                newest_check(ctx, asked.floor() as i64 - 1)?.map(|t| check_out(&t, &dir, ctx));
            // The outcome can be written a moment before the check's row is
            // readable: wait for the row rather than answer without it.
            if result == "ok" && check.is_none() && started.elapsed() < ctx.check_wait {
                continue;
            }
            return match (result, check) {
                ("ok", Some(c)) => {
                    let said = measured_words(&c);
                    answer("measured", said, Some(c))
                }
                ("ok", None) => answer(
                    "measured",
                    "The check ran; its figures will be in `speed_checks` in a moment.".into(),
                    None,
                ),
                ("failed", c) => {
                    let said = failed_sentence(
                        "The check failed",
                        c.as_ref().and_then(|c| c.why.as_deref()),
                    );
                    answer("failed", said, c)
                }
                ("discarded", _) => answer(
                    "not-run",
                    "The check ran, but the network or the VPN changed under it, so its \
                     result was dropped."
                        .into(),
                    None,
                ),
                ("metered", _) => answer(
                    "not-run",
                    "Not run: this connection is a phone's hotspot or marked metered, so \
                     checks are skipped to spare its data."
                        .into(),
                    None,
                ),
                ("disabled", _) => answer(
                    "not-run",
                    "Not run: this computer's HopSense service has turned speed checks off.".into(),
                    None,
                ),
                ("paused", _) => answer("not-run", "Not run: measuring is paused.".into(), None),
                (other, c) => answer(
                    "not-run",
                    format!("The agent ended the check as {:?}.", clip(other)),
                    c,
                ),
            };
        }
        if started.elapsed() >= ctx.check_wait {
            break;
        }
    }
    let waited = lasted(ctx.check_wait.as_secs_f64());
    if is_ours(num(&content, &["asked"])) {
        if flag(&content, &["running"]) {
            let phase = words(&content, &["phase"]).map(clip);
            return answer(
                "running",
                format!(
                    "The check is still running{} after {waited}. Its result will be in `status` \
                     and `speed_checks` when it ends.",
                    phase.map(|p| format!(" ({p})")).unwrap_or_default()
                ),
                None,
            );
        }
        let why = words(&content, &["waiting_for"]).unwrap_or("starting");
        return answer(
            "waiting",
            format!(
                "The agent took the request and after {waited} is still {}; it runs the check \
                 as soon as it can. Its result will be in `speed_checks`.",
                waiting_words(why)
            ),
            None,
        );
    }
    answer(
        "not-taken",
        format!(
            "The agent has not taken the request after {waited}. It may be busy, or a \
             version from before the request file it reads; the request lapses on its own."
        ),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn with_traffic(rx_bytes: u64, span_s: f64) -> MinuteRow {
        let mut m: MinuteRow = serde_json::from_value(json!({
            "type": "minute", "ts": 60, "local": {}, "edge": null, "internet": {},
            "instruments": [], "lag_icmp": null, "lag_idle": null, "lag_loaded": null,
            "rx_bps": null, "tx_bps": null, "load": "idle", "link": { "kind": "wifi" },
            "network": null, "metered": false,
        }))
        .unwrap();
        m.traffic = Some(hopsense_core::traffic::MinuteTraffic {
            span_s,
            rx_bytes,
            tx_bytes: 0,
            rx_packets: 0,
            tx_packets: 0,
            rx_mean_bps: rx_bytes as f64 / span_s,
            tx_mean_bps: 0.0,
            rx_peak_bps: None,
            tx_peak_bps: None,
            rx_mean_pps: 0.0,
            tx_mean_pps: 0.0,
            rx_peak_pps: None,
            tx_peak_pps: None,
        });
        m
    }

    fn own_down(rows: &[MinuteRow]) -> Value {
        let refs: Vec<&MinuteRow> = rows.iter().collect();
        let row = bucket_row("t".into(), &refs, false, &BTreeMap::new());
        let at = history_columns(false)
            .iter()
            .position(|c| *c == "own_down_mbps")
            .unwrap();
        row[at].clone()
    }

    proptest! {
        /// A bucket's own traffic is its bytes over its seconds, so it lies
        /// between the slowest and the fastest of its minutes, and a bucket
        /// with no counted minute has no figure rather than a zero.
        #[test]
        fn a_buckets_own_traffic_lies_between_its_minutes(
            minutes in prop::collection::vec((0u64..2_000_000_000, 1.0f64..60.0), 1..20),
        ) {
            let rows: Vec<MinuteRow> =
                minutes.iter().map(|&(b, s)| with_traffic(b, s)).collect();
            let rates: Vec<f64> =
                minutes.iter().map(|&(b, s)| b as f64 * 8.0 / s / 1e6).collect();
            let lo = rates.iter().copied().fold(f64::INFINITY, f64::min);
            let hi = rates.iter().copied().fold(0.0, f64::max);
            let got = own_down(&rows).as_f64().expect("a figure");
            prop_assert!(got >= r1(lo) - 0.05 && got <= r1(hi) + 0.05, "{} {} {}", lo, got, hi);
            let mut quiet = rows.clone();
            for m in &mut quiet {
                m.traffic = None;
            }
            prop_assert_eq!(own_down(&quiet), Value::Null);
        }

        /// What `fit` returns fits, keeps the newest entries, and keeps as
        /// many as fit: one more would not.
        #[test]
        fn fit_keeps_the_most_newest_entries_that_fit(
            total in 0usize..60,
            width in 1usize..40,
            max in 20usize..2_000,
        ) {
            let entries: Vec<String> =
                (0..total).map(|i| format!("{:0w$}", i, w = width)).collect();
            let build = |k: usize| json!({ "rows": entries[total - k..].to_vec(), "kept": k });
            match fit(total, max, build) {
                Ok(text) => {
                    prop_assert!(text.chars().count() <= max);
                    let v: Value = serde_json::from_str(&text).unwrap();
                    let k = v["kept"].as_u64().unwrap() as usize;
                    let rows = v["rows"].as_array().unwrap();
                    prop_assert_eq!(rows.len(), k);
                    if k > 0 {
                        prop_assert_eq!(rows[k - 1].as_str().unwrap(), entries[total - 1].as_str());
                    }
                    if k < total {
                        let more = serde_json::to_string(&build(k + 1)).unwrap();
                        prop_assert!(more.chars().count() > max, "{} more would fit", k + 1);
                    }
                }
                Err(why) => {
                    let none = serde_json::to_string(&build(0)).unwrap();
                    prop_assert!(none.chars().count() > max, "{}", why);
                }
            }
        }

        /// Whatever period is asked, the bucket chosen for it gives no more
        /// rows than an answer may hold.
        #[test]
        fn the_bucket_chosen_for_a_period_keeps_it_within_the_rows(span in 1i64..=KEPT_S) {
            prop_assert!(rows_of(span, auto_bucket(span)) <= MAX_ROWS);
            prop_assert!(BUCKETS.iter().any(|(len, _)| *len == auto_bucket(span)));
        }
    }
}
