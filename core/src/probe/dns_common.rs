//! Common-name lookups: how DNS feels while browsing (`dns-common`,
//! 2026-09-20, `design/dns.md`).
//!
//! The fresh-name instrument (`probe::dns`) asks for a name nobody has
//! asked for, so every answer is the resolver resolving. This one asks
//! for the names real browsing asks — ten public names, one fixed list
//! for every device (`spec/dns-common.json`), in rotation — and asks the
//! resolvers the system is configured with *directly*, over UDP, so the
//! device's own cache is bypassed and the resolver's cache counts. The
//! reading is the query's round trip. For a name a resolver holds warm
//! that is the round trip to the resolver; for the fresh-name instrument
//! it is the recursion behind it; a slow resolver and a slow recursion are
//! different faults. Observed only: it enters no leg, pillar or index.
//!
//! The client is a few dozen lines on purpose: one `A` query, recursion
//! desired, a random id, no EDNS, on a socket opened for that one sample
//! and connected to the resolver, so nothing but that resolver's datagram
//! can reach it; the answer read into a 512-byte buffer and parsed no
//! further than the header, the question and the first answer record.
//!
//! What counts:
//!
//! - **A reply** is a datagram whose id and question are the ones asked,
//!   with `RCODE` 0 and at least one answer record. Any address is
//!   accepted: a common name has many, and a rewriting resolver cannot be
//!   told from here.
//! - **A loss** is no datagram within [`DNS_COMMON_TIMEOUT_S`], one that
//!   arrived after it, an id or question that does not match, an `RCODE`
//!   other than 0, no answer record, or no resolver configured at all —
//!   which a page reads as no resolver reached, never as a fast answer.
//!   No retry of our own: a lost query is a loss.
//! - **A refused send** — the socket could not be opened, or the kernel
//!   refused the datagram — is this machine's, not the resolver's: no
//!   sample, and the instrument reads blocked after two in a row, like
//!   every other probe.
//!
//! When the resolver asked yields nothing in a whole sample and a second
//! is configured, the next sample asks the second ([`ResolverPool`]), for
//! at most an hour before the first is asked again. A
//! resolver this machine cannot send to at all (an IPv6 one on a network
//! without IPv6) is passed over for the next within the sample, and only
//! every resolver refusing is a refusal. Each sample notes the server it
//! asked ([`super::dns_server::Note`]), so the minute row can say whose it
//! was and whether it changed.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use rand::Rng;
use serde::Deserialize;

use super::dns_server::Note;
use super::{ProbeControl, wall_now};

/// One lookup every ten seconds: six a minute, a median and a 95th
/// percentile per minute, and a load on the subscriber's resolver far
/// below what one page load asks of it.
pub const DNS_COMMON_INTERVAL_S: f64 = 10.0;
/// A query without a datagram back by this is a loss.
pub const DNS_COMMON_TIMEOUT_S: f64 = 2.0;
/// The most a DNS answer over UDP without EDNS can be (RFC 1035 §4.2.1),
/// and all the buffer the answer is read into.
pub const ANSWER_MAX: usize = 512;
/// How often the running instrument re-reads the system's resolvers; a
/// rebuild (every network change) reads them afresh at once.
pub const RESOLVERS_REREAD_S: f64 = 60.0;
/// Compression pointers followed in one name before it is called bad. A
/// name legitimately needs one or two; a loop needs infinitely many.
pub const MAX_POINTER_HOPS: usize = 16;
/// The longest a wire name may be (RFC 1035 §2.3.4).
const MAX_NAME_LEN: usize = 255;

const NAMES_JSON: &str = include_str!("../../../spec/dns-common.json");

#[derive(Deserialize)]
struct NamesSpec {
    names: Vec<String>,
}

/// The names every device asks, in the spec's order.
pub fn names() -> &'static [String] {
    static NAMES: LazyLock<Vec<String>> = LazyLock::new(|| {
        serde_json::from_str::<NamesSpec>(NAMES_JSON)
            .expect("spec/dns-common.json is the names list")
            .names
    });
    &NAMES
}

/// The names in rotation, one per sample, round and round.
#[derive(Debug, Clone)]
pub struct Rotation {
    names: &'static [String],
    next: usize,
}

impl Rotation {
    pub fn new(names: &'static [String]) -> Rotation {
        Rotation { names, next: 0 }
    }

    /// The next name, or `None` from an empty list.
    pub fn next_name(&mut self) -> Option<&'static str> {
        let name = self.names.get(self.next)?;
        self.next = (self.next + 1) % self.names.len();
        Some(name.as_str())
    }
}

/// The resolvers, and which one the next sample asks: the first, until it
/// yields nothing in a whole sample and a second exists, then the second,
/// and so on round the list. An answer keeps the pool where it is, but a
/// fallback for at most [`FALLBACK_HOLD_S`]: then the next sample asks the
/// first again, and a first that still yields nothing moves on at once
/// (2026-12-10, `design/dns.md`: one lost datagram held
/// a probe on its second server for twenty hours, a configuration the
/// machine does not normally use). Times are the awake clock's
/// ([`crate::awake::awake_now`]), so a night asleep counts.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolverPool {
    list: Vec<SocketAddr>,
    at: usize,
    /// When the pool last left the first resolver, while it is away.
    left_first: Option<f64>,
}

/// The longest a fallback is kept before the first resolver is asked
/// again: an hour.
pub const FALLBACK_HOLD_S: f64 = 3600.0;

impl ResolverPool {
    pub fn new(list: Vec<SocketAddr>) -> ResolverPool {
        ResolverPool {
            list,
            at: 0,
            left_first: None,
        }
    }

    /// The resolver the next sample asks at `now`, or `None` with none
    /// configured: the first again once a fallback has been kept for
    /// [`FALLBACK_HOLD_S`]. A clock that stepped back counts as the hold
    /// being over, the direction that measures the usual server.
    pub fn current(&mut self, now: f64) -> Option<SocketAddr> {
        if let Some(left) = self.left_first {
            if !(0.0..FALLBACK_HOLD_S).contains(&(now - left)) {
                self.at = 0;
                self.left_first = None;
            }
        }
        self.list.get(self.at).copied()
    }

