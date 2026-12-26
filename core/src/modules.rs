//! Measurement modules as the person at this computer sees them
//! (`design/modules.md`): what each module is, what the person chose for
//! it, and who wins when the person, a plugin's default and the sink say
//! different things.
//!
//! A module is a measurement beyond the always-on probes, built into the
//! agent and never touching the index. Until 2026-12-25 only the sink
//! switched one on, and only on a server. Three things now decide:
//!
//! - **The manifest** ([`MANIFESTS`]), compiled in: whether a person may
//!   turn the module on with no sink asking (`local`), how much it costs
//!   and reads (`class`), whether its results may ever leave (`upload`),
//!   and the consent text every surface shows.
//! - **The person's choice**, kept in the store's meta per module, beside
//!   `updates_allowed`: `on`, `off`, or nothing yet. A plugin's default is
//!   an `on` in its name, written only where there is no choice.
//! - **The sink's section**, as before.
//!
//! [`decide`] is the rule, in one pure function. The agent's loop, its
//! command line, the panel and the envelope's `modules_said` all read it.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::leave::{new_id, read_json};
use crate::store::Store;

/// How much a module moves and what it reads, which decides whether the
/// sink's `on` is enough on a person's computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Class {
    /// Under 1 MB an hour, and reads nothing private: the sink's `on` runs
    /// it on a person's computer.
    Light,
    /// Moves real data: it waits for the person on a person's computer.
    Data,
    /// Reads other programs' activity: it waits for the person too.
    Private,
}

/// Whether a module's results may leave the computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Upload {
    Never,
    /// Sent only while the sink's section has the module on, and only
    /// past [`Decision::uploads`]'s gate.
    Asked,
}

/// One module, as this build knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub name: &'static str,
    /// The panel's one clause.
    pub title: &'static str,
    /// The versions this build runs, as the envelope's `modules` names
    /// them (`capacity@2`). Empty: listed so a person can say no ahead of
    /// it, and not built in this release.
    pub versions: &'static [&'static str],
    /// A person may turn it on with no sink asking.
    pub local: bool,
    pub class: Class,
    pub upload: Upload,
    /// Runs only on a server install (a Linux machine with no desktop).
    pub servers_only: bool,
    /// The operating systems it runs on (`std::env::consts::OS`).
    pub platforms: &'static [&'static str],
    /// The Nexthop plugin's first run turns it on (`defaults nexthop`).
    pub nexthop: bool,
    /// On with no choice and no sink asking, on every install.
    pub default_on: bool,
    /// How the told-once line names it.
    pub told_as: &'static str,
    /// What it reads and keeps: the consent text's first part.
    pub reads: &'static str,
    /// What it costs, one sentence: the list's cost line.
    pub cost: &'static str,
}

/// Where results go, the end of every consent text for a module that may
/// upload.
pub const ENDING_ASKED: &str = "Nothing leaves this computer unless it is connected to a service that asks for it, and you agree.";
/// The end of the consent text of a module that never uploads.
pub const ENDING_NEVER: &str = "Nothing from this leaves this computer.";

const ALL_OS: &[&str] = &["linux", "macos", "windows"];
const LINUX: &[&str] = &["linux"];

