//! What the internet sees: the address, and the route the answer came
//! back through. Port of `nexthopd/net.py::parse_trace` (0.2.26).
//!
//! The answer comes from the trace path on the host the content check
//! already contacts, so no second destination and no geolocation service
//! learns the user's address. The fetch runs on the content check's
//! schedule, in the same worker, after the timed streams so it cannot
//! perturb them.
//!
//! Discipline, from the reference and kept exactly: every value is checked
//! against its own shape and everything else the body carries is discarded
//! unread. The address has to be one the standard library accepts, the
//! country two uppercase ASCII letters that are not Cloudflare's `XX` for
//! "unknown", the colo a short uppercase word. Without an address there is
//! no answer at all: the address is the point, the rest is decoration on
//! it. The body is bounded before it is split, so an oversized or endless
//! response costs one slice.
//!
//! The colo is Cloudflare's datacentre, not the user's location. It says
//! which edge answered. Present it as provenance, never as a place.
//!
//! Nothing may be *derived* from any of this: it is a label for a person
//! reading their own device's page. The sink decides on-net from the
//! source address it observed itself, because a client-claimed address
//! must never be able to move a device into a tenant's view.

use std::net::IpAddr;

use crate::wire::PublicAddr;

pub const TRACE_URL: &str = "https://speed.cloudflare.com/cdn-cgi/trace";
/// The body is read no further than this, and split no further than
/// `TRACE_MAX_LINES`. The real answer is ~300 bytes over ~15 lines.
pub const TRACE_MAX_BYTES: usize = 4096;
pub const TRACE_MAX_LINES: usize = 64;

