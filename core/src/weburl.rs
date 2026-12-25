//! Web addresses a sink hands the agent, and the one rule deciding which of
//! them may ever reach the operating system's URL launcher.
//!
//! A sink supplies two addresses a person later opens: the enrolment
//! answer's `dashboard_url` and a version notice's `download_url`. The
//! launcher behind "open this in the browser" (`Start-Process` or Explorer
//! on Windows, `open` on macOS, `xdg-open` on Linux) opens whatever it is
//! given — a local file, a directory, any registered protocol handler — so
//! an address taken from the network unchecked is a request to start
//! something on this machine with the user's privileges. A sink is a
//! server somebody else runs, and an enrolment link can name any server.
//!
//! The rule is applied twice, and both places call this module:
//!
//! 1. **At ingress**, where an answer from the sink is accepted and stored.
//!    A refused address is not written; the last good one stays.
//! 2. **At launch**, immediately before the launcher is called, in the tray
//!    and in the panel. An address stored by an older agent, or edited on
//!    disk, meets the same rule.
//!
//! # The rule
//!
//! - **`https`**, on the enrolled sink's own origin: the same scheme, host
//!   and port. The sink builds both addresses from its own public URL
//!   (`/d/<token>`, `/download/<platform>/<arch>`, `/updates/assets/<sha>`),
//!   so its origin is the only one a legitimate answer names. The signed
//!   macOS updater already holds its downloads to the same origin.
//! - **`http`** only when the enrolled sink is itself `http` — the
//!   development sink on this machine or the LAN that
//!   [`crate::wire::check_sink_url`] allows — and on that same origin. An
//!   `https` sink never hands out a plain-http address.
//! - **Downloads** may also come from an origin in
//!   [`EXTERNAL_DOWNLOAD_ORIGINS`], an explicit list that is empty: every
//!   release the documented runbooks register is stored on, and served by,
//!   the sink itself. A sink can still register a release hosted elsewhere;
//!   the agent does not open it until that origin is listed here.
//! - Refused whatever the origin: every other scheme (`file:`,
//!   `javascript:`, custom handlers), a user name or password in the
//!   address, anything that is not absolute (`/d/x`, `//host/x`), and
//!   anything malformed.
//!
//! # A narrow grammar rather than a general URL parser
//!
//! Browsers and launchers repair addresses: a WHATWG parser drops tabs and
//! newlines, reads `\` as `/`, percent-decodes a host, reads `127.1` and
//! `0x7f.1` as `127.0.0.1`, and fills in `https:/x` as `https://x`. A check
//! that parses leniently can see one host while the browser opens another.
//! So this accepts only a canonical ASCII form that every parser reads the
//! same way, and refuses everything that would need repair: whitespace,
//! control and non-ASCII bytes, backslashes, quotes and the other
//! characters a command line gives meaning to, `%` outside a `%HH` escape,
//! percent-escapes or non-canonical numbers in a host, a trailing dot, an
//! empty port. Nothing the sink issues needs any of those. The tests hold
//! the grammar to the `url` crate's WHATWG parser on generated input.
//!
//! A refusal's words never contain the address: a dashboard address
//! carries a capability token in its path, so neither a log line nor an
//! error shown to a person may echo it.

use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};

/// Longer than any address a sink issues by an order of magnitude.
pub const MAX_LEN: usize = 2048;

/// Origins, besides the enrolled sink's, that a download address may name.
///
/// Each entry is `https://<host>[:port]` and nothing else. Empty on
/// purpose (2026-09-14): the release process stores installers on each
/// sink and serves them from there, because a link to the private release
/// page answers a subscriber with a sign-in page. Add an origin here only
/// for a real, deliberate download host, never a wildcard.
pub const EXTERNAL_DOWNLOAD_ORIGINS: &[&str] = &[];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scheme {
    Http,
    Https,
}

impl Scheme {
    pub fn as_str(self) -> &'static str {
        match self {
            Scheme::Http => "http",
            Scheme::Https => "https",
        }
    }

    fn default_port(self) -> u16 {
        match self {
            Scheme::Http => 80,
            Scheme::Https => 443,
        }
    }
}

/// Scheme, host and port: what "the same site" means to a browser.
///
/// The host is lower-cased; an IPv6 literal is kept in its canonical form
/// without brackets; the port is always filled in, so `https://h` and
/// `https://h:443` are one origin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    scheme: Scheme,
    host: Host,
    port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Host {
    Name(String),
    V4(Ipv4Addr),
    V6(Ipv6Addr),
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Host::Name(n) => f.write_str(n),
            Host::V4(a) => write!(f, "{a}"),
            Host::V6(a) => write!(f, "[{a}]"),
        }
    }
}

