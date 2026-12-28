//! Start with the user's session, without administrator rights.
//!
//! Windows: a Task Scheduler logon task in the user's own context, with the
//! four defaults that are hostile to an always-on laptop agent cleared
//! (the 72-hour kill, AC-only start, stop on battery, no restart). macOS: a
//! LaunchAgent in `~/Library/LaunchAgents`, registered with `launchctl`;
//! Background Task Management may ask the user to allow it in Login Items
//! and offers no API to force that. Linux: a systemd user unit bound to the
//! graphical session, a desktop entry that opens the panel, and the icon
//! set, under the user's XDG directories (`linux` module below); since
//! 2026-09-12 Linux is a supported platform, not only the reference one.
//!
//! The generated XML, plist, unit and desktop entry are pure functions with
//! golden-file or content tests; Windows tests also register a disabled,
//! isolated task to exercise the protected file handoff, and the Linux
//! tests drive the install with recorded commands. Desktop lifecycle checks
//! are in `TESTING-WINDOWS.md`.

#![cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Install,
    Remove,
    Status,
}

impl Verb {
    pub fn parse(s: &str) -> Option<Verb> {
        match s {
            "install" => Some(Verb::Install),
            "remove" => Some(Verb::Remove),
            "status" => Some(Verb::Status),
            _ => None,
        }
    }
}

/// The read handle must close BEFORE TempPath attempts deletion. NamedTempFile
/// drops its path first, which fails when our handle deliberately denies delete.
#[cfg(any(windows, test))]
struct TaskFile {
    handle: std::fs::File,
    path: tempfile::TempPath,
}

/// Keep a verified read handle alive until Task Scheduler has read the XML.
/// The scheduler does not share write access, so the writer must close first.
/// Re-read the exact expected bytes under the final deny-write/deny-delete
/// handle: a replacement in the reopening gap is refused, not registered.
#[cfg(any(windows, test))]
fn with_task_file<T>(
    dir: &Path,
    xml: &str,
    consume: impl FnOnce(&Path) -> T,
) -> std::io::Result<T> {
    use std::io::Write;
    let named = tempfile::Builder::new()
        .prefix("hopsense-task-")
        .suffix(".xml")
        .rand_bytes(16)
        .make_in(dir, create_task_file)?;
    let (writer, path) = named.into_parts();
    // Same field order for failure during writing as for the read handoff.
    let mut writing = TaskFile {
        handle: writer,
        path,
    };
    let bytes: Vec<u8> = [0xff, 0xfe]
        .into_iter()
        .chain(xml.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    writing.handle.write_all(&bytes)?;
    writing.handle.flush()?;
    let TaskFile {
        handle: writer,
        path,
    } = writing;
    drop(writer);
    let sealed = pin_task_file(path, &bytes)?;
    Ok(consume(&sealed.path))
}

#[cfg(any(windows, test))]
fn create_task_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(any(windows, test))]
fn pin_task_file(path: tempfile::TempPath, expected: &[u8]) -> std::io::Result<TaskFile> {
    use std::io::{self, Read};
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 1;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let reader = options.open(&path)?;
    let mut sealed = TaskFile {
        handle: reader,
        path,
    };
    let metadata = sealed.handle.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("startup XML is not a regular file"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other(
                "startup XML was replaced by a reparse point",
            ));
        }
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut sealed.handle)
        .take(expected.len() as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes != expected {
        return Err(io::Error::other("startup XML changed before registration"));
    }
    Ok(sealed)
}

#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The scheduled task's name in the library.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn task_name(brand: &str) -> String {
    format!("{brand} Agent")
}

/// The logon task's arguments for `state_dir` (empty: the default).
#[cfg_attr(not(windows), allow(dead_code))]
fn task_args(state_dir: &str) -> String {
    if state_dir.is_empty() {
        "run".to_string()
    } else {
        format!("--state-dir \"{state_dir}\" run")
    }
}

/// Whether a registered task, as `schtasks /Query /XML` prints it, starts
/// this agent and nothing else: one action, `exe` (case aside, as Windows
/// paths are), with the arguments [`task_xml`] writes for `state_dir`. The
/// installer's rule for a task it may replace (`setup-flow.iss`), with the
/// state directory added, so `hopsense-agent open` never starts another
/// copy's agent, nor this one on another folder.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn task_runs(xml: &str, exe: &str, state_dir: &str) -> bool {
    let Some(actions) = between(xml, "<Actions", "</Actions>") else {
        return false;
    };
    let count = |tag: &str| actions.matches(&format!("<{tag}>")).count();
    let others = count("ComHandler") + count("SendEmail") + count("ShowMessage");
    if count("Exec") != 1 || others != 0 {
        return false;
    }
    let command = between(actions, "<Command>", "</Command>").map(xml_unescape);
    let args =
        between(actions, "<Arguments>", "</Arguments>").map_or_else(String::new, xml_unescape);
    command.is_some_and(|c| c.trim().eq_ignore_ascii_case(exe))
        && args.trim() == task_args(state_dir)
}

/// Whether a registered task, as `schtasks /Query /XML` prints it, is
/// enabled: the task's own `Enabled`, the one in its `Settings`. The logon
/// trigger carries an `Enabled` of its own, which disabling the task leaves
/// as it was. A `Settings` with no `Enabled` is the schema's default, true;
/// no `Settings`, or a value that is not an XML boolean, is `None`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn task_enabled(xml: &str) -> Option<bool> {
    let settings = between(xml, "<Settings>", "</Settings>")?;
    let Some(value) = between(settings, "<Enabled>", "</Enabled>") else {
        return Some(true);
    };
    match value.trim() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// The text between the first `open` and the `close` after it.
fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let from = s.find(open)? + open.len();
    let to = s[from..].find(close)? + from;
    Some(&s[from..to])
}

/// [`xml_escape`] undone, and the two entities Task Scheduler may write
/// that it does not.
fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Start this agent's logon task now (`schtasks /Run`), as `autostart
/// install` does after registering it: `hopsense-agent open` after Quit.
/// Only a task that [`task_runs`] this agent on `state_dir` is started.
#[cfg(windows)]
pub fn start_task(brand: &str, exe: &str, state_dir: &str) -> Result<(), String> {
    let name = task_name(brand);
    match platform::schtasks(&["/Query", "/TN", &name, "/XML"]) {
        Some((true, xml)) if task_runs(&xml, exe, state_dir) => {}
        Some((true, _)) => return Err(format!("the task '{name}' starts another copy")),
        Some((false, _)) => return Err(format!("no task '{name}'")),
        None => return Err("schtasks.exe could not complete within its limits".into()),
    }
    match platform::schtasks(&["/Run", "/TN", &name]) {
        Some((true, _)) => Ok(()),
        Some((false, out)) => Err(format!("schtasks: {}", out.trim())),
        None => Err("schtasks.exe could not complete within its limits".into()),
    }
}

/// The Task Scheduler XML for a logon task in the current user's context.
/// `user_id` is `DOMAIN\user` as `schtasks` expects; `exe` the installed
/// agent; `state_dir` the `--state-dir` it runs with (empty: the default).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn task_xml(brand: &str, exe: &str, user_id: &str, state_dir: &str) -> String {
    let args = task_args(state_dir);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.4" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>{brand}: measures this connection's quality in the background. Remove with the {brand} uninstaller or `hopsense-agent autostart remove`.</Description>
    <URI>\{name}</URI>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
      <Delay>PT30S</Delay>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <DisallowStartOnRemoteAppSession>false</DisallowStartOnRemoteAppSession>
    <UseUnifiedSchedulingEngine>true</UseUnifiedSchedulingEngine>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{args}</Arguments>
    </Exec>
  </Actions>
</Task>
"#,
        brand = xml_escape(brand),
        name = xml_escape(&task_name(brand)),
        user = xml_escape(user_id),
        exe = xml_escape(exe),
        args = xml_escape(&args),
    )
}

/// The LaunchAgent label: reverse-DNS, one per brand. Also the Windows
/// AppUserModelID (`desktop::app_user_model_id`).
pub fn launch_agent_label(slug: &str) -> String {
    format!("io.hopsense.{slug}")
}

/// `ProcessType` is `Standard`, not `Background`, since 2026-09-20: macOS
/// gives a background process low-priority, delay-based TCP and the
/// efficiency cores, and a MacBook Air's content checks read 26–68 Mbps all
/// day on a line a plain `curl` read at 200–300 — a `curl` under the same
/// policy read a quarter, three of three. A measurement agent that is
/// deprioritised measures its own throttling.
/// `KeepAlive` starts the agent again only when it did not exit cleanly,
/// since 2026-10-12: a plain `KeepAlive true` started it again after Quit
/// as well, so Quit did nothing a person could see. A crash, a panic or a
/// kill still brings it back; Quit lasts until the next login or until the
/// app is opened, as on Windows and Linux.
/// `~/Library/LaunchAgents/<label>.plist`: run at login, started again
/// after a failure, standard process type. `AssociatedBundleIdentifiers`
/// names the app the Login Items pane shows instead of "Item from
/// unidentified developer".
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn launch_agent_plist(
    slug: &str,
    exe: &str,
    state_dir: &str,
    log_path: &str,
    bundle_id: Option<&str>,
) -> String {
    let label = launch_agent_label(slug);
    // Inside an `.app`, the identifier is the bundle's own, read from it
    // rather than assumed, so Login Items names the application instead
    // of showing a bare executable path.
    let associated = bundle_id.unwrap_or(&label).to_string();
    let mut args = format!("      <string>{}</string>\n", xml_escape(exe));
    if !state_dir.is_empty() {
        args.push_str(&format!(
            "      <string>--state-dir</string>\n      <string>{}</string>\n",
            xml_escape(state_dir)
        ));
    }
    args.push_str("      <string>run</string>\n");
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{args}    </array>
    <key>RunAtLoad</key>
    <true/>
    {keep_alive}
    <key>ProcessType</key>
    <string>Standard</string>
    <key>AssociatedBundleIdentifiers</key>
    <string>{associated}</string>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
  </dict>
</plist>
"#,
        label = xml_escape(&label),
        keep_alive = KEEP_ALIVE_UNLESS_QUIT,
        associated = xml_escape(&associated),
        args = args,
        log = xml_escape(log_path),
    )
}

/// The plist an earlier install wrote says `ProcessType Background`
/// (until 2026-09-20) or keeps the agent alive after Quit (until
/// 2026-10-12); mend it on disk, and re-bootstrap a job launchd still runs
/// the old way, so the agent is a standard process and Quit stays quit.
/// Says what it did, or nothing when there was nothing to do.
#[cfg(target_os = "macos")]
pub fn leave_background(slug: &str, state_dir: &Path) -> Option<String> {
    platform::leave_background(slug, state_dir)
}

/// `KeepAlive` as every plist has said since 2026-10-12: started again
/// unless the exit was clean. Indented as [`launch_agent_plist`] writes it.
const KEEP_ALIVE_UNLESS_QUIT: &str = "<key>KeepAlive</key>\n    <dict>\n      <key>SuccessfulExit</key>\n      <false/>\n    </dict>";

/// `KeepAlive` as every plist said until 2026-10-12: started again after
/// any exit, Quit included.
const KEEP_ALIVE_ALWAYS: &str = "<key>KeepAlive</key>\n    <true/>";

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn repair_process_type(path: &Path) -> std::io::Result<bool> {
    const WAS: &str = "<key>ProcessType</key>\n    <string>Background</string>";
    const NOW: &str = "<key>ProcessType</key>\n    <string>Standard</string>";
    replace_in_plist(path, WAS, NOW)
}

/// The plist an earlier install wrote keeps the agent alive whatever its
/// exit; mend it on disk so a clean exit, Quit's, is the end of it. The
/// file only, like [`repair_process_type`]; `Ok(true)` when it was
/// rewritten.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn repair_keep_alive(path: &Path) -> std::io::Result<bool> {
    replace_in_plist(path, KEEP_ALIVE_ALWAYS, KEEP_ALIVE_UNLESS_QUIT)
}

/// Replace the first `was` in the plist at `path` with `now`; nothing when
/// there is no file, no `was`, or more than 64 KiB.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn replace_in_plist(path: &Path, was: &str, now: &str) -> std::io::Result<bool> {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let (bytes, truncated) = hopsense_core::wire::read_capped(&mut file, 64 * 1024)?;
    drop(file);
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(false);
    };
    if truncated || !text.contains(was) {
        return Ok(false);
    }
    let mended = text.replacen(was, now, 1);
    let tmp = path.with_extension("plist.tmp");
    std::fs::write(&tmp, mended)?;
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

/// `launchctl print`'s account of the job says this very process was
/// spawned as a background job: `pid = <ours>` and `spawn type =
/// background (5)` (2026-09-20, a Mac Studio's print; a Standard job
/// prints `spawn type = daemon (3)`). The spawn type
/// is launchd's `ProcessType`, applied at spawn as the task's own policy;
/// `setpriority`/`taskpolicy -B` clear only the external one and leave it
/// (`taskpolicy -B -p` on a MacBook Air moved nothing), so the only
/// way out is a re-bootstrap with the mended plist.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn spawned_background(print: &str, pid: u32) -> bool {
    let ours = print.lines().any(|l| l.trim() == format!("pid = {pid}"));
    let background = print
        .lines()
        .any(|l| l.trim().starts_with("spawn type = background"));
    ours && background
}

/// The plist on disk says `ProcessType Standard`: the condition for a
/// re-bootstrap, so a plist that could not be mended never makes a loop.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn says_standard(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    match hopsense_core::wire::read_capped(&mut file, 64 * 1024) {
        Ok((bytes, false)) => String::from_utf8(bytes)
            .is_ok_and(|t| t.contains("<key>ProcessType</key>\n    <string>Standard</string>")),
        _ => false,
    }
}

/// `launchctl print`'s account of the job says launchd keeps this very
/// process alive whatever its exit: `pid = <ours>` and `keepalive` among
/// its `properties`. On a Mac Studio (macOS 27.0.1, 2026-10-12) a plain
/// `KeepAlive true` printed `properties = keepalive | runatload | inferred
/// program`; `KeepAlive` with `SuccessfulExit false` printed no `keepalive`
/// there, and a job of that kind that exited 0 ran once in 20 s where one
/// that exited 1 ran seven times.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn kept_alive_always(print: &str, pid: u32) -> bool {
    let ours = print.lines().any(|l| l.trim() == format!("pid = {pid}"));
    let always = print.lines().any(|l| {
        l.trim()
            .strip_prefix("properties = ")
            .is_some_and(|p| p.split('|').any(|w| w.trim() == "keepalive"))
    });
    ours && always
}

