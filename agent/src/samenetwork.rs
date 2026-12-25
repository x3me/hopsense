//! Is a router that answers with a new hardware address still this network?
//!
//! A network's fingerprint hashes the gateway's MAC, and a roam keeps it:
//! the router stays the router. But the MAC is only what last answered for
//! the router's address, and a mesh node can answer too. A Mac on one home
//! network logged "Joined a different network" eight times in a morning,
//! six of them in 47 s, each reading gone again within five seconds.
//!
//! The network's name would settle it and is never read: it is
//! location-gated on every desktop platform. So a new MAC on an unchanged
//! router address and interface is first held for [`HOLD_S`], which ends
//! every flicker, and one that stays is judged by the public address: the
//! same line behind the same router address is the same network, and the
//! MAC is remembered as one of its own ([`Aliases`]). Only the fingerprint
//! is kept, never the MAC.

use std::collections::HashMap;

use hopsense_core::wire::PublicAddr;
use serde::{Deserialize, Serialize};

/// How long a new MAC must stay before it is asked about. Every reading in
/// the morning above was gone within five seconds.
pub const HOLD_S: f64 = 10.0;
/// A home has a handful of nodes. Past this the oldest goes, and a node
/// forgotten is only asked about again.
pub const MAX_ALIASES: usize = 64;
/// Resolving follows at most this many links. Joining two networks can
/// leave a chain, and a stored list is not trusted to end.
const MAX_HOPS: usize = 8;

/// Fingerprints that turned out to be another fingerprint's network, oldest
/// first.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Aliases {
    links: Vec<(String, String)>,
    #[serde(skip)]
    index: HashMap<String, String>,
}

impl Aliases {
    /// A stored list, or none when it does not read: a node then costs one
    /// more check, which is all it costs.
    pub fn parse(stored: &str) -> Aliases {
        let mut aliases: Aliases = serde_json::from_str(stored).unwrap_or_default();
        aliases.reindex();
        aliases
    }

    pub fn to_stored(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    fn reindex(&mut self) {
        self.index = self.links.iter().cloned().collect();
    }

    /// The network this fingerprint belongs to, itself when it is its own.
    pub fn resolve<'a>(&'a self, fingerprint: &'a str) -> &'a str {
        let mut at = fingerprint;
        for _ in 0..MAX_HOPS {
            match self.index.get(at) {
                Some(next) => at = next,
                None => break,
            }
        }
        at
    }

    /// `from` is `to`'s network from now on.
    pub fn add(&mut self, from: &str, to: &str) {
        if from == to {
            return;
        }
        self.links.retain(|(f, _)| f != from);
        self.links.push((from.to_string(), to.to_string()));
        if self.links.len() > MAX_ALIASES {
            self.links.remove(0);
        }
        self.reindex();
    }
}

/// Whether two public addresses are one line. An IPv4 address must match
/// whole: two neighbours can share a block. An IPv6 address matches on its
/// /64, because the machine's own half rotates. Addresses of two families
/// say nothing, and neither does one that does not parse.
pub fn same_line(a: &PublicAddr, b: &PublicAddr) -> Option<bool> {
    use std::net::IpAddr::{V4, V6};
    match (a.ip.parse().ok()?, b.ip.parse().ok()?) {
        (V4(a), V4(b)) => Some(a == b),
        (V6(a), V6(b)) => Some(a.segments()[..4] == b.segments()[..4]),
        _ => None,
    }
}

/// What to do about a held MAC on this tick.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// Nothing yet.
    Wait,
    /// Run the reachability check.
    Ask,
    /// The same network: the address the check proved is still its own.
    Same(PublicAddr),
    /// Another network, with the address the check proved on it if it did.
    Moved(Option<PublicAddr>),
}

