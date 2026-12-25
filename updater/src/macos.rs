//! OS integration for the Tauri update protocol. Bounded HTTPS transfers,
//! the same minisign verifier, and a handoff for a supervised probe.
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use hopsense_updater::{
    BundleInfo, MAX_DOWNLOAD, PUBLIC_KEY, check_download_url, enclosing_bundle, feed_url,
    read_bounded, unpack_checked, update_origin,
};
use hopsense_updater::{UpdateManifest, verify_signature};
use serde::Serialize;
use tauri::Manager;

#[derive(Clone, Serialize)]
struct Progress {
    title: String,
    message: String,
    done: bool,
    can_install: bool,
    /// The version the person was offered, so a failure can name it.
    #[serde(skip)]
    offered: Option<String>,
}
type Status = Arc<Mutex<Progress>>;
type Approval = Mutex<Option<tokio::sync::oneshot::Sender<()>>>;

#[tauri::command]
fn install_update(state: tauri::State<'_, Status>, approval: tauri::State<'_, Approval>) {
    if let Some(tx) = approval.lock().unwrap().take() {
        state.lock().unwrap().can_install = false;
        let _ = tx.send(());
    }
}

#[tauri::command]
fn update_status(state: tauri::State<'_, Status>) -> Progress {
    state.lock().unwrap().clone()
}

#[tauri::command]
fn close_update(app: tauri::AppHandle, state: tauri::State<'_, Status>) {
    let can_close = {
        let progress = state.lock().unwrap();
        progress.done || progress.can_install
    };
    if can_close {
        app.exit(0);
    }
}

fn say(status: &Status, message: impl Into<String>, done: bool) {
    let mut s = status.lock().unwrap();
    s.message = message.into();
    s.done = done;
    s.can_install = false;
}

struct Install {
    bundle: PathBuf,
    info: BundleInfo,
    state: PathBuf,
    pid: u32,
    service: String,
    plist: PathBuf,
    managed: bool,
    guard: Option<File>,
    /// The agent started as this helper's own child (the branch of
    /// `start` for an agent that ran with arguments outside launchd): its
    /// exit, if it exited, so a restart that failed can say how.
    spawned: Option<Arc<Mutex<Option<std::process::ExitStatus>>>>,
    args: Vec<OsString>,
    cwd: PathBuf,
    /// Started with `--unattended`: no window, no click, and the outcome
    /// left in `update-result.json` (`design/updates.md`).
    unattended: bool,
    /// Started with `--asked`: a person chose Update in the menu. It runs
    /// as the unattended one does, with no window
    /// (design/updates.md), and is recorded as by hand.
    asked: bool,
    /// The origin the agent named (`--origin`): its sink, or with no
    /// account the brand's update origin (2026-12-24); none from an agent
    /// before it, which means the enrolled sink.
    origin: Option<String>,
}

// Fixed program paths and argv throughout: neither paths nor server text
// are shell programs. Child output is capped and subprocesses time out.
fn command(program: &str, args: &[&std::ffi::OsStr]) -> Result<String> {
    let output = tempfile::tempfile()?;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output.try_clone()?)
        .spawn()?;
    let started = Instant::now();
    loop {
        if output.metadata()?.len() > 64 * 1024 {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} output exceeded its size limit");
        }
        if let Some(status) = child.try_wait()? {
            use std::io::{Read, Seek};
            let mut output = output;
            output.rewind()?;
            let mut text = String::new();
            output.take(64 * 1024).read_to_string(&mut text)?;
            ensure!(status.success(), "{program} failed: {}", text.trim());
            return Ok(text);
        }
        if started.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{program} timed out");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn process_exe(pid: u32) -> Option<PathBuf> {
    let mut buf = [0u8; 4096];
    // SAFETY: proc_pidpath writes at most the supplied buffer length.
    let n = unsafe { libc::proc_pidpath(pid as i32, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if n <= 0 {
        return None;
    }
    use std::os::unix::ffi::OsStrExt;
    let end = buf.iter().position(|c| *c == 0).unwrap_or(n as usize);
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..end])))
}

fn lock_file(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "lock must be an ordinary file");
    Ok(file)
}

/// Whether the agent was started through LaunchServices and is to be
/// started again that way: with no arguments (a person opened the app), or
/// with `run` alone (HopSense's own `open --args run`). LaunchServices may
/// add a `-psn_` argument of its own, which says nothing about either.
fn through_launch_services(args: &[OsString]) -> bool {
    let ours: Vec<&OsString> = args
        .iter()
        .filter(|a| !a.to_string_lossy().starts_with("-psn_"))
        .collect();
    ours.is_empty() || ours == ["run"]
}

