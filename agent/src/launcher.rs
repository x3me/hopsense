//! `hopsense-agent open`: what the desktop entry runs on Linux and the
//! Start-menu shortcut on Windows (decided 2026-10-12). Opening the
//! application starts it. An agent stopped with Quit is started again the
//! way the session starts it (its user unit, its logon task), as reopening
//! the app does on a Mac, and the panel then opens on the agent's own state
//! directory.
//!
//! On Linux the panel takes this process's place (`exec`) rather than
//! being its child: a launcher that starts an application as a service
//! stops what is left in its group when the main process exits, and the
//! panel is the window the person asked for. Windows has no `exec`; the
//! panel is started and outlives this process, as the tray's does.

use std::path::Path;
use std::time::{Duration, SystemTime};

/// How long a started agent has to write its first live file before the
/// panel opens anyway; the panel follows the file once it comes.
const FIRST_LIVE: Duration = Duration::from_secs(10);

/// The steps, injected so their order is tested without a user manager, a
/// second agent or a window.
pub struct Steps<'a> {
    /// Whether an agent holds the state directory's lock.
    pub running: &'a dyn Fn() -> bool,
    /// Start the agent the way the session does: `systemctl --user start`
    /// its unit (Linux), `schtasks /Run` its logon task (Windows).
    pub start_unit: &'a dyn Fn() -> Result<(), String>,
    /// Start `<agent> run` on its own, for a machine with no unit or task
    /// of this agent's to start.
    pub spawn_run: &'a dyn Fn() -> Result<(), String>,
    /// Wait for the started agent's first live file; false when it did not
    /// come in time.
    pub wait_live: &'a dyn Fn() -> bool,
    /// Open the panel. In production it returns only when it failed.
    pub open_panel: &'a dyn Fn() -> Result<(), String>,
    /// Say one line of what was done, when it is done. On Linux the panel
    /// takes this process's place, so a line kept to be said afterwards
    /// was never said once the panel opened.
    pub say: &'a dyn Fn(&str),
}

/// Start the agent if none is running, then open the panel, whatever came
/// of the start: a panel beside a stopped agent says so, which is more
/// than an application that opens nothing.
pub fn open_with(steps: &Steps, unit: &str) -> (i32, Vec<String>) {
    let mut said = Vec::new();
    let mut say = |line: String| {
        (steps.say)(&line);
        said.push(line);
    };
    if !(steps.running)() {
        let started = match (steps.start_unit)() {
            Ok(()) => {
                say(format!("started {unit}"));
                true
            }
            Err(unit_error) => match (steps.spawn_run)() {
                Ok(()) => {
                    say(format!(
                        "{unit} did not start ({unit_error}); started the agent on its own"
                    ));
                    true
                }
                Err(e) => {
                    say(format!(
                        "the agent did not start: {unit}: {unit_error}; on its own: {e}"
                    ));
                    false
                }
            },
        };
        if started && !(steps.wait_live)() {
            say("the agent has not written its state yet; the panel shows it when it does".into());
        }
    }
    let code = match (steps.open_panel)() {
        Ok(()) => 0,
        Err(e) => {
            say(e);
            1
        }
    };
    (code, said)
}