/// What the rest of the agent knows when a held MAC is looked at.
#[derive(Clone, Copy, Debug)]
pub struct Evidence<'a> {
    /// The address last proved on the network the machine was on.
    pub before: Option<&'a PublicAddr>,
    /// The check's traffic leaves through a tunnel, so the address it
    /// proves is the tunnel's and says nothing about this line.
    pub tunnelled: bool,
    /// A sign-in page stands between this machine and the internet.
    pub sign_in_page: bool,
}

/// A new MAC on the route the machine was already on.
#[derive(Clone, Debug, PartialEq)]
pub struct Hold {
    /// The fingerprint it hashes to.
    pub candidate: String,
    since: f64,
    asked: bool,
    answer: Option<PublicAddr>,
}

impl Hold {
    pub fn new(candidate: String, now: f64) -> Hold {
        Hold {
            candidate,
            since: now,
            asked: false,
            answer: None,
        }
    }

    /// Whether the reachability check was run for this MAC.
    pub fn asked(&self) -> bool {
        self.asked
    }

    /// A public address arrived. Only the check asked for here describes
    /// the candidate: one from before it may be the old network's, and
    /// comparing that with itself would call any move the same network.
    pub fn heard(&mut self, addr: PublicAddr) {
        if self.asked {
            self.answer = Some(addr);
        }
    }

