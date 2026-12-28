//! `hopsense-agent uninstall`: this program off this computer, from a
//! terminal.
//!
//! The one-line web installer ends with `Undo: hopsense-agent uninstall`,
//! so the undo is the program's own, and it removes only what the program
//! can tell is its own. It asks first unless `--yes`, and every question is
//! asked before anything is done: an answer that never comes (the input
//! ends, Ctrl-C) changes nothing. Then, in this order:
//!
//! 1. **Leave the service, by default.** A removed program that stays
//!    enrolled leaves the service waiting for a computer that never reports
//!    again, so the question defaults to yes and `--yes` leaves. It is the
//!    leave `unenrol` does (`leave::cli::leave_now`), done while the key
//!    the service knows is still in place to sign the request. A leave that
//!    does not happen stops the removal, so it can be run again.
//! 2. **Stop the agent and take away its start with the session**, by
//!    `autostart remove` as it is: the systemd user unit, the desktop entry
//!    and the icons on Linux, the LaunchAgent on macOS. An agent that still
//!    holds its lock after that was started some other way, and nothing is
//!    deleted under it.
//! 3. **Delete the program, and only what is unmistakably ours**: on Linux
//!    the agent and the panel beside it, by name; on macOS the application
//!    bundle once its `Info.plist` carries our identifier, or the bare
//!    executable when it is in no bundle.
//! 4. **Keep the history unless asked**, by default and with `--yes`: it is
//!    the person's, and a reinstall continues it. A state directory named
//!    with `--state-dir`, or reached through a link, is never deleted here.
//!
//! Windows has its installer's own uninstaller (Settings > Apps), which
//! this command points to and does not imitate. Root is refused before
//! anything is read, as `install.sh` refuses it: the program is installed
//! for one user, and `sudo` would find another home, another service
//! manager and no enrolment, and leave behind files the user cannot remove.
//!
//! Everything outside the decisions is passed in ([`World`], and the paths
//! in [`Install`]), so every question and every refusal is tested on
//! temporary directories, with no terminal, service manager or network.

use std::path::{Path, PathBuf};

use hopsense_core::leave::Outcome;

use crate::leave::cli::Console;

/// The agent's executable: the one name this command deletes a file by.
const AGENT: &str = "hopsense-agent";

/// Which platform's removal this is. A value rather than a `cfg!`, so the
/// macOS rules are tested on every machine, as `macbundle`'s are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    /// Linux, and any other Unix the Linux half of `autostart` serves.
    Linux,
    Macos,
    Windows,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        }
    }
}

/// Whether this process has root's powers, as under `sudo`.
pub fn running_as_root() -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        false
    }
}

/// What is being removed, and from where.
pub struct Install<'a> {
    pub os: Os,
    /// Run as root ([`running_as_root`]): refused.
    pub as_root: bool,
    /// The brand's name, as the questions say it.
    pub brand: &'a str,
    /// The brand's slug, which names the bundle identifier.
    pub slug: &'a str,
    /// The running executable, as the system reports it.
    pub exe: &'a Path,
    pub state_dir: &'a Path,
    /// The state directory was named with `--state-dir`: it may be
    /// anywhere, so it is never deleted here.
    pub state_dir_given: bool,
    /// The home folder, where `skill install` put the assistants' copies
    /// of the skill (`skill.rs`); `None` when there is none.
    pub home: Option<&'a Path>,
}

/// Everything outside the decisions.
pub struct World<'a> {
    /// Leave the service, as `unenrol` does: `leave::cli::leave_now`
    /// outside tests.
    pub leave: &'a mut dyn FnMut(&Path, &mut Console<'_>) -> Result<Outcome, i32>,
    /// Stop the agent and take away what `autostart install` added:
    /// `autostart::run` with `Verb::Remove` outside tests. Its exit code and
    /// the lines it prints.
    pub unregister: &'a mut dyn FnMut() -> (i32, Vec<String>),
}

/// What the person chose, or `--yes` chose for them.
struct Choices {
    leave: bool,
    delete_history: bool,
}

/// The state directory, as far as deleting it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum History {
    /// Nothing there: no question, and nothing kept.
    Absent,
    /// The platform's own directory for this brand: deleted when asked.
    Ours,
    /// Named with `--state-dir`, reached through a link, or not an
    /// absolute path: the person's to delete. `remove_dir_all` on a link
    /// removes only the link, which would make "deleted" untrue.
    Theirs,
}

impl History {
    fn of(dir: &Path, given: bool) -> History {
        match std::fs::symlink_metadata(dir) {
            Err(_) => History::Absent,
            Ok(m) if m.is_dir() && !given && dir.is_absolute() => History::Ours,
            Ok(_) => History::Theirs,
        }
    }
}

/// One thing the program is made of, to delete.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Part {
    File(PathBuf),
    /// A macOS application bundle, deleted whole.
    Bundle(PathBuf),
}

impl Part {
    fn path(&self) -> &Path {
        match self {
            Part::File(p) | Part::Bundle(p) => p,
        }
    }

    fn delete(&self) -> std::io::Result<()> {
        match self {
            Part::File(p) => std::fs::remove_file(p),
            Part::Bundle(p) => std::fs::remove_dir_all(p),
        }
    }
}