impl Origin {
    pub fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// The port, the scheme's default when the address named none.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// The host as it would be written in an address: lower-case, an IPv6
    /// literal in brackets.
    pub fn host(&self) -> String {
        self.host.to_string()
    }
}

/// An address that passed the grammar. Which origin it may be on is
/// [`Target::check`]'s question, not this type's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebUrl {
    origin: Origin,
    text: String,
}

impl WebUrl {
    pub fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The address exactly as it was given. The grammar only accepts text
    /// that needs no repair, so this is also what was checked.
    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn into_string(self) -> String {
        self.text
    }
}

/// Why an address was not accepted. Its words name the reason and, where it
/// helps somebody diagnose a sink, the scheme or host — never the address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    Empty,
    TooLong,
    /// Not `scheme://…` at all: a path, a scheme-relative `//host`, or text.
    NotAbsolute,
    /// A scheme other than http or https, lower-cased (at most 32 bytes).
    Scheme(String),
    /// A character outside the grammar (see the module documentation).
    Characters,
    /// A user name or password before the host.
    Credentials,
    Host,
    Port,
    /// Plain http where the enrolled sink is https.
    PlainHttp,
    /// Well formed, but on an origin the rule does not allow.
    OtherOrigin {
        host: String,
    },
    /// There is no enrolled sink to compare the origin with.
    NoSink,
    /// The enrolled sink's own address does not pass the grammar.
    BadSink,
    /// Not one of the brand's own pages ([`BRAND_PAGES`]), or the brand's
    /// website is not an https origin.
    NotABrandPage,
    /// Not a home service's https origin, or not its pairing page
    /// (`crate::pairing`).
    NotAHomeService,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Empty => f.write_str("the address is empty"),
            Refused::TooLong => write!(f, "the address is longer than {MAX_LEN} characters"),
            Refused::NotAbsolute => f.write_str("the address is not an absolute web address"),
            Refused::Scheme(s) => {
                write!(f, "a {s}: address is not a web page; only https is opened")
            }
            Refused::Characters => {
                f.write_str("the address has characters a plain web address does not carry")
            }
            Refused::Credentials => f.write_str("the address carries a user name or password"),
            Refused::Host => f.write_str("the address has no valid host"),
            Refused::Port => f.write_str("the address has an invalid port"),
            Refused::PlainHttp => {
                f.write_str("plain http is opened only from a development sink that is itself http")
            }
            Refused::OtherOrigin { host } => {
                write!(f, "the address is on {host}, not on the enrolled sink")
            }
            Refused::NoSink => f.write_str("this device is not enrolled with a sink"),
            Refused::BadSink => f.write_str("the enrolled sink's address is not a web address"),
            Refused::NotABrandPage => {
                f.write_str("the address is not one of the brand's own pages")
            }
            Refused::NotAHomeService => {
                f.write_str("the address is not a sign-in page of the brand's home services")
            }
        }
    }
}

impl std::error::Error for Refused {}

/// What an address is for, which decides the origins it may be on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// The device's own page. The enrolled sink's origin and nothing else:
    /// the address carries the page's capability token, and it is only
    /// ever the sink's to issue.
    Dashboard,
    /// An installer or release notes: the sink's origin, or one listed in
    /// [`EXTERNAL_DOWNLOAD_ORIGINS`].
    Download,
}

impl Target {
    pub fn as_str(self) -> &'static str {
        match self {
            Target::Dashboard => "dashboard",
            Target::Download => "download",
        }
    }

    /// The whole rule: may `url` be opened for this purpose on a device
    /// enrolled with `sink` (its base URL as stored at enrolment)?
    pub fn check(self, url: &str, sink: Option<&str>) -> Result<WebUrl, Refused> {
        let parsed = parse(url)?;
        let sink = sink
            .filter(|s| !s.trim().is_empty())
            .ok_or(Refused::NoSink)?;
        let sink = parse(sink.trim()).map_err(|_| Refused::BadSink)?.origin;
        if parsed.origin == sink {
            return Ok(parsed);
        }
        if parsed.origin.scheme == Scheme::Http {
            // The one http origin allowed is an http sink's own, and that
            // was the equality above.
            return Err(Refused::PlainHttp);
        }
        if self == Target::Download
            && EXTERNAL_DOWNLOAD_ORIGINS
                .iter()
                .filter_map(|o| parse(o).ok())
                .any(|o| o.origin.scheme == Scheme::Https && o.origin == parsed.origin)
        {
            return Ok(parsed);
        }
        Err(Refused::OtherOrigin {
            host: parsed.origin.host(),
        })
    }
}

