//! Where the agent keeps its files, for the agent and the panel alike.
//!
//! One rule in one place since 2026-10-12. The panel had a copy of its own,
//! which on Linux said `~/.local/share/<slug>` where the agent writes
//! `~/.local/state/<slug>`: a panel opened from the desktop entry rather
//! than the tray found no agent, said "The agent is not running on this
//! machine" beside a running one, and built a support report with nothing
//! in it and no sink to send it to (2026-10-12).
//!
//! Beside it since 2026-12-25, one rule for the files that are rewritten
//! while someone watches and rebuilt from memory on every start: `live.json`,
//! `recent.json` and the readers' marks ([`LIVE_FILES`]). On Linux they live
//! in the per-user runtime folder, in memory ([`live_dir`]), so a window or a
//! `stream` that watches costs no disk writes; everywhere else, and whenever
//! the runtime folder cannot be trusted, in the state folder as before. Every
//! writer and every reader asks [`live_dir`] rather than joining a name to the
//! state folder: a reader that looked elsewhere would say "not running"
//! beside a running agent, as the panel's own copy of the state rule did.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::recent::{PANEL_OPEN_FILE, READER_APPS_FILE, READER_LIVE_FILE, READER_RECENT_FILE};

/// The agent's snapshot of now.
pub const LIVE_FILE: &str = "live.json";
/// The agent's last half hour in five-second points.
pub const RECENT_FILE: &str = "recent.json";
/// Every file that lives in [`live_dir`]: the two snapshots and the marks
/// that ask for them more often. None outlives the agent's loop or a
/// reader's, so none needs a disk.
pub const LIVE_FILES: [&str; 6] = [
    LIVE_FILE,
    RECENT_FILE,
    PANEL_OPEN_FILE,
    READER_LIVE_FILE,
    READER_RECENT_FILE,
    READER_APPS_FILE,
];

/// The platform's per-user state directory for a brand: by its `name` on
/// Windows and macOS (`%LOCALAPPDATA%\HopSense`, `~/Library/Application
/// Support/HopSense`), by its `slug` elsewhere (`$XDG_STATE_HOME/hopsense`,
/// else `~/.local/state/hopsense`).
pub fn default_state_dir(name: &str, slug: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let _ = slug;
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(dirs::data_local_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join(name)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = slug;
        let base = dirs::home_dir()
            .map(|h| h.join("Library/Application Support"))
            .unwrap_or_else(|| PathBuf::from("."));
        base.join(name)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = name;
        xdg_state_dir(slug, std::env::var_os("XDG_STATE_HOME"), dirs::home_dir())
    }
}

/// The rule off Windows and macOS, with its two inputs passed in so a test
/// sets no process-wide variable. The agent's rule since 2026-09-08,
/// unchanged: a set `XDG_STATE_HOME` is taken as it is.
pub fn xdg_state_dir(slug: &str, state_home: Option<OsString>, home: Option<PathBuf>) -> PathBuf {
    state_home
        .map(PathBuf::from)
        .or_else(|| home.map(|h| h.join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join(slug)
}

/// Where [`LIVE_FILES`] are written and read for the agent whose state
/// folder is `state_dir`.
///
/// On Linux, for the brand's default state folder, `<runtime>/<slug>`, where
/// `<runtime>` is `$XDG_RUNTIME_DIR` when it is set, else `/run/user/<uid>`
/// (a `sudo -u` or a cron job is given no variable, though the folder is
/// there for a logged-in or lingering user). The runtime folder is taken
/// only when it is an absolute path to a folder this user owns that nobody
/// else may enter (the XDG rule: mode 0700), checked on the opened folder
/// and never through a link; and `<slug>` only when it is not there yet or
/// passes the same check. Anything else is the state folder itself, as on
/// macOS and Windows, which have no per-user folder in memory (macOS's
/// `$TMPDIR` is on disk), and as for a `--state-dir` of one's own: the
/// runtime name is the brand's, so two agents of one user on two state
/// folders would otherwise share one `live.json`.
pub fn live_dir(state_dir: &Path) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        live_dir_in(state_dir, &RuntimeEnv::of_process())
    }
    #[cfg(not(target_os = "linux"))]
    {
        state_dir.to_path_buf()
    }
}

