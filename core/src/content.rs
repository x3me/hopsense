//! The content check: a short parallel download and three rounds of small
//! parallel uploads, on a schedule, small enough to be honest about the connection without being
//! a burden on it. Port of `nexthopd/speedtest.py::content_test` (0.2.26)
//! with the transport behind a trait so the timing, the sizes and the
//! failure handling are tested without a network.
//!
//! Destination: `speed.cloudflare.com` (`/__down?bytes=N`, `/__up`), declared
//! in `EGRESS.md`. Nothing about the user travels in either direction: the
//! download is discarded, the upload is zeros.
//!
//! What is timed, and why it matches the reference: each stream's clock
//! runs from the moment its request starts — DNS, TCP and TLS setup
//! included — to the last body byte, which is what curl's
//! `%{speed_download}` reports for the reference's per-stream processes.
//! The figure is the aggregate over the concurrent window — all bytes over
//! the time from the first stream's start to the last stream's end — not
//! the sum of per-stream rates the reference uses: the sum only equals the
//! aggregate when the streams share the line equally, and measured back
//! to back against the reference on one line it read 1.7× higher because
//! a stream that finished early had run at the full line rate for its own
//! short window. The aggregate cannot exceed the line; a figure wrong in
//! the flattering direction is not a result. The four streams are started
//! on their own threads before any of them reads, so they overlap in time. The body is read in 256 KiB
//! pieces and discarded, no content encoding is negotiated (a compressed
//! answer would count decompressed bytes and measure the CPU), and the
//! upload streams its zeros through the transport's own send buffer with
//! a declared length, never a chunked or in-memory body.
//!
//! The upload figure is the median of three rounds (five from 2026-09-17,
//! three since 2026-09-25;
//! design/speed-check.md, HopSense-native until the reference
//! follows). One 2 MB upload at 200 Mbps is 80 ms of data, so a single
//! loss-recovery pause on a Wi-Fi uplink (Linux's 200 ms minimum
//! retransmit timeout, a tail-loss probe) was most of what it timed: a
//! Windows laptop read ~60 Mbps all night and 4 Mbps twice where curl
//! and other speed tests saw ~200. Rounds one after another, the middle rate
//! reported, so a stall no longer moves it: five rounds survived two, and
//! three (decided 2026-09-25: the check's requests to the one endpoint
//! from 17 to 13, its upload from 20 MB to 12) survive one. Each round is two
//! 2 MB uploads started together and timed over their joint window, as the
//! download is (decided the same day):
//! measured back to back on the laptop, two connections read a median of
//! 164 Mbps on average over five sets where one read 101, and splitting the
//! same 2 MB over two read no better than one. A round's bytes over its own
//! window, and a median of such rounds, cannot exceed the line.
//!
//! An upload is timed on its data only (decided the same day, after the
//! reference implementation's maintainers noted it): its clock starts when
//! the TLS handshake has completed and stops when the response's status line
//! arrives, curl's `time_appconnect` to the end as Nexthop 0.2.28 times it.
//! The TCP and TLS setup, ~18 ms of an ~80 ms window at 200 Mbps and a larger
//! share the faster the line, was inside every upload's figure and each of
//! the ten connections the check then made paid it. The upload goes through
//! the agent's own client (`timed_upload`, rustls on a socket, as
//! `probe::http`), because ureq reports no handshake completion. The download
//! is still timed from its request's start.
//!
//! A server-mode install has larger caps (decided 2026-12-11,
//! [`Sizes::server`]): a probe on a 1–2 Gbit/s line read 578–1008 Mbit/s here
//! where the capacity module's four connections read 1560. The caps are what
//! the agent hands in; this code never reads the platform. A download stream
//! larger than [`CONTENT_DOWN_REQUEST_CAP`] is never one larger request,
//! which the endpoint's per-address quota refuses first: it is consecutive
//! requests of at most that on one kept-alive connection, the next asked
//! before the last is read ([`Transfer::download_kept`]), timed as one stream
//! from its connection's start to its last body byte. A stream within the
//! cap, every stream on a person's computer, is the one request on a fresh
//! connection it always was.

use std::io::{self, BufRead, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, Instant};

use hopsense_model::figures;
// The speed figures' arithmetic and the failure words live in the model,
// so the web check computes and says them with the same functions
// (`design/web-check.md`); re-exported so every
// `content::aggregate_mbps` and `hopsense_core::content::failure_words`
// path is unchanged.
pub use hopsense_model::figures::{
    StreamResult, UP_MIN_RUNS, aggregate_mbps, failure_words, median_of,
};

use crate::merged::merged_stats;
use crate::round::round_half_even;
use crate::series::{Sample, Stats};
use crate::trace;
use crate::wire::PublicAddr;

pub const CLOUDFLARE_DOWN: &str = "https://speed.cloudflare.com/__down?bytes=";
pub const CLOUDFLARE_UP: &str = "https://speed.cloudflare.com/__up";
/// Each stream aims for about this much time actually carrying bytes: long
/// enough that TCP's ramp is a small share of what is timed, short enough
/// that the check stays something nobody notices. The reference's
/// `CONTENT_TARGET_S`, 0.5 until Nexthop 0.2.62 and 1.5 since
/// (`design/speed-check.md`): 0.5 s measured both lower and
/// noisier on two lines, because most of it was the ramp. Served per tenant
/// as `content_check.sustain_target_s`; zero leaves each stream at its cap.
pub const CONTENT_TARGET_S: f64 = 1.5;
/// A stream never goes below this, so a hint that came in low cannot shrink
/// the next transfer into a degenerate one.
pub const CONTENT_STREAM_FLOOR: u64 = 500_000;
/// And never above this, which is what bounds the hourly data budget. Only
/// a fast line reaches either cap; everything slower asks for less and gets
/// it.
///
/// The download's cap is also what keeps a single request small enough to
/// be answered. The 100 MB size limit is not what binds: well below it
/// `__down` answers **429** on a *quota held per source address* —
/// Nexthop's open item 24, measured by that session on 2026-09-21, where
/// `bytes=20000000` was refused mid-measurement while `bytes=3000000` from
/// the same machine answered 200. **The largest request breaks first, and
/// behind carrier-grade NAT every subscriber of a provider shares one
/// address**, so a household meets the quota without doing anything
/// unusual, and a refused check is a silent failure that leaves Speed
/// unknown.
pub const CONTENT_DOWN_STREAM_CAP: u64 = 8_000_000;
/// The upload's own cap, deliberately left where the reference has it.
///
/// The upload has the download's fault and is **not** being fixed
/// (decided 2026-09-21). Measured on a home line, payload-timed
/// as this client times it, a 2 MB upload read ~74 Mbps where 25 MB read
/// ~115 — so 2 MB is inside the ramp on any uplink worth the name. But
/// Speed weights download 3:1 and the upload curve saturates above
/// 50 Mbps, so correcting it is worth **+0.4 to +1.3 points** across
/// realistic lines, while raising this cap to 8 MB would take the upload
/// from 20 MB a check to **80 MB** — four times the bytes, in the
/// direction a home line has least of, hourly. The Nexthop reference reached
/// the same answer independently on its own curve, and measured a longer
/// upload collapsing to 9 Mbps over 28.6 s on a busy uplink, which is a
/// half-minute of somebody's line for a point of score.
///
/// What the time-sizing still buys here is the other direction: a *slow*
/// uplink now asks for less than 2 MB rather than always paying it. The
/// figure reads low on a fast uplink and the device page's own words are
/// what must say so.
pub const CONTENT_UP_STREAM_CAP: u64 = 2_000_000;
/// The most one download *request* asks for, on any install: the
/// per-address quota refuses the largest request first, so a stream that
/// carries more than this carries it as consecutive requests of at most
/// this on one kept-alive connection ([`split_requests`]). On a person's
/// computer the stream's cap is the same figure, so a stream is always one
/// request there.
pub const CONTENT_DOWN_REQUEST_CAP: u64 = CONTENT_DOWN_STREAM_CAP;
/// A download stream's cap on a server-mode install
/// (caps lifted for server-mode probes, decided 2026-12-11,
/// `design/speed-check.md`): a
/// probe on a VM with its own public address and a 1–2 Gbit/s line, where
/// data is no concern. Four streams of 100 MB hold the 1.5 s target up to
/// 2.13 Gbit/s, just above the fastest the capacity module has measured on
/// one (2.1, on two of them), and are carried as requests of at most
/// [`CONTENT_DOWN_REQUEST_CAP`], so no single request is larger than a
/// person's computer asks for.
pub const SERVER_DOWN_STREAM_CAP: u64 = 100_000_000;
/// An upload's cap on a server-mode install: two of them hold a round's
/// 1.5 s up to 1.33 Gbit/s, the fastest uplink the capacity module has
/// measured on a probe (1.3), and 125 MB is the largest single upload the
/// agent already posts to the endpoint from these probes
/// (`capacity::CAPACITY_UP_CHUNK`).
pub const SERVER_UP_STREAM_CAP: u64 = 125_000_000;
/// Upload rounds per check, one after another; the figure is their median.
///
/// Three since 2026-09-25, five before (`design/speed-check.md`,
/// its addendum). Asked while studying the endpoint's per-address quota:
/// four fewer requests and 8 MB less a check. The cost, from that doc's own
/// stall rate (2 to 4 of ten 2 MB uploads on a Wi-Fi uplink): a median of
/// three survives one stalled round where five survived two, so at a 20 %
/// stall rate per round a check's figure is pulled down by stalls about
/// 10 % of the time instead of 6 %; Speed's own median over recent checks
/// and the upload's quarter weight absorb most of it. And with
/// [`UP_MIN_RUNS`] at three, any failed round now leaves the check with no
/// upload figure, where a failure in the fourth or fifth round did not.
pub const UP_RUNS: usize = 3;
/// Uploads in each round, started together, each `UP_BYTES` on its own
/// connection.
pub const UP_STREAMS: usize = 2;
pub const STREAMS: usize = 4;

pub const TRANSFER_TIMEOUT: Duration = Duration::from_secs(30);
/// The trace fetch's own budget: the reference allows curl 5 s and the
/// call 8 s. Untimed, so it only has to be short enough not to hold the
/// worker.
pub const TRACE_TIMEOUT: Duration = Duration::from_secs(8);
/// Read size while draining a download: large enough that the read loop
/// is never the bottleneck at a gigabit.
pub const READ_CHUNK: usize = 256 * 1024;
/// A first request pays for what a process does once — loading the trust
/// store, resolving the name — and measured back to back that cost a
/// third of the first check's window. One small fetch before the timed
/// streams pays it outside the measurement.
pub const WARM_UP_BYTES: u64 = 1024;
/// How far back the idle latency is read from, before the check started.
pub const IDLE_WINDOW_S: f64 = 60.0;

/// Why a check, or one direction of it, has no figure (2026-09-25,
/// `design/speed-check.md`). A failed check used to leave
/// one log line and nothing else, so a refusal by the endpoint's quota
/// (`429`, held per source address and shared behind carrier-grade NAT)
/// could not be told from a timeout or a roam. The kind travels as the
/// test record's `failure`, `down:` or `up:` and [`Failure::word`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The endpoint answered outside `2xx`: `429` is its quota.
    Status(u16),
    Timeout,
    /// The endpoint's name did not resolve.
    Lookup,
    /// No connection: refused, unreachable, no route.
    Connect,
    /// The connection ended before the transfer did.
    Reset,
    /// An answer with no body.
    Empty,
    Other,
}

impl Failure {
    /// The word on the wire: `http-429`, `timeout`, `lookup`, `connect`,
    /// `reset`, `empty`, `other`.
    pub fn word(self) -> String {
        match self {
            Failure::Status(code) => format!("http-{code}"),
            Failure::Timeout => "timeout".into(),
            Failure::Lookup => "lookup".into(),
            Failure::Connect => "connect".into(),
            Failure::Reset => "reset".into(),
            Failure::Empty => "empty".into(),
            Failure::Other => "other".into(),
        }
    }

    /// The kind of an error a [`Transfer`] returned: an [`HttpStatus`] or a
    /// `ureq` error carried inside it first, then the error's own kind.
    pub fn of(e: &io::Error) -> Failure {
        if let Some(inner) = e.get_ref() {
            if let Some(HttpStatus(code)) = inner.downcast_ref::<HttpStatus>() {
                return Failure::Status(*code);
            }
            if let Some(u) = inner.downcast_ref::<ureq::Error>() {
                return match u {
                    ureq::Error::StatusCode(code) => Failure::Status(*code),
                    ureq::Error::Timeout(_) | ureq::Error::BodyStalled => Failure::Timeout,
                    ureq::Error::HostNotFound => Failure::Lookup,
                    ureq::Error::ConnectionFailed => Failure::Connect,
                    ureq::Error::Io(io) => Failure::of_kind(io.kind()),
                    _ => Failure::Other,
                };
            }
        }
        Failure::of_kind(e.kind())
    }

    fn of_kind(kind: io::ErrorKind) -> Failure {
        use io::ErrorKind as K;
        match kind {
            K::TimedOut | K::WouldBlock => Failure::Timeout,
            K::NotFound => Failure::Lookup,
            K::ConnectionRefused
            | K::HostUnreachable
            | K::NetworkUnreachable
            | K::AddrNotAvailable
            | K::NotConnected => Failure::Connect,
            K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe | K::UnexpectedEof => {
                Failure::Reset
            }
            _ => Failure::Other,
        }
    }
}

/// An answer outside `2xx`, carried inside an `io::Error` so the status
/// survives the [`Transfer`] trait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpStatus(pub u16);

impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "answered {}", self.0)
    }
}

impl std::error::Error for HttpStatus {}

/// A `ureq` error as an `io::Error` that keeps it, for [`Failure::of`].
fn ureq_error(e: ureq::Error) -> io::Error {
    match e {
        ureq::Error::Io(e) => e,
        e => io::Error::other(e),
    }
}

/// One transfer at a time, timed by the implementation.
pub trait Transfer: Send + Sync {
    /// Pay one-time costs (trust store, name resolution) before the timed
    /// streams. Default: nothing.
    fn warm_up(&self, _url: &str) {}
    /// `GET url`, body discarded; `(bytes received, elapsed)`.
    fn download(&self, url: &str, timeout: Duration) -> io::Result<(u64, Duration)>;
    /// One stream carried as `requests`, each a `GET` of
    /// `CLOUDFLARE_DOWN` and its size, one after another, bodies discarded;
    /// `(bytes received, elapsed)` from the stream's start (its connection
    /// included, as [`Transfer::download`] is timed) to the last body byte.
    /// The real transport keeps one connection alive and asks the next
    /// request before the last is read; when `timeout` runs out with a
    /// request in flight, the completed requests are the stream, and none
    /// completed is a timeout. Default: each request on its own
    /// [`Transfer::download`], their bytes and times summed.
    fn download_kept(&self, requests: &[u64], timeout: Duration) -> io::Result<(u64, Duration)> {
        let mut total = (0, Duration::ZERO);
        for n in requests {
            let (bytes, took) = self.download(&format!("{CLOUDFLARE_DOWN}{n}"), timeout)?;
            total = (total.0 + bytes, total.1 + took);
        }
        Ok(total)
    }
    /// [`Transfer::warm_up`] for the streams [`Transfer::download_kept`]
    /// carries: the same small request through the transport that times
    /// them. Default: the warm-up.
    fn warm_up_kept(&self) {
        self.warm_up(&format!("{CLOUDFLARE_DOWN}{WARM_UP_BYTES}"));
    }
    /// `POST url` with `n` zero bytes streamed (never held in memory), on
    /// a fresh connection, timed on its payload only.
    fn upload(&self, url: &str, n: u64, timeout: Duration) -> io::Result<Upload>;
    /// `GET url`, the body read no further than `max_bytes`: the trace
    /// path, whose answer is a few hundred bytes of `key=value`. Default:
    /// a transport that only moves bytes has no trace to give, which is
    /// the same outcome as a fetch that failed — no field on the wire.
    fn fetch_text(&self, url: &str, timeout: Duration, max_bytes: usize) -> io::Result<String> {
        let _ = (url, timeout, max_bytes);
        Err(io::Error::other("this transport has no trace"))
    }
    /// One small request on a fresh connection, timed by phase, before
    /// anything else the check does (2026-09-13). Default: a transport with
    /// no phases to give, which is no field on the wire.
    fn first_request(&self, host: &str, path: &str) -> Option<RequestPhases> {
        let _ = (host, path);
        None
    }
    /// The clock this transport's durations are on, which places each
    /// stream's start in a round's window. Default: the monotonic clock the
    /// real transport times with. A scripted transport, whose durations are
    /// its own figures, answers with its own clock too: on the real one a
    /// thread started late on a loaded machine moved the window, and a
    /// figure its test pinned to 2 % failed (2026-10-12).
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// The first request of a check, by phase: the name lookup through the
/// system resolver, then the connect, TLS and the wait for the first byte
/// on a fresh connection (`probe::http`). `ttfb` on the wire is the three
/// after the lookup, connect start to first byte.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RequestPhases {
    pub dns_ms: f64,
    pub http: crate::probe::http::Phases,
}

