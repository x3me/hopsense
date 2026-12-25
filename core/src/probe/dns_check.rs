//! Which DNS server fails (2026-11-04, `design/dns.md`,
//! *Which DNS server*).
//!
//! While fresh names stop resolving and both legs answer (`dns-failing`,
//! [`super::dns::FailWatch`]), the agent asks the resolvers this machine is
//! configured with, and two public ones, the same kind of question
//! directly: a fresh label under the `dns` instrument's zone, one each, so
//! no answer comes from a cache. What they answer says whose server is
//! down, where before the tray only said that names fail. A VPN that set a
//! resolver nothing could reach read "Name lookups failing" and no more
//! (a test laptop, 2026-11-04: 10.10.8.1, unreachable even
//! through the VPN).
//!
//! What counts as an answer is our zone's own: `RCODE` 0 and a first `A`
//! record in the documentation range the zone publishes
//! ([`super::dns::answer_is_ours`]). Anything else that comes back — an
//! error code, no record, another address (a sign-in page's DNS answering
//! every name with its own) — is a resolver that answered without
//! resolving. A query that could not leave the machine (no route for its
//! address family) asked nothing and is left out.
//!
//! The rule ([`diagnose`]) says something only where the answers settle
//! it: a configured resolver that answers directly means the failure is
//! not that server's, and public servers that answer with an error (our
//! zone's own servers down, say) settle nothing. Public servers are named
//! only in the panel's (i), never in a headline
//! (decided 2026-11-04).

use std::net::{IpAddr, SocketAddr};
use std::sync::OnceLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::dns::{answer_is_ours, label, query_name};
use super::dns_common::{Exchange, build_query, parse_answer};
use crate::vpn::Egress;

/// The public resolvers asked beside this machine's: two operators, so one
/// operator's own outage cannot read as every public server failing.
/// Declared in `EGRESS.md`.
pub const PUBLIC: [&str; 2] = ["1.1.1.1", "8.8.8.8"];

/// Each question's deadline, as `dns-common`'s.
pub const CHECK_TIMEOUT_S: f64 = 2.0;

/// How often the check repeats while names keep failing: a VPN brought
/// down or a resolver set by hand changes the answer within a minute.
pub const CHECK_EVERY_S: f64 = 60.0;

/// At most this many of the machine's resolvers are asked, in the order
/// the system lists them.
pub const MAX_CONFIGURED: usize = 3;

const DNS_PORT: u16 = 53;

/// The public resolvers, parsed.
pub fn public() -> Vec<IpAddr> {
    PUBLIC.iter().filter_map(|a| a.parse().ok()).collect()
}

// ------------------------------------------------------------ one question

/// What one direct question to one resolver got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// Our zone's answer.
    Answered,
    /// A datagram that is not our zone's answer: an error code, no record,
    /// another address, a different question.
    Failed,
    /// Nothing by the deadline.
    Silent,
    /// The query never left this machine.
    NotSent,
}

/// Classify one exchange for the query `id` about `name`.
pub fn reply_of(wire: Exchange, id: u16, name: &str) -> Reply {
    match wire {
        Err(_) => Reply::NotSent,
        Ok(None) => Reply::Silent,
        Ok(Some(bytes)) => match parse_answer(&bytes, id, name) {
            Ok(a) if a.addr.is_some_and(|v4| answer_is_ours(&[IpAddr::V4(v4)])) => Reply::Answered,
            _ => Reply::Failed,
        },
    }
}

/// Ask `resolver` for `name`, once.
pub fn ask(
    resolver: IpAddr,
    name: &str,
    timeout: Duration,
    exchange: &impl Fn(SocketAddr, &[u8], Duration) -> Exchange,
) -> Reply {
    let id: u16 = rand::random();
    let query = build_query(id, name);
    reply_of(
        exchange(SocketAddr::new(resolver, DNS_PORT), &query, timeout),
        id,
        name,
    )
}

