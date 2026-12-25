//! Signing in to connect (2026-10-24): the secret an unconnected computer
//! holds while the person adds it to their home in the browser, and the
//! page it opens for that.
//! The wire half is protocol-v1.md's `POST /v1/pair`; the derivation is
//! pinned by `spec/conformance/pairing.json`.
//!
//! The secret is drawn for one sign-in and kept in the agent's memory only:
//! it is what claims the code the home issues. Its id, a hash, is what the
//! browser carries, in the page's fragment, which no browser sends to a
//! server. The service learns the id only when a signed-in owner adds the
//! computer, so a leaked page address cannot claim anything.

use rand::RngCore;
use sha2::{Digest, Sha256};

use crate::weburl::{self, Refused, WebUrl};

pub const HASH_PREFIX: &str = "hopsense-pair-v1:";

/// 32 bytes as lowercase hex.
pub const SECRET_LEN: usize = 64;

/// How long the agent asks before giving up: a sign-in by emailed code
/// takes a minute or two, and a person may need to make a home first.
pub const WAIT_MAX_S: f64 = 15.0 * 60.0;

/// How often it asks, the protocol's ceiling.
pub const ASK_EVERY_S: f64 = 3.0;

/// Where on a home service the computer is added.
pub const PAGE_PATH: &str = "/home/pair";

/// The most of the computer's name the page is given; the owner can change
/// it there.
pub const MAX_NAME_CHARS: usize = 64;

/// A new secret, from the operating system's generator.
pub fn draw() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// 64 lowercase hex characters, nothing trimmed.
pub fn well_formed(secret: &str) -> bool {
    secret.len() == SECRET_LEN
        && secret
            .bytes()
            .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// The pairing id of a well-formed secret.
pub fn id(secret: &str) -> Option<String> {
    well_formed(secret).then(|| hex::encode(Sha256::digest(format!("{HASH_PREFIX}{secret}"))))
}

/// The page the browser opens on `service` (a home service's https origin,
/// [`weburl::home_service`]): the id, the computer's name and its platform,
/// all in the fragment.
pub fn page(service: &str, id: &str, name: &str, os: &str) -> Result<WebUrl, Refused> {
    let base = weburl::home_service(service)?;
    let name: String = name.trim().chars().take(MAX_NAME_CHARS).collect();
    let mut fragment = format!("p={id}&n={}", escape(&name));
    if matches!(os, "windows" | "macos" | "linux") {
        fragment.push_str("&os=");
        fragment.push_str(os);
    }
    weburl::parse(&format!(
        "{}{PAGE_PATH}#{fragment}",
        base.as_str().trim_end_matches('/')
    ))
}

/// Whether `url` is a pairing page on one of `services`, as [`page`] makes
/// it: the panel opens only that, whatever the result file says.
pub fn check_page(url: &str, services: &[&str]) -> Result<WebUrl, Refused> {
    let parsed = weburl::parse(url)?;
    let on_service = services
        .iter()
        .filter_map(|s| weburl::home_service(s).ok())
        .any(|s| s.origin() == parsed.origin());
    let rest = parsed.as_str().split_once("//").map_or("", |(_, r)| r);
    let path_and_after = rest.find('/').map_or("", |i| &rest[i..]);
    if !on_service || !path_and_after.starts_with(&format!("{PAGE_PATH}#p=")) {
        return Err(Refused::NotAHomeService);
    }
    Ok(parsed)
}

/// Percent-encode everything but RFC 3986's unreserved characters, so the
/// name passes the address grammar whatever it is written in.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service() -> String {
        "https://home.example".into()
    }

    #[test]
    fn a_drawn_secret_is_well_formed_and_never_repeats() {
        let a = draw();
        let b = draw();
        assert!(well_formed(&a), "{a}");
        assert_ne!(a, b);
        assert_eq!(id(&a).unwrap().len(), 64);
    }

    #[test]
    fn the_page_carries_the_id_name_and_platform_in_its_fragment() {
        let id = id(&"ab".repeat(32)).unwrap();
        let url = page(&service(), &id, "  Asha’s PC #2 ", "windows").unwrap();
        assert_eq!(
            url.as_str(),
            format!(
                "{}/home/pair#p={id}&n=Asha%E2%80%99s%20PC%20%232&os=windows",
                service()
            )
        );
        // An unknown platform is left out rather than passed on.
        let other = page(&service(), &id, "x", "plan9").unwrap();
        assert!(!other.as_str().contains("os="), "{}", other.as_str());
        // A name past the limit is cut, never refused.
        let long = page(&service(), &id, &"n".repeat(200), "linux").unwrap();
        assert!(
            long.as_str()
                .contains(&format!("n={}&", "n".repeat(MAX_NAME_CHARS)))
        );
    }

    #[test]
    fn a_page_is_made_and_opened_only_on_an_https_home_service() {
        let id = id(&"0".repeat(64)).unwrap();
        let plain = service().replacen("https", "http", 1);
        assert_eq!(
            page(&plain, &id, "x", "linux"),
            Err(Refused::NotAHomeService)
        );
        let with_path = format!("{}/home", service());
        assert_eq!(
            page(&with_path, &id, "x", "linux"),
            Err(Refused::NotAHomeService)
        );

        let good = page(&service(), &id, "x", "linux").unwrap();
        let s = service();
        assert!(check_page(good.as_str(), &[s.as_str()]).is_ok());
        let elsewhere = good.as_str().replacen("home.example", "evil.example", 1);
        assert_eq!(
            check_page(&elsewhere, &[s.as_str()]),
            Err(Refused::NotAHomeService)
        );
        let other_path = good.as_str().replacen("/home/pair#", "/home/code#", 1);
        assert_eq!(
            check_page(&other_path, &[s.as_str()]),
            Err(Refused::NotAHomeService)
        );
        assert_eq!(
            check_page(good.as_str(), &[]),
            Err(Refused::NotAHomeService)
        );
    }
}