/// The pages of the brand's own website the panel's Settings links to
/// (2026-10-08): a fixed list, so nothing a sink or a page says can choose
/// where it goes. The website itself is the brand pack's. `/start` is where
/// an account is made, linked beside Connect (2026-10-24). `/download` is
/// where an agent with no account sends a person for an update it cannot
/// install itself (2026-12-24).
pub const BRAND_PAGES: &[&str] = &["/", "/ai-agents", "/start", "/download"];

/// One of the brand's own pages: `site` is the brand pack's `website`, an
/// https origin with nothing after it but an optional `/`, and `page` one
/// of [`BRAND_PAGES`]. The result passes the same grammar as any address
/// this module allows, on the site's own origin.
pub fn brand_page(site: &str, page: &str) -> Result<WebUrl, Refused> {
    if !BRAND_PAGES.contains(&page) {
        return Err(Refused::NotABrandPage);
    }
    let base = parse(site.trim())?;
    let root = base.text.trim_end_matches('/');
    let bare = root
        .split_once("//")
        .is_some_and(|(_, rest)| !rest.contains(['/', '?', '#']));
    if base.origin.scheme != Scheme::Https || !bare {
        return Err(Refused::NotABrandPage);
    }
    let url = parse(&[root, page].concat())?;
    if url.origin != base.origin {
        return Err(Refused::NotABrandPage);
    }
    Ok(url)
}

/// A home service from the brand pack (2026-10-24), where a person signs
/// in to connect: an https origin with nothing after it but an optional
/// `/`, as the brand's website is.
pub fn home_service(service: &str) -> Result<WebUrl, Refused> {
    https_origin(service).ok_or(Refused::NotAHomeService)
}

/// An https origin with nothing after it but an optional `/`: a home
/// service's, or the brand's update origin (`updates`, 2026-12-24).
pub fn https_origin(origin: &str) -> Option<WebUrl> {
    let base = parse(origin.trim()).ok()?;
    let bare = base
        .text
        .trim_end_matches('/')
        .split_once("//")
        .is_some_and(|(_, rest)| !rest.contains(['/', '?', '#']));
    (base.origin.scheme == Scheme::Https && bare).then_some(base)
}

/// The grammar, with no opinion on origin: `http[s]://host[:port]` then an
/// optional path, query and fragment, in the character set described in the
/// module documentation.
pub fn parse(input: &str) -> Result<WebUrl, Refused> {
    if input.is_empty() {
        return Err(Refused::Empty);
    }
    if input.len() > MAX_LEN {
        return Err(Refused::TooLong);
    }
    let (scheme_text, rest) = input.split_once(':').ok_or(Refused::NotAbsolute)?;
    if !scheme_syntax(scheme_text) {
        return Err(Refused::NotAbsolute);
    }
    let scheme = match scheme_text.to_ascii_lowercase().as_str() {
        "https" => Scheme::Https,
        "http" => Scheme::Http,
        other => {
            let mut name = other.to_string();
            name.truncate(32);
            return Err(Refused::Scheme(name));
        }
    };
    let rest = rest.strip_prefix("//").ok_or(Refused::NotAbsolute)?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    if authority.contains('@') {
        return Err(Refused::Credentials);
    }
    let (host, port) = split_authority(authority)?;
    let port = match port {
        None => scheme.default_port(),
        Some(p) => parse_port(p)?,
    };
    if !tail_is_plain(tail) {
        return Err(Refused::Characters);
    }
    Ok(WebUrl {
        origin: Origin { scheme, host, port },
        text: input.to_string(),
    })
}

/// RFC 3986: `ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`.
fn scheme_syntax(s: &str) -> bool {
    let mut bytes = s.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn split_authority(authority: &str) -> Result<(Host, Option<&str>), Refused> {
    if authority.is_empty() {
        return Err(Refused::Host);
    }
    if let Some(bracketed) = authority.strip_prefix('[') {
        let (inner, after) = bracketed.split_once(']').ok_or(Refused::Host)?;
        // `Ipv6Addr` refuses a zone id (`%en0`), which a browser would not
        // open anyway and a launcher could read as something else.
        let v6 = inner.parse::<Ipv6Addr>().map_err(|_| Refused::Host)?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':').ok_or(Refused::Host)?),
        };
        return Ok((Host::V6(v6), port));
    }
    let (name, port) = match authority.split_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (authority, None),
    };
    Ok((parse_host_name(name)?, port))
}

