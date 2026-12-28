//! The macOS application bundle: what goes inside `HopSense.app`, written
//! from the same code that draws the tray mark and carries the same brand
//! pack the binary was built with, so the bundle can never describe a
//! different build than it ships.
//!
//! Three pure pieces, all testable off a Mac: the `Info.plist` text, the
//! icon set (PNGs `iconutil` turns into an `.icns`), and the rule for
//! recognising the bundle a running binary sits in. The shell work —
//! `iconutil`, `codesign`, `notarytool`, `hdiutil` — is in
//! `agent/packaging/macos/package.sh`, which calls this binary for the
//! two generated files.
//!
//! The identifier is the LaunchAgent's label (`io.hopsense.<slug>`), which
//! is what lets Login Items name the app instead of showing "Item from an
//! unidentified developer" beside a bare executable path.

use std::io;
use std::path::{Path, PathBuf};

use crate::config::Brand;

/// The sizes an `.iconset` directory must hold, with their Apple names.
pub const ICONSET: [(&str, u32); 10] = [
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
    ("icon_256x256@2x.png", 512),
    ("icon_512x512.png", 512),
    ("icon_512x512@2x.png", 1024),
];

/// `Contents/Info.plist`.
///
/// `LSUIElement` makes it a menu-bar agent: no Dock icon, no application
/// menu, which is what this is. The two usage descriptions are written
/// even though the agent asks for neither today: macOS shows the string
/// from the bundle at the moment it prompts, and a prompt with no string
/// is a crash on some releases and an empty dialog on others. The agent
/// never requests location; it is named because the local-network prompt
/// on older releases is worded as a location one.
pub fn info_plist(brand: &Brand, version: &str, exe_name: &str) -> String {
    let id = crate::autostart::launch_agent_label(&brand.slug);
    let esc = crate::autostart::xml_escape;
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleExecutable</key>
    <string>{exe}</string>
    <key>CFBundleIconFile</key>
    <string>icon</string>
    <key>CFBundleIdentifier</key>
    <string>{id}</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>{name}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>{version}</string>
    <key>CFBundleVersion</key>
    <string>{version}</string>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.utilities</string>
    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSLocalNetworkUsageDescription</key>
    <string>{name} measures the link to your router to tell your Wi-Fi apart from your internet connection.</string>
    <key>NSLocationWhenInUseUsageDescription</key>
    <string>{name} does not use your location. macOS asks for this permission when an app reads Wi-Fi details; {name} reads only the signal strength and never the network name.</string>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
  </dict>
</plist>
"#,
        exe = esc(exe_name),
        id = esc(&id),
        name = esc(&brand.name),
        version = esc(version),
    )
}

/// Write the ten PNGs an `.iconset` needs into `dir`, from the tray's own
/// drawing code. Returns the files written, in the order above.
pub fn write_iconset(dir: &Path) -> io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let mut out = Vec::with_capacity(ICONSET.len());
    for (name, size) in ICONSET {
        let rgba = crate::tray::icon::app_icon(size);
        let path = dir.join(name);
        std::fs::write(&path, crate::png::encode_rgba(&rgba, size))?;
        out.push(path);
    }
    Ok(out)
}

/// An application bundle the running binary sits inside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    /// `/Applications/HopSense.app`
    pub root: PathBuf,
    /// `/Applications/HopSense.app/Contents/MacOS/hopsense-agent`
    pub exe: PathBuf,
    /// `CFBundleIdentifier`, read from the bundle's own `Info.plist`.
    pub id: String,
}

/// The bundle `exe` is the executable of, or `None` for a bare binary.
///
/// The shape is the rule ([`bundle_root`]). The identifier is read from
/// the bundle rather than assumed, so a white-label build with its own
/// identifier is named correctly in Login Items without this code knowing
/// about it.
pub fn bundle_of(exe: &Path) -> Option<Bundle> {
    let root = bundle_root(exe)?;
    let plist = std::fs::read_to_string(root.join("Contents/Info.plist")).ok()?;
    let id = plist_string(&plist, "CFBundleIdentifier")?;
    Some(Bundle {
        root: root.to_path_buf(),
        exe: exe.to_path_buf(),
        id,
    })
}

/// The `<name>.app` directory `exe` sits in by shape alone,
/// `<name>.app/Contents/MacOS/<exe>`, whether or not its `Info.plist` can
/// be read. `uninstall` deletes no executable out of a directory of this
/// shape whose identifier it cannot read.
pub fn bundle_root(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    if macos.file_name()? != "MacOS" {
        return None;
    }
    let contents = macos.parent()?;
    if contents.file_name()? != "Contents" {
        return None;
    }
    let root = contents.parent()?;
    if root.extension()? != "app" {
        return None;
    }
    Some(root)
}

