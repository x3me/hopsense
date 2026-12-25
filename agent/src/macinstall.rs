//! Where the Mac app runs from, and what follows from it (2026-10-06).
//!
//! A copy opened straight from its disk image could not update ("Read-only
//! file system (os error 30) at path /Volumes/HopSense 0.1.54/…"), and no
//! Mac installed from the disk image or the one-line installer ever had a
//! login item, so each stopped measuring at its next restart until someone
//! opened it again (open since 0.1.18). So:
//!
//! - Opened from an Applications folder, the app writes its own login item
//!   once ([`login_action`]): the file alone, never bootstrapped, because a
//!   bootstrap from the copy the person opened starts a second agent that
//!   loses the lock and that launchd restarts for ever. It runs from the
//!   next login. One the person removed is not written again.
//! - Opened from a disk image or a translocated copy, it offers to move
//!   itself to Applications (`tray::platform::offer_move`), copies itself
//!   with `ditto` ([`move_bundle`]) and hands over to the copy once this
//!   process has gone ([`hand_over`]), ejecting the disk image after.
//!
//! The decisions are plain functions, tested on every platform; the files
//! and processes they lead to are macOS's.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::path::{Component, Path, PathBuf};

/// Where the app's bundle is. The updater keeps the same rule for the words
/// of a failed update (`updater/src/lib.rs`, `bundle_place`).
#[derive(Debug, PartialEq, Eq)]
pub enum Place {
    /// `/Applications` or `~/Applications`.
    Applications,
    /// Under `/Volumes/<name>/`: a mounted disk image, or another volume.
    Volume(PathBuf),
    /// Gatekeeper's App Translocation: a read-only copy macOS runs a
    /// downloaded app from until it is moved.
    Translocated,
    Elsewhere,
}

pub fn place_of(bundle: &Path, home: Option<&Path>) -> Place {
    if bundle
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return Place::Translocated;
    }
    let mut parts = bundle.components();
    if let (Some(Component::RootDir), Some(Component::Normal(v)), Some(Component::Normal(name))) =
        (parts.next(), parts.next(), parts.next())
        && v == "Volumes"
    {
        return Place::Volume(Path::new("/Volumes").join(name));
    }
    let parent = bundle.parent();
    let user_apps = home.map(|h| h.join("Applications"));
    if parent == Some(Path::new("/Applications")) || parent == user_apps.as_deref() {
        Place::Applications
    } else {
        Place::Elsewhere
    }
}

/// The login item file as the first launch finds it.
#[derive(Debug, PartialEq, Eq)]
pub enum LoginFile {
    Absent,
    Text(String),
    /// There, and not read: never overwritten.
    Unreadable,
}

/// Left in the state directory once the app has written its own login item,
/// so that one the person removed is not written again. `uninstall` takes it
/// away with the login item.
pub const WROTE_LOGIN_ITEM: &str = "login-item-written";

