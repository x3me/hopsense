//! Linux installs itself (`design/updates.md`, decision 6).
//!
//! The same trust rule as the macOS helper: the enrolled sink chooses which
//! of our signed releases and when, never what code.
//!
//! - The archive comes from the enrolled sink over HTTPS, never through a
//!   redirect, and only from the sink's own assets path. With no account,
//!   the brand's update origin stands in for the sink, for updates only
//!   (`design/updates.md`, "An agent with no account").
//! - It must carry a minisign signature by the release key whose public
//!   half is compiled into this build.
//! - It must be strictly newer than the running version.
//! - A build without the key (every build from source) stays notify-only
//!   (decision 5).
//!
//! Installing means:
//! 1. Unpack the two binaries into a staging directory beside the running
//!    one.
//! 2. Run the new agent once to see it start and name the version the
//!    manifest promised.
//! 3. Swap each file, keeping the one it replaces as `<name>.previous`.
//! 4. Ask systemd to restart the user unit, which starts the new binary.
//!
//! Only an agent that systemd runs from the unit `autostart install` wrote
//! installs anything: that is who restarts it.

use std::fs;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hopsense_core::platform::subprocess::run_bounded;
use hopsense_core::wire::{Client, UpdateManifest};

use crate::autoupdate::{self, Outcome};

/// The release public key, compiled in by the release job. Absent from
/// every build from source.
pub const PUBLIC_KEY: Option<&str> = option_env!("HOPSENSE_UPDATER_PUBLIC_KEY");

const MAX_EXPANDED: u64 = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 256;
const AGENT: &str = "hopsense-agent";
const PANEL: &str = "hopsense-panel";

/// One install at a time in this process.
static INSTALLING: AtomicBool = AtomicBool::new(false);

/// Whether `key` is a minisign public key in Tauri's base64 wrapping.
pub fn valid_public_key(key: &str) -> bool {
    use base64::Engine;
    key.len() <= 1024
        && base64::engine::general_purpose::STANDARD
            .decode(key.trim())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .is_some_and(|s| minisign_verify::PublicKey::decode(&s).is_ok())
}

/// The signature check the macOS helper makes, over the archive's bytes.
pub fn verify_signature(bytes: &[u8], signature: &str, public_key: &str) -> Result<(), String> {
    use base64::Engine;
    if signature.len() > 2048 || public_key.len() > 1024 {
        return Err("signature input exceeds its size limit".into());
    }
    let decode = |s: &str| -> Result<String, String> {
        let raw = base64::engine::general_purpose::STANDARD
            .decode(s.trim())
            .map_err(|e| e.to_string())?;
        String::from_utf8(raw).map_err(|e| e.to_string())
    };
    let key = minisign_verify::PublicKey::decode(&decode(public_key)?)
        .map_err(|e| format!("public key: {e}"))?;
    let sig = minisign_verify::Signature::decode(&decode(signature)?)
        .map_err(|e| format!("signature: {e}"))?;
    key.verify(bytes, &sig, true)
        .map_err(|_| "the update is not signed by the release key".to_string())
}

/// The binaries an archive held, unpacked into the staging directory.
#[derive(Debug, PartialEq)]
pub struct Staged {
    pub agent: PathBuf,
    pub panel: Option<PathBuf>,
}

/// Unpack the release tarball into `dest`: only the agent and the panel, at
/// the top or under one top-level directory, as regular files. A path that
/// climbs out, a link, a device, a duplicate or an archive that expands past
/// its bound is refused. Everything else in it (the README, `install.sh`) is
/// skipped.
pub fn unpack(bytes: &[u8], dest: &Path) -> Result<Staged, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let gz = flate2::read::GzDecoder::new(bytes).take(MAX_EXPANDED);
    let mut archive = tar::Archive::new(gz);
    let mut agent = None;
    let mut panel = None;
    let entries = archive.entries().map_err(|e| format!("archive: {e}"))?;
    for (n, entry) in entries.enumerate() {
        if n >= MAX_ENTRIES {
            return Err("the archive has too many entries".into());
        }
        let mut entry = entry.map_err(|e| format!("archive: {e}"))?;
        let path = entry
            .path()
            .map_err(|e| format!("archive path: {e}"))?
            .into_owned();
        let parts: Vec<_> = path.components().collect();
        if parts
            .iter()
            .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
            || parts.len() > 2
        {
            return Err(format!("unsafe path in the archive: {}", path.display()));
        }
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err(format!(
                "not a regular file in the archive: {}",
                path.display()
            ));
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let slot = match name {
            AGENT => &mut agent,
            PANEL => &mut panel,
            _ => continue,
        };
        if slot.is_some() {
            return Err(format!("the archive holds {name} twice"));
        }
        let target = dest.join(name);
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&target)
            .map_err(|e| format!("staging {name}: {e}"))?;
        io::copy(&mut entry, &mut out).map_err(|e| format!("staging {name}: {e}"))?;
        out.sync_all().map_err(|e| format!("staging {name}: {e}"))?;
        *slot = Some(target);
    }
    let agent = agent.ok_or("the archive holds no agent")?;
    Ok(Staged { agent, panel })
}

