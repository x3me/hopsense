//! Updates that install themselves (`design/updates.md`).
//!
//! The sink says *when*: `auto` (on this machine's own schedule) or `now`
//! (an owner or operator asked). It never says *what*: the release is the
//! newest one this sink offers the platform, and the updater that installs
//! it verifies it against the key compiled into this build, as it always
//! has. What this module decides is only whether this tick is the moment.
//!
//! The rules, in the order `decide` applies them:
//!
//! 1. Nothing is installed that is not strictly newer than what runs.
//! 2. A `now` request is acted on once. A request left in place on every
//!    response would otherwise reinstall on every upload.
//! 3. The person at the machine can turn updates off, and wins: a `now`
//!    is refused, and said so, rather than ignored in silence.
//! 4. A build that cannot install unattended does nothing; the sink already
//!    knows, from `can_update`, and does not offer the button.
//! 5. `auto` waits a delay of this machine's own, zero to six hours after
//!    the release was first seen, so a bad release does not reach every
//!    machine in the same minute. A failed automatic attempt is tried
//!    again after an hour, twice, and after that once a day.
//! 6. Never during a content check: that minute is a measurement.
//! 7. `auto` only once the machine has been awake for a while. A laptop
//!    asleep overnight wakes for a minute at a time to check mail, and a
//!    download started in one of those wakes is cut when it sleeps again
//!    (a MacBook Air, 2026-09-23: "Connection reset by peer" at 02:25, the
//!    machine away two seconds later, and no second try for a day).
//!
//! Pure except for `State::load`/`save` and the result file, so the tests
//! drive every rule on every platform.

use std::path::Path;

use hopsense_core::store::Store;
use hopsense_core::wire::InstallDirective;
use serde::{Deserialize, Serialize};

use crate::version::compare_versions;

/// Where the decision's memory lives between restarts.
pub const META_STATE: &str = "auto_update_state";
/// The person's own switch: `"off"` turns every unattended install off.
pub const META_ALLOWED: &str = "updates_allowed";
/// What the updater leaves behind for the agent that follows it.
pub const RESULT_FILE: &str = "update-result.json";
/// The longest `auto` waits after a release is first seen.
pub const AUTO_DELAY_MAX_S: i64 = 6 * 3600;
/// How long a failed automatic attempt is left before the next, once the
/// quick retries are spent.
pub const RETRY_AFTER_S: i64 = 24 * 3600;
/// The first retries of a version come sooner: most failures are a
/// download cut short, which an hour later simply works.
pub const RETRY_SOON_S: i64 = 3600;
/// Attempts of one version before retries slow to `RETRY_AFTER_S`: the
/// first try and two retries an hour apart, then once a day, so an update
/// that cannot work does not download every hour.
pub const RETRY_SOON_ATTEMPTS: u32 = 3;
/// How long the machine must have been awake without a break before `auto`
/// starts: longer than the minute-long wakes of a sleeping laptop, short
/// enough that a machine in use is updated the same session.
pub const AWAKE_BEFORE_AUTO_S: i64 = 10 * 60;
/// The event kind every attempt is reported as.
pub const EVENT_KIND: &str = "agent-update";

/// What the envelope says this agent can do with an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    Unattended,
    Notify,
    Off,
}

impl Capability {
    pub fn wire(self) -> &'static str {
        match self {
            Capability::Unattended => "unattended",
            Capability::Notify => "notify",
            Capability::Off => "off",
        }
    }
}

/// `capable`: an official signed build with its updater, enrolled over
/// HTTPS. `allowed`: the person has not turned updates off. Off is said even
/// on a build that could only notify, because it is the person's answer.
pub fn capability(capable: bool, allowed: bool) -> Capability {
    match (capable, allowed) {
        (_, false) => Capability::Off,
        (true, true) => Capability::Unattended,
        (false, true) => Capability::Notify,
    }
}

/// Whether the person allows unattended updates. Anything but `off` is yes:
/// the default is on (decision 1), and an unreadable value is not a no.
pub fn allowed(store: &Store) -> bool {
    !matches!(store.meta_get(META_ALLOWED), Ok(Some(v)) if v == "off")
}

pub fn set_allowed(store: &Store, on: bool) -> Result<(), String> {
    store
        .meta_set(META_ALLOWED, if on { "on" } else { "off" })
        .map_err(|e| e.to_string())
}

/// The decision's memory.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The newest version offered, and when it was first seen offered.
    #[serde(default)]
    pub seen: Option<(String, i64)>,
    /// The last version this machine tried to install, and when.
    #[serde(default)]
    pub attempted: Option<(String, i64)>,
    /// How many times in a row `attempted`'s version has been tried; a
    /// state from before 2026-09-23 reads zero.
    #[serde(default)]
    pub attempts: u32,
    /// The `now` request (its `requested_at`) already acted on.
    #[serde(default)]
    pub handled_request: Option<i64>,
}

impl State {
    fn note_attempt(&mut self, version: &str, now: i64) {
        let again = self.attempted.as_ref().is_some_and(|(v, _)| v == version);
        self.attempts = if again { self.attempts + 1 } else { 1 };
        self.attempted = Some((version.to_string(), now));
    }

    pub fn load(store: &Store) -> State {
        store
            .meta_get(META_STATE)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, store: &Store) {
        if let Ok(json) = serde_json::to_string(self)
            && let Err(e) = store.meta_set(META_STATE, &json)
        {
            log::warn!("update: could not keep the update state: {e}");
        }
    }
}

/// Everything one decision reads.
#[derive(Clone, Copy, Debug)]
pub struct Facts<'a> {
    pub capable: bool,
    pub allowed: bool,
    /// The version this agent is.
    pub running: &'a str,
    /// The newest release the sink offers this platform, if it said.
    pub offered: Option<&'a str>,
    pub directive: Option<&'a InstallDirective>,
    pub device_id: &'a str,
    pub now: i64,
    /// A content check is in flight.
    pub busy: bool,
    /// Seconds since the machine last came back from being away (asleep,
    /// or the agent not running): how long it has been continuously awake.
    pub awake_for: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Wait,
    Install { version: String, requested: bool },
    Refuse { version: String },
}

/// This machine's own delay: stable across restarts, spread across a fleet.
/// FNV-1a of the device id, so two machines enrolled a second apart do not
/// wait the same time.
pub fn delay_for(device_id: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in device_id.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h % (AUTO_DELAY_MAX_S as u64 + 1)) as i64
}