/// What reaches the test record: a connect the kernel rescued with a SYN
/// retransmit makes the connect, and every figure it is inside, a timer
/// rather than a measurement, so those are withheld; the lookup stands on
/// its own. The baseline is the internet leg's idle median before the
/// check, the TCP instrument's relative rule with the same margin; with no
/// baseline a connect past the margin is withheld too.
pub fn phases_for_record(p: &RequestPhases, idle_p50: Option<f64>) -> RecordPhases {
    let margin = crate::probe::tcp::RETRANSMIT_MARGIN_MS;
    let rescued = p.http.connect_ms >= idle_p50.unwrap_or(0.0) + margin;
    let r = |v: f64| Some(round_half_even(v, 1));
    RecordPhases {
        dns_ms: r(p.dns_ms),
        connect_ms: if rescued { None } else { r(p.http.connect_ms) },
        tls_ms: if rescued { None } else { r(p.http.tls_ms) },
        wait_ms: if rescued { None } else { r(p.http.wait_ms) },
        ttfb_ms: if rescued { None } else { r(p.http.total_ms) },
    }
}

/// The phase fields of a test record, milliseconds, each absent when not
/// measured or withheld.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RecordPhases {
    pub dns_ms: Option<f64>,
    pub connect_ms: Option<f64>,
    pub tls_ms: Option<f64>,
    pub wait_ms: Option<f64>,
    pub ttfb_ms: Option<f64>,
}

/// `n` zero bytes, produced as they are read: an upload body that cannot
/// be an infinite source and is never allocated whole.
pub struct Zeros {
    left: u64,
}

impl Zeros {
    pub fn new(n: u64) -> Zeros {
        Zeros { left: n }
    }
}

impl Read for Zeros {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (buf.len() as u64).min(self.left) as usize;
        buf[..n].fill(0);
        self.left -= n as u64;
        Ok(n)
    }
}

/// The real transport: HTTPS via the same stack as the sink client.
pub struct HttpTransfer {
    agent: ureq::Agent,
    user_agent: String,
    /// The TLS configuration of the uploads and the kept-alive download
    /// streams (the agent's own client, not ureq's), built on first use.
    upload_tls: std::sync::OnceLock<Arc<rustls::ClientConfig>>,
}

impl HttpTransfer {
    pub fn new(user_agent: &str) -> HttpTransfer {
        // No `Accept-Encoding`: the bytes counted must be the bytes on the
        // wire. No redirects: the endpoints are fixed. Larger transport
        // buffers than the default so a fast line is not throttled by the
        // read path.
        // No idle connections kept: every timed stream opens its own, so
        // the warm-up cannot hand one of the four a head start.
        let cfg = ureq::Agent::config_builder()
            .http_status_as_error(true)
            .max_redirects(0)
            .accept_encoding(ureq::config::AutoHeaderValue::None)
            .input_buffer_size(READ_CHUNK)
            .output_buffer_size(READ_CHUNK)
            .max_idle_connections(0)
            .build();
        HttpTransfer {
            agent: cfg.into(),
            user_agent: user_agent.into(),
            upload_tls: std::sync::OnceLock::new(),
        }
    }

    /// The agent's own client's TLS configuration, loaded once.
    fn tls(&self) -> io::Result<Arc<rustls::ClientConfig>> {
        match self.upload_tls.get() {
            Some(t) => Ok(t.clone()),
            None => {
                let t = crate::probe::http::platform_tls()?;
                Ok(self.upload_tls.get_or_init(|| t).clone())
            }
        }
    }
}

impl Transfer for HttpTransfer {
    fn first_request(&self, host: &str, path: &str) -> Option<RequestPhases> {
        let t0 = Instant::now();
        let addrs = crate::probe::dns::system_lookup(host).ok()?;
        let dns_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let ip = addrs
            .iter()
            .find(|a| a.is_ipv4())
            .or(addrs.first())
            .copied()?;
        let tls = crate::probe::http::platform_tls().ok()?;
        let target = crate::probe::http::Target {
            ip,
            port: 443,
            host: host.into(),
            path: path.into(),
        };
        let http = crate::probe::http::fetch(&target, &tls, &self.user_agent).ok()?;
        Some(RequestPhases { dns_ms, http })
    }

    fn warm_up(&self, url: &str) {
        let _ = self.download(url, Duration::from_secs(10));
    }

    fn download_kept(&self, requests: &[u64], timeout: Duration) -> io::Result<(u64, Duration)> {
        // The configuration is loaded before the stream's clock starts, as
        // ureq's is by the warm-up; its trust store, read at the first
        // handshake, by [`Transfer::warm_up_kept`].
        let tls = self.tls()?;
        let started = Instant::now();
        let deadline = started + timeout;
        let (host, _) = https_parts(CLOUDFLARE_DOWN)?;
        let (sock, mut conn) = connect_tls(host, 443, &tls, deadline)?;
        let mut sock = Deadlined {
            sock,
            deadline,
            armed: None,
        };
        let stream = rustls::Stream::new(&mut conn, &mut sock);
        let result = kept_downloads(stream, &self.user_agent, requests, deadline, &Instant::now)
            .map(|(bytes, last)| (bytes, last.duration_since(started)));
        conn.send_close_notify();
        let _ = conn.write_tls(&mut sock.sock);
        result
    }

    fn warm_up_kept(&self) {
        let _ = self.download_kept(&[WARM_UP_BYTES], Duration::from_secs(10));
    }

    fn download(&self, url: &str, timeout: Duration) -> io::Result<(u64, Duration)> {
        let started = Instant::now();
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", &self.user_agent)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()
            .map_err(ureq_error)?;
        let mut reader = resp.body_mut().as_reader();
        let mut chunk = vec![0u8; READ_CHUNK];
        let mut n: u64 = 0;
        loop {
            let got = reader.read(&mut chunk)?;
            if got == 0 {
                break;
            }
            n += got as u64;
        }
        Ok((n, started.elapsed()))
    }

    fn fetch_text(&self, url: &str, timeout: Duration, max_bytes: usize) -> io::Result<String> {
        let mut resp = self
            .agent
            .get(url)
            .header("User-Agent", &self.user_agent)
            .config()
            .timeout_global(Some(timeout))
            .build()
            .call()
            .map_err(|e| io::Error::other(e.to_string()))?;
        // Bounded before it is read, not after: an endless answer from a
        // middlebox costs `max_bytes` and no more.
        let mut buf = Vec::with_capacity(max_bytes.min(8192));
        resp.body_mut()
            .as_reader()
            .take(max_bytes as u64)
            .read_to_end(&mut buf)?;
        // The parser validates every field it keeps, so a body that is not
        // text costs nothing beyond failing every shape check.
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    fn upload(&self, url: &str, n: u64, timeout: Duration) -> io::Result<Upload> {
        // The trust store is loaded once, never inside an upload's setup.
        let tls = self.tls()?;
        let mut session = RealUpload::new(url, tls, &self.user_agent, timeout)?;
        timed_upload(&mut session, n, &Instant::now)
    }
}

/// One upload's outcome: the bytes sent, how long the lookup, TCP connect and
/// TLS handshake took before any of them, and the payload's own time from
/// the handshake's completion to the response's status line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Upload {
    pub bytes: u64,
    pub setup: Duration,
    pub payload: Duration,
}

/// The steps of one upload, so what is timed is tested without a network.
pub trait UploadSession {
    /// Resolve the host, connect, and complete the TLS handshake.
    fn open(&mut self) -> io::Result<()>;
    /// Write the request head and `n` bytes of zeros.
    fn send(&mut self, n: u64) -> io::Result<()>;
    /// The response's status line, read no further than the cap.
    fn status_line(&mut self) -> io::Result<Vec<u8>>;
}

/// One upload, timed on its data: `now` is a monotonic clock. Everything
/// before the handshake completed is `setup`; the request head, the body
/// and the wait for the server's answer are `payload`. A status outside
/// `2xx`, or a line that is not one, is a failure: the body may not have
/// crossed.
pub fn timed_upload(
    session: &mut dyn UploadSession,
    n: u64,
    now: &dyn Fn() -> Instant,
) -> io::Result<Upload> {
    let called = now();
    session.open()?;
    let opened = now();
    session.send(n)?;
    let line = session.status_line()?;
    let answered = now();
    match crate::probe::http::parse_status(&line) {
        Some(code) if (200..=299).contains(&code) => Ok(Upload {
            bytes: n,
            setup: opened.saturating_duration_since(called),
            payload: answered.saturating_duration_since(opened),
        }),
        Some(code) => Err(io::Error::other(HttpStatus(code))),
        None => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not a status line",
        )),
    }
}

/// `https://host/path` as `(host, path)`; nothing else is uploaded to.
pub fn https_parts(url: &str) -> io::Result<(&str, &str)> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| io::Error::other("an upload goes to an https URL"))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty() || host.contains(['@', ':']) || crate::probe::http::valid_path(path).is_err()
    {
        return Err(io::Error::other("an upload URL is https://host/path"));
    }
    Ok((host, path))
}

/// What is left of `deadline` at `now`, or a timeout once nothing is.
fn left_of(deadline: Instant, now: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(now)
        .filter(|d| !d.is_zero())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "upload deadline"))
}

/// A TLS connection to `host:port`, the handshake completed, by
/// `deadline`: [`connect_tcp`], then rustls with the configuration handed
/// in, the handshake bounded by the socket's timeouts. The uploads and the
/// capacity module share it.
pub(crate) fn connect_tls(
    host: &str,
    port: u16,
    tls: &Arc<rustls::ClientConfig>,
    deadline: Instant,
) -> io::Result<(std::net::TcpStream, rustls::ClientConnection)> {
    connect_tls_counted(host, port, tls, deadline).map(|(sock, conn, _)| (sock, conn))
}

/// [`connect_tls`], and the bytes the handshake read and wrote on the
/// socket (TLS records whole, TCP's own headers aside): the capacity
/// module counts them against its allowance.
pub(crate) fn connect_tls_counted(
    host: &str,
    port: u16,
    tls: &Arc<rustls::ClientConfig>,
    deadline: Instant,
) -> io::Result<(std::net::TcpStream, rustls::ClientConnection, u64)> {
    let mut sock = connect_tcp(host, port, deadline, &Instant::now)?;
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|e| io::Error::other(e.to_string()))?;
    let mut conn = rustls::ClientConnection::new(tls.clone(), name)
        .map_err(|e| io::Error::other(e.to_string()))?;
    let mut carried = 0u64;
    while conn.is_handshaking() {
        let (read, written) = conn.complete_io(&mut sock)?;
        carried += (read + written) as u64;
    }
    Ok((sock, conn, carried))
}

/// A TCP socket with no delay to `host:port` through the system resolver
/// (IPv4 first). The connect gets what is left of `deadline`, never beyond
/// the `http` instrument's own connect timeout; the socket's read and write
/// timeouts are what is left of it *after* the connect, so a deadline the
/// connect used up is a timeout here. `now` is a monotonic clock.
fn connect_tcp(
    host: &str,
    port: u16,
    deadline: Instant,
    now: &dyn Fn() -> Instant,
) -> io::Result<std::net::TcpStream> {
    let addrs = crate::probe::dns::system_lookup(host)?;
    let ip = addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or(addrs.first())
        .copied()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no address"))?;
    let sock = std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::new(ip, port),
        left_of(deadline, now())?.min(crate::probe::http::CONNECT_TIMEOUT),
    )?;
    sock.set_nodelay(true)?;
    sock.set_read_timeout(Some(left_of(deadline, now())?))?;
    sock.set_write_timeout(Some(left_of(deadline, now())?))?;
    Ok(sock)
}

/// The real upload session: the system resolver, a TCP socket with no
/// delay, rustls with the platform verifier and no resumption (the TLS the
/// `http` instrument uses), HTTP/1.1 with `Connection: close`. Every read and
/// write is bounded by what is left of the upload's deadline.
pub struct RealUpload<'a> {
    host: &'a str,
    path: &'a str,
    tls: Arc<rustls::ClientConfig>,
    user_agent: &'a str,
    deadline: Instant,
    sock: Option<std::net::TcpStream>,
    conn: Option<rustls::ClientConnection>,
}

impl<'a> RealUpload<'a> {
    pub fn new(
        url: &'a str,
        tls: Arc<rustls::ClientConfig>,
        user_agent: &'a str,
        timeout: Duration,
    ) -> io::Result<RealUpload<'a>> {
        let (host, path) = https_parts(url)?;
        Ok(RealUpload {
            host,
            path,
            tls,
            user_agent,
            deadline: Instant::now() + timeout,
            sock: None,
            conn: None,
        })
    }

    fn left(&self) -> io::Result<Duration> {
        left_of(self.deadline, Instant::now())
    }

    fn parts(&mut self) -> io::Result<(&mut rustls::ClientConnection, &mut std::net::TcpStream)> {
        match (self.conn.as_mut(), self.sock.as_mut()) {
            (Some(c), Some(s)) => Ok((c, s)),
            _ => Err(io::Error::other("not connected")),
        }
    }
}

impl UploadSession for RealUpload<'_> {
    fn open(&mut self) -> io::Result<()> {
        let (sock, conn) = connect_tls(self.host, 443, &self.tls, self.deadline)?;
        self.sock = Some(sock);
        self.conn = Some(conn);
        Ok(())
    }

    fn send(&mut self, n: u64) -> io::Result<()> {
        let head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nContent-Type: application/octet-stream\r\nContent-Length: {n}\r\nConnection: close\r\n\r\n",
            self.path, self.host, self.user_agent
        );
        let deadline = self.deadline;
        let (conn, sock) = self.parts()?;
        let mut stream = rustls::Stream::new(conn, sock);
        stream.write_all(head.as_bytes())?;
        let zeros = vec![0u8; READ_CHUNK];
        let mut left = n;
        while left > 0 {
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "upload deadline"));
            }
            let k = left.min(zeros.len() as u64) as usize;
            stream.write_all(&zeros[..k])?;
            left -= k as u64;
        }
        stream.flush()
    }

    fn status_line(&mut self) -> io::Result<Vec<u8>> {
        let cap = crate::probe::http::MAX_READ_BYTES;
        let left = self.left()?;
        let (conn, sock) = self.parts()?;
        sock.set_read_timeout(Some(left))?;
        let mut stream = rustls::Stream::new(conn, sock);
        let mut buf = Vec::with_capacity(cap);
        let mut chunk = [0u8; 256];
        while !buf.windows(2).any(|w| w == b"\r\n") && buf.len() < cap {
            let room = (cap - buf.len()).min(chunk.len());
            let got = stream.read(&mut chunk[..room])?;
            if got == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "closed before an answer",
                ));
            }
            buf.extend_from_slice(&chunk[..got]);
        }
        Ok(buf)
    }
}

