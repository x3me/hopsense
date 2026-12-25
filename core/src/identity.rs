//! Device identity: an Ed25519 keypair minted on first start, a per-device
//! salt for the network fingerprint, and the sink-assigned device id.
//!
//! The private key never leaves the machine. On Unix it is a 0600 file
//! opened without following symlinks; on Windows it is wrapped with DPAPI
//! (`CryptProtectData`) so only the same user on the same machine can read
//! it. There are no passwords and no bearer tokens anywhere.
//!
//! It is also written once and **never replaced**: see `Claim` below for
//! how the name is taken on each platform, and why `std::fs::rename` is
//! not how you take it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use rand::RngCore;
use serde::{Deserialize, Serialize};

const KEY_FILE: &str = "identity.key";
const META_FILE: &str = "identity.json";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Meta {
    public_key: String,
    salt: String,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    sink_url: Option<String>,
}

/// `Clone` so the loop can hand a worker its own copy to sign with; the
/// key is copied, never shared across threads.
#[derive(Clone)]
pub struct Identity {
    key: SigningKey,
    pub salt: [u8; 16],
    pub device_id: Option<String>,
    pub sink_url: Option<String>,
    dir: PathBuf,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("public_key", &self.public_key_str())
            .field("device_id", &self.device_id)
            .finish()
    }
}

impl Identity {
    /// Read the identity in `dir`, and never mint one.
    ///
    /// `Ok(None)` means there is nothing to read yet: a fresh install, or
    /// a half-written pair from a mint that is still in flight. This is
    /// what everything that only wants to *look* should call — the tray
    /// seeding its first menu, a status command, anything that is not the
    /// measurement loop. Minting is the loop's job, and exactly one caller
    /// doing it is how it stays safe.
    pub fn load(dir: &Path) -> io::Result<Option<Identity>> {
        let key_path = dir.join(KEY_FILE);
        let meta_path = dir.join(META_FILE);
        if !(key_path.exists() && meta_path.exists()) {
            return Ok(None);
        }
        Identity::read(dir, &key_path, &meta_path).map(Some)
    }