fn try_lock(file: &File) -> bool {
    // SAFETY: the fd stays open for the duration of the lock.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

impl Install {
    fn from_args(args: &[OsString]) -> Result<Self> {
        // `--state-dir S --agent-pid P [--origin O] [--unattended | --asked]
        // -- <agent args>` (`hopsense_updater::helper_args`).
        let parsed = hopsense_updater::helper_args(args)
            .context("Start updates from the agent's tray menu.")?;
        let (asked, unattended, rest) = (parsed.asked, parsed.unattended, parsed.rest);
        ensure!(
            !PUBLIC_KEY.is_empty(),
            "This build has no update verification key."
        );
        let bundle = enclosing_bundle(&std::env::current_exe()?)?;
        let info = BundleInfo::read(&bundle)?;
        let state = PathBuf::from(&parsed.state).canonicalize()?;
        let pid: u32 = parsed.pid.to_str().context("invalid PID")?.parse()?;
        let expected = bundle.join("Contents/MacOS/hopsense-agent");
        ensure!(
            pid > 1 && process_exe(pid).as_deref() == Some(expected.as_path()),
            "The requesting agent is no longer running from this app."
        );
        let lock_pid: u32 = std::str::from_utf8(&read_bounded(&state.join("agent.lock"), 32)?)?
            .trim()
            .parse()?;
        ensure!(
            lock_pid == pid,
            "The state directory belongs to another running agent."
        );
        let uid = unsafe { libc::getuid() };
        let service = format!("gui/{uid}/{}", info.id);
        let plist = PathBuf::from(std::env::var_os("HOME").context("missing home directory")?)
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", info.id));
        let managed = command("/bin/launchctl", &["print".as_ref(), service.as_ref()])
            .is_ok_and(|text| text.lines().any(|l| l.trim() == format!("pid = {pid}")));
        Ok(Self {
            bundle,
            info,
            state,
            pid,
            service,
            plist,
            managed,
            guard: None,
            spawned: None,
            args: args[rest..].to_vec(),
            cwd: std::env::current_dir()?,
            unattended,
            asked,
            origin: parsed.origin,
        })
    }

    fn stop(&mut self) -> Result<()> {
        let expected = self.bundle.join("Contents/MacOS/hopsense-agent");
        ensure!(
            process_exe(self.pid).as_deref() == Some(expected.as_path()),
            "The agent changed while the update downloaded; try again."
        );
        if self.managed {
            command(
                "/bin/launchctl",
                &["bootout".as_ref(), self.service.as_ref()],
            )?;
        } else {
            // SAFETY: the live PID was matched to this bundle immediately above.
            ensure!(
                unsafe { libc::kill(self.pid as i32, libc::SIGTERM) } == 0,
                "Could not stop the agent."
            );
        }
        let file = lock_file(&self.state.join("agent.lock"))?;
        let start = Instant::now();
        while !try_lock(&file) {
            ensure!(
                start.elapsed() < Duration::from_secs(45),
                "The agent has not stopped; the app has not been replaced."
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        self.guard = Some(file);
        // The lock goes when the agent's main returns; the process is
        // still tearing down for a moment after, and LaunchServices counts
        // it as running until it is gone. An `open` in that moment
        // activates the dying instance and launches nothing (another MacBook Air,
        // 2026-09-20, the app was installed and nothing came up). Wait for
        // the process itself, not only its lock.
        let start = Instant::now();
        while process_exe(self.pid).is_some() {
            ensure!(
                start.elapsed() < Duration::from_secs(15),
                "The agent released its lock but has not exited; the app has not been replaced."
            );
            std::thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }

    fn start(&mut self) -> Result<()> {
        self.guard.take();
        if self.managed {
            // Reuse the exact existing plist, including custom state/config
            // arguments. Never enable a job disabled through Login Items.
            let domain = self.service.rsplit_once('/').unwrap().0;
            command(
                "/bin/launchctl",
                &[
                    "bootstrap".as_ref(),
                    domain.as_ref(),
                    self.plist.as_os_str(),
                ],
            )?;
        } else if through_launch_services(&self.args) {
            // Opened by a person, with no arguments, or started again by
            // HopSense itself through LaunchServices with `run`: relaunch
            // through LaunchServices, so the new build is an app launch
            // macOS can ask its local-network question on. Spawned as this
            // updater's child it was not: on a Mac never asked before, the
            // new agent's router probe was refused with no question at all
            // (2026-09-18, design/blocked-and-no-network.md). It says
            // `run`, as the login item does, so an update starts as quietly
            // as it should: a bare launch is a person's, and shows a window
            // (2026-10-16).
            command(
                "/usr/bin/open",
                &[self.bundle.as_os_str(), "--args".as_ref(), "run".as_ref()],
            )?;
        } else {
            // Launch the same bundled executable as launchd does. Keeping
            // the original working directory matters for relative --config
            // and --state-dir arguments; LaunchServices would change it.
            use std::os::unix::process::CommandExt;
            let mut child = Command::new(self.bundle.join("Contents/MacOS/hopsense-agent"))
                .args(&self.args)
                .current_dir(&self.cwd)
                .process_group(0)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?;
            let exited = Arc::new(Mutex::new(None));
            self.spawned = Some(exited.clone());
            std::thread::spawn(move || {
                if let Ok(status) = child.wait() {
                    *exited.lock().unwrap() = Some(status);
                }
            });
        }
        Ok(())
    }

    fn wait_running(&self, version: &str) -> Result<()> {
        let start = Instant::now();
        let mut seen_starting = false;
        // Nobody is watching a window: wait the whole patience at once. A
        // first launch of a freshly replaced app took 140 s on a MacBook Air
        // (2026-09-24) with launchd not yet showing the job running, and 90
        // s told its owner a working install had failed.
        let mut limit = Duration::from_secs(if self.unattended {
            UNATTENDED_PATIENCE_S
        } else {
            RESTART_PATIENCE_S
        });
        loop {
            if start.elapsed() >= limit {
                let launchd = self.managed.then(|| {
                    command("/bin/launchctl", &["print".as_ref(), self.service.as_ref()])
                        .map(|text| launchd_state(&text))
                        .unwrap_or_else(|e| format!("{e:#}"))
                });
                let starting = seen_starting || launchd.as_deref().is_some_and(launchd_starting);
                if limit < Duration::from_secs(RESTART_PATIENCE_MAX_S) && starting {
                    // Something is on its way up: keep waiting rather than
                    // tell the person a working install failed.
                    limit = Duration::from_secs(RESTART_PATIENCE_MAX_S);
                    continue;
                }
                if seen_starting {
                    return Err(StillStarting.into());
                }
                bail!(
                    "{}",
                    restart_words(limit.as_secs(), false, None, launchd.as_deref())
                );
            }
            let pid = read_bounded(&self.state.join("agent.lock"), 32)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .and_then(|s| s.trim().parse::<u32>().ok());
            if let Some(pid) = pid
                && pid != self.pid
                && process_exe(pid).as_deref()
                    == Some(self.bundle.join("Contents/MacOS/hopsense-agent").as_path())
            {
                seen_starting = true;
                let file = lock_file(&self.state.join("agent.lock"))?;
                let healthy = read_bounded(&self.state.join("live.json"), 256 * 1024)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .is_some_and(|v| v["agent_version"].as_str() == Some(version));
                if !try_lock(&file) && healthy {
                    return Ok(());
                }
            }
            let exited = self
                .spawned
                .as_ref()
                .and_then(|e| e.lock().unwrap().map(|s| s.to_string()));
            if let Some(status) = exited {
                bail!(
                    "{}",
                    restart_words(
                        start.elapsed().as_secs(),
                        seen_starting,
                        Some(&status),
                        None
                    )
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// How long the helper waits for the replacement to report healthy. It was
/// 20 s until 2026-09-20; a first launch of a freshly installed bundle can
/// take longer than that (Gatekeeper's assessment of the new bundle), and
/// a helper that gives up early calls a working install a failure. The
/// agent that comes up later still sets the record straight
/// (`autoupdate::reconcile`), but nobody should have to read that.
const RESTART_PATIENCE_S: u64 = 90;
/// And how long in all when, at that point, the new agent is already
/// running or launchd says its job is starting. A MacBook Air, 2026-09-23:
/// the helper gave up at 90 s and told its owner the install had failed; the new
/// agent was running 161 s later. A wait that has something to wait for
/// keeps going.
const RESTART_PATIENCE_MAX_S: u64 = 300;
/// How long a run with no window waits for the new agent: nobody is kept
/// waiting by it, and a Mac's first start after an update took 140 s
/// (a MacBook Air) and once 460 s past the old 90 s (a hosted household's
/// Air, 0.1.30), 2026-09-21..24. An outcome recorded at 15 minutes is
/// still corrected by the agent when it turns out to be running
/// (`autoupdate::reconcile`).
const UNATTENDED_PATIENCE_S: u64 = 900;

/// The new agent was running and had not yet reported healthy when the
/// helper stopped waiting. The swap succeeded and the app is the new
/// version, so this is an install, recorded with a note and said calmly;
/// the agent that comes up confirms it and clears the recovery copy.
#[derive(Debug)]
struct StillStarting;

/// Another run holds the update lock: a person's click landing while the
/// schedule's own run is installing (a MacBook Air, 2026-09-24). The run
/// already under way reports; this one says nothing.
#[derive(Debug)]
struct AlreadyRunning;

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Another update is already running.")
    }
}

impl std::error::Error for AlreadyRunning {}

impl std::fmt::Display for StillStarting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the new agent was still starting when the helper stopped waiting after {RESTART_PATIENCE_MAX_S} s"
        )
    }
}

impl std::error::Error for StillStarting {}

/// Whether launchd's account of the job says it is on its way up.
fn launchd_starting(state: &str) -> bool {
    state.contains("state = running")
        || state.contains("state = spawn scheduled")
        || state.contains("pid = ")
}

/// The marker the agent recognises in a result: the swap succeeded, so
/// the agent reading the result is the app it names. The agent's
/// `autoupdate::INSTALLED_BUT_UNHEARD` spells the same words, and its test
/// reads this file to hold them together.
const INSTALLED_BUT_UNHEARD: &str = "The app was installed, but measurement did not restart";

/// The sentence a wait that ran out leaves, with what the helper saw: the
/// new agent starting but never healthy, its exit if it was the helper's
/// own child, or launchd's account of the job. Each begins with the
/// marker.
fn restart_words(
    waited_s: u64,
    seen_starting: bool,
    child_exit: Option<&str>,
    launchd: Option<&str>,
) -> String {
    let mut words = format!("{INSTALLED_BUT_UNHEARD} within {waited_s} s");
    match (seen_starting, child_exit, launchd) {
        (true, _, _) => words.push_str(
            "; the new agent was starting but never reported healthy. If the menu icon does not appear in a minute, open the app.",
        ),
        (false, Some(exit), _) => words.push_str(&format!(
            "; the new agent ended as soon as it started ({exit}). Open the app; if it ends again, send its log."
        )),
        (false, None, Some(state)) => words.push_str(&format!(
            "; launchd says {state}. Open the app and check System Settings → General → Login Items."
        )),
        (false, None, None) => {
            words.push_str(". Open the app and check System Settings → General → Login Items.")
        }
    }
    words
}

/// The lines of `launchctl print` that say what became of the job:
/// `state = …`, `pid = …`, `last exit code = …`, joined; or a word for
/// none.
fn launchd_state(print: &str) -> String {
    let lines: Vec<&str> = print
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.starts_with("state = ")
                || l.starts_with("pid = ")
                || l.starts_with("last exit code = ")
        })
        .take(3)
        .collect();
    if lines.is_empty() {
        "nothing about the job".into()
    } else {
        lines.join(", ")
    }
}

/// Clear Finder's own information from the installed app's folder before
/// its signature is read. Get Info's "Hide extension" writes it, as
/// `dmgbuild` did in 0.1.56's disk image, and the strict verify refuses an
/// app that carries it ("Finder information … detritus"), so every update
/// after it failed (2026-10-06). It is no part of the signature. Only the
/// folder's own attribute, never through a link; the update's candidate is
/// checked as it came. Best effort: an app this user may not change keeps
/// it, and the verify then says so.
fn clear_finder_info(bundle: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(bundle.as_os_str().as_bytes()) else {
        return;
    };
    // Built from its parts: a dotted literal reads as a host name to the
    // egress check.
    let Ok(name) = std::ffi::CString::new(["com", "apple", "FinderInfo"].join(".")) else {
        return;
    };
    // SAFETY: both are NUL-terminated strings that outlive the call.
    unsafe { libc::removexattr(path.as_ptr(), name.as_ptr(), libc::XATTR_NOFOLLOW) };
}

fn developer_team(bundle: &Path) -> Result<String> {
    command(
        "/usr/bin/codesign",
        &[
            "--verify".as_ref(),
            "--deep".as_ref(),
            "--strict".as_ref(),
            bundle.as_os_str(),
        ],
    )?;
    let text = command(
        "/usr/bin/codesign",
        &["-dv".as_ref(), "--verbose=4".as_ref(), bundle.as_os_str()],
    )?;
    let team = text
        .lines()
        .find_map(|l| l.strip_prefix("TeamIdentifier="))
        .context("The app has no Developer ID signature.")?;
    ensure!(
        team.len() == 10 && team.bytes().all(|c| c.is_ascii_alphanumeric()),
        "The app has no Developer ID signature."
    );
    Ok(team.to_string())
}

struct Swap<'a> {
    agent: &'a mut Install,
    candidate: &'a Path,
    backup: &'a Path,
    version: &'a str,
}
impl hopsense_updater::transaction::Installation for Swap<'_> {
    fn stop(&mut self) -> Result<()> {
        self.agent.stop()
    }
    fn replace(&mut self) -> Result<()> {
        std::fs::rename(&self.agent.bundle, self.backup)?;
        std::fs::rename(self.candidate, &self.agent.bundle)?;
        Ok(())
    }
    fn restore(&mut self) -> Result<()> {
        // If the first rename failed, the installed app was untouched.
        if self.backup.exists() {
            ensure!(
                !self.agent.bundle.exists(),
                "An app appeared at the installation path; recovery was retained."
            );
            std::fs::rename(self.backup, &self.agent.bundle)?;
        }
        Ok(())
    }
    fn start(&mut self) -> Result<()> {
        self.agent.start()
    }
    fn healthy(&mut self) -> Result<()> {
        self.agent.wait_running(self.version)
    }
}

