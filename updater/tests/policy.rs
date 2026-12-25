use anyhow::Result;
use hopsense_updater::{
    BundleInfo, HelperArgs, check_download_url, enclosing_bundle, enrolled_sink, feed_url,
    helper_args, unpack_checked, update_origin,
};
use proptest::prelude::*;

#[test]
fn the_tauri_signature_fixture_verifies_and_changed_bytes_do_not() {
    let f: serde_json::Value =
        serde_json::from_str(include_str!("../../spec/conformance/update-signature.json")).unwrap();
    let message = f["message"].as_str().unwrap().as_bytes();
    let signature = f["signature"].as_str().unwrap();
    let key = f["public_key"].as_str().unwrap();
    assert!(hopsense_updater::verify_signature(message, signature, key).is_ok());
    assert!(hopsense_updater::verify_signature(b"modified", signature, key).is_err());
    // Keep a valid public-key encoding and key ID, but change the actual
    // public key: a structurally valid foreign key must not authenticate it.
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    let text = String::from_utf8(b64.decode(key).unwrap()).unwrap();
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let mut raw = b64.decode(&lines[1]).unwrap();
    *raw.last_mut().unwrap() ^= 1;
    lines[1] = b64.encode(raw);
    let wrong_key = b64.encode(lines.join("\n") + "\n");
    assert!(hopsense_updater::valid_public_key(&wrong_key));
    assert!(hopsense_updater::verify_signature(message, signature, &wrong_key).is_err());

    assert!(hopsense_updater::verify_signature(message, "garbage", key).is_err());
    assert!(hopsense_updater::verify_signature(message, signature, "garbage").is_err());
}
#[test]
fn the_sink_manifest_fixture_uses_the_same_signature_and_immutable_asset_path() {
    let m = hopsense_updater::UpdateManifest::parse(include_bytes!(
        "../../spec/conformance/update-manifest.json"
    ))
    .unwrap();
    let sig: serde_json::Value =
        serde_json::from_str(include_str!("../../spec/conformance/update-signature.json")).unwrap();
    assert_eq!(m.version, "0.1.7");
    assert_eq!(m.signature, sig["signature"].as_str().unwrap());
    check_download_url(
        &feed_url("https://sink.example", "acme", "aarch64").unwrap(),
        &m.url.parse().unwrap(),
    )
    .unwrap();
}

use std::io::Write;

fn info() -> BundleInfo {
    BundleInfo {
        id: "io.hopsense.acme".into(),
        version: "0.1.6".into(),
        executable: "hopsense-agent".into(),
        name: "Acme".into(),
    }
}