/// The plist on disk keeps the agent alive only after a failure: with
/// [`says_standard`], the condition for a re-bootstrap.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn says_quit_stays(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    match hopsense_core::wire::read_capped(&mut file, 64 * 1024) {
        Ok((bytes, false)) => {
            String::from_utf8(bytes).is_ok_and(|t| t.contains(KEEP_ALIVE_UNLESS_QUIT))
        }
        _ => false,
    }
}

/// What the Windows logon task's query found (`platform::status`).
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Installed { detail: String },
    NotInstalled,
    Unknown { why: String },
}

/// The status a `schtasks /Query /XML` result says: `None` when it did not
/// complete within its limits.
#[cfg(any(windows, test))]
fn status_of(query: Option<(bool, String)>) -> Status {
    match query {
        Some((true, xml)) => Status::Installed {
            detail: match task_enabled(&xml) {
                Some(true) => "logon task registered and enabled".into(),
                Some(false) => "logon task registered but disabled".into(),
                None => "logon task registered; whether it is enabled could not be read".into(),
            },
        },
        Some((false, _)) => Status::NotInstalled,
        None => Status::Unknown {
            why: "schtasks.exe could not complete within its limits".into(),
        },
    }
}

/// Run the verb on this platform. Returns the process exit code and the
/// lines to print.
pub fn run(
    verb: Verb,
    brand: &str,
    slug: &str,
    exe: &Path,
    state_dir: Option<&Path>,
) -> (i32, Vec<String>) {
    let state_dir = state_dir
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // A binary inside an application bundle registers as the bundle: the
    // LaunchAgent runs the bundle's executable and names its identifier.
    // A bare binary (development, and every other platform) is unchanged.
    let bundle = crate::macbundle::bundle_of(exe);
    let (exe, bundle_id) = match &bundle {
        Some(b) => (b.exe.display().to_string(), Some(b.id.as_str())),
        None => (exe.display().to_string(), None),
    };
    platform::run(verb, brand, slug, &exe, &state_dir, bundle_id)
}

/// `autostart install --server`: a machine with no desktop, where the
/// agent starts at boot (a user unit, with linger). Linux only.
#[cfg(not(any(windows, target_os = "macos")))]
pub fn install_server(
    brand: &str,
    slug: &str,
    exe: &Path,
    state_dir: Option<&Path>,
) -> (i32, Vec<String>) {
    let state_dir = state_dir
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    platform::install_server(brand, slug, &exe.display().to_string(), &state_dir)
}

#[cfg(windows)]
mod platform {
    use super::*;
    use hopsense_core::platform::subprocess::run_bounded;
    use std::time::Duration;

    pub(super) fn schtasks(args: &[&str]) -> Option<(bool, String)> {
        let mut argv = vec!["schtasks.exe"];
        argv.extend_from_slice(args);
        let out = run_bounded(&argv, Duration::from_secs(10), 64 * 1024).ok()?;
        Some((out.success, out.stdout))
    }

    pub fn status(brand: &str) -> Status {
        status_of(schtasks(&["/Query", "/TN", &task_name(brand), "/XML"]))
    }

    pub fn run(
        verb: Verb,
        brand: &str,
        _slug: &str,
        exe: &str,
        state_dir: &str,
        _bundle_id: Option<&str>,
    ) -> (i32, Vec<String>) {
        match verb {
            Verb::Status => match status(brand) {
                Status::Installed { detail } => (0, vec![format!("installed: {detail}")]),
                Status::NotInstalled => (1, vec!["not installed".into()]),
                Status::Unknown { why } => (2, vec![format!("unknown: {why}")]),
            },
            Verb::Install => {
                let user = match (std::env::var("USERDOMAIN"), std::env::var("USERNAME")) {
                    (Ok(d), Ok(u)) => format!("{d}\\{u}"),
                    (_, Ok(u)) => u,
                    _ => return (2, vec!["cannot determine the user name".into()]),
                };
                let xml = task_xml(brand, exe, &user, state_dir);
                let r = match with_task_file(&std::env::temp_dir(), &xml, |path| {
                    schtasks(&[
                        "/Create",
                        "/TN",
                        &task_name(brand),
                        "/XML",
                        &path.display().to_string(),
                        "/F",
                    ])
                }) {
                    Ok(result) => result,
                    Err(e) => return (2, vec![format!("cannot prepare startup task: {e}")]),
                };
                match r {
                    Some((true, _)) => {
                        launch_result(brand, schtasks(&["/Run", "/TN", &task_name(brand)]))
                    }
                    Some((false, out)) => (1, vec![format!("schtasks refused: {}", out.trim())]),
                    None => (
                        2,
                        vec!["schtasks.exe could not complete within its limits".into()],
                    ),
                }
            }
            Verb::Remove => remove_task(brand, exe, state_dir, &mut |args| schtasks(args)),
        }
    }
}

/// What one `schtasks.exe` run said: whether it succeeded and its output,
/// or `None` when it did not complete within its limits.
#[cfg(any(windows, test))]
type Schtasks = Option<(bool, String)>;

/// `autostart remove` on Windows: stop the agent the logon task started,
/// then delete the task, so the verb means what it means on Linux and
/// macOS. Deleting a task leaves the program it started running, and the
/// uninstaller would then delete files under a running agent.
///
/// `schtasks /End` stops only the instance the task itself started, so the
/// agent is stopped by identity, never by its name, and only when the task
/// runs this agent on this folder ([`task_runs`]); another copy's agent is
/// left running. A task with nothing running has nothing to end, so what
/// `/End` answers never stops the removal; whether the agent is gone is
/// for the lock to say (`setup stopped`). The task is deleted whatever ran
/// it, as before. `schtasks` is passed in so the order is tested on every
/// platform.
#[cfg(any(windows, test))]
fn remove_task(
    brand: &str,
    exe: &str,
    state_dir: &str,
    schtasks: &mut dyn FnMut(&[&str]) -> Schtasks,
) -> (i32, Vec<String>) {
    let name = task_name(brand);
    let mut said = Vec::new();
    if let Some((true, xml)) = schtasks(&["/Query", "/TN", &name, "/XML"]) {
        if task_runs(&xml, exe, state_dir) {
            if let Some((true, _)) = schtasks(&["/End", "/TN", &name]) {
                said.push("Windows ended the logon task's agent, if it was running".into());
            }
        }
    }
    match schtasks(&["/Delete", "/TN", &name, "/F"]) {
        Some((true, _)) => {
            said.push("logon task removed".into());
            (0, said)
        }
        Some((false, out)) => {
            said.push(format!("schtasks: {}", out.trim()));
            (1, said)
        }
        None => {
            said.push("schtasks.exe could not complete within its limits".into());
            (2, said)
        }
    }
}

#[cfg(any(windows, test))]
fn launch_result(brand: &str, result: Option<(bool, String)>) -> (i32, Vec<String>) {
    match result {
        Some((true, _)) => (0, vec![format!(
            "logon task '{}' registered; Windows accepted the start request",
            task_name(brand)
        )]),
        Some((false, _)) => (1, vec![
            "logon task registered, but Windows refused to start it; retry autostart install and check Task Scheduler permissions".into()
        ]),
        None => (2, vec![
            "logon task registered, but the start request did not complete within its limits; retry autostart install".into()
        ]),
    }
}

/// The login item file and its text, `None` when it is not there (or no
/// home directory): what the first launch decides from (`macinstall`).
#[cfg(target_os = "macos")]
pub fn login_item_now(slug: &str) -> Option<(std::path::PathBuf, crate::macinstall::LoginFile)> {
    platform::login_item_now(slug)
}