/// `hopsense-agent uninstall`. Returns the exit code: 0 removed as asked;
/// 1 not removed, or not all of it, each line saying what; 2 refused, for
/// want of a confirmation off a terminal, as root, or on Windows.
pub fn run(
    yes: bool,
    install: &Install<'_>,
    console: &mut Console<'_>,
    world: &mut World<'_>,
) -> i32 {
    let brand = install.brand;
    // First, before even the enrolment is read: opening the history as
    // root can leave a file in it the agent may not open again.
    if install.as_root {
        let _ = writeln!(
            console.err,
            "Run this as your own user, not as root: {brand} is installed for one user, \
             in that user's home."
        );
        return 2;
    }
    // An enrolment that cannot be read cannot sign a leave either: that is
    // said, and the rest still goes.
    let service = match crate::leave::cli::enrolment(install.state_dir) {
        Ok(e) => e.map(|(_, service)| service),
        Err(e) => {
            if install.os != Os::Windows {
                let _ = writeln!(
                    console.err,
                    "This computer's enrolment could not be read ({e}), so no service is told."
                );
            }
            None
        }
    };
    if install.os == Os::Windows {
        // The uninstaller removes the logon task and the files and asks
        // about the history, but does not leave: say how to, first.
        let _ = writeln!(
            console.err,
            "On Windows, {brand} is removed in Settings > Apps, by its own uninstaller."
        );
        if let Some(service) = &service {
            let _ = writeln!(
                console.err,
                "To tell {service} first, run: hopsense-agent leave"
            );
        }
        return 2;
    }
    let history = History::of(install.state_dir, install.state_dir_given);
    let choices = if yes {
        Choices {
            leave: true,
            delete_history: false,
        }
    } else if !console.interactive {
        let _ = writeln!(
            console.err,
            "refusing to remove {brand} without confirmation: standard input is not a \
             terminal. Run this in a terminal, or pass --yes."
        );
        return 2;
    } else {
        match ask_all(console, brand, service.as_deref(), history == History::Ours) {
            Some(c) => c,
            None => {
                let _ = writeln!(console.out, "Nothing was changed.");
                return 1;
            }
        }
    };

    // The service first, while the key it knows is in place to sign.
    if let Some(service) = &service {
        if choices.leave {
            match (world.leave)(install.state_dir, console) {
                // The leave and what the service answered. The rest of a
                // leave's words are for someone who stays and enrols again.
                Ok(outcome) => {
                    for line in outcome.message.lines().take(2) {
                        let _ = writeln!(console.out, "{line}");
                    }
                }
                // Not enrolled after all: there is nobody left to tell.
                Err(3) => {}
                Err(_) => {
                    let _ = writeln!(
                        console.err,
                        "{brand} was not removed, so it can still leave {service}: run this again."
                    );
                    return 1;
                }
            }
        } else {
            let _ = writeln!(
                console.out,
                "Did not leave {service}: its account still lists this computer until it is \
                 removed there."
            );
        }
    }

    let (code, lines) = (world.unregister)();
    for line in &lines {
        let _ = if code == 0 {
            writeln!(console.out, "{line}")
        } else {
            writeln!(console.err, "{line}")
        };
    }
    if code != 0 {
        let _ = writeln!(
            console.err,
            "{brand} was not stopped and unregistered, so nothing was deleted."
        );
        return 1;
    }
    // `autostart remove` stops what the session started. A copy started
    // by hand still holds the lock, and would write into a deleted state
    // directory, or keep measuring from a deleted program.
    if let Some(pid) = still_running(install.state_dir) {
        let pid = pid.map(|p| format!(" (pid {p})")).unwrap_or_default();
        let _ = writeln!(
            console.err,
            "{brand} is still running{pid}, so nothing was deleted: quit it and run this again."
        );
        return 1;
    }

    let mut complete = true;
    match program(install.os, install.exe, install.slug) {
        Ok(parts) => {
            for part in parts {
                if let Err(e) = part.delete() {
                    let finder = match part {
                        Part::Bundle(_) => "; drag it to the Trash instead",
                        Part::File(_) => "",
                    };
                    let _ = writeln!(
                        console.err,
                        "Could not delete {}: {e}{finder}",
                        part.path().display()
                    );
                    complete = false;
                    break;
                }
                let _ = writeln!(console.out, "Deleted {}", part.path().display());
            }
        }
        Err(kept) => {
            let _ = writeln!(console.err, "{kept}");
            complete = false;
        }
    }
    // An assistant would load the skill for a program that is gone.
    if let Some(home) = install.home {
        match crate::skill::remove(home, install.state_dir) {
            Ok(lines) => {
                for line in lines.iter().filter(|l| l.starts_with("Removed")) {
                    let _ = writeln!(console.out, "{line}");
                }
            }
            Err(lines) => {
                for line in lines {
                    let _ = writeln!(console.err, "{line}");
                }
                complete = false;
            }
        }
    }
    // The app's own login item went with `autostart remove`; its note that
    // it wrote one goes too, so a copy installed again writes it again
    // (`macinstall`). Kept history or not, nothing else in the folder moves.
    let _ = std::fs::remove_file(install.state_dir.join(crate::macinstall::WROTE_LOGIN_ITEM));
    // The stopped agent's last half hour, in memory on Linux
    // (`statedir::live_dir`), goes with the program: it is no history.
    let live = hopsense_core::statedir::live_dir(install.state_dir);
    if live != install.state_dir {
        hopsense_core::statedir::remove_live_files(&live);
        let _ = std::fs::remove_dir(&live);
    }
    let dir = install.state_dir.display();
    match (history, choices.delete_history) {
        (History::Absent, _) => {}
        (History::Ours, true) => match std::fs::remove_dir_all(install.state_dir) {
            Ok(()) => {
                let _ = writeln!(console.out, "Deleted this computer's history: {dir}");
            }
            Err(e) => {
                let _ = writeln!(console.err, "Could not delete {dir}: {e}");
                complete = false;
            }
        },
        _ => {
            let _ = writeln!(console.out, "Kept: this computer's history in {dir}");
        }
    }
    if complete { 0 } else { 1 }
}

