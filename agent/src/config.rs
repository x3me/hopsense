//! Agent configuration: where state lives, how loud to log, and the default
//! internet anchor used before a sink has handed down a probe config.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Brand {
    pub name: String,
    pub slug: String,
    #[serde(default)]
    pub tagline: String,
    #[serde(default)]
    pub publisher: String,
    /// A sink the installer offers by default (a private build may set it).
    #[serde(default)]
    pub default_sink: String,
    /// The brand's own website, an https origin, for the panel's Settings
    /// links (2026-10-08); empty for none.
    #[serde(default)]
    pub website: String,
    /// Where an agent with no account asks for updates (2026-12-24): an
    /// https origin serving the sinks' update paths; empty for none. Use
    /// [`Brand::updates_origin`], which refuses a malformed one.
    #[serde(default)]
    pub updates: String,
    /// Where a person can sign in to connect an unconnected computer
    /// (2026-10-24): the
    /// services that keep homes, each an https origin with its region's
    /// name. Empty: Connect takes a link or code only.
    #[serde(default)]
    pub home_services: Vec<HomeService>,
    /// An engine another program runs and shows (2026-12-28,
    /// `design/engine.md`): `run` is headless whatever it is asked, and it
    /// writes no login item, autostart unit, desktop entry or bar pin, has
    /// no tray icon and no window, and is removed by the program that runs
    /// it. Linux only, and with no update origin (`build.rs`). The
    /// compiled-in pack's is [`ENGINE`].
    #[serde(default)]
    pub engine: bool,
    /// The agents this build gives way to (`yielding.rs`): while one holds
    /// the lock in its default state folder, an engine does not start, and
    /// a running one stops. Only in an engine's pack.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub yield_to: Vec<YieldTo>,
}

/// One agent an engine gives way to: its name and slug, which make its
/// default state folder (`statedir::default_state_dir`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct YieldTo {
    pub name: String,
    pub slug: String,
}

/// Whether the compiled-in pack is an engine's (`Brand::engine`), for the
/// decisions that are constants.
pub const ENGINE: bool = cfg!(brand_engine);

/// A desktop install's command, which an engine refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopCommand {
    /// `autostart install`, with `--server` or without.
    Autostart,
    /// `open`, a command only Linux and Windows have.
    #[cfg_attr(not(any(target_os = "linux", windows)), allow(dead_code))]
    Open,
    Uninstall,
    /// `skill install`: the skill names `hopsense-agent mcp`.
    Skill,
}

impl Brand {
    /// The words an engine answers a desktop install's command with, in
    /// its own name; none for every other build.
    pub fn engine_refusal(&self, command: DesktopCommand) -> Option<String> {
        if !self.engine {
            return None;
        }
        let n = &self.name;
        Some(match command {
            DesktopCommand::Autostart => format!(
                "{n}'s engine starts only when {n} starts it: it writes no login item, autostart unit or desktop entry"
            ),
            DesktopCommand::Open => {
                format!("{n}'s engine has no window of its own: open {n} instead")
            }
            DesktopCommand::Uninstall => {
                format!("{n}'s engine is removed by {n}, not by this command")
            }
            DesktopCommand::Skill => format!("{n}'s engine carries no assistant skill"),
        })
    }
}

/// One service where a person makes a home and signs in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct HomeService {
    /// What the person picks it by: "India", "Europe".
    pub region: String,
    pub url: String,
    /// The computer time zones it is suggested for, IANA names or prefixes
    /// ending in `/` ("Europe/"); the first service is suggested otherwise.
    /// A suggestion only: the person picks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<String>,
}

impl Brand {
    /// The pack's home services that are https origins, in its order; a
    /// malformed one is left out rather than offered.
    pub fn home_services(&self) -> Vec<HomeService> {
        self.home_services
            .iter()
            .filter(|s| !s.region.trim().is_empty())
            .filter(|s| hopsense_core::weburl::home_service(&s.url).is_ok())
            .cloned()
            .collect()
    }