    /// Load the identity from `dir`, or mint one and persist it.
    pub fn load_or_create(dir: &Path) -> io::Result<Identity> {
        fs::create_dir_all(dir)?;
        let key_path = dir.join(KEY_FILE);
        let meta_path = dir.join(META_FILE);
        if key_path.exists() && meta_path.exists() {
            return Identity::read(dir, &key_path, &meta_path);
        }
        let mut seed = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        let mut salt = [0u8; 16];
        rand::rngs::OsRng.fill_bytes(&mut salt);
        let key = SigningKey::from_bytes(&seed);
        match write_secret(&key_path, &seed) {
            Ok(()) => {}
            // Somebody else minted one between the look above and this
            // write. `identity.key` is claimed, never replaced
            // (`crate::atomic::Claim::Exclusive`), so the loser learns about it here
            // rather than overwriting a key that has already been
            // enrolled — and the loser must take the winner's identity,
            // not fail.
            //
            // This is the first-run fault (found 2026-09-09): the tray
            // seeds its first menu from the store on one thread while the
            // measurement loop starts on another, both called this, and on
            // a brand-new state directory the loser killed the agent with
            // `cannot start: File exists (os error 17)` — on the very
            // first launch after an install and never again. The caller
            // that only wanted to look now calls `load`, so there is one
            // minter; this is the guard for the next two callers.
            //
            // Windows reached this arm for the first time on 2026-09-10.
            // Until then `write_secret` there was a rename, which
            // *replaces*, so there was no loser: both callers "won" and
            // the second key overwrote the first. An enrolled device that
            // lost that race lost the key the sink knows it by.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                return Identity::wait_for(dir).ok_or(e);
            }
            Err(e) => return Err(e),
        }
        let id = Identity {
            key,
            salt,
            device_id: None,
            sink_url: None,
            dir: dir.to_path_buf(),
        };
        id.save_meta()?;
        Ok(id)
    }

    /// The pair on disk, read and checked against each other.
    fn read(dir: &Path, key_path: &Path, meta_path: &Path) -> io::Result<Identity> {
        let seed = read_secret(key_path)?;
        let seed: [u8; 32] = seed.try_into().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "identity.key is not 32 bytes")
        })?;
        let key = SigningKey::from_bytes(&seed);
        let meta: Meta = serde_json::from_slice(&bounded_read(meta_path, 4096)?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let salt_vec = B64
            .decode(&meta.salt)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let salt: [u8; 16] = salt_vec
            .try_into()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "salt is not 16 bytes"))?;
        let expected = public_key_string(&key.verifying_key());
        if meta.public_key != expected {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "identity.json does not match identity.key",
            ));
        }
        Ok(Identity {
            key,
            salt,
            device_id: meta.device_id,
            sink_url: meta.sink_url,
            dir: dir.to_path_buf(),
        })
    }

    /// The identity another caller is in the middle of minting.
    ///
    /// `identity.key` exists but `identity.json` may not yet: the winner
    /// writes the key, then the metadata. The gap is two file operations
    /// wide, but each of them syncs, and on a loaded machine with a slow
    /// disk the quarter of a second this once allowed was not enough: the
    /// first build of 0.1.10 (2026-09-12) failed exactly this guard's test
    /// on the release runner with the winner still writing. So this waits
    /// up to about five seconds, polling, rather than declaring a first run
    /// broken. `None` when nothing readable appears in that time, which is
    /// a key with no metadata beside it — a genuinely broken state
    /// directory, and the caller reports it as the error it already had.
    fn wait_for(dir: &Path) -> Option<Identity> {
        for attempt in 0..100u64 {
            if let Ok(Some(id)) = Identity::load(dir) {
                return Some(id);
            }
            std::thread::sleep(std::time::Duration::from_millis(
                (5 * (attempt + 1)).min(50),
            ));
        }
        Identity::load(dir).ok().flatten()
    }

    /// Write `identity.json`, replacing whatever is there.
    ///
    /// **Deliberately `crate::atomic::Claim::Replace`, where the key beside it is
    /// `crate::atomic::Claim::Exclusive`** (decided 2026-09-10). The two files are not
    /// the same kind of thing: `identity.key` is minted once and can
    /// never be re-derived, so replacing it costs the device its
    /// enrolment; `identity.json` is *rewritten every time the sink
    /// grants or moves an enrolment* (`set_enrolment`), so a claim that
    /// refused an occupied path would break enrolment rather than
    /// protect anything. The worst a lost `identity.json` costs is a
    /// re-read of what the sink already knows.
    ///
    /// It still goes through `write_atomic`: the temp file is named for
    /// this caller alone (two `set_enrolment` calls at once must not meet
    /// on one temp path) and is flushed before the name points at it (a
    /// half-written `identity.json` fails the pair check in `read` and
    /// stops the agent as surely as a bad key).
    fn save_meta(&self) -> io::Result<()> {
        let meta = Meta {
            public_key: self.public_key_str(),
            salt: B64.encode(self.salt),
            device_id: self.device_id.clone(),
            sink_url: self.sink_url.clone(),
        };
        crate::atomic::write(
            &self.dir.join(META_FILE),
            &serde_json::to_vec_pretty(&meta)?,
            crate::atomic::Claim::Replace,
        )
    }

    /// Record the enrolment the sink granted.
    pub fn set_enrolment(&mut self, device_id: &str, sink_url: &str) -> io::Result<()> {
        self.device_id = Some(device_id.to_string());
        self.sink_url = Some(sink_url.to_string());
        self.save_meta()
    }

    pub fn verifying_key(&self) -> VerifyingKey {
        self.key.verifying_key()
    }

    /// `ed25519:<base64 of the 32 raw bytes>`, the protocol's form.
    pub fn public_key_str(&self) -> String {
        public_key_string(&self.key.verifying_key())
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.key.sign(message).to_bytes()
    }

    pub fn enrolled(&self) -> bool {
        self.device_id.is_some() && self.sink_url.is_some()
    }

    /// Set this directory's identity aside, for leaving a service
    /// (2026-09-14): `identity.key` and `identity.json` move into
    /// `left/<label>-<now>/` beside them, and the next
    /// [`Identity::load_or_create`] mints a fresh key and a fresh salt, so
    /// nothing a later service sees can be matched with what the earlier
    /// one saw. Returns the folder they went to.
    ///
    /// Moved, never deleted, and never overwritten: the folder is created
    /// new (a suffix is added if a second leave lands in the same second),
    /// so a key that turns out to be wanted again is still on the disk.
    ///
    /// The key moves first. Interrupted between the two moves, the
    /// directory holds an `identity.json` with no key, which `load` reads
    /// as nothing and `load_or_create` replaces with a fresh pair; the
    /// other order would leave a key with no metadata, which is the state
    /// `load_or_create` refuses to mint over.
    pub fn set_aside(dir: &Path, label: &str, now: i64) -> io::Result<PathBuf> {
        let key = dir.join(KEY_FILE);
        let meta = dir.join(META_FILE);
        if !key.exists() && !meta.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "there is no identity here to set aside",
            ));
        }
        let parent = dir.join(LEFT_DIR);
        private_dir(&parent, true)?;
        let base = format!("{}-{now}", folder_label(label));
        let mut target = parent.join(&base);
        let mut n = 1;
        loop {
            match private_dir(&target, false) {
                Ok(()) => break,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 100 => {
                    n += 1;
                    target = parent.join(format!("{base}-{n}"));
                }
                Err(e) => return Err(e),
            }
        }
        if key.exists() {
            fs::rename(&key, target.join(KEY_FILE))?;
        }
        if meta.exists() {
            fs::rename(&meta, target.join(META_FILE))?;
        }
        Ok(target)
    }
}