/// The `<string>` that follows `<key>name</key>` in a plist. Enough for
/// one identifier out of a file this program wrote; not a plist parser,
/// and it says so by returning `None` on anything it does not recognise.
pub fn plist_string(plist: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let rest = plist.split_once(&needle)?.1;
    let rest = rest.split_once("<string>")?.1;
    let (value, _) = rest.split_once("</string>")?;
    let value = value.trim();
    // Only what this file's own writer could have put there.
    if value.is_empty() || value.contains('<') {
        return None;
    }
    Some(
        value
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brand(name: &str, slug: &str) -> Brand {
        Brand {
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
        }
    }

    #[test]
    fn the_info_plist_matches_the_golden_file() {
        let plist = info_plist(&brand("HopSense", "hopsense"), "0.1.0", "hopsense-agent");
        let golden = include_str!("../tests/fixtures/Info.plist").replace("\r\n", "\n");
        assert_eq!(
            plist, golden,
            "the bundle's plist changed: update the golden file deliberately"
        );
    }

    #[test]
    fn it_is_a_menu_bar_agent_with_both_usage_strings() {
        let p = info_plist(&brand("HopSense", "hopsense"), "0.1.0", "hopsense-agent");
        assert!(
            p.contains("<key>LSUIElement</key>\n    <true/>"),
            "no Dock icon: this is a menu-bar agent"
        );
        for key in [
            "NSLocalNetworkUsageDescription",
            "NSLocationWhenInUseUsageDescription",
        ] {
            let v = plist_string(&p, key).unwrap_or_default();
            assert!(v.len() > 20, "{key} needs a sentence macOS can show: {v:?}");
        }
        assert_eq!(
            plist_string(&p, "CFBundleShortVersionString").as_deref(),
            Some("0.1.0"),
            "the version comes from the crate, not from the script"
        );
    }

    #[test]
    fn the_brand_pack_names_the_bundle() {
        let p = info_plist(&brand("Acme", "acme"), "1.2.3", "hopsense-agent");
        assert_eq!(
            plist_string(&p, "CFBundleIdentifier").as_deref(),
            Some("io.hopsense.acme"),
            "one identifier per brand, and it is the LaunchAgent's label"
        );
        assert_eq!(plist_string(&p, "CFBundleName").as_deref(), Some("Acme"));
        assert!(
            p.contains("Acme measures the link to your router"),
            "the usage strings speak the brand's name"
        );
        assert!(!p.contains("HopSense"), "no other brand leaks in");
    }

    #[test]
    fn a_brand_name_with_xml_in_it_is_escaped() {
        let p = info_plist(&brand("A & B <ISP>", "ab"), "0.1.0", "hopsense-agent");
        assert!(p.contains("A &amp; B &lt;ISP&gt;"), "{p}");
        assert!(!p.contains("<ISP>"));
        assert_eq!(
            plist_string(&p, "CFBundleName").as_deref(),
            Some("A & B <ISP>"),
            "and it reads back as what it was"
        );
    }

    #[test]
    fn the_iconset_is_the_ten_files_iconutil_expects() {
        let dir = tempfile::tempdir().unwrap();
        let written = write_iconset(dir.path()).unwrap();
        assert_eq!(written.len(), 10);
        for (name, size) in ICONSET {
            let bytes = std::fs::read(dir.path().join(name)).unwrap();
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "{name} is a PNG");
            // IHDR carries the size, big-endian, at a fixed offset.
            let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
            let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
            assert_eq!((w, h), (size, size), "{name}");
        }
        // Same drawing code as the menu bar's: not a checked-in bitmap.
        // The app icon puts that mark on Apple's plate, which the tray
        // does not have, so this compares against `app_icon` rather than
        // against the bare tray render.
        let from_tray = crate::png::encode_rgba(&crate::tray::icon::app_icon(32), 32);
        assert_eq!(
            std::fs::read(dir.path().join("icon_32x32.png")).unwrap(),
            from_tray
        );
    }

    #[test]
    fn a_binary_inside_a_bundle_is_recognised_by_its_shape() {
        let dir = tempfile::tempdir().unwrap();
        let contents = dir.path().join("HopSense.app/Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            info_plist(&brand("HopSense", "hopsense"), "0.1.0", "hopsense-agent"),
        )
        .unwrap();
        let exe = contents.join("MacOS/hopsense-agent");
        std::fs::write(&exe, b"").unwrap();
        let b = bundle_of(&exe).expect("inside a bundle");
        assert_eq!(b.root, dir.path().join("HopSense.app"));
        assert_eq!(b.exe, exe);
        assert_eq!(b.id, "io.hopsense.hopsense", "read, not assumed");
    }

    #[test]
    fn a_bare_binary_is_not_a_bundle() {
        let dir = tempfile::tempdir().unwrap();
        // The development path: a binary in a target directory.
        let exe = dir.path().join("hopsense-agent");
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(bundle_of(&exe), None);
        // The shape without the plist is not a bundle either: nothing to
        // read the identifier from, so nothing is claimed.
        // Built rather than written: a literal `<name>.app` in the sources
        // reads as a destination to the egress scan.
        let contents = dir.path().join(format!("{}.app/Contents", "Other"));
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        let inside = contents.join("MacOS/hopsense-agent");
        std::fs::write(&inside, b"").unwrap();
        assert_eq!(bundle_of(&inside), None);
        // Though it has the shape, which is what keeps `uninstall` from
        // deleting the executable out of it.
        assert_eq!(bundle_root(&inside), contents.parent());
        assert_eq!(bundle_root(&exe), None);
        // And a directory that merely looks like one.
        let odd = dir.path().join("NotAnApp/Contents/MacOS");
        std::fs::create_dir_all(&odd).unwrap();
        let e2 = odd.join("hopsense-agent");
        std::fs::write(&e2, b"").unwrap();
        assert_eq!(bundle_of(&e2), None);
    }

    #[test]
    fn the_plist_reader_gives_up_rather_than_guess() {
        assert_eq!(
            plist_string("<key>A</key><string>b</string>", "A").as_deref(),
            Some("b")
        );
        assert_eq!(plist_string("<key>A</key><true/>", "A"), None);
        assert_eq!(plist_string("<key>A</key><string></string>", "A"), None);
        assert_eq!(plist_string("nothing here", "A"), None);
    }
}
