//! Picks the brand pack at build time: `HOPSENSE_BRAND_FILE=<path>`, else
//! `brand/<HOPSENSE_BRAND>.toml`, else `brand/hopsense.toml`. Validated
//! here so a broken pack fails the build, not the first run.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=HOPSENSE_BRAND");
    println!("cargo:rerun-if-env-changed=HOPSENSE_BRAND_FILE");
    println!("cargo:rerun-if-changed=brand");
    let manifest = env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let path = match env::var("HOPSENSE_BRAND_FILE") {
        Ok(p) if !p.is_empty() => PathBuf::from(p),
        _ => {
            let name = env::var("HOPSENSE_BRAND").unwrap_or_default();
            let name = if name.is_empty() {
                "hopsense".to_string()
            } else {
                name
            };
            Path::new(&manifest)
                .join("brand")
                .join(format!("{name}.toml"))
        }
    };
    // Watched by name too: a pack outside `brand/` (a test brand, a
    // white-label one) is otherwise read once, and an edit to it would not
    // rebuild the agent while the variable still names it.
    println!("cargo:rerun-if-changed={}", path.display());
    let text =
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("brand pack {}: {e}", path.display()));
    let parsed: toml::Value =
        toml::from_str(&text).unwrap_or_else(|e| panic!("brand pack {}: {e}", path.display()));
    let table = parsed.as_table().expect("brand pack is a table");
    for key in ["name", "slug"] {
        let v = table
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("brand pack {}: `{key}` missing", path.display()));
        assert!(
            !v.trim().is_empty(),
            "brand pack {}: `{key}` empty",
            path.display()
        );
    }
    let slug = table["slug"].as_str().unwrap();
    assert!(
        slug.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
        "brand pack {}: slug `{slug}` must be [a-z0-9-]",
        path.display()
    );
    // The website and the update origin, when set, are each an https
    // origin and nothing after it. The panel links to pages on the website,
    // and the URL policy refuses anything else at the click anyway
    // (`weburl::brand_page`); an agent with no account asks the update
    // origin for its update feed (`updates`, 2026-12-24). Caught here so a
    // pack with a mistake fails the build rather than shipping dead links
    // or an agent that never updates.
    for key in ["website", "updates"] {
        if let Some(site) = table.get(key).and_then(|v| v.as_str()) {
            let rest = site.strip_prefix("https://");
            assert!(
                site.is_empty()
                    || rest.is_some_and(|r| {
                        let r = r.trim_end_matches('/');
                        !r.is_empty()
                            && r.chars()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
                    }),
                "brand pack {}: {key} `{site}` must be an https origin",
                path.display()
            );
        }
    }
    // An engine another program runs (`engine = true`, design/engine.md):
    // Linux only, since its promises (no login item, no tray, the yield
    // through the kernel's lock table) are kept and tested there; with no
    // update origin, because the program that runs it pins and installs
    // its version; and only an engine gives way (`yield_to`), each agent
    // named by a name and a slug that is not its own.
    println!("cargo::rustc-check-cfg=cfg(brand_engine)");
    let engine = match table.get("engine") {
        None => false,
        Some(v) => v
            .as_bool()
            .unwrap_or_else(|| panic!("brand pack {}: engine is true or false", path.display())),
    };
    let yield_to = match table.get("yield_to") {
        None => Vec::new(),
        Some(v) => v
            .as_array()
            .unwrap_or_else(|| panic!("brand pack {}: yield_to is a list", path.display()))
            .clone(),
    };
    if engine {
        let target = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        assert!(
            target == "linux",
            "brand pack {}: an engine is built for Linux only, not {target}",
            path.display()
        );
        assert!(
            table
                .get("updates")
                .and_then(|v| v.as_str())
                .is_none_or(str::is_empty),
            "brand pack {}: an engine has no update origin; the program that runs it installs it",
            path.display()
        );
        println!("cargo::rustc-cfg=brand_engine");
    }
    assert!(
        engine || yield_to.is_empty(),
        "brand pack {}: only an engine gives way (yield_to needs engine = true)",
        path.display()
    );
    for y in &yield_to {
        let field = |k: &str| {
            y.get(k)
                .and_then(|v| v.as_str())
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| panic!("brand pack {}: yield_to needs {k}", path.display()))
                .to_string()
        };
        let (_, other) = (field("name"), field("slug"));
        assert!(
            other
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                && other != slug,
            "brand pack {}: yield_to slug `{other}` must be [a-z0-9-] and not this pack's",
            path.display()
        );
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    fs::write(out_dir.join("brand.toml"), text).expect("write brand.toml");
    licences(Path::new(&manifest), &out_dir, engine);
}

/// The licences an engine carries inside itself (design/engine.md,
/// *Delivery*): its plugin downloads the bare binary alone, and the
/// third-party notices go with every copy (`licenses` prints them).
/// Our own two licence texts, then the notices, compressed: 80 KB, where
/// the text is 870 KB. Written for every build, since the tests read it
/// too; only an engine's binary includes it, and an engine without the
/// files is refused.
fn licences(manifest: &Path, out_dir: &Path, engine: bool) {
    use std::io::Write;
    let root = manifest.parent().expect("the agent is in a workspace");
    let mut text = Vec::new();
    let mut missing = Vec::new();
    for name in ["LICENSE-MIT", "LICENSE-APACHE", "THIRD-PARTY-LICENSES.txt"] {
        let path = root.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        match fs::read(&path) {
            Ok(bytes) => {
                text.extend_from_slice(&bytes);
                if !bytes.ends_with(b"\n") {
                    text.push(b'\n');
                }
                if name != "THIRD-PARTY-LICENSES.txt" {
                    text.extend_from_slice(b"\n");
                }
            }
            Err(_) => missing.push(name),
        }
    }
    assert!(
        !engine || missing.is_empty(),
        "an engine carries its licences, and {missing:?} are not beside {}",
        root.display()
    );
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&text).expect("compress the licences");
    fs::write(
        out_dir.join("licenses.txt.gz"),
        gz.finish().expect("compress the licences"),
    )
    .expect("write licenses.txt.gz");
}