/// Run the staged agent once: it must start on this machine and name the
/// version the manifest promised, or nothing is replaced.
pub fn preflight(candidate: &Path, version: &str) -> Result<(), String> {
    let exe = candidate.to_str().ok_or("staging path is not text")?;
    let out = run_bounded(&[exe, "--version"], Duration::from_secs(15), 4096)
        .map_err(|e| format!("the new agent does not run here: {e:?}"))?;
    let named = out.stdout.split_whitespace().any(|w| w == version);
    if !out.success || !named {
        return Err(format!(
            "the new agent reports {:?}, not {version}",
            out.stdout.trim()
        ));
    }
    Ok(())
}

/// Replace `installed` with `staged`, keeping the old one as
/// `<name>.previous`. Both renames stay in one directory, so each is
/// atomic; a failed second one puts the first back.
pub fn swap(installed: &Path, staged: &Path) -> Result<(), String> {
    let name = installed
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("the installed binary has no name")?;
    let previous = installed.with_file_name(format!("{name}.previous"));
    fs::rename(installed, &previous).map_err(|e| format!("keeping {name}: {e}"))?;
    if let Err(e) = fs::rename(staged, installed) {
        let _ = fs::rename(&previous, installed);
        return Err(format!("replacing {name}: {e}"));
    }
    Ok(())
}

/// The architecture as the release names it.
pub fn release_arch() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("x86_64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

/// Whether this agent can install unattended: an official build with an
/// https origin to install from (`origin`: the enrolled sink, or with no
/// account the brand's update origin, `Daemon::update_origin`), run by
/// systemd from the unit `autostart install` wrote for this very binary,
/// in a directory it may write.
pub fn capable(origin: Option<&str>) -> bool {
    origin.is_some_and(|s| s.starts_with("https://")) && installable()
}

/// The half of [`capable`] that is about this build and this machine
/// rather than about the origin: an official build with the release
/// key, a published architecture, run by systemd from our own unit, in a
/// directory it may write. The tray asks this to decide whether its Update
/// item installs or merely points at a download (2026-09-21): the
/// enrolment half is `update::can_install`'s, which every platform shares.
pub fn installable() -> bool {
    PUBLIC_KEY.is_some_and(valid_public_key)
        && release_arch().is_some()
        && managed_by_unit()
        && current_dir_writable()
}

/// Run by systemd (`INVOCATION_ID` is set for every unit's process) from a
/// unit whose `ExecStart` names this binary. Also half of
/// `modules::server_mode`.
pub(crate) fn managed_by_unit() -> bool {
    if std::env::var_os("INVOCATION_ID").is_none() {
        return false;
    }
    let (Some(layout), Ok(exe)) = (
        crate::autostart::linux::Layout::from_env(),
        std::env::current_exe(),
    ) else {
        return false;
    };
    let unit = layout.unit_path(&crate::config::brand().slug);
    let Ok(text) = hopsense_core::wire::read_capped(
        &mut match fs::File::open(&unit) {
            Ok(f) => f,
            Err(_) => return false,
        },
        64 * 1024,
    ) else {
        return false;
    };
    let quoted = crate::autostart::linux::unit_quote(&exe.display().to_string());
    String::from_utf8_lossy(&text.0).contains(&format!("ExecStart={quoted} "))
}

fn current_dir_writable() -> bool {
    use std::os::unix::fs::MetadataExt;
    let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    else {
        return false;
    };
    // SAFETY: getuid cannot fail.
    let uid = unsafe { libc::getuid() };
    fs::metadata(&dir).is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o200 != 0)
}