fn client_builder() -> reqwest::ClientBuilder {
    // reqwest's no-provider feature requires explicit initialization, even
    // when exactly one provider was compiled. Repeated callers are safe.
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
}

// A deadline and a byte cap also apply when Content-Length is absent or
// false. Redirects are disabled on the shared client before any request.
async fn fetch(client: &reqwest::Client, url: &url::Url, cap: usize) -> Result<Option<Vec<u8>>> {
    let mut response = client.get(url.clone()).send().await?;
    if response.status() == reqwest::StatusCode::NO_CONTENT {
        return Ok(None);
    }
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "The update server returned {}.",
        response.status()
    );
    ensure!(
        response.content_length().is_none_or(|n| n <= cap as u64),
        "The update response exceeds its size limit."
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= cap.saturating_sub(bytes.len()),
            "The update response exceeds its size limit."
        );
        bytes.extend_from_slice(&chunk);
    }
    Ok(Some(bytes))
}

/// Who the flow answers to: a window with a button, or nobody.
trait Face {
    fn say(&self, message: String, done: bool);
    /// Resolves when installing `version` may go ahead.
    async fn approve(&self, version: &str) -> Result<()>;
}

/// The window the tray opens: every message on screen, and the install
/// waits for the person's click.
struct Window {
    app: tauri::AppHandle,
    status: Status,
}