/// Every module this build knows, built or not, in the order every
/// surface lists them.
pub const MANIFESTS: &[Manifest] = &[
    Manifest {
        name: "apps",
        title: "Apps using the network",
        versions: &["apps@1"],
        local: true,
        class: Class::Private,
        upload: Upload::Never,
        servers_only: false,
        platforms: LINUX,
        nexthop: true,
        default_on: false,
        told_as: "apps",
        reads: "It reads the system's table of every TCP connection on this computer, every user's included: bytes sent and received and the round trip. It names the program behind each connection for programs running as you; another user's count as another user's program. Peer addresses are dropped as the table is read. It keeps program names and totals on this computer, in the agent's memory and its reading of now, and writes nothing to the history.",
        cost: "One read of the system's table every 3 s while its view is open, and every 30 s otherwise.",
    },
    Manifest {
        name: "sockets",
        title: "Timing as your apps see it",
        versions: &["sockets@1"],
        local: true,
        class: Class::Private,
        upload: Upload::Never,
        servers_only: false,
        platforms: LINUX,
        nexthop: true,
        default_on: false,
        told_as: "socket timing",
        reads: "It reads the same table without the program names: each connection's round trip and lowest round trip, and from those how long data queues. It shows medians over at least three connections, and keeps nothing.",
        cost: "The same read as Apps using the network.",
    },
    Manifest {
        name: "peak",
        title: "Peak speed test",
        versions: &["peak@1"],
        local: true,
        class: Class::Data,
        upload: Upload::Asked,
        servers_only: false,
        platforms: ALL_OS,
        nexthop: true,
        default_on: false,
        told_as: "the peak test",
        reads: "It runs only when you press for it, to speed.cloudflare.com, and never on a metered link or a phone's hotspot. It keeps each test's figures in the history.",
        cost: "Up to 400 MB down and 200 MB up a press, three presses an hour and 1.5 GB a day.",
    },
    Manifest {
        name: "kicks",
        title: "Why Wi-Fi dropped",
        versions: &["kicks@1"],
        local: true,
        class: Class::Light,
        upload: Upload::Asked,
        servers_only: false,
        platforms: LINUX,
        nexthop: true,
        default_on: true,
        told_as: "Wi-Fi drop reasons",
        reads: "It reads the Wi-Fi disconnection notices the system sends to this computer: who sent them (the access point or this computer) and the reason code. It keeps the reason on the event, and never the access point's address.",
        cost: "One subscription to the system's Wi-Fi notices, and no wakeups while the Wi-Fi is quiet.",
    },
    Manifest {
        name: "capacity",
        title: "Line capacity test",
        versions: &["capacity@1", "capacity@2", "capacity@3"],
        local: false,
        class: Class::Data,
        upload: Upload::Asked,
        servers_only: true,
        platforms: ALL_OS,
        nexthop: false,
        default_on: false,
        told_as: "the capacity test",
        reads: "Your provider sets when it runs: timed downloads and uploads to speed.cloudflare.com, on a server install only. It keeps the day's data spent.",
        cost: "At most what your provider sets, up to 1 GB a run and 10 GB a day.",
    },
    Manifest {
        name: "trace",
        title: "Path to the internet",
        versions: &["trace@1"],
        local: false,
        class: Class::Light,
        upload: Upload::Asked,
        servers_only: true,
        platforms: ALL_OS,
        nexthop: false,
        default_on: false,
        told_as: "path traces",
        reads: "Your provider sets how often it runs: the path to the internet destinations this computer already measures, hop by hop, on a server install only. It keeps the last path to each.",
        cost: "A few kilobytes a trace.",
    },
];

/// The module named `name`.
pub fn manifest(name: &str) -> Option<&'static Manifest> {
    MANIFESTS.iter().find(|m| m.name == name)
}

impl Manifest {
    /// Built in this release.
    pub fn built(&self) -> bool {
        !self.versions.is_empty()
    }

    /// Named on the envelope's `modules` where this install could run it:
    /// a module whose results never leave the computer has no section a
    /// sink could serve, so the sink is not told of it (`apps`, `sockets`).
    pub fn advertised(&self) -> bool {
        self.upload == Upload::Asked
    }

    /// The newest version this build runs, `None` when not built.
    pub fn version(&self) -> Option<u32> {
        self.versions
            .iter()
            .filter_map(|v| v.rsplit_once('@')?.1.parse().ok())
            .max()
    }

    /// The consent text: what it reads and keeps, what it costs, and where
    /// its results go. The panel's (i), `modules on` and the plugin's
    /// notice all show this one text.
    pub fn consent(&self) -> String {
        let ending = match self.upload {
            Upload::Never => ENDING_NEVER,
            Upload::Asked => ENDING_ASKED,
        };
        format!("{} {} {ending}", self.reads, self.cost)
    }