/// Where this install's seed is kept: an agent with no account has no
/// device id to spread its updates by (`design/updates.md`, "An agent with
/// no account"). Never sent anywhere, and kept when a leave forgets the
/// enrolment, so the spread of a machine does not move.
pub const META_SEED: &str = "update_seed";
/// The longest an agent with no account adds to the six-hourly check, so
/// the installs that started in one minute do not all ask in one minute.
pub const CHECK_OFFSET_MAX_S: i64 = 3600;

/// This install's seed: sixteen random hex digits, made once and kept in
/// the store. One that is not sixteen hex digits is made again.
pub fn seed(store: &Store) -> String {
    if let Ok(Some(s)) = store.meta_get(META_SEED)
        && s.len() == 16
        && s.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return s;
    }
    let s = hopsense_core::leave::new_id();
    if let Err(e) = store.meta_set(META_SEED, &s) {
        log::warn!("update: could not keep the update seed: {e}");
    }
    s
}

/// What an agent with no account is told to do with a newer release: no
/// sink says when, so decision 1's default, `auto`, on its own schedule.
/// There is no `now`: nobody can press *Update now* for it.
pub fn no_account_directive() -> InstallDirective {
    InstallDirective {
        mode: "auto".into(),
        requested_at: None,
    }
}

/// The offset an agent with no account adds to its six-hourly check, zero
/// to [`CHECK_OFFSET_MAX_S`], from its seed. Its own hash, not
/// [`delay_for`]'s, so the two spreads are not one.
pub fn check_offset_for(seed: &str) -> i64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in "check:".bytes().chain(seed.bytes()) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    (h % (CHECK_OFFSET_MAX_S as u64 + 1)) as i64
}

/// Where this agent asks for its updates: the sink it is enrolled with,
/// and with no account the brand's update origin (`brand_updates`, the
/// brand pack's `updates`); none for a brand without one. An enrolled
/// agent never asks the brand's origin.
pub fn origin_for<'a>(
    enrolled: bool,
    sink: Option<&'a str>,
    brand_updates: Option<&'a str>,
) -> Option<&'a str> {
    if enrolled { sink } else { brand_updates }
}

/// Whether now is the moment, and the state it leaves behind.
pub fn decide(f: &Facts, state: &mut State) -> Decision {
    let Some(offered) = f.offered else {
        return Decision::Wait;
    };
    if compare_versions(offered, f.running) != std::cmp::Ordering::Greater {
        return Decision::Wait;
    }
    if state.seen.as_ref().is_none_or(|(v, _)| v != offered) {
        state.seen = Some((offered.to_string(), f.now));
    }
    let Some(directive) = f.directive else {
        return Decision::Wait;
    };
    match directive.mode.as_str() {
        "now" => {
            let request = directive.requested_at;
            if request.is_some() && state.handled_request == request {
                return Decision::Wait;
            }
            if !f.allowed {
                state.handled_request = request;
                return Decision::Refuse {
                    version: offered.to_string(),
                };
            }
            if !f.capable {
                state.handled_request = request;
                return Decision::Wait;
            }
            if f.busy {
                return Decision::Wait;
            }
            state.handled_request = request;
            state.note_attempt(offered, f.now);
            Decision::Install {
                version: offered.to_string(),
                requested: true,
            }
        }
        "auto" => {
            if !f.allowed || !f.capable || f.busy || f.awake_for < AWAKE_BEFORE_AUTO_S {
                return Decision::Wait;
            }
            let first_seen = state.seen.as_ref().map_or(f.now, |(_, at)| *at);
            if f.now < first_seen + delay_for(f.device_id) {
                return Decision::Wait;
            }
            if let Some((v, at)) = &state.attempted
                && v == offered
            {
                let after = if state.attempts < RETRY_SOON_ATTEMPTS {
                    RETRY_SOON_S
                } else {
                    RETRY_AFTER_S
                };
                if f.now - at < after {
                    return Decision::Wait;
                }
            }
            state.note_attempt(offered, f.now);
            Decision::Install {
                version: offered.to_string(),
                requested: false,
            }
        }
        _ => Decision::Wait,
    }
}

/// What the updater left for the agent after it: one file, written whole.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub version: String,
    /// `installed`, `failed`, or `current` (nothing newer was there).
    pub outcome: String,
    #[serde(default)]
    pub message: Option<String>,
    pub ts: i64,
    /// `unattended` (the agent's own run) or `attended` (a person at the
    /// machine, through the menu); absent from a helper older than
    /// 2026-09-19. The event says it, so the sink can tell the two apart.
    #[serde(default)]
    pub mode: Option<String>,
}

/// The words the event adds for the mode, after the version.
fn mode_words(o: &Outcome) -> &'static str {
    match o.mode.as_deref() {
        Some("unattended") => " unattended",
        Some("attended") => " by hand",
        _ => "",
    }
}

/// The sentence the macOS helper leaves when it swapped the app, started
/// it, and gave up waiting before the new agent reported healthy
/// (`updater/src/macos.rs`, `wait_running`): written only after the swap
/// succeeded, so the agent that reads it is the very app it names. The
/// helper spells the same words; a test below holds the two together.
pub const INSTALLED_BUT_UNHEARD: &str = "The app was installed, but measurement did not restart";

/// The prefix of the helper's staging directories beside the app
/// (`updater/src/macos.rs`): `.hopsense-update-XXXXXX`, holding
/// `previous.app` until the replacement is known to be healthy.
pub const RECOVERY_PREFIX: &str = ".hopsense-update-";