/// The questions, all of them before anything is done. `None`: the answer
/// was no, or the input ended, and nothing is done.
fn ask_all(
    console: &mut Console<'_>,
    brand: &str,
    service: Option<&str>,
    history: bool,
) -> Option<Choices> {
    if !ask(
        console,
        &format!("Remove {brand} from this computer?"),
        false,
    )? {
        return None;
    }
    let leave = match service {
        Some(service) => ask(console, &format!("Also leave {service}?"), true)?,
        None => false,
    };
    let delete_history = history
        && ask(
            console,
            "Delete this computer's measurement history too?",
            false,
        )?;
    Some(Choices {
        leave,
        delete_history,
    })
}

/// One question on the terminal. An empty answer is the default, `y`/`yes`
/// and `n`/`no` are themselves, and anything else is asked again rather
/// than guessed. `None` when the input ends: the person has gone.
fn ask(console: &mut Console<'_>, question: &str, default: bool) -> Option<bool> {
    let choices = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        let _ = write!(console.out, "{question} {choices} ");
        let _ = console.out.flush();
        let mut line = String::new();
        match console.input.read_line(&mut line) {
            Ok(0) | Err(_) => {
                let _ = writeln!(console.out);
                return None;
            }
            Ok(_) => {}
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "" => return Some(default),
            "y" | "yes" => return Some(true),
            "n" | "no" => return Some(false),
            _ => {
                let _ = writeln!(console.out, "Please answer y or n.");
            }
        }
    }
}

/// Whether an agent still holds this state directory's lock, with its pid
/// when the lock file names one. Opened without `create`: a directory with
/// no lock file has had no agent, and nothing is written into a directory
/// the person may be about to delete.
fn still_running(state_dir: &Path) -> Option<Option<u32>> {
    let path = state_dir.join("agent.lock");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .ok()?;
    let mut lock = fd_lock::RwLock::new(file);
    if lock.try_write().is_ok() {
        return None;
    }
    Some(
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| s.trim().parse().ok()),
    )
}

/// What deleting the program means here, decided from the disk just before
/// it is done: each part ours by its name or, for a bundle, by the
/// identifier it carries. `Err` says what is kept and why.
fn program(os: Os, exe: &Path, slug: &str) -> Result<Vec<Part>, String> {
    // macOS reports the path the program was started by, and a
    // `hopsense-agent` on a Mac's PATH is a link into the bundle: the
    // program is what the link resolves to. Linux reports that already.
    let real = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let mut parts = match os {
        Os::Linux => linux_parts(&real)?,
        Os::Macos => mac_parts(&real, slug)?,
        Os::Windows => return Err("On Windows, the uninstaller deletes the program.".into()),
    };
    // The link it was started by goes with what it pointed to.
    if real != exe && is_link(exe) && named_agent(exe) {
        parts.push(Part::File(exe.to_path_buf()));
    }
    Ok(parts)
}

/// Linux: the agent, by its name, and the panel beside it when there is
/// one, each with the copy the self-updater kept of the build it replaced
/// (`<name>.previous`, `linuxupdate.rs`). Nothing else in that directory is
/// ours to judge.
fn linux_parts(real: &Path) -> Result<Vec<Part>, String> {
    if !(named_agent(real) && is_file(real)) {
        return Err(not_ours(real));
    }
    let mut parts = vec![Part::File(real.to_path_buf())];
    let panel = crate::tray::panel::BINARY;
    for name in [
        panel.to_string(),
        format!("{AGENT}.previous"),
        format!("{panel}.previous"),
    ] {
        let file = real.with_file_name(name);
        if is_file(&file) {
            parts.push(Part::File(file));
        }
    }
    Ok(parts)
}

/// macOS: the whole bundle when the executable is inside one that carries
/// our identifier, the executable alone when it is in none, and nothing
/// when it is inside a bundle that cannot be told to be ours.
fn mac_parts(real: &Path, slug: &str) -> Result<Vec<Part>, String> {
    let ours = crate::autostart::launch_agent_label(slug);
    match crate::macbundle::bundle_of(real) {
        Some(b) if b.id == ours => Ok(vec![Part::Bundle(b.root)]),
        Some(b) => Err(format!(
            "Kept {}: its identifier is {}, not {ours}, so it is not deleted here.",
            b.root.display(),
            b.id
        )),
        None => match crate::macbundle::bundle_root(real) {
            Some(root) => Err(format!(
                "Kept {}: its identifier could not be read, so it is not deleted here.",
                root.display()
            )),
            None if named_agent(real) && is_file(real) => Ok(vec![Part::File(real.to_path_buf())]),
            None => Err(not_ours(real)),
        },
    }
}