    /// Whether this install could run it at all, and why not.
    pub fn availability(&self, here: Here) -> Result<(), Unavailable> {
        if !self.built() {
            Err(Unavailable::NotBuilt)
        } else if !self.platforms.contains(&here.os) {
            Err(Unavailable::Platform)
        } else if self.servers_only && !here.server {
            Err(Unavailable::ServersOnly)
        } else {
            Ok(())
        }
    }
}

/// The install a decision is made on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Here {
    /// `std::env::consts::OS`.
    pub os: &'static str,
    /// A server install (a Linux machine with no desktop).
    pub server: bool,
}

impl Here {
    /// This computer, as a person's computer or a server.
    pub fn this(server: bool) -> Here {
        Here {
            os: std::env::consts::OS,
            server,
        }
    }
}

/// Why this install cannot run a module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Unavailable {
    /// Listed, and not in this release.
    NotBuilt,
    /// Not on this operating system.
    Platform,
    /// Only on a server install.
    ServersOnly,
}

impl Unavailable {
    pub fn words(self) -> &'static str {
        match self {
            Unavailable::NotBuilt => "not in this version yet",
            Unavailable::Platform => "not on this system",
            Unavailable::ServersOnly => "only on a server install",
        }
    }
}

/// What the person at this computer chose for one module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Choice {
    /// No choice made.
    #[default]
    Unset,
    /// The person turned it on.
    On,
    /// The person turned it off: nothing but their own `on` reverses it.
    Off,
    /// On in the Nexthop plugin's name (`defaults nexthop`): precedence,
    /// never authority, and it never uploads.
    Nexthop,
}

impl Choice {
    /// As the store's meta keeps it.
    pub fn stored(self) -> Option<&'static str> {
        match self {
            Choice::Unset => None,
            Choice::On => Some("on"),
            Choice::Off => Some("off"),
            Choice::Nexthop => Some("nexthop"),
        }
    }

    /// A stored value read back; anything else is no choice, so an
    /// unreadable value never turns a module on.
    pub fn parse(v: &str) -> Choice {
        match v {
            "on" => Choice::On,
            "off" => Choice::Off,
            "nexthop" => Choice::Nexthop,
            _ => Choice::Unset,
        }
    }
}

/// Who a module's state is in the name of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum By {
    /// The person at this computer.
    You,
    /// The Nexthop plugin's default.
    Nexthop,
    /// The sink's section, a light module on a person's computer.
    Provider,
    /// The sink's section on a server install.
    Server,
    /// The module's own default (`Manifest::default_on`).
    Default,
}

impl By {
    pub fn words(self) -> &'static str {
        match self {
            By::You => "you",
            By::Nexthop => "Nexthop",
            By::Provider => "your provider",
            By::Server => "server",
            By::Default => "default",
        }
    }
}

/// A module's state as every surface shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    On,
    Off,
    /// The sink asks for it, and it waits for the person.
    Waiting,
    /// This install cannot run it ([`Unavailable`]).
    Unavailable,
}

/// The person's answer the envelope's `modules_said` gives the sink for a
/// module it serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Said {
    /// Runs, and its results come.
    On,
    /// The person turned it off.
    Off,
    /// It waits for the person's yes.
    Waiting,
}

impl Said {
    pub fn word(self) -> &'static str {
        match self {
            Said::On => "on",
            Said::Off => "off",
            Said::Waiting => "waiting",
        }
    }
}

/// What the rule was given.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Inputs {
    pub choice: Choice,
    /// The sink's section has it on, for an agent that acts on its sink
    /// (enrolled, not revoked, not refused as too old).
    pub sink_on: bool,
    /// A server install.
    pub server: bool,
    /// Enrolled with a sink.
    pub enrolled: bool,
}