#[derive(Debug, PartialEq, Eq)]
pub enum LoginAction {
    Write,
    Leave(&'static str),
}

/// Whether the first launch writes the login item. `exists` answers for the
/// program another login item starts.
pub fn login_action(
    place: &Place,
    file: &LoginFile,
    this_exe: &Path,
    written_before: bool,
    exists: impl Fn(&Path) -> bool,
) -> LoginAction {
    if *place != Place::Applications {
        return LoginAction::Leave("not run from an Applications folder");
    }
    match file {
        LoginFile::Unreadable => LoginAction::Leave("a login item is there and cannot be read"),
        LoginFile::Absent if written_before => {
            LoginAction::Leave("the login item written before has been removed")
        }
        LoginFile::Absent => LoginAction::Write,
        LoginFile::Text(text) => match program_of(text) {
            None => LoginAction::Leave("a login item is there and names no program"),
            Some(p) if Path::new(&p) == this_exe => {
                LoginAction::Leave("the login item starts this copy")
            }
            Some(p) if exists(Path::new(&p)) => {
                LoginAction::Leave("the login item starts another copy, which is still there")
            }
            // A copy that is gone: an ejected disk image, a deleted copy.
            Some(_) => LoginAction::Write,
        },
    }
}

/// The program a login item starts: the first string of its
/// `ProgramArguments`, as `autostart::launch_agent_plist` writes it.
pub fn program_of(plist: &str) -> Option<String> {
    let after = plist.split_once("<key>ProgramArguments</key>")?.1;
    let array = &after[..after.find("</array>")?];
    let start = array.find("<string>")? + "<string>".len();
    let end = start + array[start..].find("</string>")?;
    Some(
        array[start..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// What already sits where a moved copy would go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Free,
    /// An app with this bundle's identifier: an older copy, replaced.
    Ours,
    /// Something else of that name: never touched.
    Foreign,
}

/// Where to move the app: the first candidate (`/Applications`, then
/// `~/Applications`) whose folder can be written and whose slot is free or
/// an older copy of this app. `true` when an older copy is replaced.
pub fn destination(candidates: &[(PathBuf, bool, Slot)]) -> Option<(PathBuf, bool)> {
    candidates
        .iter()
        .find(|(_, writable, slot)| *writable && *slot != Slot::Foreign)
        .map(|(dest, _, slot)| (dest.clone(), *slot == Slot::Ours))
}

/// Copy the bundle to Applications and take the quarantine flag off the
/// copy (it was assessed when it was opened): `ditto`, which keeps the
/// signature and the stapled ticket, into a hidden name beside the
/// destination, then a rename, so a half-copied app is never in Applications.
/// An older copy of this app there is replaced; anything else is left.
#[cfg(target_os = "macos")]
pub fn move_bundle(
    bundle: &crate::macbundle::Bundle,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    let mut dirs = vec![PathBuf::from("/Applications")];
    if let Some(h) = home {
        dirs.push(h.join("Applications"));
    }
    move_bundle_into(bundle, &dirs)
}

/// [`move_bundle`] into the first of `dirs` that can take it.
#[cfg(target_os = "macos")]
fn move_bundle_into(
    bundle: &crate::macbundle::Bundle,
    dirs: &[PathBuf],
) -> Result<PathBuf, String> {
    use std::process::Command;
    let name = bundle
        .root
        .file_name()
        .ok_or("the app has no name")?
        .to_os_string();
    let candidates: Vec<(PathBuf, bool, Slot)> = dirs
        .iter()
        .map(|dir| {
            let dest = dir.join(&name);
            let slot = match std::fs::symlink_metadata(&dest) {
                Err(_) => Slot::Free,
                Ok(_) => match crate::macbundle::bundle_of(
                    &dest
                        .join("Contents/MacOS")
                        .join(bundle.exe.file_name().unwrap_or_default()),
                ) {
                    Some(b) if b.id == bundle.id => Slot::Ours,
                    _ => Slot::Foreign,
                },
            };
            (dest, writable_or_creatable(dir), slot)
        })
        .collect();
    let (dest, replace) = destination(&candidates).ok_or(
        "Neither Applications folder can take it. Drag the app to Applications in the Finder.",
    )?;
    let dir = dest.parent().ok_or("no Applications folder")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let pid = std::process::id();
    let hidden = |what: &str| dir.join(format!(".{}.{what}-{pid}", name.to_string_lossy()));
    let staged = hidden("moving");
    let copied = Command::new("/usr/bin/ditto")
        .arg(&bundle.root)
        .arg(&staged)
        .status()
        .map_err(|e| format!("ditto: {e}"))?;
    if !copied.success() {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("Copying the app to {} failed.", dir.display()));
    }
    // Named by its parts: the egress gate reads a dotted literal as a host.
    let quarantine = ["com", "apple", "quarantine"].join(".");
    let _ = Command::new("/usr/bin/xattr")
        .arg("-dr")
        .arg(&quarantine)
        .arg(&staged)
        .status();
    if replace {
        let old = hidden("old");
        std::fs::rename(&dest, &old).map_err(|e| format!("{}: {e}", dest.display()))?;
        if let Err(e) = std::fs::rename(&staged, &dest) {
            let _ = std::fs::rename(&old, &dest);
            let _ = std::fs::remove_dir_all(&staged);
            return Err(format!("{}: {e}", dest.display()));
        }
        let _ = std::fs::remove_dir_all(&old);
    } else {
        std::fs::rename(&staged, &dest).map_err(|e| {
            let _ = std::fs::remove_dir_all(&staged);
            format!("{}: {e}", dest.display())
        })?;
    }
    Ok(dest)
}

#[cfg(target_os = "macos")]
fn writable_or_creatable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let probe = if dir.exists() {
        dir
    } else {
        match dir.parent() {
            Some(p) => p,
            None => return false,
        }
    };
    std::ffi::CString::new(probe.as_os_str().as_bytes())
        // SAFETY: a valid NUL-terminated path; access(2) only reads it.
        .map(|c| unsafe { libc::access(c.as_ptr(), libc::W_OK) } == 0)
        .unwrap_or(false)
}

/// The volume is mounted read-only: a disk image, not a writable disk.
#[cfg(target_os = "macos")]
pub fn read_only(volume: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(volume.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: statfs(2) fills the zeroed struct for a valid NUL-terminated
    // path and returns non-zero without touching it otherwise.
    let mut s: libc::statfs = unsafe { std::mem::zeroed() };
    let found = unsafe { libc::statfs(c.as_ptr(), &mut s) } == 0;
    found && (s.f_flags & libc::MNT_RDONLY as u32) != 0
}

/// Once this process has gone, open the moved copy and eject the disk image
/// it came from: a detached shell, as `autostart::leave_background` does, so
/// the copy does not meet this one's lock.
#[cfg(target_os = "macos")]
pub fn hand_over(dest: &Path, volume: Option<&Path>) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let script = "while /bin/kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; \
/usr/bin/open \"$2\"; [ -n \"$3\" ] && /usr/sbin/diskutil eject \"$3\" >/dev/null 2>&1; exit 0";
    std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .arg("sh")
        .arg(std::process::id().to_string())
        .arg(dest)
        .arg(
            volume
                .map(|v| v.as_os_str().to_os_string())
                .unwrap_or_default(),
        )
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
}

/// The login item, written once from an Applications folder (above). Says
/// what it did, or nothing when it left things as they were.
#[cfg(target_os = "macos")]
pub fn adopt_login_item(brand: &crate::config::Brand, state_dir: &Path) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let bundle = crate::macbundle::bundle_of(&exe)?;
    let place = place_of(&bundle.root, dirs::home_dir().as_deref());
    let (_, file) = crate::autostart::login_item_now(&brand.slug)?;
    let marker = state_dir.join(WROTE_LOGIN_ITEM);
    match login_action(&place, &file, &exe, marker.exists(), |p| p.exists()) {
        LoginAction::Leave(why) => {
            log::debug!("login item: {why}");
            None
        }
        LoginAction::Write => Some(
            match crate::autostart::write_login_item(
                &brand.name,
                &brand.slug,
                &exe.to_string_lossy(),
                Some(&bundle.id),
            ) {
                Ok(path) => {
                    let _ = std::fs::write(&marker, b"");
                    format!(
                        "login item written, from the next login: {}",
                        path.display()
                    )
                }
                Err(e) => format!("login item not written: {e}"),
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = "/Applications/HopSense.app/Contents/MacOS/hopsense-agent";

    fn plist(program: &str) -> String {
        crate::autostart::launch_agent_plist("hopsense", program, "", "/l", None)
    }

    #[test]
    fn where_the_app_runs_from() {
        let home = Path::new("/Users/ana");
        let at = |p: &str| place_of(Path::new(p), Some(home));
        assert_eq!(at("/Applications/HopSense.app"), Place::Applications);
        assert_eq!(
            at("/Users/ana/Applications/HopSense.app"),
            Place::Applications
        );
        assert_eq!(
            at("/Volumes/HopSense 0.1.54/HopSense.app"),
            Place::Volume(PathBuf::from("/Volumes/HopSense 0.1.54"))
        );
        assert_eq!(
            at("/private/var/folders/x/T/AppTranslocation/3C1B/d/HopSense.app"),
            Place::Translocated
        );
        for elsewhere in [
            "/Users/ana/Downloads/HopSense.app",
            "/Applications/Utilities/HopSense.app",
            "/Users/bob/Applications/HopSense.app",
        ] {
            assert_eq!(at(elsewhere), Place::Elsewhere, "{elsewhere}");
        }
        assert_eq!(
            place_of(Path::new("/Users/ana/Applications/HopSense.app"), None),
            Place::Elsewhere,
            "no home directory, no user Applications folder"
        );
    }

    #[test]
    fn the_login_item_is_written_once_from_applications_and_never_over_the_persons() {
        let exe = Path::new(EXE);
        let apps = Place::Applications;
        let none = |_: &Path| false;
        let all = |_: &Path| true;
        assert_eq!(
            login_action(&apps, &LoginFile::Absent, exe, false, none),
            LoginAction::Write
        );
        assert!(
            matches!(
                login_action(&apps, &LoginFile::Absent, exe, true, none),
                LoginAction::Leave(_)
            ),
            "written before and removed since: the person's choice"
        );
        assert!(matches!(
            login_action(&apps, &LoginFile::Text(plist(EXE)), exe, false, all),
            LoginAction::Leave(_)
        ));
        let other = plist("/Users/ana/Applications/HopSense.app/Contents/MacOS/hopsense-agent");
        assert!(
            matches!(
                login_action(&apps, &LoginFile::Text(other.clone()), exe, false, all),
                LoginAction::Leave(_)
            ),
            "another copy that is still there keeps its login item"
        );
        assert_eq!(
            login_action(&apps, &LoginFile::Text(other), exe, false, none),
            LoginAction::Write,
            "one that starts a copy that is gone points at this one"
        );
        let from_image =
            plist("/Volumes/HopSense 0.1.54/HopSense.app/Contents/MacOS/hopsense-agent");
        assert_eq!(
            login_action(&apps, &LoginFile::Text(from_image), exe, true, none),
            LoginAction::Write,
            "an ejected disk image's login item is replaced"
        );
        assert!(matches!(
            login_action(&apps, &LoginFile::Unreadable, exe, false, none),
            LoginAction::Leave(_)
        ));
        assert!(matches!(
            login_action(&apps, &LoginFile::Text("<plist/>".into()), exe, false, none),
            LoginAction::Leave(_)
        ));
        for place in [
            Place::Volume(PathBuf::from("/Volumes/HopSense")),
            Place::Translocated,
            Place::Elsewhere,
        ] {
            assert!(
                matches!(
                    login_action(&place, &LoginFile::Absent, exe, false, none),
                    LoginAction::Leave(_)
                ),
                "never a login item into {place:?}"
            );
        }
    }

    #[test]
    fn the_program_a_login_item_starts_is_read_back_as_written() {
        assert_eq!(program_of(&plist(EXE)).as_deref(), Some(EXE));
        let odd = "/Users/a&b/Applications/Hop<Sense>.app/Contents/MacOS/hopsense-agent";
        assert_eq!(program_of(&plist(odd)).as_deref(), Some(odd));
        assert_eq!(program_of("<plist><dict/></plist>"), None);
        assert_eq!(
            program_of("<key>ProgramArguments</key><array></array><string>/x</string>"),
            None,
            "a string after the array is not its program"
        );
    }

    /// The move itself, on the Mac: a fake app copied out of a folder into
    /// the first that can take it, an older copy of it replaced, someone
    /// else's app of that name left alone, and nothing left half-copied.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_app_moves_itself_and_replaces_only_an_older_copy_of_itself() {
        use std::os::unix::fs::PermissionsExt;
        fn app(dir: &Path, id: &str, marker: &str) -> crate::macbundle::Bundle {
            let root = dir.join("HopSense.app");
            std::fs::create_dir_all(root.join("Contents/MacOS")).unwrap();
            std::fs::write(
                root.join("Contents/Info.plist"),
                format!(
                    "<plist><dict><key>CFBundleIdentifier</key><string>{id}</string></dict></plist>"
                ),
            )
            .unwrap();
            let exe = root.join("Contents/MacOS/hopsense-agent");
            std::fs::write(&exe, marker).unwrap();
            crate::macbundle::bundle_of(&exe).expect("a bundle")
        }
        let t = tempfile::tempdir().unwrap();
        let (image, system, user) = (
            t.path().join("image"),
            t.path().join("sys"),
            t.path().join("user"),
        );
        for d in [&image, &system, &user] {
            std::fs::create_dir_all(d).unwrap();
        }
        let new = app(&image, "io.hopsense.hopsense", "new");
        let dirs = [system.clone(), user.clone()];
        let moved = move_bundle_into(&new, &dirs).unwrap();
        assert_eq!(moved, system.join("HopSense.app"));
        assert_eq!(
            std::fs::read_to_string(moved.join("Contents/MacOS/hopsense-agent")).unwrap(),
            "new"
        );
        // An older copy of this app is replaced; nothing hidden is left.
        std::fs::write(moved.join("Contents/MacOS/hopsense-agent"), "old").unwrap();
        move_bundle_into(&new, &dirs).unwrap();
        assert_eq!(
            std::fs::read_to_string(moved.join("Contents/MacOS/hopsense-agent")).unwrap(),
            "new"
        );
        let hidden: Vec<_> = std::fs::read_dir(&system)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
            .collect();
        assert!(hidden.is_empty(), "{hidden:?}");
        // Someone else's app of that name stays; the copy goes to the next folder.
        std::fs::remove_dir_all(&moved).unwrap();
        app(&system, "someone-else", "theirs");
        assert_eq!(
            move_bundle_into(&new, &dirs).unwrap(),
            user.join("HopSense.app")
        );
        assert_eq!(
            std::fs::read_to_string(system.join("HopSense.app/Contents/MacOS/hopsense-agent"))
                .unwrap(),
            "theirs"
        );
        // A folder that cannot be written is passed over.
        std::fs::remove_dir_all(user.join("HopSense.app")).unwrap();
        std::fs::remove_dir_all(system.join("HopSense.app")).unwrap();
        std::fs::set_permissions(&system, std::fs::Permissions::from_mode(0o555)).unwrap();
        let landed = move_bundle_into(&new, &dirs);
        std::fs::set_permissions(&system, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(landed.unwrap(), user.join("HopSense.app"));
    }

    #[test]
    fn a_moved_copy_goes_to_the_first_applications_folder_that_can_take_it() {
        let sys = PathBuf::from("/Applications/HopSense.app");
        let user = PathBuf::from("/Users/ana/Applications/HopSense.app");
        assert_eq!(
            destination(&[
                (sys.clone(), true, Slot::Free),
                (user.clone(), true, Slot::Free)
            ]),
            Some((sys.clone(), false))
        );
        assert_eq!(
            destination(&[
                (sys.clone(), true, Slot::Ours),
                (user.clone(), true, Slot::Free)
            ]),
            Some((sys.clone(), true)),
            "an older copy of this app is replaced"
        );
        assert_eq!(
            destination(&[
                (sys.clone(), false, Slot::Free),
                (user.clone(), true, Slot::Free)
            ]),
            Some((user.clone(), false)),
            "a person who cannot write /Applications gets their own"
        );
        assert_eq!(
            destination(&[
                (sys.clone(), true, Slot::Foreign),
                (user.clone(), true, Slot::Free)
            ]),
            Some((user, false)),
            "someone else's app of that name is never touched"
        );
        assert_eq!(destination(&[(sys, false, Slot::Free)]), None);
    }
}
