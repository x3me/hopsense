//! Writing a file whole, or not at all.
//!
//! Every state file this agent keeps is read by something else while it is
//! being written: the panel reads `live.json` while the daemon rewrites it,
//! the tray reads the anchor, a restart reads the departure record the power
//! callback just wrote. A plain `write` truncates first, so a reader that
//! arrives mid-write sees an empty or half-written file, and a power cut
//! leaves one behind permanently.
//!
//! This module came out of `identity.rs`, where it was written for the key
//! file, and moved here on 2026-09-10 because four other writers had the
//! same shape and the same two defects: they all built their temporary name
//! from the destination (`path.with_extension("json.tmp")`), so two callers
//! collided on one temporary and the second `rename` found no source — the
//! exact failure that made the first-run identity race report `NotFound` —
//! and none of them flushed before renaming, so the new name could land over
//! bytes that never reached the disk.
//!
//! The temporary name carries random bytes AND is created with `create_new`:
//! random alone makes a collision unlikely, `create_new` makes it an error.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rand::RngCore;

// So: write the whole file under a name only this caller knows, flush it,
// then claim the real name with an operation that says whether replacing
// is allowed. `Claim` is that word, and it is the only difference between
// the key file and the metadata beside it.

/// What claiming a name does when something is already there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// Refuse with `AlreadyExists` and leave the existing file untouched.
    /// The key file: replacing it loses the identity the sink knows.
    Exclusive,
    /// Replace it, atomically. The metadata: it is rewritten on every
    /// enrolment, so refusing would break enrolment (see `save_meta`).
    Replace,
}

/// Write `bytes` to `path` whole, or not at all.
///
/// The bytes reach the disk under a temporary name first, so the moment
/// `path` exists it is complete; `claim` decides whether an occupied
/// `path` is an error or is replaced.
pub fn write(path: &Path, bytes: &[u8], claim: Claim) -> io::Result<()> {
    write_as(path, bytes, claim, true)
}

/// Write a snapshot whole, replacing the previous one, without waiting for
/// the disk (2026-09-13).
///
/// `live.json` is rewritten every two seconds and rebuilt from memory on
/// start; what its readers need is never to see half a file, which the
/// temporary name and the atomic rename still guarantee. What they do not
/// need is durability: a snapshot lost to a power cut is replaced two
/// seconds later. Forcing each one to the disk cost every installed agent
/// about 43,000 flushes a day, and the agent's own Windows test suite ran
/// ten times slower than Linux's on a slow temporary disk. Every other state
/// file (the key, the identity, the departure record) keeps `write`.
pub fn write_snapshot(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_as(path, bytes, Claim::Replace, false)
}

