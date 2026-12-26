//! Contract drift: every hostname, URL or IP literal in the sources of
//! everything under `probe/` that runs on a subscriber's machine (the core,
//! the model, the agent and its examples, the updater, the panel's Rust and
//! its web view, the model built for WebAssembly) must be declared in
//! `probe/EGRESS.md`, except addresses that are documentation or test
//! fixtures by definition. Build scripts run on the build machine and are
//! not scanned.

use std::path::{Path, PathBuf};

use regex::Regex;

fn probe_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// Every file under `dir` with one of `exts`, leaving out build output and
/// other people's code (`target`, `node_modules`, `dist`).
fn source_files(dir: &Path, exts: &[&str], out: &mut Vec<PathBuf>) {
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | "node_modules" | "dist") {
                continue;
            }
            if p.is_dir() {
                source_files(&p, exts, out);
            } else if p
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| exts.contains(&x))
            {
                out.push(p);
            }
        }
    }
}

/// The directories scanned, and in which language. A directory with no
/// such file fails the test rather than quietly scanning nothing.
const SCANNED: &[(&str, &[&str])] = &[
    ("core/src", &["rs"]),
    ("model/src", &["rs"]),
    ("agent/src", &["rs"]),
    ("agent/examples", &["rs"]),
    ("updater/src", &["rs"]),
    ("panel/src", &["rs"]),
    ("panel/web/src", &["ts", "tsx"]),
    ("wasm/src", &["rs"]),
];

/// File-like suffixes that look like TLDs inside string literals.
const NOT_A_TLD: &[&str] = &[
    "toml",
    "json",
    "db",
    "rs",
    "log",
    "key",
    "tmp",
    "sqlite",
    "txt",
    "ndjson",
    "md",
    "exe",
    "lock",
    "ini",
    "py",
    "sh",
    "rlib",
    "pem",
    "crt",
    "value",
    "xml",
    "plist",
    "iss",
    "exe",
    // nmcli's field names (`GENERAL.METERED`, `GENERAL.DEVICE`): the argument
    // to a local helper program, not a host. Neither is a delegated TLD.
    "metered",
    "device",
    // A report file's name (`hopsense-report-….json.gz`, 2026-09-28): a file
    // written on this machine, not a host. There is no `.gz` TLD.
    "gz",
    // The panel's sources: its web view's own files (`./panel.css`,
    // `main.tsx`), a storage key (`hopsense.panel.history-range`), and the
    // browser API its no-network test names (`navigator.sendBeacon`).
    "css",
    "tsx",
    "history",
    "sendbeacon",
    // The person's names for their access points (`access-points.csv`,
    // design/wifi-names.md): a file in the state folder. No `.csv` TLD.
    "csv",
];

/// The strings of a TypeScript file, in any of its three quotes: comments
/// skipped (a comment's `types.ts` is not a string), and a template
/// literal's `${…}` expressions left out, since they are code (`${e.ts}`)
/// and not part of any address the string spells. A quote or a template
/// left open runs to the end of the file, so an unclosed one can only make
/// the scan see more, never less.
fn ts_strings(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                i += 1;
            }
            i += 2;
        } else if matches!(c, '"' | '\'' | '`') {
            let mut s = String::new();
            let mut depth = 0usize;
            i += 1;
            while i < chars.len() {
                let d = chars[i];
                if depth > 0 {
                    match d {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    if depth == 0 {
                        // Keep the two halves apart: `${a}.${b}` is no host.
                        s.push(' ');
                    }
                } else if d == '\\' {
                    s.extend(chars.get(i..i + 2).into_iter().flatten());
                    i += 1;
                } else if d == c || (c != '`' && d == '\n') {
                    break;
                } else if c == '`' && d == '$' && chars.get(i + 1) == Some(&'{') {
                    depth = 1;
                    i += 1;
                } else {
                    s.push(d);
                }
                i += 1;
            }
            out.push(s);
            i += 1;
        } else {
            i += 1;
        }
    }
    out
}

#[test]
fn a_typescript_string_is_read_without_its_code_or_comments() {
    let src = r#"
        // see `types.ts`
        /* and 'old.example.org' */
        const a = 'hopsense.example'
        const b = "two"
        const c = `v ${p.band} at https://${host}/x ${ {k: 1}.k } end`
        const d = `${(s * c).toFixed(1)} ${c.toFixed(1)}`
    "#;
    assert_eq!(
        ts_strings(src),
        vec![
            "hopsense.example".to_string(),
            "two".to_string(),
            "v   at https:// /x   end".to_string(),
            "   ".to_string(),
        ]
    );
}