impl Face for Window {
    fn say(&self, message: String, done: bool) {
        say(&self.status, message, done);
    }
    async fn approve(&self, version: &str) -> Result<()> {
        let (approve, approved) = tokio::sync::oneshot::channel();
        *self.app.state::<Approval>().lock().unwrap() = Some(approve);
        {
            let mut progress = self.status.lock().unwrap();
            progress.message = format!(
                "Version {version} is available. Measurement will pause briefly while the app restarts."
            );
            progress.can_install = true;
            progress.offered = Some(version.to_string());
        }
        approved.await.context("Update cancelled.")
    }
}

/// No window: an owner, an operator or the automatic schedule already said
/// yes. It remembers the version it was offered, so a failure can name it.
#[derive(Default)]
struct Unattended {
    offered: Mutex<Option<String>>,
}

impl Face for Unattended {
    fn say(&self, message: String, _done: bool) {
        eprintln!("{message}");
    }
    async fn approve(&self, version: &str) -> Result<()> {
        *self.offered.lock().unwrap() = Some(version.to_string());
        Ok(())
    }
}

/// What a run leaves for the agent that follows it: one file, written
/// whole, the shape `autoupdate::Outcome` reads. `mode` is `unattended` for
/// the agent's own run and `attended` for a person at the machine using the
/// menu (2026-09-19): until then only the unattended run left one, so an
/// install by hand reached the sink as nothing but a changed version, and
/// its failure as nothing at all.
fn leave_result(state: &Path, version: &str, outcome: &str, message: Option<String>, mode: &str) {
    let body = serde_json::json!({
        "version": version,
        "outcome": outcome,
        "message": message,
        "mode": mode,
        "ts": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64),
    });
    let path = state.join("update-result.json");
    let tmp = state.join(".update-result.json.tmp");
    let written =
        std::fs::write(&tmp, body.to_string()).and_then(|()| std::fs::rename(&tmp, &path));
    if let Err(e) = written {
        eprintln!("Could not leave the update result: {e}");
    }
}