fn write_as(path: &Path, bytes: &[u8], claim: Claim, durable: bool) -> io::Result<()> {
    let (f, tmp) = create_temp(path)?;
    match fill_and_claim(f, &tmp, path, bytes, claim, durable) {
        Ok(()) => Ok(()),
        Err(e) => {
            // Nobody else knows this name, so removing it cannot race,
            // and leaving it behind litters the state directory with a
            // file that looks like half an identity.
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

fn fill_and_claim(
    mut f: fs::File,
    tmp: &Path,
    path: &Path,
    bytes: &[u8],
    claim: Claim,
    durable: bool,
) -> io::Result<()> {
    use std::io::Write;
    f.write_all(bytes)?;
    // The content is durable before any name points at it. Without this,
    // a power cut just after the claim can leave the new name over an
    // empty file, which is the corrupt key we are trying not to produce.
    // A snapshot (`write_snapshot`) skips it: an empty file after a power
    // cut is replaced by the next snapshot, and its readers already treat
    // an unreadable file as "not yet".
    if durable {
        f.sync_all()?;
    }
    // The handle must be closed before the claim: on Windows the temp is
    // opened with no sharing at all, and a move needs its own access.
    drop(f);
    claim_path(tmp, path, claim, durable)?;
    if durable {
        sync_parent(path);
    }
    Ok(())
}

/// A file beside `path` that no other caller can be holding.
///
/// The name carries 8 random bytes *and* is created with create-new
/// semantics: the two together are what stops two minting threads from
/// meeting on one temp file. They did meet, on the fixed name
/// `identity.key.tmp`: both wrote it, the winner renamed it away, and
/// the loser's rename found nothing left to move and failed with
/// `NotFound` (os error 2) — the second Windows CI failure of
/// 2026-09-10. A random name alone would leave the collision merely
/// unlikely; `create_new` makes it an error rather than a shared file.
fn create_temp(path: &Path) -> io::Result<(fs::File, PathBuf)> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name to write"))?;
    let mut nonce = [0u8; 8];
    for _ in 0..8 {
        rand::rngs::OsRng.fill_bytes(&mut nonce);
        let tmp = dir.join(format!("{stem}.{}.tmp", hex::encode(nonce)));
        match create_new_private(&tmp) {
            Ok(f) => return Ok((f, tmp)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no free temporary name beside the identity",
    ))
}

/// Create a new file for this caller only: it must not exist, and nobody
/// else may read it while it is being written.
#[cfg(unix)]
fn create_new_private(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

#[cfg(windows)]
fn create_new_private(path: &Path) -> io::Result<fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        // No sharing: the key is in this file, and nothing else has any
        // business opening it in the moment before it is claimed.
        .share_mode(0)
        .open(path)
}

/// Move `tmp` onto `path`, atomically, honouring `claim`.
#[cfg(unix)]
fn claim_path(tmp: &Path, path: &Path, claim: Claim, _durable: bool) -> io::Result<()> {
    match claim {
        // `link(2)` is atomic and fails with `EEXIST` when the
        // destination is there — the `create_new` guard, applied to a
        // file whose content is already complete. It does not follow a
        // symlink at `path` either: an existing name of any kind is
        // `EEXIST`.
        Claim::Exclusive => {
            fs::hard_link(tmp, path)?;
            fs::remove_file(tmp)
        }
        Claim::Replace => fs::rename(tmp, path),
    }
}

/// Move `tmp` onto `path`, atomically, honouring `claim`.
///
/// `std::fs::rename` is not usable for `Claim::Exclusive`: on Windows it
/// is `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING` and there is no way
/// to unset that flag through `std`. `MoveFileExW` without the flag is
/// the create-new semantics this file needs, so it is called directly.
/// The `windows` crate is already a dependency of `core` on this target;
/// only the `Win32_Storage_FileSystem` feature had to be added for it.
#[cfg(windows)]
fn claim_path(tmp: &Path, path: &Path, claim: Claim, durable: bool) -> io::Result<()> {
    use windows::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    use windows::core::PCWSTR;

    // WRITE_THROUGH: the rename itself is on the disk before the call
    // returns. There is no directory handle to flush on Windows, so this
    // is the durability half of `sync_parent`.
    // A snapshot does not wait for the move to reach the disk.
    let mut flags = if durable {
        MOVEFILE_WRITE_THROUGH
    } else {
        Default::default()
    };
    if claim == Claim::Replace {
        flags |= MOVEFILE_REPLACE_EXISTING;
    }
    let from = wide(tmp);
    let to = wide(path);
    // SAFETY: both strings are NUL-terminated and outlive the call.
    let moved = unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), flags) };
    match moved {
        Ok(()) => Ok(()),
        Err(e) => {
            let err = win32_io_error(&e);
            if claim == Claim::Exclusive && err.kind() != io::ErrorKind::AlreadyExists {
                // Belt and braces, because this cannot be tried on this
                // machine and a device that loses its key is dead. The
                // documented failure for an occupied destination is
                // `ERROR_ALREADY_EXISTS`, which `win32_io_error` maps;
                // if some filesystem reports it another way, the caller
                // must still hear "somebody got there first" so it
                // adopts the winner. This only *classifies* a failure
                // that already happened — `MoveFileExW` did the refusing,
                // and nothing here can cause a replacement.
                if path.exists() {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, err));
                }
            }
            Err(err)
        }
    }
}

#[cfg(windows)]
fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// A `windows` error as an `io::Error` with the kind this file depends on.
#[cfg(windows)]
fn win32_io_error(e: &windows::core::Error) -> io::Error {
    const ERROR_FILE_EXISTS: i32 = 80;
    const ERROR_ALREADY_EXISTS: i32 = 183;
    let hr = e.code().0;
    // HRESULT_FROM_WIN32 keeps the Win32 code in the low word of 0x8007____.
    let code = if (hr as u32) & 0xFFFF_0000 == 0x8007_0000 {
        hr & 0xFFFF
    } else {
        hr
    };
    let err = io::Error::from_raw_os_error(code);
    // `std` already maps both of these to `AlreadyExists`, but the whole
    // guard hangs on that mapping, so say it here rather than inherit it.
    if matches!(code, ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS)
        && err.kind() != io::ErrorKind::AlreadyExists
    {
        return io::Error::new(io::ErrorKind::AlreadyExists, err);
    }
    err
}

/// Make the new name itself durable, not only the bytes under it.
///
/// Best effort: a filesystem that refuses `fsync` on a directory is not a
/// reason to fail a mint that otherwise succeeded.
#[cfg(unix)]
fn sync_parent(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = fs::File::open(dir).and_then(|f| f.sync_all());
    }
}