fn is_ipv4(s: &str) -> bool {
    s.parse::<std::net::Ipv4Addr>().is_ok()
}

fn allowed_by_definition(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    let host = host.as_str();
    // RFC 2606's reserved names: the `.example` TLD and the three
    // second-level `example.` domains are never a destination.
    if host == "localhost"
        || host.ends_with(".example")
        || ["example.com", "example.net", "example.org"]
            .iter()
            .any(|d| host == *d || host.ends_with(&format!(".{d}")))
    {
        return true;
    }
    // A placeholder in a help string (`https://<sink>/e/<CODE>`), not a host.
    if host.contains('<') || host.contains('>') {
        return true;
    }
    if let Ok(v6) = host.parse::<std::net::Ipv6Addr>() {
        let seg = v6.segments();
        let ula = (seg[0] & 0xfe00) == 0xfc00;
        let link_local = (seg[0] & 0xffc0) == 0xfe80;
        let documentation = seg[0] == 0x2001 && seg[1] == 0x0db8;
        return v6.is_loopback() || v6.is_unspecified() || ula || link_local || documentation;
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        let o = ip.octets();
        let rfc5737 = (o[0] == 192 && o[1] == 0 && o[2] == 2)
            || (o[0] == 198 && o[1] == 51 && o[2] == 100)
            || (o[0] == 203 && o[1] == 0 && o[2] == 113);
        return rfc5737
            || ip.is_private()
            || ip.is_loopback()
            || ip.is_link_local()
            || ip.is_unspecified()
            || ip.is_broadcast()
            || (o[0] == 100 && (o[1] & 0xc0) == 64)
            || ip.is_multicast();
    }
    false
}

#[test]
fn every_destination_in_the_sources_is_declared() {
    let root = probe_root();
    let egress = std::fs::read_to_string(root.join("EGRESS.md")).expect("probe/EGRESS.md");
    let mut files = Vec::new();
    for (dir, exts) in SCANNED {
        let before = files.len();
        source_files(&root.join(dir), exts, &mut files);
        assert!(files.len() > before, "no source files under probe/{dir}");
    }
    assert!(files.len() > 10, "found only {} source files", files.len());

    // A Rust string literal; in TypeScript a string in any of its three
    // quotes (`ts_strings`). JSX text is words on screen, not an address the
    // view opens.
    let literal = Regex::new(r#"(?s)"((?:[^"\\]|\\.)*)""#).unwrap();
    let host_re = Regex::new(r"(?i)\b((?:[a-z0-9-]+\.)+[a-z]{2,})\b").unwrap();
    let ip_re = Regex::new(r"\b(\d{1,3}\.\d{1,3}\.\d{1,3}\.\d{1,3})\b").unwrap();
    let url_re = Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://[^\s\x22']+)").unwrap();

    let mut undeclared: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        let strings: Vec<String> = if file.extension().is_some_and(|x| x == "rs") {
            literal
                .captures_iter(&text)
                .map(|c| c[1].to_string())
                .collect()
        } else {
            ts_strings(&text)
        };
        for lit in &strings {
            let lit = lit.as_str();
            let mut found: Vec<String> = Vec::new();
            for m in url_re.captures_iter(lit) {
                found.push(m[1].to_string());
            }
            for m in host_re.captures_iter(lit) {
                let h = m[1].to_string();
                let tld = h.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
                if NOT_A_TLD.contains(&tld.as_str())
                    || h.chars().all(|c| c.is_ascii_digit() || c == '.')
                {
                    continue;
                }
                found.push(h);
            }
            for m in ip_re.captures_iter(lit) {
                if is_ipv4(&m[1]) {
                    found.push(m[1].to_string());
                }
            }
            for f in found {
                let authority = f
                    .split("://")
                    .last()
                    .unwrap_or(&f)
                    .split(['/', '?', '#'])
                    .next()
                    .unwrap_or(&f);
                let authority = authority.rsplit('@').next().unwrap_or(authority);
                let host = if let Some(b) = authority.strip_prefix('[') {
                    b.split(']')
                        .next()
                        .unwrap_or("")
                        .split('%')
                        .next()
                        .unwrap_or("")
                        .to_string()
                } else {
                    authority.split(':').next().unwrap_or(authority).to_string()
                };
                if allowed_by_definition(&host) {
                    continue;
                }
                seen.push(host.clone());
                if !egress.contains(&host) {
                    undeclared.push(format!(
                        "{}: {f}",
                        file.strip_prefix(&root).unwrap_or(file).display()
                    ));
                }
            }
        }
    }
    seen.sort();
    seen.dedup();
    eprintln!("destinations found in the sources: {seen:?}");
    assert!(
        seen.iter().any(|h| h == "speed.cloudflare.com"),
        "the scan should at least see the default pool"
    );
    assert!(
        undeclared.is_empty(),
        "destinations not declared in EGRESS.md:\n{}",
        undeclared.join("\n")
    );
}