    /// The update origin an agent with no account asks
    /// (`design/updates.md`, "An agent with no account"), without a
    /// trailing `/`; none for a pack without one or with a malformed one.
    pub fn updates_origin(&self) -> Option<String> {
        hopsense_core::weburl::https_origin(&self.updates)
            .map(|u| u.as_str().trim_end_matches('/').to_string())
    }

    /// The home service a request names, by its exact origin.
    pub fn home_service(&self, url: &str) -> Option<HomeService> {
        let wanted = url.trim().trim_end_matches('/');
        self.home_services()
            .into_iter()
            .find(|s| s.url.trim().trim_end_matches('/') == wanted)
    }
}

/// The licences an engine carries (`build.rs`, `licences`): MIT, Apache
/// 2.0, then the third-party notices, compressed.
#[cfg(any(brand_engine, test))]
const LICENCES_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/licenses.txt.gz"));

/// What `licenses` prints: the licence texts this build carries inside
/// itself, which only an engine does (design/engine.md, *Delivery*); none
/// for a build whose package carries the files beside it.
pub fn licences() -> Option<String> {
    #[cfg(any(brand_engine, test))]
    {
        let mut gz = flate2::read::GzDecoder::new(LICENCES_GZ);
        match hopsense_core::wire::read_capped(&mut gz, 8 * 1024 * 1024) {
            Ok((bytes, false)) => String::from_utf8(bytes).ok(),
            _ => None,
        }
    }
    #[cfg(not(any(brand_engine, test)))]
    {
        None
    }
}

/// The name this program was started by, for the commands its words
/// suggest: `hopsense-agent`, or `nexthop-engine` for an engine the
/// release renames (design/engine.md).
pub fn command_name() -> String {
    command_name_of(std::env::args_os().next().as_deref())
}

/// [`command_name`] of a given `argv[0]`: its file name without `.exe`,
/// when it is a plain name; `hopsense-agent` otherwise.
pub fn command_name_of(arg0: Option<&std::ffi::OsStr>) -> String {
    arg0.and_then(|a| Path::new(a).file_name())
        .and_then(|n| n.to_str())
        .map(|n| n.strip_suffix(".exe").unwrap_or(n))
        .filter(|n| {
            !n.is_empty()
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        })
        .unwrap_or("hopsense-agent")
        .to_string()
}

/// The brand pack compiled in by `build.rs` (`HOPSENSE_BRAND` /
/// `HOPSENSE_BRAND_FILE` at build time).
pub fn brand() -> Brand {
    toml::from_str(include_str!(concat!(env!("OUT_DIR"), "/brand.toml")))
        .expect("brand pack is valid")
}

impl Brand {
    /// The `#define`s the Inno Setup script includes (`installer/brand.iss`).
    ///
    /// The code vocabulary rides along with the brand because this is the
    /// one channel from the compiled binary into the installer script.
    /// The wizard validates what a person pastes, and a wizard with its
    /// own copy of the alphabet is a third opinion on what a valid code
    /// is — which is how somebody gets told a good code is bad. The
    /// AppUserModelID rides along for the same reason: the Start-menu
    /// shortcut must carry the ID the agent's toasts are shown under. So
    /// does the page where an account is made (`BrandStartUrl`, 2026-10-24),
    /// held to the same rule as the panel's links (`weburl::brand_page`);
    /// empty for a brand with no website.
    pub fn iss_defines(&self, version: &str) -> String {
        // Above the closure below: the egress check pairs quotation marks,
        // and the closure's quoted quotation mark would pair with this line's.
        let start = hopsense_core::weburl::brand_page(&self.website, "/start")
            .map(|u| u.as_str().to_string())
            .unwrap_or_default();
        let q = |s: &str| s.replace('"', "'");
        format!(
            "#define BrandName \"{}\"\n#define BrandSlug \"{}\"\n#define BrandTagline \"{}\"\n#define Publisher \"{}\"\n#define DefaultSink \"{}\"\n#define AppVersion \"{}\"\n#define CodeAlphabet \"{}\"\n#define CodeLength {}\n#define AppUserModelID \"{}\"\n#define BrandStartUrl \"{}\"\n",
            q(&self.name),
            q(&self.slug),
            q(&self.tagline),
            q(&self.publisher),
            q(&self.default_sink),
            q(version),
            hopsense_core::enrolcode::ALPHABET,
            hopsense_core::enrolcode::LENGTH,
            q(&crate::desktop::app_user_model_id(&self.slug)),
            q(&start),
        )
    }
}