/// An outcome, read by the agent that now runs. A helper that swapped the
/// app, started it and gave up before it reported healthy left `failed` —
/// but the agent reading the file is that very app, running: the install
/// happened, whatever the helper saw (another MacBook Air, 2026-09-20: the sink was
/// told "failed unknown by hand" by the version it had installed, a result
/// wrong in direction). Such a `failed` is `installed`, the running
/// version, the same mode, and the note says how long after the helper
/// gave up this agent was found running — seconds mean the helper's
/// patience ran out, minutes mean a person started it.
///
/// The marker is one sentence of the helper's; it has others that end in
/// "failed" after the swap (starting the new app failed). So the rule is
/// also read from the versions alone: a `failed` naming the very version
/// that reads it was installed, since the helper only installs a version
/// newer than the app it replaces, and the app now running is that
/// version. The helper's words stay as the note. A `failed` naming another
/// version, or none, is the failure it says. The second value says whether
/// the outcome was rewritten.
pub fn reconcile(o: Outcome, running: &str, now: i64) -> (Outcome, bool) {
    if o.outcome != "failed" {
        return (o, false);
    }
    let unheard = o
        .message
        .as_deref()
        .is_some_and(|m| m.contains(INSTALLED_BUT_UNHEARD));
    if !unheard {
        if o.version.is_empty() || o.version != running {
            return (o, false);
        }
        let o = Outcome {
            outcome: "installed".into(),
            ..o
        };
        return (o, true);
    }
    let later = (now - o.ts).max(0);
    let saw = o.message.as_deref().and_then(helper_saw);
    let o = Outcome {
        version: running.to_string(),
        outcome: "installed".into(),
        message: Some(match saw {
            Some(saw) => format!(
                "the helper did not see it start ({saw}); it was running {later} s after giving up"
            ),
            None => {
                format!("the helper did not see it start; it was running {later} s after giving up")
            }
        }),
        ..o
    };
    (o, true)
}

/// What the helper saw before it gave up, from its sentence: the clause
/// after `INSTALLED_BUT_UNHEARD … within N s; ` up to its full stop — the
/// new agent starting but never healthy, ending as it started, or
/// launchd's account of the job. The correction to `installed` used to
/// replace the whole sentence, and with it the one fact that says why the
/// wait ran out (a MacBook Air, 2026-09-23). None from a helper that did
/// not say.
fn helper_saw(message: &str) -> Option<&str> {
    let after = &message[message.find(INSTALLED_BUT_UNHEARD)? + INSTALLED_BUT_UNHEARD.len()..];
    let clause = after.split_once("; ")?.1;
    let clause = clause.split_once(". ").map_or(clause, |(c, _)| c);
    let clause = clause.trim_end_matches('.').trim();
    (!clause.is_empty()).then_some(clause)
}

/// Remove the helper's recovery directories in `parent`, the directory
/// the app is in. Only a directory with the helper's prefix whose every
/// entry is an app bundle carrying `bundle_id` — the previous version of
/// this very app, or a candidate a failed run left staged — goes; anything
/// else stays. What each entry is, is read from the entry itself and never
/// through a link: a link is not ours to judge, and neither is what it
/// points at. Returns how many were removed.
pub fn sweep_recovery(parent: &Path, bundle_id: &str) -> usize {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return 0;
    };
    let mut swept = 0;
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(RECOVERY_PREFIX))
            && entry.file_type().is_ok_and(|t| t.is_dir());
        let path = entry.path();
        if ours && only_our_bundles(&path, bundle_id) && std::fs::remove_dir_all(&path).is_ok() {
            swept += 1;
        }
    }
    swept
}

/// Every entry of `stage` is a `.app` directory whose `Info.plist` names
/// `bundle_id`, and there is at least one. Neither the app nor its
/// `Contents` may be a link.
fn only_our_bundles(stage: &Path, bundle_id: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(stage) else {
        return false;
    };
    let mut any = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let app = entry.file_type().is_ok_and(|t| t.is_dir())
            && path.extension().is_some_and(|e| e == "app");
        let contents = path.join("Contents");
        let real = app && std::fs::symlink_metadata(&contents).is_ok_and(|m| m.is_dir());
        if !real {
            return false;
        }
        let id = read_small(&contents.join("Info.plist"), 64 * 1024)
            .and_then(|plist| plist_string(&plist, "CFBundleIdentifier"));
        if id.as_deref() != Some(bundle_id) {
            return false;
        }
        any = true;
    }
    any
}

/// The helper's lock in the state folder, `flock`ed for the whole of its
/// run (`updater/src/macos.rs`, `update`): from before it stages anything
/// until the agent it started reports healthy or it stops waiting.
pub const UPDATE_LOCK: &str = "update.lock";

/// Run `f` only while no helper is running, holding the helper's lock
/// meanwhile so none can start: `None` while a helper holds it, or when
/// it is not a plain file this can open. The lock is opened as the helper
/// opens it (never through a link, created if missing, owner-only).
pub fn while_no_update<T>(state_dir: &Path, f: impl FnOnce() -> T) -> Option<T> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = options.open(state_dir.join(UPDATE_LOCK)).ok()?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return None;
    }
    let mut lock = fd_lock::RwLock::new(file);
    let _held = lock.try_write().ok()?;
    Some(f())
}

/// Whether `parent` holds anything with the helper's prefix: the one
/// directory listing a start costs when there is nothing to sweep.
fn has_recovery(parent: &Path) -> bool {
    std::fs::read_dir(parent).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(RECOVERY_PREFIX))
        })
    })
}

/// The recovery sweep beside `bundle`, the app this agent runs from: its
/// identifier from its own `Info.plist`, its parent the directory the
/// helper stages in, and only while no update is in progress
/// (`while_no_update`). A helper that is waiting for this very agent to
/// report healthy still holds its lock, so a start it made sweeps nothing,
/// and the result it then leaves is read, and swept after, once it has
/// let go. Nothing beyond one listing when there is nothing to sweep.
pub fn sweep_beside(bundle: &Path, state_dir: &Path) -> usize {
    let Some(parent) = bundle.parent() else {
        return 0;
    };
    if !has_recovery(parent) {
        return 0;
    }
    let Some(id) = read_small(&bundle.join("Contents/Info.plist"), 64 * 1024)
        .and_then(|plist| plist_string(&plist, "CFBundleIdentifier"))
    else {
        return 0;
    };
    while_no_update(state_dir, || sweep_recovery(parent, &id)).unwrap_or(0)
}

/// The recovery sweep for the app this agent runs from: the bundle three
/// levels above the executable. Nothing when the agent does not run from
/// an app bundle, and nothing at all, not even a look, off macOS, where
/// no helper stages beside an app.
pub fn sweep_beside_running_app(state_dir: &Path) -> usize {
    if !cfg!(target_os = "macos") {
        return 0;
    }
    let Ok(exe) = std::env::current_exe() else {
        return 0;
    };
    let Some(bundle) = exe
        .ancestors()
        .nth(3)
        .filter(|b| b.extension().is_some_and(|e| e == "app"))
    else {
        return 0;
    };
    sweep_beside(bundle, state_dir)
}

/// The `<string>` that follows `<key>{key}</key>` in a plist's XML, with
/// whitespace between them allowed; nothing for any other shape. Enough
/// for `CFBundleIdentifier` in a plist we wrote ourselves.
pub fn plist_string(plist: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let at = plist.find(&needle)? + needle.len();
    let value = plist[at..].trim_start().strip_prefix("<string>")?;
    let end = value.find("</string>")?;
    Some(value[..end].to_string())
}