    /// The resolver asked at `now` yielded nothing: move to the next,
    /// wrapping. Leaving the first starts the hold; coming round to it ends
    /// it.
    pub fn advance(&mut self, now: f64) {
        if self.list.is_empty() {
            return;
        }
        self.at = (self.at + 1) % self.list.len();
        if self.at == 0 {
            self.left_first = None;
        } else if self.left_first.is_none() {
            self.left_first = Some(now);
        }
    }

    /// A fresh reading of the system's resolvers. The same list keeps its
    /// place; a different one starts at its first entry. Says whether the
    /// list changed.
    pub fn replace(&mut self, list: Vec<SocketAddr>) -> bool {
        if list != self.list {
            self.list = list;
            self.at = 0;
            self.left_first = None;
            true
        } else {
            false
        }
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// The list as a log line: `192.0.2.1:53, 192.0.2.2:53`.
    pub fn describe(&self) -> String {
        if self.list.is_empty() {
            return "no resolver".into();
        }
        self.list
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

// ------------------------------------------------------------- the message

/// One query: `id`, recursion desired, one question for `name`'s `A`
/// record in class `IN`, no EDNS. The name is one of the spec's, which a
/// test holds to valid labels; a label longer than 63 bytes would be cut,
/// and the answer to the cut name would then be to a different question.
pub fn build_query(id: u16, name: &str) -> Vec<u8> {
    let mut q = Vec::with_capacity(12 + name.len() + 6);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00]); // QR 0, opcode QUERY, RD
    q.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 0]); // QD 1, AN 0, NS 0, AR 0
    for label in name
        .trim_end_matches('.')
        .split('.')
        .filter(|l| !l.is_empty())
    {
        let bytes = label.as_bytes();
        let n = bytes.len().min(63);
        q.push(n as u8);
        q.extend_from_slice(&bytes[..n]);
    }
    q.push(0);
    q.extend_from_slice(&[0, 1, 0, 1]); // QTYPE A, QCLASS IN
    q
}

/// Why a datagram is not the answer asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Shorter than a header, or cut inside the question or the first
    /// answer record.
    Truncated,
    /// The `QR` bit is clear: a query, not a response.
    NotAResponse,
    /// The id is not the one asked.
    WrongId,
    /// Not exactly one question, or not the name, type and class asked.
    WrongQuestion,
    /// The server's own verdict (`3` is NXDOMAIN, `2` SERVFAIL, `5`
    /// REFUSED).
    Rcode(u8),
    /// `RCODE` 0 and no answer record: an answer that names nothing.
    NoAnswer,
    /// A name that cannot be read: a compression pointer forward or in a
    /// loop, a reserved label type, or longer than a name may be.
    BadName,
}

/// What a well-formed answer said, as far as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Answer records the header counts.
    pub records: u16,
    /// The first record's address, when it is an `A` record; a `CNAME`
    /// first is an answer too, with no address here.
    pub addr: Option<Ipv4Addr>,
    /// The server cut the answer to fit the datagram (`TC`).
    pub truncated: bool,
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16, Fault> {
    let b = bytes.get(at..at + 2).ok_or(Fault::Truncated)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}

/// A name at `pos`, as lowercase labels joined by dots, and the offset
/// just past it in the stream (past the terminating zero, or past the
/// first pointer when the name was compressed). Never indexes past the
/// buffer; a pointer must point backwards, and at most
/// [`MAX_POINTER_HOPS`] are followed.
pub fn read_name(bytes: &[u8], mut pos: usize) -> Result<(String, usize), Fault> {
    let mut labels: Vec<u8> = Vec::new();
    let mut end: Option<usize> = None;
    let mut hops = 0usize;
    let mut total = 0usize;
    loop {
        let &len = bytes.get(pos).ok_or(Fault::Truncated)?;
        match len & 0xC0 {
            0x00 => {
                if len == 0 {
                    let next = end.unwrap_or(pos + 1);
                    return Ok((String::from_utf8_lossy(&labels).into_owned(), next));
                }
                let len = len as usize;
                let label = bytes.get(pos + 1..pos + 1 + len).ok_or(Fault::Truncated)?;
                total += len + 1;
                if total > MAX_NAME_LEN {
                    return Err(Fault::BadName);
                }
                if !labels.is_empty() {
                    labels.push(b'.');
                }
                labels.extend(label.iter().map(|b| b.to_ascii_lowercase()));
                pos += 1 + len;
            }
            0xC0 => {
                let &lo = bytes.get(pos + 1).ok_or(Fault::Truncated)?;
                let target = (((len & 0x3F) as usize) << 8) | lo as usize;
                if target >= pos {
                    return Err(Fault::BadName);
                }
                hops += 1;
                if hops > MAX_POINTER_HOPS {
                    return Err(Fault::BadName);
                }
                if end.is_none() {
                    end = Some(pos + 2);
                }
                pos = target;
            }
            _ => return Err(Fault::BadName),
        }
    }
}