/// Where set-aside identities go, inside the state directory.
pub const LEFT_DIR: &str = "left";

/// A device id as a folder name: the sink chose it, so only letters,
/// digits, `-` and `_` survive, at most 64 of them.
fn folder_label(label: &str) -> String {
    let clean: String = label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    if clean.is_empty() {
        "device".into()
    } else {
        clean
    }
}

/// Create a directory only this user can enter (0700 on Unix; on Windows it
/// inherits the state directory's user-only ACL). `existing_ok` accepts one
/// that is already there, which must then be a real directory and not a
/// link to somewhere else.
fn private_dir(path: &Path, existing_ok: bool) -> io::Result<()> {
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut b = fs::DirBuilder::new();
        b.mode(0o700);
        b
    };
    #[cfg(not(unix))]
    let builder = fs::DirBuilder::new();
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(e) if existing_ok && e.kind() == io::ErrorKind::AlreadyExists => {
            let m = fs::symlink_metadata(path)?;
            if !m.is_dir() || m.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{} is not a directory", path.display()),
                ));
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

pub fn public_key_string(vk: &VerifyingKey) -> String {
    format!("ed25519:{}", B64.encode(vk.to_bytes()))
}

fn bounded_read(path: &Path, max: usize) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let f = fs::File::open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a regular file",
        ));
    }
    if meta.len() > max as u64 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    let mut buf = Vec::with_capacity(meta.len() as usize);
    f.take(max as u64 + 1).read_to_end(&mut buf)?;
    if buf.len() > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "file too large"));
    }
    Ok(buf)
}

// ------------------------------------------------- claiming a file name
//
// Two properties, and the Windows key-loss bug of 2026-09-10 came from
// having only one of them:
//
//  1. **Never replace an existing key.** Taking the name must be atomic
//     and must fail when something is already there, so the loser of a
//     mint race adopts the winner's identity (`load_or_create`) instead
//     of overwriting the key the sink enrolled the device by. Unix had
//     this from `create_new`; Windows did not, because `std::fs::rename`
//     is `MoveFileExW` *with* `MOVEFILE_REPLACE_EXISTING` and cannot be
//     asked to refuse.
//  2. **Never leave a partly written key.** A crash halfway through must
//     leave the old file or none, never a truncated one that reads as
//     corrupt. That is what the temp-file-then-rename was for, and it
//     stays.
//

/// Persist the freshly minted seed, and **never** over an existing key.
///
/// `crate::atomic::Claim::Exclusive` is the whole first-run guard: the loser of a race
/// gets `AlreadyExists` and `load_or_create` adopts the winner's
/// identity, instead of writing a second key over the one the sink may
/// already have enrolled.
#[cfg(unix)]
fn write_secret(path: &Path, seed: &[u8; 32]) -> io::Result<()> {
    crate::atomic::write(path, seed, crate::atomic::Claim::Exclusive)
}

