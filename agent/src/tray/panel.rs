//! Opening the panel from the tray.
//!
//! The panel is a second binary: a window that
//! reads this machine's own state and never the sink, started when someone
//! asks for it and gone when they dismiss it. The tray is where they ask.
//!
//! Two rules decide everything here.
//!
//! **The item is offered only where there is something to open.** Not a
//! `cfg!` — a build for a platform is not the same claim as a file on the
//! disk, and a menu entry that does nothing is the defect the enrolment
//! item was added to fix (`tray::ENROL_DIALOG`, and the same shape here).
//! So the answer is a lookup beside the running agent's own executable,
//! resolved once, and `tray::Caps` carries it into the pure model.
//!
//! **Starting it is a subprocess, so the reviewer lens applies.** The path
//! comes from `current_exe`'s directory and is never searched for on
//! `PATH`: whatever else is installed on this machine, the panel this
//! agent opens is the one shipped beside it. The argv is fixed — the
//! state directory, and at most one flag of our own (`--download`,
//! `--connect`), none of them from a snapshot, a menu label or the
//! environment — and there is no shell anywhere in the call, so there is
//! nothing to quote and nothing to reinterpret. The child's environment is
//! the session's, minus every variable in our own namespace and plus the
//! brand's: its name and slug, and its tagline, website and sign-in
//! services where the pack has them.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;

use crate::config::Brand;
#[cfg(test)]
use crate::config::HomeService;

/// What the panel is installed as, beside the agent. The Cargo binary
/// name, which is the same in every brand: the brand pack names the
/// product, not the file.
pub const BINARY: &str = if cfg!(windows) {
    "hopsense-panel.exe"
} else {
    "hopsense-panel"
};

/// The prefix of every environment variable this project reads. The child
/// gets none of them except the two set here.
const OURS: &str = "HOPSENSE_";

/// The panel beside `exe`, or `None` when this install has none.
///
/// A directory or a text file called `hopsense-panel` is not a panel, and
/// on Unix neither is a file nobody may execute: the item exists to be
/// clicked, so anything that would fail at the click is `None` here.
pub fn beside(exe: &Path) -> Option<PathBuf> {
    let candidate = exe.parent()?.join(BINARY);
    if !candidate.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&candidate).ok()?.permissions().mode();
        if mode & 0o111 == 0 {
            return None;
        }
    }
    Some(candidate)
}

/// The panel this agent can open, resolved once.
///
/// Once, because `tray::model` runs about once a second and the answer
/// cannot change while the process lives: an agent whose own directory
/// gains a panel binary mid-run is an installer overwriting a running
/// install, which is a restart either way.
pub fn installed() -> Option<&'static Path> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?;
            let found = beside(&exe);
            match &found {
                Some(p) => log::debug!("panel: {} is installed beside this agent", p.display()),
                None => log::debug!(
                    "panel: no {BINARY} beside {}; the menu will not offer it",
                    exe.display()
                ),
            }
            found
        })
        .as_deref()
}