impl Drop for RealUpload<'_> {
    fn drop(&mut self) {
        // Closed, never reused: every upload opens its own connection.
        if let (Some(conn), Some(sock)) = (self.conn.as_mut(), self.sock.as_mut()) {
            conn.send_close_notify();
            let _ = conn.write_tls(sock);
        }
    }
}

/// Download requests a kept-alive stream keeps asked: the one being read
/// and the next, so the next body follows the last with no round trip
/// between (HTTP/1.1 pipelining, which the endpoint answers in order; the
/// capacity module's own depth, `capacity::DOWN_DEPTH`).
pub const KEPT_DEPTH: usize = crate::capacity::DOWN_DEPTH;
/// The most of an answer's head read before it is refused (the endpoint's
/// are about 1.2 kB).
const KEPT_HEAD_MAX: usize = 16 * 1024;
/// How often a kept-alive stream's socket timeouts are set again to what is
/// left of its deadline: a read or write waits at most this past it, and
/// a fast stream does not pay a system call on every read.
const KEPT_REARM: Duration = Duration::from_millis(50);

/// A socket whose every read and write is bounded by what is left of
/// `deadline` (to within [`KEPT_REARM`]), and a timeout once it is past.
struct Deadlined {
    sock: std::net::TcpStream,
    deadline: Instant,
    armed: Option<Instant>,
}

impl Deadlined {
    fn arm(&mut self) -> io::Result<()> {
        let now = Instant::now();
        let left = self
            .deadline
            .checked_duration_since(now)
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "the stream's deadline"))?;
        if self
            .armed
            .is_none_or(|at| now.duration_since(at) >= KEPT_REARM)
        {
            self.sock.set_read_timeout(Some(left))?;
            self.sock.set_write_timeout(Some(left))?;
            self.armed = Some(now);
        }
        Ok(())
    }
}

impl Read for Deadlined {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.arm()?;
        self.sock.read(buf)
    }
}

impl Write for Deadlined {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.arm()?;
        self.sock.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sock.flush()
    }
}

/// One stream's requests on one connection `s`, [`KEPT_DEPTH`] asked at a
/// time, each answer read to its end and discarded. Returns the body bytes
/// and when the last answer completed. No request is asked once `deadline`
/// has passed; a timeout with a request in flight leaves the completed ones
/// as the stream (only completed requests count, so a cut-off body never
/// inflates it), and a timeout before any completed is the stream's
/// failure, as is anything else that fails.
fn kept_downloads<S: Read + Write>(
    s: S,
    user_agent: &str,
    requests: &[u64],
    deadline: Instant,
    now: &dyn Fn() -> Instant,
) -> io::Result<(u64, Instant)> {
    let (host, path) = https_parts(CLOUDFLARE_DOWN)?;
    let mut r = io::BufReader::with_capacity(READ_CHUNK, s);
    let mut asked = std::collections::VecDeque::with_capacity(KEPT_DEPTH);
    let mut next = requests.iter();
    let mut bytes = 0u64;
    let mut last: Option<Instant> = None;
    let cut = |e: io::Error, bytes: u64, last: Option<Instant>| match last {
        Some(t)
            if matches!(
                e.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            ) =>
        {
            Ok((bytes, t))
        }
        _ => Err(e),
    };
    loop {
        while asked.len() < KEPT_DEPTH && now() < deadline {
            let Some(&n) = next.next() else { break };
            // No `Accept-Encoding`: the bytes counted are the bytes carried.
            let head = format!(
                "GET {path}{n} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: {user_agent}\r\n\r\n"
            );
            let w = r.get_mut();
            if let Err(e) = w.write_all(head.as_bytes()).and_then(|()| w.flush()) {
                return cut(e, bytes, last);
            }
            asked.push_back(n);
        }
        let Some(n) = asked.pop_front() else { break };
        match read_kept_answer(&mut r, n) {
            Ok(got) => {
                bytes += got;
                last = Some(now());
            }
            Err(e) => return cut(e, bytes, last),
        }
    }
    last.map(|t| (bytes, t))
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "no request completed"))
}

/// Reads one answer to a request of `asked` bytes: its head, refused unless
/// it is a `2xx` with one declared length of at most `asked` (an answer
/// outside `2xx` is an [`HttpStatus`] error), then exactly the body it
/// declares, discarded, never past it, so the next answer is left whole.
/// Returns the body's length.
fn read_kept_answer(r: &mut impl BufRead, asked: u64) -> io::Result<u64> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_string());
    let mut head = Vec::with_capacity(2048);
    while !head.ends_with(b"\r\n\r\n") {
        let room = KEPT_HEAD_MAX - head.len();
        if room == 0 {
            return Err(invalid("an answer's head too long"));
        }
        if (&mut *r).take(room as u64).read_until(b'\n', &mut head)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "closed before an answer",
            ));
        }
    }
    let code =
        crate::probe::http::parse_status(&head).ok_or_else(|| invalid("not a status line"))?;
    if !(200..=299).contains(&code) {
        return Err(io::Error::other(HttpStatus(code)));
    }
    let text = std::str::from_utf8(&head).map_err(|_| invalid("a head not text"))?;
    let mut length: Option<u64> = None;
    for line in text.split("\r\n").skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(invalid("a body without a declared length"));
        }
        if name.eq_ignore_ascii_case("content-length") {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid("a length that is not one"));
            }
            let v: u64 = value.parse().map_err(|_| invalid("a length too large"))?;
            if length.is_some_and(|l| l != v) {
                return Err(invalid("two lengths"));
            }
            length = Some(v);
        }
    }
    let length = length.ok_or_else(|| invalid("a body without a declared length"))?;
    if length > asked {
        return Err(invalid("a body longer than was asked for"));
    }
    let mut left = length;
    while left > 0 {
        let got = r.fill_buf()?.len() as u64;
        if got == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "closed before the body ended",
            ));
        }
        let k = got.min(left);
        r.consume(k as usize);
        left -= k;
    }
    Ok(length)
}

/// Megabits per second from bytes over a duration, or `None` when nothing
/// was transferred or no time passed (a rate from zero seconds is not one):
/// [`figures::mbps`] on the duration's seconds.
pub fn mbps(bytes: u64, elapsed: Duration) -> Option<f64> {
    figures::mbps(bytes, elapsed.as_secs_f64())
}

/// Bytes for one stream: about `target_s` of payload at the rate this line
/// last showed, bounded both ways. Port of the reference's
/// `content_stream_bytes` (Nexthop 0.2.31, its constants from 0.2.62).
///
/// A fixed size cannot serve both ends of the range it has to. Twelve MB is
/// a quarter of a second on a fast line and **nine seconds of a saturated
/// link on a 10 Mbps one** — the households least able to spare it were
/// paying the most for it, hourly. Sizing by time inverts that: the cap is
/// reached only by lines that can afford it, and a slow line asks for a
/// fraction.
///
/// With no hint — the first check on a network — the cap is what it sends,
/// because there is nothing yet to size against and one honest measurement
/// is what produces the hint for every check after it.
pub fn content_stream_bytes(
    hint_mbps: Option<f64>,
    streams: usize,
    cap: u64,
    target_s: f64,
) -> u64 {
    let Some(hint) = hint_mbps.filter(|h| *h > 0.0 && h.is_finite()) else {
        return cap;
    };
    // A target that is zero, negative or NaN leaves the stream at its cap.
    if target_s <= 0.0 || target_s.is_nan() {
        return cap;
    }
    let per_stream = hint / streams.max(1) as f64;
    // `as u64` floors and saturates at the top, which is what is wanted.
    let want = (per_stream / 8.0 * target_s * 1e6) as u64;
    want.clamp(CONTENT_STREAM_FLOOR, cap)
}

/// What to size the next check from, per direction: the higher of this
/// network's newest check and its 90th percentile over the history handed
/// in (the caller's thirty days, for ONE network through ONE tunnel, newest
/// first). `None` with no history, which sends the caps.
///
/// Sized from the newest check alone, a slow reading made the next check
/// smaller, which on a fast line read low again: a Windows laptop, 2026-09-24,
/// read 20–73 Mbps with four 3.3 MB streams on an Airtel line where one
/// 25 MB download read 108 Mbps and this project's own laptop in the same
/// house read 72 Mbps with the check's shape against 106 with four 25 MB
/// streams. The line's own best breaks that loop. It is this network's
/// alone, so a laptop that moves between home and office never sizes one
/// from the other.
pub fn sizing_hint(history: &[crate::score::SpeedCheck]) -> (Option<f64>, Option<f64>) {
    let hint = |values: Vec<f64>| -> Option<f64> {
        let newest = *values.first()?;
        let mut sorted = values;
        sorted.sort_by(|a, b| a.total_cmp(b));
        let best = crate::series::nearest_rank(&sorted, crate::score::BASELINE_PERCENTILE);
        Some(newest.max(best))
    };
    (
        hint(history.iter().map(|c| c.down_mbps).collect()),
        hint(history.iter().filter_map(|c| c.up_mbps).collect()),
    )
}

/// Concurrent streams (port of `_parallel_download`'s shape): one stream
/// at ~10 ms of latency tops out far below a fast line's capacity; real
/// page loads open several. Returns `(aggregate Mbps, bytes, per stream)`:
/// the aggregate is every successful stream's bytes over the window from
/// the first start to the last end, `None` if no stream succeeded.
pub fn parallel_download(
    transfer: &Arc<dyn Transfer>,
    url: &str,
    streams: usize,
    timeout: Duration,
) -> (Option<f64>, u64, Vec<StreamResult>, Option<Failure>) {
    let url = url.to_string();
    parallel_streams(transfer, streams, move |t| t.download(&url, timeout))
}

/// [`parallel_download`] of streams that each carry `requests`: one
/// request is [`parallel_download`] itself, a stream on its own fresh
/// connection as a person's computer has always asked it; more are carried
/// one after another on one kept-alive connection per stream
/// ([`Transfer::download_kept`]).
pub fn parallel_download_requests(
    transfer: &Arc<dyn Transfer>,
    requests: &[u64],
    streams: usize,
    timeout: Duration,
) -> (Option<f64>, u64, Vec<StreamResult>, Option<Failure>) {
    match requests {
        [one] => parallel_download(
            transfer,
            &format!("{CLOUDFLARE_DOWN}{one}"),
            streams,
            timeout,
        ),
        _ => {
            let requests = requests.to_vec();
            parallel_streams(transfer, streams, move |t| {
                t.download_kept(&requests, timeout)
            })
        }
    }
}

/// `streams` downloads at once, each `download` on its own thread, started
/// before any of them reads; the figures as [`parallel_download`] says.
fn parallel_streams(
    transfer: &Arc<dyn Transfer>,
    streams: usize,
    download: impl Fn(&dyn Transfer) -> io::Result<(u64, Duration)> + Send + Sync + 'static,
) -> (Option<f64>, u64, Vec<StreamResult>, Option<Failure>) {
    let origin = transfer.now();
    let download = Arc::new(download);
    let handles: Vec<_> = (0..streams.max(1))
        .map(|_| {
            let t = transfer.clone();
            let download = download.clone();
            std::thread::spawn(move || {
                let started = t.now();
                let r = download(t.as_ref());
                r.map(|(bytes, elapsed)| StreamResult {
                    bytes,
                    started_at: started.duration_since(origin).as_secs_f64(),
                    ended_at: (started.duration_since(origin) + elapsed).as_secs_f64(),
                })
            })
        })
        .collect();
    // A dead stream does not void the figure, as in the reference: the
    // streams that crossed had the line to themselves, and their bytes over
    // the window they ran is still the line wherever three can fill it.
    // Its failure is kept (2026-09-25), so a refusal is seen, not silent.
    let mut done = Vec::new();
    let mut failure = None;
    for h in handles {
        let fail = match h.join() {
            Ok(Ok(r)) if r.bytes > 0 => {
                done.push(r);
                None
            }
            Ok(Ok(_)) => Some(Failure::Empty),
            Ok(Err(e)) => Some(Failure::of(&e)),
            Err(_) => Some(Failure::Other),
        };
        failure = failure.or(fail);
    }
    (
        aggregate_mbps(&done),
        done.iter().map(|r| r.bytes).sum(),
        done,
        failure,
    )
}

/// One upload round: `streams` uploads of `bytes`, each on its own thread
/// and connection, started before any of them sends. The rate is every
/// byte over the window the uploads' payloads jointly occupied, from the
/// first to finish its handshake to the last to be answered, [`aggregate_mbps`] as
/// for the download, and only when every upload crossed: a round missing
/// one would be a different shape of measurement. Returns the rate and the
/// bytes that crossed either way.
pub fn upload_round(
    transfer: &Arc<dyn Transfer>,
    url: &str,
    streams: usize,
    bytes: u64,
    timeout: Duration,
) -> (Option<f64>, u64, Option<Failure>) {
    let origin = transfer.now();
    let handles: Vec<_> = (0..streams.max(1))
        .map(|_| {
            let t = transfer.clone();
            let u = url.to_string();
            std::thread::spawn(move || {
                let called = t.now();
                // The window is the payloads': each upload's data starts
                // once its own handshake is done.
                t.upload(&u, bytes, timeout).map(|up| {
                    let data_from = called.duration_since(origin) + up.setup;
                    StreamResult {
                        bytes: up.bytes,
                        started_at: data_from.as_secs_f64(),
                        ended_at: (data_from + up.payload).as_secs_f64(),
                    }
                })
            })
        })
        .collect();
    let mut done = Vec::new();
    let mut failure = None;
    for h in handles {
        let fail = match h.join() {
            Ok(Ok(r)) if r.bytes > 0 => {
                done.push(r);
                None
            }
            Ok(Ok(_)) => Some(Failure::Empty),
            Ok(Err(e)) => Some(Failure::of(&e)),
            Err(_) => Some(Failure::Other),
        };
        failure = failure.or(fail);
    }
    let moved = done.iter().map(|r| r.bytes).sum();
    let rate = figures::round_mbps(&done, failure.is_none());
    (rate, moved, failure)
}

/// The upload figure: up to `runs` rounds of `streams` uploads of `bytes`,
/// one round after another, stopping at the first round that does not
/// yield a rate. Returns the median of the rounds' rates, `None` with fewer
/// than [`UP_MIN_RUNS`] rounds, the bytes every upload that crossed moved,
/// and each round's rate in the order sent, and why the round that ended
/// the run had no rate.
pub fn upload_median(
    transfer: &Arc<dyn Transfer>,
    url: &str,
    bytes: u64,
    streams: usize,
    runs: usize,
    timeout: Duration,
) -> (Option<f64>, u64, Vec<f64>, Option<Failure>) {
    let mut rates = Vec::with_capacity(runs);
    let mut moved = 0;
    let mut failure = None;
    for _ in 0..runs {
        let (rate, n, fail) = upload_round(transfer, url, streams, bytes, timeout);
        moved += n;
        match rate {
            Some(r) => rates.push(r),
            None => {
                failure = fail;
                break;
            }
        }
    }
    let median = figures::upload_mbps(&rates);
    (median, moved, rates, failure)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    /// The most any one download stream may carry.
    pub down_cap: u64,
    /// The most any one download request may ask for: a stream above it is
    /// carried as consecutive requests on one kept-alive connection
    /// ([`split_requests`]).
    pub down_request_cap: u64,
    /// The most any one upload may send.
    pub up_cap: u64,
    pub streams: usize,
    /// Upload rounds per check.
    pub up_runs: usize,
    /// Uploads in each round.
    pub up_streams: usize,
    /// How long each stream should spend carrying bytes; zero leaves every
    /// stream at its cap (`design/speed-check.md`). Served
    /// per tenant as `content_check.sustain_target_s`.
    pub sustain_target_s: f64,
    /// What this line last showed, which sizes this check's streams. `None`
    /// is the first check on a network, and then the cap is what is sent.
    pub down_hint_mbps: Option<f64>,
    pub up_hint_mbps: Option<f64>,
}