fn parse_port(p: &str) -> Result<u16, Refused> {
    if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Refused::Port);
    }
    match p.parse::<u16>() {
        Ok(0) | Err(_) => Err(Refused::Port),
        Ok(n) => Ok(n),
    }
}

/// A DNS name in ASCII (letters, digits, hyphens; dot-separated labels of
/// 1–63 bytes, no label starting or ending with a hyphen, no trailing
/// dot), or a dotted-quad IPv4 address in its canonical form.
///
/// A WHATWG parser treats a host whose last label is a number (`127.1`,
/// `2130706433`, `0x7f.1`) as an IPv4 address in one of several notations.
/// Only the canonical dotted quad is accepted as one here, and any other
/// host ending in a number is refused rather than read as a name.
fn parse_host_name(name: &str) -> Result<Host, Refused> {
    if name.is_empty() || name.len() > 253 {
        return Err(Refused::Host);
    }
    let labels: Vec<&str> = name.split('.').collect();
    for label in &labels {
        let ok = !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !ok {
            return Err(Refused::Host);
        }
    }
    let last = labels.last().copied().unwrap_or_default();
    let numeric = last.bytes().all(|b| b.is_ascii_digit())
        || last.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("0x"));
    if numeric {
        // Canonical dotted quad or nothing: `Ipv4Addr` refuses leading
        // zeros, short forms and hexadecimal.
        return name
            .parse::<Ipv4Addr>()
            .map(Host::V4)
            .map_err(|_| Refused::Host);
    }
    Ok(Host::Name(name.to_ascii_lowercase()))
}