/// Whether an agent holds `state_dir`'s lock (`agent.lock`, taken by `run`
/// for as long as it runs). No file is no agent. Only a lock that is held
/// counts: a lock this cannot be asked about is not an agent to wait for.
pub fn agent_running(state_dir: &Path) -> bool {
    let Ok(file) = std::fs::File::open(state_dir.join("agent.lock")) else {
        return false;
    };
    let mut lock = fd_lock::RwLock::new(file);
    matches!(lock.try_write(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

/// Whether `live.json` was written at or after `since`.
pub fn live_since(state_dir: &Path, since: SystemTime) -> bool {
    std::fs::metadata(
        hopsense_core::statedir::live_dir(state_dir).join(hopsense_core::statedir::LIVE_FILE),
    )
    .and_then(|m| m.modified())
    .is_ok_and(|t| t >= since)
}

/// Wait up to [`FIRST_LIVE`] for a live file written since `since`.
fn wait_for_live(state_dir: &Path, since: SystemTime) -> bool {
    let deadline = std::time::Instant::now() + FIRST_LIVE;
    while std::time::Instant::now() < deadline {
        if live_since(state_dir, since) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    false
}

/// `hopsense-agent open`. `custom` is the `--state-dir` given, if any,
/// handed on to an agent started on its own; the panel always gets the
/// directory, so it never falls back to a default of its own.
#[cfg(target_os = "linux")]
pub fn open(brand: &crate::config::Brand, state_dir: &Path, custom: Option<&Path>) -> i32 {
    use hopsense_core::platform::subprocess::run_bounded;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let unit = crate::autostart::linux::Layout::unit_name(&brand.slug);
    let since = SystemTime::now();
    let running = || agent_running(state_dir);
    let start_unit = || match run_bounded(
        &["systemctl", "--user", "start", &unit],
        Duration::from_secs(15),
        64 * 1024,
    ) {
        Ok(o) if o.success => Ok(()),
        Ok(o) => Err(o.stdout.trim().to_string()),
        Err(e) => Err(e.to_string()),
    };
    // Through a shell that leaves it in the background and exits, so the
    // agent is nobody's child here: not this process's, nor the panel's
    // that replaces it.
    let spawn_run = || {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("\"$0\" \"$@\" &").arg(&exe);
        if let Some(dir) = custom {
            cmd.arg("--state-dir").arg(dir);
        }
        cmd.arg("run")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        match cmd.status() {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("{}: {s}", exe.display())),
            Err(e) => Err(format!("{}: {e}", exe.display())),
        }
    };
    let wait_live = || wait_for_live(state_dir, since);
    let open_panel = || {
        let Some(panel) = crate::tray::panel::installed() else {
            return Err(format!(
                "no {} beside this agent",
                crate::tray::panel::BINARY
            ));
        };
        let names = std::env::vars_os().map(|(k, _)| k);
        let error = crate::tray::panel::command(panel, state_dir, brand, names).exec();
        Err(format!("{}: {error}", panel.display()))
    };
    let say = |line: &str| eprintln!("open: {line}");
    open_with(
        &Steps {
            running: &running,
            start_unit: &start_unit,
            spawn_run: &spawn_run,
            wait_live: &wait_live,
            open_panel: &open_panel,
            say: &say,
        },
        &unit,
    )
    .0
}

/// `hopsense-agent open` on Windows, what the Start-menu shortcut runs
/// (backlog 39): Quit lasted until the next logon, with nothing on the
/// desktop to start the agent again. The logon task is started when it is
/// this agent's on this folder (`autostart::task_runs`), else the agent on
/// its own, then the panel.
#[cfg(windows)]
pub fn open(brand: &crate::config::Brand, state_dir: &Path, custom: Option<&Path>) -> i32 {
    use std::process::{Command, Stdio};

    let task = crate::autostart::task_name(&brand.name);
    let since = SystemTime::now();
    let exe = std::env::current_exe();
    let running = || agent_running(state_dir);
    let start_unit = || {
        let exe = exe.as_ref().map_err(|e| e.to_string())?;
        let folder = custom.map(|p| p.display().to_string()).unwrap_or_default();
        crate::autostart::start_task(&brand.name, &exe.display().to_string(), &folder)
    };
    // Not waited for: the agent outlives this process, as the task's does.
    let spawn_run = || {
        let exe = exe.as_ref().map_err(|e| e.to_string())?;
        let mut cmd = Command::new(exe);
        if let Some(dir) = custom {
            cmd.arg("--state-dir").arg(dir);
        }
        cmd.arg("run")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn()
            .map(drop)
            .map_err(|e| format!("{}: {e}", exe.display()))
    };
    let wait_live = || wait_for_live(state_dir, since);
    let open_panel = || {
        let Some(panel) = crate::tray::panel::installed() else {
            return Err(format!(
                "no {} beside this agent",
                crate::tray::panel::BINARY
            ));
        };
        let names = std::env::vars_os().map(|(k, _)| k);
        crate::tray::panel::command(panel, state_dir, brand, names)
            .spawn()
            .map(drop)
            .map_err(|e| format!("{}: {e}", panel.display()))
    };
    let say = |line: &str| eprintln!("open: {line}");
    open_with(
        &Steps {
            running: &running,
            start_unit: &start_unit,
            spawn_run: &spawn_run,
            wait_live: &wait_live,
            open_panel: &open_panel,
            say: &say,
        },
        &task,
    )
    .0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// The steps as fakes that record what was asked of them, in order.
    struct Fake {
        calls: RefCell<Vec<&'static str>>,
    }

    impl Fake {
        fn new() -> Fake {
            Fake {
                calls: RefCell::new(Vec::new()),
            }
        }
        fn saw(&self, step: &'static str) {
            self.calls.borrow_mut().push(step);
        }
        fn calls(&self) -> Vec<&'static str> {
            self.calls.borrow().clone()
        }
    }

    /// The steps taken, in order, with "say" wherever a line was said.
    fn run_saying(
        running: bool,
        unit: Result<(), String>,
        alone: Result<(), String>,
        live: bool,
        panel: Result<(), String>,
    ) -> (i32, Vec<String>, Vec<&'static str>) {
        let fake = Fake::new();
        let (code, said) = open_with(
            &Steps {
                running: &|| {
                    fake.saw("running?");
                    running
                },
                start_unit: &|| {
                    fake.saw("start unit");
                    unit.clone()
                },
                spawn_run: &|| {
                    fake.saw("spawn run");
                    alone.clone()
                },
                wait_live: &|| {
                    fake.saw("wait live");
                    live
                },
                open_panel: &|| {
                    fake.saw("panel");
                    panel.clone()
                },
                say: &|_| fake.saw("say"),
            },
            "hopsense-agent.service",
        );
        (code, said, fake.calls())
    }

    /// The steps taken, in order.
    fn run(
        running: bool,
        unit: Result<(), String>,
        alone: Result<(), String>,
        live: bool,
        panel: Result<(), String>,
    ) -> (i32, Vec<String>, Vec<&'static str>) {
        let (code, said, mut calls) = run_saying(running, unit, alone, live, panel);
        calls.retain(|c| *c != "say");
        (code, said, calls)
    }

    /// On Linux the panel takes the process's place, so the lines kept to
    /// be said after it opened were never said: not "started …", not that
    /// the agent could not be started.
    #[test]
    fn each_line_is_said_before_the_panel_takes_the_process() {
        let (_, said, calls) = run_saying(false, Ok(()), Ok(()), false, Ok(()));
        assert_eq!(said.len(), 2, "{said:?}");
        assert_eq!(
            calls,
            ["running?", "start unit", "say", "wait live", "say", "panel"]
        );
        let (_, said, calls) = run_saying(
            false,
            Err("no bus".into()),
            Err("no such file".into()),
            true,
            Ok(()),
        );
        assert_eq!(said.len(), 1, "{said:?}");
        assert_eq!(
            calls,
            ["running?", "start unit", "spawn run", "say", "panel"]
        );
        let (_, said, calls) = run_saying(true, Ok(()), Ok(()), true, Err("no panel".into()));
        assert_eq!(said, ["no panel"]);
        assert_eq!(calls, ["running?", "panel", "say"], "a failure is said too");
    }

    #[test]
    fn a_running_agent_is_left_alone_and_the_panel_opens() {
        let (code, said, calls) = run(true, Ok(()), Ok(()), true, Ok(()));
        assert_eq!(calls, ["running?", "panel"]);
        assert_eq!(code, 0);
        assert!(said.is_empty(), "{said:?}");
    }

    #[test]
    fn a_stopped_agent_is_started_through_its_unit_before_the_panel() {
        let (code, said, calls) = run(false, Ok(()), Ok(()), true, Ok(()));
        assert_eq!(calls, ["running?", "start unit", "wait live", "panel"]);
        assert_eq!(code, 0);
        assert_eq!(said, ["started hopsense-agent.service"]);
    }

    #[test]
    fn with_no_unit_to_start_the_agent_is_started_on_its_own() {
        let (code, said, calls) = run(
            false,
            Err("Unit hopsense-agent.service not found.".into()),
            Ok(()),
            true,
            Ok(()),
        );
        assert_eq!(
            calls,
            ["running?", "start unit", "spawn run", "wait live", "panel"]
        );
        assert_eq!(code, 0);
        assert!(said[0].contains("started the agent on its own"), "{said:?}");
        assert!(said[0].contains("not found"), "the unit's reason is kept");
    }

    #[test]
    fn the_panel_opens_even_when_the_agent_could_not_be_started() {
        let (code, said, calls) = run(
            false,
            Err("no bus".into()),
            Err("no such file".into()),
            true,
            Ok(()),
        );
        assert_eq!(calls, ["running?", "start unit", "spawn run", "panel"]);
        assert_eq!(code, 0, "the panel itself says the agent is not running");
        assert!(said[0].contains("did not start"), "{said:?}");
    }

    #[test]
    fn a_slow_first_live_file_is_said_and_the_panel_opens_anyway() {
        let (code, said, calls) = run(false, Ok(()), Ok(()), false, Ok(()));
        assert_eq!(calls, ["running?", "start unit", "wait live", "panel"]);
        assert_eq!(code, 0);
        assert!(
            said[1].contains("has not written its state yet"),
            "{said:?}"
        );
    }

    #[test]
    fn a_panel_that_cannot_open_is_the_error() {
        let (code, said, _) = run(true, Ok(()), Ok(()), true, Err("no hopsense-panel".into()));
        assert_eq!(code, 1);
        assert_eq!(said, ["no hopsense-panel"]);
    }

    #[test]
    fn only_a_held_lock_is_a_running_agent() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!agent_running(dir.path()), "no lock file, no agent");
        let path = dir.path().join("agent.lock");
        std::fs::write(&path, "4242\n").unwrap();
        assert!(!agent_running(dir.path()), "a lock file nobody holds");
        let mut held = fd_lock::RwLock::new(std::fs::File::open(&path).unwrap());
        let guard = held.try_write().unwrap();
        assert!(agent_running(dir.path()), "held, as `run` holds it");
        drop(guard);
        assert!(!agent_running(dir.path()), "released when the agent stops");
    }

    #[test]
    fn a_live_file_counts_only_once_written_after_the_start() {
        let dir = tempfile::tempdir().unwrap();
        let before = SystemTime::now() - Duration::from_secs(60);
        assert!(!live_since(dir.path(), before), "no file yet");
        std::fs::write(dir.path().join("live.json"), "{}").unwrap();
        assert!(live_since(dir.path(), before));
        let after = SystemTime::now() + Duration::from_secs(60);
        assert!(
            !live_since(dir.path(), after),
            "a file from before the start is the stopped agent's"
        );
    }
}
