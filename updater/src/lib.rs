//! Protocol and archive policy. Tested on every platform; only the macOS
//! executable links Tauri. The measurement agent and panel remain separate.
use std::collections::HashSet;
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use url::Url;

pub mod transaction;

pub const MAX_DOWNLOAD: usize = 128 * 1024 * 1024;
const MAX_EXPANDED: u64 = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
pub const PUBLIC_KEY: &str = env!("HOPSENSE_UPDATER_PUBLIC_KEY");

pub fn valid_public_key(key: &str) -> bool {
    use base64::Engine;
    if key.len() > 1024 {
        return false;
    }
    base64::engine::general_purpose::STANDARD
        .decode(key.trim())
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .is_some_and(|s| minisign_verify::PublicKey::decode(&s).is_ok())
}

/// The same signature format and verifier used by Tauri. The packager
/// runs this with the helper it actually ships, catching mismatched CI keys.
pub fn verify_signature(bytes: &[u8], signature: &str, public_key: &str) -> Result<()> {
    use base64::Engine;
    ensure!(
        bytes.len() <= MAX_DOWNLOAD && signature.len() <= 2048 && public_key.len() <= 1024,
        "signature input exceeds its size limit"
    );
    let decode = |s: &str| -> Result<String> {
        Ok(String::from_utf8(
            base64::engine::general_purpose::STANDARD.decode(s.trim())?,
        )?)
    };
    let key = minisign_verify::PublicKey::decode(&decode(public_key)?)?;
    let signature = minisign_verify::Signature::decode(&decode(signature)?)?;
    key.verify(bytes, &signature, true)?;
    Ok(())
}

/// Tauri's dynamic latest.json shape, bounded before JSON decoding.
#[derive(Debug, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub url: String,
    pub signature: String,
}
impl UpdateManifest {
    pub const MAX_BYTES: usize = 16 * 1024;
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= Self::MAX_BYTES,
            "update manifest is too large"
        );
        let manifest: Self = serde_json::from_slice(bytes)?;
        ensure!(
            manifest.version.len() <= 64
                && manifest.signature.len() <= 2048
                && manifest.url.len() <= 4096,
            "update metadata is too large"
        );
        let version = semver::Version::parse(&manifest.version)?;
        ensure!(
            version.pre.is_empty() && version.build.is_empty(),
            "updates require a stable version"
        );
        Ok(manifest)
    }
}

pub fn valid_brand(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

pub fn feed_url(sink: &str, brand: &str, arch: &str) -> Result<Url> {
    ensure!(valid_brand(brand), "invalid brand");
    ensure!(
        matches!(arch, "aarch64" | "x86_64"),
        "unsupported macOS architecture"
    );
    let mut url = Url::parse(sink)?;
    ensure!(
        url.scheme() == "https" && url.host_str().is_some(),
        "updates require an HTTPS sink"
    );
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "invalid sink URL"
    );
    let path = format!(
        "{}/updates/{brand}/darwin/{arch}/latest.json",
        url.path().trim_end_matches('/')
    );
    url.set_path(&path);
    Ok(url)
}

pub fn check_download_url(feed: &Url, download: &Url) -> Result<()> {
    ensure!(
        download.origin() == feed.origin() && download.scheme() == "https",
        "the update must be served by the origin its feed came from"
    );
    ensure!(
        download.username().is_empty()
            && download.password().is_none()
            && download.query().is_none()
            && download.fragment().is_none(),
        "invalid archive URL"
    );
    let base = feed
        .path()
        .rsplit_once("/updates/")
        .context("invalid feed path")?
        .0;
    ensure!(
        download
            .path()
            .starts_with(&format!("{base}/updates/assets/")),
        "invalid archive path"
    );
    // A rule about the name only: nothing compares these digits with the
    // bytes that are downloaded. What authenticates the archive is its
    // signature (`verify_signature`).
    let digest = download
        .path()
        .strip_prefix(&format!("{base}/updates/assets/"))
        .unwrap_or_default();
    ensure!(
        digest.len() == 64
            && digest
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "the archive URL must name its digest"
    );
    Ok(())
}

pub fn read_bounded(path: &Path, max: usize) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    ensure!(file.metadata()?.is_file(), "expected an ordinary file");
    let mut out = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut out)?;
    ensure!(out.len() <= max, "file exceeds its size limit");
    Ok(out)
}

#[derive(Debug, Deserialize)]
pub struct Enrolment {
    pub device_id: Option<String>,
    pub sink_url: Option<String>,
}

pub fn enrolled_sink(state: &Path) -> Result<String> {
    let meta: Enrolment =
        serde_json::from_slice(&read_bounded(&state.join("identity.json"), 64 * 1024)?)?;
    ensure!(
        meta.device_id.is_some_and(|id| !id.is_empty()),
        "Enrol with a provider before checking for updates."
    );
    meta.sink_url.context("This device has no enrolled sink.")
}