fn archive(id: &str, version: &str, extra: Option<(&str, tar::EntryType)>) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(encoder);
    let plist = format!(
        r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>{id}</string><key>CFBundleName</key><string>Acme</string><key>CFBundleExecutable</key><string>hopsense-agent</string><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"#
    );
    for (path, bytes) in [
        ("Acme.app/Contents/Info.plist", plist.as_bytes()),
        (
            "Acme.app/Contents/MacOS/hopsense-agent",
            b"agent".as_slice(),
        ),
        (
            "Acme.app/Contents/MacOS/hopsense-panel",
            b"panel".as_slice(),
        ),
        (
            "Acme.app/Contents/MacOS/hopsense-updater",
            b"updater".as_slice(),
        ),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o755);
        h.set_size(bytes.len() as u64);
        h.set_cksum();
        tar.append_data(&mut h, path, bytes).unwrap();
    }
    if let Some((path, kind)) = extra {
        let mut h = tar::Header::new_gnu();
        h.set_mode(0o755);
        h.set_size(0);
        h.set_entry_type(kind);
        if kind.is_symlink() || kind.is_hard_link() {
            h.set_link_name("/tmp/outside").unwrap();
        }
        h.set_cksum();
        tar.append_data(&mut h, path, std::io::empty()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

#[test]
fn only_the_enrolled_https_origin_can_supply_an_update() {
    let feed = feed_url("https://sink.example/base", "acme", "aarch64").unwrap();
    assert_eq!(
        feed.as_str(),
        "https://sink.example/base/updates/acme/darwin/aarch64/latest.json"
    );
    let digest = "a".repeat(64);
    let good = format!("https://sink.example/base/updates/assets/{digest}");
    assert!(check_download_url(&feed, &good.parse().unwrap()).is_ok());
    for bad in [
        format!("https://another.example/updates/assets/{digest}"),
        format!("http://sink.example/updates/assets/{digest}"),
        format!("https://user@sink.example/updates/assets/{digest}"),
        format!("{good}?redirect=1"),
        "https://sink.example/latest.tar.gz".into(),
    ] {
        assert!(
            check_download_url(&feed, &bad.parse().unwrap()).is_err(),
            "{bad}"
        );
    }
    for bad in [
        "http://sink.example",
        "https://user@sink.example",
        "https://sink.example?q=x",
        "https://sink.example#x",
    ] {
        assert!(feed_url(bad, "acme", "aarch64").is_err());
    }
    for brand in ["", "../acme", "acme/other", "Acme", "-acme"] {
        assert!(feed_url("https://sink.example", brand, "aarch64").is_err());
    }
    assert!(feed_url("https://sink.example", "acme", "arm64").is_err());
}

#[test]
fn an_update_replaces_one_complete_bundle_with_the_expected_identity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let bundle = unpack_checked(
        &archive("io.hopsense.acme", "0.1.7", None),
        dir.path(),
        &info(),
        "0.1.7",
    )?;
    assert_eq!(BundleInfo::read(&bundle)?.version, "0.1.7");
    for (id, version, offered) in [
        ("io.hopsense.hopsense", "0.1.7", "0.1.7"),
        ("io.hopsense.acme", "0.1.8", "0.1.7"),
        ("io.hopsense.acme", "0.1.6", "0.1.6"),
        ("io.hopsense.acme", "0.1.5", "0.1.5"),
    ] {
        let dir = tempfile::tempdir()?;
        assert!(unpack_checked(&archive(id, version, None), dir.path(), &info(), offered).is_err());
    }
    Ok(())
}

#[test]
fn links_duplicate_paths_and_a_second_bundle_are_refused() {
    for extra in [
        ("Acme.app/link", tar::EntryType::Symlink),
        ("Acme.app/link", tar::EntryType::Link),
        ("Acme.app/device", tar::EntryType::Char),
        (
            "Acme.app/Contents/MacOS/hopsense-agent",
            tar::EntryType::Regular,
        ),
        ("Other.app/Contents/file", tar::EntryType::Regular),
    ] {
        let dir = tempfile::tempdir().unwrap();
        assert!(
            unpack_checked(
                &archive("io.hopsense.acme", "0.1.7", Some(extra)),
                dir.path(),
                &info(),
                "0.1.7"
            )
            .is_err()
        );
    }
}

#[test]
fn missing_enrolment_never_creates_a_device_identity() {
    let dir = tempfile::tempdir().unwrap();
    assert!(enrolled_sink(dir.path()).is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let mut f = std::fs::File::create(dir.path().join("identity.json")).unwrap();
    f.write_all(br#"{"device_id":"d_1","sink_url":"https://sink.example"}"#)
        .unwrap();
    assert_eq!(enrolled_sink(dir.path()).unwrap(), "https://sink.example");
}

/// The agent names the origin the helper reads (2026-12-24): its sink, or
/// with no account the brand's update origin. The helper holds it to the
/// enrolment it finds, so an enrolled agent's helper never reads the
/// brand's feed, and an enrolment made or left mid-run stops it.
#[test]
fn the_named_origin_is_held_to_the_enrolment_in_the_state_folder() {
    let dir = tempfile::tempdir().unwrap();
    let brand = "https://updates.example";
    let sink = "https://sink.example";
    // No account: no identity, or one that never enrolled.
    assert_eq!(update_origin(dir.path(), Some(brand)).unwrap(), brand);
    assert!(
        update_origin(dir.path(), None).is_err(),
        "nothing named, nothing enrolled"
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "nothing created"
    );
    std::fs::write(
        dir.path().join("identity.json"),
        br#"{"device_id":null,"sink_url":null}"#,
    )
    .unwrap();
    assert_eq!(update_origin(dir.path(), Some(brand)).unwrap(), brand);
    // Enrolled: the sink, whatever was named, and a different name is an
    // enrolment that changed.
    std::fs::write(
        dir.path().join("identity.json"),
        format!(r#"{{"device_id":"d_1","sink_url":"{sink}"}}"#),
    )
    .unwrap();
    assert_eq!(update_origin(dir.path(), Some(sink)).unwrap(), sink);
    assert_eq!(
        update_origin(dir.path(), Some(&format!("{sink}/"))).unwrap(),
        sink
    );
    assert_eq!(
        update_origin(dir.path(), None).unwrap(),
        sink,
        "an older agent"
    );
    let changed = update_origin(dir.path(), Some(brand)).unwrap_err();
    assert!(
        changed.to_string().contains("Enrolment changed"),
        "{changed}"
    );
    // Whatever is named, only an https feed is ever read.
    assert!(feed_url("http://updates.example", "acme", "aarch64").is_err());
    let feed = feed_url(brand, "acme", "aarch64").unwrap();
    assert_eq!(
        feed.as_str(),
        "https://updates.example/updates/acme/darwin/aarch64/latest.json"
    );
    // And the archive only from that origin's own assets path.
    let digest = "a".repeat(64);
    let own = url::Url::parse(&format!("{brand}/updates/assets/{digest}")).unwrap();
    assert!(check_download_url(&feed, &own).is_ok());
    let other = url::Url::parse(&format!("{sink}/updates/assets/{digest}")).unwrap();
    assert!(check_download_url(&feed, &other).is_err());
}

#[test]
fn the_helper_reads_the_arguments_the_agent_passes() {
    let args = |v: &[&str]| v.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
    let parsed = helper_args(&args(&[
        "helper",
        "--state-dir",
        "/s",
        "--agent-pid",
        "42",
        "--origin",
        "https://updates.example",
        "--asked",
        "--",
        "run",
    ]))
    .unwrap();
    assert_eq!(
        parsed,
        HelperArgs {
            state: "/s".into(),
            pid: "42".into(),
            origin: Some("https://updates.example".into()),
            unattended: true,
            asked: true,
            rest: 9,
        }
    );
    // An agent from before the origin: the layout it always had.
    let old = helper_args(&args(&[
        "helper",
        "--state-dir",
        "/s",
        "--agent-pid",
        "42",
        "--unattended",
        "--",
    ]))
    .unwrap();
    assert_eq!(
        (old.origin, old.unattended, old.asked, old.rest),
        (None, true, false, 7)
    );
    let window = helper_args(&args(&[
        "helper",
        "--state-dir",
        "/s",
        "--agent-pid",
        "42",
        "--",
    ]))
    .unwrap();
    assert_eq!((window.unattended, window.rest), (false, 6));
    for bad in [
        &["helper", "--state-dir", "/s", "--agent-pid", "42"][..],
        &[
            "helper",
            "--state-dir",
            "/s",
            "--agent-pid",
            "42",
            "--origin",
        ],
        &[
            "helper",
            "--state-dir",
            "/s",
            "--agent-pid",
            "42",
            "--origin",
            "o",
        ],
        &["helper", "--agent-pid", "42", "--state-dir", "/s", "--"],
        &[
            "helper",
            "--state-dir",
            "/s",
            "--agent-pid",
            "42",
            "--asked",
            "--unattended",
            "--",
        ],
    ] {
        assert!(helper_args(&args(bad)).is_none(), "{bad:?}");
    }
}

#[test]
fn a_bare_binary_or_an_app_in_a_parent_folder_is_not_an_installation() {
    assert_eq!(
        enclosing_bundle(std::path::Path::new(
            "/Applications/Acme.app/Contents/MacOS/hopsense-updater"
        ))
        .unwrap(),
        std::path::Path::new("/Applications/Acme.app")
    );
    for path in [
        "/tmp/hopsense-updater",
        "/tmp/Acme.app/elsewhere/hopsense-updater",
    ] {
        assert!(enclosing_bundle(std::path::Path::new(path)).is_err());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    #[test]
    fn arbitrary_archive_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(),0..4096)) {
        let dir=tempfile::tempdir().unwrap();
        let _=unpack_checked(&bytes,dir.path(),&info(),"0.1.7");
    }
    #[test]
    fn arbitrary_feed_inputs_are_validated(s in ".{0,200}",brand in ".{0,80}") {
        if let Ok(url)=feed_url(&s,&brand,"aarch64") {
            prop_assert_eq!(url.scheme(),"https");
            prop_assert!(url.username().is_empty());
            prop_assert!(url.fragment().is_none());
        }
    }
}

#[test]
fn a_manifest_is_bounded_before_parsing_and_only_offers_stable_versions() {
    use hopsense_updater::UpdateManifest;
    for version in ["0.1.7", "1.2.3"] {
        let bytes=serde_json::to_vec(&serde_json::json!({"version":version,"url":"https://sink.example/updates/assets/a","signature":"s"})).unwrap();
        assert!(UpdateManifest::parse(&bytes).is_ok());
    }
    for version in ["01.2.3", "0.1.7-beta.1", "0.1.7+build", "1", ""] {
        let bytes = serde_json::to_vec(
            &serde_json::json!({"version":version,"url":"https://sink.example/a","signature":"s"}),
        )
        .unwrap();
        assert!(UpdateManifest::parse(&bytes).is_err());
    }
    assert!(UpdateManifest::parse(&vec![b' '; UpdateManifest::MAX_BYTES + 1]).is_err());
}

// Write raw headers so the archive builder cannot sanitize away the unsafe
// paths and oversized extension records we need to exercise.
fn raw_archive(path: &[u8], kind: u8, size: u64) -> Vec<u8> {
    let mut h = tar::Header::new_ustar();
    h.set_mode(0o755);
    h.set_size(size);
    h.set_entry_type(tar::EntryType::new(kind));
    h.as_mut_bytes()[..path.len()].copy_from_slice(path);
    h.set_cksum();
    let mut zip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    zip.write_all(h.as_bytes()).unwrap();
    // Deliberately truncated after its header: size limits must be rejected
    // before trying to expand/read the advertised enormous body.
    zip.finish().unwrap()
}

#[test]
fn traversal_and_oversized_extension_headers_are_rejected_before_body_reads() {
    for (path, kind, size) in [
        (b"../outside".as_slice(), b'0', 0),
        (b"/outside".as_slice(), b'0', 0),
        (b"Acme.app/../../outside".as_slice(), b'0', 0),
        (b"Acme.app/huge".as_slice(), b'0', 513 * 1024 * 1024),
        (b"Acme.app/longname".as_slice(), b'L', 1024 * 1024 * 1024),
        (b"Acme.app/pax".as_slice(), b'x', 1024 * 1024 * 1024),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let err = unpack_checked(&raw_archive(path, kind, size), dir.path(), &info(), "0.1.7")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("unsafe path")
                || err.contains("too large")
                || err.contains("special files"),
            "{err}"
        );
    }
}

#[test]
fn thin_and_universal_macho_headers_cannot_offer_the_wrong_cpu() {
    use hopsense_updater::macho_supports_arch;
    let mut thin = vec![0; 32];
    thin[0..4].copy_from_slice(&0xfeedfacfu32.to_le_bytes());
    thin[4..8].copy_from_slice(&0x0100000cu32.to_le_bytes());
    assert!(macho_supports_arch(&thin, "aarch64"));
    assert!(!macho_supports_arch(&thin, "x86_64"));
    let mut fat = vec![0; 48];
    fat[0..4].copy_from_slice(&0xcafebabeu32.to_be_bytes());
    fat[4..8].copy_from_slice(&2u32.to_be_bytes());
    fat[8..12].copy_from_slice(&0x0100000cu32.to_be_bytes());
    fat[28..32].copy_from_slice(&0x01000007u32.to_be_bytes());
    assert!(macho_supports_arch(&fat, "aarch64"));
    assert!(macho_supports_arch(&fat, "x86_64"));
    fat[4..8].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(!macho_supports_arch(&fat, "aarch64"));
    assert!(!macho_supports_arch(&thin[..4], "aarch64"));
}

proptest! {
    #[test]
    fn metadata_and_macho_parsers_never_panic(bytes in proptest::collection::vec(any::<u8>(),0..20000)) {
        let _=hopsense_updater::UpdateManifest::parse(&bytes);
        let _=hopsense_updater::macho_supports_arch(&bytes,"aarch64");
        let _=hopsense_updater::valid_public_key(&String::from_utf8_lossy(&bytes));
    }
}

/// A copy opened straight from its disk image cannot be updated where it is,
/// and the words say what to do instead of naming an OS error (2026-10-06:
/// "Read-only file system (os error 30) at path /Volumes/HopSense 0.1.54/…").
#[test]
fn where_a_bundle_runs_from_decides_what_a_failed_write_says() {
    use hopsense_updater::{BundlePlace, bundle_place, not_writable_words};
    use std::path::{Path, PathBuf};
    assert_eq!(
        bundle_place(Path::new("/Volumes/HopSense 0.1.54/HopSense.app")),
        BundlePlace::Volume(PathBuf::from("/Volumes/HopSense 0.1.54"))
    );
    assert_eq!(
        bundle_place(Path::new(
            "/private/var/folders/x/T/AppTranslocation/3C1B/d/HopSense.app"
        )),
        BundlePlace::Translocated
    );
    for installed in [
        "/Applications/HopSense.app",
        "/Users/ana/Applications/HopSense.app",
        "/Users/ana/Volumes/HopSense.app",
        "Volumes/HopSense/HopSense.app",
    ] {
        assert_eq!(
            bundle_place(Path::new(installed)),
            BundlePlace::Installed,
            "{installed}"
        );
    }
    let disk = not_writable_words(Path::new("/Volumes/HopSense/HopSense.app"));
    assert!(disk.contains("disk image") && disk.contains("Drag the app to Applications"));
    assert!(disk.ends_with("updates itself."));
    // The generic words are a context: anyhow's `{:#}` adds ": <cause>",
    // so they end without a full stop ("it.: Read-only" before).
    let generic = not_writable_words(Path::new("/Applications/HopSense.app"));
    assert!(!generic.ends_with('.'), "{generic}");
}