/// One resolver asked.
#[derive(Debug, Clone, PartialEq)]
pub struct Asked {
    pub resolver: IpAddr,
    pub reply: Reply,
    /// The route the question to a configured resolver left by
    /// (`platform::egress`), so the daemon can tell a VPN's server from the
    /// router's; none for a public one, or when the route was not read.
    pub egress: Option<Egress>,
}

/// One check: every resolver asked once.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Check {
    pub configured: Vec<Asked>,
    pub public: Vec<Asked>,
}

/// Ask the first [`MAX_CONFIGURED`] of `configured` and the [`public`]
/// resolvers at once, each its own fresh name under `zone`, and read the
/// route to each configured one with `egress`. Takes as long as the
/// slowest question, at most [`CHECK_TIMEOUT_S`] and a little.
pub fn check(
    zone: &str,
    configured: &[IpAddr],
    exchange: &(impl Fn(SocketAddr, &[u8], Duration) -> Exchange + Sync),
    egress: &(impl Fn(IpAddr) -> Option<Egress> + Sync),
) -> Check {
    let timeout = Duration::from_secs_f64(CHECK_TIMEOUT_S);
    let mut mine: Vec<IpAddr> = Vec::new();
    for ip in configured {
        if !mine.contains(ip) && mine.len() < MAX_CONFIGURED {
            mine.push(*ip);
        }
    }
    let theirs = public();
    std::thread::scope(|s| {
        let asking =
            |ip: IpAddr| s.spawn(move || ask(ip, &query_name(&label(), zone), timeout, exchange));
        let mine_h: Vec<_> = mine.iter().map(|ip| (*ip, asking(*ip))).collect();
        let theirs_h: Vec<_> = theirs.iter().map(|ip| (*ip, asking(*ip))).collect();
        // A question whose thread died asked nothing we can read.
        Check {
            configured: mine_h
                .into_iter()
                .map(|(ip, h)| Asked {
                    resolver: ip,
                    reply: h.join().unwrap_or(Reply::NotSent),
                    egress: egress(ip),
                })
                .collect(),
            public: theirs_h
                .into_iter()
                .map(|(ip, h)| Asked {
                    resolver: ip,
                    reply: h.join().unwrap_or(Reply::NotSent),
                    egress: None,
                })
                .collect(),
        }
    })
}

// --------------------------------------------------------------- the rule

/// What is wrong with names, as far as the check settles it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Cause {
    /// This machine's DNS server does not answer, and a public one does.
    Silent,
    /// This machine's DNS server answers without resolving (an error, or
    /// nothing), and a public one resolves.
    Refused,
    /// Nothing answers: this machine's server and both public ones are
    /// silent while the router and the internet answer.
    Blocked,
}

/// Whose server it is, as this machine can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Whose {
    /// Reached through a tunnel that is not the physical default route.
    Vpn,
    /// The router's own address.
    Router,
    /// Anything else: an address on the network, the provider's, one set
    /// by hand. Not named further, because this machine cannot tell which.
    Server,
}

/// Whose server `resolver` is: the tunnel decides first, then the router.
pub fn whose(resolver: IpAddr, gateway: Option<IpAddr>, through_tunnel: bool) -> Whose {
    if through_tunnel {
        Whose::Vpn
    } else if gateway == Some(resolver) {
        Whose::Router
    } else {
        Whose::Server
    }
}

/// The cause, the configured resolver it is about, and the public
/// resolvers it rests on (those that answered, or for [`Cause::Blocked`]
/// those that were silent); `None` where the answers settle nothing.
pub fn diagnose(check: &Check) -> Option<(Cause, IpAddr, Vec<IpAddr>)> {
    let mine: Vec<&Asked> = check
        .configured
        .iter()
        .filter(|a| a.reply != Reply::NotSent)
        .collect();
    if mine.is_empty() || mine.iter().any(|a| a.reply == Reply::Answered) {
        return None;
    }
    let answered: Vec<IpAddr> = check
        .public
        .iter()
        .filter(|a| a.reply == Reply::Answered)
        .map(|a| a.resolver)
        .collect();
    if !answered.is_empty() {
        return Some(match mine.iter().find(|a| a.reply == Reply::Failed) {
            Some(failed) => (Cause::Refused, failed.resolver, answered),
            None => (Cause::Silent, mine[0].resolver, answered),
        });
    }
    let all_silent = |v: &[Asked]| !v.is_empty() && v.iter().all(|a| a.reply == Reply::Silent);
    if all_silent(&check.public) && mine.iter().all(|a| a.reply == Reply::Silent) {
        let asked = check.public.iter().map(|a| a.resolver).collect();
        return Some((Cause::Blocked, mine[0].resolver, asked));
    }
    None
}