/// The origin this run reads its feed from (`design/updates.md`, "An agent
/// with no account"). The agent names it (`--origin`): its enrolled sink,
/// or with no account the brand's update origin. It is held to the
/// enrolment in the state folder, read again before each step that
/// matters: an enrolled agent's origin must be its sink, and an agent that
/// enrolled or left since it named one is told to check again. With no
/// origin named (an agent from before 2026-12-24) the enrolled sink, as
/// before. Never followed anywhere but HTTPS (`feed_url`).
pub fn update_origin(state: &Path, named: Option<&str>) -> Result<String> {
    let path = state.join("identity.json");
    let meta: Option<Enrolment> = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        _ => Some(serde_json::from_slice(&read_bounded(&path, 64 * 1024)?)?),
    };
    let sink = meta
        .filter(|m| m.device_id.as_deref().is_some_and(|id| !id.is_empty()))
        .and_then(|m| m.sink_url);
    let same = |a: &str, b: &str| a.trim_end_matches('/') == b.trim_end_matches('/');
    match (sink, named) {
        (Some(sink), Some(named)) => {
            ensure!(
                same(&sink, named),
                "Enrolment changed; check for updates again."
            );
            Ok(sink)
        }
        (Some(sink), None) => Ok(sink),
        (None, Some(named)) => Ok(named.to_string()),
        (None, None) => bail!("Enrol with a provider before checking for updates."),
    }
}

/// The helper's arguments, as the agent passes them:
/// `--state-dir S --agent-pid P [--origin O] [--unattended | --asked] --
/// <agent args>`. `None` for any other shape.
#[derive(Debug, PartialEq)]
pub struct HelperArgs {
    pub state: std::ffi::OsString,
    pub pid: std::ffi::OsString,
    pub origin: Option<String>,
    pub unattended: bool,
    pub asked: bool,
    /// Where the agent's own arguments start.
    pub rest: usize,
}

pub fn helper_args(args: &[std::ffi::OsString]) -> Option<HelperArgs> {
    let at = |i: usize| args.get(i).and_then(|a| a.to_str());
    if at(1) != Some("--state-dir") || at(3) != Some("--agent-pid") {
        return None;
    }
    let mut i = 5;
    let origin = if at(i) == Some("--origin") {
        let o = at(i + 1)?.to_string();
        i += 2;
        Some(o)
    } else {
        None
    };
    let asked = at(i) == Some("--asked");
    let unattended = asked || at(i) == Some("--unattended");
    if unattended {
        i += 1;
    }
    (at(i) == Some("--")).then(|| HelperArgs {
        state: args[2].clone(),
        pid: args[4].clone(),
        origin,
        unattended,
        asked,
        rest: i + 1,
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct BundleInfo {
    #[serde(rename = "CFBundleIdentifier")]
    pub id: String,
    #[serde(rename = "CFBundleShortVersionString")]
    pub version: String,
    #[serde(rename = "CFBundleExecutable")]
    pub executable: String,
    #[serde(rename = "CFBundleName")]
    pub name: String,
}

impl BundleInfo {
    pub fn read(bundle: &Path) -> Result<Self> {
        let bytes = read_bounded(&bundle.join("Contents/Info.plist"), 64 * 1024)?;
        let info: Self = plist::from_bytes(&bytes)?;
        ensure!(
            info.executable == "hopsense-agent",
            "this bundle is not an agent installation"
        );
        ensure!(valid_brand(info.brand()?), "invalid bundle brand");
        semver::Version::parse(&info.version)?;
        Ok(info)
    }
    pub fn brand(&self) -> Result<&str> {
        self.id
            .strip_prefix("io.hopsense.")
            .context("unexpected bundle identifier")
    }
}

pub fn enclosing_bundle(exe: &Path) -> Result<PathBuf> {
    let macos = exe.parent().context("missing executable directory")?;
    let contents = macos.parent().context("missing Contents directory")?;
    let bundle = contents.parent().context("missing app directory")?;
    ensure!(
        macos.file_name().is_some_and(|n| n == "MacOS")
            && contents.file_name().is_some_and(|n| n == "Contents")
            && bundle.extension().is_some_and(|n| n == "app"),
        "Updates require an installed .app bundle."
    );
    Ok(bundle.to_path_buf())
}

/// Where a bundle runs from, as far as replacing it goes. The agent keeps
/// the same rule (`agent/src/macbundle.rs`, `place_of`) to offer the move.
#[derive(Debug, PartialEq, Eq)]
pub enum BundlePlace {
    /// Under `/Volumes/<name>/`: a mounted disk image, or another volume.
    /// Only a failed write says it is read-only; a writable external disk
    /// updates like any other folder.
    Volume(PathBuf),
    /// Gatekeeper's App Translocation: a read-only copy macOS runs a
    /// downloaded app from until it is moved.
    Translocated,
    Installed,
}

pub fn bundle_place(bundle: &Path) -> BundlePlace {
    if bundle
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
    {
        return BundlePlace::Translocated;
    }
    let mut parts = bundle.components();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Component::RootDir), Some(Component::Normal(v)), Some(Component::Normal(name)))
            if v == "Volumes" =>
        {
            BundlePlace::Volume(Path::new("/Volumes").join(name))
        }
        _ => BundlePlace::Installed,
    }
}