/// The brand's update origin (2026-12-24) is a destination too, but it
/// lives in a brand pack, which the scan above does not read: an agent
/// with no account asks it for its update feed. Every pack's `updates` is
/// held to EGRESS.md's row for it, by its host, and that row names the
/// paths the agent asks and says what a request carries.
#[test]
fn every_brand_packs_update_origin_is_declared() {
    let root = probe_root();
    let egress = std::fs::read_to_string(root.join("EGRESS.md")).expect("probe/EGRESS.md");
    let row = egress
        .lines()
        .find(|l| l.starts_with("| The brand's update origin"))
        .expect("EGRESS.md has a row for the brand's update origin");
    for path in [
        "/updates/<brand>/linux/<arch>/latest.json",
        "/updates/<brand>/darwin/<arch>/latest.json",
        "/updates/assets/<sha256>",
    ] {
        assert!(row.contains(path), "the row names {path}");
    }
    for words in [
        "no account",
        "no redirects",
        "no identifier",
        "never once enrolled",
    ] {
        assert!(row.contains(words), "the row says {words:?}");
    }
    let key = Regex::new(r#"(?m)^updates\s*=\s*"([^"]*)""#).unwrap();
    let mut packs = Vec::new();
    source_files(&root.join("agent/brand"), &["toml"], &mut packs);
    assert!(!packs.is_empty(), "no brand packs under probe/agent/brand");
    let mut seen = 0;
    for pack in &packs {
        let text = std::fs::read_to_string(pack).unwrap();
        let Some(origin) = key.captures(&text).map(|c| c[1].to_string()) else {
            continue;
        };
        if origin.is_empty() {
            continue;
        }
        seen += 1;
        let host = origin
            .trim_start_matches("https://")
            .trim_end_matches('/')
            .split(':')
            .next()
            .unwrap()
            .to_string();
        assert!(
            row.contains(&host),
            "{}: the update origin {origin} is not in EGRESS.md's row",
            pack.display()
        );
    }
    assert!(seen > 0, "the default pack carries an update origin");
}

/// The peak test (2026-12-25) reaches the capacity module's endpoint and
/// nothing else: EGRESS.md's row for that endpoint names it, its caps as
/// `core::peak` compiles them, and that it runs only when pressed.
#[test]
fn the_peak_tests_caps_are_the_ones_declared() {
    use hopsense_core::peak;
    let root = probe_root();
    let egress = std::fs::read_to_string(root.join("EGRESS.md")).expect("probe/EGRESS.md");
    let row = egress
        .lines()
        .find(|l| l.contains("The `capacity` module (`core::capacity`)"))
        .expect("EGRESS.md has a row for the capacity engine");
    assert!(row.starts_with("| `speed.cloudflare.com`"), "{row}");
    let mb = |b: u64| format!("{} MB", b / peak::MB);
    for words in [
        "the peak test (`core::peak`, `peak@1`".to_string(),
        "only when a person presses for it".into(),
        format!(
            "at most {} down and {} up a press",
            mb(peak::DOWN_CAP_BYTES),
            mb(peak::UP_CAP_BYTES)
        ),
        "three presses an hour".into(),
        format!("{} GB a day", peak::DAY_CAP_BYTES as f64 / 1e9),
        "never on a metered link or a phone's hotspot".into(),
    ] {
        assert!(
            row.to_lowercase().contains(&words.to_lowercase()),
            "the row says {words:?}"
        );
    }
    assert_eq!(peak::PRESSES_AN_HOUR, 3);
}