/// What the check found, as the tray, the panel and the event carry it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub cause: Cause,
    pub whose: Whose,
    /// The configured resolver it is about.
    pub resolver: IpAddr,
    /// The public resolvers that answered ([`Cause::Silent`],
    /// [`Cause::Refused`]) or that were asked and silent
    /// ([`Cause::Blocked`]).
    pub public: Vec<IpAddr>,
    /// The tunnel interface the resolver is reached through, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel: Option<String>,
    /// When the check that found it ran.
    pub at: f64,
}

/// The finding for `check`, if it settles one. `tunnel_of` names the tunnel
/// interface a configured resolver's route goes through
/// (`vpn::through_tunnel` against the physical default route), or `None`.
pub fn finding(
    check: &Check,
    gateway: Option<IpAddr>,
    tunnel_of: impl Fn(&Asked) -> Option<String>,
    at: f64,
) -> Option<Finding> {
    let (cause, resolver, public) = diagnose(check)?;
    let tunnel = check
        .configured
        .iter()
        .find(|a| a.resolver == resolver)
        .and_then(&tunnel_of);
    Some(Finding {
        cause,
        whose: whose(resolver, gateway, tunnel.is_some()),
        resolver,
        public,
        tunnel,
        at,
    })
}

// -------------------------------------------------------------- the words

/// verdict.json's `lookups.causes` (1.20.0).
#[derive(Debug, Deserialize)]
pub struct CauseWords {
    pub whose: ByWhose,
    pub whose_short: ByWhose,
    pub sentence: ByCause,
    pub short: ByCause,
    pub notice: ByCause,
    pub alert: ByCause,
    pub tip: Tips,
    pub event: Events,
}

#[derive(Debug, Deserialize)]
pub struct ByWhose {
    pub vpn: String,
    pub router: String,
    pub server: String,
}