/// Whether this machine can actually put the panel's window on screen.
///
/// Everywhere but Windows the answer is yes: macOS has WebKit in the
/// system and Linux has WebKitGTK as an ordinary dependency.
///
/// Windows draws the panel in the **Microsoft Edge WebView2 runtime**,
/// which Windows 11 ships and Windows 10 may not. The choice made here
/// (2026-09-09) is deliberately the smallest one:
///
/// - The installer always installs the panel binary. It requires no
///   administrator, adds no service and writes nothing to the registry,
///   so there is nothing to gain by leaving it out.
/// - The installer never downloads or installs the runtime. That would
///   need the network at install time, and a per-user install that asks
///   for nothing should not start asking now.
/// - **The agent decides at start whether to offer the item.** No runtime,
///   no "Show details" — so nobody clicks a menu entry and watches nothing
///   happen, which was the one outcome to avoid. And when Windows Update
///   brings the runtime later, the item appears on the agent's next start
///   with no reinstall.
///
/// The detection is Microsoft's own: the Evergreen runtime records its
/// version in `pv` under the `EdgeUpdate\Clients\{GUID}` key, per machine
/// or per user, and `0.0.0.0` there means "registered, not installed".
pub fn runtime_ready() -> bool {
    #[cfg(windows)]
    {
        webview2_version().is_some()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// The whole capability: a panel binary beside us, and something to draw
/// it with. This is what `tray::Caps::detect` asks.
pub fn available() -> bool {
    installed().is_some() && runtime_ready()
}

/// The Evergreen WebView2 runtime's version, or `None` when it is not on
/// this machine.
#[cfg(windows)]
pub fn webview2_version() -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use windows::core::w;
    // Per machine on a 64-bit Windows, per machine on a 32-bit one, then
    // per user: the three places the runtime can be, in the order
    // Microsoft's own detection reads them.
    let per_machine_64 = w!(
        "SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"
    );
    let per_machine_32 =
        w!("SOFTWARE\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}");
    let per_user =
        w!("Software\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}");
    reg_string(HKEY_LOCAL_MACHINE, per_machine_64)
        .or_else(|| reg_string(HKEY_LOCAL_MACHINE, per_machine_32))
        .or_else(|| reg_string(HKEY_CURRENT_USER, per_user))
}

/// One `pv` value, as a version string. `None` for a missing key, an
/// unreadable one, or the `0.0.0.0` that means "registered but not here".
#[cfg(windows)]
fn reg_string(
    root: windows::Win32::System::Registry::HKEY,
    subkey: windows::core::PCWSTR,
) -> Option<String> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RRF_RT_REG_SZ, RegGetValueW};
    use windows::core::w;
    // A version string is a dozen characters; the read is bounded and the
    // buffer is never grown, so a hostile value cannot make this allocate.
    let mut buf = [0u16; 64];
    let mut size = std::mem::size_of_val(&buf) as u32;
    // SAFETY: `subkey` and the value name are static wide literals; the
    // buffer and its byte length describe the same array, which is what
    // `RRF_RT_REG_SZ` asks for.
    let rc = unsafe {
        RegGetValueW(
            root,
            subkey,
            w!("pv"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    // `size` comes back as bytes including the terminator.
    let chars = ((size as usize) / 2).saturating_sub(1).min(buf.len());
    let value = String::from_utf16_lossy(&buf[..chars]);
    let value = value.trim().trim_end_matches('\0').to_string();
    if value.is_empty() || value == "0.0.0.0" {
        None
    } else {
        Some(value)
    }
}

/// The command that opens the panel: fixed argv, no shell, no inherited
/// variable of ours.
///
/// `parent_names` is the environment this agent is running under, passed
/// in rather than read here so the rule can be tested without a test
/// setting process-wide variables under other tests' feet.
pub fn command<I>(binary: &Path, state_dir: &Path, brand: &Brand, parent_names: I) -> Command
where
    I: IntoIterator<Item = OsString>,
{
    let mut cmd = Command::new(binary);
    // Two arguments, both ours. The state directory is passed rather than
    // left to the panel's own default so the two halves cannot disagree
    // about where this agent keeps its files.
    cmd.arg("--state-dir").arg(state_dir);
    // Not `env_clear`: the panel opens a window, and a window needs the
    // session it was started from — the display server socket, the runtime
    // directory, the user's home. Clearing those ships a binary that
    // cannot draw. The rule is narrower and mechanical instead: every
    // variable in this project's namespace is removed, so nothing set for
    // the agent's own debugging or testing can steer the child, and the
    // brand's variables the panel reads are set from the pack compiled
    // into us.
    for name in parent_names {
        if is_ours(&name) {
            cmd.env_remove(&name);
        }
    }
    cmd.env("HOPSENSE_BRAND_NAME", &brand.name);
    cmd.env("HOPSENSE_BRAND_SLUG", &brand.slug);
    // For the Settings' about lines (2026-10-08). Only when the pack has
    // them: the prefix rule above already removed anything inherited.
    if !brand.tagline.trim().is_empty() {
        cmd.env("HOPSENSE_BRAND_TAGLINE", &brand.tagline);
    }
    if !brand.website.trim().is_empty() {
        cmd.env("HOPSENSE_BRAND_WEBSITE", &brand.website);
    }
    // Where Connect may sign in (2026-10-24), as JSON: the panel offers
    // these and opens a sign-in page on no other origin.
    let services = brand.home_services();
    if !services.is_empty() {
        if let Ok(json) = serde_json::to_string(&services) {
            cmd.env("HOPSENSE_BRAND_HOME_SERVICES", json);
        }
    }
    // The panel has no business reading whatever the agent was started
    // with. Its own output is left alone: it goes wherever the agent's
    // goes, which is where somebody debugging this will look for it.
    cmd.stdin(Stdio::null());
    cmd
}

fn is_ours(name: &OsStr) -> bool {
    name.to_str().is_some_and(|n| n.starts_with(OURS))
}

/// The panel this agent has open, if any.
///
/// One at a time: a second window over the first shows the same figures
/// twice and takes two dismissals to get rid of. The handle is this
/// agent's own memory of what it started — an agent restarted while a
/// panel is open has forgotten it and would open a second, which is a
/// narrow enough case to live with given the panel closes itself the
/// moment the tray icon is clicked.
#[derive(Default)]
pub struct PanelProcess {
    child: Option<Child>,
}

/// The panel's argument that opens it at "Download a report" (2026-10-16),
/// read by the panel's `support::State::with_download`.
pub const AT_DOWNLOAD: &str = "--download";

/// The panel's argument that opens it at Connect (2026-10-24): the tray's
/// "Enter link or code" where the build has no dialog of its own, so never
/// on a Mac, which has one.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub const AT_CONNECT: &str = "--connect";

impl PanelProcess {
    /// Open the panel, unless the one this agent started is still open.
    pub fn open(&mut self, state_dir: &Path, brand: &Brand) {
        if self.still_open() {
            log::info!("panel: one is already open");
            return;
        }
        self.spawn(state_dir, brand, None);
    }

    /// Open the panel at one of its views (`AT_DOWNLOAD`). One already open
    /// is closed first: it shows whatever it was left at, and the item asked
    /// for this.
    pub fn open_at(&mut self, state_dir: &Path, brand: &Brand, at: &'static str) {
        self.close();
        self.spawn(state_dir, brand, Some(at));
    }

    fn spawn(&mut self, state_dir: &Path, brand: &Brand, at: Option<&'static str>) {
        let Some(binary) = installed() else {
            // The menu does not offer the item without one
            // (`tray::Caps::detect`), so this is a menu that got ahead of
            // its install rather than something a person can reach.
            log::warn!("panel: no {BINARY} beside this agent; nothing to open");
            return;
        };
        let env = std::env::vars_os().map(|(k, _)| k);
        let mut cmd = command(binary, state_dir, brand, env);
        // A third argument, as fixed as the two `command` gives.
        if let Some(at) = at {
            cmd.arg(at);
        }
        match cmd.spawn() {
            Ok(child) => {
                log::info!("panel: opened {} as pid {}", binary.display(), child.id());
                self.child = Some(child);
            }
            Err(e) => log::warn!("panel: {} would not start ({e})", binary.display()),
        }
    }

    /// Open the panel, or close the one this agent opened: what a click on
    /// the tray icon does where the bar sends one (Linux, 2026-09-14).
    #[cfg(target_os = "linux")]
    pub fn toggle(&mut self, state_dir: &Path, brand: &Brand) {
        if self.still_open() {
            self.close();
        } else {
            self.open(state_dir, brand);
        }
    }

    /// Close the panel this agent opened, if it is open. The panel keeps no
    /// state of its own to save, so ending the process is closing it; the
    /// tick reaps it.
    pub fn close(&mut self) {
        if !self.still_open() {
            return;
        }
        if let Some(child) = self.child.as_mut() {
            match child.kill() {
                Ok(()) => log::info!("panel: closed from the tray"),
                Err(e) => log::warn!("panel: would not close ({e})"),
            }
            let _ = child.wait();
        }
        self.child = None;
    }

    /// Reap the panel if it has exited. Called from the tray's tick.
    ///
    /// `still_open` reaps, but only when somebody asks to open the panel
    /// again; between that click and the last one a dismissed panel sat in
    /// the process table as `<defunct>` under the agent, for hours on a
    /// machine whose owner opened it once (seen on 2026-09-12, pid 248072).
    /// A zombie costs nothing but it reads as a crash to anyone looking,
    /// and an agent that leaves one per open is not tidy. So the tick asks
    /// once a second, which is `try_wait`, never a blocking wait.
    pub fn reap(&mut self) {
        if self.child.is_some() && !self.still_open() {
            log::debug!("panel: closed");
        }
    }

    /// Whether a panel this agent opened is still open, reaped if not: a
    /// Linux tray out of the bar keeps its second-long tick only while one
    /// is (2026-12-26).
    #[cfg(target_os = "linux")]
    pub fn open_now(&mut self) -> bool {
        self.reap();
        self.child.is_some()
    }

    /// Whether the panel this agent started is still running.
    ///
    /// Reaps it when it is not: the panel is short-lived by design, so
    /// without this every dismissed window would leave a zombie behind and
    /// the guard above would refuse to open another.
    fn still_open(&mut self) -> bool {
        let Some(child) = self.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) => {
                self.child = None;
                false
            }
            Err(e) => {
                // Unknowable: forget it rather than refusing to open a
                // panel for the rest of the session.
                log::warn!("panel: cannot tell whether the last one is still open ({e})");
                self.child = None;
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tray icon's click opens the panel and a second click closes it
    /// (Linux, 2026-09-14). A stand-in child plays the panel.
    #[cfg(target_os = "linux")]
    #[test]
    fn closing_ends_the_panel_it_opened_and_a_closed_one_is_a_no_op() {
        let child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("spawn a stand-in");
        let mut p = PanelProcess { child: Some(child) };
        assert!(p.still_open());
        p.close();
        assert!(p.child.is_none(), "closed and reaped");
        assert!(!p.still_open());
        p.close(); // nothing open: nothing happens
        assert!(p.child.is_none());
    }

    fn brand() -> Brand {
        Brand {
            name: "Acme".into(),
            slug: "acme".into(),
            tagline: "Is it the Wi-Fi?".into(),
            publisher: String::new(),
            default_sink: String::new(),
            updates: String::new(),
            website: ["https:", "", "acme", "example"]
                .join("/")
                .replace("/acme/", "/acme."),
            home_services: vec![HomeService {
                region: "Europe".into(),
                url: format!("{}.acme.example", ["https:", "", "eu"].join("/")),

                ..Default::default()
            }],
            engine: false,
            yield_to: Vec::new(),
        }
    }

    /// A file beside the agent, and nothing else: never `PATH`, so a
    /// `hopsense-panel` somewhere else on this machine is not the one that
    /// gets opened.
    #[test]
    fn the_panel_is_looked_for_beside_the_agent_and_nowhere_else() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("hopsense-agent");
        std::fs::write(&agent, b"#!/bin/false\n").unwrap();
        assert_eq!(beside(&agent), None, "no panel beside it yet");

        let panel = dir.path().join(BINARY);
        std::fs::write(&panel, b"#!/bin/false\n").unwrap();
        make_executable(&panel);
        assert_eq!(beside(&agent), Some(panel), "found beside the agent");

        // And a sibling directory of the same name is not a binary.
        let other = tempfile::tempdir().unwrap();
        let agent2 = other.path().join("hopsense-agent");
        std::fs::write(&agent2, b"x").unwrap();
        std::fs::create_dir(other.path().join(BINARY)).unwrap();
        assert_eq!(beside(&agent2), None, "a directory is not a panel");
    }

    /// The negative case the whole capability rests on: no file, no item.
    #[test]
    fn an_install_with_no_panel_binary_offers_nothing_to_open() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("hopsense-agent");
        std::fs::write(&agent, b"x").unwrap();
        assert_eq!(beside(&agent), None);
        // And a path with no parent at all does not panic.
        assert_eq!(beside(Path::new("hopsense-agent")), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_panel_nobody_may_execute_is_not_a_panel() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("hopsense-agent");
        std::fs::write(&agent, b"x").unwrap();
        let panel = dir.path().join(BINARY);
        std::fs::write(&panel, b"x").unwrap();
        std::fs::set_permissions(&panel, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            beside(&agent),
            None,
            "offering an item that cannot run is the fault this rule exists for"
        );
        std::fs::set_permissions(&panel, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(beside(&agent), Some(panel));
    }

    #[cfg(unix)]
    fn make_executable(p: &Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(not(unix))]
    fn make_executable(_p: &Path) {}

    /// The argv, exactly. Two arguments, both ours, and no shell in the
    /// call for anything in them to be reinterpreted by.
    #[test]
    fn the_panel_is_started_with_a_fixed_argv_and_no_shell() {
        let binary = Path::new("/opt/hopsense/hopsense-panel");
        let state = Path::new("/var/lib/hopsense state");
        let cmd = command(binary, state, &brand(), Vec::new());
        assert_eq!(cmd.get_program(), binary.as_os_str());
        let args: Vec<&OsStr> = cmd.get_args().collect();
        assert_eq!(args, vec![OsStr::new("--state-dir"), state.as_os_str()]);
        assert!(
            !cmd.get_program().to_string_lossy().contains("sh"),
            "the binary is run directly, never through a shell"
        );
    }

    /// "Download a report" opens the panel at its download (2026-10-16),
    /// and "Enter link or code" at Connect (2026-10-24): the argument the
    /// agent passes is the one the panel reads. Two workspaces, so the
    /// panel's own source is the other half.
    #[test]
    fn the_download_argument_is_the_one_the_panel_reads() {
        let panel = include_str!("../../../panel/src/main.rs");
        for at in [AT_DOWNLOAD, AT_CONNECT] {
            assert_eq!(
                panel.matches(&format!("a == \"{at}\"")).count(),
                1,
                "the panel reads {at}"
            );
        }
    }

    /// The environment rule: the session's own is kept, because a window
    /// needs it; everything in our namespace is dropped, whatever it is
    /// called; the two the panel reads are set from the brand.
    #[test]
    fn no_variable_of_ours_is_inherited_and_the_brand_is_passed_explicitly() {
        let parent = [
            "HOPSENSE_TRAY_SHOT",
            "HOPSENSE_BRAND_NAME",
            "HOPSENSE_SOMETHING_ADDED_LATER",
            "WAYLAND_DISPLAY",
            "HOME",
            "PATH",
        ]
        .map(OsString::from);
        let cmd = command(
            Path::new("/opt/hopsense/hopsense-panel"),
            Path::new("/state"),
            &brand(),
            parent,
        );
        let env: Vec<(String, Option<String>)> = cmd
            .get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        let get = |name: &str| {
            env.iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("{name} is not in the plan: {env:?}"))
        };
        assert_eq!(get("HOPSENSE_TRAY_SHOT"), None, "removed");
        assert_eq!(
            get("HOPSENSE_SOMETHING_ADDED_LATER"),
            None,
            "the rule is the prefix, not a list that goes stale"
        );
        assert_eq!(get("HOPSENSE_BRAND_NAME"), Some("Acme".into()));
        assert_eq!(get("HOPSENSE_BRAND_SLUG"), Some("acme".into()));
        assert_eq!(
            get("HOPSENSE_BRAND_TAGLINE"),
            Some("Is it the Wi-Fi?".into())
        );
        assert_eq!(get("HOPSENSE_BRAND_WEBSITE"), Some(brand().website));
        let services: Vec<HomeService> =
            serde_json::from_str(&get("HOPSENSE_BRAND_HOME_SERVICES").unwrap()).unwrap();
        assert_eq!(services, brand().home_services);
        for kept in ["WAYLAND_DISPLAY", "HOME", "PATH"] {
            assert!(
                !env.iter().any(|(k, _)| k == kept),
                "{kept} is the session's, and the panel needs it to draw a window"
            );
        }
    }

    /// A second click while a panel is open must not put a second window
    /// on top of the first.
    #[test]
    fn a_panel_that_is_already_open_is_not_opened_again() {
        let mut p = PanelProcess::default();
        assert!(!p.still_open(), "nothing started yet");

        let long_lived = long_lived();
        let pid = long_lived.id();
        p.child = Some(long_lived);
        assert!(p.still_open(), "pid {pid} is running");
        assert!(p.still_open(), "and asking twice does not reap it");

        // Once it has gone the handle is dropped, so the next click opens
        // a panel rather than being refused for the life of the agent.
        let child = p.child.as_mut().unwrap();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!p.still_open());
        assert!(p.child.is_none(), "reaped, not left as a zombie");
    }

    /// The zombie: a panel that exited on its own stayed `<defunct>` under
    /// the agent until the next click. The tick reaps it within a bounded
    /// wait of its exit, and nothing is left in the process table.
    #[test]
    fn a_panel_that_exited_is_reaped_by_the_tick_not_the_next_click() {
        let mut p = PanelProcess::default();
        p.reap(); // nothing started: a no-op, not a panic

        #[cfg(unix)]
        let mut cmd = Command::new("true");
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.arg("/c").arg("exit 0");
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd.spawn().expect("a short-lived child");
        let pid = child.id();
        p.child = Some(child);

        // The child exits on its own; the tick notices within a bounded
        // wait rather than at some later click.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while p.child.is_some() && std::time::Instant::now() < deadline {
            p.reap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(p.child.is_none(), "pid {pid} was reaped by the tick");
        #[cfg(target_os = "linux")]
        {
            // Reaped means gone from the process table, not left as 'Z'.
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            assert!(!stat.contains(") Z "), "pid {pid} is a zombie: {stat}");
        }
    }

    /// A process that outlives the test unless it is killed. No sleeping
    /// in the test itself: the child is killed and waited for.
    fn long_lived() -> Child {
        #[cfg(unix)]
        let mut cmd = {
            let mut c = Command::new("/bin/sh");
            c.arg("-c").arg("while :; do sleep 1; done");
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("cmd");
            c.arg("/c").arg("ping -n 600 127.0.0.1 > nul");
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn().expect("a long-lived child")
    }
}