/// A pasted or typed code. The sink decides what a valid code is
/// (`spec/conformance/codes.json`); this only adds the words the CLI
/// prints, so `--code`, the installer's field and the tray's dialog
/// cannot disagree about what is acceptable.
pub fn validate_enrol_code(code: &str) -> Result<String, String> {
    hopsense_core::enrolcode::normalise(code).map_err(|e| e.to_string())
}

/// A sink host as it may appear in a link or `--sink`: letters, digits,
/// dots, hyphens, a port, or a bracketed IPv6 literal. Nothing else.
fn valid_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let (name, port) = match host.rsplit_once(':') {
        Some((n, p)) if !n.contains(':') || n.ends_with(']') => (n, Some(p)),
        _ => (host, None),
    };
    if let Some(p) = port {
        if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }
    if let Some(inner) = name.strip_prefix('[').and_then(|n| n.strip_suffix(']')) {
        return inner.parse::<std::net::Ipv6Addr>().is_ok();
    }
    !name.is_empty()
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
}

/// A sink URL as `--sink` accepts it: scheme, a valid host, nothing after.
pub fn validate_sink_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| "the sink address starts with https://".to_string())?;
    if scheme != "https" && scheme != "http" {
        return Err("the sink address starts with https://".into());
    }
    let host = rest.trim_end_matches('/');
    if host.contains('/') || !valid_host(host) {
        return Err("the sink address is https://<host>[:port] and nothing else".into());
    }
    Ok(format!("{scheme}://{host}"))
}

/// `https://<sink>/e/<CODE>`: the enrolment link form the sink's page
/// offers. Returns `(sink base URL, code)`. Strict about every character:
/// the value came from a paste or an installer field and is about to
/// become an argument and a request.
pub fn parse_enrol_link(link: &str) -> Result<(String, String), String> {
    let link = link.trim();
    if link.len() > 512 {
        return Err("the link is too long".into());
    }
    let (scheme, rest) = link
        .split_once("://")
        .ok_or_else(|| "an enrolment link starts with https://".to_string())?;
    if scheme != "https" && scheme != "http" {
        return Err("an enrolment link starts with https://".into());
    }
    let (host, path) = rest
        .split_once('/')
        .ok_or_else(|| "no /e/<code> in the link".to_string())?;
    let code = path
        .strip_prefix("e/")
        .ok_or_else(|| "the link's path is not /e/<code>".to_string())?
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let cleaned = validate_enrol_code(code)
        .map_err(|why| format!("the code in the link is not a code: {why}"))?;
    if !valid_host(host) {
        return Err("the link's host has characters that do not belong in a host name".into());
    }
    Ok((format!("{scheme}://{host}"), cleaned))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    /// Log level: error, warn, info, debug, trace.
    pub log_level: String,
    /// The internet anchor for the default (un-enrolled) probe pool.
    pub anchor: String,
    /// Probe cadence for the default pool, milliseconds.
    pub probe_interval_ms: u64,
    /// Days of minute rows and events kept locally.
    pub history_days: i64,
    /// Days an upload may wait in the offline queue.
    pub queue_days: i64,
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig {
            log_level: "info".into(),
            anchor: "1.1.1.1".into(),
            probe_interval_ms: 500,
            history_days: 7,
            queue_days: 7,
        }
    }
}

impl AgentConfig {
    /// Read `config.toml` if present; a missing or broken file is the default
    /// with a warning, never a refusal to start.
    pub fn load(path: &Path) -> AgentConfig {
        let read = std::fs::File::open(path)
            .and_then(|mut f| hopsense_core::wire::read_capped(&mut f, 64 * 1024));
        match read.map(|(bytes, over)| (String::from_utf8(bytes), over)) {
            Ok((Ok(text), false)) => match toml::from_str::<AgentConfig>(&text) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("config {}: {e}; using defaults", path.display());
                    AgentConfig::default()
                }
            },
            Ok((_, true)) => {
                eprintln!(
                    "config {}: larger than 64 KB; using defaults",
                    path.display()
                );
                AgentConfig::default()
            }
            Ok((Err(_), false)) | Err(_) => AgentConfig::default(),
        }
    }
}

