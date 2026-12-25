//! A QUIC handshake instrument for the internet leg, observed before it
//! counts (2026-09-12; still observed since its comparison with TCP closed
//! on 2026-09-17 with TCP in the pool).
//!
//! One QUIC connection per sample, opened and closed, at the TCP
//! instrument's cadence. The reading is **the round trip from the client's
//! Initial to the first packet the server sends back**: the QUIC analogue
//! of the TCP instrument's SYN to SYN-ACK, and the same shape, so the two
//! can be compared minute by minute. It is deliberately not "handshake
//! complete": completion adds the server's TLS work and a second round
//! trip, which is real for an application but is not the network.
//!
//! # Which event is the reading
//!
//! quinn-proto is sans-I/O: this module owns the UDP socket and hands every
//! datagram to [`Endpoint::handle`]. The first datagram that call attributes
//! to our connection (`DatagramEvent::ConnectionEvent`) is the server's first
//! packet, whatever it carries — an Initial with the ServerHello, a Retry, a
//! Version Negotiation. A datagram the endpoint cannot attribute to the
//! connection (stray, garbage) is not an answer and is ignored. The time is
//! taken on this thread, from the instant before the first `send` to the
//! instant `recv` returned, so no timer of quinn's is in the number.
//!
//! # A resent Initial is a lost packet, never a latency
//!
//! The TCP instrument's rule (2026-09-10: a reply a timer rescued is the
//! timer plus a round trip, so a loss) applies unchanged. Two mechanisms
//! enforce it:
//!
//! - The deadline, [`DEADLINE_S`], is **below** the TCP instrument's
//!   retransmit margin and below the probe interval, so no sample this
//!   instrument records can ever be a timer plus a path: the first probe
//!   timeout quinn would fire (three times [`INITIAL_RTT`], about a second)
//!   lands past the deadline, and a reply that late is already a loss.
//! - Belt over braces: the loop counts the datagrams it sent before the
//!   server's first packet arrived. The first flight is captured right after
//!   `connect`; if more went out before the reply, a probe timeout fired and
//!   the Initial was sent again, and the sample is a loss even if a reply
//!   then came (tests force this with a short initial RTT and a relay that
//!   drops the first datagram).
//!
//! # What the socket is
//!
//! An ephemeral UDP client port, `connect`ed to the target so the kernel
//! filters what it delivers and reports ICMP errors. It accepts no inbound
//! connection and never listens for anything but the answer to its own
//! datagram, exactly like the ICMP datagram socket and the TCP client. The
//! TLS configuration is built once per probe thread (the platform verifier
//! is not free to construct) and is configuration, not connection state: no
//! session ticket, no connection id, no address validation token survives
//! from one sample to the next.

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::{Bytes, BytesMut};
use quinn_proto::crypto::rustls::QuicClientConfig;
use quinn_proto::{ClientConfig, DatagramEvent, Endpoint, EndpointConfig, TransportConfig, VarInt};

use super::{ProbeControl, wall_now};

/// Nothing back by then is a loss. Below the probe interval (one second),
/// and below the TCP instrument's `RETRANSMIT_MARGIN_MS`, so a sample from
/// here can never be a timer with a round trip on top.
pub const DEADLINE_S: f64 = 0.9;

/// quinn's own default, stated here because it matters: the first probe
/// timeout is roughly three times this, and that is what keeps a resent
/// Initial from ever completing inside [`DEADLINE_S`]. Tests shorten it to
/// force the retransmit path and prove the rule holds there too.
pub const INITIAL_RTT: Duration = Duration::from_millis(333);

/// The application protocol offered. Anchors that speak HTTP/3 answer it;
/// one that does not still sends its first packet before it can object.
pub const ALPN_H3: &[u8] = b"h3";

/// Inbound datagram buffer; a QUIC datagram is at most one path MTU.
const RECV_BUF: usize = 4096;

/// Where a `quic` instrument goes: the vetted address, the port, and the
/// name presented in the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub ip: std::net::IpAddr,
    pub port: u16,
    pub sni: String,
}