/// What the rule decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decision {
    pub state: State,
    /// In whose name it is on, or off by the person; `None` for an off or
    /// a wait nobody chose.
    pub by: Option<By>,
    /// It runs on this computer.
    pub runs: bool,
    /// Its results may leave: the stricter gate.
    pub uploads: bool,
    /// What the envelope tells the sink, only for a module it serves.
    pub said: Option<Said>,
}

/// Who decides, and who wins (`design/modules.md`), in this order:
///
/// 1. The person's `off` wins everywhere, a server included.
/// 2. The person's `on` runs a `local` module whatever the sink says; a
///    module that is not local still needs the sink's `on`.
/// 3. The plugin's default counts as an `on` in its name, for a local
///    module.
/// 4. The sink's `on` with no choice: enough on a server; on a person's
///    computer a `light` module follows it, a `data` or `private` one
///    waits for the person.
/// 5. Otherwise the module's own default for a local module, else off.
///
/// Uploads have a stricter gate: enrolled, the sink's section on, the
/// module `upload: asked`, and on by the person, by a server's section, or
/// a light module by the sink's section (rule 4, which is its consent: it
/// reads nothing private and moves next to nothing). An `on` in the
/// plugin's name or by a module's own default never sends anything.
///
/// A module this install cannot run is unavailable whatever was chosen.
pub fn decide(m: &Manifest, here: Here, i: Inputs) -> Decision {
    let off = |by: Option<By>| Decision {
        state: State::Off,
        by,
        runs: false,
        uploads: false,
        said: None,
    };
    let mut d = if m.availability(here).is_err() {
        // A no said ahead of it is still the person's.
        Decision {
            state: State::Unavailable,
            ..off((i.choice == Choice::Off).then_some(By::You))
        }
    } else {
        let on = |by: By| Decision {
            state: State::On,
            by: Some(by),
            runs: true,
            uploads: false,
            said: None,
        };
        match i.choice {
            // 1.
            Choice::Off => off(Some(By::You)),
            // 2.
            Choice::On if m.local || i.sink_on => on(By::You),
            Choice::On => off(None),
            // 3.
            Choice::Nexthop if m.local => on(By::Nexthop),
            // 4. (a plugin's `on` for a module that is not local is no
            // choice at all)
            Choice::Unset | Choice::Nexthop if i.sink_on => {
                if here.server {
                    on(By::Server)
                } else if m.class == Class::Light {
                    on(By::Provider)
                } else {
                    Decision {
                        state: State::Waiting,
                        ..off(None)
                    }
                }
            }
            // 5.
            Choice::Unset | Choice::Nexthop if m.default_on && m.local => on(By::Default),
            Choice::Unset | Choice::Nexthop => off(None),
        }
    };
    d.uploads = d.runs
        && i.enrolled
        && i.sink_on
        && m.upload == Upload::Asked
        && matches!(d.by, Some(By::You | By::Server | By::Provider));
    if i.sink_on && d.state != State::Unavailable {
        d.said = Some(if i.choice == Choice::Off {
            Said::Off
        } else if d.runs && (d.uploads || m.upload == Upload::Never) {
            Said::On
        } else {
            Said::Waiting
        });
    }
    d
}

// ------------------------------------------------------------ the store

fn choice_key(name: &str) -> String {
    // From parts: a dotted literal reads as a host to the egress gate.
    ["modules", "choice", name].join(".")
}

/// When `defaults nexthop` first ran.
pub fn defaults_key() -> String {
    ["modules", "defaults", "nexthop"].join(".")
}

/// When the person was told what `defaults nexthop` turned on.
pub fn told_key() -> String {
    ["modules", "told", "nexthop"].join(".")
}

/// The person's choice for `name`; no choice when unreadable.
pub fn choice(store: &Store, name: &str) -> Choice {
    match store.meta_get(&choice_key(name)) {
        Ok(Some(v)) => Choice::parse(&v),
        _ => Choice::Unset,
    }
}

/// Every module's choice, by name.
pub fn choices(store: &Store) -> BTreeMap<&'static str, Choice> {
    MANIFESTS
        .iter()
        .map(|m| (m.name, choice(store, m.name)))
        .collect()
}