/// Read a datagram as the answer to the query `expected_id` for
/// `expected_name`: the header, the one question (its name compared
/// case-insensitively), and the first answer record, no further.
pub fn parse_answer(bytes: &[u8], expected_id: u16, expected_name: &str) -> Result<Answer, Fault> {
    if bytes.len() < 12 {
        return Err(Fault::Truncated);
    }
    if u16_at(bytes, 0)? != expected_id {
        return Err(Fault::WrongId);
    }
    let flags = u16_at(bytes, 2)?;
    if flags & 0x8000 == 0 {
        return Err(Fault::NotAResponse);
    }
    let qdcount = u16_at(bytes, 4)?;
    let ancount = u16_at(bytes, 6)?;
    if qdcount != 1 {
        return Err(Fault::WrongQuestion);
    }
    let (qname, after_name) = read_name(bytes, 12)?;
    let expected = expected_name.trim_end_matches('.').to_ascii_lowercase();
    if qname != expected {
        return Err(Fault::WrongQuestion);
    }
    let qtype = u16_at(bytes, after_name)?;
    let qclass = u16_at(bytes, after_name + 2)?;
    if qtype != 1 || qclass != 1 {
        return Err(Fault::WrongQuestion);
    }
    let rcode = (flags & 0x000F) as u8;
    if rcode != 0 {
        return Err(Fault::Rcode(rcode));
    }
    if ancount == 0 {
        return Err(Fault::NoAnswer);
    }
    // The first answer record: name, type, class, ttl, rdlength, rdata.
    let (_, after_owner) = read_name(bytes, after_name + 4)?;
    let rtype = u16_at(bytes, after_owner)?;
    let rclass = u16_at(bytes, after_owner + 2)?;
    let rdlength = u16_at(bytes, after_owner + 8)? as usize;
    let rdata = bytes
        .get(after_owner + 10..after_owner + 10 + rdlength)
        .ok_or(Fault::Truncated)?;
    let addr = if rtype == 1 && rclass == 1 && rdlength == 4 {
        Some(Ipv4Addr::new(rdata[0], rdata[1], rdata[2], rdata[3]))
    } else {
        None
    };
    Ok(Answer {
        records: ancount,
        addr,
        truncated: flags & 0x0200 != 0,
    })
}

// -------------------------------------------------------------- one sample

/// Why a sample is a loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loss {
    /// No datagram by the deadline.
    Timeout,
    /// A datagram, after the deadline: the lookup was still out when the
    /// sample ended, and a reply that late is the resolver not answering
    /// in time, not a slow answer.
    Late,
    /// A datagram that is not the answer.
    Fault(Fault),
}

/// What one sample came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Lookup {
    /// Answered in this many milliseconds.
    Answered(f64),
    Lost(Loss),
    /// Nothing left the machine (the socket, or the send, was refused):
    /// this machine's failure, so nothing was asked of the resolver.
    Refused(String),
    /// No resolver is configured: nothing to ask, and a loss, because a
    /// device with no resolver has no working DNS.
    NoResolver,
}

/// What the wire came back with: `Ok(None)` is silence by the deadline
/// (or the resolver refusing the port), `Ok(Some)` a datagram, `Err` a
/// send that never left.
pub type Exchange = io::Result<Option<Vec<u8>>>;

/// Classify one exchange. `ms` is how long the exchange took.
pub fn outcome(wire: Exchange, ms: f64, id: u16, name: &str, timeout: Duration) -> Lookup {
    match wire {
        Err(e) => Lookup::Refused(e.to_string()),
        Ok(None) => Lookup::Lost(Loss::Timeout),
        Ok(Some(_)) if ms > timeout.as_secs_f64() * 1000.0 => Lookup::Lost(Loss::Late),
        Ok(Some(bytes)) => match parse_answer(&bytes, id, name) {
            Ok(_) => Lookup::Answered(ms),
            Err(f) => Lookup::Lost(Loss::Fault(f)),
        },
    }
}

/// One query on a socket of its own, connected to the resolver so only
/// its datagrams arrive, read into [`ANSWER_MAX`] bytes with the deadline
/// as the read timeout.
pub fn udp_exchange(resolver: SocketAddr, query: &[u8], timeout: Duration) -> Exchange {
    let bind: SocketAddr = if resolver.is_ipv4() {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    } else {
        (Ipv6Addr::UNSPECIFIED, 0).into()
    };
    let sock = UdpSocket::bind(bind)?;
    sock.connect(resolver)?;
    sock.set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
    sock.send(query)?;
    let mut buf = [0u8; ANSWER_MAX];
    match sock.recv(&mut buf) {
        Ok(n) => Ok(Some(buf[..n].to_vec())),
        // A timeout, a port unreachable, a reset: the query left the
        // machine and no answer came, which is the network's to explain.
        Err(_) => Ok(None),
    }
}

/// What the series receives for one lookup, and the refusal bookkeeping.
/// Returns `true` on the transition into blocked, for the caller to log.
pub fn record(control: &ProbeControl, started: f64, lookup: &Lookup) -> bool {
    match lookup {
        Lookup::Answered(ms) => {
            control.transmitted();
            control.add(started, Some(crate::round::round_half_even(*ms, 2)));
            false
        }
        Lookup::Lost(_) => {
            control.transmitted();
            control.add(started, None);
            false
        }
        Lookup::NoResolver => {
            control.add(started, None);
            false
        }
        Lookup::Refused(reason) => control.refused(started, reason),
    }
}

/// Ask one name of one resolver and classify the exchange.
pub fn ask(
    resolver: SocketAddr,
    name: &str,
    timeout: Duration,
    exchange: &impl Fn(SocketAddr, &[u8], Duration) -> Exchange,
) -> Lookup {
    let id: u16 = rand::thread_rng().r#gen();
    let query = build_query(id, name);
    let sent = Instant::now();
    let wire = exchange(resolver, &query, timeout);
    let ms = sent.elapsed().as_secs_f64() * 1000.0;
    outcome(wire, ms, id, name, timeout)
}