impl Target {
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::new(self.ip, self.port)
    }
}

/// Tunables the tests turn, held together so production has exactly one
/// way to set them.
#[derive(Clone, Debug)]
pub struct Params {
    pub deadline: Duration,
    pub initial_rtt: Duration,
}

impl Default for Params {
    fn default() -> Self {
        Params {
            deadline: Duration::from_secs_f64(DEADLINE_S),
            initial_rtt: INITIAL_RTT,
        }
    }
}

impl Params {
    /// The production tunables for an instrument probing every
    /// `interval_s`: the deadline is never allowed to reach the interval.
    pub fn for_interval(interval_s: f64) -> Params {
        let deadline = f64::min(DEADLINE_S, interval_s * 0.9).max(0.05);
        Params {
            deadline: Duration::from_secs_f64(deadline),
            ..Params::default()
        }
    }
}

/// Why a probe is a loss. Internal bookkeeping; on the wire every one of
/// these is `None`, a lost packet, and nothing more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Nothing came back by the deadline.
    Silent,
    /// The Initial had to be sent again before anything came back.
    Retransmitted,
    /// The kernel reported the target unreachable after the send: an ICMP
    /// port unreachable, typically, meaning nothing speaks QUIC there.
    Unreachable,
}

/// What one handshake was.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    /// The server's first packet arrived: a round trip, in milliseconds.
    Reply { rtt_ms: f64 },
    /// A lost packet.
    Lost(Why),
}

/// Losses by cause, kept for the log and the tests. Nothing here reaches
/// the wire (a measurement that reaches the wire must reach a person: the
/// day it does, it needs a place on the page).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub replies: u64,
    pub silent: u64,
    pub retransmitted: u64,
    pub unreachable: u64,
}

impl Counters {
    fn note(&mut self, outcome: &Outcome) {
        match outcome {
            Outcome::Reply { .. } => self.replies += 1,
            Outcome::Lost(Why::Silent) => self.silent += 1,
            Outcome::Lost(Why::Retransmitted) => self.retransmitted += 1,
            Outcome::Lost(Why::Unreachable) => self.unreachable += 1,
        }
    }
}

fn io_err<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

fn configure_tls(mut cfg: rustls::ClientConfig) -> Arc<rustls::ClientConfig> {
    cfg.alpn_protocols = vec![ALPN_H3.to_vec()];
    // No session resumption and no 0-RTT early data, matching
    // `http::platform_tls`, so every sample pays the same full handshake
    // (2026-12-05).
    cfg.resumption = rustls::client::Resumption::disabled();
    cfg.enable_early_data = false;
    Arc::new(cfg)
}

/// The TLS configuration production probes use: TLS 1.3 only (QUIC allows
/// nothing else), the platform's own trust store through the verifier the
/// uploads already use, `h3` offered, no session resumption, and early data
/// off.
pub fn platform_tls() -> io::Result<Arc<rustls::ClientConfig>> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(io_err)?
        .with_platform_verifier()
        .map_err(io_err)?
        .with_no_client_auth();
    Ok(configure_tls(cfg))
}

/// A client configuration for one connection.
fn client_config(tls: &Arc<rustls::ClientConfig>, params: &Params) -> io::Result<ClientConfig> {
    let crypto = QuicClientConfig::try_from(tls.clone()).map_err(io_err)?;
    let mut transport = TransportConfig::default();
    transport.initial_rtt(params.initial_rtt);
    let mut cfg = ClientConfig::new(Arc::new(crypto));
    cfg.transport_config(Arc::new(transport));
    Ok(cfg)
}