/// Why a choice was not kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// No module of that name.
    Unknown(String),
    /// `on` for a module this install cannot run.
    Unavailable(&'static str, Unavailable),
    Store(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Unknown(n) => write!(
                f,
                "no module called {n:?}; the modules are {}",
                MANIFESTS
                    .iter()
                    .map(|m| m.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Refused::Unavailable(n, why) => write!(f, "{n} cannot be turned on: {}", why.words()),
            Refused::Store(e) => write!(f, "the choice was not kept: {e}"),
        }
    }
}

/// The person's own `on` or `off`. An `off` is kept for any module, one
/// not built yet included, so a person can say no ahead of it; an `on`
/// only for one this install could run. There is no reset: once made, a
/// choice is never handed back to a default.
pub fn set_choice(store: &Store, here: Here, name: &str, on: bool) -> Result<(), Refused> {
    let m = manifest(name).ok_or_else(|| Refused::Unknown(name.into()))?;
    if on {
        m.availability(here)
            .map_err(|why| Refused::Unavailable(m.name, why))?;
    }
    let value = if on { Choice::On } else { Choice::Off };
    store
        .meta_set(&choice_key(m.name), value.stored().unwrap_or("off"))
        .map_err(|e| Refused::Store(e.to_string()))
}

/// `defaults nexthop`: an `on` in the plugin's name for each Nexthop
/// module this install could run that has no choice yet, never over a
/// choice. The first run's time is kept; writing any `on` asks for the
/// person to be told again. Returns the modules it turned on.
pub fn defaults_nexthop(store: &Store, here: Here, now: i64) -> Result<Vec<&'static str>, String> {
    let mut wrote = Vec::new();
    for m in MANIFESTS.iter().filter(|m| m.nexthop) {
        if m.availability(here).is_err() || choice(store, m.name) != Choice::Unset {
            continue;
        }
        store
            .meta_set(&choice_key(m.name), "nexthop")
            .map_err(|e| e.to_string())?;
        wrote.push(m.name);
    }
    if store.meta_get(&defaults_key()).ok().flatten().is_none() {
        store
            .meta_set(&defaults_key(), &now.to_string())
            .map_err(|e| e.to_string())?;
    }
    if !wrote.is_empty() {
        store.meta_delete(&told_key()).map_err(|e| e.to_string())?;
    }
    Ok(wrote)
}

/// `told nexthop`: the person has seen the line.
pub fn told_nexthop(store: &Store, now: i64) -> Result<(), String> {
    store
        .meta_set(&told_key(), &now.to_string())
        .map_err(|e| e.to_string())
}

// ------------------------------------------------------------ the document

/// The sections the sink serves on, by module name: present and on, to a
/// target this build runs it to.
pub fn served(modules: &crate::wire::Modules) -> Vec<&'static str> {
    let mut out = Vec::new();
    if modules.capacity.as_ref().is_some_and(|c| {
        c.enabled
            && c.targets
                .iter()
                .any(|t| crate::wire::CAPACITY_TARGETS.contains(&t.as_str()))
    }) {
        out.push("capacity");
    }
    if modules
        .trace
        .as_ref()
        .is_some_and(|c| c.enabled && !c.targets.is_empty())
    {
        out.push("trace");
    }
    if modules.kicks.as_ref().is_some_and(|c| c.enabled) {
        out.push("kicks");
    }
    if modules.peak.as_ref().is_some_and(|c| c.enabled) {
        out.push("peak");
    }
    out
}

/// The sections served in the configuration the store keeps
/// (`probe_config` in meta), read without the rest of it.
pub fn served_in(store: &Store) -> Vec<&'static str> {
    #[derive(Deserialize)]
    struct Only {
        #[serde(default)]
        modules: crate::wire::Modules,
    }
    store
        .meta_get("probe_config")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<Only>(&s).ok())
        .map(|o| served(&o.modules))
        .unwrap_or_default()
}