/// Install in the background from `sink`, the origin updates come from:
/// the enrolled sink, or with no account the brand's update origin. The
/// outcome reaches the sink through `update-result.json`, as the macOS
/// helper's does: written before the restart, and read by the agent that
/// follows.
pub fn launch(state_dir: &Path, sink: &str, running: &str, mode: &str) -> Result<(), String> {
    if INSTALLING.swap(true, Ordering::SeqCst) {
        return Err("an update is already being installed".into());
    }
    let (state_dir, sink, running, mode) = (
        state_dir.to_path_buf(),
        sink.to_string(),
        running.to_string(),
        mode.to_string(),
    );
    std::thread::Builder::new()
        .name("update".into())
        .spawn(move || {
            let result = install(&sink, &running);
            let now = hopsense_core::probe::wall_now() as i64;
            let outcome = match &result {
                Ok(Some(v)) => Outcome {
                    version: v.clone(),
                    outcome: "installed".into(),
                    message: None,
                    ts: now,
                    mode: Some(mode.clone()),
                },
                Ok(None) => Outcome {
                    version: running.clone(),
                    outcome: "current".into(),
                    message: None,
                    ts: now,
                    mode: Some(mode.clone()),
                },
                Err((v, why)) => Outcome {
                    version: v.clone(),
                    outcome: "failed".into(),
                    message: Some(why.clone()),
                    ts: now,
                    mode: Some(mode.clone()),
                },
            };
            if let Err(e) = autoupdate::write_result(&state_dir, &outcome) {
                log::warn!("update: could not record the outcome: {e}");
            }
            match result {
                Ok(Some(v)) => {
                    log::info!("update: {v} installed; restarting");
                    restart();
                }
                Ok(None) => log::info!("update: nothing newer on the sink"),
                Err((v, why)) => log::warn!("update: {v} not installed: {why}"),
            }
            INSTALLING.store(false, Ordering::SeqCst);
        })
        .map(|_| ())
        .map_err(|e| {
            INSTALLING.store(false, Ordering::SeqCst);
            format!("could not start the installer: {e}")
        })
}

/// Everything up to and including the swap. `Ok(None)`: nothing newer.
/// The error carries the version it was about.
fn install(sink: &str, running: &str) -> Result<Option<String>, (String, String)> {
    let unknown = |why: String| ("unknown".to_string(), why);
    let key = PUBLIC_KEY.ok_or_else(|| unknown("this build carries no release key".into()))?;
    let arch = release_arch().ok_or_else(|| unknown("no release for this architecture".into()))?;
    let brand = crate::config::brand();
    let client = Client::with_timeout(sink, running, "linux", arch, Duration::from_secs(300));
    let manifest = client
        .update_manifest("linux", &brand.slug, arch)
        .map_err(|e| unknown(format!("the update feed: {e}")))?;
    let Some((version, bytes)) = verified_release(sink, manifest, running, key, |url| {
        client
            .update_asset(url)
            .map_err(|e| format!("download: {e}"))
    })?
    else {
        return Ok(None);
    };
    let fail = |why: String| (version.clone(), why);
    let exe = std::env::current_exe().map_err(|e| fail(format!("the running agent: {e}")))?;
    let dir = exe
        .parent()
        .ok_or_else(|| fail("the running agent has no directory".into()))?;
    let stage = tempfile::Builder::new()
        .prefix(".hopsense-update-")
        .tempdir_in(dir)
        .map_err(|e| fail(format!("staging beside {}: {e}", dir.display())))?;
    let staged = unpack(&bytes, stage.path()).map_err(fail)?;
    // Free the archive buffer before spawning preflight and swapping binaries
    // (2026-12-05).
    drop(bytes);
    preflight(&staged.agent, &version).map_err(fail)?;
    swap(&exe, &staged.agent).map_err(fail)?;
    // The panel is replaced only where one is installed beside the agent.
    let panel = dir.join(PANEL);
    if let Some(new_panel) = staged.panel.as_deref().filter(|_| panel.is_file()) {
        if let Err(e) = swap(&panel, new_panel) {
            log::warn!("update: the panel was not replaced: {e}");
        }
    }
    Ok(Some(version))
}

/// A release worth unpacking: its version and its signed bytes.
pub(crate) type Verified = (String, Vec<u8>);