impl Default for Sizes {
    fn default() -> Self {
        Sizes {
            down_cap: CONTENT_DOWN_STREAM_CAP,
            down_request_cap: CONTENT_DOWN_REQUEST_CAP,
            up_cap: CONTENT_UP_STREAM_CAP,
            streams: STREAMS,
            up_runs: UP_RUNS,
            up_streams: UP_STREAMS,
            sustain_target_s: CONTENT_TARGET_S,
            down_hint_mbps: None,
            up_hint_mbps: None,
        }
    }
}

impl Sizes {
    /// The caps of a server-mode install ([`SERVER_DOWN_STREAM_CAP`],
    /// [`SERVER_UP_STREAM_CAP`]); the request's cap, the streams, the
    /// rounds and the target as on any computer. At the caps a check moves
    /// at most 400 MB down and 750 MB up.
    pub fn server() -> Sizes {
        Sizes {
            down_cap: SERVER_DOWN_STREAM_CAP,
            up_cap: SERVER_UP_STREAM_CAP,
            ..Sizes::default()
        }
    }

    /// [`Sizes::server`] on a server-mode install, else the default every
    /// person's computer sends. The agent decides which; the check never
    /// reads the platform.
    pub fn for_install(server: bool) -> Sizes {
        if server {
            Sizes::server()
        } else {
            Sizes::default()
        }
    }
}

/// A stream of `total` bytes as consecutive requests of at most `cap`,
/// as even as they divide, in order: one request when `total` fits, so a
/// person's computer, whose stream cap is the request cap, asks exactly
/// what it always asked. Even rather than full requests and a remainder,
/// so no request is a few bytes that cost a round trip for nothing. A cap
/// of zero is no cap.
pub fn split_requests(total: u64, cap: u64) -> Vec<u64> {
    if cap == 0 || total <= cap {
        return vec![total];
    }
    let k = total.div_ceil(cap);
    let (base, extra) = (total / k, total % k);
    (0..k).map(|i| base + u64::from(i < extra)).collect()
}

/// What a check produced. `ok` follows the reference: the download decides.
#[derive(Clone, Debug, PartialEq)]
pub struct ContentResult {
    pub ok: bool,
    pub engine: String,
    /// What the internet saw of us during this check, from the trace path
    /// on the same host. `None` when the fetch failed or the body was not
    /// a trace: a label we could not confirm is not reported.
    pub trace: Option<PublicAddr>,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    pub bytes: u64,
    pub started: f64,
    pub ended: f64,
    /// The first request's phases, `None` when it failed or the transport
    /// has none.
    pub first_request: Option<RequestPhases>,
    /// The first thing that failed, as the record's `failure` carries it:
    /// `down:http-429`, `up:timeout`. `None` when every stream crossed.
    pub failure: Option<String>,
}

/// The host and path of the check's first request: the same small path
/// the warm-up uses, on the same host, so nothing new is contacted.
pub const FIRST_REQUEST_HOST: &str = "speed.cloudflare.com";

/// Port of `speedtest.content_test`: the first request and the warm-up,
/// then `sizes.streams` parallel downloads and `sizes.up_runs` rounds of
/// `sizes.up_streams` parallel uploads, each stream sized by
/// [`content_stream_bytes`] from what this line last showed, within
/// `sizes.down_cap` and `sizes.up_cap`
/// (`design/speed-check.md`), and the trace after them.
/// `clock` supplies wall time for the record's timestamps.
pub fn content_test(
    transfer: &Arc<dyn Transfer>,
    sizes: Sizes,
    clock: &dyn Fn() -> f64,
) -> ContentResult {
    content_test_with(transfer, sizes, clock, &AtomicU8::new(0))
}

/// Which part of a check is running, for a person watching it: set by
/// [`content_test_with`] as it moves on, read by the agent that publishes
/// it (2026-09-23: "can we have some basic animation while the speed is
/// being checked").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Starting = 0,
    Download = 1,
    Upload = 2,
    Finishing = 3,
}

impl Phase {
    pub fn from_u8(v: u8) -> Phase {
        match v {
            1 => Phase::Download,
            2 => Phase::Upload,
            3 => Phase::Finishing,
            _ => Phase::Starting,
        }
    }
    /// The word the live file carries.
    pub fn word(self) -> &'static str {
        match self {
            Phase::Starting => "starting",
            Phase::Download => "download",
            Phase::Upload => "upload",
            Phase::Finishing => "finishing",
        }
    }
}