/// One module in `modules --json` (`spec/local-v1.md`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub title: String,
    /// The newest version this build runs; `null` when not built.
    pub version: Option<u32>,
    pub state: State,
    /// Why `unavailable`, else `null`.
    pub why: Option<Unavailable>,
    pub by: Option<By>,
    pub class: Class,
    pub local: bool,
    pub upload: Upload,
    pub cost: String,
    pub consent: String,
}

/// What `defaults nexthop` did, while it matters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Defaults {
    pub by: String,
    /// When it first ran.
    pub at: Option<i64>,
    /// The person has seen the line, or nothing is on in its name.
    pub told: bool,
    /// The line to show while `told` is false; `null` once told.
    pub line: Option<String>,
}

/// `modules --json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Doc {
    pub v: u32,
    pub modules: Vec<Entry>,
    pub defaults: Option<Defaults>,
}

/// The line the plugin's panel and HopSense's show once: what is on in
/// Nexthop's name.
pub fn told_line(names: &[&str]) -> Option<String> {
    let words: Vec<&str> = names
        .iter()
        .filter_map(|n| manifest(n).map(|m| m.told_as))
        .collect();
    let (last, rest) = words.split_last()?;
    let list = if rest.is_empty() {
        last.to_string()
    } else {
        format!("{} and {last}", rest.join(", "))
    };
    let mut chars = list.chars();
    let first = chars.next()?.to_uppercase().collect::<String>();
    // One name can be a plural itself ("Wi-Fi drop reasons", "path
    // traces"); every name that is ends in an s, and no singular one does.
    let verb = if words.len() == 1 && !last.ends_with('s') {
        "is"
    } else {
        "are"
    };
    Some(format!(
        "{first}{} {verb} on, as in Nexthop.",
        chars.as_str()
    ))
}

/// The document from what the store keeps (`None`: no history yet, so no
/// choice and nothing served).
pub fn doc(store: Option<&Store>, here: Here, enrolled: bool, v: u32) -> Doc {
    let choices = store.map(choices).unwrap_or_default();
    let served = store.map(served_in).unwrap_or_default();
    let mut nexthop_on = Vec::new();
    let modules = MANIFESTS
        .iter()
        .map(|m| {
            let d = decide(
                m,
                here,
                Inputs {
                    choice: choices.get(m.name).copied().unwrap_or_default(),
                    sink_on: served.contains(&m.name),
                    server: here.server,
                    enrolled,
                },
            );
            if d.by == Some(By::Nexthop) {
                nexthop_on.push(m.name);
            }
            Entry {
                name: m.name.into(),
                title: m.title.into(),
                version: m.version(),
                state: d.state,
                why: m.availability(here).err(),
                by: d.by,
                class: m.class,
                local: m.local,
                upload: m.upload,
                cost: m.cost.into(),
                consent: m.consent(),
            }
        })
        .collect();
    let meta_time = |key: String| {
        store
            .and_then(|s| s.meta_get(&key).ok().flatten())
            .and_then(|v| v.parse::<i64>().ok())
    };
    let defaults = meta_time(defaults_key()).map(|at| {
        let told = meta_time(told_key()).is_some() || nexthop_on.is_empty();
        Defaults {
            by: "nexthop".into(),
            at: Some(at),
            told,
            line: if told { None } else { told_line(&nexthop_on) },
        }
    });
    Doc {
        v,
        modules,
        defaults,
    }
}

// ------------------------------------------------------------ the panel's files

/// The panel's request: written whole by the panel, claimed by renaming
/// and removed at once by the agent, which answers in [`RESULT_FILE`].
pub const REQUEST_FILE: &str = "modules-request.json";
pub const RESULT_FILE: &str = "modules-result.json";
/// A request this old is never honoured: a panel that closed must not
/// switch a module whenever the agent next starts.
pub const REQUEST_MAX_AGE_S: i64 = 120;

/// The panel's request: one module on or off, or the told-once line seen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub at: i64,
    /// A module and the person's answer for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    /// `nexthop`: the person saw what the plugin turned on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub told: Option<String>,
}

