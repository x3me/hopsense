//! A small HTTPS request on a fresh connection, timed by phase (`http`,
//! 2026-09-13): the TCP connect, the TLS handshake, and the wait from the
//! request written to the first response byte. Their sum from the connect's
//! start to that byte is the instrument's figure, "time to first byte" —
//! what the first request of a page to a site feels before any content.
//! Observed only; it enters no leg, pillar or index
//! (`design/dns.md`).
//!
//! Every sample is a new TCP connection and a full TLS handshake: no
//! keep-alive, no connection pool and no session resumption, so no sample
//! borrows a previous one's work and the series means one thing. Name
//! resolution is excluded: the instrument connects to the address vetted at
//! the last rebuild, and resolution is the `dns` instrument's job. The body
//! is never read past the status line, the read is capped, and redirects
//! are not followed — a `3xx` is not the answer the target was declared
//! for, so it is a loss like any other status outside `2xx`.
//!
//! What counts as a loss: a connect or TLS failure, no response by the
//! deadline, a malformed status line, a status outside 200..=299. A connect
//! the kernel rescued with a SYN retransmit is a loss by the TCP
//! instrument's relative rule; with no baseline yet, a connect past that
//! rule's floor is neither latency nor loss: a kernel timer is not a
//! measurement.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::tcp::{Retransmits, Verdict};
use super::{ProbeControl, SharedSeries, wall_now};

/// One request a minute. Each is a full TLS handshake to a CDN edge, a few
/// kilobytes: about ten megabytes a day, where one every five seconds would
/// be over a hundred. A minute's figure is then one request, which is what
/// the chart draws and what the hour's percentiles are taken over.
pub const HTTP_PROBE_INTERVAL_S: f64 = 60.0;
/// The connect's own deadline.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Every read and write after the connect.
pub const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// The most of the response ever read: the status line and a little of
/// what follows, never the body.
pub const MAX_READ_BYTES: usize = 1024;
/// The longest path a configuration may name.
pub const MAX_PATH_LEN: usize = 256;

/// Where one instrument points.
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    /// The vetted address: what was checked is what is used.
    pub ip: IpAddr,
    pub port: u16,
    /// The name presented in TLS and sent as `Host`.
    pub host: String,
    /// The request path, starting with `/`.
    pub path: String,
}

impl Target {
    pub fn addr(&self) -> SocketAddr {
        SocketAddr::new(self.ip, self.port)
    }
}

/// Why a path cannot be requested, or `Ok`: it starts with `/`, is short,
/// and has no whitespace or control characters that could split a request.
pub fn valid_path(path: &str) -> Result<(), &'static str> {
    if !path.starts_with('/') {
        return Err("a path starts with /");
    }
    if path.len() > MAX_PATH_LEN {
        return Err("a path is at most 256 characters");
    }
    if path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("a path has no whitespace or control characters");
    }
    Ok(())
}

/// The durations of one completed request, milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Phases {
    pub connect_ms: f64,
    pub tls_ms: f64,
    /// Request written to the first response byte.
    pub wait_ms: f64,
    /// Connect start to the first response byte: the three above.
    pub total_ms: f64,
}

/// Why a request produced no figure.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    Connect,
    Tls,
    Send,
    NoResponse,
    Malformed,
    Status(u16),
}

/// The steps of one request, so the timing is tested without a network.
pub trait Session {
    fn connect(&mut self) -> io::Result<()>;
    fn tls(&mut self) -> io::Result<()>;
    fn send(&mut self) -> io::Result<()>;
    /// Returns when the first byte of the response has arrived.
    fn first_byte(&mut self) -> io::Result<()>;
    /// The status line, read no further than [`MAX_READ_BYTES`].
    fn status_line(&mut self) -> io::Result<Vec<u8>>;
}

/// The status code of `HTTP/1.x NNN ...`, or `None`. Only the first line is
/// read, and only as far as the cap.
pub fn parse_status(bytes: &[u8]) -> Option<u16> {
    let bytes = &bytes[..bytes.len().min(MAX_READ_BYTES)];
    let end = bytes.windows(2).position(|w| w == b"\r\n")?;
    let line = std::str::from_utf8(&bytes[..end]).ok()?;
    let mut parts = line.splitn(3, ' ');
    let version = parts.next()?;
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return None;
    }
    let code = parts.next()?;
    if code.len() != 3 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let code: u16 = code.parse().ok()?;
    (100..=599).contains(&code).then_some(code)
}