/// Path, query and fragment: RFC 3986's unreserved characters, `%HH`
/// escapes, and the delimiters a path and a query need (`/ ? # = & + :`).
///
/// Refused although RFC 3986 allows them: `'` `(` `)` `$` `!` `*` `,` `;`
/// `@` `[` `]`, which a command interpreter or a WHATWG parser gives a
/// meaning to and which no address a sink issues contains.
fn tail_is_plain(tail: &str) -> bool {
    let bytes = tail.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%' {
            let escape = bytes.get(i + 1..i + 3);
            if !escape.is_some_and(|e| e.iter().all(u8::is_ascii_hexdigit)) {
                return false;
            }
            i += 3;
            continue;
        }
        let ok = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.' | b'_' | b'~' | b'/' | b'?' | b'#' | b'=' | b'&' | b'+' | b':'
            );
        if !ok {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    /// The brand's own pages: only the listed ones, only on an https
    /// origin with nothing after it, and the address passes the grammar.
    #[test]
    fn only_the_brands_listed_pages_on_its_https_origin() {
        let site = ["https:", "", "brand", "example"]
            .join("/")
            .replace("/brand/", "/brand.");
        assert_eq!(brand_page(&site, "/").unwrap().as_str(), format!("{site}/"));
        assert_eq!(
            brand_page(&format!("{site}/"), "/ai-agents")
                .unwrap()
                .as_str(),
            format!("{site}/ai-agents")
        );
        assert_eq!(
            brand_page(&site, "/start").unwrap().as_str(),
            format!("{site}/start")
        );
        for page in ["/d/x", "", "ai-agents", "/ai-agents/../d", "//other"] {
            assert_eq!(
                brand_page(&site, page),
                Err(Refused::NotABrandPage),
                "{page}"
            );
        }
        let plain = site.replacen("https", "http", 1);
        assert_eq!(
            brand_page(&plain, "/"),
            Err(Refused::NotABrandPage),
            "plain http"
        );
        assert_eq!(
            brand_page(&format!("{site}/blog"), "/"),
            Err(Refused::NotABrandPage),
            "a site is an origin"
        );
        assert_eq!(
            brand_page(&format!("{site}?x=1"), "/"),
            Err(Refused::NotABrandPage)
        );
        assert!(brand_page("", "/").is_err(), "no website, no page");
        assert!(brand_page("javascript:alert(1)", "/").is_err());
    }

    /// The brand's update origin (2026-12-24) is held to a home service's
    /// grammar: https, an origin, nothing after it.
    #[test]
    fn an_update_origin_is_a_bare_https_origin() {
        let site = ["https:", "", "brand", "example"]
            .join("/")
            .replace("/brand/", "/brand.");
        assert!(https_origin(&site).is_some());
        assert!(https_origin(&format!("{site}/")).is_some());
        assert_eq!(
            brand_page(&site, "/download").unwrap().as_str(),
            format!("{site}/download")
        );
        for bad in [
            String::new(),
            site.replacen("https", "http", 1),
            format!("{site}/updates"),
            format!("{site}?x=1"),
            format!("{site}#x"),
            "javascript:alert(1)".to_string(),
        ] {
            assert!(https_origin(&bad).is_none(), "{bad}");
        }
    }

    use super::*;
    use proptest::prelude::*;

    const SINK: Option<&str> = Some("https://sink.example");

    fn dashboard(url: &str) -> Result<WebUrl, Refused> {
        Target::Dashboard.check(url, SINK)
    }

    #[test]
    fn an_https_address_on_the_sinks_own_origin_is_opened() {
        let ok = dashboard("https://sink.example/d/0123456789abcdef0123456789abcdef").unwrap();
        assert_eq!(
            ok.as_str(),
            "https://sink.example/d/0123456789abcdef0123456789abcdef"
        );
        assert_eq!(ok.origin().host(), "sink.example");
        assert_eq!(ok.origin().port(), 443);
        for url in [
            "https://sink.example",
            "https://sink.example/",
            "https://SINK.Example/d/x",
            "HTTPS://sink.example/d/x",
            "https://sink.example:443/d/x",
            "https://sink.example/download/windows/x86_64",
            "https://sink.example/updates/assets/ab12?x=1&y=2#top",
            "https://sink.example/d/a%2Fb",
        ] {
            assert!(dashboard(url).is_ok(), "{url} is the sink's own page");
            assert!(Target::Download.check(url, SINK).is_ok(), "{url}");
        }
        // The sink as stored may carry a trailing slash or a path; the
        // origin is what is compared.
        assert!(
            Target::Dashboard
                .check("https://sink.example/d/x", Some("https://sink.example/"))
                .is_ok()
        );
    }

    #[test]
    fn a_local_file_is_never_opened() {
        for url in [
            "file:///etc/passwd",
            "FILE:///C:/Windows/System32/calc.exe",
            "file://sink.example/share/x",
        ] {
            assert_eq!(dashboard(url), Err(Refused::Scheme("file".into())), "{url}");
        }
        // A Windows path reads as a one-letter scheme and is refused as one.
        assert_eq!(
            dashboard("C:\\Windows\\System32\\calc.exe"),
            Err(Refused::Scheme("c".into()))
        );
    }

    #[test]
    fn a_script_or_a_custom_protocol_handler_is_never_opened() {
        assert_eq!(
            dashboard("javascript:alert(1)"),
            Err(Refused::Scheme("javascript".into()))
        );
        for (url, scheme) in [
            ("ms-settings:privacy", "ms-settings"),
            ("smb://sink.example/share", "smb"),
            ("ftp://sink.example/x", "ftp"),
            ("data:text/html,hi", "data"),
            ("x-custom-handler://sink.example/run", "x-custom-handler"),
            ("vbscript:msgbox", "vbscript"),
        ] {
            assert_eq!(dashboard(url), Err(Refused::Scheme(scheme.into())), "{url}");
        }
    }

    #[test]
    fn credentials_in_the_address_are_refused() {
        for url in [
            "https://user@sink.example/d/x",
            "https://user:pass@sink.example/d/x",
            "https://sink.example@evil.example/d/x",
            "https://@sink.example/d/x",
        ] {
            assert_eq!(dashboard(url), Err(Refused::Credentials), "{url}");
        }
    }

    #[test]
    fn a_relative_or_scheme_relative_address_is_refused() {
        for url in [
            "/d/x",
            "d/x",
            "//sink.example/d/x",
            "sink.example/d/abc",
            "https:sink.example/d/x",
            "https:/sink.example/d/x",
            "://sink.example",
        ] {
            assert_eq!(dashboard(url), Err(Refused::NotAbsolute), "{url}");
        }
        assert_eq!(dashboard(""), Err(Refused::Empty));
        assert_eq!(
            dashboard(&format!("https://sink.example/{}", "a".repeat(MAX_LEN))),
            Err(Refused::TooLong)
        );
    }

    #[test]
    fn another_host_or_port_is_not_the_sink() {
        for (url, host) in [
            ("https://evil.example/d/x", "evil.example"),
            (
                "https://sink.example.evil.example/d/x",
                "sink.example.evil.example",
            ),
            ("https://evilsink.example/d/x", "evilsink.example"),
            ("https://sink.example:8443/d/x", "sink.example"),
            ("https://203.0.113.7/d/x", "203.0.113.7"),
        ] {
            assert_eq!(
                dashboard(url),
                Err(Refused::OtherOrigin { host: host.into() }),
                "{url}"
            );
            assert!(Target::Download.check(url, SINK).is_err(), "{url}");
        }
    }

    #[test]
    fn plain_http_is_refused_when_the_sink_is_https() {
        assert_eq!(
            dashboard("http://sink.example/d/x"),
            Err(Refused::PlainHttp)
        );
        assert_eq!(
            Target::Download.check("http://sink.example:443/dl", SINK),
            Err(Refused::PlainHttp)
        );
    }

    /// The development sink `wire::check_sink_url` allows on the LAN: its
    /// own http origin is fine, and nothing else becomes fine with it.
    #[test]
    fn plain_http_is_opened_only_from_an_http_sink_and_on_its_origin() {
        let lan = Some("http://192.168.1.10:8080");
        assert!(
            Target::Dashboard
                .check("http://192.168.1.10:8080/d/x", lan)
                .is_ok()
        );
        assert_eq!(
            Target::Dashboard.check("http://192.168.1.10/d/x", lan),
            Err(Refused::PlainHttp),
            "another port"
        );
        assert_eq!(
            Target::Dashboard.check("http://192.168.1.11:8080/d/x", lan),
            Err(Refused::PlainHttp),
            "another host"
        );
        assert_eq!(
            Target::Dashboard.check("https://192.168.1.10:8080/d/x", lan),
            Err(Refused::OtherOrigin {
                host: "192.168.1.10".into()
            }),
            "https to the same host and port is another origin"
        );
        let local = Some("http://localhost:8080");
        assert!(
            Target::Download
                .check("http://LOCALHOST:8080/download/linux/x86_64", local)
                .is_ok()
        );
    }

    #[test]
    fn ipv6_literals_and_ports_compare_as_origins() {
        let sink = Some("https://[fd00::1]:8443");
        assert!(
            Target::Dashboard
                .check("https://[fd00::1]:8443/d/x", sink)
                .is_ok()
        );
        assert!(
            Target::Dashboard
                .check("https://[fd00:0:0:0:0:0:0:1]:8443/d/x", sink)
                .is_ok(),
            "the same address written out in full"
        );
        assert_eq!(
            Target::Dashboard.check("https://[fd00::1]/d/x", sink),
            Err(Refused::OtherOrigin {
                host: "[fd00::1]".into()
            })
        );
        assert_eq!(
            Target::Dashboard.check("https://[fd00::2]:8443/d/x", sink),
            Err(Refused::OtherOrigin {
                host: "[fd00::2]".into()
            })
        );
        assert!(
            Target::Dashboard
                .check("http://[::1]:8080/d/x", Some("http://[::1]:8080"))
                .is_ok()
        );
        for bad in [
            "https://[fe80::1%25en0]:8443/d/x",
            "https://[fd00::1/d/x",
            "https://[fd00::1]x/d/x",
            "https://[sink.example]/d/x",
            // Split so `tests/egress.rs`, which reads every string literal
            // for a destination, does not take a malformed host for one.
            concat!("https://", "fd00::1/d/x"),
        ] {
            assert!(
                matches!(
                    Target::Dashboard.check(bad, sink),
                    Err(Refused::Host | Refused::Port)
                ),
                "{bad}"
            );
        }
        // Default ports: written or not, one origin.
        assert!(
            Target::Dashboard
                .check("https://sink.example/d/x", Some("https://sink.example:443"))
                .is_ok()
        );
        assert!(
            Target::Dashboard
                .check("http://10.0.0.5:80/d/x", Some("http://10.0.0.5"))
                .is_ok()
        );
        for bad in [
            "https://sink.example:/d/x",
            "https://sink.example:0/d/x",
            "https://sink.example:65536/d/x",
            "https://sink.example:44a/d/x",
            "https://sink.example:-1/d/x",
            "https://[fd00::1]:/d/x",
        ] {
            assert!(
                matches!(dashboard(bad), Err(Refused::Port | Refused::Host)),
                "{bad}"
            );
        }
    }

    /// Everything a lenient parser would repair, and so could read as a
    /// host other than the one this check saw.
    #[test]
    fn addresses_a_browser_would_have_to_repair_are_refused() {
        // The malformed hosts are split with `concat!` so `tests/egress.rs`,
        // which reads every string literal for a destination, does not take
        // one of them for a host the agent talks to.
        for bad in [
            "https://sink.example\\@evil.example/d/x",
            "https://sink.example/d/x\\..\\y",
            "https://sink.example /d/x",
            " https://sink.example/d/x",
            "https://sink.example/d/x\n",
            "https://sink\t.example/d/x",
            "https://sink.example/d/\"x\"",
            "https://sink.example/d/x'$(calc)",
            "https://sink.example/d/x;calc",
            "https://sink.example/d/x|calc",
            "https://sink.example/d/x%zz",
            "https://sink.example/d/x%2",
            "https://sink.example/d/@x",
            "https://sink.example/d/ä",
            concat!("https://", "sink%2eexample/d/x"),
            "https://sïnk.example/d/x",
            concat!("https://sink.example", "./d/x"),
            "https://.sink.example/d/x",
            "https://sink..example/d/x",
            "https://-sink.example/d/x",
            concat!("https://", "sink_example/d/x"),
            concat!("https://", "127.1/d/x"),
            concat!("https://", "2130706433/d/x"),
            concat!("https://", "0x7f.0.0.1/d/x"),
            concat!("https://", "127.000.000.001/d/x"),
            concat!("https://", "sink.0x1/d/x"),
            concat!("https://", "example.123/d/x"),
            "https:///d/x",
            "https://:443/d/x",
        ] {
            assert!(dashboard(bad).is_err(), "{bad:?} must be refused");
        }
    }

    #[test]
    fn there_is_no_sink_to_compare_with_before_enrolment() {
        assert_eq!(
            Target::Dashboard.check("https://sink.example/d/x", None),
            Err(Refused::NoSink)
        );
        assert_eq!(
            Target::Dashboard.check("https://sink.example/d/x", Some("  ")),
            Err(Refused::NoSink)
        );
        assert_eq!(
            Target::Dashboard.check("https://sink.example/d/x", Some("file:///x")),
            Err(Refused::BadSink)
        );
        // A hostile address is refused for what it is before the sink is
        // even consulted, so the log says the useful thing.
        assert_eq!(
            Target::Dashboard.check("file:///etc/passwd", None),
            Err(Refused::Scheme("file".into()))
        );
    }

    /// The dashboard address carries a capability token; a refusal is
    /// logged and may be shown, so its words must not echo the address.
    #[test]
    fn a_refusal_never_repeats_the_address() {
        let token = "0123456789abcdef0123456789abcdef";
        for url in [
            format!("https://evil.example/d/{token}"),
            format!("http://sink.example/d/{token}"),
            format!("file:///{token}"),
            format!("https://u:{token}@sink.example/d/x"),
            format!("https://sink.example/d/{token}\""),
            format!("https://sink.example:99999/d/{token}"),
            format!("javascript{token}:x"),
        ] {
            let why = dashboard(&url).unwrap_err().to_string();
            assert!(!why.contains(token), "{why:?} repeats the address");
        }
    }

    #[test]
    fn external_download_origins_are_bare_https_origins() {
        for o in EXTERNAL_DOWNLOAD_ORIGINS {
            let parsed = parse(o).unwrap_or_else(|e| panic!("{o}: {e}"));
            assert_eq!(parsed.origin().scheme(), Scheme::Https, "{o}");
            assert!(
                !o.trim_start_matches("https://").contains('/'),
                "{o} is an origin, not a URL"
            );
        }
    }

    /// The dashboard is the sink's alone, whatever a download may be allowed.
    #[test]
    fn a_dashboard_is_never_on_an_external_download_origin() {
        for o in EXTERNAL_DOWNLOAD_ORIGINS {
            let url = format!("{o}/d/x");
            assert!(Target::Dashboard.check(&url, SINK).is_err(), "{url}");
            assert!(Target::Download.check(&url, SINK).is_ok(), "{url}");
        }
    }

    /// What this grammar accepts, the WHATWG parser browsers use reads the
    /// same way: same scheme, same host, same port, no credentials. A
    /// disagreement is exactly the gap an attacker would aim at.
    fn agrees_with_whatwg(input: &str, ours: &WebUrl) -> Result<(), TestCaseError> {
        let theirs = url::Url::parse(input)
            .map_err(|e| TestCaseError::fail(format!("{input:?}: WHATWG refused it: {e}")))?;
        prop_assert_eq!(theirs.scheme(), ours.origin().scheme().as_str());
        prop_assert_eq!(theirs.username(), "");
        prop_assert_eq!(theirs.password(), None);
        prop_assert_eq!(theirs.port_or_known_default(), Some(ours.origin().port()));
        match (theirs.host(), &ours.origin().host) {
            (Some(url::Host::Domain(d)), Host::Name(n)) => prop_assert_eq!(d, n.as_str()),
            (Some(url::Host::Ipv4(a)), Host::V4(b)) => prop_assert_eq!(a, *b),
            (Some(url::Host::Ipv6(a)), Host::V6(b)) => prop_assert_eq!(a, *b),
            (t, o) => {
                return Err(TestCaseError::fail(format!(
                    "{input:?}: WHATWG host {t:?}, ours {o:?}"
                )));
            }
        }
        Ok(())
    }

    #[test]
    fn the_accepted_examples_agree_with_whatwg() {
        for url in [
            "https://sink.example/d/x",
            "HTTPS://SINK.EXAMPLE:443/d/x?a=b&c=d#f",
            "http://192.168.1.10:8080/download/linux/x86_64",
            "https://[fd00::1]:8443/d/x",
            "https://[fd00::192.0.2.1]/d/x",
            "https://123.example/d/%41",
            "https://xn--bcher-kva.example/d/x",
        ] {
            let ours = parse(url).unwrap_or_else(|e| panic!("{url}: {e}"));
            agrees_with_whatwg(url, &ours).unwrap();
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2048))]

        /// Arbitrary text: never a panic, and an acceptance only ever
        /// of plain ASCII.
        #[test]
        fn arbitrary_text_never_panics(input in any::<String>()) {
            if let Ok(ok) = parse(&input) {
                prop_assert!(ok.as_str().bytes().all(|b| b.is_ascii_graphic()));
                agrees_with_whatwg(&input, &ok)?;
            }
        }

        /// Address-shaped input built from exactly the characters parsers
        /// disagree about.
        #[test]
        fn address_shaped_input_agrees_with_whatwg(
            input in "(https?|HTTPS|file|javascript|ms-x)(:|://|:/|:///)(\\[[0-9a-f:.%]{0,12}\\]|[a-zA-Z0-9.%@:_-]{0,20})(:[0-9]{0,6})?([/?#\\\\@%a-z0-9.:;'\"\\t ]{0,16})"
        ) {
            if let Ok(ok) = parse(&input) {
                agrees_with_whatwg(&input, &ok)?;
            }
        }

        /// Hosts that are numbers in some notation (`127.1`, `0x7f.1`,
        /// `010.0.0.1`) are where WHATWG reads an address and a naive check
        /// reads a name. Mostly accepted input, so the comparison runs.
        #[test]
        fn numeric_looking_hosts_agree_with_whatwg(
            host in "(([0-9]{1,4}|0[xX][0-9a-fA-F]{0,3}|[a-z]{1,3})\\.){0,4}([0-9]{1,4}|0[xX][0-9a-fA-F]{0,3}|[a-z]{1,3})",
            port in "(:[0-9]{0,6})?",
            tail in "(/[a-z0-9%.]{0,6}){0,2}",
        ) {
            let input = ["https://", &host, &port, &tail].concat();
            if let Ok(ok) = parse(&input) {
                agrees_with_whatwg(&input, &ok)?;
            }
        }

        /// A generated sink origin and an address on it always pass;
        /// the same address on any other host never does.
        #[test]
        fn the_sink_origin_passes_and_no_other_does(
            host in "[a-z][a-z0-9-]{0,10}[a-z0-9]\\.example",
            other in "[a-z][a-z0-9-]{0,10}[a-z0-9]\\.example",
            port in proptest::option::of(1u16..),
            path in "(/[a-z0-9._~-]{0,12}){0,4}",
            https in any::<bool>(),
        ) {
            let scheme = if https { "https" } else { "http" };
            let authority = |h: &str| match port {
                Some(p) => format!("{h}:{p}"),
                None => h.to_string(),
            };
            let sink = format!("{scheme}://{}", authority(&host));
            let url = format!("{sink}{path}");
            prop_assert!(Target::Dashboard.check(&url, Some(&sink)).is_ok(), "{}", url);
            if other != host {
                let elsewhere = format!("{scheme}://{}{path}", authority(&other));
                prop_assert!(Target::Dashboard.check(&elsewhere, Some(&sink)).is_err());
                prop_assert!(Target::Download.check(&elsewhere, Some(&sink)).is_err());
            }
        }
    }
}