/// What [`live_dir`] reads of the process, passed in so a test sets no
/// process-wide variable and can play another user.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug)]
pub struct RuntimeEnv {
    pub state_home: Option<OsString>,
    pub home: Option<PathBuf>,
    pub runtime_dir: Option<OsString>,
    pub uid: u32,
    /// Where the runtime folders are when the variable is not set:
    /// `/run/user`.
    pub run_user: PathBuf,
}

#[cfg(target_os = "linux")]
impl RuntimeEnv {
    pub fn of_process() -> RuntimeEnv {
        RuntimeEnv {
            state_home: std::env::var_os("XDG_STATE_HOME"),
            home: dirs::home_dir(),
            runtime_dir: std::env::var_os("XDG_RUNTIME_DIR"),
            uid: euid(),
            run_user: PathBuf::from("/run/user"),
        }
    }
}

#[cfg(target_os = "linux")]
fn euid() -> u32 {
    // SAFETY: geteuid takes nothing and cannot fail.
    unsafe { libc::geteuid() }
}

/// [`live_dir`] with its inputs given.
#[cfg(target_os = "linux")]
pub fn live_dir_in(state_dir: &Path, env: &RuntimeEnv) -> PathBuf {
    let fallback = state_dir.to_path_buf();
    let Some(slug) = state_dir.file_name().and_then(|s| s.to_str()) else {
        return fallback;
    };
    if xdg_state_dir(slug, env.state_home.clone(), env.home.clone()) != state_dir {
        return fallback;
    }
    let Some(base) = runtime_base(env) else {
        return fallback;
    };
    let dir = base.join(slug);
    match private_dir(&dir, env.uid) {
        Ok(()) | Err(DirFault::Missing) => dir,
        Err(DirFault::Unsafe) => fallback,
    }
}

/// The runtime folder, if there is one this user can trust.
#[cfg(target_os = "linux")]
fn runtime_base(env: &RuntimeEnv) -> Option<PathBuf> {
    let base = match &env.runtime_dir {
        // Set but relative or empty is invalid (the XDG rule), and is not
        // second-guessed with /run/user.
        Some(v) => Some(PathBuf::from(v)).filter(|p| p.is_absolute())?,
        None => env.run_user.join(env.uid.to_string()),
    };
    private_dir(&base, env.uid).is_ok().then_some(base)
}

#[cfg(target_os = "linux")]
#[derive(Debug, PartialEq, Eq)]
enum DirFault {
    Missing,
    /// A link, not a folder, someone else's, or open to others.
    Unsafe,
}

/// Whether `path` is a folder, not a link, owned by `uid` and closed to
/// everyone else: asked of the opened folder, so what is checked is what a
/// write lands in.
#[cfg(target_os = "linux")]
fn private_dir(path: &Path, uid: u32) -> Result<(), DirFault> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path);
    let dir = match opened {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(DirFault::Missing),
        Err(_) => return Err(DirFault::Unsafe),
    };
    let meta = dir.metadata().map_err(|_| DirFault::Unsafe)?;
    if meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(DirFault::Unsafe)
    }
}