/// The agent's answer, carrying the request's id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub id: String,
    pub at: i64,
    pub ok: bool,
    /// What the person is told when it was not kept; empty otherwise.
    #[serde(default)]
    pub message: String,
}

/// The panel's side: ask for `name` on or off.
pub fn write_choice(dir: &Path, name: &str, on: bool, now: i64) -> io::Result<Request> {
    write(
        dir,
        Request {
            id: new_id(),
            at: now,
            name: Some(name.chars().take(32).collect()),
            on: Some(on),
            told: None,
        },
    )
}

/// The panel's side: the told-once line was dismissed.
pub fn write_told(dir: &Path, now: i64) -> io::Result<Request> {
    write(
        dir,
        Request {
            id: new_id(),
            at: now,
            name: None,
            on: None,
            told: Some("nexthop".into()),
        },
    )
}

fn write(dir: &Path, req: Request) -> io::Result<Request> {
    let body = serde_json::to_vec(&req).map_err(io::Error::other)?;
    crate::atomic::write(
        &dir.join(REQUEST_FILE),
        &body,
        crate::atomic::Claim::Replace,
    )?;
    Ok(req)
}

/// The panel's side, when nothing took the request in time (no agent
/// running): remove it if it is still ours, so it is not acted on later.
/// `true` means withdrawn, so nothing will happen.
pub fn withdraw(dir: &Path, id: &str) -> bool {
    let path = dir.join(REQUEST_FILE);
    match read_json::<Request>(&path) {
        Some(r) if r.id == id => fs::remove_file(path).is_ok(),
        _ => false,
    }
}

/// What [`take`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Taken {
    Nothing,
    Request(Request),
    /// Something was there and was removed without being honoured.
    Discarded(String),
}

/// The agent's side: a `stat` when there is nothing; otherwise claimed by
/// renaming, read and removed.
pub fn take(dir: &Path, now: i64) -> Taken {
    let path = dir.join(REQUEST_FILE);
    if fs::symlink_metadata(&path).is_err() {
        return Taken::Nothing;
    }
    let claimed = dir.join(format!("{REQUEST_FILE}.{}.taken", std::process::id()));
    if fs::rename(&path, &claimed).is_err() {
        return Taken::Nothing;
    }
    let read: Option<Request> = read_json(&claimed);
    let _ = fs::remove_file(&claimed);
    match read {
        None => Taken::Discarded("not a modules request".into()),
        Some(r) if r.id.is_empty() || r.id.len() > 64 => {
            Taken::Discarded("a modules request with no usable id".into())
        }
        Some(r) if (now - r.at).abs() > REQUEST_MAX_AGE_S => Taken::Discarded(format!(
            "a modules request {} s from now; not honoured",
            now - r.at
        )),
        Some(r) => Taken::Request(r),
    }
}

/// Act on a request: the store written, the answer to write back.
pub fn answer(store: &Store, here: Here, req: &Request, now: i64) -> Outcome {
    let result = match (&req.name, req.on, req.told.as_deref()) {
        (Some(name), Some(on), None) => {
            set_choice(store, here, name, on).map_err(|e| e.to_string())
        }
        (None, None, Some("nexthop")) => told_nexthop(store, now),
        _ => Err("the request asked for nothing this agent does".into()),
    };
    Outcome {
        id: req.id.clone(),
        at: now,
        ok: result.is_ok(),
        message: result.err().unwrap_or_default(),
    }
}

pub fn write_outcome(dir: &Path, outcome: &Outcome) -> io::Result<()> {
    let body = serde_json::to_vec(outcome).map_err(io::Error::other)?;
    crate::atomic::write(&dir.join(RESULT_FILE), &body, crate::atomic::Claim::Replace)
}

pub fn read_outcome(dir: &Path) -> Option<Outcome> {
    read_json(&dir.join(RESULT_FILE))
}

#[cfg(test)]
mod tests;
