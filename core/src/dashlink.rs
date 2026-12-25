//! A device's dashboard link, replaced (`spec/protocol-v1.md`, "A replaced
//! dashboard link").
//!
//! The link (`<sink>/d/<token>`) opens the device's page. When the sink
//! replaces it (an operator asked, or the machine moved to another
//! subscriber), the old link stops at once and every upload answer says
//! `dashboard_link: "renew"` until the agent sends the hash of a token it
//! minted itself; the answer to an upload carrying the hash of the
//! device's link says `"registered"`, and only then is the new link kept.
//! The token travels only inside the link the person opens; the sink keeps
//! the hash, as it has kept every link since enrolment.
//! `spec/conformance/dashboard-link.json` pins the recipe to the sink's.

use rand::RngCore;
use sha2::{Digest, Sha256};

/// The answer's `dashboard_link` while the sink asks for a new link.
pub const RENEW: &str = "renew";

/// The answer's `dashboard_link` when the hash the upload carried is the
/// device's link: taken by this upload, or by one whose answer was lost.
pub const REGISTERED: &str = "registered";

/// What the sink prefixes a token with before hashing it.
pub const HASH_PREFIX: &str = "hopsense-dashboard-v1:";

/// A token's length in the link: sixteen random bytes in lowercase hex,
/// as the sink minted the first one at enrolment.
pub const TOKEN_LEN: usize = 32;

/// A fresh token for a new link.
pub fn mint() -> String {
    let mut raw = [0u8; TOKEN_LEN / 2];
    rand::rngs::OsRng.fill_bytes(&mut raw);
    hex::encode(raw)
}

/// The hash the agent sends for `token`, in lowercase hex: the sink looks
/// the link up by it.
pub fn hash(token: &str) -> String {
    let mut h = Sha256::new();
    h.update(HASH_PREFIX.as_bytes());
    h.update(token.as_bytes());
    hex::encode(h.finalize())
}

/// The link for `token` on the sink at `base` (an origin, or the part of a
/// stored link before its `/d/`).
pub fn link(base: &str, token: &str) -> String {
    format!("{}/d/{token}", base.trim_end_matches('/'))
}

/// What a stored link's token is served under: everything before its last
/// `/d/`, or `None` for a value that is not a link.
pub fn base_of(link: &str) -> Option<&str> {
    link.rfind("/d/")
        .map(|i| &link[..i])
        .filter(|b| !b.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minted_token_is_a_link_token() {
        let a = mint();
        let b = mint();
        assert_eq!(a.len(), TOKEN_LEN);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(a, b, "two mints, one token");
    }

    #[test]
    fn a_link_is_its_base_and_its_token() {
        let l = link("https://sink.example/", "0123456789abcdef0123456789abcdef");
        assert_eq!(l, "https://sink.example/d/0123456789abcdef0123456789abcdef");
        assert_eq!(base_of(&l), Some("https://sink.example"));
        assert_eq!(
            base_of("https://sink.example/hs/d/x"),
            Some("https://sink.example/hs")
        );
        assert_eq!(base_of("https://sink.example/other"), None);
        assert_eq!(base_of("/d/x"), None);
    }
}