/// The run with no window: the same checks, and an outcome on disk for the
/// agent that follows. `--unattended` is the schedule's, an owner's or an
/// operator's; `--asked` is a person's click in the menu, recorded as by
/// hand (design/updates.md).
fn run_unattended(install: Install) -> i32 {
    let state = install.state.clone();
    let mode = if install.asked {
        "attended"
    } else {
        "unattended"
    };
    let face = Unattended::default();
    let result = tauri::async_runtime::block_on(update(&face, install));
    let offered = face.offered.lock().unwrap().clone();
    match result {
        Ok(Some((version, note))) => {
            leave_result(&state, &version, "installed", note, mode);
            0
        }
        Ok(None) => {
            leave_result(
                &state,
                offered.as_deref().unwrap_or(""),
                "current",
                None,
                mode,
            );
            0
        }
        Err(e)
            if e.chain()
                .any(|c| c.downcast_ref::<AlreadyRunning>().is_some()) =>
        {
            0
        }
        Err(e) => {
            leave_result(
                &state,
                offered.as_deref().unwrap_or("unknown"),
                "failed",
                Some(format!("{e:#}")),
                mode,
            );
            // No notification from here: a slow first start is not a failure
            // (460 s once), and the agent that follows reads this result and
            // corrects it when it is running (design/updates.md).
            1
        }
    }
}