#[cfg(unix)]
fn read_secret(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() || meta.len() != 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "identity.key is not a 32-byte file",
        ));
    }
    let mut buf = vec![0u8; 32];
    f.read_exact(&mut buf)?;
    Ok(buf)
}

/// Persist the freshly minted seed, and **never** over an existing key.
///
/// See the Unix twin above. This used to be `fs::write` to a fixed temp
/// name and `fs::rename` onto the key, which replaces on Windows: two
/// callers both "succeeded" and the second overwrote the first's key
/// (found by CI, 2026-09-10). `crate::atomic::Claim::Exclusive` is `MoveFileExW`
/// without `MOVEFILE_REPLACE_EXISTING`, which refuses instead.
#[cfg(windows)]
fn write_secret(path: &Path, seed: &[u8; 32]) -> io::Result<()> {
    crate::atomic::write(
        path,
        &dpapi::protect(seed)?,
        crate::atomic::Claim::Exclusive,
    )
}

#[cfg(windows)]
fn read_secret(path: &Path) -> io::Result<Vec<u8>> {
    let blob = bounded_read(path, 4096)?;
    dpapi::unprotect(&blob)
}

/// Copy a DPAPI output buffer without calling `slice::from_raw_parts` on an
/// empty or null buffer (`cbData == 0` may yield a null `pbData`, which is UB
/// in `from_raw_parts`, 2026-12-05).
///
/// # Safety
/// When `len > 0` and `ptr` is non-null, `ptr` must be valid for reads of
/// `len as usize` bytes.
#[cfg(any(windows, test))]
unsafe fn copy_dpapi_blob(ptr: *const u8, len: u32) -> Vec<u8> {
    if len == 0 || ptr.is_null() {
        return Vec::new();
    }
    // SAFETY: caller guarantees `ptr` is readable for `len` bytes.
    unsafe { std::slice::from_raw_parts(ptr, len as usize).to_vec() }
}

/// DPAPI wrapping of the key file, written against the documented
/// `CryptProtectData` / `CryptUnprotectData` signatures in `windows` 0.61.
/// Linted through the windows-gnu cross build, and built and tested on a
/// real Windows by CI's windows-msvc job.
#[cfg(windows)]
mod dpapi {
    use std::io;

    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows::core::PCWSTR;