/// One request, timed. `now_ms` is a monotonic clock in milliseconds.
pub fn sample(session: &mut dyn Session, now_ms: &dyn Fn() -> f64) -> Result<Phases, Failure> {
    let t0 = now_ms();
    session.connect().map_err(|_| Failure::Connect)?;
    let t1 = now_ms();
    session.tls().map_err(|_| Failure::Tls)?;
    let t2 = now_ms();
    session.send().map_err(|_| Failure::Send)?;
    let t3 = now_ms();
    session.first_byte().map_err(|_| Failure::NoResponse)?;
    let t4 = now_ms();
    let line = session.status_line().map_err(|_| Failure::Malformed)?;
    let code = parse_status(&line).ok_or(Failure::Malformed)?;
    if !(200..=299).contains(&code) {
        return Err(Failure::Status(code));
    }
    Ok(Phases {
        connect_ms: t1 - t0,
        tls_ms: t2 - t1,
        wait_ms: t4 - t3,
        total_ms: (t1 - t0) + (t2 - t1) + (t4 - t3),
    })
}

/// The phases' own series, beside the instrument's total.
#[derive(Clone)]
pub struct PhaseSeries {
    pub connect: SharedSeries,
    pub tls: SharedSeries,
    pub wait: SharedSeries,
}

impl PhaseSeries {
    pub fn new() -> PhaseSeries {
        let s = || Arc::new(Mutex::new(crate::series::Series::default()));
        PhaseSeries {
            connect: s(),
            tls: s(),
            wait: s(),
        }
    }
    /// `(name, series)` in wire order.
    /// Forget every phase sample, at a seam (`design/unwatched-time.md`).
    pub fn clear(&self) {
        for s in [&self.connect, &self.tls, &self.wait] {
            if let Ok(mut s) = s.lock() {
                s.clear();
            }
        }
    }

    pub fn named(&self) -> [(&'static str, &SharedSeries); 3] {
        [
            ("connect", &self.connect),
            ("tls", &self.tls),
            ("wait", &self.wait),
        ]
    }
}

impl Default for PhaseSeries {
    fn default() -> Self {
        PhaseSeries::new()
    }
}

/// What the series receive for one request: `None` records nothing, and
/// `Some(None)` a loss in the total; phases are recorded only with a total.
pub fn record(
    seen: &mut Retransmits,
    t: f64,
    r: &Result<Phases, Failure>,
) -> Option<Option<Phases>> {
    match r {
        Err(Failure::Connect) => {
            seen.observe_timeout(t);
            Some(None)
        }
        Err(_) => Some(None),
        Ok(p) => {
            let round = |v: f64| crate::round::round_half_even(v, 2);
            let p = Phases {
                connect_ms: round(p.connect_ms),
                tls_ms: round(p.tls_ms),
                wait_ms: round(p.wait_ms),
                total_ms: round(p.total_ms),
            };
            match seen.observe(t, p.connect_ms) {
                Verdict::Reply => Some(Some(p)),
                Verdict::Retransmit => Some(None),
                Verdict::Unknown => None,
            }
        }
    }
}

fn io_err<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

/// TLS for these requests: the platform trust store through the verifier
/// the uploads already use, TLS 1.2 or 1.3 as the server chooses,
/// `http/1.1` offered, and **no session resumption**, so every sample pays
/// the full handshake a first visit pays.
pub fn platform_tls() -> io::Result<Arc<rustls::ClientConfig>> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io_err)?
        .with_platform_verifier()
        .map_err(io_err)?
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    cfg.resumption = rustls::client::Resumption::disabled();
    Ok(Arc::new(cfg))
}

/// A byte counter around the socket, for the data-use record.
struct Counted {
    inner: TcpStream,
    read: Arc<AtomicU64>,
    written: Arc<AtomicU64>,
}

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

impl Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// The real request: a TCP socket, rustls, HTTP/1.1, `Connection: close`.
pub struct RealSession {
    target: Target,
    tls: Arc<rustls::ClientConfig>,
    user_agent: String,
    sock: Option<Counted>,
    conn: Option<rustls::ClientConnection>,
    buf: Vec<u8>,
    pub bytes_read: Arc<AtomicU64>,
    pub bytes_written: Arc<AtomicU64>,
}