/// [`content_test`], saying which phase it is in through `phase`.
pub fn content_test_with(
    transfer: &Arc<dyn Transfer>,
    sizes: Sizes,
    clock: &dyn Fn() -> f64,
    phase: &AtomicU8,
) -> ContentResult {
    let set = |p: Phase| phase.store(p as u8, Ordering::Relaxed);
    set(Phase::Starting);
    let started = clock();
    // First, before the warm-up pays the one-time costs: this request is
    // timed as a page's first request to a site is, lookup included.
    let first_request = transfer.first_request(
        FIRST_REQUEST_HOST,
        &format!("/__down?bytes={WARM_UP_BYTES}"),
    );
    // Each stream is sized from what this line last showed, so it spends
    // about `sustain_target_s` carrying bytes rather than a fixed number of
    // them (`design/speed-check.md`). A fast line reaches
    // the cap; a slow one asks for a fraction and is no longer saturated
    // for nine seconds every hour by a size chosen for somebody else.
    let per_stream = content_stream_bytes(
        sizes.down_hint_mbps,
        sizes.streams,
        sizes.down_cap,
        sizes.sustain_target_s,
    );
    // A stream above the request's cap (a server's, 2026-12-11) is carried
    // as several requests on one kept-alive connection, and its warm-up
    // goes through that transport; a stream within it is one request on a
    // fresh connection, as it always was.
    let requests = split_requests(per_stream, sizes.down_request_cap);
    if requests.len() > 1 {
        transfer.warm_up_kept();
    } else {
        transfer.warm_up(&format!("{CLOUDFLARE_DOWN}{WARM_UP_BYTES}"));
    }
    set(Phase::Download);
    let (down, down_bytes, streams, down_failure) =
        parallel_download_requests(transfer, &requests, sizes.streams, TRANSFER_TIMEOUT);
    log::debug!(
        "content check download: {per_stream} B x {} streams, {} requests each (hint {:?} Mbps)",
        sizes.streams,
        requests.len(),
        sizes.down_hint_mbps
    );
    for (i, st) in streams.iter().enumerate() {
        log::debug!(
            "content check stream {i}: {} bytes, {:.3}-{:.3} s",
            st.bytes,
            st.started_at,
            st.ended_at
        );
    }
    // The uploads are sized the same way, against the uplink's own hint:
    // an asymmetric line's upload is not its download's business.
    let up_bytes_each = content_stream_bytes(
        sizes.up_hint_mbps,
        sizes.up_streams,
        sizes.up_cap,
        sizes.sustain_target_s,
    );
    set(Phase::Upload);
    let (up, up_bytes, rates, up_failure) = upload_median(
        transfer,
        CLOUDFLARE_UP,
        up_bytes_each,
        sizes.up_streams,
        sizes.up_runs,
        TRANSFER_TIMEOUT,
    );
    log::debug!(
        "content check uploads: {} Mbps, median {up:?}",
        rates
            .iter()
            .map(|r| format!("{r:.1}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    // After the timed streams, never before them: the trace fetch is one
    // small request to the same host, and it must not sit inside anything
    // this check measures.
    set(Phase::Finishing);
    let trace = transfer
        .fetch_text(trace::TRACE_URL, TRACE_TIMEOUT, trace::TRACE_MAX_BYTES)
        .ok()
        .and_then(|body| trace::parse_trace(&body));
    ContentResult {
        ok: down.is_some(),
        engine: "cloudflare".into(),
        trace,
        down_mbps: down.map(figures::published),
        up_mbps: up.map(figures::published),
        bytes: down_bytes + up_bytes,
        started,
        ended: clock(),
        first_request,
        // The download decides the check, so its failure comes first.
        failure: down_failure
            .map(|f| format!("down:{}", f.word()))
            .or_else(|| up_failure.map(|f| format!("up:{}", f.word()))),
    }
}

/// The latency around a check, from the internet leg's own probes: the
/// idle figure from the window before it started, the loaded figure and
/// jitter from the samples that landed while it ran. Nothing extra is sent
/// to measure this; the check itself is the load. `None` where the window
/// holds no samples.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowPings {
    pub ping_idle: Option<f64>,
    pub ping_loaded: Option<f64>,
    pub jitter: Option<f64>,
}

pub fn window_pings(lists: &[Vec<Sample>], started: f64, ended: f64) -> WindowPings {
    let select = |a: f64, b: f64| -> Vec<Vec<Sample>> {
        lists
            .iter()
            .map(|l| l.iter().filter(|s| s.t >= a && s.t < b).copied().collect())
            .collect()
    };
    let idle: Stats = merged_stats(&select(started - IDLE_WINDOW_S, started));
    let loaded: Stats = merged_stats(&select(started, ended));
    WindowPings {
        ping_idle: if idle.count > 0 { idle.p50 } else { None },
        ping_loaded: if loaded.count > 0 { loaded.p50 } else { None },
        jitter: if loaded.count > 0 {
            loaded.jitter
        } else {
            None
        },
    }
}

#[cfg(test)]
pub mod fake {
    //! A scripted transport: sizes and durations per call, no network, no
    //! sleeping. Durations are reported, not waited for.
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    #[derive(Clone, Debug)]
    pub enum Script {
        /// Deliver `bytes` in `secs` of reported time.
        Ok {
            bytes: u64,
            secs: f64,
        },
        Fail,
        /// The endpoint answers this status instead of the body.
        Refuse(u16),
    }

    pub struct FakeTransfer {
        pub downloads: Mutex<VecDeque<Script>>,
        pub uploads: Mutex<VecDeque<Script>>,
        /// Each upload's reported setup, in order; none scripted is zero.
        pub upload_setups: Mutex<VecDeque<f64>>,
        pub calls: Mutex<Vec<String>>,
        /// What the trace path answers, or `None` for a fetch that fails.
        pub trace_body: Mutex<Option<String>>,
        /// What the first request answers.
        pub first: Mutex<Option<RequestPhases>>,
        /// The fake's clock and how far each reading moves it: still
        /// unless a test sets a step, so every stream starts when its
        /// round does and a round's window is the scripted durations alone.
        pub clock: Mutex<(Instant, Duration)>,
    }

    impl FakeTransfer {
        pub fn new() -> Arc<FakeTransfer> {
            Arc::new(FakeTransfer {
                downloads: Mutex::new(VecDeque::new()),
                uploads: Mutex::new(VecDeque::new()),
                upload_setups: Mutex::new(VecDeque::new()),
                calls: Mutex::new(Vec::new()),
                trace_body: Mutex::new(None),
                first: Mutex::new(None),
                clock: Mutex::new((Instant::now(), Duration::ZERO)),
            })
        }
        /// Each reading of the clock after this one is `secs` later than
        /// the one before: a round's origin, then each stream's start.
        pub fn clock_steps(&self, secs: f64) {
            self.clock.lock().unwrap().1 = Duration::from_secs_f64(secs);
        }
        pub fn trace_answers(&self, body: &str) {
            *self.trace_body.lock().unwrap() = Some(body.to_string());
        }
        pub fn download_ok(&self, bytes: u64, secs: f64) {
            self.downloads
                .lock()
                .unwrap()
                .push_back(Script::Ok { bytes, secs });
        }
        pub fn download_fail(&self) {
            self.downloads.lock().unwrap().push_back(Script::Fail);
        }
        pub fn upload_ok(&self, bytes: u64, secs: f64) {
            self.uploads
                .lock()
                .unwrap()
                .push_back(Script::Ok { bytes, secs });
        }
        /// An upload whose handshake took `setup` s before its payload's `secs`.
        pub fn upload_ok_after(&self, setup: f64, bytes: u64, secs: f64) {
            self.upload_setups.lock().unwrap().push_back(setup);
            self.upload_ok(bytes, secs);
        }
        pub fn upload_fail(&self) {
            self.uploads.lock().unwrap().push_back(Script::Fail);
        }
        fn play(q: &Mutex<VecDeque<Script>>, requested: u64) -> io::Result<(u64, Duration)> {
            match q.lock().unwrap().pop_front() {
                Some(Script::Ok { bytes, secs }) => {
                    let b = if bytes == 0 { requested } else { bytes };
                    Ok((b, Duration::from_secs_f64(secs)))
                }
                Some(Script::Refuse(code)) => Err(io::Error::other(HttpStatus(code))),
                Some(Script::Fail) | None => Err(io::Error::other("scripted failure")),
            }
        }
        pub fn download_refused(&self, code: u16) {
            self.downloads
                .lock()
                .unwrap()
                .push_back(Script::Refuse(code));
        }
        pub fn upload_refused(&self, code: u16) {
            self.uploads.lock().unwrap().push_back(Script::Refuse(code));
        }
    }

    impl Transfer for FakeTransfer {
        fn now(&self) -> Instant {
            let mut c = self.clock.lock().unwrap();
            let (t, step) = *c;
            c.0 = t + step;
            t
        }
        fn first_request(&self, host: &str, path: &str) -> Option<RequestPhases> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("FIRST {host}{path}"));
            *self.first.lock().unwrap()
        }
        fn warm_up(&self, url: &str) {
            self.calls.lock().unwrap().push(format!("WARM {url}"));
        }
        fn download(&self, url: &str, _timeout: Duration) -> io::Result<(u64, Duration)> {
            self.calls.lock().unwrap().push(format!("GET {url}"));
            let requested = url
                .rsplit('=')
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            Self::play(&self.downloads, requested)
        }
        /// Each request one scripted download, recorded as `KEPT url`; the
        /// stream's bytes and time are theirs summed, and one that fails
        /// fails the stream.
        fn download_kept(
            &self,
            requests: &[u64],
            _timeout: Duration,
        ) -> io::Result<(u64, Duration)> {
            let mut total = (0, Duration::ZERO);
            for n in requests {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("KEPT {CLOUDFLARE_DOWN}{n}"));
                let (bytes, took) = Self::play(&self.downloads, *n)?;
                total = (total.0 + bytes, total.1 + took);
            }
            Ok(total)
        }
        fn warm_up_kept(&self) {
            self.calls
                .lock()
                .unwrap()
                .push(format!("WARM KEPT {CLOUDFLARE_DOWN}{WARM_UP_BYTES}"));
        }
        fn upload(&self, url: &str, n: u64, _timeout: Duration) -> io::Result<Upload> {
            self.calls.lock().unwrap().push(format!("POST {url} {n}"));
            // Setup and payload are popped under one lock, so two threads
            // cannot swap an upload's setup with another's.
            let mut setups = self.upload_setups.lock().unwrap();
            let played = Self::play(&self.uploads, n);
            let setup = setups.pop_front().unwrap_or(0.0);
            played.map(|(bytes, payload)| Upload {
                bytes,
                setup: Duration::from_secs_f64(setup),
                payload,
            })
        }
        fn fetch_text(
            &self,
            url: &str,
            _timeout: Duration,
            max_bytes: usize,
        ) -> io::Result<String> {
            self.calls.lock().unwrap().push(format!("TRACE {url}"));
            match self.trace_body.lock().unwrap().clone() {
                Some(b) => Ok(b.chars().take(max_bytes).collect()),
                None => Err(io::Error::other("scripted failure")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// The upload size these tests were written about, before streams were
    /// sized by time (Nexthop 0.2.31, ported 2026-09-21). It is the shape the
    /// arithmetic below checks, not the agent's default any more.
    const UP_BYTES: u64 = 2_000_000;

    use super::fake::FakeTransfer;
    use super::*;

    /// A clock that reads `before` at its first call and `after` at every
    /// call since: the connect took `after - before`.
    fn connect_took(before: Instant, after: Instant) -> impl Fn() -> Instant {
        let calls = std::sync::atomic::AtomicUsize::new(0);
        move || {
            if calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                before
            } else {
                after
            }
        }
    }

    /// The upload's socket timeouts are what is left of its deadline after
    /// the connect, and a deadline the connect used up fails the open
    /// (2026-12-09: the capacity module's shared connect must not move it).
    #[test]
    fn an_upload_connect_leaves_its_socket_what_is_left_of_the_deadline() {
        // A listener in the test only, never in the agent.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let t0 = Instant::now();
        let deadline = t0 + Duration::from_secs(5);

        let sock = connect_tcp(
            "127.0.0.1",
            port,
            deadline,
            &connect_took(t0, t0 + Duration::from_secs(2)),
        )
        .unwrap();
        assert_eq!(sock.read_timeout().unwrap(), Some(Duration::from_secs(3)));
        assert_eq!(sock.write_timeout().unwrap(), Some(Duration::from_secs(3)));
        assert!(sock.nodelay().unwrap());
        listener.accept().unwrap();

        // The deadline passed during the connect: the connection was made
        // and the open still fails, as a timeout.
        let err = connect_tcp(
            "127.0.0.1",
            port,
            deadline,
            &connect_took(t0, deadline + Duration::from_secs(1)),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        listener.accept().unwrap();

        // Spent before it began: nothing is connected.
        listener.set_nonblocking(true).unwrap();
        let err = connect_tcp("127.0.0.1", port, t0, &move || t0).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    /// The phase a watcher reads walks forward and ends at the last one
    /// (2026-09-23); the plain entry point takes no flag.
    #[test]
    fn a_check_reports_its_phase_and_ends_finishing() {
        let t = FakeTransfer::new();
        for _ in 0..STREAMS {
            t.download_ok(3_000_000, 1.0);
        }
        rounds_at(&t, &[16.0; UP_RUNS]);
        let transfer: Arc<dyn Transfer> = t.clone();
        let phase = AtomicU8::new(Phase::Download as u8);
        let r = content_test_with(&transfer, Sizes::default(), &clock_at(100.0), &phase);
        assert!(r.ok);
        assert_eq!(
            Phase::from_u8(phase.load(Ordering::Relaxed)),
            Phase::Finishing
        );
        assert_eq!(
            Phase::from_u8(9),
            Phase::Starting,
            "an unknown value is the start"
        );
        assert_eq!(Phase::Upload.word(), "upload");
    }

    /// A Windows laptop, 2026-09-24: a line whose own best is ~140 Mbps read
    /// 66, 55, 20 in a row. Sized from the newest reading, each check was
    /// smaller than the last; from the line's best it is not.
    #[test]
    fn a_slow_reading_does_not_shrink_the_next_check() {
        use crate::score::SpeedCheck;
        let c = |down: f64, up: Option<f64>| SpeedCheck {
            ts: 0.0,
            down_mbps: down,
            up_mbps: up,
            band_mhz: None,
        };
        // Newest first: three slow readings after a month around 90–180.
        let mut history = vec![c(20.0, Some(47.0)), c(55.0, Some(50.0)), c(66.0, None)];
        history.extend((0..20).map(|i| c(90.0 + i as f64 * 4.5, Some(48.0))));
        let (down, up) = sizing_hint(&history);
        assert!(down.is_some_and(|d| d > 150.0), "{down:?}");
        assert_eq!(
            up,
            Some(48.0),
            "the upload's own 90th percentile, over its newest 47"
        );
        let per_stream =
            content_stream_bytes(down, STREAMS, CONTENT_DOWN_STREAM_CAP, CONTENT_TARGET_S);
        let from_newest = content_stream_bytes(
            Some(20.0),
            STREAMS,
            CONTENT_DOWN_STREAM_CAP,
            CONTENT_TARGET_S,
        );
        assert!(
            per_stream > 7 * from_newest,
            "{per_stream} vs {from_newest}"
        );

        // A faster newest reading than the line's best still wins.
        let (down, _) = sizing_hint(&[c(400.0, None), c(100.0, None), c(110.0, None)]);
        assert_eq!(down, Some(400.0));
        // No history: no hint, so the caps are sent.
        assert_eq!(sizing_hint(&[]), (None, None));
    }

    #[test]
    fn the_trace_is_fetched_after_the_timed_streams_and_from_the_same_host() {
        let t = FakeTransfer::new();
        for _ in 0..STREAMS {
            t.download_ok(3_000_000, 1.0);
        }
        rounds_at(&t, &[16.0; UP_RUNS]);
        t.trace_answers("ip=203.0.113.9\nloc=IN\ncolo=BOM\n");
        let transfer: Arc<dyn Transfer> = t.clone();
        let r = content_test(&transfer, Sizes::default(), &clock_at(100.0));
        assert!(r.ok);
        let calls = t.calls.lock().unwrap().clone();
        let trace_at = calls.iter().position(|c| c.starts_with("TRACE")).unwrap();
        let last_timed = calls.iter().rposition(|c| c.starts_with("POST")).unwrap();
        assert!(
            trace_at > last_timed,
            "one extra request, outside everything this check measures: {calls:?}"
        );
        assert_eq!(calls[trace_at], format!("TRACE {}", trace::TRACE_URL));
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("TRACE")).count(),
            1,
            "one fetch per check"
        );
        let p = r.trace.expect("a trace body was answered");
        assert_eq!(p.ip, "203.0.113.9");
        assert_eq!(p.colo.as_deref(), Some("BOM"));
    }

    #[test]
    fn a_trace_that_does_not_answer_costs_the_check_nothing() {
        // The field is absent, and the speed figures are untouched: the
        // fetch is a label, not a measurement.
        let t = FakeTransfer::new();
        for _ in 0..STREAMS {
            t.download_ok(3_000_000, 1.0);
        }
        rounds_at(&t, &[16.0; UP_RUNS]);
        // No `trace_answers`: the fetch fails.
        let transfer: Arc<dyn Transfer> = t.clone();
        let r = content_test(&transfer, Sizes::default(), &clock_at(100.0));
        assert!(r.ok, "the download still decides");
        assert_eq!(r.trace, None);
        assert!(r.down_mbps.is_some());
    }

    #[test]
    fn a_body_that_is_not_a_trace_yields_no_field() {
        let t = FakeTransfer::new();
        for _ in 0..STREAMS {
            t.download_ok(3_000_000, 1.0);
        }
        rounds_at(&t, &[16.0; UP_RUNS]);
        t.trace_answers("<html>Sign in to continue</html>");
        let transfer: Arc<dyn Transfer> = t.clone();
        let r = content_test(&transfer, Sizes::default(), &clock_at(100.0));
        assert_eq!(r.trace, None, "a portal's page is not an address");
    }

    fn clock_at(t: f64) -> impl Fn() -> f64 {
        move || t
    }

    /// Script one upload round per rate: two 2 MB uploads over the same
    /// window, so the round reads that rate. Both start when the round does
    /// on the fake's still clock, so the rate reads back as scripted.
    fn rounds_at(t: &FakeTransfer, rates: &[f64]) {
        for r in rates {
            let secs = (UP_STREAMS as u64 * UP_BYTES) as f64 * 8.0 / 1e6 / r;
            for _ in 0..UP_STREAMS {
                t.upload_ok(UP_BYTES, secs);
            }
        }
    }

    /// Within a scripted rate's reach: never over, and at most 5% under,
    /// the room the download's aggregate tests give thread-start skew on a
    /// busy test run.
    fn near(got: Option<f64>, want: f64) -> bool {
        got.is_some_and(|g| g <= want + 0.05 && g >= want * 0.95)
    }

    /// Streams are sized from what the line last showed, so the check
    /// spends about the target carrying bytes rather than a fixed number of
    /// them (`design/speed-check.md`). Port of the
    /// reference's `content_stream_bytes`.
    #[test]
    fn a_stream_is_sized_by_time_from_the_rate_this_line_last_showed() {
        let cap = CONTENT_DOWN_STREAM_CAP;
        let t = CONTENT_TARGET_S;
        // 100 Mbps over four streams for 1.5 s is 4.6875 MB each.
        assert_eq!(content_stream_bytes(Some(100.0), 4, cap, t), 4_687_500);
        // 200 Mbps wants 9.375 MB, so the cap binds: above ~170 Mbps the
        // window shortens rather than the request growing into a refusal.
        assert_eq!(content_stream_bytes(Some(200.0), 4, cap, t), cap);
        assert_eq!(content_stream_bytes(Some(900.0), 4, cap, t), cap);
        // A 10 Mbps line asks for a fraction instead of nine seconds of
        // saturation: 0.47 MB each, held up by the floor.
        assert_eq!(
            content_stream_bytes(Some(10.0), 4, cap, t),
            CONTENT_STREAM_FLOOR
        );
        assert_eq!(content_stream_bytes(Some(20.0), 4, cap, t), 937_500);
        // No hint is the first check on a network, and the cap is what it
        // sends: one honest measurement makes the hint for every check
        // after it.
        assert_eq!(content_stream_bytes(None, 4, cap, t), cap);
        assert_eq!(content_stream_bytes(Some(0.0), 4, cap, t), cap);
        assert_eq!(content_stream_bytes(Some(-5.0), 4, cap, t), cap);
        assert_eq!(content_stream_bytes(Some(f64::NAN), 4, cap, t), cap);
        assert_eq!(content_stream_bytes(Some(f64::INFINITY), 4, cap, t), cap);
        // A target of zero leaves every stream at its cap, which is the
        // served way to turn the sizing off.
        assert_eq!(content_stream_bytes(Some(100.0), 4, cap, 0.0), cap);
        // No streams is one stream, not a division by zero.
        assert!(content_stream_bytes(Some(100.0), 0, cap, t) > 0);
        // The upload has its own cap and its own hint.
        // The upload's cap binds from about 21 Mbps up, which is where its
        // figure starts reading low; that is accepted, not fixed.
        assert_eq!(
            content_stream_bytes(Some(40.0), UP_STREAMS, CONTENT_UP_STREAM_CAP, t),
            CONTENT_UP_STREAM_CAP
        );
        assert_eq!(
            content_stream_bytes(Some(8.0), UP_STREAMS, CONTENT_UP_STREAM_CAP, t),
            750_000
        );
    }

    /// The whole check sizes both directions from their own hints, and a
    /// slow line is no longer charged a fast line's bytes.
    #[test]
    fn a_slow_line_is_charged_a_fraction_and_a_fast_one_reaches_the_cap() {
        // A 10 Mbps line: four download streams at the floor and uploads at
        // the floor too, so 2 MB down instead of the old fixed 12.
        let slow = FakeTransfer::new();
        for _ in 0..STREAMS {
            slow.download_ok(CONTENT_STREAM_FLOOR, 1.6);
        }
        for _ in 0..UP_RUNS * UP_STREAMS {
            slow.upload_ok(CONTENT_STREAM_FLOOR, 1.6);
        }
        let t: Arc<dyn Transfer> = slow.clone();
        let r = content_test(
            &t,
            Sizes {
                down_hint_mbps: Some(10.0),
                up_hint_mbps: Some(5.0),
                ..Sizes::default()
            },
            &|| 1000.0,
        );
        assert!(r.ok);
        let calls = slow.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|c| c.ends_with(&format!("bytes={CONTENT_STREAM_FLOOR}"))),
            "{calls:?}"
        );
        assert_eq!(
            r.bytes,
            STREAMS as u64 * CONTENT_STREAM_FLOOR
                + UP_RUNS as u64 * UP_STREAMS as u64 * CONTENT_STREAM_FLOOR
        );

        // A fast line reaches the cap and no further.
        let fast = FakeTransfer::new();
        for _ in 0..STREAMS {
            fast.download_ok(CONTENT_DOWN_STREAM_CAP, 0.64);
        }
        for _ in 0..UP_RUNS * UP_STREAMS {
            fast.upload_ok(CONTENT_UP_STREAM_CAP, 0.16);
        }
        let t: Arc<dyn Transfer> = fast.clone();
        let r = content_test(
            &t,
            Sizes {
                down_hint_mbps: Some(400.0),
                up_hint_mbps: Some(400.0),
                ..Sizes::default()
            },
            &|| 1000.0,
        );
        let calls = fast.calls.lock().unwrap().clone();
        assert!(
            calls
                .iter()
                .any(|c| c.ends_with(&format!("bytes={CONTENT_DOWN_STREAM_CAP}"))),
            "{calls:?}"
        );
        assert_eq!(
            r.bytes,
            STREAMS as u64 * CONTENT_DOWN_STREAM_CAP
                + UP_RUNS as u64 * UP_STREAMS as u64 * CONTENT_UP_STREAM_CAP
        );
        // One pass each way: no estimate, no second request.
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("GET")).count(),
            STREAMS
        );
    }

    #[test]
    fn four_streams_sum_and_three_rounds_of_two_uploads_of_the_reference_size() {
        let fake = FakeTransfer::new();
        // Each stream: 3 MB in 0.5 s = 48 Mbps; four streams = 192 Mbps.
        for _ in 0..4 {
            fake.download_ok(3_000_000, 0.5);
        }
        // Three rounds of two uploads, each 2 MB in 0.8 s: 4 MB over the
        // round's 0.8 s is 40 Mbps.
        for _ in 0..UP_RUNS * UP_STREAMS {
            fake.upload_ok(0, 0.8);
        }
        let t: Arc<dyn Transfer> = fake.clone();
        // No hint, so each stream asks for its cap; the caps here are the
        // sizes this test's arithmetic was written about.
        let r = content_test(
            &t,
            Sizes {
                down_cap: 3_000_000,
                up_cap: UP_BYTES,
                ..Sizes::default()
            },
            &clock_at(1000.0),
        );
        assert!(r.ok);
        // Four equal streams: the aggregate is the sum, give or take the
        // microseconds between thread starts.
        let down = r.down_mbps.unwrap();
        assert!((183.0..=192.01).contains(&down), "{down}");
        assert!(near(r.up_mbps, 40.0), "{:?}", r.up_mbps);
        assert_eq!(
            r.bytes,
            4 * 3_000_000 + (UP_RUNS * UP_STREAMS) as u64 * UP_BYTES
        );
        assert_eq!(r.engine, "cloudflare");
        let calls = fake.calls.lock().unwrap();
        // One pass since 2026-09-21: four streams, no estimate.
        assert_eq!(calls.iter().filter(|c| c.starts_with("GET")).count(), 4);
        assert_eq!(
            calls[0],
            format!("FIRST {FIRST_REQUEST_HOST}/__down?bytes={WARM_UP_BYTES}"),
            "the timed first request comes before anything else pays a cost"
        );
        assert_eq!(
            CLOUDFLARE_DOWN
                .split_once("://")
                .map(|(_, rest)| rest.to_string()),
            Some(format!("{FIRST_REQUEST_HOST}/__down?bytes=")),
            "the same host and path the warm-up already fetches"
        );
        assert_eq!(
            calls[1],
            format!("WARM {CLOUDFLARE_DOWN}{WARM_UP_BYTES}"),
            "the warm-up comes next and is not one of the streams"
        );
        // Each of the four streams asks for the cap.
        let gets: Vec<&String> = calls.iter().filter(|c| c.starts_with("GET")).collect();
        assert_eq!(
            gets.iter().filter(|c| c.ends_with("bytes=3000000")).count(),
            4,
            "{gets:?}"
        );
        assert_eq!(
            calls
                .iter()
                .filter(|c| *c == &format!("POST {CLOUDFLARE_UP} 2000000"))
                .count(),
            UP_RUNS * UP_STREAMS,
            "three rounds of two uploads of 2 MB each"
        );
    }

    #[test]
    fn a_refused_check_says_it_was_refused_and_by_which_status() {
        // Every download answered 429, the endpoint's quota: no figure, and
        // the record says why instead of a bare failure (2026-09-25).
        let fake = FakeTransfer::new();
        for _ in 0..STREAMS {
            fake.download_refused(429);
        }
        for _ in 0..UP_RUNS * UP_STREAMS {
            fake.upload_ok(0, 1.0);
        }
        let t: Arc<dyn Transfer> = fake.clone();
        let r = content_test(&t, Sizes::default(), &clock_at(1.0));
        assert!(!r.ok);
        assert_eq!(r.down_mbps, None);
        assert_eq!(r.failure.as_deref(), Some("down:http-429"));

        // The download crossed and the uploads were refused: measured, and
        // the upload's refusal is what the record says.
        let fake = FakeTransfer::new();
        for _ in 0..STREAMS {
            fake.download_ok(3_000_000, 1.0);
        }
        // Both uploads of the round: they race for the script.
        fake.upload_refused(429);
        fake.upload_refused(429);
        let t: Arc<dyn Transfer> = fake.clone();
        let r = content_test(&t, Sizes::default(), &clock_at(1.0));
        assert!(r.ok);
        assert_eq!(r.up_mbps, None);
        assert_eq!(r.failure.as_deref(), Some("up:http-429"));

        // Every stream crossed: nothing to say.
        let fake = FakeTransfer::new();
        for _ in 0..STREAMS {
            fake.download_ok(3_000_000, 1.0);
        }
        for _ in 0..UP_RUNS * UP_STREAMS {
            fake.upload_ok(0, 1.0);
        }
        let t: Arc<dyn Transfer> = fake.clone();
        assert_eq!(
            content_test(&t, Sizes::default(), &clock_at(1.0)).failure,
            None
        );
    }

    #[test]
    fn a_failure_reads_as_the_specs_words() {
        assert_eq!(
            failure_words("down:http-429").as_deref(),
            Some("last check refused by the test server: too many checks from this address")
        );
        assert_eq!(
            failure_words("down:http-503").as_deref(),
            Some("last check refused by the test server")
        );
        assert_eq!(
            failure_words("up:timeout").as_deref(),
            Some("last check timed out")
        );
        assert_eq!(
            failure_words("down:reset").as_deref(),
            Some("last check failed")
        );
        for not_one in ["", "timeout", "down:", "sideways:timeout"] {
            assert_eq!(failure_words(not_one), None, "{not_one:?}");
        }
        // Every word the agent can send has words to read.
        for f in [
            Failure::Status(429),
            Failure::Timeout,
            Failure::Lookup,
            Failure::Connect,
            Failure::Reset,
            Failure::Empty,
            Failure::Other,
        ] {
            assert!(failure_words(&format!("down:{}", f.word())).is_some());
        }
    }

    #[test]
    fn a_failure_is_named_by_what_failed_not_by_its_text() {
        use io::ErrorKind as K;
        let of = |e: io::Error| Failure::of(&e).word();
        assert_eq!(of(io::Error::other(HttpStatus(429))), "http-429");
        assert_eq!(
            of(io::Error::other(ureq::Error::StatusCode(503))),
            "http-503"
        );
        assert_eq!(of(io::Error::other(ureq::Error::HostNotFound)), "lookup");
        assert_eq!(
            of(io::Error::other(ureq::Error::ConnectionFailed)),
            "connect"
        );
        assert_eq!(
            of(ureq_error(ureq::Error::Io(K::ConnectionReset.into()))),
            "reset"
        );
        assert_eq!(of(K::TimedOut.into()), "timeout");
        assert_eq!(of(K::ConnectionRefused.into()), "connect");
        assert_eq!(of(K::UnexpectedEof.into()), "reset");
        assert_eq!(of(io::Error::other("anything else")), "other");
    }

    #[test]
    fn a_failed_download_is_not_ok_but_a_failed_upload_still_is() {
        let fake = FakeTransfer::new();
        for _ in 0..4 {
            fake.download_fail();
        }
        for _ in 0..UP_RUNS * UP_STREAMS {
            fake.upload_ok(0, 1.0);
        }
        let t: Arc<dyn Transfer> = fake.clone();
        let r = content_test(
            &t,
            Sizes {
                up_cap: UP_BYTES,
                ..Sizes::default()
            },
            &clock_at(1.0),
        );
        assert!(!r.ok, "the download decides, as in the reference");
        assert_eq!(r.down_mbps, None);
        assert!(near(r.up_mbps, 32.0), "{:?}", r.up_mbps);

        let fake = FakeTransfer::new();
        for _ in 0..4 {
            fake.download_ok(3_000_000, 1.0);
        }
        fake.upload_fail();
        let t: Arc<dyn Transfer> = fake.clone();
        let r = content_test(&t, Sizes::default(), &clock_at(1.0));
        assert!(r.ok);
        assert_eq!(r.up_mbps, None, "unknown, never zero");
        assert_eq!(r.bytes, 12_000_000);
    }

    #[test]
    fn staggered_streams_do_not_sum_above_the_line() {
        // One stream finishes in 0.15 s (it had the line to itself for a
        // while), three take 0.25 s: the sum of per-stream rates would be
        // 160 + 3 × 96 = 448 Mbps, but 12 MB crossed the line in 0.25 s.
        let fake = FakeTransfer::new();
        fake.download_ok(3_000_000, 0.15);
        fake.download_ok(3_000_000, 0.25);
        fake.download_ok(3_000_000, 0.25);
        fake.download_ok(3_000_000, 0.25);
        fake.upload_ok(0, 1.0);
        let t: Arc<dyn Transfer> = fake.clone();
        let r = content_test(&t, Sizes::default(), &clock_at(1.0));
        // Thread-start skew is real time and only ever widens the window,
        // so the figure can sit a little under the ideal 384, never over.
        let agg = r.down_mbps.unwrap();
        assert!(
            (365.0..=384.01).contains(&agg),
            "the aggregate over the window, ~384, not the sum 448: {agg}"
        );
        let streams = [
            StreamResult {
                bytes: 3_000_000,
                started_at: 0.0,
                ended_at: 0.15,
            },
            StreamResult {
                bytes: 3_000_000,
                started_at: 0.0,
                ended_at: 0.25,
            },
        ];
        assert_eq!(aggregate_mbps(&streams), Some(192.0));
        assert_eq!(aggregate_mbps(&[]), None);
        // A stream that started late stretches the window it belongs to.
        let late = [
            StreamResult {
                bytes: 6_000_000,
                started_at: 0.0,
                ended_at: 0.25,
            },
            StreamResult {
                bytes: 6_000_000,
                started_at: 0.25,
                ended_at: 0.5,
            },
        ];
        assert_eq!(
            aggregate_mbps(&late),
            Some(192.0),
            "sequential streams share nothing"
        );
    }

    #[test]
    fn one_dead_stream_of_four_still_measures() {
        let fake = FakeTransfer::new();
        fake.download_ok(3_000_000, 1.0);
        fake.download_fail();
        fake.download_ok(3_000_000, 1.0);
        fake.download_ok(3_000_000, 1.0);
        fake.upload_fail();
        let t: Arc<dyn Transfer> = fake.clone();
        let r = content_test(&t, Sizes::default(), &clock_at(1.0));
        assert!(r.ok);
        let down = r.down_mbps.unwrap();
        assert!((69.0..=72.01).contains(&down), "{down}");
        assert_eq!(r.bytes, 9_000_000);
        // Measured, and the dead stream is still said.
        assert_eq!(r.failure.as_deref(), Some("down:other"));
    }

    /// A scripted upload session on a clock it advances itself.
    struct FakeUpload {
        clock: std::rc::Rc<std::cell::Cell<Duration>>,
        open: io::Result<Duration>,
        send: io::Result<Duration>,
        answer: io::Result<(Duration, &'static [u8])>,
        sent: Option<u64>,
    }

    impl UploadSession for FakeUpload {
        fn open(&mut self) -> io::Result<()> {
            let d = self
                .open
                .as_ref()
                .map_err(|e| io::Error::new(e.kind(), "scripted"))?;
            self.clock.set(self.clock.get() + *d);
            Ok(())
        }
        fn send(&mut self, n: u64) -> io::Result<()> {
            let d = self
                .send
                .as_ref()
                .map_err(|e| io::Error::new(e.kind(), "scripted"))?;
            self.clock.set(self.clock.get() + *d);
            self.sent = Some(n);
            Ok(())
        }
        fn status_line(&mut self) -> io::Result<Vec<u8>> {
            let (d, line) = self
                .answer
                .as_ref()
                .map_err(|e| io::Error::new(e.kind(), "scripted"))?;
            self.clock.set(self.clock.get() + *d);
            Ok(line.to_vec())
        }
    }

    fn upload_with(
        open: io::Result<Duration>,
        send: io::Result<Duration>,
        answer: io::Result<(Duration, &'static [u8])>,
    ) -> io::Result<Upload> {
        let clock = std::rc::Rc::new(std::cell::Cell::new(Duration::ZERO));
        let base = Instant::now();
        let mut session = FakeUpload {
            clock: clock.clone(),
            open,
            send,
            answer,
            sent: None,
        };
        let now = move || base + clock.get();
        timed_upload(&mut session, UP_BYTES, &now)
    }

    const OK_LINE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n";
    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn an_upload_is_timed_from_its_handshake_to_its_answer() {
        // Lookup, connect and handshake 40 ms; head and body 70 ms; the
        // server's answer 10 ms after the last byte. The payload is 80 ms:
        // the 40 ms of setup was inside the old figure, and at 2 MB it read
        // 133 Mbps where the data crossed at 200.
        let up = upload_with(Ok(ms(40)), Ok(ms(70)), Ok((ms(10), OK_LINE))).unwrap();
        assert_eq!(
            up,
            Upload {
                bytes: UP_BYTES,
                setup: ms(40),
                payload: ms(80)
            }
        );
        assert_eq!(mbps(up.bytes, up.payload), Some(200.0));
        assert_eq!(
            mbps(up.bytes, up.setup + up.payload),
            Some(133.33333333333334)
        );
    }

    #[test]
    fn an_upload_that_is_not_answered_with_success_is_no_upload() {
        let refused = io::ErrorKind::ConnectionRefused;
        for (open, send, answer, why) in [
            (
                Err(io::Error::from(refused)),
                Ok(ms(70)),
                Ok((ms(10), OK_LINE)),
                "no connection",
            ),
            (
                Ok(ms(40)),
                Err(io::Error::from(io::ErrorKind::TimedOut)),
                Ok((ms(10), OK_LINE)),
                "the body did not go",
            ),
            (
                Ok(ms(40)),
                Ok(ms(70)),
                Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                "closed before an answer",
            ),
            (
                Ok(ms(40)),
                Ok(ms(70)),
                Ok((ms(10), b"HTTP/1.1 413 Payload Too Large\r\n" as &[u8])),
                "refused by the server",
            ),
            (
                Ok(ms(40)),
                Ok(ms(70)),
                Ok((ms(10), b"HTTP/1.1 301 Moved\r\n" as &[u8])),
                "a redirect is not the answer",
            ),
            (
                Ok(ms(40)),
                Ok(ms(70)),
                Ok((ms(10), b"<html>captive portal</html>\r\n" as &[u8])),
                "not HTTP",
            ),
        ] {
            assert!(upload_with(open, send, answer).is_err(), "{why}");
        }
        // A refusal keeps its status, so a quota's 429 is told apart.
        let e = upload_with(
            Ok(ms(40)),
            Ok(ms(70)),
            Ok((ms(10), b"HTTP/1.1 429 Too Many Requests\r\n" as &[u8])),
        )
        .unwrap_err();
        assert_eq!(Failure::of(&e), Failure::Status(429));
    }

    #[test]
    fn only_an_https_host_and_path_is_uploaded_to() {
        assert_eq!(
            https_parts(CLOUDFLARE_UP).unwrap(),
            ("speed.cloudflare.com", "/__up")
        );
        assert_eq!(
            https_parts("https://speed.example").unwrap(),
            ("speed.example", "/")
        );
        for bad in [
            "http://speed.cloudflare.com/__up",
            "https:///__up",
            "https://user@speed.cloudflare.com/__up",
            "https://speed.cloudflare.com:8443/__up",
            "https://speed.cloudflare.com/__up now",
            "speed.cloudflare.com/__up",
        ] {
            assert!(https_parts(bad).is_err(), "{bad}");
        }
    }

    /// A rate exactly as the arithmetic gives it: the fake's durations and
    /// its clock are both scripted, so nothing but rounding separates them.
    fn exactly(got: Option<f64>, want: f64) -> bool {
        got.is_some_and(|g| (g - want).abs() <= want * 1e-9)
    }

    #[test]
    fn a_rounds_window_runs_from_the_first_payload_not_from_the_connections() {
        // Two uploads called together: one spends 500 ms in its handshake,
        // the other 200 ms; each payload then takes 1 s. The data crossed
        // between 0.2 s and 1.5 s: 4 MB over 1.3 s, not over 1.5 s.
        //
        // The durations are the fake's figures, and so is the clock that
        // places each thread's start (`Transfer::now`). On the real clock a
        // thread started late moved either end, and the 2 % band failed
        // under Rosetta (2026-10-08) and on a loaded machine (2026-09-28).
        let fake = FakeTransfer::new();
        fake.upload_ok_after(0.5, UP_BYTES, 1.0);
        fake.upload_ok_after(0.2, UP_BYTES, 1.0);
        let t: Arc<dyn Transfer> = fake.clone();
        let (rate, moved, _) =
            upload_round(&t, CLOUDFLARE_UP, UP_STREAMS, UP_BYTES, TRANSFER_TIMEOUT);
        assert!(exactly(rate, 4_000_000.0 * 8.0 / 1.3 / 1e6), "{rate:?}");
        assert_eq!(moved, 4_000_000);

        // A slow handshake on both costs the figure nothing at all.
        let fake = FakeTransfer::new();
        fake.upload_ok_after(1.0, UP_BYTES, 0.10);
        fake.upload_ok_after(1.0, UP_BYTES, 0.10);
        let t: Arc<dyn Transfer> = fake.clone();
        let (rate, _, _) = upload_round(&t, CLOUDFLARE_UP, UP_STREAMS, UP_BYTES, TRANSFER_TIMEOUT);
        assert!(exactly(rate, 320.0), "{rate:?}");
    }

    /// When each upload's thread started is part of its window: two equal
    /// uploads whose threads start 0.1 s and 0.2 s after the round began
    /// crossed between 0.1 s and 1.2 s, 4 MB over 1.1 s. The same is true
    /// of a download round's streams.
    #[test]
    fn a_stream_that_starts_late_moves_its_rounds_window() {
        let fake = FakeTransfer::new();
        fake.clock_steps(0.1);
        fake.upload_ok(UP_BYTES, 1.0);
        fake.upload_ok(UP_BYTES, 1.0);
        let t: Arc<dyn Transfer> = fake.clone();
        let (rate, _, _) = upload_round(&t, CLOUDFLARE_UP, UP_STREAMS, UP_BYTES, TRANSFER_TIMEOUT);
        assert!(exactly(rate, 4_000_000.0 * 8.0 / 1.1 / 1e6), "{rate:?}");

        let fake = FakeTransfer::new();
        fake.clock_steps(0.1);
        fake.download_ok(3_000_000, 1.0);
        fake.download_ok(3_000_000, 1.0);
        let t: Arc<dyn Transfer> = fake.clone();
        let (rate, _, streams, _) = parallel_download(&t, CLOUDFLARE_DOWN, 2, TRANSFER_TIMEOUT);
        assert!(exactly(rate, 6_000_000.0 * 8.0 / 1.1 / 1e6), "{rate:?}");
        let mut starts: Vec<f64> = streams.iter().map(|s| s.started_at).collect();
        starts.sort_by(f64::total_cmp);
        assert_eq!(starts.len(), 2);
        assert!(
            (starts[0] - 0.1).abs() < 1e-9 && (starts[1] - 0.2).abs() < 1e-9,
            "{starts:?}"
        );
    }

    #[test]
    fn one_stalled_upload_no_longer_decides_the_figure() {
        // A Windows laptop, 2026-09-17: a 2 MB upload that met one
        // loss-recovery pause read 60 Mbps on a line that carries 200. In
        // a round its partner finishes on time, and the stall stretches
        // only that round's window.
        let fake = FakeTransfer::new();
        for _ in 0..STREAMS {
            fake.download_ok(3_000_000, 0.5);
        }
        fake.upload_ok(UP_BYTES, 0.08);
        fake.upload_ok(UP_BYTES, 0.27);
        rounds_at(&fake, &[400.0, 380.0]);
        let t: Arc<dyn Transfer> = fake.clone();
        let r = content_test(&t, Sizes::default(), &clock_at(1.0));
        assert!(
            near(r.up_mbps, 380.0),
            "the stalled round is not the figure: {:?}",
            r.up_mbps
        );
        assert_eq!(r.bytes, 12_000_000 + 12_000_000);
    }

    #[test]
    fn a_round_is_its_uploads_over_the_window_they_shared() {
        let fake = FakeTransfer::new();
        fake.upload_ok(UP_BYTES, 0.1);
        fake.upload_ok(UP_BYTES, 0.2);
        let t: Arc<dyn Transfer> = fake.clone();
        let (rate, moved, _) =
            upload_round(&t, CLOUDFLARE_UP, UP_STREAMS, UP_BYTES, TRANSFER_TIMEOUT);
        // 4 MB over the longer upload's 0.2 s, not the sum of 160 and 80.
        assert!(exactly(rate, 160.0), "{rate:?}");
        assert_eq!(moved, 4_000_000);

        // One upload of the pair failed: its partner's bytes still crossed,
        // but the round has no rate.
        let fake = FakeTransfer::new();
        fake.upload_ok(UP_BYTES, 0.1);
        fake.upload_fail();
        let t: Arc<dyn Transfer> = fake.clone();
        let (rate, moved, _) =
            upload_round(&t, CLOUDFLARE_UP, UP_STREAMS, UP_BYTES, TRANSFER_TIMEOUT);
        assert_eq!(rate, None);
        assert_eq!(moved, 2_000_000);
        let posts = fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("POST"))
            .count();
        assert_eq!(posts, 2, "both were sent together");
    }

    #[test]
    fn the_laptops_own_rounds_give_their_medians() {
        // Two sets of five rounds of two 2 MB uploads, measured back to back
        // on the laptop through this client, in the order sent.
        for (rates, want) in [
            ([251.0, 211.0, 157.0, 250.0, 40.0], 211.0),
            ([118.0, 2.0, 161.0, 9.0, 143.0], 118.0),
        ] {
            let fake = FakeTransfer::new();
            rounds_at(&fake, &rates);
            let t: Arc<dyn Transfer> = fake.clone();
            // Recorded as five rounds (2026-09-17); the median is the same
            // function whatever the count.
            let (up, moved, got, _) =
                upload_median(&t, CLOUDFLARE_UP, UP_BYTES, UP_STREAMS, 5, TRANSFER_TIMEOUT);
            assert!(near(up, want), "{rates:?}: {up:?}");
            assert_eq!(moved, 20_000_000);
            assert_eq!(got.len(), 5);
        }
    }

    #[test]
    fn three_rounds_make_the_figure_and_one_failed_round_leaves_none() {
        // The check's own count (2026-09-25): three rounds, their median.
        let fake = FakeTransfer::new();
        rounds_at(&fake, &[100.0, 2.0, 150.0]);
        let t: Arc<dyn Transfer> = fake.clone();
        let (up, moved, rates, fail) = upload_median(
            &t,
            CLOUDFLARE_UP,
            UP_BYTES,
            UP_STREAMS,
            UP_RUNS,
            TRANSFER_TIMEOUT,
        );
        assert!(near(up, 100.0), "one stall is outvoted: {up:?}");
        assert_eq!((moved, rates.len(), fail), (12_000_000, 3, None));

        // A round that fails leaves two, which is not a median: no figure,
        // and why.
        let fake = FakeTransfer::new();
        rounds_at(&fake, &[100.0, 180.0]);
        fake.upload_refused(429);
        fake.upload_refused(429);
        let t: Arc<dyn Transfer> = fake.clone();
        let (up, _, rates, fail) = upload_median(
            &t,
            CLOUDFLARE_UP,
            UP_BYTES,
            UP_STREAMS,
            UP_RUNS,
            TRANSFER_TIMEOUT,
        );
        assert_eq!(up, None, "unknown, never two samples dressed as a median");
        assert_eq!(rates.len(), 2);
        assert_eq!(fail, Some(Failure::Status(429)));
    }

    #[test]
    fn uploads_stop_at_the_first_failed_round_and_three_still_make_a_median() {
        let fake = FakeTransfer::new();
        rounds_at(&fake, &[100.0, 180.0, 150.0]);
        fake.upload_fail();
        fake.upload_ok(UP_BYTES, 0.1);
        rounds_at(&fake, &[999.0]); // never sent: the check stopped
        let t: Arc<dyn Transfer> = fake.clone();
        // Five rounds asked for, so the stop is inside the run.
        let (up, moved, rates, _) =
            upload_median(&t, CLOUDFLARE_UP, UP_BYTES, UP_STREAMS, 5, TRANSFER_TIMEOUT);
        assert!(near(up, 150.0), "{up:?}");
        assert_eq!(
            moved,
            3 * 4_000_000 + 2_000_000,
            "only what crossed, the failed round's partner included"
        );
        assert_eq!(rates.len(), 3);
        let posts = fake
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.starts_with("POST"))
            .count();
        assert_eq!(
            posts, 8,
            "three rounds that worked and the one that failed, no more"
        );
    }

    #[test]
    fn fewer_than_three_rounds_is_no_upload_figure() {
        // Two samples are not a median; one is not either. Unknown, never
        // a single sample dressed as one, and never zero.
        let fake = FakeTransfer::new();
        for _ in 0..STREAMS {
            fake.download_ok(3_000_000, 0.5);
        }
        rounds_at(&fake, &[120.0, 140.0]);
        fake.upload_fail();
        fake.upload_fail();
        let t: Arc<dyn Transfer> = fake.clone();
        let r = content_test(&t, Sizes::default(), &clock_at(1.0));
        assert!(r.ok, "the download still decides");
        assert_eq!(r.up_mbps, None);
        assert_eq!(
            r.bytes,
            12_000_000 + 8_000_000,
            "the data used is still counted"
        );
    }

    #[test]
    fn the_median_lies_between_the_slowest_and_the_fastest_upload() {
        assert_eq!(median_of(&[]), None);
        assert_eq!(median_of(&[42.0]), Some(42.0));
        assert_eq!(median_of(&[10.0, 30.0, 20.0, 40.0]), Some(25.0));
        assert_eq!(median_of(&[5.0, 1.0, 3.0]), Some(3.0));
        // Every round's rate is its bytes over the window its uploads
        // occupied, so none exceeds the line; the median sits among them
        // and cannot either.
        let mut seed = 0x9e37_79b9_u64;
        for _ in 0..500 {
            let n = 3 + (seed % 3) as usize;
            let v: Vec<f64> = (0..n)
                .map(|_| {
                    seed = seed
                        .wrapping_mul(6364136223846793005)
                        .wrapping_add(1442695040888963407);
                    1.0 + (seed >> 33) as f64 % 400.0
                })
                .collect();
            let m = median_of(&v).unwrap();
            let lo = v.iter().copied().fold(f64::INFINITY, f64::min);
            let hi = v.iter().copied().fold(0.0, f64::max);
            assert!(lo <= m && m <= hi, "{v:?} -> {m}");
        }
    }

    #[test]
    fn zero_bytes_or_zero_seconds_is_no_rate() {
        assert_eq!(mbps(0, Duration::from_secs(1)), None);
        assert_eq!(mbps(1000, Duration::ZERO), None);
        assert_eq!(mbps(1_000_000, Duration::from_secs(1)), Some(8.0));
        let mut z = Zeros::new(10);
        let mut buf = [1u8; 8];
        assert_eq!(z.read(&mut buf).unwrap(), 8);
        assert!(buf.iter().all(|b| *b == 0));
        assert_eq!(z.read(&mut buf).unwrap(), 2);
        assert_eq!(z.read(&mut buf).unwrap(), 0, "bounded: it ends");
    }

    #[test]
    fn stream_size_never_falls_below_the_floor() {
        let fake = FakeTransfer::new();
        for _ in 0..4 {
            fake.download_ok(0, 1.0);
        }
        fake.upload_ok(0, 1.0);
        let t: Arc<dyn Transfer> = fake.clone();
        let _ = content_test(
            &t,
            Sizes {
                // A hint far below anything measurable: the floor holds.
                down_hint_mbps: Some(0.01),
                up_hint_mbps: Some(0.01),
                streams: 4,
                up_runs: 1,
                up_streams: 1,
                ..Sizes::default()
            },
            &clock_at(1.0),
        );
        let calls = fake.calls.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|c| c.ends_with(&format!("bytes={CONTENT_STREAM_FLOOR}"))),
            "{calls:?}"
        );
    }

    #[test]
    fn the_first_request_travels_with_the_check_and_a_failed_one_is_no_field() {
        let t = FakeTransfer::new();
        for _ in 0..STREAMS {
            t.download_ok(3_000_000, 1.0);
        }
        t.upload_ok(UP_BYTES, 1.0);
        let transfer: Arc<dyn Transfer> = t.clone();
        let r = content_test(&transfer, Sizes::default(), &clock_at(1.0));
        assert_eq!(
            r.first_request, None,
            "no phases, and the speed figures stand"
        );
        assert!(r.ok);
        let phases = RequestPhases {
            dns_ms: 14.0,
            http: crate::probe::http::Phases {
                connect_ms: 9.0,
                tls_ms: 22.0,
                wait_ms: 40.0,
                total_ms: 71.0,
            },
        };
        *t.first.lock().unwrap() = Some(phases);
        for _ in 0..STREAMS {
            t.download_ok(3_000_000, 1.0);
        }
        t.upload_ok(UP_BYTES, 1.0);
        let r = content_test(&transfer, Sizes::default(), &clock_at(1.0));
        assert_eq!(r.first_request, Some(phases));
    }

    #[test]
    fn a_rescued_connect_withholds_every_figure_it_is_inside_but_not_the_lookup() {
        let p = |connect_ms: f64| RequestPhases {
            dns_ms: 31.04,
            http: crate::probe::http::Phases {
                connect_ms,
                tls_ms: 22.0,
                wait_ms: 40.0,
                total_ms: connect_ms + 62.0,
            },
        };
        let ok = phases_for_record(&p(9.0), Some(8.5));
        assert_eq!(ok.dns_ms, Some(31.0));
        assert_eq!(ok.connect_ms, Some(9.0));
        assert_eq!(ok.ttfb_ms, Some(71.0));
        // 1009 ms over an 8.5 ms path: a SYN retransmit.
        let rescued = phases_for_record(&p(1009.0), Some(8.5));
        assert_eq!(
            rescued.dns_ms,
            Some(31.0),
            "the lookup is its own measurement"
        );
        assert_eq!(
            (
                rescued.connect_ms,
                rescued.tls_ms,
                rescued.wait_ms,
                rescued.ttfb_ms
            ),
            (None, None, None, None)
        );
        // On a 150 ms path, 1000 ms of connect is delay, not a timer.
        assert_eq!(
            phases_for_record(&p(1000.0), Some(150.0)).connect_ms,
            Some(1000.0)
        );
        // No baseline: past the margin is withheld.
        assert_eq!(phases_for_record(&p(950.0), None).ttfb_ms, None);
        // Invariant: the total is never below the connect it contains.
        assert!(ok.ttfb_ms.unwrap() >= ok.connect_ms.unwrap());
    }

    #[test]
    fn window_pings_split_idle_before_and_loaded_during() {
        let mut list = Vec::new();
        for i in 0..120 {
            // 60 s before: idle at 10 ms.
            list.push(Sample::new(940.0 + i as f64 * 0.5, Some(10.0), false));
        }
        for i in 0..10 {
            // during the check: 40 ms, alternating for jitter.
            let rtt = if i % 2 == 0 { 40.0 } else { 44.0 };
            list.push(Sample::new(1000.0 + i as f64 * 0.5, Some(rtt), true));
        }
        list.push(Sample::new(1005.5, Some(12.0), false)); // after: excluded
        let w = window_pings(&[list], 1000.0, 1005.0);
        assert_eq!(w.ping_idle, Some(10.0));
        assert_eq!(w.ping_loaded, Some(42.0));
        assert_eq!(w.jitter, Some(4.0));
        let none = window_pings(&[vec![]], 1000.0, 1005.0);
        assert_eq!(none, WindowPings::default(), "no samples, no figures");
    }

    /// A stream above the request's cap is requests of at most the cap,
    /// even, summing to it; within the cap it is the one request it was.
    #[test]
    fn a_stream_splits_into_even_requests_within_the_cap() {
        let cap = CONTENT_DOWN_REQUEST_CAP;
        assert_eq!(split_requests(4_687_500, cap), vec![4_687_500]);
        assert_eq!(split_requests(cap, cap), vec![cap]);
        assert_eq!(split_requests(cap + 1, cap), vec![4_000_001, 4_000_000]);
        let r = split_requests(93_750_000, cap);
        assert_eq!(r, vec![7_812_500; 12]);
        let r = split_requests(SERVER_DOWN_STREAM_CAP, cap);
        assert_eq!(r.len(), 13);
        assert_eq!(r.iter().sum::<u64>(), SERVER_DOWN_STREAM_CAP);
        assert!(r.iter().all(|n| *n <= cap && *n >= cap / 2), "{r:?}");
        // Requests differ by a byte at most.
        assert!(r.iter().max().unwrap() - r.iter().min().unwrap() <= 1);
        // No cap is one request.
        assert_eq!(split_requests(SERVER_DOWN_STREAM_CAP, 0), vec![100_000_000]);
    }

    /// A person's computer asks, byte for byte, what it asked before the
    /// server caps (2026-12-11): every stream one request on its own
    /// connection within 8 MB, every upload within 2 MB, the same warm-up.
    /// The figures are written out, not read from the constants, so moving
    /// a constant cannot move this.
    #[test]
    fn a_persons_computer_asks_exactly_what_it_always_asked() {
        let d = Sizes::default();
        assert_eq!(Sizes::for_install(false), d);
        assert_eq!(
            (
                d.down_cap,
                d.down_request_cap,
                d.up_cap,
                d.streams,
                d.up_runs,
                d.up_streams,
                d.sustain_target_s
            ),
            (8_000_000, 8_000_000, 2_000_000, 4, 3, 2, 1.5)
        );
        // Today's sizing, by the formula the check has used since 2026-09-21.
        let was = |hint: Option<f64>, streams: f64, cap: u64| -> u64 {
            match hint.filter(|h| *h > 0.0 && h.is_finite()) {
                None => cap,
                Some(h) => ((h / streams / 8.0 * 1.5 * 1e6) as u64).clamp(500_000, cap),
            }
        };
        for (down, up) in [
            (None, None),
            (Some(5.0), Some(1.0)),
            (Some(100.0), Some(20.0)),
            (Some(170.0), Some(21.0)),
            (Some(400.0), Some(100.0)),
            (Some(2000.0), Some(1300.0)),
            (Some(100_000.0), Some(100_000.0)),
        ] {
            let t = FakeTransfer::new();
            for _ in 0..STREAMS {
                t.download_ok(0, 0.5);
            }
            for _ in 0..UP_RUNS * UP_STREAMS {
                t.upload_ok(0, 0.5);
            }
            let transfer: Arc<dyn Transfer> = t.clone();
            let sizes = Sizes {
                down_hint_mbps: down,
                up_hint_mbps: up,
                ..Sizes::for_install(false)
            };
            let r = content_test(&transfer, sizes, &clock_at(100.0));
            assert!(r.ok);
            let n = was(down, 4.0, 8_000_000);
            let u = was(up, 2.0, 2_000_000);
            let mut want = vec![
                format!("FIRST {FIRST_REQUEST_HOST}/__down?bytes=1024"),
                format!("WARM {CLOUDFLARE_DOWN}1024"),
            ];
            want.extend((0..4).map(|_| format!("GET {CLOUDFLARE_DOWN}{n}")));
            want.extend((0..6).map(|_| format!("POST {CLOUDFLARE_UP} {u}")));
            want.push(format!("TRACE {}", trace::TRACE_URL));
            assert_eq!(*t.calls.lock().unwrap(), want, "hints {down:?} {up:?}");
        }
    }

    /// On a server a stream sized for 1.5 s at two gigabits is carried as
    /// several requests of at most 8 MB on one kept-alive connection, never
    /// one larger request, and its uploads reach the server's own cap.
    #[test]
    fn a_server_carries_a_fast_streams_time_in_requests_of_at_most_8_mb() {
        let t = FakeTransfer::new();
        // 2 Gbit/s over four streams for 1.5 s: 93.75 MB a stream, twelve
        // requests of 7.8125 MB, each scripted at 62.5 ms (500 Mbit/s).
        for _ in 0..STREAMS * 12 {
            t.download_ok(0, 0.0625);
        }
        // 1.3 Gbit/s up over two uploads for 1.5 s: 121.875 MB each.
        for _ in 0..UP_RUNS * UP_STREAMS {
            t.upload_ok(0, 1.5);
        }
        let transfer: Arc<dyn Transfer> = t.clone();
        let sizes = Sizes {
            down_hint_mbps: Some(2000.0),
            up_hint_mbps: Some(1300.0),
            ..Sizes::for_install(true)
        };
        assert_eq!(
            (sizes.down_cap, sizes.down_request_cap, sizes.up_cap),
            (100_000_000, 8_000_000, 125_000_000)
        );
        let r = content_test(&transfer, sizes, &clock_at(100.0));
        assert!(r.ok, "{r:?}");
        let calls = t.calls.lock().unwrap().clone();
        let kept: Vec<u64> = calls
            .iter()
            .filter_map(|c| c.strip_prefix(&format!("KEPT {CLOUDFLARE_DOWN}")))
            .map(|n| n.parse().unwrap())
            .collect();
        assert_eq!(kept, vec![7_812_500; 4 * 12]);
        assert!(
            !calls.iter().any(|c| c.starts_with("GET ")),
            "no stream on a request of its own: {calls:?}"
        );
        assert!(kept.iter().all(|n| *n <= 8_000_000));
        // Its warm-up goes through the transport that times the streams.
        assert!(calls.contains(&format!("WARM KEPT {CLOUDFLARE_DOWN}1024")));
        assert!(!calls.iter().any(|c| c.starts_with("WARM https")));
        let ups: Vec<&String> = calls.iter().filter(|c| c.starts_with("POST")).collect();
        assert_eq!(ups.len(), 6);
        assert!(ups.iter().all(|c| c.ends_with(" 121875000")), "{ups:?}");
        assert_eq!(r.bytes, 4 * 93_750_000 + 6 * 121_875_000);
        // Each stream's 93.75 MB over its 0.75 s, four at once: 4 Gbit/s.
        assert!(near(r.down_mbps, 4000.0), "{:?}", r.down_mbps);

        // The first check on a network sends the caps: 100 MB a stream in
        // thirteen requests, 125 MB an upload.
        let t = FakeTransfer::new();
        for _ in 0..STREAMS * 13 {
            t.download_ok(0, 0.05);
        }
        for _ in 0..UP_RUNS * UP_STREAMS {
            t.upload_ok(0, 1.0);
        }
        let transfer: Arc<dyn Transfer> = t.clone();
        let r = content_test(&transfer, Sizes::server(), &clock_at(100.0));
        assert!(r.ok);
        let calls = t.calls.lock().unwrap().clone();
        let kept: Vec<u64> = calls
            .iter()
            .filter_map(|c| c.strip_prefix(&format!("KEPT {CLOUDFLARE_DOWN}")))
            .map(|n| n.parse().unwrap())
            .collect();
        assert_eq!(kept.len(), 4 * 13);
        assert_eq!(kept.iter().sum::<u64>(), 4 * SERVER_DOWN_STREAM_CAP);
        assert!(kept.iter().all(|n| *n <= CONTENT_DOWN_REQUEST_CAP));
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("POST")).count(),
            UP_RUNS * UP_STREAMS
        );
        assert!(
            calls
                .iter()
                .filter(|c| c.starts_with("POST"))
                .all(|c| c.ends_with(&format!(" {SERVER_UP_STREAM_CAP}")))
        );
        // The most a server's check moves: 400 MB down and 750 MB up.
        assert_eq!(r.bytes, 400_000_000 + 750_000_000);

        // A slow server line's stream fits one request and is asked as a
        // person's is: the request's cap, not the install, decides.
        let t = FakeTransfer::new();
        for _ in 0..STREAMS {
            t.download_ok(0, 0.5);
        }
        for _ in 0..UP_RUNS * UP_STREAMS {
            t.upload_ok(0, 0.5);
        }
        let transfer: Arc<dyn Transfer> = t.clone();
        let sizes = Sizes {
            down_hint_mbps: Some(100.0),
            up_hint_mbps: Some(20.0),
            ..Sizes::server()
        };
        content_test(&transfer, sizes, &clock_at(100.0));
        let calls = t.calls.lock().unwrap().clone();
        assert_eq!(
            calls
                .iter()
                .filter(|c| **c == format!("GET {CLOUDFLARE_DOWN}4687500"))
                .count(),
            4
        );
        assert!(calls.contains(&format!("WARM {CLOUDFLARE_DOWN}1024")));
    }

    /// A refusal in the middle of a server's stream fails that stream and
    /// is the check's `failure`, as a refused single request is.
    #[test]
    fn a_refused_request_inside_a_kept_stream_is_the_checks_failure() {
        let t = FakeTransfer::new();
        // Every stream's requests refused: no figure, and why.
        for _ in 0..STREAMS * 13 {
            t.download_refused(429);
        }
        for _ in 0..UP_RUNS * UP_STREAMS {
            t.upload_ok(0, 1.0);
        }
        let transfer: Arc<dyn Transfer> = t.clone();
        let r = content_test(&transfer, Sizes::server(), &clock_at(100.0));
        assert!(!r.ok);
        assert_eq!(r.failure.as_deref(), Some("down:http-429"));
    }

    /// One connection, scripted: answers are released one per request
    /// written, as a server answers a pipelined connection, and once they
    /// run out a read stalls with `then`.
    struct Duplex {
        answers: std::collections::VecDeque<Vec<u8>>,
        current: io::Cursor<Vec<u8>>,
        released: usize,
        written: Vec<u8>,
        heads_at_first_read: Option<usize>,
        then: io::ErrorKind,
    }

    impl Duplex {
        fn new(answers: Vec<Vec<u8>>) -> Duplex {
            Duplex {
                answers: answers.into(),
                current: io::Cursor::new(Vec::new()),
                released: 0,
                written: Vec::new(),
                heads_at_first_read: None,
                then: io::ErrorKind::WouldBlock,
            }
        }
        fn heads(&self) -> usize {
            self.written.windows(4).filter(|w| w == b"GET ").count()
        }
    }

    impl Read for Duplex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.heads_at_first_read.is_none() {
                self.heads_at_first_read = Some(self.heads());
            }
            loop {
                let got = self.current.read(buf)?;
                if got > 0 {
                    return Ok(got);
                }
                if self.released >= self.heads() {
                    return Err(io::Error::new(self.then, "stalled"));
                }
                let Some(next) = self.answers.pop_front() else {
                    return Err(io::Error::new(self.then, "stalled"));
                };
                self.current = io::Cursor::new(next);
                self.released += 1;
            }
        }
    }

    impl Write for Duplex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn answer(code: u16, body: usize, extra: &str) -> Vec<u8> {
        let mut a = format!(
            "HTTP/1.1 {code} X\r\nContent-Type: application/octet-stream\r\n{extra}Content-Length: {body}\r\n\r\n"
        )
        .into_bytes();
        a.extend(std::iter::repeat_n(7u8, body));
        a
    }

    fn far() -> Instant {
        Instant::now() + Duration::from_secs(3600)
    }

    /// The requests go out in order, the next asked before the last is
    /// read, every answer read to its end and no further, and the stream is
    /// their bodies.
    #[test]
    fn a_kept_stream_asks_one_ahead_and_reads_each_answer_whole() {
        let mut d = Duplex::new(vec![
            answer(200, 1000, ""),
            answer(200, 1000, ""),
            answer(200, 500, ""),
        ]);
        let r = kept_downloads(&mut d, "agent/1", &[1000, 1000, 500], far(), &Instant::now);
        assert_eq!(r.unwrap().0, 2500);
        assert_eq!(d.heads_at_first_read, Some(KEPT_DEPTH));
        let (host, path) = https_parts(CLOUDFLARE_DOWN).unwrap();
        let want: String = [1000, 1000, 500]
            .iter()
            .map(|n| {
                format!("GET {path}{n} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: agent/1\r\n\r\n")
            })
            .collect();
        assert_eq!(String::from_utf8(d.written.clone()).unwrap(), want);
        assert!(d.answers.is_empty() && d.current.position() == d.current.get_ref().len() as u64);
    }

    /// The check's time running out with a request in flight leaves the
    /// completed requests as the stream, timed to the last of them; with
    /// none completed it is a timeout, and a refusal is never a cut.
    #[test]
    fn a_kept_stream_cut_by_its_time_keeps_its_completed_requests() {
        let mut d = Duplex::new(vec![answer(200, 1000, "")]);
        let (bytes, _) =
            kept_downloads(&mut d, "a", &[1000, 1000, 1000], far(), &Instant::now).unwrap();
        assert_eq!(bytes, 1000, "only the completed request counts");

        let mut d = Duplex::new(vec![answer(200, 1000, "")]);
        d.then = io::ErrorKind::TimedOut;
        assert_eq!(
            kept_downloads(&mut d, "a", &[1000, 1000], far(), &Instant::now)
                .unwrap()
                .0,
            1000
        );

        // Nothing completed: the stream timed out.
        let mut d = Duplex::new(vec![]);
        let e = kept_downloads(&mut d, "a", &[1000], far(), &Instant::now).unwrap_err();
        assert_eq!(Failure::of(&e), Failure::Timeout);

        // Past its deadline before it starts, nothing is asked.
        let mut d = Duplex::new(vec![answer(200, 1000, "")]);
        let e = kept_downloads(&mut d, "a", &[1000], Instant::now(), &Instant::now).unwrap_err();
        assert_eq!(Failure::of(&e), Failure::Timeout);
        assert!(d.written.is_empty());

        // No request asked once the deadline has passed: the clock passes
        // it after the first answer, so the third is never asked.
        let t0 = Instant::now();
        let reads = std::cell::Cell::new(0);
        let clock = || {
            reads.set(reads.get() + 1);
            // Two asks and the first answer's completion are before it.
            if reads.get() <= 3 {
                t0
            } else {
                t0 + Duration::from_secs(60)
            }
        };
        let mut d = Duplex::new(vec![answer(200, 1000, ""), answer(200, 1000, "")]);
        let (bytes, last) = kept_downloads(
            &mut d,
            "a",
            &[1000, 1000, 1000],
            t0 + Duration::from_secs(30),
            &clock,
        )
        .unwrap();
        assert_eq!(bytes, 2000, "the request asked before the deadline is read");
        assert_eq!(d.heads(), 2);
        assert!(last > t0);

        // A refusal after a completed request fails the stream.
        let mut d = Duplex::new(vec![answer(200, 1000, ""), answer(429, 0, "")]);
        let e = kept_downloads(&mut d, "a", &[1000, 1000], far(), &Instant::now).unwrap_err();
        assert_eq!(Failure::of(&e), Failure::Status(429));
    }

    /// An answer the stream cannot trust is refused, never read past.
    #[test]
    fn a_kept_answer_must_declare_a_length_within_what_was_asked() {
        let read = |a: Vec<u8>, asked: u64| {
            let mut r = io::BufReader::new(io::Cursor::new(a));
            read_kept_answer(&mut r, asked)
        };
        assert_eq!(read(answer(200, 10, ""), 10).unwrap(), 10);
        assert_eq!(read(answer(200, 5, ""), 10).unwrap(), 5);
        for bad in [
            answer(200, 11, ""),
            answer(200, 10, "Transfer-Encoding: chunked\r\n"),
            answer(200, 10, "Content-Length: 9\r\n"),
            b"HTTP/1.1 200 OK\r\n\r\n".to_vec(),
            b"nonsense\r\n\r\n".to_vec(),
            [b"HTTP/1.1 200 OK\r\nX: ".as_slice(), &[b'y'; KEPT_HEAD_MAX]].concat(),
        ] {
            assert_eq!(
                read(bad.clone(), 10).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{}",
                String::from_utf8_lossy(&bad[..bad.len().min(80)])
            );
        }
        // A body cut short is the connection's end, not a figure.
        let mut short = answer(200, 10, "");
        short.truncate(short.len() - 3);
        assert_eq!(
            read(short, 10).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        // Two answers back to back: the first read leaves the second whole.
        let mut r = io::BufReader::new(io::Cursor::new(
            [answer(200, 3, ""), answer(200, 4, "")].concat(),
        ));
        assert_eq!(read_kept_answer(&mut r, 8).unwrap(), 3);
        assert_eq!(read_kept_answer(&mut r, 8).unwrap(), 4);
    }
}