/// Nothing to do: `MOVEFILE_WRITE_THROUGH` already waited for the move to
/// reach the disk, and a directory has no handle to flush here.
#[cfg(windows)]
fn sync_parent(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    /// What every platform's `claim_path` must do, in one place, so the
    /// same sentence is checked on Linux, on macOS and on Windows rather
    /// than each platform being trusted to have got it right.
    ///
    /// Returns the broken clause rather than panicking, so the fake below
    /// can assert that a wrong claim is caught.
    fn check_claim_contract(
        claim: fn(&Path, &Path, Claim) -> io::Result<()>,
    ) -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let dst = dir.path().join("identity.key");
        let first = dir.path().join("first.tmp");
        fs::write(&first, b"first").map_err(|e| e.to_string())?;

        // A free name: the claim takes it and the bytes arrive whole.
        claim(&first, &dst, crate::atomic::Claim::Exclusive)
            .map_err(|e| format!("an exclusive claim of a free name failed: {e}"))?;
        if fs::read(&dst).ok().as_deref() != Some(&b"first"[..]) {
            return Err("the claimed file does not hold what was written".into());
        }
        if first.exists() {
            return Err("the temporary file outlived the claim".into());
        }

        // An occupied name: refused, with the kind `load_or_create`
        // switches on, and the file that was there is untouched.
        let second = dir.path().join("second.tmp");
        fs::write(&second, b"second").map_err(|e| e.to_string())?;
        match claim(&second, &dst, crate::atomic::Claim::Exclusive) {
            Ok(()) => return Err("an exclusive claim replaced an existing file".into()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("an occupied name must be AlreadyExists, was {e:?}")),
        }
        if fs::read(&dst).ok().as_deref() != Some(&b"first"[..]) {
            return Err("a refused claim changed the file that was there".into());
        }

        // The other half: `crate::atomic::Claim::Replace` is allowed to replace, which
        // is what `identity.json` needs on every enrolment.
        claim(&second, &dst, crate::atomic::Claim::Replace)
            .map_err(|e| format!("a replacing claim of an occupied name failed: {e}"))?;
        if fs::read(&dst).ok().as_deref() != Some(&b"second"[..]) {
            return Err("a replacing claim did not replace".into());
        }
        Ok(())
    }

    /// The Windows key-loss bug, as a property of this platform's claim.
    #[test]
    fn an_exclusive_claim_never_replaces_an_existing_file() {
        check_claim_contract(|t, p, c| claim_path(t, p, c, true))
            .expect("this platform's claim_path");
        // A snapshot claims the same way; only the flush differs.
        check_claim_contract(|t, p, c| claim_path(t, p, c, false))
            .expect("this platform's claim_path, not durable");
    }

    /// The same bug, as a fake, so it is visible from every platform's CI
    /// and not only from the one that has it. `fs::rename` replaces the
    /// destination — silently on Windows, where it was how the key file
    /// was written, and on Unix too — so a `claim_path` built on it must
    /// fail the contract above. If this test ever passes, the contract
    /// has stopped checking the thing it exists for.
    #[test]
    fn a_claim_that_renames_is_caught_by_the_contract() {
        fn renaming(tmp: &Path, path: &Path, _claim: Claim) -> io::Result<()> {
            fs::rename(tmp, path)
        }
        let caught = check_claim_contract(renaming);
        assert!(
            caught.is_err(),
            "a replacing claim passed the contract, so the contract proves nothing"
        );
        let why = caught.unwrap_err();
        assert!(
            why.contains("replaced an existing file"),
            "caught for the wrong reason: {why}"
        );
    }

    #[test]
    fn a_snapshot_replaces_whole_and_leaves_no_temporary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("live.json");
        write_snapshot(&path, b"{\"t\":1}").unwrap();
        write_snapshot(&path, b"{\"t\":2}").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"t\":2}");
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            vec![std::ffi::OsString::from("live.json")],
            "a temporary was left behind"
        );
    }

    /// The second Windows CI failure of 2026-09-10: both minting threads
    /// wrote the one fixed temp name `identity.key.tmp`, the winner
    /// renamed it away, and the loser's rename found nothing to move —
    /// `NotFound`, os error 2, reported as a failure to mint on a fresh
    /// directory. A temp name belongs to one caller.
    #[test]
    fn two_mints_never_share_a_temporary_name() {
        let dir = tempfile::tempdir().unwrap();
        // Any destination will do; the identity key is simply where this
        // was first found, when both threads picked "identity.key.tmp".
        let path = dir.path().join("some-state.json");
        let (a_file, a) = create_temp(&path).unwrap();
        let (b_file, b) = create_temp(&path).unwrap();
        assert_ne!(a, b, "two callers were handed one temporary file");
        assert!(a.exists() && b.exists(), "create_temp did not create");
        drop((a_file, b_file));
    }
}