/// `key=value` lines to an address, or `None` when the body is not a trace
/// or carries no address the standard library accepts.
pub fn parse_trace(text: &str) -> Option<PublicAddr> {
    let bounded = match text.char_indices().nth(TRACE_MAX_BYTES) {
        Some((i, _)) => &text[..i],
        None => text,
    };
    let mut out = PublicAddr {
        ip: String::new(),
        country: None,
        colo: None,
    };
    for line in bounded.lines().take(TRACE_MAX_LINES) {
        if let Some(v) = line.strip_prefix("ip=") {
            // A body that names an address we cannot parse is not a trace
            // we understand: the whole result goes, rather than the field.
            let addr: IpAddr = v.trim().parse().ok()?;
            out.ip = addr.to_string();
        } else if let Some(v) = line.strip_prefix("loc=") {
            let code = v.trim();
            if code.len() == 2 && code != "XX" && code.bytes().all(|b| b.is_ascii_uppercase()) {
                out.country = Some(code.to_string());
            }
        } else if let Some(v) = line.strip_prefix("colo=") {
            let edge = v.trim();
            if (2..=5).contains(&edge.len()) && edge.bytes().all(|b| b.is_ascii_uppercase()) {
                out.colo = Some(edge.to_string());
            }
        }
    }
    if out.ip.is_empty() { None } else { Some(out) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body recorded from the real endpoint, trimmed of nothing.
    const RECORDED: &str = "fl=123f45\nh=speed.cloudflare.com\nip=203.0.113.9\nts=1757300100.12\n\
visit_scheme=https\nuag=hopsense-agent/0.1.0\ncolo=BOM\nsliver=none\nhttp=http/2\n\
loc=IN\ntls=TLSv1.3\nsni=plaintext\nwarp=off\ngateway=off\nrbi=off\nkex=X25519\n";

    #[test]
    fn a_recorded_body_gives_the_three_fields_and_nothing_else() {
        let p = parse_trace(RECORDED).expect("an address is present");
        assert_eq!(p.ip, "203.0.113.9");
        assert_eq!(p.country.as_deref(), Some("IN"));
        assert_eq!(p.colo.as_deref(), Some("BOM"));
        // Everything else in that body — the TLS version, the user agent
        // it echoed back, the host — is discarded unread.
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(json, r#"{"ip":"203.0.113.9","country":"IN","colo":"BOM"}"#);
    }

    #[test]
    fn a_body_that_is_not_a_trace_is_no_answer() {
        // What a captive portal or a proxy answers with.
        assert!(parse_trace("<html><body>Please sign in</body></html>").is_none());
        assert!(parse_trace("").is_none());
        assert!(parse_trace("loc=IN\ncolo=BOM\n").is_none(), "no address");
    }

    #[test]
    fn a_malformed_address_discards_the_whole_result() {
        // Not the address field alone: a body that names something that is
        // not an address is not one we understand, so nothing from it is
        // passed on. The reference returns None here and so do we.
        for body in [
            "ip=not-an-address\nloc=IN\ncolo=BOM\n",
            "ip=203.0.113.9.9\nloc=IN\n",
            "ip=\nloc=IN\n",
            "ip=203.0.113.0/24\n",
            "ip=203.0.113.9:443\n",
        ] {
            assert!(parse_trace(body).is_none(), "{body:?}");
        }
    }

    #[test]
    fn the_decoration_is_dropped_on_its_own_when_it_fails_its_shape() {
        // A country or a colo that fails its check goes; the address stays.
        let p = parse_trace("ip=203.0.113.9\nloc=XX\ncolo=bom\n").unwrap();
        assert_eq!(p.ip, "203.0.113.9");
        assert_eq!(p.country, None, "XX is Cloudflare for 'unknown'");
        assert_eq!(p.colo, None, "lowercase is not a colo code");
        for bad in ["loc=INDIA", "loc=I", "loc=1N", "loc=in"] {
            let p = parse_trace(&format!("ip=203.0.113.9\n{bad}\n")).unwrap();
            assert_eq!(p.country, None, "{bad}");
        }
        for bad in ["colo=B", "colo=TOOLONG", "colo=BOM1", "colo=bom"] {
            let p = parse_trace(&format!("ip=203.0.113.9\n{bad}\n")).unwrap();
            assert_eq!(p.colo, None, "{bad}");
        }
    }

    #[test]
    fn v6_is_normalised_by_the_standard_library() {
        let p = parse_trace("ip=2001:0DB8:0000::1\nloc=DE\ncolo=FRA\n").unwrap();
        assert_eq!(p.ip, "2001:db8::1", "the parsed form, not the wire's");
        assert_eq!(p.country.as_deref(), Some("DE"));
    }

    #[test]
    fn an_endless_body_costs_one_slice() {
        // A middlebox that answers with a stream: bounded before it is
        // split, and the address past the bound is never read.
        let mut body = "colo=BOM\n".repeat(50_000);
        body.push_str("ip=203.0.113.9\n");
        assert!(parse_trace(&body).is_none(), "past the bound is not read");
        // And the line count bounds a body of short lines within it.
        let short = format!("{}ip=203.0.113.9\n", "x\n".repeat(TRACE_MAX_LINES));
        assert!(parse_trace(&short).is_none());
        // A body that puts the address first is read whatever follows it.
        let first = format!("ip=203.0.113.9\n{}", "x\n".repeat(50_000));
        assert_eq!(parse_trace(&first).unwrap().ip, "203.0.113.9");
    }

    #[test]
    fn the_bound_never_splits_a_character() {
        // A body of multi-byte characters must not panic on the slice.
        let body = "\u{4e2d}".repeat(TRACE_MAX_BYTES * 2);
        assert!(parse_trace(&body).is_none());
    }

    #[test]
    fn crlf_bodies_parse_the_same() {
        let p = parse_trace(&RECORDED.replace('\n', "\r\n")).unwrap();
        assert_eq!(p.ip, "203.0.113.9");
        assert_eq!(p.country.as_deref(), Some("IN"));
        assert_eq!(p.colo.as_deref(), Some("BOM"));
    }
}