impl RealSession {
    pub fn new(target: Target, tls: Arc<rustls::ClientConfig>, user_agent: &str) -> RealSession {
        RealSession {
            target,
            tls,
            user_agent: user_agent.into(),
            sock: None,
            conn: None,
            buf: Vec::with_capacity(MAX_READ_BYTES),
            bytes_read: Arc::new(AtomicU64::new(0)),
            bytes_written: Arc::new(AtomicU64::new(0)),
        }
    }

    fn parts(&mut self) -> io::Result<(&mut rustls::ClientConnection, &mut Counted)> {
        match (self.conn.as_mut(), self.sock.as_mut()) {
            (Some(c), Some(s)) => Ok((c, s)),
            _ => Err(io::Error::other("not connected")),
        }
    }

    /// Read plaintext into the buffer until it holds at least one byte
    /// more than `have`, or the cap.
    fn read_more(&mut self, have: usize) -> io::Result<()> {
        let mut chunk = [0u8; MAX_READ_BYTES];
        loop {
            if self.buf.len() >= MAX_READ_BYTES {
                return Ok(());
            }
            let room = MAX_READ_BYTES - self.buf.len();
            let (conn, sock) = self.parts()?;
            let n = rustls::Stream::new(conn, sock).read(&mut chunk[..room])?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
            }
            self.buf.extend_from_slice(&chunk[..n]);
            if self.buf.len() > have {
                return Ok(());
            }
        }
    }
}

impl Session for RealSession {
    fn connect(&mut self) -> io::Result<()> {
        let s = TcpStream::connect_timeout(&self.target.addr(), CONNECT_TIMEOUT)?;
        s.set_read_timeout(Some(IO_TIMEOUT))?;
        s.set_write_timeout(Some(IO_TIMEOUT))?;
        s.set_nodelay(true)?;
        self.sock = Some(Counted {
            inner: s,
            read: self.bytes_read.clone(),
            written: self.bytes_written.clone(),
        });
        Ok(())
    }

    fn tls(&mut self) -> io::Result<()> {
        let name =
            rustls::pki_types::ServerName::try_from(self.target.host.clone()).map_err(io_err)?;
        self.conn = Some(rustls::ClientConnection::new(self.tls.clone(), name).map_err(io_err)?);
        let (conn, sock) = self.parts()?;
        while conn.is_handshaking() {
            conn.complete_io(sock)?;
        }
        Ok(())
    }

    fn send(&mut self) -> io::Result<()> {
        let req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            self.target.path, self.target.host, self.user_agent
        );
        let (conn, sock) = self.parts()?;
        let mut stream = rustls::Stream::new(conn, sock);
        stream.write_all(req.as_bytes())?;
        stream.flush()
    }

    fn first_byte(&mut self) -> io::Result<()> {
        self.read_more(0)
    }

    fn status_line(&mut self) -> io::Result<Vec<u8>> {
        while !self.buf.windows(2).any(|w| w == b"\r\n") && self.buf.len() < MAX_READ_BYTES {
            let have = self.buf.len();
            self.read_more(have)?;
        }
        Ok(self.buf.clone())
    }
}

impl Drop for RealSession {
    fn drop(&mut self) {
        // Closed, never reused: the next sample opens its own.
        if let (Some(conn), Some(sock)) = (self.conn.as_mut(), self.sock.as_mut()) {
            conn.send_close_notify();
            let _ = conn.write_tls(sock);
        }
    }
}

/// One request to `target` on a fresh connection.
pub fn fetch(
    target: &Target,
    tls: &Arc<rustls::ClientConfig>,
    user_agent: &str,
) -> Result<Phases, Failure> {
    let origin = Instant::now();
    let now_ms = || origin.elapsed().as_secs_f64() * 1000.0;
    let mut session = RealSession::new(target.clone(), tls.clone(), user_agent);
    sample(&mut session, &now_ms)
}