/// One handshake to `remote`, presenting `sni`. `Err` means this machine
/// could not put a datagram on the wire at all (the ICMP instrument's
/// "refused" case, which records no sample); `Ok` is a fact about the
/// network.
pub fn handshake(
    remote: SocketAddr,
    sni: &str,
    tls: &Arc<rustls::ClientConfig>,
    params: &Params,
) -> io::Result<Outcome> {
    let bind: SocketAddr = if remote.is_ipv4() {
        "0.0.0.0:0".parse().unwrap()
    } else {
        "[::]:0".parse().unwrap()
    };
    let sock = UdpSocket::bind(bind)?;
    sock.connect(remote)?;

    let cfg = client_config(tls, params)?;
    // No server config: this endpoint can only ever originate. MTU
    // discovery off: nothing after the first packet matters here, and the
    // first flight must stay exactly one datagram so a second one means a
    // retransmit.
    let mut endpoint = Endpoint::new(Arc::new(EndpointConfig::default()), None, false, None);
    let start = Instant::now();
    let (ch, mut conn) = endpoint.connect(start, cfg, remote, sni).map_err(io_err)?;

    let deadline = start + params.deadline;
    let mut out = Vec::with_capacity(RECV_BUF);
    let mut resp = Vec::with_capacity(RECV_BUF);
    let mut inbuf = [0u8; RECV_BUF];
    let mut sent: u32 = 0;
    let mut first_flight: Option<u32> = None;
    let mut first_send: Option<Instant> = None;

    loop {
        // Everything the connection wants on the wire, now.
        let now = Instant::now();
        out.clear();
        while let Some(t) = conn.poll_transmit(now, 1, &mut out) {
            if first_send.is_none() {
                first_send = Some(Instant::now());
            }
            sock.send(&out[..t.size])?;
            sent = sent.saturating_add(1);
            out.clear();
        }
        // The first drain after `connect` is the first flight; anything sent
        // later and before a reply is a retransmission.
        if first_flight.is_none() {
            first_flight = Some(sent);
        }
        while let Some(ev) = conn.poll_endpoint_events() {
            if let Some(cev) = endpoint.handle_event(ch, ev) {
                conn.handle_event(cev);
            }
        }

        let now = Instant::now();
        if now >= deadline {
            return Ok(Outcome::Lost(lost_why(sent, first_flight)));
        }
        let wait_until = conn
            .poll_timeout()
            .map(|t| t.min(deadline))
            .unwrap_or(deadline);
        let wait = wait_until.saturating_duration_since(now);
        if wait.is_zero() {
            conn.handle_timeout(now);
            continue;
        }
        sock.set_read_timeout(Some(wait))?;
        match sock.recv(&mut inbuf) {
            Ok(n) => {
                let now = Instant::now();
                resp.clear();
                match endpoint.handle(
                    now,
                    remote,
                    None,
                    None,
                    BytesMut::from(&inbuf[..n]),
                    &mut resp,
                ) {
                    Some(DatagramEvent::ConnectionEvent(..)) => {
                        let rtt = now.duration_since(first_send.unwrap_or(start));
                        let outcome = match lost_why_if_resent(sent, first_flight) {
                            Some(why) => Outcome::Lost(why),
                            None => Outcome::Reply {
                                rtt_ms: rtt.as_secs_f64() * 1000.0,
                            },
                        };
                        // Say goodbye: one CONNECTION_CLOSE, best effort, so
                        // the server does not hold state for a peer that has
                        // already learned what it came for. The packet itself
                        // is not read: that is a key exchange, half of what a
                        // probe cost, for a handshake nobody will finish.
                        conn.close(now, VarInt::from_u32(0), Bytes::new());
                        out.clear();
                        if let Some(t) = conn.poll_transmit(now, 1, &mut out) {
                            let _ = sock.send(&out[..t.size]);
                        }
                        return Ok(outcome);
                    }
                    Some(DatagramEvent::Response(t)) => {
                        let _ = sock.send(&resp[..t.size]);
                    }
                    // A client endpoint never accepts; a stray or undecodable
                    // datagram is not an answer.
                    Some(DatagramEvent::NewConnection(_)) | None => {}
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                let now = Instant::now();
                if now >= wait_until {
                    conn.handle_timeout(now);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
                return Ok(Outcome::Lost(Why::Unreachable));
            }
            Err(e) => return Err(e),
        }
    }
}

fn lost_why_if_resent(sent: u32, first_flight: Option<u32>) -> Option<Why> {
    (sent > first_flight.unwrap_or(1).max(1)).then_some(Why::Retransmitted)
}

fn lost_why(sent: u32, first_flight: Option<u32>) -> Why {
    lost_why_if_resent(sent, first_flight).unwrap_or(Why::Silent)
}

/// The probe loop: one handshake per interval, the verdict into the series.
pub fn run(
    remote: SocketAddr,
    sni: &str,
    control: ProbeControl,
    tls: Arc<rustls::ClientConfig>,
) -> Counters {
    let mut counters = Counters::default();
    while !control.stopped() {
        let t0 = Instant::now();
        let interval = control.interval();
        let params = Params::for_interval(interval);
        let started = wall_now();
        match handshake(remote, sni, &tls, &params) {
            Ok(outcome) => {
                // A datagram left this machine, so whatever follows is the
                // network's to explain.
                control.transmitted();
                counters.note(&outcome);
                match outcome {
                    Outcome::Reply { rtt_ms } => {
                        control.add(started, Some(crate::round::round_half_even(rtt_ms, 2)));
                    }
                    Outcome::Lost(_) => control.add(started, None),
                }
            }
            Err(e) => {
                if control.refused(started, &e.to_string()) {
                    log::warn!("quic probe to {remote}: cannot send: {e}");
                }
            }
        }
        let elapsed = t0.elapsed().as_secs_f64();
        control.sleep(Duration::from_secs_f64(f64::max(0.0, interval - elapsed)));
    }
    counters
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::series::Series;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread::JoinHandle;

    use quinn_proto::crypto::rustls::QuicServerConfig;
    use quinn_proto::{ConnectionHandle, ServerConfig};
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

    /// A self-signed certificate for `localhost`, trusted by the client
    /// side of the same pair and by nobody else.
    fn tls_pair() -> (Arc<rustls::ClientConfig>, Arc<ServerConfig>) {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_der: CertificateDer<'static> = cert.cert.der().clone();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));
        let provider = Arc::new(rustls::crypto::ring::default_provider());

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der.clone()).unwrap();
        let client = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let client = configure_tls(client);

        let mut server = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key)
            .unwrap();
        server.alpn_protocols = vec![ALPN_H3.to_vec()];
        let quic_server = QuicServerConfig::try_from(server).unwrap();
        (
            client,
            Arc::new(ServerConfig::with_crypto(Arc::new(quic_server))),
        )
    }

    /// A QUIC server on loopback, driven sans-I/O on its own thread, alive
    /// only for the test. This is the one place a listening socket exists.
    struct TestServer {
        addr: SocketAddr,
        /// Connections the client closed, as the server saw them end.
        closed: Arc<std::sync::atomic::AtomicUsize>,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl TestServer {
        fn start(server_cfg: Arc<ServerConfig>) -> TestServer {
            let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
            let addr = sock.local_addr().unwrap();
            sock.set_read_timeout(Some(Duration::from_millis(20)))
                .unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop2 = stop.clone();
            let closed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let closed2 = closed.clone();
            let thread = std::thread::spawn(move || {
                let mut endpoint = Endpoint::new(
                    Arc::new(EndpointConfig::default()),
                    Some(server_cfg),
                    false,
                    None,
                );
                let mut conns: HashMap<ConnectionHandle, quinn_proto::Connection> = HashMap::new();
                let mut inbuf = [0u8; RECV_BUF];
                let mut buf = Vec::with_capacity(RECV_BUF);
                while !stop2.load(Ordering::Relaxed) {
                    if let Ok((n, from)) = sock.recv_from(&mut inbuf) {
                        let now = Instant::now();
                        buf.clear();
                        match endpoint.handle(
                            now,
                            from,
                            None,
                            None,
                            BytesMut::from(&inbuf[..n]),
                            &mut buf,
                        ) {
                            Some(DatagramEvent::NewConnection(incoming)) => {
                                buf.clear();
                                if let Ok((ch, conn)) =
                                    endpoint.accept(incoming, now, &mut buf, None)
                                {
                                    conns.insert(ch, conn);
                                } else if !buf.is_empty() {
                                    let _ = sock.send_to(&buf, from);
                                }
                            }
                            Some(DatagramEvent::ConnectionEvent(ch, ev)) => {
                                if let Some(c) = conns.get_mut(&ch) {
                                    c.handle_event(ev);
                                }
                            }
                            Some(DatagramEvent::Response(t)) => {
                                let _ = sock.send_to(&buf[..t.size], t.destination);
                            }
                            None => {}
                        }
                    }
                    let now = Instant::now();
                    let mut gone = Vec::new();
                    for (ch, c) in conns.iter_mut() {
                        if c.poll_timeout().is_some_and(|t| t <= now) {
                            c.handle_timeout(now);
                        }
                        while let Some(ev) = c.poll_endpoint_events() {
                            if let Some(cev) = endpoint.handle_event(*ch, ev) {
                                c.handle_event(cev);
                            }
                        }
                        while let Some(ev) = c.poll() {
                            use quinn_proto::{ConnectionError, Event};
                            if let Event::ConnectionLost {
                                reason:
                                    ConnectionError::ConnectionClosed(_)
                                    | ConnectionError::ApplicationClosed(_),
                            } = ev
                            {
                                closed2.fetch_add(1, Ordering::SeqCst);
                            }
                        }
                        buf.clear();
                        while let Some(t) = c.poll_transmit(now, 1, &mut buf) {
                            let _ = sock.send_to(&buf[..t.size], t.destination);
                            buf.clear();
                        }
                        if c.is_drained() {
                            gone.push(*ch);
                        }
                    }
                    for ch in gone {
                        conns.remove(&ch);
                    }
                }
            });
            TestServer {
                addr,
                closed,
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// A UDP relay in front of the server that can drop or delay what the
    /// client sends, so the retransmit and deadline rules can be forced.
    struct Relay {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl Relay {
        /// `drop_first`: client datagrams to swallow before forwarding any;
        /// `delay`: added to every client datagram that is forwarded.
        fn start(server: SocketAddr, drop_first: usize, delay: Duration) -> Relay {
            let front = UdpSocket::bind("127.0.0.1:0").unwrap();
            let addr = front.local_addr().unwrap();
            front
                .set_read_timeout(Some(Duration::from_millis(10)))
                .unwrap();
            let back = UdpSocket::bind("127.0.0.1:0").unwrap();
            back.connect(server).unwrap();
            back.set_read_timeout(Some(Duration::from_millis(10)))
                .unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop2 = stop.clone();
            let thread = std::thread::spawn(move || {
                let mut client: Option<SocketAddr> = None;
                let mut dropped = 0usize;
                let mut queue: Vec<(Instant, Vec<u8>)> = Vec::new();
                let mut buf = [0u8; RECV_BUF];
                while !stop2.load(Ordering::Relaxed) {
                    if let Ok((n, from)) = front.recv_from(&mut buf) {
                        client = Some(from);
                        if dropped < drop_first {
                            dropped += 1;
                        } else {
                            queue.push((Instant::now() + delay, buf[..n].to_vec()));
                        }
                    }
                    let now = Instant::now();
                    let (due, later): (Vec<_>, Vec<_>) =
                        queue.drain(..).partition(|(at, _)| *at <= now);
                    for (_, d) in due {
                        let _ = back.send(&d);
                    }
                    queue = later;
                    if let Ok(n) = back.recv(&mut buf) {
                        if let Some(c) = client {
                            let _ = front.send_to(&buf[..n], c);
                        }
                    }
                }
            });
            Relay {
                addr,
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for Relay {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// Two handshakes reusing one client TLS config against `TestServer`:
    /// even after the first connection completes and the server issues a
    /// TLS 1.3 session ticket, the second handshake must be a full handshake
    /// (never offering a cached ticket for resumption) (2026-12-05).
    #[test]
    fn a_second_handshake_never_resumes_a_previous_session() {
        use rustls::server::ProducesTickets;
        use std::sync::atomic::AtomicUsize;

        #[derive(Debug)]
        struct CountingTicketer {
            inner: Arc<dyn ProducesTickets>,
            encrypted: Arc<AtomicUsize>,
            decrypted: Arc<AtomicUsize>,
        }
        impl ProducesTickets for CountingTicketer {
            fn enabled(&self) -> bool {
                self.inner.enabled()
            }
            fn lifetime(&self) -> u32 {
                self.inner.lifetime()
            }
            fn encrypt(&self, plain: &[u8]) -> Option<Vec<u8>> {
                let out = self.inner.encrypt(plain)?;
                self.encrypted.fetch_add(1, Ordering::SeqCst);
                Some(out)
            }
            fn decrypt(&self, cipher: &[u8]) -> Option<Vec<u8>> {
                self.decrypted.fetch_add(1, Ordering::SeqCst);
                self.inner.decrypt(cipher)
            }
        }

        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let cert_der: CertificateDer<'static> = cert.cert.der().clone();
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));
        let provider = Arc::new(rustls::crypto::ring::default_provider());

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der.clone()).unwrap();
        let raw_client = rustls::ClientConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let client = configure_tls(raw_client);

        let encrypted = Arc::new(AtomicUsize::new(0));
        let decrypted = Arc::new(AtomicUsize::new(0));
        let mut server_tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der], key)
            .unwrap();
        server_tls.alpn_protocols = vec![ALPN_H3.to_vec()];
        server_tls.ticketer = Arc::new(CountingTicketer {
            inner: rustls::crypto::ring::Ticketer::new().unwrap(),
            encrypted: encrypted.clone(),
            decrypted: decrypted.clone(),
        });
        let server_cfg = Arc::new(ServerConfig::with_crypto(Arc::new(
            QuicServerConfig::try_from(server_tls).unwrap(),
        )));
        let server = TestServer::start(server_cfg);

        // Drive handshake 1 to completion so the server issues a TLS 1.3
        // NewSessionTicket and the client receives it.
        let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        sock.connect(server.addr).unwrap();
        sock.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut endpoint = Endpoint::new(Arc::new(EndpointConfig::default()), None, false, None);
        let cfg = client_config(&client, &Params::default()).unwrap();
        let (ch, mut conn) = endpoint
            .connect(Instant::now(), cfg, server.addr, "localhost")
            .unwrap();
        let mut out = Vec::with_capacity(RECV_BUF);
        let mut resp = Vec::with_capacity(RECV_BUF);
        let mut inbuf = [0u8; RECV_BUF];
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got_post_handshake = false;
        while Instant::now() < deadline {
            let now = Instant::now();
            out.clear();
            while let Some(t) = conn.poll_transmit(now, 1, &mut out) {
                let _ = sock.send(&out[..t.size]);
                out.clear();
            }
            while let Some(ev) = conn.poll_endpoint_events() {
                if let Some(cev) = endpoint.handle_event(ch, ev) {
                    conn.handle_event(cev);
                }
            }
            while conn.poll().is_some() {}
            if got_post_handshake {
                break;
            }
            if let Ok(n) = sock.recv(&mut inbuf) {
                resp.clear();
                if let Some(DatagramEvent::ConnectionEvent(_, ev)) = endpoint.handle(
                    Instant::now(),
                    server.addr,
                    None,
                    None,
                    BytesMut::from(&inbuf[..n]),
                    &mut resp,
                ) {
                    let was_connected = !conn.is_handshaking();
                    conn.handle_event(ev);
                    if was_connected && encrypted.load(Ordering::SeqCst) > 0 {
                        got_post_handshake = true;
                    }
                }
            }
        }
        assert!(
            encrypted.load(Ordering::SeqCst) > 0 && got_post_handshake,
            "server must issue and client must read a NewSessionTicket on handshake 1"
        );
        drop(conn);
        drop(sock);

        // Handshake 2 through the real probe entry point: must not offer the ticket.
        let out2 = handshake(server.addr, "localhost", &client, &Params::default()).unwrap();
        assert!(matches!(out2, Outcome::Reply { .. }), "{out2:?}");
        assert_eq!(
            decrypted.load(Ordering::SeqCst),
            0,
            "second QUIC handshake offered a session ticket for resumption"
        );
        assert!(
            !platform_tls().unwrap().enable_early_data,
            "0-RTT early data must stay off"
        );
    }

    #[test]
    fn a_healthy_handshake_is_a_round_trip() {
        let (client, server_cfg) = tls_pair();
        let server = TestServer::start(server_cfg);
        let out = handshake(server.addr, "localhost", &client, &Params::default()).unwrap();
        match out {
            Outcome::Reply { rtt_ms } => {
                assert!(
                    rtt_ms > 0.0 && rtt_ms < 500.0,
                    "loopback round trip: {rtt_ms} ms"
                )
            }
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    /// The goodbye is sent before the reply is read, under the first
    /// packet's keys: the server has to take it, or it would hold the
    /// connection and resend its flight to nobody.
    #[test]
    fn the_server_hears_the_goodbye_of_every_probe() {
        let (client, server_cfg) = tls_pair();
        let server = TestServer::start(server_cfg);
        for _ in 0..5 {
            let out = handshake(server.addr, "localhost", &client, &Params::default()).unwrap();
            assert!(matches!(out, Outcome::Reply { .. }), "{out:?}");
        }
        let until = Instant::now() + Duration::from_secs(5);
        while server.closed.load(Ordering::SeqCst) < 5 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(server.closed.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn a_silent_server_is_a_loss_with_no_latency_and_never_waits_past_the_deadline() {
        let (client, _) = tls_pair();
        // A socket that reads and never answers.
        let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
        // A long initial round trip puts quinn's own timer, the first probe
        // timeout at about three of them, three seconds out: a loop that
        // waited for it instead of the deadline would take that long, and
        // resend the Initial (a loss `Retransmitted`, not `Silent`).
        let params = Params {
            deadline: Duration::from_millis(300),
            initial_rtt: Duration::from_secs(1),
        };
        let t0 = Instant::now();
        let out = handshake(silent.local_addr().unwrap(), "localhost", &client, &params).unwrap();
        let took = t0.elapsed();
        assert_eq!(out, Outcome::Lost(Why::Silent));
        assert!(took >= params.deadline, "gave up early: {took:?}");
        // Real time on a real socket: the bound is the timer it guards
        // against, with room for a loaded runner's scheduling (CI's Windows
        // runner read 511 ms against a 450 ms bound once, 2026-12-10).
        assert!(
            took < params.deadline + Duration::from_millis(700),
            "overran the deadline: {took:?}"
        );
    }

    #[test]
    fn an_initial_the_client_had_to_resend_is_a_lost_packet_even_when_a_reply_follows() {
        let (client, server_cfg) = tls_pair();
        let server = TestServer::start(server_cfg);
        // Swallow the first Initial; forward the retransmit.
        let relay = Relay::start(server.addr, 1, Duration::ZERO);
        // A short initial RTT so the probe timeout fires well inside the
        // deadline, which is what the production deadline forbids on
        // purpose; here it is forced to prove the rule.
        let params = Params {
            deadline: Duration::from_millis(900),
            initial_rtt: Duration::from_millis(20),
        };
        let out = handshake(relay.addr, "localhost", &client, &params).unwrap();
        assert_eq!(
            out,
            Outcome::Lost(Why::Retransmitted),
            "a handshake rescued by a probe timeout is a loss, not a latency"
        );
    }

    #[test]
    fn a_reply_after_the_deadline_is_a_loss_and_the_sample_is_bounded_by_the_deadline() {
        let (client, server_cfg) = tls_pair();
        let server = TestServer::start(server_cfg);
        // The reply comes 1.5 s after the deadline's 0.2 s, and quinn's
        // first probe timeout about 3 s after the send: waiting for either
        // takes far longer than a loaded runner's scheduling adds.
        let relay = Relay::start(server.addr, 0, Duration::from_millis(1500));
        let params = Params {
            deadline: Duration::from_millis(200),
            initial_rtt: Duration::from_secs(1),
        };
        let t0 = Instant::now();
        let out = handshake(relay.addr, "localhost", &client, &params).unwrap();
        let took = t0.elapsed();
        assert!(matches!(out, Outcome::Lost(_)), "{out:?}");
        assert!(took >= params.deadline, "gave up early: {took:?}");
        assert!(
            took < params.deadline + Duration::from_millis(700),
            "waited for the late reply: {took:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_port_nobody_listens_on_is_a_loss_not_a_refused_send() {
        let (client, _) = tls_pair();
        // Bind and drop: the port is closed again, and Linux answers the
        // Initial with ICMP port unreachable, which a connected socket
        // reports as ECONNREFUSED.
        let closed = UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let out = handshake(closed, "localhost", &client, &Params::default()).unwrap();
        assert!(
            matches!(
                out,
                Outcome::Lost(Why::Unreachable) | Outcome::Lost(Why::Silent)
            ),
            "{out:?}"
        );
    }

    #[test]
    fn the_production_deadline_sits_below_the_interval_and_the_tcp_margin() {
        // Both hold at compile time; a change to either constant fails the build.
        const {
            assert!(DEADLINE_S < 1.0, "below the TCP-cadence interval");
            assert!(
                DEADLINE_S * 1000.0 <= super::super::tcp::RETRANSMIT_MARGIN_MS,
                "a QUIC sample can never be a timer plus a path"
            );
        }
        // And the first probe timeout quinn would fire is past it.
        assert!(INITIAL_RTT.as_secs_f64() * 3.0 > DEADLINE_S);
        assert_eq!(
            Params::for_interval(1.0).deadline,
            Duration::from_secs_f64(DEADLINE_S)
        );
        assert!(Params::for_interval(0.5).deadline < Duration::from_millis(500));
    }

    #[test]
    fn lost_why_reads_the_datagram_count_not_the_clock() {
        assert_eq!(lost_why(1, Some(1)), Why::Silent);
        assert_eq!(lost_why(2, Some(1)), Why::Retransmitted);
        assert_eq!(
            lost_why(0, None),
            Why::Silent,
            "nothing sent is silence, not a resend"
        );
        assert_eq!(lost_why_if_resent(1, Some(1)), None);
    }

    #[test]
    fn the_loop_records_replies_as_latency_and_stops_when_told() {
        let (client, server_cfg) = tls_pair();
        let server = TestServer::start(server_cfg);
        let series = Arc::new(Mutex::new(Series::new(60.0)));
        let control = ProbeControl::new(series.clone(), 0.05, Arc::new(AtomicBool::new(false)));
        let (c, addr) = (control.clone(), server.addr);
        let h = std::thread::spawn(move || run(addr, "localhost", c, client));
        // Two samples, then stop.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if series.lock().unwrap().since(60.0, wall_now()).len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        control.stop();
        let counters = h.join().unwrap();
        let samples = series.lock().unwrap().since(60.0, wall_now());
        assert!(samples.len() >= 2, "{} sample(s)", samples.len());
        assert!(
            samples.iter().all(|s| s.rtt.is_some()),
            "every sample a reply: {samples:?}"
        );
        assert!(counters.replies >= 2 && counters.silent == 0 && counters.retransmitted == 0);
    }

    /// Run by hand against the real anchors (`cargo test -p hopsense-core
    /// quic::tests::anchors -- --ignored --nocapture`); the network is not
    /// a test dependency.
    #[test]
    #[ignore]
    fn anchors_answer_quic_on_udp_443() {
        let tls = platform_tls().unwrap();
        for (addr, sni) in [("8.8.8.8:443", "dns.google"), ("1.1.1.1:443", "1.1.1.1")] {
            let out = handshake(addr.parse().unwrap(), sni, &tls, &Params::default()).unwrap();
            eprintln!("{sni} at {addr}: {out:?}");
            assert!(matches!(out, Outcome::Reply { .. }), "{sni}: {out:?}");
        }
    }
}