/// The login item file alone, the way `autostart install` writes it, but
/// never bootstrapped: from a copy the person opened, a bootstrap would
/// start a second agent beside it, which loses the lock and which launchd
/// restarts for ever. It runs from the next login (`macinstall`).
#[cfg(target_os = "macos")]
pub fn write_login_item(
    brand: &str,
    slug: &str,
    exe: &str,
    bundle_id: Option<&str>,
) -> Result<std::path::PathBuf, String> {
    platform::write_login_item(brand, slug, exe, bundle_id)
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use hopsense_core::platform::subprocess::{RunError, run_bounded};
    use std::time::Duration;

    fn plist_path(slug: &str) -> Option<std::path::PathBuf> {
        Some(
            dirs::home_dir()?
                .join("Library/LaunchAgents")
                .join(format!("{}.plist", launch_agent_label(slug))),
        )
    }

    pub fn login_item_now(
        slug: &str,
    ) -> Option<(std::path::PathBuf, crate::macinstall::LoginFile)> {
        use crate::macinstall::LoginFile;
        let path = plist_path(slug)?;
        let file = match std::fs::File::open(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => LoginFile::Absent,
            Err(_) => LoginFile::Unreadable,
            Ok(mut f) => match hopsense_core::wire::read_capped(&mut f, 64 * 1024) {
                Ok((bytes, false)) => String::from_utf8(bytes)
                    .map(LoginFile::Text)
                    .unwrap_or(LoginFile::Unreadable),
                _ => LoginFile::Unreadable,
            },
        };
        Some((path, file))
    }

    pub fn write_login_item(
        brand: &str,
        slug: &str,
        exe: &str,
        bundle_id: Option<&str>,
    ) -> Result<std::path::PathBuf, String> {
        let path = plist_path(slug).ok_or("no home directory")?;
        let log = dirs::home_dir()
            .map(|h| h.join("Library/Logs").join(brand).join("launchd.log"))
            .unwrap_or_default();
        if let Some(p) = log.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        let plist = launch_agent_plist(slug, exe, "", &log.display().to_string(), bundle_id);
        hopsense_core::atomic::write(
            &path,
            plist.as_bytes(),
            hopsense_core::atomic::Claim::Replace,
        )
        .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(path)
    }

    /// If launchd spawned this agent as a background job (2026-09-20),
    /// or keeps it alive whatever its exit, Quit's included (2026-10-12),
    /// mend the plist and
    /// re-bootstrap the job so the next instance runs as the plist now
    /// says: `bootout` (which ends this one) then `bootstrap`, run by a
    /// detached shell in its own process group, which outlives the job as
    /// the updater does; `open` on the app if the bootstrap fails, so the
    /// agent is never left stopped. Only once the plist on disk says both
    /// Standard and started again only after a failure, and at most once an
    /// hour, so a launchd that ignored the plist cannot make a loop. Says
    /// what it did, or nothing when there was nothing to do.
    pub fn leave_background(slug: &str, state_dir: &Path) -> Option<String> {
        let target = format!("gui/{}/{}", uid(), launch_agent_label(slug));
        let path = plist_path(slug)?;
        // The file whoever started this process, so a copy opened by hand
        // leaves a plist the next login loads right.
        let kept = match super::repair_keep_alive(&path) {
            Ok(true) => {
                log::info!("launch agent: plist mended to start again only after a failure");
                true
            }
            Ok(false) => false,
            Err(e) => {
                log::warn!("launch agent: KeepAlive could not be mended: {e}");
                false
            }
        };
        let print = run_bounded(
            &["launchctl", "print", &target],
            Duration::from_secs(5),
            64 * 1024,
        )
        .ok()?;
        let pid = std::process::id();
        let background = print.success && super::spawned_background(&print.stdout, pid);
        let always = print.success && super::kept_alive_always(&print.stdout, pid);
        if !background && !always {
            return kept.then(|| "plist mended; Quit lasts from the next login".into());
        }
        let why = if background {
            "spawned as a background job"
        } else {
            "kept alive after any exit"
        };
        if background {
            match super::repair_process_type(&path) {
                Ok(true) => log::info!("launch agent: plist mended to ProcessType Standard"),
                Ok(false) => {}
                Err(e) => {
                    return Some(format!("{why}; the plist could not be mended: {e}"));
                }
            }
        }
        if !super::says_standard(&path) || !super::says_quit_stays(&path) {
            return Some(format!(
                "{why}; the plist does not say what it should, staying"
            ));
        }
        // One marker for both reasons: what it guards against is a loop of
        // re-bootstraps, whatever started it.
        let marker = state_dir.join("relaunched-standard");
        let recent = std::fs::metadata(&marker)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|d| d < Duration::from_secs(3600));
        if recent {
            return Some(format!("{why} again within the hour; staying"));
        }
        let _ = std::fs::write(&marker, b"");
        let bundle = std::env::current_exe().ok().and_then(|e| {
            e.ancestors()
                .nth(3)
                .filter(|b| b.extension().is_some_and(|x| x == "app"))
                .map(|b| b.to_path_buf())
        });
        // Arguments, never text in the script: paths hold whatever a home
        // directory holds. A bootstrap straight after the bootout fails
        // once ("Bootstrap failed: 5: Input/output error") and succeeds a
        // second later (a Mac Studio, 2026-09-20), hence the retries.
        // The app opened instead says `run`, as the job does: a bare launch
        // is a person's, and shows a window.
        let script = "sleep 1; /bin/launchctl bootout \"$1\"; \
for i in 1 2 3 4 5 6 7 8 9 10; do /bin/launchctl bootstrap \"$2\" \"$3\" && exit 0; sleep 1; done; \
[ -n \"$4\" ] && /usr/bin/open \"$4\" --args run";
        use std::os::unix::process::CommandExt;
        let spawned = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .arg("sh")
            .arg(&target)
            .arg(format!("gui/{}", uid()))
            .arg(&path)
            .arg(bundle.unwrap_or_default())
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match spawned {
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                Some(format!("{why}; re-bootstrapping as the plist now says"))
            }
            Err(e) => Some(format!("{why}; could not re-bootstrap: {e}")),
        }
    }

    fn uid() -> String {
        // SAFETY: getuid has no preconditions.
        unsafe { libc::getuid() }.to_string()
    }

    pub fn run(
        verb: Verb,
        brand: &str,
        slug: &str,
        exe: &str,
        state_dir: &str,
        bundle_id: Option<&str>,
    ) -> (i32, Vec<String>) {
        let Some(path) = plist_path(slug) else {
            return (2, vec!["no home directory".into()]);
        };
        let target = format!("gui/{}/{}", uid(), launch_agent_label(slug));
        match verb {
            Verb::Status => {
                if !path.exists() {
                    return (1, vec!["not installed".into()]);
                }
                let out = run_bounded(
                    &["launchctl", "print", &target],
                    Duration::from_secs(5),
                    256 * 1024,
                );
                match out {
                    Ok(o) if o.success => (0, vec!["installed: LaunchAgent loaded".into()]),
                    Ok(_) => (
                        1,
                        vec![format!(
                            "installed but not loaded: {} exists; if Login Items shows {brand} disabled, allow it there (Background Task Management has no API to re-enable)",
                            path.display()
                        )],
                    ),
                    Err(RunError::Spawn(_)) => (2, vec!["launchctl not found".into()]),
                    Err(e) => (2, vec![format!("launchctl: {e}")]),
                }
            }
            Verb::Install => {
                let log = dirs::home_dir()
                    .map(|h| h.join("Library/Logs").join(brand).join("launchd.log"))
                    .unwrap_or_default();
                if let Some(p) = log.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                let plist =
                    launch_agent_plist(slug, exe, state_dir, &log.display().to_string(), bundle_id);
                if let Some(p) = path.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                if let Err(e) = std::fs::write(&path, plist) {
                    return (2, vec![format!("cannot write {}: {e}", path.display())]);
                }
                let _ = run_bounded(
                    &["launchctl", "bootout", &target],
                    Duration::from_secs(5),
                    4096,
                );
                let out = run_bounded(
                    &[
                        "launchctl",
                        "bootstrap",
                        &format!("gui/{}", uid()),
                        &path.display().to_string(),
                    ],
                    Duration::from_secs(5),
                    4096,
                );
                match out {
                    Ok(o) if o.success => (
                        0,
                        vec![
                            format!("LaunchAgent {} written and loaded", path.display()),
                            format!(
                                "If macOS shows \"Software from {brand} added items that can run in the background\", that is this agent; it can be switched off in System Settings > General > Login Items. `launchctl bootstrap` reports success even when Background Task Management has disabled the item, so check `autostart status`."
                            ),
                        ],
                    ),
                    Ok(o) => (
                        1,
                        vec![format!(
                            "launchctl bootstrap failed; is the plist valid? {}",
                            o.stdout.trim()
                        )],
                    ),
                    Err(RunError::Spawn(_)) => (2, vec!["launchctl not found".into()]),
                    Err(e) => (2, vec![format!("launchctl: {e}")]),
                }
            }
            Verb::Remove => {
                let _ = run_bounded(
                    &["launchctl", "bootout", &target],
                    Duration::from_secs(5),
                    4096,
                );
                match std::fs::remove_file(&path) {
                    Ok(()) => (0, vec!["LaunchAgent removed".into()]),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        (0, vec!["not installed".into()])
                    }
                    Err(e) => (2, vec![format!("cannot remove {}: {e}", path.display())]),
                }
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use super::*;
    use hopsense_core::platform::subprocess::run_bounded;
    use std::time::Duration;

    pub fn run(
        verb: Verb,
        brand: &str,
        slug: &str,
        exe: &str,
        state_dir: &str,
        _bundle_id: Option<&str>,
    ) -> (i32, Vec<String>) {
        let Some(layout) = linux::Layout::from_env() else {
            return (2, vec!["no home directory".into()]);
        };
        // Ten seconds and 64 KiB: `systemctl --user` answers in milliseconds
        // or hangs on a bus that is not there, and the cache tools print
        // nothing worth keeping. The other tools get a megabyte: Omarchy's
        // shell answers with its whole config (`omarchy.rs`), a few KiB.
        let systemctl = |args: &[&str]| {
            let mut argv = vec!["systemctl", "--user"];
            argv.extend_from_slice(args);
            run_bounded(&argv, Duration::from_secs(10), 64 * 1024)
        };
        let tools = |argv: &[&str]| run_bounded(argv, Duration::from_secs(10), 1024 * 1024);
        // The published binary draws the tray; a build without it has no
        // icon to pin.
        let tray = cfg!(feature = "tray-linux").then(|| crate::tray::item_id(brand));
        linux::run_with(
            verb,
            brand,
            slug,
            Path::new(exe),
            state_dir,
            &layout,
            &systemctl,
            &tools,
            tray.as_deref(),
        )
    }

    pub fn install_server(
        brand: &str,
        slug: &str,
        exe: &str,
        state_dir: &str,
    ) -> (i32, Vec<String>) {
        let Some(layout) = linux::Layout::from_env() else {
            return (2, vec!["no home directory".into()]);
        };
        let systemctl = |args: &[&str]| {
            let mut argv = vec!["systemctl", "--user"];
            argv.extend_from_slice(args);
            run_bounded(&argv, Duration::from_secs(10), 64 * 1024)
        };
        let tools = |argv: &[&str]| run_bounded(argv, Duration::from_secs(10), 64 * 1024);
        linux::install_server(
            brand,
            slug,
            Path::new(exe),
            state_dir,
            &layout,
            &linux::this_user(),
            &systemctl,
            &tools,
        )
    }

    #[cfg(target_os = "linux")]
    pub fn share_tmp(slug: &str) -> Option<String> {
        let path = linux::Layout::from_env()?.unit_path(slug);
        match linux::mend_unit(&path) {
            Ok(false) => None,
            Ok(true) => {
                let reload = run_bounded(
                    &["systemctl", "--user", "daemon-reload"],
                    Duration::from_secs(10),
                    64 * 1024,
                );
                Some(if matches!(reload, Ok(ref o) if o.success) {
                    format!(
                        "{}: PrivateTmp taken out; the agent shares /tmp with the desktop from its next start",
                        path.display()
                    )
                } else {
                    format!(
                        "{}: PrivateTmp taken out; the user manager did not reload, so it applies once it does",
                        path.display()
                    )
                })
            }
            Err(e) => Some(format!(
                "{}: could not take PrivateTmp out: {e}",
                path.display()
            )),
        }
    }

    #[cfg(target_os = "linux")]
    pub fn open_from_entry(brand: &crate::config::Brand, state_dir: &Path) -> Option<String> {
        let path = linux::Layout::from_env()?.entry_path(&brand.slug);
        let exe = std::env::current_exe().ok()?;
        let panel = crate::tray::panel::beside(&exe)?;
        // The directory rides along only when it is not the default, as
        // `autostart install --state-dir` would have written it.
        let custom = if state_dir == crate::config::default_state_dir(&brand.slug) {
            String::new()
        } else {
            state_dir.display().to_string()
        };
        match linux::mend_entry(&path, &brand.name, &brand.slug, &exe, &panel, &custom) {
            Ok(false) => None,
            Ok(true) => Some(format!(
                "{}: opening {} now starts the agent first if it is not running",
                path.display(),
                brand.name
            )),
            Err(e) => Some(format!("{}: could not be rewritten: {e}", path.display())),
        }
    }
}

/// An entry an earlier `autostart install` wrote, which opened the panel
/// alone (until 2026-10-12), runs `<agent> open` instead, so opening the
/// application starts an agent stopped with Quit. Only an entry exactly as
/// install wrote it. Says what it did, or nothing when there was nothing
/// to do.
#[cfg(target_os = "linux")]
pub fn open_from_entry(brand: &crate::config::Brand, state_dir: &Path) -> Option<String> {
    platform::open_from_entry(brand, state_dir)
}

/// A unit an earlier `autostart install` wrote with `PrivateTmp=true` (until
/// 2026-10-08) loses the line, and the user manager is told to reload, so
/// the agent's next start (the next update's restart, or the next login)
/// shares `/tmp` with the desktop. Nothing running is touched. Says what it
/// did, or nothing when there was nothing to do.
#[cfg(target_os = "linux")]
pub fn share_tmp(slug: &str) -> Option<String> {
    platform::share_tmp(slug)
}

/// Linux: a systemd user unit bound to the graphical session, a desktop
/// entry that opens the panel, and the icon set, all under the user's own
/// XDG directories. No root and no system-wide unit, the same per-user
/// model as the Task Scheduler task and the LaunchAgent.
///
/// The commands are injected (`Runner`) so the file half is tested without
/// a user manager, which CI does not have either: when `systemctl --user`
/// cannot reach a bus, `install` still writes everything, says so in words
/// and exits 0, because the files are what the next graphical login needs.
#[cfg(not(any(windows, target_os = "macos")))]
pub mod linux {
    use super::Verb;
    use hopsense_core::atomic::{self, Claim};
    use hopsense_core::platform::subprocess::{Output, RunError};
    use std::path::{Path, PathBuf};

    /// Runs `systemctl --user <args>` (the first runner) or a whole argv
    /// (the second); production wraps `run_bounded`, tests record calls.
    pub type Runner<'a> = &'a dyn Fn(&[&str]) -> Result<Output, RunError>;

    /// The icon sizes the hicolor theme is given; the same mark the tray
    /// draws, from `tray::icon::app_icon`.
    pub const ICON_SIZES: [u32; 6] = [16, 32, 64, 128, 256, 512];

    /// Where the files go: `XDG_CONFIG_HOME` and `XDG_DATA_HOME`, or their
    /// defaults under the home directory.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Layout {
        pub config_home: PathBuf,
        pub data_home: PathBuf,
    }

    impl Layout {
        pub fn from_env() -> Option<Layout> {
            let home = dirs::home_dir()?;
            let xdg = |var: &str, default: PathBuf| {
                std::env::var_os(var)
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
                    .unwrap_or(default)
            };
            Some(Layout {
                config_home: xdg("XDG_CONFIG_HOME", home.join(".config")),
                data_home: xdg("XDG_DATA_HOME", home.join(".local/share")),
            })
        }

        pub fn unit_name(slug: &str) -> String {
            format!("{slug}-agent.service")
        }

        pub fn unit_path(&self, slug: &str) -> PathBuf {
            self.config_home
                .join("systemd/user")
                .join(Self::unit_name(slug))
        }

        pub fn applications(&self) -> PathBuf {
            self.data_home.join("applications")
        }

        pub fn entry_path(&self, slug: &str) -> PathBuf {
            self.applications().join(format!("{slug}.desktop"))
        }

        pub fn hicolor(&self) -> PathBuf {
            self.data_home.join("icons/hicolor")
        }

        pub fn icon_path(&self, slug: &str, size: u32) -> PathBuf {
            self.hicolor()
                .join(format!("{size}x{size}/apps"))
                .join(format!("{slug}.png"))
        }
    }

    /// A systemd command-line word: double-quoted, with the two characters
    /// that mean something inside the quotes escaped.
    pub fn unit_quote(s: &str) -> String {
        quoted(s, "\"\\")
    }

    /// A desktop-entry `Exec` argument, quoted the way the specification
    /// asks when the path carries a reserved character.
    pub fn exec_quote(s: &str) -> String {
        const RESERVED: &str = " \t\n\"'\\><~|&;$*?#()`";
        if !s.chars().any(|c| RESERVED.contains(c)) {
            return s.to_string();
        }
        quoted(s, "\"`$\\")
    }

    /// `s` in double quotes, with every character of `escaped` preceded
    /// by a backslash. (The quote is spelled as a string here, not a char
    /// literal: the egress scanner pairs bare `"` characters across the
    /// file, and a `'"'` in code makes it read the code between as text.)
    fn quoted(s: &str, escaped: &str) -> String {
        const QUOTE: &str = "\"";
        const BACKSLASH: &str = "\\";
        let mut out = String::with_capacity(s.len() + 2);
        out.push_str(QUOTE);
        for c in s.chars() {
            if escaped.contains(c) {
                out.push_str(BACKSLASH);
            }
            out.push(c);
        }
        out.push_str(QUOTE);
        out
    }

    /// The user unit. Bound to the graphical session because the published
    /// binary is the tray build: it draws an icon through the session bus
    /// and should go away with the desktop that hosts it. The agent keeps
    /// its own queue on disk, so a restart loses no measurement.
    ///
    /// No `PrivateTmp` since 2026-10-08:
    /// a browser the agent or its panel starts without a desktop portal
    /// shares the agent's mount namespace, and a private `/tmp` hid the
    /// running browser's singleton socket from it. A unit written before
    /// that loses the line at the agent's next start ([`mend_unit`]).
    /// `NoNewPrivileges` stays. The one program the agent may run that
    /// needs privileges is `ping(8)`, the development fallback for a host
    /// whose `net.ipv4.ping_group_range` refuses unprivileged ICMP sockets
    /// (`probe::ping_cmd`); systemd opens that range for every group by
    /// default since 243, so under a systemd user unit the agent's own
    /// sockets do the work. A browser no longer inherits it either: the
    /// portal and the user service start it from processes of their own.
    pub fn systemd_unit(brand: &str, exe: &Path, state_dir: &str) -> String {
        let mut exec = format!("{} run", unit_quote(&exe.display().to_string()));
        if !state_dir.is_empty() {
            exec.push_str(" --state-dir ");
            exec.push_str(&unit_quote(state_dir));
        }
        format!(
            "# {brand}, installed by `hopsense-agent autostart install`.\n\
             # Remove it with `hopsense-agent autostart remove`, not by hand.\n\
             [Unit]\n\
             Description={brand} agent\n\
             After=graphical-session.target\n\
             PartOf=graphical-session.target\n\
             \n\
             [Service]\n\
             Type=simple\n\
             ExecStart={exec}\n\
             Restart=on-failure\n\
             RestartSec=5\n\
             NoNewPrivileges=true\n\
             \n\
             [Install]\n\
             WantedBy=graphical-session.target\n"
        )
    }

    /// The second comment line of a server unit, which is how a later
    /// `autostart install` (the installer's, run again to update) knows to
    /// keep it one.
    pub const SERVER_MARK: &str =
        "# Server: starts at boot without a desktop (`autostart install --server`).";

    /// The user unit of a machine with no desktop: started by the user
    /// manager at boot (`default.target`, the manager kept running by
    /// linger), and the agent without the tray (`run --headless`), since
    /// no bar will ever host it. Everything else as [`systemd_unit`]: the
    /// same first line, so [`ours`] and [`mend_unit`] read it alike, and
    /// the same `ExecStart` prefix, so `linuxupdate::managed_by_unit`
    /// still installs this copy's updates and restarts this unit.
    pub fn server_unit(brand: &str, exe: &Path, state_dir: &str) -> String {
        let mut exec = format!("{} run --headless", unit_quote(&exe.display().to_string()));
        if !state_dir.is_empty() {
            exec.push_str(" --state-dir ");
            exec.push_str(&unit_quote(state_dir));
        }
        format!(
            "# {brand}, installed by `hopsense-agent autostart install`.\n\
             # Remove it with `hopsense-agent autostart remove`, not by hand.\n\
             {SERVER_MARK}\n\
             [Unit]\n\
             Description={brand} agent\n\
             \n\
             [Service]\n\
             Type=simple\n\
             ExecStart={exec}\n\
             Restart=on-failure\n\
             RestartSec=5\n\
             NoNewPrivileges=true\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n"
        )
    }

    /// Whether the unit at `path` is a server unit an `autostart install`
    /// wrote: ours by its first line and carrying [`SERVER_MARK`].
    pub fn is_server(path: &Path) -> bool {
        let Ok(mut file) = std::fs::File::open(path) else {
            return false;
        };
        let Ok((bytes, truncated)) = hopsense_core::wire::read_capped(&mut file, 64 * 1024) else {
            return false;
        };
        let text = String::from_utf8_lossy(&bytes);
        !truncated && ours(&text) && text.lines().any(|l| l == SERVER_MARK)
    }

    /// Where `systemctl --user enable` links a unit wanted by
    /// `default.target`; written by hand when no user manager answers, so
    /// the next boot starts the agent all the same.
    pub fn boot_link(layout: &Layout, slug: &str) -> PathBuf {
        layout
            .config_home
            .join("systemd/user/default.target.wants")
            .join(Layout::unit_name(slug))
    }

    /// `autostart install --server`: the server unit, the user manager kept
    /// running without a login (linger, which systemd lets a user set for
    /// themselves), the unit enabled and started. No desktop entry, no
    /// icons, no pin: nothing on such a machine would show them. `user` is
    /// this account's name, for `loginctl` and for the words.
    #[allow(clippy::too_many_arguments)]
    pub fn install_server(
        brand: &str,
        slug: &str,
        exe: &Path,
        state_dir: &str,
        layout: &Layout,
        user: &str,
        systemctl: Runner,
        tools: Runner,
    ) -> (i32, Vec<String>) {
        let unit_name = Layout::unit_name(slug);
        let unit = layout.unit_path(slug);
        if let Err(e) = write_file(&unit, server_unit(brand, exe, state_dir).as_bytes()) {
            return (2, vec![e]);
        }
        let mut lines = vec![format!(
            "wrote {} (starts at boot, no desktop)",
            unit.display()
        )];
        // Linger first: on a login with no user manager yet, enabling it
        // is what starts one.
        let lingering = |out: &Result<Output, RunError>| matches!(out, Ok(o) if o.success && o.stdout.trim() == "yes");
        let linger = if lingering(&tools(&[
            "loginctl",
            "show-user",
            user,
            "--property=Linger",
            "--value",
        ])) {
            true
        } else {
            matches!(tools(&["loginctl", "enable-linger", user]), Ok(o) if o.success)
        };
        let mut code = 0;
        if linger {
            lines.push(format!(
                "{user}'s services run without a login (linger is on)"
            ));
        } else {
            lines.push(format!(
                "could not keep {user}'s services running without a login; \
                 as an administrator run `sudo loginctl enable-linger {user}`, \
                 or the agent starts only while {user} is logged in"
            ));
            code = 1;
        }
        let reload = systemctl(&["daemon-reload"]);
        if reachable(&reload) {
            // `reenable` drops a desktop unit's link to the graphical
            // session and links the unit to `default.target` instead.
            match systemctl(&["reenable", &unit_name]) {
                Ok(o) if o.success => {}
                Ok(o) => {
                    lines.push(format!(
                        "systemctl --user reenable {unit_name} failed: {}",
                        o.stdout.trim()
                    ));
                    return (1, lines);
                }
                Err(e) => {
                    lines.push(format!("systemctl --user reenable {unit_name}: {e}"));
                    return (1, lines);
                }
            }
            match systemctl(&["start", &unit_name]) {
                Ok(o) if o.success => {
                    lines.push(format!(
                        "{unit_name} enabled and started; it starts at boot"
                    ));
                    (code, lines)
                }
                Ok(o) => {
                    lines.push(format!(
                        "{unit_name} enabled; systemctl --user start failed: {}",
                        o.stdout.trim()
                    ));
                    (1, lines)
                }
                Err(e) => {
                    lines.push(format!("{unit_name} enabled; systemctl --user start: {e}"));
                    (1, lines)
                }
            }
        } else {
            // No bus in this shell (`su` without a login, for one): the
            // link `enable` would make, by hand, and a desktop unit's link
            // to the graphical session taken away.
            let link = boot_link(layout, slug);
            let made = link
                .parent()
                .map(std::fs::create_dir_all)
                .unwrap_or(Ok(()))
                .and_then(|()| match std::fs::symlink_metadata(&link) {
                    Ok(_) => Ok(()),
                    Err(_) => std::os::unix::fs::symlink(format!("../{unit_name}"), &link),
                });
            if let Err(e) = made {
                lines.push(format!("cannot link {}: {e}", link.display()));
                return (2, lines);
            }
            let _ = remove_link(&desktop_link(layout, slug));
            lines.push(format!(
                "systemd --user is not reachable in this shell: {unit_name} is enabled and starts at the next boot; \
                 to start it now, log in as {user} and run `systemctl --user start {unit_name}`"
            ));
            (code, lines)
        }
    }

    /// Where `systemctl --user enable` links the desktop unit.
    fn desktop_link(layout: &Layout, slug: &str) -> PathBuf {
        layout
            .config_home
            .join("systemd/user/graphical-session.target.wants")
            .join(Layout::unit_name(slug))
    }

    /// Remove `path` only when it is a symbolic link: a link `enable`
    /// made, never a file somebody put there. `Ok(true)` removed.
    fn remove_link(path: &Path) -> Result<bool, String> {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.file_type().is_symlink() => remove_file(path),
            _ => Ok(false),
        }
    }

    /// This account's name for `loginctl` and the words, or its number,
    /// which `loginctl` takes as well.
    pub fn this_user() -> String {
        std::env::var("USER")
            .ok()
            .filter(|u| !u.is_empty() && !u.contains(char::is_whitespace))
            // SAFETY: getuid cannot fail.
            .unwrap_or_else(|| unsafe { libc::getuid() }.to_string())
    }

    /// The line every unit `autostart install` wrote until 2026-10-08
    /// carried, and that [`mend_unit`] takes out.
    const PRIVATE_TMP: &str = "PrivateTmp=true";

    /// Whether `unit` is one `autostart install` wrote, by its first line:
    /// a unit somebody wrote by hand is theirs, and nothing here edits it.
    fn ours(unit: &str) -> bool {
        unit.lines().next().is_some_and(|first| {
            first.starts_with("# ")
                && first.contains("installed by `hopsense-agent autostart install`")
        })
    }

    /// Take `PrivateTmp=true` out of a unit an earlier `autostart install`
    /// wrote, leaving every other line as it was. The file only: nothing
    /// running is touched, and the caller tells the user manager to reload.
    /// `Ok(true)` when the file was rewritten, `Ok(false)` when there was
    /// no file, nothing to take out, or the unit is not ours.
    ///
    /// Install rewrites the unit and the archive's `install.sh` restarts
    /// it, but an agent that updates itself only restarts the unit it has,
    /// so without this a unit from before 2026-10-08 would keep the line
    /// for good.
    pub fn mend_unit(path: &Path) -> std::io::Result<bool> {
        let mut file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let (bytes, truncated) = hopsense_core::wire::read_capped(&mut file, 64 * 1024)?;
        drop(file);
        let Ok(text) = String::from_utf8(bytes) else {
            return Ok(false);
        };
        if truncated || !ours(&text) || !text.lines().any(|l| l.trim() == PRIVATE_TMP) {
            return Ok(false);
        }
        let mended: String = text
            .lines()
            .filter(|l| l.trim() != PRIVATE_TMP)
            .map(|l| format!("{l}\n"))
            .collect();
        atomic::write(path, mended.as_bytes(), Claim::Replace)?;
        Ok(true)
    }

    /// The desktop entry runs `<agent> open` (`launcher.rs`): the panel,
    /// after starting the agent if it is not running
    /// (decided 2026-10-12). Until 2026-10-12 it opened the panel
    /// alone, on the grounds that the agent is a service already running;
    /// after Quit it was not, and nothing short of a new login or
    /// `systemctl --user start` brought it back.
    /// A custom state directory rides along, as it does in the unit.
    pub fn desktop_entry(brand: &str, slug: &str, agent: &Path, state_dir: &str) -> String {
        let mut exec = format!("{} open", exec_quote(&agent.display().to_string()));
        if !state_dir.is_empty() {
            exec.push_str(" --state-dir ");
            exec.push_str(&exec_quote(state_dir));
        }
        entry_with(brand, slug, &exec)
    }

    /// The entry `autostart install` wrote until 2026-10-12, which opened
    /// the panel directly. Kept to recognise one on disk ([`mend_entry`]).
    fn panel_entry(brand: &str, slug: &str, panel: &Path) -> String {
        entry_with(brand, slug, &exec_quote(&panel.display().to_string()))
    }

    fn entry_with(brand: &str, slug: &str, exec: &str) -> String {
        format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name={brand}\n\
             GenericName=Internet quality\n\
             Comment=Is it the Wi-Fi or the provider? {brand} measures both legs and says which.\n\
             Exec={exec}\n\
             Icon={slug}\n\
             Terminal=false\n\
             Categories=Network;Monitor;\n\
             Keywords=network;wifi;internet;latency;quality;\n\
             StartupNotify=false\n"
        )
    }

    /// Rewrite an entry an earlier `autostart install` wrote, which opened
    /// `panel` directly, to run `agent open`. Only one that is exactly what
    /// install wrote: an entry somebody edited is theirs. `Ok(true)` when
    /// the file was rewritten; launchers read it again on their own.
    pub fn mend_entry(
        path: &Path,
        brand: &str,
        slug: &str,
        agent: &Path,
        panel: &Path,
        state_dir: &str,
    ) -> std::io::Result<bool> {
        let mut file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let (bytes, truncated) = hopsense_core::wire::read_capped(&mut file, 64 * 1024)?;
        drop(file);
        if truncated || bytes != panel_entry(brand, slug, panel).as_bytes() {
            return Ok(false);
        }
        let entry = desktop_entry(brand, slug, agent, state_dir);
        atomic::write(path, entry.as_bytes(), Claim::Replace)?;
        Ok(true)
    }

    fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        atomic::write(path, bytes, Claim::Replace)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    /// `Ok(true)` removed, `Ok(false)` was not there.
    fn remove_file(path: &Path) -> Result<bool, String> {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(format!("cannot remove {}: {e}", path.display())),
        }
    }

    /// Whether `systemctl --user` answered at all: a manager that is not
    /// there fails every verb, and its complaint goes to stderr, which the
    /// bounded runner does not keep. An answer with nothing on stdout and a
    /// failure status is read as "no user manager in this session".
    fn reachable(out: &Result<Output, RunError>) -> bool {
        match out {
            Ok(o) => o.success || !o.stdout.trim().is_empty(),
            Err(_) => false,
        }
    }

    /// `tray` is the id of the icon this build draws (`tray::item_id`), or
    /// `None` for a build without the tray: a first install pins it to
    /// Omarchy's bar, and `remove` takes the pin out again (`omarchy.rs`).
    #[allow(clippy::too_many_arguments)]
    pub fn run_with(
        verb: Verb,
        brand: &str,
        slug: &str,
        exe: &Path,
        state_dir: &str,
        layout: &Layout,
        systemctl: Runner,
        tools: Runner,
        tray: Option<&str>,
    ) -> (i32, Vec<String>) {
        let unit_name = Layout::unit_name(slug);
        let unit = layout.unit_path(slug);
        let entry = layout.entry_path(slug);
        match verb {
            Verb::Install if is_server(&unit) => {
                // A server stays one: the one-line installer runs plain
                // `autostart install` again on every run, an update among
                // them, and a desktop unit there would never start.
                let user = this_user();
                let (code, mut lines) =
                    install_server(brand, slug, exe, state_dir, layout, &user, systemctl, tools);
                lines.insert(
                    0,
                    "kept as a server install, as it was (`autostart remove` first to make it a desktop one)"
                        .into(),
                );
                (code, lines)
            }
            Verb::Install => {
                let mut lines = Vec::new();
                // No unit yet: a first install, not a re-run over one. The
                // pin is a first install's only, so an icon the person
                // unpinned stays unpinned when the installer runs again.
                let first = !unit.exists();
                if let Err(e) = write_file(&unit, systemd_unit(brand, exe, state_dir).as_bytes()) {
                    return (2, vec![e]);
                }
                lines.push(format!("wrote {}", unit.display()));
                let mut entry_written = false;
                match crate::tray::panel::beside(exe) {
                    Some(panel) => {
                        let text = desktop_entry(brand, slug, exe, state_dir);
                        if let Err(e) = write_file(&entry, text.as_bytes()) {
                            return (2, vec![e]);
                        }
                        entry_written = true;
                        lines.push(format!(
                            "wrote {} (starts the agent if it is not running, then opens {})",
                            entry.display(),
                            panel.display()
                        ));
                    }
                    None => lines.push(format!(
                        "no {} beside {}: no desktop entry; the tray menu still opens the dashboard",
                        crate::tray::panel::BINARY,
                        exe.display()
                    )),
                }
                for size in ICON_SIZES {
                    let png = crate::png::encode_rgba(&crate::tray::icon::app_icon(size), size);
                    if let Err(e) = write_file(&layout.icon_path(slug, size), &png) {
                        return (2, vec![e]);
                    }
                }
                lines.push(format!("icons under {}", layout.hicolor().display()));
                // Best effort, and only when the tools exist: a missing cache
                // costs a stale launcher icon, not an install.
                let _ = tools(&[
                    "gtk-update-icon-cache",
                    "-q",
                    "-t",
                    &layout.hicolor().display().to_string(),
                ]);
                if entry_written {
                    let _ = tools(&[
                        "update-desktop-database",
                        "-q",
                        &layout.applications().display().to_string(),
                    ]);
                }
                // Before the start, so the icon first appears where it
                // stays, and before the early return, so an install with no
                // user manager pins it for the next session too.
                if first
                    && let Some(item) = tray
                    && let Some(line) = crate::omarchy::pin(item, brand, tools)
                {
                    lines.push(line);
                }
                let reload = systemctl(&["daemon-reload"]);
                if !reachable(&reload) {
                    lines.push(format!(
                        "systemd --user is not reachable in this session (no user manager, or not a graphical login): \
                         the unit is written and starts with the next graphical session; to start it now, \
                         run `systemctl --user enable --now {unit_name}` from that session"
                    ));
                    return (0, lines);
                }
                match systemctl(&["enable", "--now", &unit_name]) {
                    Ok(o) if o.success => {
                        lines.push(format!(
                            "{unit_name} enabled and started; it starts with your graphical session"
                        ));
                        (0, lines)
                    }
                    Ok(o) => {
                        lines.push(format!(
                            "systemctl --user enable --now {unit_name} failed: {}",
                            o.stdout.trim()
                        ));
                        (1, lines)
                    }
                    Err(e) => {
                        lines.push(format!("systemctl --user enable --now {unit_name}: {e}"));
                        (1, lines)
                    }
                }
            }
            Verb::Remove => {
                let mut removed = Vec::new();
                let server = is_server(&unit);
                if unit.exists() {
                    let _ = systemctl(&["disable", "--now", &unit_name]);
                }
                // `disable` takes the link away when a manager answers;
                // the one a server install made by hand without one, here.
                match remove_link(&boot_link(layout, slug)) {
                    Ok(true) => removed.push(boot_link(layout, slug)),
                    Ok(false) => {}
                    Err(e) => return (2, vec![e]),
                }
                for path in std::iter::once(unit.clone())
                    .chain(std::iter::once(entry.clone()))
                    .chain(ICON_SIZES.iter().map(|&s| layout.icon_path(slug, s)))
                {
                    match remove_file(&path) {
                        Ok(true) => removed.push(path),
                        Ok(false) => {}
                        Err(e) => return (2, vec![e]),
                    }
                }
                if removed.is_empty() {
                    return (0, vec!["not installed".into()]);
                }
                let _ = systemctl(&["daemon-reload"]);
                let _ = tools(&[
                    "gtk-update-icon-cache",
                    "-q",
                    "-t",
                    &layout.hicolor().display().to_string(),
                ]);
                let _ = tools(&[
                    "update-desktop-database",
                    "-q",
                    &layout.applications().display().to_string(),
                ]);
                let mut lines: Vec<String> = removed
                    .iter()
                    .map(|p| format!("removed {}", p.display()))
                    .collect();
                lines.extend(tray.and_then(|item| crate::omarchy::unpin(item, tools)));
                if server {
                    lines.push(format!(
                        "linger is left as it was; `loginctl disable-linger {}` turns it off",
                        this_user()
                    ));
                }
                lines.push(
                    "the running agent, if any, was stopped; the state directory is untouched"
                        .into(),
                );
                (0, lines)
            }
            Verb::Status => {
                if !unit.exists() {
                    return (1, vec!["not installed".into()]);
                }
                let enabled = systemctl(&["is-enabled", &unit_name]);
                let active = systemctl(&["is-active", &unit_name]);
                let mut lines = Vec::new();
                let code = if reachable(&enabled) || reachable(&active) {
                    let word = |r: &Result<Output, RunError>| match r {
                        Ok(o) if !o.stdout.trim().is_empty() => o.stdout.trim().to_string(),
                        _ => "unknown".to_string(),
                    };
                    let running = matches!(&active, Ok(o) if o.success);
                    lines.push(format!(
                        "installed: {} ({}, {})",
                        unit.display(),
                        word(&enabled),
                        word(&active)
                    ));
                    if running { 0 } else { 1 }
                } else {
                    lines.push(format!(
                        "installed: {} exists; systemd --user is not reachable in this session",
                        unit.display()
                    ));
                    1
                };
                if is_server(&unit) {
                    let user = this_user();
                    let linger = matches!(
                        tools(&["loginctl", "show-user", &user, "--property=Linger", "--value"]),
                        Ok(o) if o.success && o.stdout.trim() == "yes"
                    );
                    lines.push(format!(
                        "server: starts at boot without a desktop; linger {}",
                        if linger {
                            "on"
                        } else {
                            "off: it starts only while the user is logged in"
                        }
                    ));
                    return (if linger { code } else { 1 }, lines);
                }
                lines.push(if entry.exists() {
                    format!("desktop entry: {}", entry.display())
                } else {
                    "desktop entry: none (no panel beside the agent when it was installed)".into()
                });
                (code, lines)
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::RefCell;

        struct Fake {
            calls: RefCell<Vec<Vec<String>>>,
            answer: fn(&[&str]) -> Result<Output, RunError>,
        }

        impl Fake {
            fn new(answer: fn(&[&str]) -> Result<Output, RunError>) -> Fake {
                Fake {
                    calls: RefCell::new(Vec::new()),
                    answer,
                }
            }
            fn run(&self, args: &[&str]) -> Result<Output, RunError> {
                self.calls
                    .borrow_mut()
                    .push(args.iter().map(|s| s.to_string()).collect());
                (self.answer)(args)
            }
            fn saw(&self, prefix: &[&str]) -> bool {
                self.calls.borrow().iter().any(|c| {
                    c.iter()
                        .take(prefix.len())
                        .map(String::as_str)
                        .eq(prefix.iter().copied())
                })
            }
        }

        fn ok(_: &[&str]) -> Result<Output, RunError> {
            Ok(Output {
                stdout: String::new(),
                success: true,
            })
        }
        fn no_bus(_: &[&str]) -> Result<Output, RunError> {
            Ok(Output {
                stdout: String::new(),
                success: false,
            })
        }
        fn not_found(_: &[&str]) -> Result<Output, RunError> {
            Err(RunError::Spawn("No such file or directory".into()))
        }

        /// A fake install: the agent binary and, optionally, a panel beside it.
        fn installed_exe(dir: &Path, with_panel: bool) -> PathBuf {
            use std::os::unix::fs::PermissionsExt;
            let exe = dir.join("hopsense-agent");
            std::fs::write(&exe, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
            if with_panel {
                let panel = dir.join(crate::tray::panel::BINARY);
                std::fs::write(&panel, "#!/bin/sh\n").unwrap();
                std::fs::set_permissions(&panel, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            exe
        }

        fn layout_in(dir: &Path) -> Layout {
            Layout {
                config_home: dir.join("cfg"),
                data_home: dir.join("data"),
            }
        }

        /// Where install puts the entry, under `dir`, with its folder made.
        fn entry_in(dir: &Path) -> PathBuf {
            let path = layout_in(dir).entry_path("hopsense");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            path
        }

        /// `loginctl` answering that linger is off, and agreeing to set it.
        fn linger_off(args: &[&str]) -> Result<Output, RunError> {
            Ok(Output {
                stdout: if args.get(1) == Some(&"show-user") {
                    "no\n".into()
                } else {
                    String::new()
                },
                success: true,
            })
        }
        fn linger_on(_: &[&str]) -> Result<Output, RunError> {
            Ok(Output {
                stdout: "yes\n".into(),
                success: true,
            })
        }
        /// Linger off, and setting it refused (a polkit rule that asks for
        /// an administrator).
        fn linger_refused(args: &[&str]) -> Result<Output, RunError> {
            Ok(Output {
                stdout: if args.get(1) == Some(&"show-user") {
                    "no\n".into()
                } else {
                    String::new()
                },
                success: args.get(1) == Some(&"show-user"),
            })
        }

        fn server(dir: &Path, exe: &Path, ctl: &Fake, tools: &Fake) -> (i32, Vec<String>) {
            install_server(
                "HopSense",
                "hopsense",
                exe,
                "",
                &layout_in(dir),
                "ana",
                &|a| ctl.run(a),
                &|a| tools.run(a),
            )
        }

        fn verb(
            verb: Verb,
            dir: &Path,
            exe: &Path,
            ctl: &Fake,
            tools: &Fake,
        ) -> (i32, Vec<String>) {
            run_with(
                verb,
                "HopSense",
                "hopsense",
                exe,
                "",
                &layout_in(dir),
                &|a| ctl.run(a),
                &|a| tools.run(a),
                None,
            )
        }

        #[test]
        fn server_install_starts_at_boot_headless_with_nothing_for_a_desktop() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), true);
            let layout = layout_in(dir.path());
            let (ctl, tools) = (Fake::new(ok), Fake::new(linger_off));
            let (code, lines) = server(dir.path(), &exe, &ctl, &tools);
            assert_eq!(code, 0, "{lines:?}");
            let unit = std::fs::read_to_string(layout.unit_path("hopsense")).unwrap();
            assert!(
                unit.contains(&format!("ExecStart=\"{}\" run --headless\n", exe.display())),
                "{unit}"
            );
            assert!(unit.contains("WantedBy=default.target\n"), "{unit}");
            assert!(!unit.contains("graphical-session"), "{unit}");
            assert!(ours(&unit), "the first line is install's own");
            assert!(is_server(&layout.unit_path("hopsense")));
            // What `linuxupdate::managed_by_unit` looks for, so updates install.
            assert!(unit.contains(&format!(
                "ExecStart={} ",
                unit_quote(&exe.display().to_string())
            )));
            assert!(
                !layout.entry_path("hopsense").exists(),
                "no launcher entry on a server"
            );
            assert!(
                !layout.icon_path("hopsense", 64).exists(),
                "no icons on a server"
            );
            assert!(tools.saw(&["loginctl", "enable-linger", "ana"]));
            assert!(ctl.saw(&["daemon-reload"]));
            assert!(ctl.saw(&["reenable", "hopsense-agent.service"]));
            assert!(ctl.saw(&["start", "hopsense-agent.service"]));
            assert!(
                lines.iter().any(|l| l.contains("starts at boot")),
                "{lines:?}"
            );
        }

        #[test]
        fn server_install_leaves_linger_alone_when_it_is_on() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), false);
            let (ctl, tools) = (Fake::new(ok), Fake::new(linger_on));
            let (code, lines) = server(dir.path(), &exe, &ctl, &tools);
            assert_eq!(code, 0, "{lines:?}");
            assert!(!tools.saw(&["loginctl", "enable-linger"]));
        }

        #[test]
        fn server_install_says_what_an_administrator_runs_when_linger_is_refused() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), false);
            let (ctl, tools) = (Fake::new(ok), Fake::new(linger_refused));
            let (code, lines) = server(dir.path(), &exe, &ctl, &tools);
            assert_eq!(code, 1, "{lines:?}");
            assert!(
                lines
                    .iter()
                    .any(|l| l.contains("sudo loginctl enable-linger ana")),
                "{lines:?}"
            );
            // Still installed and started: it runs while ana is logged in.
            assert!(ctl.saw(&["start", "hopsense-agent.service"]));
        }

        #[test]
        fn server_install_without_a_user_manager_links_the_unit_for_the_next_boot() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), false);
            let layout = layout_in(dir.path());
            // A desktop install's link, left from before.
            let old = desktop_link(&layout, "hopsense");
            std::fs::create_dir_all(old.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink("../hopsense-agent.service", &old).unwrap();
            let (ctl, tools) = (Fake::new(no_bus), Fake::new(linger_on));
            let (code, lines) = server(dir.path(), &exe, &ctl, &tools);
            assert_eq!(code, 0, "{lines:?}");
            let link = boot_link(&layout, "hopsense");
            assert_eq!(
                std::fs::read_link(&link).unwrap(),
                Path::new("../hopsense-agent.service")
            );
            assert!(
                std::fs::symlink_metadata(&old).is_err(),
                "the graphical session's link is gone"
            );
            assert!(!ctl.saw(&["start"]), "nothing to start it through");
            assert!(lines.iter().any(|l| l.contains("next boot")), "{lines:?}");
            // Run again: the link is there already, and that is fine.
            assert_eq!(server(dir.path(), &exe, &ctl, &tools).0, 0);

            let (code, lines) = verb(Verb::Remove, dir.path(), &exe, &ctl, &tools);
            assert_eq!(code, 0, "{lines:?}");
            assert!(
                std::fs::symlink_metadata(&link).is_err(),
                "remove takes the link"
            );
            assert!(!layout.unit_path("hopsense").exists());
            assert!(
                lines.iter().any(|l| l.contains("disable-linger")),
                "{lines:?}"
            );
        }

        #[test]
        fn remove_leaves_a_file_at_the_boot_link_that_is_not_a_link() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), false);
            let link = boot_link(&layout_in(dir.path()), "hopsense");
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            std::fs::write(&link, "somebody's own\n").unwrap();
            let (ctl, tools) = (Fake::new(ok), Fake::new(not_found));
            let _ = verb(Verb::Remove, dir.path(), &exe, &ctl, &tools);
            assert_eq!(std::fs::read_to_string(&link).unwrap(), "somebody's own\n");
        }

        #[test]
        fn a_plain_install_over_a_server_unit_keeps_it_a_server() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), true);
            let layout = layout_in(dir.path());
            let (ctl, tools) = (Fake::new(ok), Fake::new(linger_on));
            assert_eq!(server(dir.path(), &exe, &ctl, &tools).0, 0);
            let (code, lines) = verb(Verb::Install, dir.path(), &exe, &ctl, &tools);
            assert_eq!(code, 0, "{lines:?}");
            assert!(is_server(&layout.unit_path("hopsense")));
            assert!(!layout.entry_path("hopsense").exists());
            assert!(lines[0].contains("kept as a server install"), "{lines:?}");

            let (code, lines) = verb(Verb::Status, dir.path(), &exe, &ctl, &tools);
            assert_eq!(code, 0, "{lines:?}");
            assert!(
                lines
                    .iter()
                    .any(|l| l.contains("server") && l.contains("linger on")),
                "{lines:?}"
            );
        }

        #[test]
        fn status_of_a_server_without_linger_is_not_healthy() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), false);
            let (ctl, tools) = (Fake::new(ok), Fake::new(linger_off));
            let _ = server(dir.path(), &exe, &ctl, &tools);
            let (code, lines) = verb(Verb::Status, dir.path(), &exe, &ctl, &tools);
            assert_eq!(code, 1, "{lines:?}");
            assert!(lines.iter().any(|l| l.contains("linger off")), "{lines:?}");
        }

        #[test]
        fn a_desktop_unit_is_not_a_server_and_mend_leaves_a_server_unit_alone() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), false);
            let unit = layout_in(dir.path()).unit_path("hopsense");
            std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
            std::fs::write(&unit, systemd_unit("HopSense", &exe, "")).unwrap();
            assert!(!is_server(&unit));
            // A hand-written unit carrying the mark is not ours.
            std::fs::write(&unit, format!("[Unit]\n{SERVER_MARK}\n")).unwrap();
            assert!(!is_server(&unit));
            std::fs::write(&unit, server_unit("HopSense", &exe, "/srv/hs")).unwrap();
            assert!(is_server(&unit));
            assert!(!mend_unit(&unit).unwrap());
            let text = std::fs::read_to_string(&unit).unwrap();
            assert!(
                text.contains(" run --headless --state-dir \"/srv/hs\"\n"),
                "{text}"
            );
        }

        #[test]
        fn install_writes_unit_entry_and_icons_and_remove_leaves_nothing() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), true);
            let layout = layout_in(dir.path());
            let ctl = Fake::new(ok);
            let tools = Fake::new(not_found);
            let (code, lines) = run_with(
                Verb::Install,
                "HopSense",
                "hopsense",
                &exe,
                "",
                &layout,
                &|a| ctl.run(a),
                &|a| tools.run(a),
                None,
            );
            assert_eq!(code, 0, "{lines:?}");
            let unit = std::fs::read_to_string(layout.unit_path("hopsense")).unwrap();
            assert!(
                unit.contains(&format!("ExecStart=\"{}\" run\n", exe.display())),
                "{unit}"
            );
            assert!(unit.contains("PartOf=graphical-session.target"));
            assert!(unit.contains("Restart=on-failure"));
            assert!(
                !unit.contains("--state-dir"),
                "the default state directory is not spelled out"
            );
            let entry = std::fs::read_to_string(layout.entry_path("hopsense")).unwrap();
            assert!(
                entry.contains(&format!("Exec={} open\n", exe.display())),
                "the entry starts the agent if it is not running, then the panel: {entry}"
            );
            assert!(entry.contains("Icon=hopsense\n"));
            for size in ICON_SIZES {
                let png = std::fs::read(layout.icon_path("hopsense", size)).unwrap();
                assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "{size}: not a PNG");
            }
            assert!(ctl.saw(&["daemon-reload"]));
            assert!(ctl.saw(&["enable", "--now", "hopsense-agent.service"]));
            assert!(
                lines.iter().any(|l| l.contains("enabled and started")),
                "{lines:?}"
            );

            let (code, lines) = run_with(
                Verb::Status,
                "HopSense",
                "hopsense",
                &exe,
                "",
                &layout,
                &|a| ctl.run(a),
                &|a| tools.run(a),
                None,
            );
            assert_eq!(code, 0, "{lines:?}");
            assert!(lines[0].starts_with("installed:"), "{lines:?}");

            let (code, lines) = run_with(
                Verb::Remove,
                "HopSense",
                "hopsense",
                &exe,
                "",
                &layout,
                &|a| ctl.run(a),
                &|a| tools.run(a),
                None,
            );
            assert_eq!(code, 0, "{lines:?}");
            assert!(ctl.saw(&["disable", "--now", "hopsense-agent.service"]));
            assert!(!layout.unit_path("hopsense").exists());
            assert!(!layout.entry_path("hopsense").exists());
            for size in ICON_SIZES {
                assert!(
                    !layout.icon_path("hopsense", size).exists(),
                    "{size} icon left behind"
                );
            }
            // Only our files: the directories, which others share, stay.
            assert!(layout.applications().exists());
            let (code, lines) = run_with(
                Verb::Status,
                "HopSense",
                "hopsense",
                &exe,
                "",
                &layout,
                &|a| ctl.run(a),
                &|a| tools.run(a),
                None,
            );
            assert_eq!((code, lines[0].as_str()), (1, "not installed"));
            let (code, lines) = run_with(
                Verb::Remove,
                "HopSense",
                "hopsense",
                &exe,
                "",
                &layout,
                &|a| ctl.run(a),
                &|a| tools.run(a),
                None,
            );
            assert_eq!((code, lines[0].as_str()), (0, "not installed"));
        }

        #[test]
        fn install_without_a_user_manager_still_writes_the_files_and_says_so() {
            for answer in [no_bus as fn(&[&str]) -> Result<Output, RunError>, not_found] {
                let dir = tempfile::tempdir().unwrap();
                let exe = installed_exe(dir.path(), false);
                let layout = layout_in(dir.path());
                let ctl = Fake::new(answer);
                let tools = Fake::new(not_found);
                let (code, lines) = run_with(
                    Verb::Install,
                    "HopSense",
                    "hopsense",
                    &exe,
                    "",
                    &layout,
                    &|a| ctl.run(a),
                    &|a| tools.run(a),
                    None,
                );
                assert_eq!(code, 0, "the files are the deliverable: {lines:?}");
                assert!(layout.unit_path("hopsense").exists());
                assert!(
                    lines
                        .iter()
                        .any(|l| l.contains("not reachable in this session")),
                    "{lines:?}"
                );
                assert!(
                    !ctl.saw(&["enable"]),
                    "no enable attempted on a manager that is not there"
                );
                let (code, lines) = run_with(
                    Verb::Status,
                    "HopSense",
                    "hopsense",
                    &exe,
                    "",
                    &layout,
                    &|a| ctl.run(a),
                    &|a| tools.run(a),
                    None,
                );
                assert_eq!(code, 1);
                assert!(lines[0].contains("not reachable"), "{lines:?}");
            }
        }

        #[test]
        fn install_without_a_panel_writes_no_desktop_entry() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), false);
            let layout = layout_in(dir.path());
            let ctl = Fake::new(ok);
            let tools = Fake::new(ok);
            let (code, lines) = run_with(
                Verb::Install,
                "HopSense",
                "hopsense",
                &exe,
                "",
                &layout,
                &|a| ctl.run(a),
                &|a| tools.run(a),
                None,
            );
            assert_eq!(code, 0);
            assert!(!layout.entry_path("hopsense").exists());
            assert!(
                lines.iter().any(|l| l.contains("no desktop entry")),
                "{lines:?}"
            );
            assert!(tools.saw(&["gtk-update-icon-cache"]));
            assert!(!tools.saw(&["update-desktop-database"]), "nothing to index");
        }

        #[test]
        fn an_enable_that_fails_on_a_reachable_manager_is_an_error() {
            fn reload_ok_enable_fails(args: &[&str]) -> Result<Output, RunError> {
                Ok(Output {
                    stdout: if args[0] == "enable" {
                        "Failed to enable unit".into()
                    } else {
                        String::new()
                    },
                    success: args[0] != "enable",
                })
            }
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), false);
            let layout = layout_in(dir.path());
            let ctl = Fake::new(reload_ok_enable_fails);
            let tools = Fake::new(not_found);
            let (code, lines) = run_with(
                Verb::Install,
                "HopSense",
                "hopsense",
                &exe,
                "",
                &layout,
                &|a| ctl.run(a),
                &|a| tools.run(a),
                None,
            );
            assert_eq!(code, 1, "{lines:?}");
            assert!(lines.last().unwrap().contains("Failed to enable unit"));
        }

        #[test]
        fn a_first_install_pins_the_icon_to_omarchys_bar_and_a_reinstall_does_not() {
            use crate::omarchy::TRAY;
            use crate::omarchy::fake::{Shell, bar};
            use serde_json::json;
            let item = crate::tray::item_id("HopSense");
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), true);
            let layout = layout_in(dir.path());
            let ctl = Fake::new(ok);
            let shell = Shell::with(Some(bar(json!({ "id": TRAY, "pinned": ["blueman"] }))));
            let install = || {
                run_with(
                    Verb::Install,
                    "HopSense",
                    "hopsense",
                    &exe,
                    "",
                    &layout,
                    &|a| ctl.run(a),
                    &|a| shell.run(a),
                    Some(&item),
                )
            };
            let (code, lines) = install();
            assert_eq!(code, 0, "{lines:?}");
            assert!(
                lines
                    .iter()
                    .any(|l| l.starts_with("pinned HopSense to Omarchy's bar")),
                "{lines:?}"
            );
            assert_eq!(
                shell.tray(),
                json!({ "id": TRAY, "pinned": ["blueman", item] }),
                "the icon added beside the one pinned already"
            );

            // The person unpins it, and the installer runs again over the
            // installed unit: it stays unpinned.
            shell
                .config
                .replace(Some(bar(json!({ "id": TRAY, "pinned": ["blueman"] }))));
            let before = shell.calls.borrow().len();
            let (code, lines) = install();
            assert_eq!(code, 0, "{lines:?}");
            assert!(
                shell.calls.borrow()[before..]
                    .iter()
                    .all(|c| c[0] != "omarchy-shell"),
                "a re-run must not look at the bar, let alone pin"
            );

            // Pinned again by hand, then removed: our pin goes, the other
            // icon's stays.
            shell.config.replace(Some(bar(
                json!({ "id": TRAY, "pinned": ["blueman", item] }),
            )));
            let (code, lines) = run_with(
                Verb::Remove,
                "HopSense",
                "hopsense",
                &exe,
                "",
                &layout,
                &|a| ctl.run(a),
                &|a| shell.run(a),
                Some(&item),
            );
            assert_eq!(code, 0, "{lines:?}");
            assert!(
                lines.iter().any(|l| l == "unpinned from Omarchy's bar"),
                "{lines:?}"
            );
            assert_eq!(shell.tray(), json!({ "id": TRAY, "pinned": ["blueman"] }));
        }

        #[test]
        fn a_build_without_the_tray_leaves_omarchys_bar_alone() {
            use crate::omarchy::TRAY;
            use crate::omarchy::fake::{Shell, bar};
            let item = crate::tray::item_id("HopSense");
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), true);
            let layout = layout_in(dir.path());
            let ctl = Fake::new(ok);
            let shell = Shell::with(Some(bar(
                serde_json::json!({ "id": TRAY, "pinned": [item] }),
            )));
            for verb in [Verb::Install, Verb::Remove] {
                let (code, lines) = run_with(
                    verb,
                    "HopSense",
                    "hopsense",
                    &exe,
                    "",
                    &layout,
                    &|a| ctl.run(a),
                    &|a| shell.run(a),
                    None,
                );
                assert_eq!(code, 0, "{lines:?}");
            }
            assert!(
                shell.calls.borrow().iter().all(|c| c[0] != "omarchy-shell"),
                "no icon, no pin"
            );
        }

        #[test]
        fn a_custom_state_dir_and_a_path_with_a_space_are_quoted_for_both_files() {
            let unit = systemd_unit(
                "HopSense",
                Path::new("/home/ana unicode/bin/hopsense-agent"),
                "/home/ana unicode/\"state\"",
            );
            assert!(unit.contains("ExecStart=\"/home/ana unicode/bin/hopsense-agent\" run --state-dir \"/home/ana unicode/\\\"state\\\"\"\n"), "{unit}");
            assert_eq!(
                exec_quote("/opt/hopsense/hopsense-panel"),
                "/opt/hopsense/hopsense-panel"
            );
            assert_eq!(
                exec_quote("/home/ana unicode/hopsense-panel"),
                "\"/home/ana unicode/hopsense-panel\""
            );
            assert_eq!(exec_quote("/x/$y`z\"\\"), "\"/x/\\$y\\`z\\\"\\\\\"");
            let entry = desktop_entry(
                "Acme",
                "acme",
                Path::new("/home/ana unicode/acme-agent"),
                "",
            );
            assert!(
                entry.contains("Exec=\"/home/ana unicode/acme-agent\" open\n"),
                "{entry}"
            );
            assert!(entry.contains("Name=Acme\n") && entry.contains("Icon=acme\n"));
            let entry = desktop_entry(
                "Acme",
                "acme",
                Path::new("/opt/acme/acme-agent"),
                "/home/ana unicode/state",
            );
            assert!(
                entry.contains(
                    "Exec=/opt/acme/acme-agent open --state-dir \"/home/ana unicode/state\"\n"
                ),
                "a custom state directory rides along, as in the unit: {entry}"
            );
        }

        #[test]
        fn an_entry_install_wrote_to_open_the_panel_now_starts_the_agent_first() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), true);
            let panel = dir.path().join(crate::tray::panel::BINARY);
            let path = entry_in(dir.path());
            std::fs::write(&path, panel_entry("HopSense", "hopsense", &panel)).unwrap();
            assert!(
                mend_entry(&path, "HopSense", "hopsense", &exe, &panel, "").unwrap(),
                "the entry every install before 2026-10-12 wrote is rewritten"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                desktop_entry("HopSense", "hopsense", &exe, ""),
                "exactly what install writes today"
            );
            assert!(
                !mend_entry(&path, "HopSense", "hopsense", &exe, &panel, "").unwrap(),
                "once: today's entry is left as it is"
            );
        }

        #[test]
        fn an_entry_somebody_edited_or_none_at_all_is_left_alone() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), true);
            let panel = dir.path().join(crate::tray::panel::BINARY);
            let path = entry_in(dir.path());
            assert!(!mend_entry(&path, "HopSense", "hopsense", &exe, &panel, "").unwrap());
            assert!(!path.exists(), "no entry is created");
            let edited = format!(
                "{}NoDisplay=true\n",
                panel_entry("HopSense", "hopsense", &panel)
            );
            std::fs::write(&path, &edited).unwrap();
            assert!(!mend_entry(&path, "HopSense", "hopsense", &exe, &panel, "").unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
            let elsewhere = panel_entry(
                "HopSense",
                "hopsense",
                Path::new("/opt/other/hopsense-panel"),
            );
            std::fs::write(&path, &elsewhere).unwrap();
            assert!(
                !mend_entry(&path, "HopSense", "hopsense", &exe, &panel, "").unwrap(),
                "an entry for another copy's panel is that copy's"
            );
        }

        #[test]
        fn a_mended_entry_carries_a_custom_state_directory() {
            let dir = tempfile::tempdir().unwrap();
            let exe = installed_exe(dir.path(), true);
            let panel = dir.path().join(crate::tray::panel::BINARY);
            let path = entry_in(dir.path());
            std::fs::write(&path, panel_entry("HopSense", "hopsense", &panel)).unwrap();
            assert!(mend_entry(&path, "HopSense", "hopsense", &exe, &panel, "/srv/hs").unwrap());
            let entry = std::fs::read_to_string(&path).unwrap();
            assert!(
                entry.contains(&format!(
                    "Exec={} open --state-dir /srv/hs\n",
                    exe.display()
                )),
                "{entry}"
            );
        }

        #[test]
        fn the_layout_honours_xdg_and_names_files_by_slug() {
            let l = Layout {
                config_home: "/c".into(),
                data_home: "/d".into(),
            };
            assert_eq!(
                l.unit_path("acme"),
                PathBuf::from("/c/systemd/user/acme-agent.service")
            );
            assert_eq!(
                l.entry_path("acme"),
                PathBuf::from("/d/applications/acme.desktop")
            );
            assert_eq!(
                l.icon_path("acme", 64),
                PathBuf::from("/d/icons/hicolor/64x64/apps/acme.png")
            );
        }

        /// A browser started without a portal shares the agent's namespace,
        /// and a private /tmp hid the running browser from it (2026-10-08).
        #[test]
        fn the_unit_gives_the_agent_no_private_tmp_and_keeps_no_new_privileges() {
            let unit = systemd_unit("HopSense", Path::new("/opt/hopsense-agent"), "");
            assert!(!unit.contains("PrivateTmp"), "{unit}");
            assert!(unit.contains("\nNoNewPrivileges=true\n"), "{unit}");
        }

        /// The unit every install wrote until 2026-10-08, from today's
        /// generator plus the one line it had then.
        fn unit_before_2026_10_08(state_dir: &str) -> String {
            systemd_unit(
                "HopSense",
                Path::new("/home/ana/.local/bin/hopsense-agent"),
                state_dir,
            )
            .replace(
                "NoNewPrivileges=true\n",
                "NoNewPrivileges=true\nPrivateTmp=true\n",
            )
        }

        #[test]
        fn an_earlier_installs_unit_loses_private_tmp_and_nothing_else() {
            let dir = tempfile::tempdir().unwrap();
            for state_dir in ["", "/home/ana unicode/\"state\""] {
                let path = dir.path().join("hopsense-agent.service");
                std::fs::write(&path, unit_before_2026_10_08(state_dir)).unwrap();
                assert!(mend_unit(&path).unwrap());
                assert_eq!(
                    std::fs::read_to_string(&path).unwrap(),
                    systemd_unit(
                        "HopSense",
                        Path::new("/home/ana/.local/bin/hopsense-agent"),
                        state_dir
                    ),
                    "the mended unit is exactly what install writes today"
                );
                assert!(!mend_unit(&path).unwrap(), "nothing left to mend");
            }
        }

        /// The agent reloads the user manager after a mend, so a mend that
        /// found nothing must say so, every start.
        #[test]
        fn a_current_unit_or_no_unit_is_nothing_to_mend() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("hopsense-agent.service");
            assert!(!mend_unit(&path).unwrap());
            let today = systemd_unit("HopSense", Path::new("/opt/hopsense-agent"), "");
            std::fs::write(&path, &today).unwrap();
            assert!(!mend_unit(&path).unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), today);
        }

        /// A unit somebody wrote by hand under our name is theirs.
        #[test]
        fn a_unit_the_agent_did_not_write_is_left_alone() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("hopsense-agent.service");
            let theirs =
                "[Unit]\nDescription=mine\n\n[Service]\nExecStart=/x run\nPrivateTmp=true\n";
            std::fs::write(&path, theirs).unwrap();
            assert!(!mend_unit(&path).unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn registration_is_not_success_if_windows_refuses_the_start_request() {
        assert_eq!(
            super::launch_result("HopSense", Some((false, String::new()))).0,
            1
        );
        assert_eq!(super::launch_result("HopSense", None).0, 2);
        let accepted = super::launch_result("HopSense", Some((true, String::new())));
        assert_eq!(accepted.0, 0);
        assert!(accepted.1[0].contains("accepted the start request"));
    }
    use super::*;

    #[test]
    fn task_file_is_complete_private_and_removed_after_a_failed_registration() {
        let dir = tempfile::tempdir().unwrap();
        let xml = task_xml("HopSense", r"C:\Users\Ana Unicode\agent.exe", r"PC\ana", "");
        let mut seen = None;
        let result = with_task_file(dir.path(), &xml, |path| {
            seen = Some(path.to_owned());
            let bytes = std::fs::read(path).unwrap();
            assert_eq!(&bytes[..2], &[0xff, 0xfe]);
            let units: Vec<u16> = bytes[2..]
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            assert_eq!(String::from_utf16(&units).unwrap(), xml);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(
                    std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                    0o600
                );
            }
            Err::<(), _>("registration refused")
        })
        .unwrap();
        assert_eq!(result, Err("registration refused"));
        assert!(
            !seen.unwrap().exists(),
            "failed registration leaked its XML"
        );
    }

    #[test]
    fn simultaneous_registrations_never_share_a_file_or_touch_the_old_fixed_name() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("hopsense-task.xml");
        std::fs::write(&old, b"existing file").unwrap();
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|i| {
                    let dir = dir.path();
                    let barrier = &barrier;
                    scope.spawn(move || {
                        with_task_file(dir, &format!("task {i}"), |path| {
                            barrier.wait();
                            let contents = std::fs::read(path).unwrap();
                            assert_eq!(
                                contents,
                                [
                                    vec![0xff, 0xfe],
                                    format!("task {i}")
                                        .encode_utf16()
                                        .flat_map(u16::to_le_bytes)
                                        .collect()
                                ]
                                .concat()
                            );
                            path.to_owned()
                        })
                        .unwrap()
                    })
                })
                .collect();
            let paths: std::collections::HashSet<_> =
                handles.into_iter().map(|h| h.join().unwrap()).collect();
            assert_eq!(paths.len(), 8);
            assert!(paths.iter().all(|p| !p.exists()));
        });
        assert_eq!(std::fs::read(old).unwrap(), b"existing file");
    }

    #[test]
    fn a_replacement_or_extra_bytes_in_the_reopening_gap_are_refused_and_cleaned() {
        use std::io::Write;
        for replacement in [b"changed".as_slice(), b"expected plus extra", b""] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(replacement).unwrap();
            let path = file.into_temp_path();
            let name = path.to_path_buf();
            assert!(pin_task_file(path, b"expected").is_err());
            assert!(!name.exists(), "verification failure leaked its temporary");
        }
    }

    #[test]
    fn task_file_creation_refuses_an_occupied_path() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("existing.xml");
        std::fs::write(&victim, b"do not truncate").unwrap();
        assert_eq!(
            create_task_file(&victim).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(victim).unwrap(), b"do not truncate");
    }

    #[cfg(windows)]
    #[test]
    fn task_file_cannot_be_rewritten_renamed_or_deleted_while_scheduler_reads() {
        let dir = tempfile::tempdir().unwrap();
        with_task_file(dir.path(), "original", |path| {
            assert!(
                std::fs::read(path).is_ok(),
                "the scheduler must be able to read"
            );
            assert!(std::fs::write(path, b"replacement").is_err());
            assert!(std::fs::rename(path, dir.path().join("stolen.xml")).is_err());
            assert!(std::fs::remove_file(path).is_err());
        })
        .unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    // This creates one disabled, randomly named test task, never runs it,
    // and deletes only that task. It verifies schtasks can actually consume
    // the XML while our deny-write/deny-delete handle is still open, and
    // that the task's own setting, read back as Task Scheduler prints it,
    // says disabled while its logon trigger stays enabled.
    #[cfg(windows)]
    #[test]
    fn scheduler_can_read_the_protected_file_without_changing_the_installed_task() {
        let dir = tempfile::tempdir().unwrap();
        let brand = format!(
            "HopSense Test {}",
            dir.path().file_name().unwrap().to_string_lossy()
        );
        let name = task_name(&brand);
        let user = format!(
            "{}\\{}",
            std::env::var("USERDOMAIN").unwrap(),
            std::env::var("USERNAME").unwrap()
        );
        let command = Path::new(&std::env::var("SystemRoot").unwrap()).join("System32/cmd.exe");
        let xml = with_task_enabled(
            &task_xml(&brand, &command.to_string_lossy(), &user, ""),
            false,
        )
        .replace(
            "<Arguments>run</Arguments>",
            "<Arguments>/c exit 0</Arguments>",
        );
        let registered = with_task_file(dir.path(), &xml, |path| {
            platform::schtasks(&["/Create", "/TN", &name, "/XML", &path.to_string_lossy()])
        })
        .unwrap();
        assert!(
            matches!(registered, Some((true, _))),
            "scheduler could not read the protected XML: {registered:?}"
        );
        let printed = platform::schtasks(&["/Query", "/TN", &name, "/XML"]);
        // Delete before asserting anything else so an assertion cannot leave
        // the disabled fixture behind. /Create never uses /F for this test.
        let removed = platform::schtasks(&["/Delete", "/TN", &name, "/F"]);
        assert!(
            matches!(removed, Some((true, _))),
            "could not clean up disabled test task {name}: {removed:?}"
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        let Some((true, printed)) = printed else {
            panic!("could not read the test task back: {printed:?}");
        };
        assert_eq!(task_enabled(&printed), Some(false), "{printed}");
        assert_eq!(
            status_of(Some((true, printed))),
            Status::Installed {
                detail: "logon task registered but disabled".into()
            }
        );
    }

    #[test]
    fn task_xml_matches_the_golden_file_and_clears_the_hostile_defaults() {
        let xml = task_xml(
            "HopSense",
            r"C:\Users\ana\AppData\Local\Programs\HopSense\hopsense-agent.exe",
            r"LAPTOP\ana",
            "",
        );
        let golden = include_str!("../tests/fixtures/task.xml").replace("\r\n", "\n");
        assert_eq!(
            xml, golden,
            "the task XML changed: update the golden file deliberately"
        );
        for must in [
            "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
            "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
            "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
            "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
            "<LogonType>InteractiveToken</LogonType>",
            "<RunLevel>LeastPrivilege</RunLevel>",
            "<Count>999</Count>",
            "<Priority>7</Priority>",
            "<Hidden>false</Hidden>",
        ] {
            assert!(xml.contains(must), "missing {must}");
        }
        assert!(
            !xml.contains("HighestAvailable"),
            "never asks for elevation"
        );
        // A state dir and odd characters are escaped, not injected.
        let xml = task_xml("A&B", r"C:\p q\a.exe", r"D\u", r"C:\st<ate>");
        assert!(xml.contains("<Description>A&amp;B:"));
        assert!(xml.contains("--state-dir &quot;C:\\st&lt;ate&gt;&quot; run"));
    }

    #[test]
    fn task_xml_escapes_a_path_with_a_quote_and_a_space() {
        // A user name or install path is never formatted into a command
        // string: schtasks gets the XML file as its own argv element, and
        // inside the XML every interpolated value is escaped.
        // A double quote written as an escape, so the egress scanner's
        // string-literal pairing is not thrown off by a raw one.
        let q = '\u{22}';
        let exe = format!(
            "C:\\Users\\O'Brien {q}Jo{q}\\AppData\\Local\\Programs\\HopSense\\hopsense-agent.exe"
        );
        let user = format!("LAPTOP\\jo {q}the{q} o'brien");
        let state = format!("C:\\st ate\\{q}dir{q}");
        let xml = task_xml("HopSense", &exe, &user, &state);
        assert!(
            xml.contains("<Command>C:\\Users\\O'Brien &quot;Jo&quot;\\AppData\\Local\\Programs\\HopSense\\hopsense-agent.exe</Command>"),
            "{xml}"
        );
        assert!(xml.contains("<UserId>LAPTOP\\jo &quot;the&quot; o'brien</UserId>"));
        assert!(xml.contains(
            "<Arguments>--state-dir &quot;C:\\st ate\\&quot;dir&quot;&quot; run</Arguments>"
        ));
        // No raw quote from the inputs survives (the XML's own attributes,
        // `id="Author"` and `Context="Author"`, are the only quotes left).
        let body = xml.split("<RegistrationInfo>").nth(1).unwrap();
        for leaked in [
            format!("{q}Jo{q}"),
            format!("{q}the{q}"),
            format!("{q}dir{q}"),
        ] {
            assert!(
                !body.contains(&leaked),
                "a raw quote leaked into the XML: {body}"
            );
        }
        assert_eq!(
            body.matches(q).count(),
            4,
            "exactly the two attributes' quotes"
        );
        assert!(!xml.contains("<script"), "nothing but the fields we wrote");
    }

    /// `hopsense-agent open` starts the logon task only when it is this
    /// agent's on this folder: the installer's rule (one action, this
    /// executable, case aside), with the arguments too (backlog 39).
    #[test]
    fn open_starts_only_a_task_that_runs_this_agent_on_this_folder() {
        let q = '\u{22}';
        let exe = format!(
            "C:\\Users\\O'Brien {q}Jo{q}\\AppData\\Local\\Programs\\HopSense\\hopsense-agent.exe"
        );
        let state = format!("C:\\st ate\\{q}dir{q}");
        let ours = task_xml("HopSense", &exe, r"PC\jo", "");
        assert!(task_runs(&ours, &exe, ""), "written by autostart install");
        assert!(
            task_runs(&ours, &exe.to_uppercase(), ""),
            "a path's case is not a different path"
        );
        assert!(
            !task_runs(&ours, r"D:\Other\hopsense-agent.exe", ""),
            "another copy's"
        );
        assert!(
            !task_runs(&ours, &exe, &state),
            "this agent on another folder"
        );
        let custom = task_xml("HopSense", &exe, r"PC\jo", &state);
        assert!(task_runs(&custom, &exe, &state));
        assert!(!task_runs(&custom, &exe, ""));
        // A second action, or one of another kind, is not ours to start.
        let two = ours.replace(
            "</Exec>",
            "</Exec>\n    <Exec><Command>calc.exe</Command></Exec>",
        );
        assert!(!task_runs(&two, &exe, ""));
        let com = ours.replace(
            "</Actions>",
            "<ComHandler><ClassId>{0}</ClassId></ComHandler></Actions>",
        );
        assert!(!task_runs(&com, &exe, ""));
        // No arguments is not `run`, and no actions at all is nothing.
        let bare = ours.replace("<Arguments>run</Arguments>", "");
        assert!(!task_runs(&bare, &exe, ""));
        assert!(!task_runs("<Task></Task>", &exe, ""));
        assert!(!task_runs("", &exe, ""));
    }

    /// `xml` with the task's own `Settings/Enabled` set to `enabled` and the
    /// logon trigger's left as it is.
    fn with_task_enabled(xml: &str, enabled: bool) -> String {
        let from = xml.find("<Settings>").unwrap();
        let to = xml.find("</Settings>").unwrap();
        let settings = &xml[from..to];
        assert_eq!(settings.matches("<Enabled>true</Enabled>").count(), 1);
        let now = format!("<Enabled>{enabled}</Enabled>");
        format!(
            "{}{}{}",
            &xml[..from],
            settings.replace("<Enabled>true</Enabled>", &now),
            &xml[to..]
        )
    }

    fn detail(xml: &str) -> String {
        match status_of(Some((true, xml.to_string()))) {
            Status::Installed { detail } => detail,
            other => panic!("not installed: {other:?}"),
        }
    }

    /// Disabling the task (Task Scheduler, `schtasks /Change /DISABLE`, or
    /// the installer while it replaces the files) sets the task's own
    /// `Settings/Enabled` and leaves the logon trigger's `Enabled` as it
    /// was: the trigger's says nothing about the task.
    #[test]
    fn status_reads_the_tasks_own_enabled_setting_and_not_the_triggers() {
        let exe = r"C:\Users\ana\AppData\Local\Programs\HopSense\hopsense-agent.exe";
        let ours = task_xml("HopSense", exe, r"PC\ana", "");
        assert_eq!(detail(&ours), "logon task registered and enabled");
        let disabled = with_task_enabled(&ours, false);
        assert!(
            disabled.contains("<Enabled>true</Enabled>"),
            "the trigger is still enabled"
        );
        assert_eq!(detail(&disabled), "logon task registered but disabled");
        // A trigger disabled under an enabled task: the task is enabled.
        let trigger_off = ours.replacen("<Enabled>true</Enabled>", "<Enabled>false</Enabled>", 1);
        assert!(trigger_off.contains("<LogonTrigger>\n      <Enabled>false</Enabled>"));
        assert_eq!(detail(&trigger_off), "logon task registered and enabled");
        // The schema's default for a task with no `Enabled` of its own is
        // true, whatever the trigger says.
        let absent = with_task_enabled(&ours, true)
            .replace("    <Enabled>true</Enabled>\n    <Hidden>", "    <Hidden>");
        let absent = absent.replacen("<Enabled>true</Enabled>", "<Enabled>false</Enabled>", 1);
        assert_eq!(detail(&absent), "logon task registered and enabled");
        // No settings at all is a task this cannot read, not an enabled one.
        assert_eq!(
            detail(
                "<Task><Triggers><LogonTrigger><Enabled>true</Enabled></LogonTrigger></Triggers></Task>"
            ),
            "logon task registered; whether it is enabled could not be read"
        );
        assert_eq!(
            status_of(Some((false, String::new()))),
            Status::NotInstalled
        );
        assert!(matches!(status_of(None), Status::Unknown { .. }));
    }

    /// `autostart remove` on Windows stops the agent its logon task started
    /// before deleting the task, and only when the task runs this agent on
    /// this folder: `/End` stops the task's own instance, never a process
    /// found by name.
    #[test]
    fn remove_stops_this_agents_task_before_deleting_it_and_no_other() {
        let exe = r"C:\Users\ana\AppData\Local\Programs\HopSense\hopsense-agent.exe";
        let ours = task_xml("HopSense", exe, r"PC\ana", "");
        let theirs = task_xml("HopSense", r"D:\Other\hopsense-agent.exe", r"PC\ana", "");
        let on_folder = task_xml("HopSense", exe, r"PC\ana", r"C:\elsewhere");
        let run = |query: Option<(bool, String)>, end: Option<(bool, String)>| {
            let mut asked: Vec<String> = Vec::new();
            let result = remove_task("HopSense", exe, "", &mut |args: &[&str]| {
                asked.push(args.join(" "));
                match args[0] {
                    "/Query" => query.clone(),
                    "/End" => end.clone(),
                    _ => Some((true, String::new())),
                }
            });
            (result, asked)
        };
        let ((code, said), asked) = run(Some((true, ours.clone())), Some((true, String::new())));
        assert_eq!(code, 0);
        assert_eq!(
            asked,
            [
                "/Query /TN HopSense Agent /XML",
                "/End /TN HopSense Agent",
                "/Delete /TN HopSense Agent /F"
            ]
        );
        assert_eq!(
            said,
            [
                "Windows ended the logon task's agent, if it was running",
                "logon task removed"
            ]
        );
        // Not running: `/End` refuses, and the task still goes.
        let ((code, said), asked) = run(Some((true, ours)), Some((false, "not running".into())));
        assert_eq!(
            (code, said.as_slice()),
            (0, &["logon task removed".to_string()][..])
        );
        assert_eq!(asked.len(), 3);
        // Another copy's task, or this agent on another folder: its agent
        // is not stopped. The task is deleted, as it always was.
        for other in [theirs, on_folder] {
            let ((code, _), asked) = run(Some((true, other)), Some((true, String::new())));
            assert_eq!(code, 0);
            assert!(!asked.iter().any(|a| a.starts_with("/End")), "{asked:?}");
            assert_eq!(asked.last().unwrap(), "/Delete /TN HopSense Agent /F");
        }
        // No task, or a query that did not finish: nothing to stop, and the
        // delete says what it found.
        for query in [Some((false, String::new())), None] {
            let ((_, _), asked) = run(query, None);
            assert_eq!(
                asked,
                [
                    "/Query /TN HopSense Agent /XML",
                    "/Delete /TN HopSense Agent /F"
                ]
            );
        }
    }

    /// An earlier install's plist is mended on disk, once, and anything
    /// else is left alone (2026-09-20).
    #[test]
    fn an_installed_plist_saying_background_is_mended_to_standard() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("io.hopsense.hopsense.plist");
        let old = launch_agent_plist("hopsense", "/a", "", "/l", None)
            .replace("<string>Standard</string>", "<string>Background</string>");
        assert!(old.contains("Background"));
        std::fs::write(&path, &old).unwrap();
        assert!(repair_process_type(&path).unwrap());
        let mended = std::fs::read_to_string(&path).unwrap();
        assert!(mended.contains("<key>ProcessType</key>\n    <string>Standard</string>"));
        assert!(!mended.contains("Background</string>"));
        assert_eq!(mended, launch_agent_plist("hopsense", "/a", "", "/l", None));
        assert!(!repair_process_type(&path).unwrap(), "nothing left to mend");
        assert!(!dir.path().join("io.hopsense.hopsense.plist.tmp").exists());
        assert!(!repair_process_type(&dir.path().join("absent.plist")).unwrap());
        std::fs::write(&path, "not a plist at all").unwrap();
        assert!(!repair_process_type(&path).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "not a plist at all"
        );
    }

    /// An earlier install's plist, which started the agent again after
    /// Quit, is mended on disk once (2026-10-12).
    #[test]
    fn an_installed_plist_keeping_the_agent_alive_after_quit_is_mended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("io.hopsense.hopsense.plist");
        let today = launch_agent_plist("hopsense", "/a", "", "/l", None);
        let old = today.replace(KEEP_ALIVE_UNLESS_QUIT, KEEP_ALIVE_ALWAYS);
        assert_ne!(old, today);
        std::fs::write(&path, &old).unwrap();
        assert!(!says_quit_stays(&path));
        assert!(repair_keep_alive(&path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), today);
        assert!(says_quit_stays(&path));
        assert!(!repair_keep_alive(&path).unwrap(), "nothing left to mend");
        assert!(!dir.path().join("io.hopsense.hopsense.plist.tmp").exists());
        assert!(!repair_keep_alive(&dir.path().join("absent.plist")).unwrap());
        assert!(!says_quit_stays(&dir.path().join("absent.plist")));
        // Both mends together, as a plist from before 2026-09-20 needs.
        let oldest = old.replace("<string>Standard</string>", "<string>Background</string>");
        std::fs::write(&path, &oldest).unwrap();
        assert!(repair_process_type(&path).unwrap());
        assert!(repair_keep_alive(&path).unwrap());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), today);
    }

    /// launchd's own account says whether the loaded job still starts the
    /// agent again after any exit. The prints are a Mac Studio's
    /// (macOS 27.0.1, 2026-10-12), cut to the lines that matter.
    #[test]
    fn launchd_says_whether_it_keeps_this_process_alive_after_any_exit() {
        let always = "io.hopsense.hopsense = {\n\tstate = running\n\tpid = 45020\n\tspawn type = daemon (3)\n\tjetsamproperties category = daemon\n\tproperties = keepalive | runatload | inferred program\n}\n";
        assert!(kept_alive_always(always, 45020));
        assert!(!kept_alive_always(always, 45021), "another process's job");
        let unless_quit = "io.hopsense.hopsense = {\n\tstate = running\n\tpid = 45020\n\tsemaphores = {\n\t\tsuccessful exit => 0\n\t}\n\tjetsamproperties category = daemon\n\tproperties = runatload | inferred program\n}\n";
        assert!(!kept_alive_always(unless_quit, 45020));
        assert!(!kept_alive_always("Could not find service", 45020));
        assert!(
            !kept_alive_always("\tpid = 7\n\tjetsamproperties category = keepalive\n", 7),
            "only the properties line counts"
        );
    }

    /// launchd's own account of the job decides the re-bootstrap: this
    /// process, spawned as background (2026-09-20).
    #[test]
    fn launchd_says_whether_this_process_was_spawned_as_a_background_job() {
        let print = "io.hopsense.hopsense = {\n\tactive count = 1\n\tpath = /Users/ana/Library/LaunchAgents/io.hopsense.hopsense.plist\n\ttype = LaunchAgent\n\tstate = running\n\n\tpid = 14477\n\tprogram = /Applications/HopSense.app/Contents/MacOS/hopsense-agent\n\tspawn type = background (5)\n\tjetsam priority = 40\n}\n";
        assert!(spawned_background(print, 14477));
        assert!(!spawned_background(print, 14478), "another process's job");
        let standard = print.replace("spawn type = background (5)", "spawn type = daemon (3)");
        assert!(!spawned_background(&standard, 14477));
        assert!(!spawned_background("Could not find service", 14477));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.plist");
        std::fs::write(&path, launch_agent_plist("hopsense", "/a", "", "/l", None)).unwrap();
        assert!(says_standard(&path));
        std::fs::write(
            &path,
            launch_agent_plist("hopsense", "/a", "", "/l", None).replace("Standard", "Background"),
        )
        .unwrap();
        assert!(!says_standard(&path));
        assert!(!says_standard(&dir.path().join("absent")));
    }

    #[test]
    fn launch_agent_plist_matches_the_golden_file() {
        let plist = launch_agent_plist(
            "hopsense",
            "/Applications/HopSense/hopsense-agent",
            "",
            "/Users/ana/Library/Logs/HopSense/launchd.log",
            None,
        );
        let golden = include_str!("../tests/fixtures/launch-agent.plist").replace("\r\n", "\n");
        assert_eq!(
            plist, golden,
            "the plist changed: update the golden file deliberately"
        );
        // Started again after a failure, never after Quit (2026-10-12).
        assert!(plist.contains(KEEP_ALIVE_UNLESS_QUIT));
        assert!(!plist.contains(KEEP_ALIVE_ALWAYS));
        // A background process measures its own throttling (2026-09-20).
        assert!(plist.contains("<key>ProcessType</key>\n    <string>Standard</string>"));
        assert!(!plist.contains("Background</string>"));
        assert!(plist.contains("<key>AssociatedBundleIdentifiers</key>"));
        let with_dir = launch_agent_plist("acme", "/a", "/Users/x/state", "/l", None);
        assert!(
            with_dir
                .contains("<string>--state-dir</string>\n      <string>/Users/x/state</string>")
        );
        assert_eq!(
            launch_agent_label("acme"),
            format!("io.hopsense.{}", "acme")
        );
        assert_eq!(Verb::parse("install"), Some(Verb::Install));
        assert_eq!(Verb::parse("frobnicate"), None);
    }

    #[test]
    fn a_bundled_binary_registers_as_the_bundle() {
        // Login Items reads AssociatedBundleIdentifiers to decide what to
        // call the entry. Pointing it at the bundle turns "Item from an
        // unidentified developer" into the application's own name, and
        // the arguments must be the bundle's executable, not the copy the
        // user happened to run.
        let dir = tempfile::tempdir().unwrap();
        let contents = dir.path().join("HopSense.app/Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        let brand = crate::config::Brand {
            name: "HopSense".into(),
            slug: "hopsense".into(),
            tagline: String::new(),
            publisher: String::new(),
            default_sink: String::new(),
            updates: String::new(),
            website: String::new(),
            home_services: Vec::new(),
            engine: false,
            yield_to: Vec::new(),
        };
        std::fs::write(
            contents.join("Info.plist"),
            crate::macbundle::info_plist(&brand, "0.1.0", "hopsense-agent"),
        )
        .unwrap();
        let exe = contents.join("MacOS/hopsense-agent");
        std::fs::write(&exe, b"").unwrap();
        let b = crate::macbundle::bundle_of(&exe).unwrap();

        let plist = launch_agent_plist(
            "hopsense",
            &b.exe.display().to_string(),
            "",
            "/l",
            Some(&b.id),
        );
        assert!(
            plist.contains(&format!(
                "<key>AssociatedBundleIdentifiers</key>\n    <string>{}</string>",
                b.id
            )),
            "{plist}"
        );
        assert!(
            plist.contains(&format!("<string>{}</string>", b.exe.display())),
            "the bundle's own executable is what runs: {plist}"
        );
        // The label is still the LaunchAgent's, whatever the bundle says.
        assert!(plist.contains("<key>Label</key>\n    <string>io.hopsense.hopsense</string>"));
    }

    #[test]
    fn a_bare_binary_is_unchanged() {
        // The development path, and every non-macOS platform: no bundle,
        // so the identifier falls back to the label and the plist is the
        // golden file's.
        let plist = launch_agent_plist("hopsense", "/usr/local/bin/hopsense-agent", "", "/l", None);
        assert!(plist.contains(
            "<key>AssociatedBundleIdentifiers</key>\n    <string>io.hopsense.hopsense</string>"
        ));
        assert!(plist.contains("<string>/usr/local/bin/hopsense-agent</string>"));
    }
}