/// The trust rule between a manifest and bytes worth unpacking
/// (`design/updates.md`, decision 3), whoever runs `origin`: nothing unless
/// strictly newer than `running`; the archive only from exactly
/// `<origin>/updates/assets/<sha256>` (`update_asset_ok`), fetched by
/// `fetch`, the agent's own client (HTTPS, no redirects, bounded); and only
/// bytes signed by the release key `key`. `Ok(None)`: nothing to install.
/// The error carries the version it was about.
pub(crate) fn verified_release(
    origin: &str,
    manifest: Option<UpdateManifest>,
    running: &str,
    key: &str,
    fetch: impl FnOnce(&str) -> Result<Vec<u8>, String>,
) -> Result<Option<Verified>, (String, String)> {
    let Some(manifest) = manifest else {
        return Ok(None);
    };
    let version = manifest.version.clone();
    let fail = |why: String| (version.clone(), why);
    if crate::version::compare_versions(&version, running) != std::cmp::Ordering::Greater {
        return Ok(None);
    }
    if !hopsense_core::wire::update_asset_ok(origin, &manifest.url) {
        return Err(fail(
            "the update is not offered from the update origin's own address".into(),
        ));
    }
    let bytes = fetch(&manifest.url).map_err(fail)?;
    verify_signature(&bytes, &manifest.signature, key).map_err(fail)?;
    Ok(Some((version, bytes)))
}