/// A small file as text, or nothing when it is missing, not a regular
/// file (judged on the opened file, which is never a link and never
/// waited on: a FIFO would hold the open for ever), larger than `cap` or
/// not UTF-8.
fn read_small(path: &Path, cap: usize) -> Option<String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let mut file = options.open(path).ok()?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return None;
    }
    match hopsense_core::wire::read_capped(&mut file, cap) {
        Ok((bytes, false)) => String::from_utf8(bytes).ok(),
        _ => None,
    }
}

/// Leave an outcome for the agent that follows: written whole, replacing
/// any earlier one (the Linux installer; the macOS helper writes its own).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn write_result(state_dir: &Path, o: &Outcome) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(o).map_err(std::io::Error::other)?;
    hopsense_core::atomic::write(
        &state_dir.join(RESULT_FILE),
        &bytes,
        hopsense_core::atomic::Claim::Replace,
    )
}

/// The result file, read once and removed. A file that does not parse is
/// removed too: it would otherwise be read on every tick for ever.
pub fn take_result(state_dir: &Path) -> Option<Outcome> {
    let path = state_dir.join(RESULT_FILE);
    let mut file = std::fs::File::open(&path).ok()?;
    let read = hopsense_core::wire::read_capped(&mut file, 16 * 1024);
    drop(file);
    let _ = std::fs::remove_file(&path);
    match read {
        Ok((bytes, false)) => serde_json::from_slice(&bytes).ok(),
        _ => None,
    }
}

/// The notice on the machine after an install, `(summary, body)`: only for
/// an install this very agent is the result of. A failure is not a notice:
/// an automatic attempt nobody asked for is retried an hour later, and the
/// device page says what went wrong.
pub fn installed_notice(o: &Outcome, running: &str, brand: &str) -> Option<(String, String)> {
    (o.outcome == "installed" && o.version == running).then(|| {
        (
            format!("Updated to {running}"),
            format!("{brand} installed the new version and is measuring again."),
        )
    })
}

/// The notice for an install the person asked for that failed while this
/// agent kept running, `(summary, body)`.
pub fn unfinished_notice(brand: &str, running: &str) -> (String, String) {
    (
        format!("{brand} update did not finish"),
        format!("{brand} is still running {running} and measuring. It will try again later."),
    )
}

/// The notice for a "Check for updates" the sink answered with nothing
/// newer, `(summary, body)`: the helper's own words for the same answer
/// (`updater/src/macos.rs`), from when the click opened its window. With
/// no account there is no provider to name (2026-12-24).
pub fn current_notice(provider: bool) -> (String, String) {
    (
        "You\u{2019}re up to date".into(),
        if provider {
            "Your provider has no newer macOS update available."
        } else {
            "No newer version is available."
        }
        .into(),
    )
}

/// What a terminal's `hopsense-agent update` is told when the service was
/// asked and did not answer.
pub const ASKED_NO_ANSWER: &str = "The service did not answer.";

/// And when this computer is connected to no service: nobody to ask.
pub const ASKED_NOT_CONNECTED: &str = "This computer is not connected to a service.";

/// And when the service answered with nothing this computer can install
/// while refusing the version it runs.
pub const ASKED_NOTHING_OFFERED: &str = "The service has nothing to install on this computer.";

/// And on Linux for a copy that does not install its own updates: built
/// from source, or not started by the unit `autostart install` wrote.
#[cfg(target_os = "linux")]
pub const ASKED_NOT_SELF_UPDATING: &str =
    "This copy does not install its own updates. Run the install line again to update it.";

/// The event an outcome is reported as: its severity and its sentence.
/// `current` is not an event: nothing happened.
pub fn outcome_event(o: &Outcome) -> Option<(&'static str, String)> {
    match o.outcome.as_str() {
        "installed" => Some((
            "ok",
            bounded(format!(
                "installed {}{}{}",
                o.version,
                mode_words(o),
                o.message
                    .as_deref()
                    .map(|m| format!(": {m}"))
                    .unwrap_or_default()
            )),
        )),
        "failed" => Some((
            "warn",
            bounded(format!(
                "failed {}{}: {}",
                o.version,
                mode_words(o),
                o.message.as_deref().unwrap_or("no reason given")
            )),
        )),
        _ => None,
    }
}

/// An event's detail is at most 500 bytes on the wire, and a line over it
/// is rejected whole; an updater's error can carry a path and a chain of
/// causes. Cut on a character boundary, with an ellipsis that says so.
pub const MAX_DETAIL_BYTES: usize = 480;

fn bounded(mut detail: String) -> String {
    if detail.len() <= MAX_DETAIL_BYTES {
        return detail;
    }
    let mut cut = MAX_DETAIL_BYTES - '…'.len_utf8();
    while !detail.is_char_boundary(cut) {
        cut -= 1;
    }
    detail.truncate(cut);
    detail.push('…');
    detail
}