fn not_ours(path: &Path) -> String {
    format!(
        "Kept {}: it is not a file named {AGENT}, so it is not deleted here.",
        path.display()
    )
}

fn named_agent(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == AGENT)
}

/// A regular file itself, not a link to one.
fn is_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    use hopsense_core::identity::Identity;
    use hopsense_core::store::Store;
    use hopsense_core::wire::{LeaveResponse, WireError};

    use crate::leave::{Failure, Left, perform_with};
    use crate::tray::panel::BINARY as PANEL;

    const NOW: i64 = 1_789_000_000;

    /// A computer with the program installed the Linux way, the agent and
    /// the panel in a directory beside a file that is not ours, and a state
    /// directory with a history, enrolled with Example ISP when asked.
    struct Computer {
        dir: tempfile::TempDir,
        exe: PathBuf,
        state: PathBuf,
        home: PathBuf,
    }

    impl Computer {
        fn new(enrolled: bool) -> Computer {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            for name in [
                AGENT,
                PANEL,
                "notes.txt",
                &format!("{AGENT}.previous"),
                &format!("{PANEL}.previous"),
            ] {
                std::fs::write(bin.join(name), name).unwrap();
            }
            let state = dir.path().join("state").join("hopsense");
            std::fs::create_dir_all(&state).unwrap();
            let store = Store::open(&state.join("history.db")).unwrap();
            if enrolled {
                let mut id = Identity::load_or_create(&state).unwrap();
                id.set_enrolment("d_01OLD", "https://sink.example").unwrap();
                store
                    .meta_set(crate::daemon::META_TENANT, "Example ISP")
                    .unwrap();
            }
            let home = dir.path().join("home");
            std::fs::create_dir_all(&home).unwrap();
            Computer {
                exe: bin.join(AGENT),
                state,
                home,
                dir,
            }
        }

        fn bin(&self, name: &str) -> PathBuf {
            self.dir.path().join("bin").join(name)
        }

        fn install(&self, os: Os) -> Install<'_> {
            Install {
                os,
                as_root: false,
                brand: "HopSense",
                slug: "hopsense",
                exe: &self.exe,
                state_dir: &self.state,
                state_dir_given: false,
                home: Some(&self.home),
            }
        }

        fn enrolled(&self) -> bool {
            Identity::load(&self.state)
                .unwrap()
                .is_some_and(|i| i.enrolled())
        }
    }

    /// `<apps>/<name>.app` with the agent and the panel inside it, and an
    /// `Info.plist` for the brand `slug` names (none for `None`). Returns
    /// the agent inside.
    fn bundle(apps: &Path, name: &str, slug: Option<&str>) -> PathBuf {
        let contents = apps.join(format!("{name}.app")).join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        if let Some(slug) = slug {
            let brand = crate::config::Brand {
                name: name.into(),
                slug: slug.into(),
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
                crate::macbundle::info_plist(&brand, "0.1.0", AGENT),
            )
            .unwrap();
        }
        for file in [AGENT, PANEL] {
            std::fs::write(contents.join("MacOS").join(file), file).unwrap();
        }
        contents.join("MacOS").join(AGENT)
    }

    /// What a run printed, and its exit code.
    struct Ran {
        code: i32,
        out: String,
        err: String,
    }

    /// `uninstall`, with `typed` at a terminal or no terminal at all
    /// (`None`). The leave is the real one, with the request to the service
    /// made by `direct`; `autostart remove` is `unregister`.
    fn uninstall(
        install: &Install<'_>,
        yes: bool,
        typed: Option<&str>,
        direct: &mut dyn FnMut(&Path, i64) -> Result<Left, Failure>,
        unregister: &mut dyn FnMut() -> (i32, Vec<String>),
    ) -> Ran {
        let mut input = std::io::Cursor::new(typed.unwrap_or_default().as_bytes().to_vec());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            yes,
            install,
            &mut Console {
                interactive: typed.is_some(),
                input: &mut input,
                out: &mut out,
                err: &mut err,
            },
            &mut World {
                leave: &mut |dir, console| {
                    crate::leave::cli::leave_now(
                        dir,
                        "HopSense",
                        console,
                        &mut crate::leave::cli::World {
                            now: &mut || NOW as f64,
                            sleep: &mut |_| panic!("no loop is running: nothing to wait for"),
                            direct: &mut *direct,
                        },
                    )
                },
                unregister,
            },
        );
        Ran {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }

    /// A service that confirms the leave.
    fn confirming(dir: &Path, now: i64) -> Result<Left, Failure> {
        perform_with(dir, now, |_, _, _| Ok(LeaveResponse { left: true }))
    }

    /// `autostart remove` that found its files and took them away.
    fn unregistered() -> (i32, Vec<String>) {
        (0, vec!["removed the start with the session".into()])
    }

    fn never_leaves(_: &Path, _: i64) -> Result<Left, Failure> {
        panic!("the service was told")
    }

    fn never_unregisters() -> (i32, Vec<String>) {
        panic!("the agent was stopped")
    }

    /// No is the default, and so is anything that never becomes an answer:
    /// the computer stays as it was.
    #[test]
    fn nothing_is_removed_or_left_unless_the_answer_is_yes() {
        for typed in ["", "\n", "n\n", "No\n", "maybe\n"] {
            let c = Computer::new(true);
            let ran = uninstall(
                &c.install(Os::Linux),
                false,
                Some(typed),
                &mut never_leaves,
                &mut never_unregisters,
            );
            assert_eq!(ran.code, 1, "{typed:?}");
            assert!(
                ran.out
                    .contains("Remove HopSense from this computer? [y/N]"),
                "{}",
                ran.out
            );
            assert!(ran.out.ends_with("Nothing was changed.\n"), "{}", ran.out);
            assert!(c.exe.exists() && c.bin(PANEL).exists() && c.state.exists());
            assert!(c.enrolled());
        }
    }

    /// A script, a pipe or a service manager is not a person who agreed.
    #[test]
    fn off_a_terminal_nothing_is_removed_without_yes() {
        let c = Computer::new(true);
        let ran = uninstall(
            &c.install(Os::Linux),
            false,
            None,
            &mut never_leaves,
            &mut never_unregisters,
        );
        assert_eq!(ran.code, 2);
        assert!(
            ran.err.contains("--yes") && ran.err.contains("not a terminal"),
            "{}",
            ran.err
        );
        assert!(ran.out.is_empty(), "{}", ran.out);
        assert!(c.exe.exists() && c.state.exists() && c.enrolled());
    }

    /// `sudo hopsense-agent uninstall`, out of habit: root would find its
    /// own home and service manager, delete the program from under the
    /// user's unit and leave files the user cannot remove. Refused, with
    /// nothing read or asked, `--yes` or not.
    #[test]
    fn root_is_refused_before_anything_is_read_or_asked() {
        let c = Computer::new(true);
        let install = Install {
            as_root: true,
            ..c.install(Os::Linux)
        };
        for (yes, typed) in [(true, None), (false, Some("y\n\n\n"))] {
            let ran = uninstall(
                &install,
                yes,
                typed,
                &mut never_leaves,
                &mut never_unregisters,
            );
            assert_eq!(ran.code, 2);
            assert!(ran.err.contains("not as root"), "{}", ran.err);
            assert!(ran.out.is_empty(), "{}", ran.out);
        }
        assert!(c.exe.exists() && c.bin(PANEL).exists() && c.enrolled());
    }

    /// The assistants' copies of the skill go with the program: an
    /// assistant would load it for a program that is no longer there.
    #[test]
    fn the_assistants_copies_of_the_skill_go_with_the_program() {
        let c = Computer::new(false);
        crate::skill::install(&c.home, &c.state).unwrap();
        let copies: Vec<PathBuf> = crate::skill::PLACES
            .iter()
            .map(|(p, _)| crate::skill::file_in(&c.home, p))
            .collect();
        assert!(copies.iter().all(|p| p.exists()));
        let ran = uninstall(
            &c.install(Os::Linux),
            true,
            None,
            &mut never_leaves,
            &mut unregistered,
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        for p in &copies {
            assert!(!p.exists(), "{}", p.display());
            let said = format!("Removed {}", p.display());
            assert!(ran.out.contains(&said), "{}", ran.out);
        }
        // Without the skill, nothing is said about it.
        let bare = Computer::new(false);
        let ran = uninstall(
            &bare.install(Os::Linux),
            true,
            None,
            &mut never_leaves,
            &mut unregistered,
        );
        assert!(!ran.out.contains("skill"), "{}", ran.out);
    }

    /// What a bare Enter answers: yes to leaving the service, no to
    /// deleting the history.
    #[test]
    fn the_defaults_leave_the_service_and_keep_the_history() {
        let c = Computer::new(true);
        let ran = uninstall(
            &c.install(Os::Linux),
            false,
            Some("y\n\n\n"),
            &mut confirming,
            &mut unregistered,
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(
            ran.out.contains("Also leave Example ISP? [Y/n]"),
            "{}",
            ran.out
        );
        assert!(
            ran.out
                .contains("Delete this computer's measurement history too? [y/N]"),
            "{}",
            ran.out
        );
        assert!(!c.enrolled(), "did not leave");
        assert!(ran.out.contains("Left Example ISP."), "{}", ran.out);
        assert!(
            ran.out.contains("confirmed it has stopped receiving"),
            "{}",
            ran.out
        );
        // A program on its way out is not told how to enrol again.
        assert!(!ran.out.contains("nrol again"), "{}", ran.out);
        assert!(
            ran.out.contains("removed the start with the session"),
            "{}",
            ran.out
        );
        assert!(!c.exe.exists() && !c.bin(PANEL).exists());
        assert!(c.state.join("history.db").exists(), "the history went");
        assert_eq!(
            ran.out.lines().last().unwrap(),
            format!("Kept: this computer's history in {}", c.state.display())
        );
    }

    /// `--yes` asks nothing and chooses what the defaults choose, even on a
    /// terminal where the next lines typed would have said otherwise.
    #[test]
    fn yes_leaves_the_service_and_keeps_the_history_without_asking() {
        for typed in [None, Some("n\nn\ny\n")] {
            let c = Computer::new(true);
            let ran = uninstall(
                &c.install(Os::Linux),
                true,
                typed,
                &mut confirming,
                &mut unregistered,
            );
            assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
            assert!(
                !ran.out.contains("[y/N]") && !ran.out.contains("[Y/n]"),
                "{}",
                ran.out
            );
            assert!(!c.enrolled(), "did not leave");
            assert!(!c.exe.exists());
            assert!(c.state.join("history.db").exists());
            assert!(
                ran.out.ends_with(&format!(
                    "Kept: this computer's history in {}\n",
                    c.state.display()
                )),
                "{}",
                ran.out
            );
        }
    }

    /// The order the design rests on: the service is told while the key it
    /// knows is in place and the program still installed, and only then is
    /// the agent stopped and the program deleted.
    #[test]
    fn the_service_is_told_before_the_agent_is_stopped_or_a_file_deleted() {
        let c = Computer::new(true);
        let events = RefCell::new(Vec::new());
        let ran = uninstall(
            &c.install(Os::Linux),
            true,
            None,
            &mut |dir, now| {
                perform_with(dir, now, |identity, device_id, _| {
                    assert_eq!(device_id, "d_01OLD");
                    let in_place = Identity::load(dir).unwrap().unwrap();
                    assert_eq!(
                        in_place.public_key_str(),
                        identity.public_key_str(),
                        "signed by a key that is not the one in place"
                    );
                    assert!(
                        c.exe.exists() && c.bin(PANEL).exists(),
                        "the program went first"
                    );
                    events.borrow_mut().push("told the service");
                    Ok(LeaveResponse { left: true })
                })
            },
            &mut || {
                assert!(!c.enrolled(), "stopped before leaving");
                assert!(c.exe.exists(), "deleted before stopping");
                events.borrow_mut().push("stopped the agent");
                unregistered()
            },
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert_eq!(*events.borrow(), ["told the service", "stopped the agent"]);
        assert!(!c.exe.exists() && !c.bin(PANEL).exists());
    }

    /// No to leaving is honoured, and the person is told what it leaves
    /// behind at the service.
    #[test]
    fn declining_to_leave_keeps_the_enrolment_and_says_so() {
        let c = Computer::new(true);
        let ran = uninstall(
            &c.install(Os::Linux),
            false,
            Some("y\nn\n\n"),
            &mut never_leaves,
            &mut unregistered,
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(c.enrolled());
        assert!(ran.out.contains("Did not leave Example ISP"), "{}", ran.out);
        assert!(!c.exe.exists());
    }

    /// A service that cannot be reached does not keep the computer
    /// enrolled, and the line saying its account still lists this computer
    /// is the one the person must not miss.
    #[test]
    fn a_service_that_could_not_be_told_is_said_so() {
        let c = Computer::new(true);
        let ran = uninstall(
            &c.install(Os::Linux),
            true,
            None,
            &mut |dir, now| {
                perform_with(dir, now, |_, _, _| {
                    Err(WireError::Network("connection refused".into()))
                })
            },
            &mut unregistered,
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(!c.enrolled());
        assert!(ran.out.contains("Left Example ISP."), "{}", ran.out);
        assert!(ran.out.contains("still lists this computer"), "{}", ran.out);
        assert!(!c.exe.exists());
    }

    /// The history is the person's: it goes on a yes to its own question,
    /// and the directory around it stays.
    #[test]
    fn the_history_is_deleted_only_when_asked() {
        let c = Computer::new(true);
        let ran = uninstall(
            &c.install(Os::Linux),
            false,
            Some("yes\n\ny\n"),
            &mut confirming,
            &mut unregistered,
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(!c.state.exists());
        assert!(c.dir.path().join("state").exists());
        assert!(
            ran.out.ends_with(&format!(
                "Deleted this computer's history: {}\n",
                c.state.display()
            )),
            "{}",
            ran.out
        );
    }

    /// A state directory named with `--state-dir` may be anywhere (a home
    /// directory, by a slip of the hand), and deleting one reached through
    /// a link would delete only the link: neither is offered.
    #[test]
    fn a_state_directory_named_or_linked_is_never_offered_for_deletion() {
        let c = Computer::new(false);
        let install = Install {
            state_dir_given: true,
            ..c.install(Os::Linux)
        };
        let ran = uninstall(
            &install,
            false,
            Some("y\n"),
            &mut never_leaves,
            &mut unregistered,
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(
            !ran.out.contains("history too"),
            "asked a question it would not honour: {}",
            ran.out
        );
        assert!(c.state.join("history.db").exists());
        assert!(
            ran.out.ends_with(&format!(
                "Kept: this computer's history in {}\n",
                c.state.display()
            )),
            "{}",
            ran.out
        );
        assert_eq!(History::of(&c.state, false), History::Ours);
        assert_eq!(History::of(&c.state, true), History::Theirs);
        assert_eq!(History::of(Path::new("src"), false), History::Theirs);
        assert_eq!(
            History::of(&c.dir.path().join("absent"), false),
            History::Absent
        );
        #[cfg(unix)]
        {
            let link = c.dir.path().join("linked-state");
            std::os::unix::fs::symlink(&c.state, &link).unwrap();
            assert_eq!(History::of(&link, false), History::Theirs);
        }
    }

    /// Only the agent and its panel leave their directory: the file beside
    /// them is somebody else's, and a program not named like ours is kept.
    #[test]
    fn only_the_agent_and_its_panel_leave_their_directory() {
        let c = Computer::new(false);
        let printed = std::fs::canonicalize(&c.exe).unwrap();
        let ran = uninstall(
            &c.install(Os::Linux),
            false,
            Some("y\n\n"),
            &mut never_leaves,
            &mut unregistered,
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(
            !ran.out.contains("Also leave"),
            "nothing to leave: {}",
            ran.out
        );
        assert!(!c.exe.exists() && !c.bin(PANEL).exists());
        assert!(c.bin("notes.txt").exists());
        assert!(
            !c.bin(&format!("{AGENT}.previous")).exists()
                && !c.bin(&format!("{PANEL}.previous")).exists(),
            "the builds the self-updater kept are the program's too"
        );
        assert!(
            ran.out
                .contains(&format!("Deleted {}\n", printed.display())),
            "{}",
            ran.out
        );

        // Run from a copy under another name: kept, and said so.
        let renamed = c.bin("hs");
        std::fs::write(&renamed, "hs").unwrap();
        std::fs::write(c.bin(PANEL), "panel").unwrap();
        let install = Install {
            exe: &renamed,
            ..c.install(Os::Linux)
        };
        let ran = uninstall(&install, true, None, &mut never_leaves, &mut unregistered);
        assert_eq!(ran.code, 1, "{}", ran.out);
        assert!(
            ran.err.contains("not a file named hopsense-agent"),
            "{}",
            ran.err
        );
        assert!(renamed.exists() && c.bin(PANEL).exists());
    }

    /// On macOS the program is its bundle, deleted whole once the bundle's
    /// own `Info.plist` names our identifier. Another brand's bundle, or one
    /// whose identifier cannot be read, is kept, and so is all around them.
    #[test]
    fn a_bundle_is_deleted_whole_only_when_it_carries_our_identifier() {
        let c = Computer::new(true);
        let apps = c.dir.path().join("Applications");
        let ours = bundle(&apps, "HopSense", Some("hopsense"));
        let acme = bundle(&apps, "Acme", Some("acme"));
        let unreadable = bundle(&apps, "Odd", None);
        std::fs::write(apps.join("notes.txt"), "notes").unwrap();

        let install = Install {
            exe: &ours,
            ..c.install(Os::Macos)
        };
        let ran = uninstall(&install, true, None, &mut confirming, &mut unregistered);
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(!apps.join("HopSense.app").exists());
        assert!(acme.exists() && unreadable.exists() && apps.join("notes.txt").exists());
        assert!(
            c.exe.exists(),
            "a file outside the bundle is not the bundle"
        );
        assert!(c.state.join("history.db").exists());

        for (exe, says) in [
            (
                &acme,
                "its identifier is io.hopsense.acme, not io.hopsense.hopsense",
            ),
            (&unreadable, "its identifier could not be read"),
        ] {
            let install = Install {
                exe,
                ..c.install(Os::Macos)
            };
            let ran = uninstall(&install, true, None, &mut never_leaves, &mut unregistered);
            assert_eq!(ran.code, 1, "{}", ran.out);
            assert!(ran.err.contains(says), "{}", ran.err);
            assert!(exe.exists() && exe.with_file_name(PANEL).exists());
        }
    }

    /// Outside a bundle on macOS the executable alone is the program.
    #[test]
    fn outside_a_bundle_on_macos_only_the_executable_goes() {
        let c = Computer::new(false);
        let ran = uninstall(
            &c.install(Os::Macos),
            true,
            None,
            &mut never_leaves,
            &mut unregistered,
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(!c.exe.exists());
        assert!(c.bin(PANEL).exists() && c.bin("notes.txt").exists());
    }

    /// A `hopsense-agent` on a Mac's PATH is a link into the bundle, and
    /// macOS names the link as the running program: the bundle it leads to
    /// goes, and the link with it rather than left pointing at nothing.
    #[cfg(unix)]
    #[test]
    fn a_link_into_the_bundle_takes_the_bundle_and_itself() {
        let c = Computer::new(false);
        let apps = c.dir.path().join("Applications");
        let inside = bundle(&apps, "HopSense", Some("hopsense"));
        let links = c.dir.path().join("links");
        std::fs::create_dir_all(&links).unwrap();
        let link = links.join(AGENT);
        std::os::unix::fs::symlink(&inside, &link).unwrap();
        let install = Install {
            exe: &link,
            ..c.install(Os::Macos)
        };
        let ran = uninstall(&install, true, None, &mut never_leaves, &mut unregistered);
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(!apps.join("HopSense.app").exists());
        assert!(
            std::fs::symlink_metadata(&link).is_err(),
            "the link was left pointing at nothing"
        );
        assert!(c.exe.exists(), "more than the link led to");
    }

    /// Windows has an uninstaller of its own: this says where, touches
    /// nothing, and, since that uninstaller does not leave the service,
    /// says how to leave first.
    #[test]
    fn windows_points_to_its_own_uninstaller_and_touches_nothing() {
        let c = Computer::new(true);
        for yes in [false, true] {
            let ran = uninstall(
                &c.install(Os::Windows),
                yes,
                Some("y\n\n\n"),
                &mut never_leaves,
                &mut never_unregisters,
            );
            assert_eq!(ran.code, 2);
            assert!(ran.err.contains("Settings > Apps"), "{}", ran.err);
            assert!(
                ran.err
                    .contains("To tell Example ISP first, run: hopsense-agent leave"),
                "{}",
                ran.err
            );
            assert!(ran.out.is_empty(), "asked on Windows: {}", ran.out);
        }
        assert!(c.exe.exists() && c.state.exists() && c.enrolled());
        let c = Computer::new(false);
        let ran = uninstall(
            &c.install(Os::Windows),
            true,
            None,
            &mut never_leaves,
            &mut never_unregisters,
        );
        assert_eq!(ran.code, 2);
        assert!(!ran.err.contains("leave"), "{}", ran.err);
    }

    /// An agent started some other way outlives `autostart remove` and
    /// still holds its lock: nothing is deleted under it, the person is
    /// told which process it is, and once it is gone a second run finishes.
    #[test]
    fn an_agent_still_running_after_the_stop_keeps_everything() {
        let c = Computer::new(false);
        let lock_path = c.state.join("agent.lock");
        std::fs::write(&lock_path, "4321\n").unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        let mut lock = fd_lock::RwLock::new(file);
        let held = lock.try_write().unwrap();
        let ran = uninstall(
            &c.install(Os::Linux),
            true,
            None,
            &mut never_leaves,
            &mut unregistered,
        );
        assert_eq!(ran.code, 1, "{}", ran.out);
        assert!(ran.err.contains("still running"), "{}", ran.err);
        if cfg!(unix) {
            assert!(ran.err.contains("(pid 4321)"), "{}", ran.err);
        }
        assert!(c.exe.exists() && c.bin(PANEL).exists());
        assert!(c.state.join("history.db").exists());
        drop(held);
        let ran = uninstall(
            &c.install(Os::Linux),
            true,
            None,
            &mut never_leaves,
            &mut unregistered,
        );
        assert_eq!(ran.code, 0, "{}\n{}", ran.out, ran.err);
        assert!(!c.exe.exists());
    }

    /// A leave that did not happen stops everything after it, so the
    /// program is still there to run again.
    #[test]
    fn a_leave_that_fails_stops_the_removal_before_the_agent_is_stopped() {
        let c = Computer::new(true);
        let ran = uninstall(
            &c.install(Os::Linux),
            true,
            None,
            &mut |_, _| Err(Failure::Local("the disk said no".into())),
            &mut never_unregisters,
        );
        assert_eq!(ran.code, 1);
        assert!(ran.err.contains("the disk said no"), "{}", ran.err);
        assert!(ran.err.contains("HopSense was not removed"), "{}", ran.err);
        assert!(c.exe.exists() && c.enrolled());
    }

    /// An `autostart remove` that could not finish may leave the agent
    /// running and its unit pointing at the program: nothing is deleted.
    #[test]
    fn a_stop_that_fails_deletes_nothing() {
        let c = Computer::new(false);
        let ran = uninstall(
            &c.install(Os::Linux),
            true,
            None,
            &mut never_leaves,
            &mut || (2, vec!["cannot remove the unit: permission denied".into()]),
        );
        assert_eq!(ran.code, 1);
        assert!(ran.err.contains("cannot remove the unit"), "{}", ran.err);
        assert!(ran.err.contains("nothing was deleted"), "{}", ran.err);
        assert!(c.exe.exists() && c.bin(PANEL).exists());
    }

    /// An input that ends part way through the questions is a person who
    /// went away: nothing is done, whichever question it ended at.
    #[test]
    fn input_that_ends_before_the_last_answer_changes_nothing() {
        for typed in ["y\n", "y\n\n"] {
            let c = Computer::new(true);
            let ran = uninstall(
                &c.install(Os::Linux),
                false,
                Some(typed),
                &mut never_leaves,
                &mut never_unregisters,
            );
            assert_eq!(ran.code, 1, "{typed:?}");
            assert!(ran.out.ends_with("Nothing was changed.\n"), "{}", ran.out);
            assert!(c.exe.exists() && c.enrolled());
        }
    }

    /// What each question takes: its default on Enter, y and n either way
    /// round in any case, and another asking for anything else, so that a
    /// nope is not taken for the default yes.
    #[test]
    fn an_answer_is_its_word_or_the_default_and_anything_else_is_asked_again() {
        for (typed, default, answer) in [
            ("\n", false, Some(false)),
            ("\n", true, Some(true)),
            ("y\n", false, Some(true)),
            ("YES\n", false, Some(true)),
            (" n \n", true, Some(false)),
            ("No\n", true, Some(false)),
            ("sure\ny\n", false, Some(true)),
            ("nope\nn\n", true, Some(false)),
            ("", true, None),
            ("sure\n", true, None),
        ] {
            let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let got = ask(
                &mut Console {
                    interactive: true,
                    input: &mut input,
                    out: &mut out,
                    err: &mut err,
                },
                "Go?",
                default,
            );
            assert_eq!(got, answer, "{typed:?} with {default} by default");
            let out = String::from_utf8(out).unwrap();
            assert!(
                out.starts_with(if default { "Go? [Y/n] " } else { "Go? [y/N] " }),
                "{out}"
            );
            assert_eq!(
                out.contains("Please answer y or n."),
                typed.starts_with("sure") || typed.starts_with("nope"),
                "{typed:?}: {out}"
            );
        }
    }
}