impl ByWhose {
    fn of(&self, w: Whose) -> &str {
        match w {
            Whose::Vpn => &self.vpn,
            Whose::Router => &self.router,
            Whose::Server => &self.server,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ByCause {
    pub silent: String,
    pub refused: String,
    pub blocked: String,
}

impl ByCause {
    fn of(&self, c: Cause) -> &str {
        match c {
            Cause::Silent => &self.silent,
            Cause::Refused => &self.refused,
            Cause::Blocked => &self.blocked,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct Tips {
    pub public: String,
    pub blocked: String,
    pub tunnel: String,
}

/// The event's detail at close: a closed set, so a sink can show it as its
/// own words (`sink/internal/api/ribbon.go`); no address in any of them.
#[derive(Debug, Deserialize)]
pub struct Events {
    pub silent_vpn: String,
    pub silent_router: String,
    pub silent_server: String,
    pub refused_vpn: String,
    pub refused_router: String,
    pub refused_server: String,
    pub blocked: String,
}

impl Events {
    /// Every form, for the sink's list and its test.
    pub fn all(&self) -> [&str; 7] {
        [
            &self.silent_vpn,
            &self.silent_router,
            &self.silent_server,
            &self.refused_vpn,
            &self.refused_router,
            &self.refused_server,
            &self.blocked,
        ]
    }
}

/// The words, read once from `spec/verdict.json`.
pub fn words() -> &'static CauseWords {
    #[derive(Deserialize)]
    struct Lookups {
        causes: CauseWords,
    }
    #[derive(Deserialize)]
    struct Spec {
        lookups: Lookups,
    }
    static WORDS: OnceLock<CauseWords> = OnceLock::new();
    WORDS.get_or_init(|| {
        serde_json::from_str::<Spec>(include_str!("../../../spec/verdict.json"))
            .expect("spec/verdict.json parses")
            .lookups
            .causes
    })
}

fn list(ips: &[IpAddr]) -> String {
    ips.iter()
        .map(IpAddr::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

impl Finding {
    /// The tray's tooltip and the panel's headline.
    pub fn sentence(&self) -> String {
        let w = words();
        w.sentence
            .of(self.cause)
            .replace("{whose}", w.whose.of(self.whose))
    }

    /// The tray menu's line.
    pub fn short(&self) -> String {
        let w = words();
        w.short
            .of(self.cause)
            .replace("{whose}", w.whose_short.of(self.whose))
    }

    /// The panel's note under the path; `elapsed` is how long names have
    /// failed, in the panel's words ("3 min").
    pub fn notice(&self, elapsed: &str) -> String {
        let w = words();
        w.notice
            .of(self.cause)
            .replace("{whose}", w.whose.of(self.whose))
            .replace("{resolver}", &self.resolver.to_string())
            .replace("{elapsed}", elapsed)
    }

    /// The lines behind the note's (i): the public resolvers, which no
    /// headline names, and the tunnel the server is reached through.
    pub fn tip(&self) -> Vec<String> {
        let w = words();
        let mut out = Vec::new();
        if !self.public.is_empty() {
            let form = match self.cause {
                Cause::Blocked => &w.tip.blocked,
                _ => &w.tip.public,
            };
            out.push(form.replace("{list}", &list(&self.public)));
        }
        if let Some(iface) = &self.tunnel {
            out.push(
                w.tip
                    .tunnel
                    .replace("{resolver}", &self.resolver.to_string())
                    .replace("{iface}", iface),
            );
        }
        out
    }

    /// The notification's body: one of a few sentences, made once, so a
    /// notification can hold it as long as the process lives.
    pub fn alert(&self) -> &'static str {
        static ALERTS: OnceLock<Vec<((Cause, Whose), String)>> = OnceLock::new();
        let table = ALERTS.get_or_init(|| {
            let w = words();
            let mut out = Vec::new();
            for cause in [Cause::Silent, Cause::Refused, Cause::Blocked] {
                for whose in [Whose::Vpn, Whose::Router, Whose::Server] {
                    let body = w.alert.of(cause).replace("{whose}", w.whose.of(whose));
                    out.push(((cause, whose), body));
                }
            }
            out
        });
        table
            .iter()
            .find(|(k, _)| *k == (self.cause, self.whose))
            .map_or("", |(_, body)| body.as_str())
    }

    /// The `dns-failing` event's detail at close.
    pub fn event(&self) -> String {
        let e = &words().event;
        match (self.cause, self.whose) {
            (Cause::Silent, Whose::Vpn) => &e.silent_vpn,
            (Cause::Silent, Whose::Router) => &e.silent_router,
            (Cause::Silent, Whose::Server) => &e.silent_server,
            (Cause::Refused, Whose::Vpn) => &e.refused_vpn,
            (Cause::Refused, Whose::Router) => &e.refused_router,
            (Cause::Refused, Whose::Server) => &e.refused_server,
            (Cause::Blocked, _) => &e.blocked,
        }
        .clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vpn::TunnelType;
    use std::io;
    use std::net::Ipv4Addr;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    /// The answer a resolver sends to `query`: the question echoed, `rcode`,
    /// and when it is 0 one `A` record with `addr`.
    fn answer(query: &[u8], rcode: u8, addr: Option<Ipv4Addr>) -> Vec<u8> {
        let mut a = query.to_vec();
        a[2] = 0x81;
        a[3] = 0x80 | rcode;
        if let Some(addr) = addr {
            a[7] = 1;
            a.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
            a.extend_from_slice(&addr.octets());
        }
        a
    }

    const OURS: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 7);

    fn asked(resolver: &str, reply: Reply) -> Asked {
        Asked {
            resolver: ip(resolver),
            reply,
            egress: None,
        }
    }

    fn public_all(reply: Reply) -> Vec<Asked> {
        public()
            .into_iter()
            .map(|r| Asked {
                resolver: r,
                reply,
                egress: None,
            })
            .collect()
    }

    #[test]
    fn the_public_resolvers_are_two_operators() {
        assert_eq!(public(), vec![ip("1.1.1.1"), ip("8.8.8.8")]);
    }

    #[test]
    fn only_our_zones_answer_counts() {
        let name = "0123456789abcdef.dns.hopsense.example";
        let q = build_query(7, name);
        assert_eq!(
            reply_of(Ok(Some(answer(&q, 0, Some(OURS)))), 7, name),
            Reply::Answered
        );
        // A sign-in page's DNS answers every name with its own address.
        let theirs = Ipv4Addr::new(10, 0, 0, 1);
        assert_eq!(
            reply_of(Ok(Some(answer(&q, 0, Some(theirs)))), 7, name),
            Reply::Failed
        );
        assert_eq!(
            reply_of(Ok(Some(answer(&q, 2, None))), 7, name),
            Reply::Failed,
            "SERVFAIL"
        );
        assert_eq!(
            reply_of(Ok(Some(answer(&q, 5, None))), 7, name),
            Reply::Failed,
            "REFUSED"
        );
        assert_eq!(
            reply_of(Ok(Some(answer(&q, 0, None))), 7, name),
            Reply::Failed,
            "no record"
        );
        assert_eq!(
            reply_of(Ok(Some(answer(&q, 0, Some(OURS)))), 8, name),
            Reply::Failed,
            "another id"
        );
        assert_eq!(reply_of(Ok(None), 7, name), Reply::Silent);
        let unreachable = io::Error::other("Network is unreachable");
        assert_eq!(reply_of(Err(unreachable), 7, name), Reply::NotSent);
    }

    #[test]
    fn a_server_that_does_not_answer_while_public_ones_do_is_silent() {
        let c = Check {
            configured: vec![asked("10.10.8.1", Reply::Silent)],
            public: public_all(Reply::Answered),
        };
        assert_eq!(
            diagnose(&c),
            Some((Cause::Silent, ip("10.10.8.1"), public()))
        );
    }

    #[test]
    fn a_server_that_answers_without_resolving_is_refused() {
        let c = Check {
            configured: vec![
                asked("192.168.1.1", Reply::Silent),
                asked("192.168.1.2", Reply::Failed),
            ],
            public: vec![
                asked("1.1.1.1", Reply::Silent),
                asked("8.8.8.8", Reply::Answered),
            ],
        };
        assert_eq!(
            diagnose(&c),
            Some((Cause::Refused, ip("192.168.1.2"), vec![ip("8.8.8.8")])),
            "the one that answered is the one named; only the public server that answered is"
        );
    }

    #[test]
    fn nothing_answering_anywhere_is_blocked() {
        let c = Check {
            configured: vec![asked("10.10.8.1", Reply::Silent)],
            public: public_all(Reply::Silent),
        };
        assert_eq!(
            diagnose(&c),
            Some((Cause::Blocked, ip("10.10.8.1"), public()))
        );
    }

    #[test]
    fn what_settles_nothing_says_nothing() {
        // The configured server answers directly: the failure is not its.
        let answers = Check {
            configured: vec![
                asked("10.0.0.1", Reply::Silent),
                asked("10.0.0.2", Reply::Answered),
            ],
            public: public_all(Reply::Answered),
        };
        assert_eq!(diagnose(&answers), None);
        // Public servers answering with an error: our zone's own servers
        // may be down, which says nothing about this machine's.
        let zone_down = Check {
            configured: vec![asked("10.0.0.1", Reply::Failed)],
            public: public_all(Reply::Failed),
        };
        assert_eq!(diagnose(&zone_down), None);
        let mixed = Check {
            configured: vec![asked("10.0.0.1", Reply::Silent)],
            public: vec![
                asked("1.1.1.1", Reply::Silent),
                asked("8.8.8.8", Reply::Failed),
            ],
        };
        assert_eq!(diagnose(&mixed), None);
        // No configured server, or none the question could leave for.
        let none = Check {
            configured: vec![],
            public: public_all(Reply::Answered),
        };
        assert_eq!(diagnose(&none), None);
        let unsent = Check {
            configured: vec![asked("fd00::1", Reply::NotSent)],
            public: public_all(Reply::Answered),
        };
        assert_eq!(diagnose(&unsent), None);
        // Public servers this machine could not send to (no IPv4 route) do
        // not make the network blocked.
        let v6_only = Check {
            configured: vec![asked("fd00::1", Reply::Silent)],
            public: public_all(Reply::NotSent),
        };
        assert_eq!(diagnose(&v6_only), None);
        let one_unsent = Check {
            configured: vec![asked("10.0.0.1", Reply::Silent)],
            public: vec![
                asked("1.1.1.1", Reply::Silent),
                asked("8.8.8.8", Reply::NotSent),
            ],
        };
        assert_eq!(diagnose(&one_unsent), None);
    }

    #[test]
    fn a_tunnel_decides_whose_first_then_the_router() {
        let gw = Some(ip("192.168.1.1"));
        assert_eq!(whose(ip("10.10.8.1"), gw, true), Whose::Vpn);
        assert_eq!(whose(ip("192.168.1.1"), gw, true), Whose::Vpn);
        assert_eq!(whose(ip("192.168.1.1"), gw, false), Whose::Router);
        assert_eq!(whose(ip("10.10.8.1"), gw, false), Whose::Server);
        assert_eq!(whose(ip("10.10.8.1"), None, false), Whose::Server);
    }

    fn egress(iface: &str) -> Egress {
        Egress {
            iface: iface.into(),
            index: 9,
            gateway: None,
            tunnel: Some(TunnelType::Wireguard),
        }
    }

    #[test]
    fn the_finding_carries_the_tunnel_it_was_reached_through() {
        let mut vpn = asked("10.10.8.1", Reply::Silent);
        vpn.egress = Some(egress("utun4"));
        let c = Check {
            configured: vec![vpn],
            public: public_all(Reply::Answered),
        };
        let f = finding(
            &c,
            Some(ip("192.168.1.1")),
            |a| a.egress.as_ref().map(|e| e.iface.clone()),
            100.0,
        )
        .unwrap();
        assert_eq!(f.whose, Whose::Vpn);
        assert_eq!(f.tunnel.as_deref(), Some("utun4"));
        assert_eq!(f.at, 100.0);
    }

    fn found(cause: Cause, whose: Whose) -> Finding {
        Finding {
            cause,
            whose,
            resolver: ip("10.10.8.1"),
            public: public(),
            tunnel: None,
            at: 0.0,
        }
    }

    #[test]
    fn the_headline_says_whose_server_and_never_a_public_one() {
        let f = found(Cause::Silent, Whose::Vpn);
        assert_eq!(
            f.sentence(),
            "Your VPN's DNS server isn't answering: most websites won't open"
        );
        assert_eq!(f.short(), "VPN DNS not answering");
        assert_eq!(f.alert(), "Your VPN's DNS server isn't answering.");
        assert_eq!(
            found(Cause::Refused, Whose::Router).sentence(),
            "Your router's DNS server is refusing lookups: most websites won't open"
        );
        assert_eq!(
            found(Cause::Blocked, Whose::Server).short(),
            "DNS blocked on this network"
        );
        for cause in [Cause::Silent, Cause::Refused, Cause::Blocked] {
            for w in [Whose::Vpn, Whose::Router, Whose::Server] {
                let f = found(cause, w);
                for s in [f.sentence(), f.short(), f.alert().to_string(), f.event()] {
                    for p in PUBLIC {
                        assert!(!s.contains(p), "{s:?} names {p}");
                    }
                    assert!(!s.contains("{"), "{s:?} has a placeholder left");
                }
            }
        }
    }

    #[test]
    fn the_note_names_the_server_and_the_tip_the_public_ones() {
        let mut f = found(Cause::Silent, Whose::Vpn);
        assert_eq!(
            f.notice("3 min"),
            "Your VPN's DNS server (10.10.8.1) hasn't answered for 3 min. The router and the internet still answer, so most websites won't open until it does."
        );
        assert_eq!(
            f.tip(),
            vec!["Public DNS answers from this computer: 1.1.1.1, 8.8.8.8."]
        );
        f.tunnel = Some("utun4".into());
        assert_eq!(f.tip()[1], "10.10.8.1 is reached through the VPN (utun4).");
        let blocked = found(Cause::Blocked, Whose::Server);
        assert!(!blocked.notice("1 min").contains("1.1.1.1"));
        assert_eq!(
            blocked.tip(),
            vec!["Public DNS did not answer either: 1.1.1.1, 8.8.8.8."]
        );
    }

    #[test]
    fn the_event_is_one_of_seven_sentences_with_no_address() {
        let all = words().event.all();
        let mut seen = std::collections::HashSet::new();
        for s in all {
            assert!(seen.insert(s), "{s:?} twice");
            assert!(
                s.starts_with("Name lookups failed while the router and the internet answered: "),
                "{s:?} must extend the event's own sentence"
            );
            assert!(
                !s.chars().any(|c| c.is_ascii_digit()),
                "{s:?} carries an address"
            );
        }
        for cause in [Cause::Silent, Cause::Refused, Cause::Blocked] {
            for w in [Whose::Vpn, Whose::Router, Whose::Server] {
                assert!(all.contains(&found(cause, w).event().as_str()));
            }
        }
    }

    #[test]
    fn a_check_asks_every_server_its_own_fresh_name() {
        use std::sync::Mutex;
        let names: Mutex<Vec<(SocketAddr, String)>> = Mutex::new(Vec::new());
        // The machine's server says nothing, 1.1.1.1 answers, 8.8.8.8 cannot
        // be sent to.
        let exchange = |to: SocketAddr, q: &[u8], _t: Duration| -> Exchange {
            let (name, _) = crate::probe::dns_common::read_name(q, 12).unwrap();
            names.lock().unwrap().push((to, name));
            match to.ip().to_string().as_str() {
                "1.1.1.1" => Ok(Some(answer(q, 0, Some(OURS)))),
                "8.8.8.8" => Err(io::Error::other("unreachable")),
                _ => Ok(None),
            }
        };
        let routes =
            |ip: IpAddr| (ip == "10.10.8.1".parse::<IpAddr>().unwrap()).then(|| egress("utun4"));
        let c = check(
            "dns.hopsense.example",
            &[
                ip("10.10.8.1"),
                ip("10.10.8.1"),
                ip("10.10.8.2"),
                ip("10.10.8.3"),
                ip("10.10.8.4"),
            ],
            &exchange,
            &routes,
        );
        let mine: Vec<IpAddr> = c.configured.iter().map(|a| a.resolver).collect();
        assert_eq!(
            mine,
            vec![ip("10.10.8.1"), ip("10.10.8.2"), ip("10.10.8.3")],
            "three, once each"
        );
        assert!(c.configured.iter().all(|a| a.reply == Reply::Silent));
        assert_eq!(
            c.configured[0].egress.as_ref().map(|e| e.iface.as_str()),
            Some("utun4")
        );
        assert_eq!(c.configured[1].egress, None);
        assert_eq!(
            c.public.iter().map(|a| a.reply).collect::<Vec<_>>(),
            vec![Reply::Answered, Reply::NotSent]
        );
        let names = names.into_inner().unwrap();
        assert_eq!(names.len(), 5);
        let distinct: std::collections::HashSet<&String> = names.iter().map(|(_, n)| n).collect();
        assert_eq!(distinct.len(), 5, "no two questions share a name");
        assert!(
            names
                .iter()
                .all(|(to, n)| to.port() == 53 && n.ends_with(".dns.hopsense.example"))
        );
        assert_eq!(
            diagnose(&c),
            Some((Cause::Silent, ip("10.10.8.1"), vec![ip("1.1.1.1")]))
        );
    }
}