/// The instrument's loop. `resolvers` is read at the start and every
/// [`RESOLVERS_REREAD_S`] (`platform::resolvers` in production); `exchange`
/// is the wire ([`udp_exchange`] in production); `note` is told each
/// sample's server and each change of the list; `awake` is the clock the
/// pool's hold is measured on ([`crate::awake::awake_now`] in production).
pub fn run(
    control: ProbeControl,
    resolvers: impl Fn() -> Vec<SocketAddr>,
    exchange: impl Fn(SocketAddr, &[u8], Duration) -> Exchange,
    mut note: Note,
    awake: impl Fn() -> f64,
) {
    let timeout = Duration::from_secs_f64(DNS_COMMON_TIMEOUT_S);
    let mut rotation = Rotation::new(names());
    let mut pool = ResolverPool::new(resolvers());
    let mut read_at = Instant::now();
    let mut said_none = false;
    while !control.stopped() {
        let t0 = Instant::now();
        let started = wall_now();
        if t0.duration_since(read_at).as_secs_f64() >= RESOLVERS_REREAD_S {
            let changed = pool.replace(resolvers());
            note.list_read(started, changed);
            read_at = t0;
        }
        if pool.is_empty() != said_none {
            said_none = pool.is_empty();
            if said_none {
                log::warn!("dns-common: no resolver configured; recording losses");
            } else {
                log::info!("dns-common: resolvers {}", pool.describe());
            }
        }
        // A resolver this machine cannot send to (an IPv6 one on a
        // network with no IPv6 route: "Network is unreachable") is passed
        // over for the next within the sample; only every resolver
        // refusing is this machine's refusal (2026-10-03, the pool had sat
        // on one for hours while the IPv4 resolvers answered).
        let mut asked = None;
        let lookup = match rotation.next_name() {
            Some(name) if !pool.is_empty() => {
                let mut tried = 0;
                loop {
                    let Some(resolver) = pool.current(awake()) else {
                        break Lookup::NoResolver;
                    };
                    let lookup = ask(resolver, name, timeout, &exchange);
                    asked = Some(resolver);
                    tried += 1;
                    if matches!(lookup, Lookup::Refused(_)) && tried < pool.len() {
                        pool.advance(awake());
                        continue;
                    }
                    break lookup;
                }
            }
            _ => Lookup::NoResolver,
        };
        // Every resolver refused: move on all the same, so the pool does
        // not sit on one when the machine can send again.
        if matches!(lookup, Lookup::Lost(_) | Lookup::Refused(_)) {
            pool.advance(awake());
        }
        // The server of a sample the series receives: one that asked
        // something, answered or not.
        if let (Lookup::Answered(_) | Lookup::Lost(_), Some(resolver)) = (&lookup, asked) {
            note.asked(started, resolver.ip());
        }
        if record(&control, started, &lookup) {
            if let Lookup::Refused(reason) = &lookup {
                log::warn!("dns-common: cannot send to {}: {reason}", pool.describe());
            }
        }
        let elapsed = t0.elapsed().as_secs_f64();
        control.sleep(Duration::from_secs_f64(f64::max(
            0.0,
            control.interval() - elapsed,
        )));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::series::Series;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    /// An answer a resolver would send to `query`: the question echoed,
    /// `records` A records with their owner compressed back to it.
    pub(crate) fn answer_to(query: &[u8], rcode: u8, records: &[Ipv4Addr]) -> Vec<u8> {
        let (_, qend) = read_name(query, 12).unwrap();
        let qend = qend + 4;
        let mut a = Vec::new();
        a.extend_from_slice(&query[0..2]);
        a.extend_from_slice(&(0x8180u16 | rcode as u16).to_be_bytes());
        a.extend_from_slice(&[0, 1]);
        a.extend_from_slice(&(records.len() as u16).to_be_bytes());
        a.extend_from_slice(&[0, 0, 0, 0]);
        a.extend_from_slice(&query[12..qend]);
        for ip in records {
            a.extend_from_slice(&[0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
            a.extend_from_slice(&ip.octets());
        }
        a
    }

    #[test]
    fn a_query_is_one_a_question_with_recursion_desired_and_no_edns() {
        let q = build_query(0xBEEF, "www.example.");
        let expected: Vec<u8> = vec![
            0xBE, 0xEF, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0, // header
            3, b'w', b'w', b'w', 7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 0, // name
            0, 1, 0, 1, // A, IN
        ];
        assert_eq!(q, expected);
        assert_eq!(
            build_query(1, "www.example"),
            build_query(1, "www.example.")
        );
        // The question reads back as it was asked, whatever its case.
        assert_eq!(read_name(&q, 12).unwrap(), ("www.example".to_string(), 25));
        let upper = build_query(1, "WWW.Example");
        assert_eq!(read_name(&upper, 12).unwrap().0, "www.example");
    }

    #[test]
    fn a_recorded_answer_parses_to_its_first_record_and_nothing_further_is_needed() {
        // What a resolver answers `www.example` with: two A records, the
        // owner compressed to the question at offset 12, assembled by hand.
        let bytes: Vec<u8> = vec![
            0x12, 0x34, 0x81, 0x80, 0, 1, 0, 2, 0, 0, 0,
            0, // header: response, RD, RA, 2 answers
            3, b'w', b'w', b'w', 7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 0, 0, 1, 0, 1, 0xC0,
            0x0C, 0, 1, 0, 1, 0, 0, 0x0E, 0x10, 0, 4, 203, 0, 113, 10, // first record
            0xC0, 0x0C, 0, 1, 0, 1, 0, 0, 0x0E, 0x10, 0, 4, 203, 0, 113, 11, // second
        ];
        let answer = parse_answer(&bytes, 0x1234, "www.example").unwrap();
        assert_eq!(
            answer,
            Answer {
                records: 2,
                addr: Some(Ipv4Addr::new(203, 0, 113, 10)),
                truncated: false,
            }
        );
        assert_eq!(
            parse_answer(&bytes, 0x1234, "WWW.EXAMPLE.")
                .unwrap()
                .records,
            2,
            "the question is compared without case and without the root dot"
        );
        // A CNAME first is still an answer record, without an address.
        let mut cname = bytes[..29].to_vec();
        cname[7] = 1;
        cname.extend_from_slice(&[
            0xC0, 0x0C, 0, 5, 0, 1, 0, 0, 0, 60, 0, 5, 3, b'c', b'd', b'n', 0xC0, 0x10,
        ]);
        assert_eq!(
            parse_answer(&cname, 0x1234, "www.example").unwrap(),
            Answer {
                records: 1,
                addr: None,
                truncated: false,
            }
        );
        // Second record cut off: the first was read whole, so it is an answer.
        assert!(parse_answer(&bytes[..45], 0x1234, "www.example").is_ok());
        // A truncated answer (TC) is still an answer, and says so.
        let mut tc = bytes.clone();
        tc[2] |= 0x02;
        assert!(parse_answer(&tc, 0x1234, "www.example").unwrap().truncated);
    }

    #[test]
    fn nxdomain_a_wrong_id_a_wrong_question_and_no_record_are_faults_not_answers() {
        let q = build_query(0x0102, "www.example");
        let good = answer_to(&q, 0, &[Ipv4Addr::new(203, 0, 113, 10)]);
        assert!(parse_answer(&good, 0x0102, "www.example").is_ok());
        assert_eq!(
            parse_answer(&answer_to(&q, 3, &[]), 0x0102, "www.example"),
            Err(Fault::Rcode(3)),
            "NXDOMAIN"
        );
        assert_eq!(
            parse_answer(&answer_to(&q, 2, &[]), 0x0102, "www.example"),
            Err(Fault::Rcode(2)),
            "SERVFAIL"
        );
        assert_eq!(
            parse_answer(&good, 0x0103, "www.example"),
            Err(Fault::WrongId)
        );
        assert_eq!(
            parse_answer(&good, 0x0102, "cdn.example"),
            Err(Fault::WrongQuestion)
        );
        assert_eq!(
            parse_answer(&answer_to(&q, 0, &[]), 0x0102, "www.example"),
            Err(Fault::NoAnswer),
            "RCODE 0 with nothing in it names nothing"
        );
        // The query itself echoed back is not a response.
        assert_eq!(
            parse_answer(&q, 0x0102, "www.example"),
            Err(Fault::NotAResponse)
        );
        // Two questions, or an AAAA question, is not the question asked.
        let mut two = good.clone();
        two[5] = 2;
        assert_eq!(
            parse_answer(&two, 0x0102, "www.example"),
            Err(Fault::WrongQuestion)
        );
        let mut aaaa = good.clone();
        aaaa[26] = 28;
        assert_eq!(
            parse_answer(&aaaa, 0x0102, "www.example"),
            Err(Fault::WrongQuestion)
        );
        // An RCODE with an answer record beside it is still the RCODE.
        assert_eq!(
            parse_answer(
                &answer_to(&q, 5, &[Ipv4Addr::new(203, 0, 113, 10)]),
                0x0102,
                "www.example"
            ),
            Err(Fault::Rcode(5))
        );
    }

    #[test]
    fn a_cut_packet_is_truncated_at_every_length_and_never_read_past_its_end() {
        let q = build_query(7, "www.example");
        let good = answer_to(&q, 0, &[Ipv4Addr::new(203, 0, 113, 10)]);
        for n in 0..good.len() {
            let r = parse_answer(&good[..n], 7, "www.example");
            assert!(r.is_err(), "{n} bytes parsed as an answer: {r:?}");
        }
        assert_eq!(parse_answer(&[], 7, "www.example"), Err(Fault::Truncated));
        assert_eq!(
            parse_answer(&good[..11], 7, "www.example"),
            Err(Fault::Truncated)
        );
        // The question cut mid-label.
        assert_eq!(
            parse_answer(&good[..16], 7, "www.example"),
            Err(Fault::Truncated)
        );
        // The first record's rdata cut short.
        assert_eq!(
            parse_answer(&good[..good.len() - 1], 7, "www.example"),
            Err(Fault::Truncated)
        );
    }

    #[test]
    fn a_compression_pointer_loop_or_a_forward_pointer_is_a_bad_name_not_a_hang() {
        let q = build_query(9, "www.example");
        let mut looped = answer_to(&q, 0, &[Ipv4Addr::new(203, 0, 113, 10)]);
        // The record's owner points at itself.
        let owner = 12 + 13 + 4;
        looped[owner] = 0xC0;
        looped[owner + 1] = owner as u8;
        assert_eq!(parse_answer(&looped, 9, "www.example"), Err(Fault::BadName));
        // Two pointers pointing at each other.
        let mut pair = vec![0u8; 64];
        pair[20] = 0xC0;
        pair[21] = 22;
        pair[22] = 0xC0;
        pair[23] = 20;
        assert_eq!(read_name(&pair, 22), Err(Fault::BadName));
        // A pointer forward, past itself.
        let mut fwd = vec![0u8; 64];
        fwd[12] = 0xC0;
        fwd[13] = 40;
        assert_eq!(read_name(&fwd, 12), Err(Fault::BadName));
        // A reserved label type.
        assert_eq!(read_name(&[0x40, 0], 0), Err(Fault::BadName));
        // A pointer cut in half.
        assert_eq!(read_name(&[0xC0], 0), Err(Fault::Truncated));
        // A name that runs past 255 bytes through pointers.
        let mut long = vec![0u8; 300];
        long[0] = 63;
        for b in &mut long[1..64] {
            *b = b'a';
        }
        long[64] = 0xC0;
        long[65] = 0;
        assert_eq!(read_name(&long, 0), Err(Fault::BadName));
        // And a legitimate pointer reads through and ends after itself.
        let mut ok = vec![0u8; 64];
        ok[12] = 3;
        ok[13..16].copy_from_slice(b"WWW");
        ok[16] = 7;
        ok[17..24].copy_from_slice(b"example");
        ok[24] = 0;
        ok[40] = 0xC0;
        ok[41] = 12;
        assert_eq!(read_name(&ok, 40), Ok(("www.example".to_string(), 42)));
    }

    #[test]
    fn the_ten_names_rotate_one_per_sample_and_are_valid_labels() {
        let list = names();
        assert_eq!(list.len(), 10);
        assert!(list.iter().any(|n| n == "www.google.com"));
        let mut seen = std::collections::HashSet::new();
        for n in list {
            assert!(seen.insert(n), "{n} twice");
            assert!(n.len() <= 253);
            assert!(!n.ends_with('.'));
            for label in n.split('.') {
                assert!(
                    (1..=63).contains(&label.len())
                        && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
                    "{n}: label {label:?}"
                );
            }
            assert!(
                crate::probe::dns::valid_zone(n).is_ok(),
                "{n} is not a hostname"
            );
        }
        let mut r = Rotation::new(list);
        let first: Vec<&str> = (0..10).map(|_| r.next_name().unwrap()).collect();
        assert_eq!(first, list.iter().map(String::as_str).collect::<Vec<_>>());
        let second: Vec<&str> = (0..10).map(|_| r.next_name().unwrap()).collect();
        assert_eq!(first, second, "round and round");
        static NONE: [String; 0] = [];
        assert_eq!(Rotation::new(&NONE).next_name(), None);
    }

    fn resolver(last: u8) -> SocketAddr {
        SocketAddr::from(([203, 0, 113, last], 53))
    }

    #[test]
    fn the_second_resolver_is_asked_after_the_first_yields_nothing_and_an_answer_keeps_it() {
        let t = 100.0;
        let mut pool = ResolverPool::new(vec![resolver(1), resolver(2)]);
        assert_eq!(pool.current(t), Some(resolver(1)));
        pool.advance(t);
        assert_eq!(pool.current(t), Some(resolver(2)));
        pool.advance(t);
        assert_eq!(pool.current(t), Some(resolver(1)), "round the list");
        // One resolver: nowhere else to go.
        let mut one = ResolverPool::new(vec![resolver(1)]);
        one.advance(t);
        assert_eq!(one.current(t), Some(resolver(1)));
        // None: nothing to ask, and advancing is harmless.
        let mut none = ResolverPool::new(vec![]);
        none.advance(t);
        assert_eq!(none.current(t), None);
        assert!(none.is_empty());
        assert_eq!(none.describe(), "no resolver");
        // A re-read that is the same list keeps its place; a new list
        // starts over.
        pool.advance(t);
        assert_eq!(pool.current(t), Some(resolver(2)));
        assert!(!pool.replace(vec![resolver(1), resolver(2)]));
        assert_eq!(pool.current(t), Some(resolver(2)));
        assert!(pool.replace(vec![resolver(3)]));
        assert_eq!(pool.current(t), Some(resolver(3)));
        assert_eq!(pool.describe(), "203.0.113.3:53");
    }

    /// 2026-12-09, a server-mode probe: one sample to the first resolver
    /// lost at 08:31, and the pool read the second for twenty hours, 0.3 ms
    /// where the first read 5. A fallback is kept an hour on the awake
    /// clock, then the first is asked again.
    #[test]
    fn a_fallback_is_kept_under_an_hour_and_the_first_is_asked_again_after_it() {
        let mut pool = ResolverPool::new(vec![resolver(1), resolver(2)]);
        let left = 1_000.0;
        pool.advance(left);
        assert_eq!(pool.current(left), Some(resolver(2)));
        assert_eq!(pool.current(left + 1800.0), Some(resolver(2)));
        assert_eq!(
            pool.current(left + FALLBACK_HOLD_S - 0.001),
            Some(resolver(2)),
            "kept under an hour"
        );
        assert_eq!(
            pool.current(left + FALLBACK_HOLD_S),
            Some(resolver(1)),
            "the first again after an hour"
        );
        // And it stays on the first while the first answers.
        assert_eq!(
            pool.current(left + 3.0 * FALLBACK_HOLD_S),
            Some(resolver(1))
        );
    }

    #[test]
    fn a_first_that_still_fails_after_the_hour_moves_on_at_once_and_holds_another_hour() {
        let mut pool = ResolverPool::new(vec![resolver(1), resolver(2), resolver(3)]);
        pool.advance(0.0);
        // The second fails too, half an hour on: the third, and the hour
        // still counts from leaving the first.
        pool.advance(1800.0);
        assert_eq!(pool.current(1800.0), Some(resolver(3)));
        assert_eq!(pool.current(FALLBACK_HOLD_S), Some(resolver(1)));
        // The first yields nothing again: on at once, a new hour from now.
        let again = FALLBACK_HOLD_S + 10.0;
        pool.advance(again);
        assert_eq!(pool.current(again), Some(resolver(2)));
        assert_eq!(
            pool.current(again + FALLBACK_HOLD_S - 1.0),
            Some(resolver(2))
        );
        assert_eq!(pool.current(again + FALLBACK_HOLD_S), Some(resolver(1)));
        // Coming round the list to the first ends the hold: no early jump.
        let mut round = ResolverPool::new(vec![resolver(1), resolver(2)]);
        round.advance(0.0);
        round.advance(10.0);
        assert_eq!(round.current(10.0), Some(resolver(1)));
        round.advance(20.0);
        assert_eq!(
            round.current(20.0 + FALLBACK_HOLD_S - 1.0),
            Some(resolver(2)),
            "the hold restarted when the first was left again"
        );
    }

    #[test]
    fn a_replaced_list_starts_over_at_its_first_with_no_hold() {
        let mut pool = ResolverPool::new(vec![resolver(1), resolver(2)]);
        pool.advance(0.0);
        assert!(pool.replace(vec![resolver(3), resolver(4)]));
        assert_eq!(pool.current(1.0), Some(resolver(3)));
        // Its own fallback counts from when it is left, not from before.
        pool.advance(2_000.0);
        assert_eq!(
            pool.current(2_000.0 + FALLBACK_HOLD_S - 1.0),
            Some(resolver(4))
        );
        assert_eq!(pool.current(2_000.0 + FALLBACK_HOLD_S), Some(resolver(3)));
    }

    #[test]
    fn a_clock_that_steps_back_ends_the_hold_rather_than_keeping_it() {
        let mut pool = ResolverPool::new(vec![resolver(1), resolver(2)]);
        pool.advance(5_000.0);
        assert_eq!(pool.current(4_000.0), Some(resolver(1)));
    }

    #[test]
    fn silence_a_late_datagram_and_a_faulty_one_are_losses_and_a_refused_send_is_not() {
        let timeout = Duration::from_secs(2);
        let q = build_query(5, "www.example");
        let good = answer_to(&q, 0, &[Ipv4Addr::new(203, 0, 113, 10)]);
        assert_eq!(
            outcome(Ok(Some(good.clone())), 18.5, 5, "www.example", timeout),
            Lookup::Answered(18.5)
        );
        assert_eq!(
            outcome(Ok(None), 2000.0, 5, "www.example", timeout),
            Lookup::Lost(Loss::Timeout)
        );
        // The datagram came, after the deadline: still out at the sample's
        // end, which is the rule the fresh-name instrument follows.
        assert_eq!(
            outcome(Ok(Some(good.clone())), 2000.5, 5, "www.example", timeout),
            Lookup::Lost(Loss::Late)
        );
        assert_eq!(
            outcome(Ok(Some(good.clone())), 3.0, 6, "www.example", timeout),
            Lookup::Lost(Loss::Fault(Fault::WrongId))
        );
        assert_eq!(
            outcome(
                Ok(Some(answer_to(&q, 3, &[]))),
                3.0,
                5,
                "www.example",
                timeout
            ),
            Lookup::Lost(Loss::Fault(Fault::Rcode(3)))
        );
        assert_eq!(
            outcome(
                Err(io::Error::from(io::ErrorKind::PermissionDenied)),
                0.1,
                5,
                "www.example",
                timeout
            ),
            Lookup::Refused("permission denied".into())
        );
    }

    /// A control at a 5 ms cadence: fast enough for a loop test, and never
    /// a spinning thread beside the rest of the suite.
    fn control() -> ProbeControl {
        ProbeControl::new(
            Arc::new(Mutex::new(Series::new(600.0))),
            0.005,
            Arc::new(AtomicBool::new(false)),
        )
    }

    /// Wait for `n` samples, a millisecond at a time, ten seconds at most.
    fn wait_for_samples(c: &ProbeControl, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while samples(c).len() < n && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The samples the loop tests record, stamped with the wall clock.
    fn samples(c: &ProbeControl) -> Vec<crate::series::Sample> {
        c.series.lock().unwrap().since(3600.0, wall_now() + 1.0)
    }

    #[test]
    fn a_loss_and_no_resolver_record_a_loss_and_a_refusal_records_nothing_until_it_blocks() {
        let c = control();
        // Stamped at 100 s and on, so read back whole rather than by the
        // wall clock.
        let all = |c: &ProbeControl| c.series.lock().unwrap().all();
        assert!(!record(&c, 100.0, &Lookup::Lost(Loss::Timeout)));
        assert!(!record(&c, 110.0, &Lookup::NoResolver));
        assert!(!record(&c, 120.0, &Lookup::Answered(18.004)));
        let s = all(&c);
        assert_eq!(s.len(), 3);
        assert_eq!(s[0].rtt, None);
        assert_eq!(s[1].rtt, None, "no resolver is a loss, never a fast answer");
        assert_eq!(s[2].rtt, Some(18.0));
        // A send that never left the machine is nobody's loss.
        assert!(!record(&c, 130.0, &Lookup::Refused("no route".into())));
        assert!(
            record(&c, 140.0, &Lookup::Refused("no route".into())),
            "the second refusal in a row is the transition into blocked"
        );
        assert_eq!(all(&c).len(), 3);
        assert!(c.blocked().is_some());
        // A query that leaves again, even into silence, clears it.
        record(&c, 150.0, &Lookup::Lost(Loss::Timeout));
        assert!(c.blocked().is_none());
    }

    /// The loop over a fake wire: the first resolver never answers, the
    /// second does, and the pool moves to it after one lost sample and
    /// stays there.
    #[test]
    fn the_loop_moves_to_the_second_resolver_after_a_lost_sample_and_records_every_sample() {
        let c = control();
        let thread_c = c.clone();
        let asked: Arc<Mutex<Vec<SocketAddr>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let handle = std::thread::spawn(move || {
            run(
                thread_c,
                || vec![resolver(1), resolver(2)],
                move |to, query, _timeout| {
                    seen.lock().unwrap().push(to);
                    if to == resolver(1) {
                        Ok(None)
                    } else {
                        Ok(Some(answer_to(query, 0, &[Ipv4Addr::new(203, 0, 113, 10)])))
                    }
                },
                Note::unread(),
                || 0.0,
            )
        });
        wait_for_samples(&c, 4);
        c.stop();
        handle.join().unwrap();
        let s = samples(&c);
        assert!(s.len() >= 4, "{} samples", s.len());
        assert_eq!(s[0].rtt, None, "the first resolver yielded nothing");
        assert!(s[1].rtt.is_some(), "the second answered: {s:?}");
        assert!(s[2].rtt.is_some(), "and is kept: {s:?}");
        assert!(s[3].rtt.is_some());
        let asked = asked.lock().unwrap();
        assert_eq!(asked[0], resolver(1));
        assert!(asked[1..].iter().all(|a| *a == resolver(2)), "{asked:?}");
        assert!(c.blocked().is_none());
    }

    /// The loop notes each sample's server, and on an awake clock that runs
    /// twenty minutes a reading it is back on the first within the hour:
    /// the first is silent once, the second answers, then the first
    /// answers again.
    #[test]
    fn the_loop_notes_each_samples_server_and_goes_back_to_the_first_after_an_hour() {
        let c = control();
        let thread_c = c.clone();
        let trail = super::super::dns_server::new_trail();
        let note = Note::new(trail.clone(), |_| None);
        let asked: Arc<Mutex<Vec<SocketAddr>>> = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let clock = Arc::new(Mutex::new(0.0f64));
        let tick = clock.clone();
        let handle = std::thread::spawn(move || {
            run(
                thread_c,
                || vec![resolver(1), resolver(2)],
                move |to, query, _timeout| {
                    let mut seen = seen.lock().unwrap();
                    seen.push(to);
                    if to == resolver(1) && seen.len() == 1 {
                        return Ok(None);
                    }
                    Ok(Some(answer_to(query, 0, &[Ipv4Addr::new(203, 0, 113, 10)])))
                },
                note,
                move || {
                    let mut t = tick.lock().unwrap();
                    *t += 1200.0;
                    *t
                },
            )
        });
        wait_for_samples(&c, 6);
        c.stop();
        handle.join().unwrap();
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked[0], resolver(1));
        assert_eq!(asked[1], resolver(2), "the fallback after a lost sample");
        let back = 1 + asked[1..]
            .iter()
            .position(|a| *a == resolver(1))
            .expect("asked the first again");
        assert!(back <= 4, "back on the first within the hour: {asked:?}");
        assert!(
            asked[back..].iter().all(|a| *a == resolver(1)),
            "and kept while it answers: {asked:?}"
        );
        // Every recorded sample noted the server it asked, in order.
        let s = samples(&c);
        let trail = trail.lock().unwrap();
        let first = trail.seen(s[0].t, s[0].t + 0.0001).unwrap();
        assert_eq!(first.resolver, resolver(1).ip());
        let second = trail.seen(s[1].t, s[1].t + 0.0001).unwrap();
        assert_eq!(second.resolver, resolver(2).ip());
        let whole = trail.seen(s[0].t, s[s.len() - 1].t + 1.0).unwrap();
        assert!(whole.changed, "two servers over the samples");
        assert_eq!(whole.resolver, resolver(1).ip(), "the last sample's");
    }

    /// 2026-10-03, on a development laptop: the system's resolvers were two
    /// IPv4 and two IPv6 addresses on a Wi-Fi with no IPv6 route. Two
    /// IPv4 queries lost across a network change moved the pool onto the
    /// first IPv6 resolver, whose every send the kernel refused ("Network
    /// is unreachable"), and a refusal never moved it on: the instrument
    /// read blocked for hours while both IPv4 resolvers answered. A
    /// resolver this machine cannot send to is passed over for the next,
    /// in the same sample; only every resolver refusing is a refusal.
    #[test]
    fn a_resolver_this_machine_cannot_send_to_is_passed_over_and_never_reads_blocked() {
        let c = control();
        let thread_c = c.clone();
        let v4 = [resolver(1), resolver(2)];
        let v6 =
            |last: u16| SocketAddr::from((Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, last), 53));
        let (v6a, v6b) = (v6(1), v6(2));
        let lost_left = Arc::new(Mutex::new(2u32));
        let left = lost_left.clone();
        let handle = std::thread::spawn(move || {
            run(
                thread_c,
                move || vec![v4[0], v4[1], v6a, v6b],
                move |to, query, _timeout| {
                    if to.is_ipv6() {
                        return Err(io::Error::from_raw_os_error(101));
                    }
                    let mut left = left.lock().unwrap();
                    if *left > 0 {
                        *left -= 1;
                        return Ok(None);
                    }
                    Ok(Some(answer_to(query, 0, &[Ipv4Addr::new(203, 0, 113, 10)])))
                },
                Note::unread(),
                || 0.0,
            )
        });
        wait_for_samples(&c, 6);
        c.stop();
        handle.join().unwrap();
        let s = samples(&c);
        assert!(s.len() >= 6, "{} samples: {s:?}", s.len());
        assert_eq!(s[0].rtt, None, "lost across the change");
        assert_eq!(s[1].rtt, None, "lost across the change");
        assert!(
            s[2..].iter().all(|x| x.rtt.is_some()),
            "past the IPv6 resolvers to an IPv4 one that answers: {s:?}"
        );
        assert!(c.blocked().is_none());
    }

    /// Every resolver refused: nothing can leave this machine for any of
    /// them, which is this machine's refusal, blocked after two samples as
    /// every probe reads.
    #[test]
    fn every_resolver_refused_is_this_machines_refusal() {
        let c = control();
        let thread_c = c.clone();
        let handle = std::thread::spawn(move || {
            run(
                thread_c,
                || vec![resolver(1), resolver(2)],
                |_, _, _| Err(io::Error::from_raw_os_error(101)),
                Note::unread(),
                || 0.0,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while c.blocked().is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        c.stop();
        handle.join().unwrap();
        assert!(c.blocked().is_some(), "every resolver refused");
        assert!(samples(&c).is_empty(), "a refusal is no sample");
    }

    #[test]
    fn with_no_resolver_the_loop_records_losses_rather_than_nothing() {
        let c = control();
        let thread_c = c.clone();
        let handle = std::thread::spawn(move || {
            run(
                thread_c,
                Vec::new,
                |_, _, _| panic!("nothing to ask"),
                Note::unread(),
                || 0.0,
            )
        });
        wait_for_samples(&c, 3);
        c.stop();
        handle.join().unwrap();
        let s = samples(&c);
        assert!(s.len() >= 3);
        assert!(s.iter().all(|s| s.rtt.is_none()), "{s:?}");
    }

    /// The real socket against a resolver on the loopback: an answer is
    /// timed, silence is a timeout by the deadline, and only the answer
    /// to this query's id counts.
    #[test]
    fn the_udp_exchange_times_an_answer_and_gives_up_at_the_deadline() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let addr = server.local_addr().unwrap();
        let answerer = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, from) = server.recv_from(&mut buf).unwrap();
            let q = buf[..n].to_vec();
            server
                .send_to(&answer_to(&q, 0, &[Ipv4Addr::new(203, 0, 113, 10)]), from)
                .unwrap();
            q
        });
        let q = build_query(0x4242, "www.example");
        let started = Instant::now();
        let wire = udp_exchange(addr, &q, Duration::from_secs(5)).unwrap();
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let bytes = wire.expect("an answer");
        assert_eq!(
            answerer.join().unwrap(),
            q,
            "the query as built reached the resolver"
        );
        let answer = parse_answer(&bytes, 0x4242, "www.example").unwrap();
        assert_eq!(answer.addr, Some(Ipv4Addr::new(203, 0, 113, 10)));
        assert!(ms < 5000.0);
        // A resolver that never answers: silence at the deadline, not a hang.
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        let started = Instant::now();
        let wire =
            udp_exchange(silent.local_addr().unwrap(), &q, Duration::from_millis(50)).unwrap();
        assert_eq!(wire, None);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "took {:?}",
            started.elapsed()
        );
        drop(silent);
    }
}