/// The platform's per-user state directory for this brand. The rule is
/// `hopsense_core::statedir`'s, which the panel uses too.
pub fn default_state_dir(slug: &str) -> PathBuf {
    hopsense_core::statedir::default_state_dir(&brand().name, slug)
}

/// Where the log file goes: beside the state on Linux and Windows,
/// `~/Library/Logs/<brand>` on macOS as the platform expects.
pub fn default_log_dir(state_dir: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let _ = state_dir;
        dirs::home_dir()
            .map(|h| h.join("Library/Logs").join(brand().name))
            .unwrap_or_else(|| PathBuf::from("."))
    }
    #[cfg(not(target_os = "macos"))]
    {
        state_dir.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrol_links_parse_and_bad_ones_do_not() {
        assert_eq!(
            parse_enrol_link("https://sink.example/e/H7K2-9QWD"),
            Ok(("https://sink.example".into(), "H7K29QWD".into()))
        );
        assert_eq!(
            parse_enrol_link(" https://sink.example:8443/e/h7k29qwd?x=1 "),
            Ok(("https://sink.example:8443".into(), "H7K29QWD".into()))
        );
        assert!(parse_enrol_link("https://sink.example/enrol/H7K29QWD").is_err());
        assert!(parse_enrol_link("https://sink.example/e/SHORT").is_err());
        assert!(parse_enrol_link("ftp://sink.example/e/H7K29QWD").is_err());
        assert!(parse_enrol_link("H7K2-9QWD").is_err());
        assert!(parse_enrol_link("https:///e/H7K29QWD").is_err());
    }

    #[test]
    fn enrol_values_with_characters_outside_the_alphabet_are_refused() {
        // The rule is the sink's, pinned by spec/conformance/codes.json;
        // these are the shapes the CLI is handed. A space between the
        // groups is accepted because the sink accepts it: this used to be
        // the one place the two disagreed, and a person who typed the
        // code with a space instead of the hyphen was told it was bad.
        assert_eq!(validate_enrol_code("h7k2-9qwd"), Ok("H7K29QWD".into()));
        assert_eq!(validate_enrol_code(" H7K29QWD "), Ok("H7K29QWD".into()));
        assert_eq!(validate_enrol_code("H7K2 9QWD"), Ok("H7K29QWD".into()));
        for bad in [
            "H7K2-9QW0",
            "H7K2-9QWI",
            "H7K2-9QWS", // dropped 2026-09-09: reads as 5
            "H7K29QW",
            "H7K2\"9QWD",
            "H7K2-9QWD --state-dir",
            "",
            "H7K2-9QWD-H7K2-9QWD",
        ] {
            assert!(validate_enrol_code(bad).is_err(), "{bad:?} must be refused");
        }
        // Links: a quote, a space or a shell character anywhere is refused.
        for bad in [
            "https://sink.example/e/H7K29QWD\" --state-dir x",
            "https://sink.example /e/H7K29QWD",
            "https://si$nk.example/e/H7K29QWD",
            "https://sink;rm.example/e/H7K29QWD",
            "https://sink.example/e/H7K2\"9QWD",
            "https://sink.example/e/H7K29QW0",
            "https://-bad.example/e/H7K29QWD",
        ] {
            assert!(parse_enrol_link(bad).is_err(), "{bad:?} must be refused");
        }
        assert!(parse_enrol_link("https://[fd00::1]:8443/e/H7K29QWD").is_ok());
        assert!(parse_enrol_link("http://192.168.1.10:8080/e/H7K29QWD").is_ok());
        // --sink: scheme and host only.
        assert_eq!(
            validate_sink_url("https://sink.example/"),
            Ok("https://sink.example".into())
        );
        assert_eq!(
            validate_sink_url("http://192.168.1.10:8080"),
            Ok("http://192.168.1.10:8080".into())
        );
        for bad in [
            "https://sink.example/path",
            "https://sink.example/x\" y",
            "sink.example",
            "https://:8080",
            "https://sink.example:abc",
        ] {
            assert!(validate_sink_url(bad).is_err(), "{bad:?}");
        }
    }

    /// The installer's wizard validates a pasted code before it becomes
    /// an argument, and it is the third place that could hold an opinion
    /// about what a code is (after this crate and the sink). It must take
    /// the alphabet from the generated defines, not from a literal copied
    /// into the script — a copy is only ever right until the day the
    /// alphabet changes, and then it refuses codes the sink issued.
    ///
    /// A source check because Inno Setup's Pascal cannot be unit-tested
    /// from here; what is checkable is that the script names the define.
    #[test]
    fn the_installer_takes_the_code_alphabet_from_the_generated_defines() {
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("installer/hopsense.iss"),
        )
        .expect("the Inno Setup script");
        assert!(
            src.contains("{#CodeAlphabet}"),
            "the wizard no longer reads the alphabet from brand.iss"
        );
        assert!(
            src.contains("{#CodeLength}"),
            "the wizard no longer reads the code length from brand.iss"
        );
        assert!(
            !src.contains(hopsense_core::enrolcode::ALPHABET),
            "the alphabet is written out in the script as well as generated; \
             delete the literal, it will be wrong the day the alphabet moves"
        );
        // And the defines the script asks for are the ones we emit.
        let iss = brand().iss_defines("0.1.0");
        assert!(iss.contains(&format!(
            "#define CodeAlphabet \"{}\"",
            hopsense_core::enrolcode::ALPHABET
        )));
        assert!(iss.contains(&format!(
            "#define CodeLength {}",
            hopsense_core::enrolcode::LENGTH
        )));
    }

    /// Windows shows a desktop app's toasts only when a Start-menu
    /// shortcut carries the app's AppUserModelID (desktop.rs). The
    /// installer's shortcut takes the ID from the generated defines and
    /// registers the name under it, never from a literal of its own. The
    /// shortcut is the brand's name and opens the application (`open`,
    /// launcher.rs), the way back after Quit (backlog 39); the old
    /// "<Brand> status" one is deleted by an upgrade.
    #[test]
    fn the_installer_gives_its_shortcut_the_toasts_app_id() {
        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("installer/hopsense.iss"),
        )
        .expect("the Inno Setup script");
        let shortcut = src
            .lines()
            .find(|l| l.starts_with(r#"Name: "{group}\{#BrandName}";"#))
            .expect("the Start-menu shortcut");
        assert!(
            shortcut.contains("AppUserModelID: \"{#AppUserModelID}\""),
            "{shortcut}"
        );
        assert!(
            shortcut.contains(r#"Filename: "{app}\hopsense-agent.exe"; Parameters: "open";"#),
            "{shortcut}"
        );
        assert!(
            src.contains(r#"Type: files; Name: "{group}\{#BrandName} status.lnk""#),
            "an upgrade no longer removes the old shortcut"
        );
        assert!(
            src.contains(r#"Subkey: "Software\Classes\AppUserModelId\{#AppUserModelID}""#),
            "the installer no longer registers the ID's name"
        );
        assert!(
            !src.contains("io.hopsense."),
            "the ID is written out in the script as well as generated"
        );
    }

    /// The update origin of an agent with no account (2026-12-24): the
    /// pack's own, an https origin, and none for a pack without one, which
    /// keeps the behaviour of every build before it.
    #[test]
    fn a_pack_without_an_update_origin_has_none_and_a_bad_one_is_refused() {
        let b = brand();
        if !b.updates.is_empty() {
            let origin = b.updates_origin().expect("build.rs let it through");
            assert!(origin.starts_with("https://") && !origin.ends_with('/'));
        }
        let none: Brand = toml::from_str("name = \"Acme\"\nslug = \"acme\"\n").unwrap();
        assert_eq!(none.updates, "");
        assert_eq!(none.updates_origin(), None);
        for bad in [
            "http://updates.example",
            "https://updates.example/feed",
            "https://updates.example?x",
            "updates.example",
        ] {
            let b = Brand {
                updates: bad.into(),
                ..none.clone()
            };
            assert_eq!(b.updates_origin(), None, "{bad}");
        }
        let good = Brand {
            updates: "https://updates.example/".into(),
            ..none
        };
        assert_eq!(
            good.updates_origin().as_deref(),
            Some("https://updates.example")
        );
    }

    #[test]
    fn brand_pack_is_compiled_in_and_renders_iss_defines() {
        let b = brand();
        assert!(!b.name.is_empty());
        assert!(
            b.slug
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        );
        let iss = b.iss_defines("0.1.0");
        assert!(iss.contains(&format!("#define BrandName \"{}\"", b.name)));
        assert!(iss.contains("#define AppVersion \"0.1.0\""));
        // The shortcut's ID is the toasts' ID (desktop.rs), never a copy.
        assert!(iss.contains(&format!(
            "#define AppUserModelID \"{}\"",
            crate::desktop::app_user_model_id(&b.slug)
        )));
        assert!(
            !iss.contains("\"\"\""),
            "quotes are folded, never nested: {iss}"
        );
        // The page where an account is made, only on the brand's own
        // https website, and nothing for a brand without one.
        let start = hopsense_core::weburl::brand_page(&b.website, "/start")
            .map(|u| u.as_str().to_string())
            .unwrap_or_default();
        assert!(iss.contains(&format!("#define BrandStartUrl \"{start}\"")));
        let bare = Brand {
            website: String::new(),
            ..b.clone()
        };
        assert!(
            bare.iss_defines("0.1.0")
                .contains("#define BrandStartUrl \"\"\n")
        );
        let elsewhere = Brand {
            website: "http://brand.example".into(),
            ..b
        };
        assert!(
            elsewhere
                .iss_defines("0.1.0")
                .contains("#define BrandStartUrl \"\"\n"),
            "never a plain-http page"
        );
    }

    /// The installer's privacy page is `installer/privacy.txt` shown as it
    /// is, and installed beside the agent as it is: nothing expands a
    /// preprocessor name in it. 0.1.15's page showed `{#BrandName}`,
    /// `{#Publisher}` and a "replace this line" note to a subscriber
    /// (2026-09-14).
    #[test]
    fn the_installer_privacy_text_has_no_template_left_in_it() {
        let text = include_str!("../installer/privacy.txt");
        for token in [
            "{#",
            "{app}",
            "{tmp}",
            "replace this",
            "TODO",
            "before shipping",
        ] {
            assert!(!text.contains(token), "privacy.txt carries {token:?}");
        }
        assert!(text.contains("Report a"), "the page says where to get help");
    }

    fn packs() -> Vec<(String, Brand)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("brand");
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "toml") {
                let text = std::fs::read_to_string(&path).unwrap();
                let b: Brand =
                    toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                out.push((path.file_name().unwrap().to_string_lossy().into_owned(), b));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Nexthop's engine (design/engine.md): its own folder, never the
    /// plugin's earlier engine's `nexthop`; no update origin, no Connect,
    /// no links; an engine that gives way to HopSense.
    #[test]
    fn nexthops_engine_pack_is_an_engine_in_a_folder_of_its_own() {
        let (_, b) = packs()
            .into_iter()
            .find(|(f, _)| f == "nexthop-engine.toml")
            .expect("brand/nexthop-engine.toml");
        assert_eq!(b.name, "Nexthop");
        assert_eq!(b.slug, "nexthop-engine", "never `nexthop`");
        assert!(b.engine);
        assert_eq!(
            b.yield_to,
            vec![YieldTo {
                name: "HopSense".into(),
                slug: "hopsense".into()
            }]
        );
        assert_eq!(b.updates_origin(), None, "the plugin installs it");
        assert!(b.home_services().is_empty(), "no Connect");
        assert!(b.default_sink.is_empty() && b.website.is_empty());
        let home = std::path::PathBuf::from("/home/ana");
        assert_eq!(
            hopsense_core::statedir::xdg_state_dir(&b.slug, None, Some(home.clone())),
            home.join(".local/state/nexthop-engine")
        );
        assert_ne!(
            hopsense_core::statedir::xdg_state_dir(&b.slug, None, Some(home.clone())),
            home.join(".local/state/nexthop"),
            "the plugin's earlier engine keeps its history there"
        );
    }

    /// What `build.rs` holds the compiled-in pack to, held for every pack
    /// in `brand/`: only an engine gives way, an engine has no update
    /// origin, and no pack gives way to itself.
    #[test]
    fn every_pack_keeps_the_engine_rules() {
        let all = packs();
        assert!(all.iter().any(|(f, _)| f == "hopsense.toml"));
        for (file, b) in all {
            assert!(
                b.engine || b.yield_to.is_empty(),
                "{file}: yield_to without engine"
            );
            if b.engine {
                assert!(
                    b.updates.is_empty(),
                    "{file}: an engine with an update origin"
                );
            }
            for y in &b.yield_to {
                assert!(!y.name.trim().is_empty(), "{file}");
                assert_ne!(y.slug, b.slug, "{file}: gives way to itself");
            }
        }
        let hopsense = Brand {
            engine: false,
            ..brand_named("HopSense", "hopsense")
        };
        assert!(hopsense.yield_to.is_empty() && !hopsense.engine);
    }

    fn brand_named(name: &str, slug: &str) -> Brand {
        toml::from_str(&format!("name = \"{name}\"\nslug = \"{slug}\"\n")).unwrap()
    }

    /// An engine carries the licences: ours, then the third-party notices
    /// as `tools/gen-third-party.py` wrote them, whole.
    #[test]
    fn the_licences_are_ours_then_the_notices_whole() {
        let text = licences().expect("the test build carries them");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mit = std::fs::read_to_string(root.join("LICENSE-MIT")).unwrap();
        let apache = std::fs::read_to_string(root.join("LICENSE-APACHE")).unwrap();
        let notices = std::fs::read_to_string(root.join("THIRD-PARTY-LICENSES.txt")).unwrap();
        assert!(text.starts_with(&mit), "MIT first");
        assert!(text.contains(&apache), "then Apache 2.0");
        assert!(text.ends_with(&notices), "then the notices, whole");
        assert!(
            LICENCES_GZ.len() < 120 * 1024,
            "{} bytes compressed",
            LICENCES_GZ.len()
        );
    }

    #[test]
    fn the_command_is_named_as_it_was_started() {
        use std::ffi::OsStr;
        for (arg0, name) in [
            (
                Some("/home/ana/.local/share/nexthop-engine/nexthop-engine"),
                "nexthop-engine",
            ),
            (Some("hopsense-agent"), "hopsense-agent"),
            (Some(r"hopsense-agent.exe"), "hopsense-agent"),
            (Some("/x/a name with spaces"), "hopsense-agent"),
            (Some("/"), "hopsense-agent"),
            (None, "hopsense-agent"),
        ] {
            assert_eq!(command_name_of(arg0.map(OsStr::new)), name, "{arg0:?}");
        }
    }

    /// The compiled-in pack and the constant the tray-icon rule reads
    /// agree.
    #[test]
    fn the_engine_constant_is_the_compiled_in_packs() {
        assert_eq!(brand().engine, ENGINE);
    }

    /// An engine refuses a desktop install's commands in its own name, and
    /// no other build refuses them.
    #[test]
    fn an_engine_refuses_the_desktop_commands_in_its_own_name() {
        let engine = Brand {
            engine: true,
            ..brand_named("Nexthop", "nexthop-engine")
        };
        let desktop = brand_named("HopSense", "hopsense");
        for c in [
            DesktopCommand::Autostart,
            DesktopCommand::Open,
            DesktopCommand::Uninstall,
            DesktopCommand::Skill,
        ] {
            let words = engine.engine_refusal(c).expect("refused");
            assert!(words.starts_with("Nexthop's engine"), "{words}");
            assert!(!words.contains("HopSense"), "{words}");
            assert_eq!(desktop.engine_refusal(c), None);
        }
    }
}