    pub fn protect(secret: &[u8]) -> io::Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: secret.len() as u32,
            pbData: secret.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        let description: Vec<u16> = "HopSense device key\0".encode_utf16().collect();
        // SAFETY: input points at a live slice for the duration of the call;
        // output is filled by the API and freed with LocalFree below.
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR(description.as_ptr()),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| io::Error::other(e.to_string()))?;
            let out = super::copy_dpapi_blob(output.pbData, output.cbData);
            if !output.pbData.is_null() {
                let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(
                    output.pbData as *mut _,
                )));
            }
            Ok(out)
        }
    }

    pub fn unprotect(blob: &[u8]) -> io::Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: blob.len() as u32,
            pbData: blob.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as above.
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .map_err(|e| io::Error::other(e.to_string()))?;
            let out = super::copy_dpapi_blob(output.pbData, output.cbData);
            if !output.pbData.is_null() {
                let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(
                    output.pbData as *mut _,
                )));
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Verifier;

    #[test]
    fn mint_persist_reload() {
        let dir = tempfile::tempdir().unwrap();
        let mut id = Identity::load_or_create(dir.path()).unwrap();
        assert!(!id.enrolled());
        let pk = id.public_key_str();
        assert!(pk.starts_with("ed25519:"));
        let sig = id.sign(b"hello");
        id.set_enrolment("d_1", "https://sink.example").unwrap();
        let again = Identity::load_or_create(dir.path()).unwrap();
        assert_eq!(again.public_key_str(), pk);
        assert_eq!(again.salt, id.salt);
        assert_eq!(again.device_id.as_deref(), Some("d_1"));
        assert!(
            again
                .verifying_key()
                .verify(b"hello", &ed25519_dalek::Signature::from_bytes(&sig))
                .is_ok()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join(KEY_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    /// `load` reads and never writes: a state directory it was pointed at
    /// must look exactly the same afterwards.
    #[test]
    fn reading_an_identity_never_mints_one() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Identity::load(dir.path()).unwrap().is_none());
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            0,
            "looking created something"
        );
        // A key with no metadata beside it — the middle of a mint, or a
        // half-deleted directory — is nothing to read, not an error.
        let stray = [7u8; 32];
        fs::write(dir.path().join(KEY_FILE), stray).unwrap();
        assert!(Identity::load(dir.path()).unwrap().is_none());

        let minted = Identity::load_or_create(dir.path());
        // The stray key is not a valid pair, so minting over it fails
        // rather than silently replacing a key that may be enrolled.
        assert!(minted.is_err(), "a stray key is not quietly overwritten");
        // The bytes are the property, not the error: on Windows this
        // "failed" by replacing them (CI, 2026-09-10).
        assert_eq!(
            fs::read(dir.path().join(KEY_FILE)).unwrap(),
            stray,
            "the stray key's bytes were replaced"
        );
        // And the refused mint took its temporary file with it.
        assert_eq!(
            fs::read_dir(dir.path()).unwrap().count(),
            1,
            "a refused mint left something behind"
        );
    }

    /// The deliberate other half of the decision: `identity.json` is
    /// rewritten every time the sink grants or moves an enrolment, so it
    /// must replace. A `crate::atomic::Claim::Exclusive` here would fail the second
    /// enrolment and strand the device on the first sink it ever saw.
    #[test]
    fn enrolment_rewrites_the_metadata_where_the_key_is_never_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let mut id = Identity::load_or_create(dir.path()).unwrap();
        let key_before = fs::read(dir.path().join(KEY_FILE)).unwrap();
        id.set_enrolment("d_1", "https://sink.example").unwrap();
        id.set_enrolment("d_2", "https://other.example").unwrap();
        let again = Identity::load(dir.path())
            .unwrap()
            .expect("a readable pair");
        assert_eq!(again.device_id.as_deref(), Some("d_2"));
        assert_eq!(again.sink_url.as_deref(), Some("https://other.example"));
        assert_eq!(
            fs::read(dir.path().join(KEY_FILE)).unwrap(),
            key_before,
            "re-enrolling rewrote the key"
        );
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names.iter().any(|n| n.ends_with(".tmp")),
            "temporary files left behind: {names:?}"
        );
    }

    /// A guard on the guard, because the mistake this file just fixed
    /// compiles cleanly and passes every Linux test: on Windows
    /// `std::fs::rename` replaces the destination, so it can never be how
    /// the key file is written. Every `write_secret` must claim the name
    /// exclusively and must not reach for a rename of its own.
    #[test]
    fn every_write_secret_claims_the_key_exclusively() {
        let src = include_str!("identity.rs");
        // Built at run time so this line is not itself a third match.
        let needle = format!("fn {}", "write_secret");
        let mut seen = 0;
        for after in src.split(needle.as_str()).skip(1) {
            let body = after.split("\n}").next().unwrap_or(after);
            assert!(
                body.contains("crate::atomic::Claim::Exclusive"),
                "a write_secret that does not claim the key exclusively:\n{body}"
            );
            assert!(
                !body.contains("rename"),
                "a write_secret that renames onto the key:\n{body}"
            );
            seen += 1;
        }
        assert_eq!(
            seen, 2,
            "one write_secret per platform family; a new one must be checked here too"
        );
    }

    /// Leaving a service: the old pair is moved aside whole and still
    /// readable there, and the directory mints a fresh key and salt on the
    /// next load, unenrolled.
    #[test]
    fn a_set_aside_identity_is_kept_whole_and_the_next_load_mints_a_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut id = Identity::load_or_create(dir.path()).unwrap();
        id.set_enrolment("d_01OLD", "https://sink.example").unwrap();
        let old_key = fs::read(dir.path().join(KEY_FILE)).unwrap();

        let aside = Identity::set_aside(dir.path(), "d_01OLD", 1_789_000_000).unwrap();
        assert_eq!(aside, dir.path().join("left").join("d_01OLD-1789000000"));
        assert!(
            Identity::load(dir.path()).unwrap().is_none(),
            "nothing left in place"
        );
        assert_eq!(fs::read(aside.join(KEY_FILE)).unwrap(), old_key);
        let kept = Identity::load(&aside)
            .unwrap()
            .expect("the old pair reads back");
        assert_eq!(kept.public_key_str(), id.public_key_str());
        assert_eq!(kept.device_id.as_deref(), Some("d_01OLD"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for d in [dir.path().join("left"), aside.clone()] {
                let mode = fs::metadata(&d).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o700, "{}", d.display());
            }
        }

        let fresh = Identity::load_or_create(dir.path()).unwrap();
        assert!(!fresh.enrolled());
        assert_ne!(fresh.public_key_str(), id.public_key_str(), "a new key");
        assert_ne!(fresh.salt, id.salt, "and a new salt");

        // A second leave in the same second never lands on the first.
        let mut again = fresh;
        again
            .set_enrolment("d_01OLD", "https://sink.example")
            .unwrap();
        let second = Identity::set_aside(dir.path(), "d_01OLD", 1_789_000_000).unwrap();
        assert_ne!(second, aside);
        assert!(aside.join(KEY_FILE).exists() && second.join(KEY_FILE).exists());
    }

    #[test]
    fn a_hostile_device_id_cannot_steer_where_the_key_goes() {
        let dir = tempfile::tempdir().unwrap();
        Identity::load_or_create(dir.path()).unwrap();
        let aside = Identity::set_aside(dir.path(), "../../etc/x", 7).unwrap();
        assert_eq!(aside, dir.path().join("left").join("etcx-7"));
        Identity::load_or_create(dir.path()).unwrap();
        let aside = Identity::set_aside(dir.path(), "../..", 8).unwrap();
        assert_eq!(aside, dir.path().join("left").join("device-8"));
        // Nothing to set aside is an error, not an empty folder.
        let empty = tempfile::tempdir().unwrap();
        assert!(Identity::set_aside(empty.path(), "d", 9).is_err());
        assert!(!empty.path().join("left").exists());
    }

    /// Interrupted between the two moves: the key is gone and its metadata
    /// is not. That reads as nothing, and minting over it works.
    #[test]
    fn a_leave_interrupted_after_the_key_moved_still_mints_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let mut id = Identity::load_or_create(dir.path()).unwrap();
        id.set_enrolment("d_1", "https://sink.example").unwrap();
        fs::remove_file(dir.path().join(KEY_FILE)).unwrap();
        assert!(Identity::load(dir.path()).unwrap().is_none());
        let fresh = Identity::load_or_create(dir.path()).unwrap();
        assert!(!fresh.enrolled(), "the stale metadata is not adopted");
        assert!(!Identity::load(dir.path()).unwrap().unwrap().enrolled());
    }

    /// The first-run fault: the tray thread and the measurement thread
    /// both asked for an identity on a state directory that had none, and
    /// the loser of the `create_new` race killed the agent with
    /// "File exists (os error 17)" (2026-09-09). Whoever loses now takes
    /// the winner's identity.
    #[test]
    fn two_threads_minting_at_once_agree_rather_than_one_failing() {
        for _ in 0..20 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_path_buf();
            let start = std::sync::Arc::new(std::sync::Barrier::new(2));
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    let path = path.clone();
                    let start = start.clone();
                    std::thread::spawn(move || {
                        start.wait();
                        Identity::load_or_create(&path)
                    })
                })
                .collect();
            let keys: Vec<String> = handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap()
                        .expect("neither caller may fail on a fresh directory")
                        .public_key_str()
                })
                .collect();
            assert_eq!(keys[0], keys[1], "one identity, not two");
        }
    }

    #[test]
    fn empty_or_null_dpapi_blob_copies_as_empty_without_ub() {
        // SAFETY: zero length and null pointer take the guarded early return.
        assert!(unsafe { copy_dpapi_blob(std::ptr::null(), 0) }.is_empty());
        // SAFETY: null pointer with non-zero length also returns empty.
        assert!(unsafe { copy_dpapi_blob(std::ptr::null(), 4) }.is_empty());
        let data = [1u8, 2, 3];
        // SAFETY: zero length does not dereference `data`.
        assert!(unsafe { copy_dpapi_blob(data.as_ptr(), 0) }.is_empty());
        // SAFETY: `data` has 3 readable bytes.
        assert_eq!(unsafe { copy_dpapi_blob(data.as_ptr(), 3) }, vec![1, 2, 3]);
    }
}