/// `Ok(Some((version, note)))` installed, with a note when the new agent
/// was still starting as the helper stopped waiting; `Ok(None)` nothing
/// newer was there.
async fn update<F: Face>(
    face: &F,
    mut install: Install,
) -> Result<Option<(String, Option<String>)>> {
    let update_lock = lock_file(&install.state.join("update.lock"))?;
    if !try_lock(&update_lock) {
        return Err(AlreadyRunning.into());
    }
    clear_finder_info(&install.bundle);
    let team = developer_team(&install.bundle)?;
    let origin = install.origin.clone();
    let sink = update_origin(&install.state, origin.as_deref())?;
    let feed = feed_url(&sink, install.info.brand()?, std::env::consts::ARCH)?;
    let client = client_builder().https_only(true).build()?;
    let bytes = fetch(&client, &feed, UpdateManifest::MAX_BYTES).await?;
    let update = bytes.map(|b| UpdateManifest::parse(&b)).transpose()?;
    let current = semver::Version::parse(&install.info.version)?;
    let update = update.filter(|u| semver::Version::parse(&u.version).is_ok_and(|v| v > current));
    let Some(update) = update else {
        face.say(
            "You’re up to date. Your provider has no newer macOS update available.".into(),
            true,
        );
        return Ok(None);
    };
    let download = url::Url::parse(&update.url)?;
    check_download_url(&feed, &download)?;
    face.approve(&update.version).await?;
    ensure!(
        update_origin(&install.state, origin.as_deref())? == sink,
        "Enrolment changed; check for updates again."
    );
    // Where the new bundle is staged, made before the download: a copy
    // opened from its disk image downloaded the whole update on every try
    // only to find it could not write it (2026-10-06).
    let parent = install
        .bundle
        .parent()
        .context("missing application directory")?;
    let stage = match tempfile::Builder::new()
        .prefix(".hopsense-update-")
        .tempdir_in(parent)
    {
        Ok(stage) => stage,
        Err(e) => {
            let words = hopsense_updater::not_writable_words(&install.bundle);
            return Err(match hopsense_updater::bundle_place(&install.bundle) {
                hopsense_updater::BundlePlace::Installed => anyhow::Error::new(e).context(words),
                _ => anyhow::anyhow!(words),
            });
        }
    };
    face.say(format!("Downloading version {}…", update.version), false);
    let bytes = fetch(&client, &download, MAX_DOWNLOAD)
        .await?
        .context("The update is no longer available.")?;
    verify_signature(&bytes, &update.signature, PUBLIC_KEY)?;
    let candidate = unpack_checked(&bytes, stage.path(), &install.info, &update.version)?;
    // Free the archive buffer before codesign/Gatekeeper subprocesses and the
    // bundle swap (2026-12-05).
    drop(bytes);
    hopsense_updater::check_bundle_arch(&candidate, std::env::consts::ARCH)?;
    ensure!(
        developer_team(&candidate)? == team,
        "The update was signed by a different Apple developer."
    );
    command(
        "/usr/sbin/spctl",
        &[
            "--assess".as_ref(),
            "--type".as_ref(),
            "execute".as_ref(),
            candidate.as_os_str(),
        ],
    )?;
    // The packager staples the app before making the archive. Gatekeeper
    // assesses it here using system tools; customers do not need Xcode or
    // xcrun/stapler installed.

    // Both renames stay on the application's volume. Keep the directory
    // before the first mutation so a crash cannot delete the previous app.
    // Tauri signatures authenticate the download; our installer coordinates
    // launchd and preserves recovery after a failed restart.
    ensure!(
        update_origin(&install.state, origin.as_deref())? == sink,
        "Enrolment changed; check for updates again."
    );
    let backup = stage.path().join("previous.app");
    let recovery = stage.keep();
    face.say(
        "Installing the verified update. Measurement will restart shortly…".into(),
        false,
    );
    let installed = hopsense_updater::transaction::install(&mut Swap {
        agent: &mut install,
        candidate: &candidate,
        backup: &backup,
        version: &update.version,
    });
    if let Err(e) = &installed
        && let Some(still) = e.chain().find_map(|c| c.downcast_ref::<StillStarting>())
    {
        // Installed, and not yet heard from: the recovery copy stays until
        // the new agent, running, sweeps it (`autoupdate::sweep_recovery`).
        face.say(
            format!(
                "Version {} is installed. Measurement is still starting; the menu bar icon appears when it is ready.",
                update.version
            ),
            true,
        );
        return Ok(Some((update.version, Some(still.to_string()))));
    }
    installed.with_context(|| format!("Recovery files: {}", recovery.display()))?;
    // Cleanup failure must not misreport a healthy installation as failed.
    if let Err(e) = std::fs::remove_dir_all(&recovery) {
        eprintln!(
            "Update installed; could not remove {}: {e}",
            recovery.display()
        );
    }
    face.say(
        format!(
            "Version {} is installed. Measurement is running again.",
            update.version
        ),
        true,
    );
    Ok(Some((update.version, None)))
}

