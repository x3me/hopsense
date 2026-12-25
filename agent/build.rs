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
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("brand.toml");
    fs::write(&out, text).expect("write brand.toml");
}