pub fn refused_event(version: &str) -> (&'static str, String) {
    (
        "info",
        format!("refused {version}: updates are turned off on this machine"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An agent with no account (2026-12-24): one seed for the life of the
    /// install, never re-rolled on a restart, and the check's offset within
    /// its bound and spread out.
    #[test]
    fn the_seed_of_an_agent_with_no_account_is_kept_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");
        let first = seed(&Store::open(&path).unwrap());
        assert_eq!(first.len(), 16);
        // A restart opens the same store again.
        assert_eq!(seed(&Store::open(&path).unwrap()), first);
        // A value that is not ours is replaced, once.
        let store = Store::open(&path).unwrap();
        store.meta_set(META_SEED, "not a seed").unwrap();
        let again = seed(&store);
        assert_ne!(again, "not a seed");
        assert_eq!(seed(&store), again);
        let other = seed(&Store::open_in_memory().unwrap());
        assert_ne!(other, again, "two installs, two seeds");
        let seeds: Vec<String> = (0..64).map(|i| format!("{i:016x}")).collect();
        let offsets: Vec<i64> = seeds.iter().map(|s| check_offset_for(s)).collect();
        assert!(offsets.iter().all(|o| (0..=CHECK_OFFSET_MAX_S).contains(o)));
        assert!(offsets.iter().any(|o| *o != offsets[0]), "spread out");
    }

    /// With no account the agent follows `auto`, decision 1: the same
    /// rules as an enrolled machine's, with the seed in place of the id.
    #[test]
    fn an_agent_with_no_account_installs_on_its_own_schedule() {
        let d = no_account_directive();
        assert_eq!(d.mode, "auto");
        assert_eq!(d.requested_at, None);
        let seed = "0123456789abcdef";
        let mut s = State::default();
        let f = |t: i64| Facts {
            device_id: seed,
            ..facts(Some(&d), t)
        };
        let at = 1000 + delay_for(seed);
        if delay_for(seed) > 0 {
            assert_eq!(decide(&f(1000), &mut s), Decision::Wait, "first seen");
            assert_eq!(decide(&f(at - 1), &mut s), Decision::Wait);
        }
        assert_eq!(
            decide(&f(at), &mut s),
            Decision::Install {
                version: "0.1.20".into(),
                requested: false
            }
        );
        let off = Facts {
            allowed: false,
            ..f(at + 10 * 86_400)
        };
        assert_eq!(decide(&off, &mut State::default()), Decision::Wait, "off");
    }

    #[test]
    fn the_origin_is_the_sink_when_enrolled_and_the_brands_otherwise() {
        let sink = Some("https://sink.example");
        let brand = Some("https://updates.example");
        assert_eq!(origin_for(true, sink, brand), sink);
        assert_eq!(origin_for(true, sink, None), sink);
        assert_eq!(origin_for(false, None, brand), brand);
        assert_eq!(origin_for(false, sink, brand), brand, "a left sink");
        assert_eq!(origin_for(false, None, None), None, "as before");
    }

    fn now(mode: &str, at: Option<i64>) -> InstallDirective {
        InstallDirective {
            mode: mode.into(),
            requested_at: at,
        }
    }

    fn facts<'a>(d: Option<&'a InstallDirective>, t: i64) -> Facts<'a> {
        Facts {
            capable: true,
            allowed: true,
            running: "0.1.19",
            offered: Some("0.1.20"),
            directive: d,
            device_id: "d_01M22A4H789RX7VNR1FGXRK4KE",
            now: t,
            busy: false,
            awake_for: AWAKE_BEFORE_AUTO_S,
        }
    }

    #[test]
    fn nothing_older_or_equal_is_ever_installed() {
        let d = now("now", Some(100));
        let mut s = State::default();
        for offered in ["0.1.19", "0.1.18", "v0.1.19", "garbage"] {
            let f = Facts {
                offered: Some(offered),
                ..facts(Some(&d), 1000)
            };
            assert_eq!(decide(&f, &mut s), Decision::Wait, "{offered}");
        }
        assert_eq!(
            s.handled_request, None,
            "a refused comparison acts on nothing"
        );
    }

    #[test]
    fn a_request_is_acted_on_once() {
        let d = now("now", Some(100));
        let mut s = State::default();
        assert_eq!(
            decide(&facts(Some(&d), 1000), &mut s),
            Decision::Install {
                version: "0.1.20".into(),
                requested: true
            }
        );
        assert_eq!(decide(&facts(Some(&d), 1060), &mut s), Decision::Wait);
        // A new press is a new request.
        let again = now("now", Some(200));
        assert!(matches!(
            decide(&facts(Some(&again), 1120), &mut s),
            Decision::Install { .. }
        ));
    }

    #[test]
    fn the_person_at_the_machine_wins_and_is_heard() {
        let d = now("now", Some(100));
        let mut s = State::default();
        let off = Facts {
            allowed: false,
            ..facts(Some(&d), 1000)
        };
        assert_eq!(
            decide(&off, &mut s),
            Decision::Refuse {
                version: "0.1.20".into()
            }
        );
        assert_eq!(
            decide(&off, &mut s),
            Decision::Wait,
            "said once, not every minute"
        );
        // Automatic never runs while off.
        let auto = now("auto", None);
        let off_auto = Facts {
            allowed: false,
            ..facts(Some(&auto), 1_000_000)
        };
        assert_eq!(decide(&off_auto, &mut State::default()), Decision::Wait);
        assert_eq!(capability(true, false), Capability::Off);
        assert_eq!(capability(false, false), Capability::Off);
    }

    #[test]
    fn a_build_that_cannot_install_does_nothing() {
        let d = now("now", Some(100));
        let mut s = State::default();
        let notify = Facts {
            capable: false,
            ..facts(Some(&d), 1000)
        };
        assert_eq!(decide(&notify, &mut s), Decision::Wait);
        assert_eq!(s.attempted, None);
        assert_eq!(capability(false, true), Capability::Notify);
        assert_eq!(capability(true, true).wire(), "unattended");
    }

    #[test]
    fn automatic_waits_its_own_delay_then_a_day_after_a_failure() {
        let auto = now("auto", None);
        let device = "d_01M22A4H789RX7VNR1FGXRK4KE";
        let delay = delay_for(device);
        assert!((0..=AUTO_DELAY_MAX_S).contains(&delay));
        let mut s = State::default();
        let t0 = 10_000;
        assert_eq!(decide(&facts(Some(&auto), t0), &mut s), Decision::Wait);
        if delay > 0 {
            assert_eq!(
                decide(&facts(Some(&auto), t0 + delay - 1), &mut s),
                Decision::Wait
            );
        }
        assert_eq!(
            decide(&facts(Some(&auto), t0 + delay), &mut s),
            Decision::Install {
                version: "0.1.20".into(),
                requested: false
            }
        );
        // It failed, or the machine restarted before it finished: an hour
        // later, twice, then once a day.
        let mut t = t0 + delay;
        for attempt in 2..=RETRY_SOON_ATTEMPTS {
            assert_eq!(
                decide(&facts(Some(&auto), t + RETRY_SOON_S - 1), &mut s),
                Decision::Wait
            );
            t += RETRY_SOON_S;
            assert!(matches!(
                decide(&facts(Some(&auto), t), &mut s),
                Decision::Install { .. }
            ));
            assert_eq!(s.attempts, attempt);
        }
        assert_eq!(
            decide(&facts(Some(&auto), t + RETRY_SOON_S), &mut s),
            Decision::Wait,
            "the quick retries are spent"
        );
        assert_eq!(
            decide(&facts(Some(&auto), t + RETRY_AFTER_S - 1), &mut s),
            Decision::Wait
        );
        assert!(matches!(
            decide(&facts(Some(&auto), t + RETRY_AFTER_S), &mut s),
            Decision::Install { .. }
        ));
    }

    /// A MacBook Air, 2026-09-23: asleep overnight, waking for a minute at a
    /// time, the update began in one of those wakes and the sleep cut its
    /// download. `auto` waits for a machine that has stayed awake; a
    /// person's `now` does not, because the person is there.
    #[test]
    fn automatic_waits_for_a_machine_that_stays_awake() {
        let auto = now("auto", None);
        let mut s = State::default();
        let late = 10_000 + AUTO_DELAY_MAX_S;
        let dark_wake = Facts {
            awake_for: 60,
            ..facts(Some(&auto), late)
        };
        assert_eq!(decide(&facts(Some(&auto), 10_000), &mut s), Decision::Wait);
        assert_eq!(decide(&dark_wake, &mut s), Decision::Wait);
        assert_eq!(s.attempted, None, "a wait is not an attempt");
        assert!(matches!(
            decide(&facts(Some(&auto), late + 60), &mut s),
            Decision::Install { .. }
        ));

        let asked = now("now", Some(100));
        let mut s = State::default();
        let just_woke = Facts {
            awake_for: 0,
            ..facts(Some(&asked), late)
        };
        assert!(matches!(
            decide(&just_woke, &mut s),
            Decision::Install { .. }
        ));
    }

    /// A newer version starts its own count.
    #[test]
    fn a_new_version_starts_its_attempts_afresh() {
        let mut s = State::default();
        s.note_attempt("0.1.31", 0);
        s.note_attempt("0.1.31", 3600);
        assert_eq!(s.attempts, 2);
        s.note_attempt("0.1.32", 7200);
        assert_eq!(s.attempts, 1);
        assert_eq!(s.attempted, Some(("0.1.32".into(), 7200)));
    }

    #[test]
    fn machines_are_spread_across_the_delay() {
        let delays: std::collections::HashSet<i64> = (0..50)
            .map(|i| delay_for(&format!("d_01M22A4H789RX7VNR1FGXRK{i:03}")))
            .collect();
        assert!(
            delays.len() > 40,
            "fifty machines, {} distinct delays",
            delays.len()
        );
    }

    #[test]
    fn never_during_a_content_check() {
        let d = now("now", Some(100));
        let mut s = State::default();
        let busy = Facts {
            busy: true,
            ..facts(Some(&d), 1000)
        };
        assert_eq!(decide(&busy, &mut s), Decision::Wait);
        assert_eq!(s.handled_request, None, "still owed once the check is done");
        assert!(matches!(
            decide(&facts(Some(&d), 1030), &mut s),
            Decision::Install { .. }
        ));
    }

    #[test]
    fn no_instruction_or_an_unknown_one_is_notify_only() {
        let mut s = State::default();
        assert_eq!(decide(&facts(None, 1000), &mut s), Decision::Wait);
        let odd = now("later", None);
        assert_eq!(decide(&facts(Some(&odd), 1000), &mut s), Decision::Wait);
        assert_eq!(
            s.seen,
            Some(("0.1.20".into(), 1000)),
            "the release is still noted as seen"
        );
    }

    #[test]
    fn an_outcome_is_said_as_an_event_and_nothing_is_not() {
        let o = |outcome: &str, message: Option<&str>| Outcome {
            version: "0.1.20".into(),
            outcome: outcome.into(),
            message: message.map(str::to_string),
            ts: 1,
            mode: None,
        };
        assert_eq!(
            outcome_event(&o("installed", None)),
            Some(("ok", "installed 0.1.20".into()))
        );
        // The mode, after the version, so the sink can tell an install the
        // agent made from one a person made (2026-09-19).
        let by = |mode: &str| Outcome {
            mode: Some(mode.into()),
            ..o("installed", None)
        };
        assert_eq!(
            outcome_event(&by("unattended")),
            Some(("ok", "installed 0.1.20 unattended".into()))
        );
        assert_eq!(
            outcome_event(&by("attended")),
            Some(("ok", "installed 0.1.20 by hand".into()))
        );
        assert_eq!(
            outcome_event(&o(
                "failed",
                Some("The update was signed by a different Apple developer.")
            )),
            Some((
                "warn",
                "failed 0.1.20: The update was signed by a different Apple developer.".into()
            ))
        );
        assert_eq!(outcome_event(&o("current", None)), None);
        let long = "é".repeat(400);
        let (_, detail) = outcome_event(&o("failed", Some(&long))).unwrap();
        assert!(detail.len() <= MAX_DETAIL_BYTES, "{}", detail.len());
        assert!(detail.ends_with('…'));
        assert_eq!(
            refused_event("0.1.20").1,
            "refused 0.1.20: updates are turned off on this machine"
        );
    }

    /// A helper that swapped the app and gave up waiting left "failed";
    /// the agent reading it is the app it installed (2026-09-20).
    #[test]
    fn a_failure_the_running_app_disproves_is_the_install_it_was() {
        let unheard = || Outcome {
            version: "unknown".into(),
            outcome: "failed".into(),
            message: Some(format!(
                "Recovery files: /Applications/.hopsense-update-q0XfmH: {INSTALLED_BUT_UNHEARD}. Open the app and check System Settings → General → Login Items."
            )),
            ts: 1_000_000,
            mode: Some("attended".into()),
        };
        let (o, rewritten) = reconcile(unheard(), "0.1.26", 1_000_029);
        assert!(rewritten);
        assert_eq!(o.version, "0.1.26");
        assert_eq!(o.outcome, "installed");
        assert_eq!(o.mode.as_deref(), Some("attended"));
        assert_eq!(
            outcome_event(&o),
            Some((
                "ok",
                "installed 0.1.26 by hand: the helper did not see it start; it was running 29 s after giving up".into()
            ))
        );
        // The version that ran the install says so once on the machine.
        assert!(installed_notice(&o, "0.1.26", "HopSense").is_some());
        // What the helper saw stays in the event.
        let said = Outcome {
            message: Some(format!(
                "{INSTALLED_BUT_UNHEARD} within 90 s; the new agent was starting but never reported healthy. If the menu icon does not appear in a minute, open the app."
            )),
            ..unheard()
        };
        let (o, _) = reconcile(said, "0.1.32", 1_000_161);
        assert_eq!(
            outcome_event(&o).unwrap().1,
            "installed 0.1.32 by hand: the helper did not see it start (the new agent was starting but never reported healthy); it was running 161 s after giving up"
        );
        let launchd = Outcome {
            message: Some(format!(
                "{INSTALLED_BUT_UNHEARD} within 90 s; launchd says state = not running, last exit code = 1. Open the app and check System Settings → General → Login Items."
            )),
            ..unheard()
        };
        let (o, _) = reconcile(launchd, "0.1.32", 1_000_010);
        assert!(
            o.message
                .as_deref()
                .unwrap()
                .contains("(launchd says state = not running, last exit code = 1)"),
            "{o:?}"
        );
        // A clock behind the helper's is not a negative delay.
        let (o, _) = reconcile(unheard(), "0.1.26", 999_000);
        assert!(o.message.unwrap().contains("running 0 s after"));
        // Any other failure, and any success, is left exactly as written.
        let other = Outcome {
            message: Some("The update was signed by a different Apple developer.".into()),
            ..unheard()
        };
        assert_eq!(
            reconcile(other.clone(), "0.1.26", 1_000_029),
            (other, false)
        );
        let fine = Outcome {
            outcome: "installed".into(),
            version: "0.1.26".into(),
            message: None,
            ..unheard()
        };
        assert_eq!(reconcile(fine.clone(), "0.1.26", 1_000_029), (fine, false));
    }

    /// The helper replaced the app and starting it failed: "failed" for
    /// the version that is now running, in words that are not the marker.
    /// The agent reading it is that version, so it was installed, whatever
    /// the helper said; the rule reads the versions, not the words.
    #[test]
    fn a_failure_naming_the_running_version_was_an_install() {
        let start_failed = || {
            Outcome {
            version: "0.1.78".into(),
            outcome: "failed".into(),
            message: Some(
                "Recovery files: /Applications/.hopsense-update-a1B2c3: The update is installed; open the app to resume measurement.: launchctl bootstrap failed".into(),
            ),
            ts: 1_000_000,
            mode: Some("attended".into()),
        }
        };
        let (o, rewritten) = reconcile(start_failed(), "0.1.78", 1_000_040);
        assert!(rewritten);
        assert_eq!(o.outcome, "installed");
        assert_eq!(o.version, "0.1.78");
        assert_eq!(o.mode.as_deref(), Some("attended"));
        assert_eq!(o.message, start_failed().message, "the helper's words kept");
        assert!(installed_notice(&o, "0.1.78", "HopSense").is_some());
        assert!(
            outcome_event(&o)
                .unwrap()
                .1
                .starts_with("installed 0.1.78 by hand: ")
        );

        // Read by another version (the previous app, still running), it is
        // the failure it says.
        assert_eq!(
            reconcile(start_failed(), "0.1.77", 1_000_040),
            (start_failed(), false)
        );
        // A result with no version, or an unknown one, is left as written.
        for version in ["", "unknown"] {
            let blank = Outcome {
                version: version.into(),
                message: Some("The update server returned 503 Service Unavailable.".into()),
                ..start_failed()
            };
            assert_eq!(
                reconcile(blank.clone(), "0.1.78", 1_000_040),
                (blank, false)
            );
        }
        // "current" and "installed" are never rewritten, whatever version.
        for outcome in ["current", "installed"] {
            let kept = Outcome {
                outcome: outcome.into(),
                ..start_failed()
            };
            assert_eq!(reconcile(kept.clone(), "0.1.78", 1_000_040), (kept, false));
        }
    }

    /// The helper's words and the agent's marker are one string in two
    /// crates; the helper's source is read here so they cannot drift.
    #[test]
    fn the_helper_spells_the_marker_the_agent_recognises() {
        let helper = include_str!("../../updater/src/macos.rs");
        assert!(
            helper.contains(&format!("\"{INSTALLED_BUT_UNHEARD}\"")),
            "updater/src/macos.rs no longer spells {INSTALLED_BUT_UNHEARD:?}"
        );
        assert!(helper.contains(&format!("\"{RECOVERY_PREFIX}\"")));
        assert!(helper.contains(&format!("join(\"{UPDATE_LOCK}\")")));
    }

    fn app(dir: &Path, name: &str, id: &str) {
        let contents = dir.join(name).join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            format!(
                "<plist><dict>\n  <key>CFBundleName</key>\n  <string>X</string>\n  <key>CFBundleIdentifier</key>\n  <string>{id}</string>\n</dict></plist>"
            ),
        )
        .unwrap();
    }

    /// Only a staging directory of the helper's, holding nothing but our
    /// own previous app, is removed.
    #[test]
    fn recovery_files_go_only_when_they_hold_our_previous_app() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path();
        let stage = |n: &str| parent.join(format!("{RECOVERY_PREFIX}{n}"));
        app(&stage("ours"), "previous.app", "io.hopsense.hopsense");
        app(&stage("theirs"), "previous.app", "other.example");
        app(&stage("mixed"), "previous.app", "io.hopsense.hopsense");
        std::fs::write(stage("mixed").join("notes.txt"), "keep me").unwrap();
        std::fs::create_dir_all(stage("empty")).unwrap();
        app(
            &parent.join("HopSense.app"),
            "Acme.app",
            "io.hopsense.hopsense",
        );
        std::fs::create_dir_all(parent.join("unrelated-dir")).unwrap();

        assert_eq!(sweep_recovery(parent, "io.hopsense.hopsense"), 1);
        assert!(!stage("ours").exists(), "ours went");
        for kept in ["theirs", "mixed", "empty"] {
            assert!(stage(kept).exists(), "{kept} stayed");
        }
        assert!(parent.join("HopSense.app").exists());
        assert!(parent.join("unrelated-dir").exists());
        assert_eq!(sweep_recovery(&parent.join("missing"), "x"), 0);
    }

    /// What the sweep reads and removes is decided on what is there, never
    /// through a link: a stage that is a link, or an app in it that is a
    /// link, is not ours to judge and stays, and so does what it points at.
    /// A plist that is not a regular file (a FIFO would hold `open` for
    /// ever, and with it the loop) is no plist.
    #[cfg(unix)]
    #[test]
    fn the_sweep_follows_no_link_and_opens_nothing_but_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Applications");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&parent).unwrap();
        app(
            &elsewhere.join("stage"),
            "previous.app",
            "io.hopsense.hopsense",
        );
        app(&elsewhere, "Acme.app", "io.hopsense.hopsense");
        let stage = |n: &str| parent.join(format!("{RECOVERY_PREFIX}{n}"));
        std::os::unix::fs::symlink(elsewhere.join("stage"), stage("linked")).unwrap();
        std::fs::create_dir_all(stage("app-link")).unwrap();
        std::os::unix::fs::symlink(
            elsewhere.join("Acme.app"),
            stage("app-link").join("previous.app"),
        )
        .unwrap();
        let fifo = stage("fifo").join("previous.app/Contents");
        std::fs::create_dir_all(&fifo).unwrap();
        let name =
            std::ffi::CString::new(fifo.join("Info.plist").as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid C string; mkfifo only creates a node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);

        let (tx, rx) = std::sync::mpsc::channel();
        let swept_in = parent.clone();
        std::thread::spawn(move || {
            let _ = tx.send(sweep_recovery(&swept_in, "io.hopsense.hopsense"));
        });
        let swept = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the sweep is still waiting on a FIFO");
        assert_eq!(swept, 0);
        for kept in ["linked", "app-link", "fifo"] {
            assert!(
                std::fs::symlink_metadata(stage(kept)).is_ok(),
                "{kept} stayed"
            );
        }
        assert!(
            elsewhere
                .join("stage/previous.app/Contents/Info.plist")
                .exists()
        );
        assert!(elsewhere.join("Acme.app/Contents/Info.plist").exists());
    }

    /// An app whose `Contents` is a link is not one to judge either.
    #[cfg(unix)]
    #[test]
    fn an_app_whose_contents_is_a_link_stays() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Applications");
        app(
            &dir.path().join("elsewhere"),
            "Acme.app",
            "io.hopsense.hopsense",
        );
        let stage = parent.join(format!("{RECOVERY_PREFIX}contents"));
        std::fs::create_dir_all(stage.join("previous.app")).unwrap();
        std::os::unix::fs::symlink(
            dir.path().join("elsewhere/Acme.app/Contents"),
            stage.join("previous.app/Contents"),
        )
        .unwrap();
        assert_eq!(sweep_recovery(&parent, "io.hopsense.hopsense"), 0);
        assert!(stage.exists());
    }

    /// The sweep at an agent's start: what any ending left goes, but never
    /// while a helper holds its lock (it is mid-install, or waiting for the
    /// very agent that is starting), and with nothing to sweep it opens
    /// nothing, not even the lock.
    #[test]
    fn the_sweep_beside_the_app_waits_for_no_update_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().join("Applications");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).unwrap();
        app(&parent, "HopSense.app", "io.hopsense.hopsense");
        let bundle = parent.join("HopSense.app");

        assert_eq!(sweep_beside(&bundle, &state), 0);
        assert!(
            !state.join(UPDATE_LOCK).exists(),
            "nothing to sweep opens nothing"
        );

        let stage = |n: &str| parent.join(format!("{RECOVERY_PREFIX}{n}"));
        app(&stage("previous"), "previous.app", "io.hopsense.hopsense");
        app(&stage("candidate"), "HopSense.app", "io.hopsense.hopsense");
        // A helper is running: it holds the lock on a file of its own.
        let helper = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(state.join(UPDATE_LOCK))
            .unwrap();
        let mut helper = fd_lock::RwLock::new(helper);
        let held = helper.try_write().unwrap();
        assert_eq!(sweep_beside(&bundle, &state), 0);
        assert!(stage("previous").exists() && stage("candidate").exists());
        drop(held);

        assert_eq!(sweep_beside(&bundle, &state), 2);
        assert!(!stage("previous").exists() && !stage("candidate").exists());
        assert!(bundle.join("Contents/Info.plist").exists(), "the app stays");
        // While it sweeps it holds the lock, so no helper starts meanwhile.
        let inside = while_no_update(&state, || {
            let mut other = fd_lock::RwLock::new(
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(state.join(UPDATE_LOCK))
                    .unwrap(),
            );
            other.try_write().is_err()
        });
        assert_eq!(inside, Some(true));
        // Off macOS nothing is looked at.
        if !cfg!(target_os = "macos") {
            assert_eq!(sweep_beside_running_app(&state), 0);
        }
    }

    /// A lock that is not a plain file is not one to take, and so is never
    /// a go-ahead.
    #[cfg(unix)]
    #[test]
    fn a_lock_that_is_a_link_or_a_fifo_is_no_go_ahead() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join(UPDATE_LOCK)).unwrap();
        assert_eq!(while_no_update(dir.path(), || ()), None);
        let fifo = tempfile::tempdir().unwrap();
        let name =
            std::ffi::CString::new(fifo.path().join(UPDATE_LOCK).as_os_str().as_encoded_bytes())
                .unwrap();
        // SAFETY: a valid C string; mkfifo only creates a node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert_eq!(while_no_update(fifo.path(), || ()), None);
    }

    #[test]
    fn a_plist_string_is_the_one_after_its_key() {
        let plist = "<dict>\n<key>CFBundleIdentifier</key>\n\t<string>io.hopsense.hopsense</string>\n<key>Other</key><integer>1</integer></dict>";
        assert_eq!(
            plist_string(plist, "CFBundleIdentifier").as_deref(),
            Some("io.hopsense.hopsense")
        );
        assert_eq!(plist_string(plist, "Other"), None, "not a string");
        assert_eq!(plist_string(plist, "Missing"), None);
        assert_eq!(plist_string("<key>K</key><string>unterminated", "K"), None);
    }

    proptest::proptest! {
        /// A parser over bytes never panics: every parser gets a property test
        /// over arbitrary input.
        #[test]
        fn plist_string_never_panics(plist in "[<>/a-zA-Z0-9 \\n]{0,120}", key in "[a-zA-Z]{0,8}") {
            let _ = plist_string(&plist, &key);
        }
    }

    #[test]
    fn the_result_file_is_read_once_and_a_bad_one_does_not_linger() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(RESULT_FILE),
            br#"{"version":"0.1.20","outcome":"installed","ts":5}"#,
        )
        .unwrap();
        assert_eq!(take_result(dir.path()).unwrap().outcome, "installed");
        assert_eq!(take_result(dir.path()), None);
        std::fs::write(dir.path().join(RESULT_FILE), b"not json").unwrap();
        assert_eq!(take_result(dir.path()), None);
        assert!(!dir.path().join(RESULT_FILE).exists());
    }

    #[test]
    fn updates_are_on_unless_the_person_said_off() {
        let store = Store::open_in_memory().unwrap();
        assert!(allowed(&store));
        set_allowed(&store, false).unwrap();
        assert!(!allowed(&store));
        set_allowed(&store, true).unwrap();
        assert!(allowed(&store));
    }
}