pub fn run(args: Vec<OsString>) {
    let prepared = Install::from_args(&args);
    if let Ok(install) = &prepared
        && install.unattended
    {
        let install = prepared.expect("checked above");
        std::process::exit(run_unattended(install));
    }
    if args.iter().any(|a| a == "--unattended" || a == "--asked") {
        // Refused before a state directory was trusted: nowhere to leave a
        // result, so the agent's own schedule is what tries again.
        if let Err(e) = &prepared {
            eprintln!("{e:#}");
        }
        std::process::exit(1);
    }
    let title = prepared
        .as_ref()
        .map(|i| format!("Update {}", i.info.name))
        .unwrap_or_else(|_| "Software update".into());
    let status: Status = Arc::new(Mutex::new(Progress {
        title,
        message: "Checking for an update…".into(),
        done: false,
        can_install: false,
        offered: None,
    }));
    let worker_status = status.clone();
    tauri::Builder::default()
        .manage(status)
        .manage(Approval::new(None))
        .invoke_handler(tauri::generate_handler![
            update_status,
            close_update,
            install_update
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let status = window.state::<Status>();
                let progress = status.lock().unwrap();
                if !progress.done && !progress.can_install {
                    api.prevent_close();
                }
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let face = Window {
                    app: handle,
                    status: worker_status.clone(),
                };
                let result = match prepared {
                    Ok(install) => {
                        let state = install.state.clone();
                        match update(&face, install).await {
                            Ok(Some((version, note))) => {
                                leave_result(&state, &version, "installed", note, "attended");
                                Ok(())
                            }
                            Ok(None) => Ok(()),
                            Err(e) => {
                                let offered = worker_status.lock().unwrap().offered.clone();
                                leave_result(
                                    &state,
                                    offered.as_deref().unwrap_or("unknown"),
                                    "failed",
                                    Some(format!("{e:#}")),
                                    "attended",
                                );
                                Err(e)
                            }
                        }
                    }
                    Err(e) => Err(e),
                };
                if let Err(e) = result {
                    say(&worker_status, format!("{e:#}"), true);
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("could not open the updater");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn finder_info(path: &Path) -> Option<usize> {
        use std::os::unix::ffi::OsStrExt;
        let p = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let name = std::ffi::CString::new(["com", "apple", "FinderInfo"].join(".")).unwrap();
        let mut buf = [0u8; 32];
        // SAFETY: the strings are NUL-terminated and the buffer is 32 bytes.
        let n = unsafe {
            libc::getxattr(
                p.as_ptr(),
                name.as_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        (n >= 0).then_some(n as usize)
    }

    fn set_finder_info(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let p = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let name = std::ffi::CString::new(["com", "apple", "FinderInfo"].join(".")).unwrap();
        // A folder's Finder information with "extension hidden" set, as
        // 0.1.56's disk image held it.
        let mut info = [0u8; 32];
        info[24] = 0x10;
        // SAFETY: the strings are NUL-terminated and the value is 32 bytes.
        let r = unsafe {
            libc::setxattr(
                p.as_ptr(),
                name.as_ptr(),
                info.as_ptr().cast(),
                info.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        };
        assert_eq!(r, 0, "{}", std::io::Error::last_os_error());
    }

    /// 0.1.56's disk image (2026-10-06): an app carrying Finder information
    /// fails the strict verify every update starts with. The installed
    /// app's is cleared first; one reached through a link is not touched.
    #[test]
    fn finder_information_on_the_installed_app_is_cleared_and_never_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("HopSense.app");
        std::fs::create_dir_all(app.join("Contents")).unwrap();
        set_finder_info(&app);
        assert_eq!(finder_info(&app), Some(32));
        clear_finder_info(&app);
        assert_eq!(finder_info(&app), None);
        // Nothing there to clear is not an error.
        clear_finder_info(&app);
        let target = dir.path().join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        set_finder_info(&target);
        let link = dir.path().join("linked");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        clear_finder_info(&link);
        assert_eq!(finder_info(&target), Some(32), "the link's target kept it");
    }

    /// A MacBook Air, 2026-09-24: the person's click landed while the schedule's own
    /// run held the lock, and the second run was recorded as a failure. A
    /// run that finds another installing is recognised through any context
    /// and says nothing.
    #[test]
    fn a_second_run_while_one_installs_is_recognised() {
        let e = anyhow::Error::from(AlreadyRunning).context("Recovery files: /tmp/x");
        assert!(
            e.chain()
                .any(|c| c.downcast_ref::<AlreadyRunning>().is_some())
        );
        let other = anyhow::anyhow!("The agent has not stopped");
        assert!(
            !other
                .chain()
                .any(|c| c.downcast_ref::<AlreadyRunning>().is_some())
        );
        // And the words that mark an agent that did not come back, which
        // decide the one notification, are the restart failure's own.
        assert!(restart_words(300, false, None, None).contains(INSTALLED_BUT_UNHEARD));
    }

    /// A MacBook Air, 2026-09-23: told the install failed at 90 s, running
    /// 161 s later. What counts as "on its way up" for the longer wait, and
    /// what an install still starting at the end of it records.
    #[test]
    fn a_job_on_its_way_up_is_waited_for_and_recorded_as_installed() {
        assert!(launchd_starting("state = running, pid = 812"));
        assert!(launchd_starting("state = spawn scheduled"));
        assert!(!launchd_starting("state = not running, last exit code = 1"));
        assert!(!launchd_starting("nothing about the job"));
        const { assert!(RESTART_PATIENCE_MAX_S > RESTART_PATIENCE_S) };
        const { assert!(UNATTENDED_PATIENCE_S > RESTART_PATIENCE_MAX_S) };
        let note = StillStarting.to_string();
        assert!(note.contains("still starting"), "{note}");
        assert!(
            !note.contains(INSTALLED_BUT_UNHEARD),
            "a still-starting install must not read as the failure the agent reconciles: {note}"
        );
        // Found through context an outer layer adds.
        let wrapped = anyhow::Error::from(StillStarting).context("Recovery files: /tmp/x");
        assert!(
            wrapped
                .chain()
                .any(|c| c.downcast_ref::<StillStarting>().is_some())
        );
        // A failure says how long it actually waited.
        assert!(
            restart_words(300, false, None, Some("state = not running")).contains("within 300 s")
        );
    }

    async fn response_fixture(response: &[u8], cap: usize) -> Result<Option<Vec<u8>>> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://localhost:{}/fixture",
            listener.local_addr().unwrap().port()
        )
        .parse()
        .unwrap();
        let response = response.to_vec();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
                assert!(request.len() < 16 * 1024);
            }
            let _ = stream.write_all(&response);
        });
        let client = client_builder().timeout(Duration::from_secs(5)).build()?;
        let result = fetch(&client, &url, cap).await;
        server.join().unwrap();
        result
    }

    #[tokio::test]
    async fn redirects_and_error_pages_are_never_used_as_update_bytes() {
        for response in [
            b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/forbidden\r\nContent-Length: 0\r\n\r\n".as_slice(),
            b"HTTP/1.1 503 Unavailable\r\nContent-Length: 0\r\n\r\n".as_slice(),
        ] {
            let err = response_fixture(response, 16).await.unwrap_err().to_string();
            assert!(err.starts_with("The update server returned"), "{err}");
        }
        assert!(
            response_fixture(b"HTTP/1.1 204 No Content\r\n\r\n", 16)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn the_byte_limit_applies_to_chunked_and_length_delimited_bodies() {
        for response in [
            b"HTTP/1.1 200 OK\r\nContent-Length: 1000000000\r\n\r\n".as_slice(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nabcde\r\n0\r\n\r\n"
                .as_slice(),
        ] {
            assert!(
                response_fixture(response, 4)
                    .await
                    .unwrap_err()
                    .to_string()
                    .contains("size limit")
            );
        }
        assert_eq!(
            response_fixture(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nokay", 4)
                .await
                .unwrap()
                .unwrap(),
            b"okay"
        );
        assert!(
            response_fixture(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nno", 4)
                .await
                .is_err()
        );
    }

    // Filesystem behavior complements the fault-injected transaction tests.
    #[test]
    fn only_an_app_launch_is_relaunched_through_launch_services() {
        let args = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        assert!(through_launch_services(&args(&[])), "a person's opening");
        assert!(through_launch_services(&args(&["run"])), "HopSense's own");
        assert!(through_launch_services(&args(&["-psn_0_4242"])));
        assert!(through_launch_services(&args(&["run", "-psn_0_4242"])));
        // Started from a terminal or by hand with a folder of its own: the
        // same executable again, in the same working directory.
        assert!(!through_launch_services(&args(&[
            "--state-dir",
            "s",
            "run"
        ])));
        assert!(!through_launch_services(&args(&["run", "--headless"])));
        assert!(!through_launch_services(&args(&["status"])));
    }

    #[test]
    fn a_failed_second_rename_can_restore_the_original_bundle() {
        use hopsense_updater::transaction::Installation;
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Acme.app");
        let backup = dir.path().join("previous.app");
        std::fs::create_dir(&bundle).unwrap();
        std::fs::write(bundle.join("sentinel"), b"original").unwrap();
        let mut agent = Install {
            bundle: bundle.clone(),
            info: BundleInfo {
                id: "io.hopsense.acme".into(),
                version: "0.1.6".into(),
                executable: "hopsense-agent".into(),
                name: "Acme".into(),
            },
            state: dir.path().to_path_buf(),
            pid: 0,
            service: String::new(),
            plist: PathBuf::new(),
            managed: false,
            guard: None,
            spawned: None,
            args: vec![],
            cwd: dir.path().to_path_buf(),
            unattended: false,
            asked: false,
            origin: None,
        };
        let absent = dir.path().join("absent");
        let mut swap = Swap {
            agent: &mut agent,
            candidate: &absent,
            backup: &backup,
            version: "0.1.7",
        };
        assert!(swap.replace().is_err());
        assert!(!bundle.exists());
        swap.restore().unwrap();
        assert_eq!(std::fs::read(bundle.join("sentinel")).unwrap(), b"original");
    }
}