/// Why an update cannot be written beside the bundle, in the words the
/// update window and the device page show. A copy opened straight from its
/// disk image failed with "The application directory is not writable …:
/// Read-only file system (os error 30) at path /Volumes/HopSense 0.1.54/…"
/// (2026-10-06): true, and no help to the person who did it.
pub fn not_writable_words(bundle: &Path) -> &'static str {
    match bundle_place(bundle) {
        BundlePlace::Volume(_) => {
            "This copy is running from its disk image, which cannot be changed. Drag the app to \
             Applications, open it from there, and it updates itself."
        }
        BundlePlace::Translocated => {
            "macOS is running this copy from a read-only place because it was opened where it \
             was downloaded. Move the app to Applications, open it from there, and it updates \
             itself."
        }
        BundlePlace::Installed => {
            "The application folder cannot be written to; install the app in your own \
             Applications folder to update it"
        }
    }
}

// Validate before handing any archive to Tauri's installer. Our bundles
// contain only directories and ordinary files. Reject links, duplicate
// entries, path traversal and oversized expansions even from a signed build.
pub fn unpack_checked(
    bytes: &[u8],
    destination: &Path,
    expected: &BundleInfo,
    version: &str,
) -> Result<PathBuf> {
    ensure!(bytes.len() <= MAX_DOWNLOAD, "update archive is too large");
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(Cursor::new(bytes)));
    let mut seen = HashSet::new();
    let mut root: Option<PathBuf> = None;
    let mut expanded = 0u64;
    for item in archive.entries()?.raw(true) {
        let mut entry = item?;
        let path = entry.path()?.into_owned();
        ensure!(
            path.components().all(|c| matches!(c, Component::Normal(_))),
            "archive contains an unsafe path"
        );
        let top = PathBuf::from(
            path.components()
                .next()
                .context("empty archive path")?
                .as_os_str(),
        );
        ensure!(
            top.extension().is_some_and(|n| n == "app"),
            "archive must contain an app bundle"
        );
        if let Some(r) = &root {
            ensure!(r == &top, "archive contains multiple bundles");
        } else {
            root = Some(top);
        }
        ensure!(
            seen.insert(path.clone()) && seen.len() <= MAX_ENTRIES,
            "duplicate or excessive archive entries"
        );
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file() || kind.is_dir(),
            "links and special files are not allowed in an update"
        );
        expanded = expanded
            .checked_add(entry.size())
            .context("archive size overflow")?;
        ensure!(expanded <= MAX_EXPANDED, "expanded update is too large");
        ensure!(
            entry.unpack_in(destination)?,
            "archive path escaped the staging directory"
        );
    }
    let bundle = destination.join(root.context("empty update archive")?);
    let info = BundleInfo::read(&bundle)?;
    ensure!(
        info.id == expected.id && info.version == version,
        "archive brand/version does not match the offered update"
    );
    for executable in ["hopsense-agent", "hopsense-panel", "hopsense-updater"] {
        let path = bundle.join("Contents/MacOS").join(executable);
        ensure!(path.is_file(), "update is missing {executable}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            ensure!(
                path.metadata()?.permissions().mode() & 0o111 != 0,
                "{executable} is not executable"
            );
        }
    }
    if semver::Version::parse(version)? <= semver::Version::parse(&expected.version)? {
        bail!("refusing to reinstall or downgrade the running version");
    }
    Ok(bundle)
}

/// Read only Mach-O headers; reject an operator importing an ARM build for
/// Intel (or vice versa) before the running agent is stopped.
pub fn check_bundle_arch(bundle: &Path, arch: &str) -> Result<()> {
    for name in ["hopsense-agent", "hopsense-panel", "hopsense-updater"] {
        let mut header = Vec::new();
        std::fs::File::open(bundle.join("Contents/MacOS").join(name))?
            .take(4096)
            .read_to_end(&mut header)?;
        ensure!(
            macho_supports_arch(&header, arch),
            "{name} does not support this Mac's architecture"
        );
    }
    Ok(())
}

pub fn macho_supports_arch(header: &[u8], arch: &str) -> bool {
    let cpu = match arch {
        "aarch64" => 0x0100000c,
        "x86_64" => 0x01000007,
        _ => return false,
    };
    if header.len() < 32 {
        return false;
    }
    let u32_at = |i: usize, little: bool| -> Option<u32> {
        let bytes = header.get(i..i + 4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    match u32_at(0, false) {
        Some(0xcffaedfe) => u32_at(4, true) == Some(cpu),
        Some(0xfeedfacf) => u32_at(4, false) == Some(cpu),
        Some(magic @ (0xcafebabe | 0xcafebabf | 0xbebafeca | 0xbfbafeca)) => {
            let little = magic == 0xbebafeca || magic == 0xbfbafeca;
            let wide = magic == 0xcafebabf || magic == 0xbfbafeca;
            let Some(count) = u32_at(4, little) else {
                return false;
            };
            let stride = if wide { 32 } else { 20 };
            count > 0
                && count <= 16
                && header.len() >= 8 + count as usize * stride
                && (0..count as usize).any(|i| u32_at(8 + i * stride, little) == Some(cpu))
        }
        _ => false,
    }
}