/// Make `live` ready for the agent to write into: nothing to do when it is
/// the state folder; otherwise created with mode 0700 when it is not there,
/// never through a link, and then held to [`live_dir`]'s own check, so a
/// folder the readers would refuse is refused here too.
pub fn prepare_live_dir(live: &Path, state_dir: &Path) -> std::io::Result<()> {
    if live == state_dir {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::DirBuilderExt;
        match std::fs::DirBuilder::new().mode(0o700).create(live) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        private_dir(live, euid())
            .map_err(|_| std::io::Error::other("not a private folder of this user's"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(())
    }
}

/// Take [`LIVE_FILES`] out of `dir`: the state folder's copies once the
/// agent writes them in memory, so a reader of an older release finds no
/// file that stopped changing rather than one that looks current; the
/// runtime folder's on uninstall. A link is removed as itself; a folder of
/// the same name is left alone.
pub fn remove_live_files(dir: &Path) {
    for name in LIVE_FILES {
        let path = dir.join(name);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_dir()) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_directory_is_under_xdg_state_home_and_never_the_data_home() {
        assert_eq!(
            xdg_state_dir(
                "hopsense",
                Some("/x/state".into()),
                Some("/home/ana".into())
            ),
            PathBuf::from("/x/state/hopsense"),
            "XDG_STATE_HOME wins over the home directory"
        );
        assert_eq!(
            xdg_state_dir("hopsense", None, Some("/home/ana".into())),
            PathBuf::from("/home/ana/.local/state/hopsense"),
            "the XDG default, ~/.local/state, where the agent has always written"
        );
        assert_eq!(
            xdg_state_dir("acme", None, None),
            PathBuf::from("./acme"),
            "no home at all is the working directory, as the agent did"
        );
    }

    #[test]
    fn windows_and_macos_name_the_folder_by_the_brand_name() {
        let dir = default_state_dir("HopSense", "hopsense");
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(dir.file_name().unwrap(), "HopSense");
        } else {
            assert_eq!(dir.file_name().unwrap(), "hopsense");
        }
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn off_linux_the_live_files_stay_in_the_state_folder() {
        let dir = tempfile::tempdir().unwrap();
        let state = default_state_dir("HopSense", "hopsense");
        assert_eq!(live_dir(&state), state);
        assert_eq!(live_dir(dir.path()), dir.path());
        prepare_live_dir(dir.path(), dir.path()).unwrap();
    }

    #[cfg(target_os = "linux")]
    mod runtime {
        use super::super::*;
        use std::os::unix::fs::PermissionsExt;

        /// A home with a state folder and a runtime folder of this user's,
        /// 0700, as a session has them.
        struct World {
            _root: tempfile::TempDir,
            home: PathBuf,
            runtime: PathBuf,
            run_user: PathBuf,
            uid: u32,
        }

        impl World {
            fn new() -> World {
                let root = tempfile::tempdir().unwrap();
                let home = root.path().join("home");
                let runtime = root.path().join("rt");
                let run_user = root.path().join("run-user");
                std::fs::create_dir_all(home.join(".local/state/hopsense")).unwrap();
                std::fs::create_dir(&runtime).unwrap();
                std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700)).unwrap();
                std::fs::create_dir(&run_user).unwrap();
                World {
                    _root: root,
                    home,
                    runtime,
                    run_user,
                    uid: euid(),
                }
            }

            fn state(&self) -> PathBuf {
                self.home.join(".local/state/hopsense")
            }

            fn env(&self, runtime_dir: Option<OsString>) -> RuntimeEnv {
                RuntimeEnv {
                    state_home: None,
                    home: Some(self.home.clone()),
                    runtime_dir,
                    uid: self.uid,
                    run_user: self.run_user.clone(),
                }
            }

            fn set(&self) -> RuntimeEnv {
                self.env(Some(self.runtime.clone().into()))
            }
        }

        #[test]
        fn the_default_state_folder_with_a_private_runtime_folder_is_in_memory() {
            let w = World::new();
            assert_eq!(
                live_dir_in(&w.state(), &w.set()),
                w.runtime.join("hopsense"),
                "the runtime folder, by the brand's slug, before it exists"
            );
            prepare_live_dir(&w.runtime.join("hopsense"), &w.state()).unwrap();
            let made = std::fs::metadata(w.runtime.join("hopsense")).unwrap();
            assert_eq!(made.permissions().mode() & 0o777, 0o700, "made 0700");
            assert_eq!(
                live_dir_in(&w.state(), &w.set()),
                w.runtime.join("hopsense"),
                "and once it does"
            );
            prepare_live_dir(&w.runtime.join("hopsense"), &w.state())
                .expect("preparing twice is fine");
        }

        #[test]
        fn xdg_state_home_decides_the_default_as_the_state_rule_does() {
            let w = World::new();
            let elsewhere = w.home.join("st");
            let mut env = w.set();
            env.state_home = Some(elsewhere.clone().into());
            assert_eq!(
                live_dir_in(&elsewhere.join("hopsense"), &env),
                w.runtime.join("hopsense")
            );
            assert_eq!(
                live_dir_in(&w.state(), &env),
                w.state(),
                "~/.local/state is not the default while XDG_STATE_HOME says otherwise"
            );
        }

        #[test]
        fn a_state_folder_of_ones_own_keeps_its_files() {
            let w = World::new();
            let own = w.home.join("probe-a");
            assert_eq!(live_dir_in(&own, &w.set()), own);
            let renamed = w.home.join(".local/state/acme-test");
            assert_eq!(
                live_dir_in(&renamed, &w.set()),
                w.runtime.join("acme-test"),
                "another brand's default is its own slug's"
            );
        }

        #[test]
        fn without_the_variable_the_users_run_folder_is_taken() {
            let w = World::new();
            let mine = w.run_user.join(w.uid.to_string());
            assert_eq!(
                live_dir_in(&w.state(), &w.env(None)),
                w.state(),
                "no /run/user/<uid>: the state folder"
            );
            std::fs::create_dir(&mine).unwrap();
            std::fs::set_permissions(&mine, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(
                live_dir_in(&w.state(), &w.env(None)),
                mine.join("hopsense"),
                "what a lingering user's unit and a sudo -u both find"
            );
        }

        #[test]
        fn a_runtime_folder_that_cannot_be_trusted_is_the_state_folder() {
            let w = World::new();
            let state = w.state();
            // Relative, or empty: invalid, and not replaced by /run/user.
            let mine = w.run_user.join(w.uid.to_string());
            std::fs::create_dir(&mine).unwrap();
            std::fs::set_permissions(&mine, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(live_dir_in(&state, &w.env(Some("rt".into()))), state);
            assert_eq!(live_dir_in(&state, &w.env(Some("".into()))), state);
            // Not there, or not a folder.
            let gone = w.home.join("gone");
            assert_eq!(live_dir_in(&state, &w.env(Some(gone.into()))), state);
            let file = w.home.join("a-file");
            std::fs::write(&file, b"").unwrap();
            assert_eq!(live_dir_in(&state, &w.env(Some(file.into()))), state);
            // A link to a good folder: refused, never followed.
            let link = w.home.join("rt-link");
            std::os::unix::fs::symlink(&w.runtime, &link).unwrap();
            assert_eq!(live_dir_in(&state, &w.env(Some(link.into()))), state);
            // Someone else's.
            let mut other = w.set();
            other.uid = w.uid.wrapping_add(1);
            other.home = Some(w.home.clone());
            assert_eq!(live_dir_in(&state, &other), state);
            // Open to the group or to everyone.
            for mode in [0o750, 0o701, 0o755] {
                std::fs::set_permissions(&w.runtime, std::fs::Permissions::from_mode(mode))
                    .unwrap();
                assert_eq!(live_dir_in(&state, &w.set()), state, "mode {mode:o}");
            }
        }

        #[test]
        fn our_folder_in_it_is_checked_the_same_way() {
            let w = World::new();
            let ours = w.runtime.join("hopsense");
            // A link in our name: refused by the rule and by the writer.
            let target = w.home.join("t");
            std::fs::create_dir(&target).unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::os::unix::fs::symlink(&target, &ours).unwrap();
            assert_eq!(live_dir_in(&w.state(), &w.set()), w.state());
            assert!(prepare_live_dir(&ours, &w.state()).is_err());
            std::fs::remove_file(&ours).unwrap();
            // A file in our name.
            std::fs::write(&ours, b"").unwrap();
            assert_eq!(live_dir_in(&w.state(), &w.set()), w.state());
            assert!(prepare_live_dir(&ours, &w.state()).is_err());
            std::fs::remove_file(&ours).unwrap();
            // A folder open to others.
            std::fs::create_dir(&ours).unwrap();
            std::fs::set_permissions(&ours, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(live_dir_in(&w.state(), &w.set()), w.state());
            assert!(prepare_live_dir(&ours, &w.state()).is_err());
        }

        #[test]
        fn the_state_folders_stale_copies_are_removed_and_nothing_else() {
            let w = World::new();
            let state = w.state();
            for name in LIVE_FILES {
                std::fs::write(state.join(name), b"{}").unwrap();
            }
            std::fs::write(state.join("history.db"), b"").unwrap();
            std::fs::write(state.join("identity.json"), b"{}").unwrap();
            std::fs::remove_file(state.join(RECENT_FILE)).unwrap();
            std::fs::create_dir(state.join(RECENT_FILE)).unwrap();
            remove_live_files(&state);
            for name in LIVE_FILES.iter().filter(|n| **n != RECENT_FILE) {
                assert!(!state.join(name).exists(), "{name} removed");
            }
            assert!(state.join(RECENT_FILE).is_dir(), "a folder is left alone");
            assert!(state.join("history.db").exists());
            assert!(state.join("identity.json").exists());
        }
    }
}