    pub fn step(&mut self, now: f64, evidence: Evidence<'_>) -> Step {
        if now - self.since < HOLD_S {
            return Step::Wait;
        }
        // Nothing to compare with: today's answer, a different network.
        let Some(before) = evidence.before.filter(|_| !evidence.tunnelled) else {
            return Step::Moved(None);
        };
        if !self.asked {
            self.asked = true;
            return Step::Ask;
        }
        if evidence.sign_in_page {
            return Step::Moved(None);
        }
        // Not answered is not moved: the check retries by itself.
        let Some(addr) = self.answer.take() else {
            return Step::Wait;
        };
        match same_line(before, &addr) {
            Some(true) => Step::Same(addr),
            _ => Step::Moved(Some(addr)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(ip: &str) -> PublicAddr {
        PublicAddr {
            ip: ip.into(),
            country: None,
            colo: None,
        }
    }

    fn with<'a>(before: Option<&'a PublicAddr>) -> Evidence<'a> {
        Evidence {
            before,
            tunnelled: false,
            sign_in_page: false,
        }
    }

    #[test]
    fn an_address_is_one_line_whole_on_ipv4_and_by_its_64_on_ipv6() {
        let same = |a, b| same_line(&addr(a), &addr(b));
        assert_eq!(same("203.0.113.9", "203.0.113.9"), Some(true));
        assert_eq!(same("203.0.113.9", "203.0.113.10"), Some(false));
        assert_eq!(same("2001:db8:1:2::a", "2001:db8:1:2::b"), Some(true));
        assert_eq!(same("2001:db8:1:2::a", "2001:db8:1:3::a"), Some(false));
        assert_eq!(same("203.0.113.9", "2001:db8::1"), None);
        assert_eq!(same("not an address", "203.0.113.9"), None);
    }

    #[test]
    fn a_new_mac_is_not_asked_about_before_the_hold_ends() {
        let before = addr("203.0.113.9");
        let mut hold = Hold::new("b".into(), 100.0);
        assert_eq!(hold.step(109.9, with(Some(&before))), Step::Wait);
        assert_eq!(hold.step(110.0, with(Some(&before))), Step::Ask);
    }

    #[test]
    fn the_same_address_is_the_same_network_and_another_is_a_move() {
        let before = addr("203.0.113.9");
        let mut hold = Hold::new("b".into(), 100.0);
        assert_eq!(hold.step(110.0, with(Some(&before))), Step::Ask);
        hold.heard(before.clone());
        assert_eq!(
            hold.step(111.0, with(Some(&before))),
            Step::Same(before.clone())
        );

        let elsewhere = addr("198.51.100.7");
        let mut hold = Hold::new("b".into(), 100.0);
        assert_eq!(hold.step(110.0, with(Some(&before))), Step::Ask);
        hold.heard(elsewhere.clone());
        assert_eq!(
            hold.step(111.0, with(Some(&before))),
            Step::Moved(Some(elsewhere))
        );
    }

    #[test]
    fn a_check_that_has_not_answered_changes_nothing() {
        let before = addr("203.0.113.9");
        let mut hold = Hold::new("b".into(), 100.0);
        assert_eq!(hold.step(110.0, with(Some(&before))), Step::Ask);
        for t in [111.0, 500.0, 5000.0] {
            assert_eq!(hold.step(t, with(Some(&before))), Step::Wait);
        }
    }

    /// An hourly check answering inside the hold may have left before the
    /// MAC changed, and on a real move it would prove the old network to
    /// itself.
    #[test]
    fn an_address_from_before_the_question_is_no_answer() {
        let before = addr("203.0.113.9");
        let mut hold = Hold::new("b".into(), 100.0);
        hold.heard(before.clone());
        assert_eq!(hold.step(110.0, with(Some(&before))), Step::Ask);
        assert_eq!(hold.step(111.0, with(Some(&before))), Step::Wait);
    }

    #[test]
    fn with_nothing_to_compare_it_is_a_different_network_as_it_always_was() {
        let mut hold = Hold::new("b".into(), 100.0);
        assert_eq!(hold.step(110.0, with(None)), Step::Moved(None));

        let before = addr("203.0.113.9");
        let mut hold = Hold::new("b".into(), 100.0);
        let tunnelled = Evidence {
            tunnelled: true,
            ..with(Some(&before))
        };
        assert_eq!(hold.step(110.0, tunnelled), Step::Moved(None));
    }

    #[test]
    fn addresses_of_two_families_are_a_different_network() {
        let before = addr("203.0.113.9");
        let answer = addr("2001:db8::1");
        let mut hold = Hold::new("b".into(), 100.0);
        assert_eq!(hold.step(110.0, with(Some(&before))), Step::Ask);
        hold.heard(answer.clone());
        assert_eq!(
            hold.step(111.0, with(Some(&before))),
            Step::Moved(Some(answer))
        );
    }

    #[test]
    fn a_sign_in_page_is_another_network_without_an_address() {
        let before = addr("203.0.113.9");
        let mut hold = Hold::new("b".into(), 100.0);
        assert_eq!(hold.step(110.0, with(Some(&before))), Step::Ask);
        let portal = Evidence {
            sign_in_page: true,
            ..with(Some(&before))
        };
        assert_eq!(hold.step(140.0, portal), Step::Moved(None));
    }

    #[test]
    fn aliases_resolve_through_a_join_and_survive_being_stored() {
        let mut a = Aliases::default();
        a.add("node", "router");
        a.add("router", "other");
        assert_eq!(a.resolve("node"), "other");
        assert_eq!(a.resolve("router"), "other");
        assert_eq!(a.resolve("stranger"), "stranger");
        let back = Aliases::parse(&a.to_stored());
        assert_eq!(back.resolve("node"), "other");
        assert_eq!(Aliases::parse("not json").resolve("node"), "node");
    }

    #[test]
    fn a_stored_loop_ends_and_the_list_stays_bounded() {
        let looped = Aliases::parse(r#"[["a","b"],["b","a"]]"#);
        let _ = looped.resolve("a");

        let mut a = Aliases::default();
        a.add("same", "same");
        assert_eq!(a.to_stored(), "[]");
        for i in 0..MAX_ALIASES + 5 {
            a.add(&format!("n{i}"), "router");
        }
        assert_eq!(a.resolve("n0"), "n0", "the oldest went");
        assert_eq!(a.resolve(&format!("n{}", MAX_ALIASES + 4)), "router");
        assert_eq!(
            serde_json::from_str::<Vec<(String, String)>>(&a.to_stored())
                .unwrap()
                .len(),
            MAX_ALIASES
        );
    }
}