/// Restart the user unit without waiting: systemd stops this process and
/// starts the binary now in its place.
fn restart() {
    let unit = crate::autostart::linux::Layout::unit_name(&crate::config::brand().slug);
    if let Err(e) = run_bounded(
        &["systemctl", "--user", "--no-block", "restart", &unit],
        Duration::from_secs(20),
        4096,
    ) {
        log::warn!("update: systemctl restart {unit}: {e:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tarball(entries: &[(&str, &[u8], tar::EntryType)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, body, kind) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(*kind);
            h.set_size(body.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            // `append_data` checks the path; this writes the raw name so a
            // hostile archive can be built for the negative cases.
            let name = path.as_bytes();
            h.as_old_mut().name[..name.len()].copy_from_slice(name);
            h.set_cksum();
            builder.append(&h, *body).unwrap();
        }
        let tar = builder.into_inner().unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        gz.finish().unwrap()
    }

    const FILE: tar::EntryType = tar::EntryType::Regular;

    #[test]
    fn only_the_two_binaries_are_unpacked() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = tarball(&[
            (
                "hopsense-0.1.22-linux-x86_64/hopsense-agent",
                b"agent",
                FILE,
            ),
            (
                "hopsense-0.1.22-linux-x86_64/hopsense-panel",
                b"panel",
                FILE,
            ),
            (
                "hopsense-0.1.22-linux-x86_64/install.sh",
                b"#!/bin/sh",
                FILE,
            ),
        ]);
        let staged = unpack(&bytes, dir.path()).unwrap();
        assert_eq!(fs::read(&staged.agent).unwrap(), b"agent");
        assert_eq!(fs::read(staged.panel.unwrap()).unwrap(), b"panel");
        assert!(!dir.path().join("install.sh").exists());
    }

    #[test]
    fn a_hostile_archive_is_refused() {
        for (name, entries) in [
            ("climbs out", vec![("../hopsense-agent", &b"x"[..], FILE)]),
            ("absolute", vec![("/tmp/hopsense-agent", &b"x"[..], FILE)]),
            ("deep", vec![("a/b/hopsense-agent", &b"x"[..], FILE)]),
            (
                "a link",
                vec![("hopsense-agent", &b""[..], tar::EntryType::Symlink)],
            ),
            (
                "twice",
                vec![
                    ("hopsense-agent", &b"x"[..], FILE),
                    ("d/hopsense-agent", &b"y"[..], FILE),
                ],
            ),
            ("no agent", vec![("hopsense-panel", &b"x"[..], FILE)]),
        ] {
            let dir = tempfile::tempdir().unwrap();
            assert!(unpack(&tarball(&entries), dir.path()).is_err(), "{name}");
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(unpack(b"not a tarball", dir.path()).is_err());
    }

    #[test]
    fn a_swap_keeps_the_previous_binary_and_restores_it_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("hopsense-agent");
        let staged = dir.path().join("staged");
        fs::write(&installed, b"old").unwrap();
        fs::write(&staged, b"new").unwrap();
        swap(&installed, &staged).unwrap();
        assert_eq!(fs::read(&installed).unwrap(), b"new");
        assert_eq!(
            fs::read(dir.path().join("hopsense-agent.previous")).unwrap(),
            b"old"
        );
        // A staged file that is gone: the installed one is put back.
        assert!(swap(&installed, &dir.path().join("missing")).is_err());
        assert_eq!(fs::read(&installed).unwrap(), b"new");
    }

    #[test]
    fn the_preflight_runs_the_new_agent_and_reads_its_version() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("hopsense-agent");
        fs::write(&fake, "#!/bin/sh\necho hopsense-agent 0.1.22\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(preflight(&fake, "0.1.22").is_ok());
        assert!(preflight(&fake, "0.1.23").is_err(), "a different version");
        assert!(preflight(&dir.path().join("missing"), "0.1.22").is_err());
    }

    /// The fixture the macOS helper verifies too
    /// (`spec/conformance/update-signature.json`): one format, one verifier
    /// rule, whichever platform installs.
    #[test]
    fn the_release_signature_fixture_verifies_and_nothing_else_does() {
        let f: serde_json::Value =
            serde_json::from_str(include_str!("../../spec/conformance/update-signature.json"))
                .unwrap();
        let message = f["message"].as_str().unwrap().as_bytes();
        let signature = f["signature"].as_str().unwrap();
        let key = f["public_key"].as_str().unwrap();
        assert!(valid_public_key(key));
        assert!(verify_signature(message, signature, key).is_ok());
        assert!(verify_signature(b"modified", signature, key).is_err());
        assert!(verify_signature(message, "garbage", key).is_err());
        assert!(verify_signature(message, signature, "garbage").is_err());
        assert!(!valid_public_key(&"A".repeat(2000)));
    }

    /// An agent with no account installs from the brand's update origin
    /// (2026-12-24) under the trust rule word for word: only a newer
    /// release, only from that origin's own assets path, only signed by
    /// the release key. The fixture is the one the macOS helper verifies.
    #[test]
    fn only_a_newer_release_signed_and_served_by_the_update_origin_is_taken() {
        let f: serde_json::Value =
            serde_json::from_str(include_str!("../../spec/conformance/update-signature.json"))
                .unwrap();
        let message = f["message"].as_str().unwrap().as_bytes().to_vec();
        let signature = f["signature"].as_str().unwrap().to_string();
        let key = f["public_key"].as_str().unwrap();
        let origin = "https://updates.example";
        let asset = format!("{origin}/updates/assets/{}", "a".repeat(64));
        let manifest = |version: &str, url: &str, signature: &str| {
            Some(UpdateManifest {
                version: version.into(),
                url: url.into(),
                signature: signature.into(),
            })
        };
        let serve = |bytes: Vec<u8>| move |_: &str| Ok::<_, String>(bytes);
        let never = |_: &str| -> Result<Vec<u8>, String> { panic!("nothing is downloaded") };

        let taken = verified_release(
            origin,
            manifest("0.2.0", &asset, &signature),
            "0.1.0",
            key,
            serve(message.clone()),
        )
        .unwrap();
        assert_eq!(taken, Some(("0.2.0".into(), message.clone())));

        assert_eq!(
            verified_release(origin, None, "0.1.0", key, never),
            Ok(None),
            "no manifest (204): nothing"
        );
        for older in ["0.1.0", "0.0.9", "garbage"] {
            assert_eq!(
                verified_release(
                    origin,
                    manifest(older, &asset, &signature),
                    "0.1.0",
                    key,
                    never
                ),
                Ok(None),
                "{older}"
            );
        }
        for elsewhere in [
            format!("https://sink.example/updates/assets/{}", "a".repeat(64)),
            format!("http://updates.example/updates/assets/{}", "a".repeat(64)),
            format!("{origin}/updates/assets/short"),
            format!("{origin}/download/{}", "a".repeat(64)),
        ] {
            let got = verified_release(
                origin,
                manifest("0.2.0", &elsewhere, &signature),
                "0.1.0",
                key,
                never,
            );
            assert!(
                matches!(&got, Err((v, _)) if v == "0.2.0"),
                "{elsewhere}: {got:?}"
            );
        }
        let forged = verified_release(
            origin,
            manifest("0.2.0", &asset, &signature),
            "0.1.0",
            key,
            serve(b"modified".to_vec()),
        );
        assert!(forged.is_err(), "a bad signature: {forged:?}");
        let unsigned = verified_release(
            origin,
            manifest("0.2.0", &asset, "garbage"),
            "0.1.0",
            key,
            serve(message),
        );
        assert!(unsigned.is_err());
        let cut = verified_release(
            origin,
            manifest("0.2.0", &asset, &signature),
            "0.1.0",
            key,
            |_: &str| Err("download: redirect refused".into()),
        );
        assert_eq!(
            cut,
            Err(("0.2.0".into(), "download: redirect refused".into()))
        );
    }

    #[test]
    fn a_build_from_source_cannot_install() {
        if PUBLIC_KEY.is_none() {
            assert!(!capable(Some("https://sink.example")));
        }
        assert!(!capable(Some("http://sink.example")));
        assert!(!capable(None));
    }
}