pub fn run(
    target: Target,
    tls: Arc<rustls::ClientConfig>,
    user_agent: String,
    control: ProbeControl,
    phases: PhaseSeries,
) {
    let mut seen = Retransmits::new();
    while !control.stopped() {
        let t0 = Instant::now();
        let started = wall_now();
        let r = fetch(&target, &tls, &user_agent);
        if let Some(recorded) = record(&mut seen, started, &r) {
            match recorded {
                None => control.add(started, None),
                Some(p) => {
                    control.add(started, Some(p.total_ms));
                    let loaded = control.is_loaded();
                    for (s, v) in [
                        (&phases.connect, p.connect_ms),
                        (&phases.tls, p.tls_ms),
                        (&phases.wait, p.wait_ms),
                    ] {
                        if let Ok(mut s) = s.lock() {
                            s.add(started, Some(v), loaded);
                        }
                    }
                }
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
    use std::cell::Cell;

    /// A scripted request: each step advances the shared clock and may fail.
    struct Fake<'a> {
        clock: &'a Cell<f64>,
        connect: (f64, bool),
        tls: (f64, bool),
        send: bool,
        wait: (f64, bool),
        line: &'static [u8],
    }

    impl Session for Fake<'_> {
        fn connect(&mut self) -> io::Result<()> {
            self.clock.set(self.clock.get() + self.connect.0);
            if self.connect.1 {
                Ok(())
            } else {
                Err(io::Error::other("refused"))
            }
        }
        fn tls(&mut self) -> io::Result<()> {
            self.clock.set(self.clock.get() + self.tls.0);
            if self.tls.1 {
                Ok(())
            } else {
                Err(io::Error::other("bad certificate"))
            }
        }
        fn send(&mut self) -> io::Result<()> {
            self.clock.set(self.clock.get() + 0.3);
            if self.send {
                Ok(())
            } else {
                Err(io::Error::other("reset"))
            }
        }
        fn first_byte(&mut self) -> io::Result<()> {
            self.clock.set(self.clock.get() + self.wait.0);
            if self.wait.1 {
                Ok(())
            } else {
                Err(io::Error::other("timed out"))
            }
        }
        fn status_line(&mut self) -> io::Result<Vec<u8>> {
            // Reading the rest of the line is not part of any phase.
            self.clock.set(self.clock.get() + 50.0);
            Ok(self.line.to_vec())
        }
    }

    fn fake(clock: &Cell<f64>) -> Fake<'_> {
        Fake {
            clock,
            connect: (9.0, true),
            tls: (21.0, true),
            send: true,
            wait: (34.0, true),
            line: b"HTTP/1.1 200 OK\r\n",
        }
    }

    #[test]
    fn the_phases_add_up_to_the_first_byte_and_nothing_after_it_is_timed() {
        let clock = Cell::new(5_000.0);
        let mut s = fake(&clock);
        let p = sample(&mut s, &|| clock.get()).unwrap();
        assert_eq!(p.connect_ms, 9.0);
        assert_eq!(p.tls_ms, 21.0);
        assert_eq!(p.wait_ms, 34.0);
        // The request's own write (0.3 ms) is in neither the TLS nor the wait
        // phase, and the status line's read (50 ms) is in nothing.
        assert_eq!(p.total_ms, 64.0);
        assert!(p.total_ms >= p.connect_ms + p.tls_ms);
    }

    #[test]
    fn every_failure_is_a_loss_and_a_redirect_is_not_an_answer() {
        let clock = Cell::new(0.0);
        let now = || clock.get();
        let mut s = fake(&clock);
        s.connect.1 = false;
        assert_eq!(sample(&mut s, &now), Err(Failure::Connect));
        let mut s = fake(&clock);
        s.tls.1 = false;
        assert_eq!(sample(&mut s, &now), Err(Failure::Tls));
        let mut s = fake(&clock);
        s.send = false;
        assert_eq!(sample(&mut s, &now), Err(Failure::Send));
        let mut s = fake(&clock);
        s.wait.1 = false;
        assert_eq!(sample(&mut s, &now), Err(Failure::NoResponse));
        for (line, want) in [
            (
                &b"HTTP/1.1 301 Moved Permanently\r\n"[..],
                Failure::Status(301),
            ),
            (
                &b"HTTP/1.1 503 Service Unavailable\r\n"[..],
                Failure::Status(503),
            ),
            (&b"<html>portal</html>"[..], Failure::Malformed),
        ] {
            let mut s = fake(&clock);
            s.line = line;
            assert_eq!(sample(&mut s, &now), Err(want));
        }
        let mut seen = Retransmits::new();
        assert_eq!(record(&mut seen, 1.0, &Err(Failure::Tls)), Some(None));
    }

    // A far target's host answers `/far` with 204 and no body
    // (2026-10-17): an answer like any 2xx, timed to its first byte.
    #[test]
    fn a_no_content_answer_is_an_answer() {
        let clock = Cell::new(0.0);
        let mut s = fake(&clock);
        s.line = b"HTTP/1.1 204 No Content\r\nCache-Control: no-store\r\n\r\n";
        let p = sample(&mut s, &|| clock.get()).unwrap();
        assert_eq!(p.total_ms, 64.0);
    }

    #[test]
    fn a_connect_rescued_by_a_syn_retransmit_is_a_loss_not_a_slow_first_byte() {
        let mut seen = Retransmits::new();
        let ok = |connect_ms: f64| {
            Ok(Phases {
                connect_ms,
                tls_ms: 20.0,
                wait_ms: 30.0,
                total_ms: connect_ms + 50.0,
            })
        };
        for i in 0..10 {
            assert!(matches!(
                record(&mut seen, i as f64, &ok(8.0)),
                Some(Some(_))
            ));
        }
        assert_eq!(record(&mut seen, 20.0, &ok(1008.0)), Some(None));
        // No baseline at all: past the floor is neither.
        let mut fresh = Retransmits::new();
        assert_eq!(record(&mut fresh, 0.0, &ok(1008.0)), None);
        assert!(matches!(record(&mut fresh, 0.0, &ok(40.0)), Some(Some(_))));
    }

    #[test]
    fn the_status_line_parser_takes_only_a_well_formed_first_line() {
        assert_eq!(parse_status(b"HTTP/1.1 200 OK\r\nServer: x\r\n"), Some(200));
        assert_eq!(parse_status(b"HTTP/1.0 204 No Content\r\n"), Some(204));
        for bad in [
            &b"HTTP/1.1 200 OK"[..],
            b"HTTP/2 200\r\n",
            b"HTTP/1.1 20 OK\r\n",
            b"HTTP/1.1 2000 OK\r\n",
            b"HTTP/1.1 999 Nope\r\n",
            b"HTTP/1.1 abc OK\r\n",
            b"\r\n",
            b"",
        ] {
            assert_eq!(
                parse_status(bad),
                None,
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
        // A status line past the read cap is not found.
        let mut long = b"HTTP/1.1 200 ".to_vec();
        long.extend(std::iter::repeat_n(b'x', MAX_READ_BYTES));
        long.extend_from_slice(b"\r\n");
        assert_eq!(parse_status(&long), None);
    }

    #[test]
    fn a_path_cannot_smuggle_a_second_request() {
        assert!(valid_path("/cdn-cgi/trace").is_ok());
        for bad in ["", "cdn-cgi/trace", "/a b", "/a\r\nHost: x", "/\t"] {
            assert!(valid_path(bad).is_err(), "{bad:?}");
        }
        assert!(valid_path(&format!("/{}", "a".repeat(MAX_PATH_LEN))).is_err());
    }

    proptest::proptest! {
        #[test]
        fn the_status_parser_never_panics_and_only_returns_real_codes(bytes in proptest::collection::vec(proptest::num::u8::ANY, 0..2048)) {
            if let Some(code) = parse_status(&bytes) {
                proptest::prop_assert!((100..=599).contains(&code));
            }
        }
    }

    /// Against the real target, from a developer's machine:
    /// `cargo test -p hopsense-core --lib http::tests::the_trace_answers -- --ignored --nocapture`
    #[test]
    #[ignore = "network"]
    fn the_trace_answers() {
        use std::net::ToSocketAddrs;
        let host = "speed.cloudflare.com";
        let ip = (host, 443).to_socket_addrs().unwrap().next().unwrap().ip();
        let tls = platform_tls().unwrap();
        for _ in 0..5 {
            let target = Target {
                ip,
                port: 443,
                host: host.into(),
                path: "/cdn-cgi/trace".into(),
            };
            let origin = Instant::now();
            let now_ms = || origin.elapsed().as_secs_f64() * 1000.0;
            let mut s = RealSession::new(target, tls.clone(), "hopsense-agent/test");
            let r = sample(&mut s, &now_ms);
            let (rx, tx) = (
                s.bytes_read.load(Ordering::Relaxed),
                s.bytes_written.load(Ordering::Relaxed),
            );
            drop(s);
            println!("{r:?} read {rx} B written {tx} B");
        }
    }
}
