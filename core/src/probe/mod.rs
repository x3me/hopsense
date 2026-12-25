//! The probes: persistent ICMP echo and TCP-handshake instruments feeding a
//! [`Series`] each. Port of `PingProbe` / `TcpProbe` from
//! `nexthopd/probes.py` (0.2.26), with the platform's own ICMP mechanism in
//! place of a `ping` process: an unprivileged datagram socket on Unix,
//! `IcmpSendEcho2` on Windows, and — on Linux only, when the datagram socket
//! is refused — the reference's `ping -O -D` parser as a development fallback.
//!
//! A probe never raises into the daemon: it backs off and keeps trying while
//! the series records losses. No probe ever binds a listening socket.

use std::io;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::bench::Kind;
use crate::series::Series;

pub mod dns;
pub mod dns_check;
pub mod dns_common;
pub mod dns_server;
pub mod echo_ring;
pub mod http;
pub mod pair;
pub mod quic;
pub mod tcp;

#[cfg(unix)]
pub mod icmp_unix;
#[cfg(windows)]
pub mod icmp_windows;
#[cfg(target_os = "linux")]
pub mod ping_cmd;

/// The reference's `ping` floor.
pub const PING_INTERVAL_FLOOR_S: f64 = 0.2;
/// The reference's TCP floor.
pub const TCP_INTERVAL_FLOOR_S: f64 = 0.25;
/// A pending probe older than `interval * 2.5 + 1.0` is a loss; in the
/// model since 2026-10-02, where the web check reads it too.
pub use crate::series::pending_grace_s;

/// Whether a probe thread's own loop stalled between two passes: longer than
/// a pending probe's grace period on the awake clock ([`crate::awake`]), so
/// every probe outstanding across it had its grace period run out while
/// nobody was watching. A reply the kernel buffered during the stall would be
/// timed at the read, and a freeze of the thread would be published as
/// latency (2026-09-13, `design/unwatched-time.md`).
pub fn thread_stalled(prev_awake: f64, awake: f64, interval_s: f64) -> bool {
    awake - prev_awake > pending_grace_s(interval_s)
}

/// The longest an ICMP thread waits on a reply before it looks again: what
/// a stop may wait for ([`ProbeHandle::stop`] joins the thread).
pub const REPLY_WAIT_MAX: Duration = Duration::from_millis(250);

/// How long an ICMP thread waits for a reply: until its next send or
/// `expiry`, the oldest request's grace running out, whichever is first;
/// never longer than [`REPLY_WAIT_MAX`], and never under a millisecond,
/// since a zero read timeout is refused and a zero poll spins. A reply ends
/// the wait when it arrives. Waits of 50 ms woke a thread twenty times a
/// second for a router that never answers, and three times a probe for a
/// far target, its whole round trip in 50 ms steps (2026-10-14).
pub fn reply_wait(now: Instant, next_send: Instant, expiry: Option<Instant>) -> Duration {
    let until = expiry.map_or(next_send, |e| e.min(next_send));
    until
        .saturating_duration_since(now)
        .clamp(Duration::from_millis(1), REPLY_WAIT_MAX)
}

/// Consecutive refused sends before an instrument is called unable to
/// transmit. One refusal is a hiccup, the same way one lost probe is never
/// an event.
pub const BLOCKED_AFTER_REFUSALS: u32 = 2;

/// Whether the system's words for a refused send are a permission: a
/// firewall or a sandbox saying no to this program (EACCES, EPERM, and
/// Windows' WSAEACCES), rather than the kernel having no way to the
/// destination (unreachable, down, no address).
///
/// The two read the same to a probe and mean different things to a person
/// (design/blocked-and-no-network.md). An app firewall that refuses every
/// probe is this machine's doing; every probe refused as unreachable is a
/// machine with no network, which is what three machines in one house had
/// while its mesh router rebooted, and they were told to grant a permission
/// they already had. macOS's own Local Network denial is neither: it
/// answers a send to an on-link address with "No route to host" while the
/// internet keeps working, so it is told apart by what else was refused,
/// not by its words.
pub fn refused_for_permission(reason: &str) -> bool {
    let r = reason.to_ascii_lowercase();
    r.contains("permission denied")
        || r.contains("operation not permitted")
        || r.contains("access permissions")
        || r.ends_with("(os error 1)")
        || r.ends_with("(os error 13)")
        || r.ends_with("(os error 10013)")
}

/// Why an instrument is producing nothing, when the reason is this machine
/// and not the subscriber's network.
///
/// A send the kernel refuses never reaches the wire, so nothing was asked
/// and nothing can be called lost. The reference makes this distinction by
/// accident — `ping` writes those refusals to stderr and its parser only
/// ever sees stdout, so a probe that cannot transmit produces a silent
/// series rather than a run of losses. We make it on purpose, and unlike
/// the reference we also say so, because "we could not send" and "the
/// router did not answer" are different facts and only one of them is
/// about the subscriber's network.
#[derive(Clone, Debug, PartialEq)]
pub struct Blocked {
    /// The operating system's own words for the last refused send.
    pub reason: String,
    /// When the run of refusals began.
    pub since: f64,
}

impl Blocked {
    /// Refused by a firewall or a sandbox rather than for want of a way
    /// out ([`refused_for_permission`]).
    pub fn for_permission(&self) -> bool {
        refused_for_permission(&self.reason)
    }
}

/// The tail of refused sends, reset by the first one that gets out.
#[derive(Clone, Debug, Default)]
struct Refusals {
    consecutive: u32,
    reason: Option<String>,
    since: Option<f64>,
}

pub type SharedSeries = Arc<Mutex<Series>>;

pub fn wall_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// A probe's stop flag, and the bell that wakes its sleep when the flag is
/// set ([`ProbeControl::stop`], [`ProbeControl::sleep`]).
#[derive(Default)]
struct StopBell {
    stopped: AtomicBool,
    /// Held by a sleeper from its look at the flag to its wait, and by the
    /// stopper to ring, so a stop between the two cannot go unheard.
    lock: Mutex<()>,
    bell: Condvar,
}

/// Everything a running probe shares with the thread driving it.
#[derive(Clone)]
pub struct ProbeControl {
    stop: Arc<StopBell>,
    interval_s: Arc<Mutex<f64>>,
    pub loaded: Arc<AtomicBool>,
    pub series: SharedSeries,
    refusals: Arc<Mutex<Refusals>>,
    /// Set by the daemon while a refused send is also a lost probe
    /// ([`ProbeControl::count_refusals_as_lost`]).
    refusals_lost: Arc<AtomicBool>,
}

impl ProbeControl {
    pub fn new(series: SharedSeries, interval_s: f64, loaded: Arc<AtomicBool>) -> ProbeControl {
        ProbeControl {
            stop: Arc::new(StopBell::default()),
            interval_s: Arc::new(Mutex::new(interval_s)),
            loaded,
            series,
            refusals: Arc::new(Mutex::new(Refusals::default())),
            refusals_lost: Arc::new(AtomicBool::new(false)),
        }
    }

    /// While `on`, a refused send is also recorded as a lost probe. The
    /// daemon's call, made while nothing this machine sends gets out and
    /// its Wi-Fi is still associated: the router behind the access point
    /// is down, as when a mesh node keeps the Wi-Fi up while the main
    /// router reboots, and the router's silence is then the network's, not
    /// this machine's (design/blocked-and-no-network.md). The refusal is still
    /// counted, so the state can be seen to hold and to end.
    pub fn count_refusals_as_lost(&self, on: bool) {
        self.refusals_lost.store(on, Ordering::Relaxed);
    }

    pub fn refusals_count_as_lost(&self) -> bool {
        self.refusals_lost.load(Ordering::Relaxed)
    }
    pub fn interval(&self) -> f64 {
        *self.interval_s.lock().unwrap()
    }
    pub fn set_interval(&self, s: f64) {
        *self.interval_s.lock().unwrap() = s;
    }
    pub fn stopped(&self) -> bool {
        self.stop.stopped.load(Ordering::SeqCst)
    }

    /// Stop the probe: its loop ends at its next look at [`Self::stopped`],
    /// and a [`Self::sleep`] it is in ends now. The only way a probe is
    /// stopped, so no stop can miss a sleeping probe.
    pub fn stop(&self) {
        self.stop.stopped.store(true, Ordering::SeqCst);
        let _held = self
            .stop
            .lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.stop.bell.notify_all();
    }
    /// Asked at the moment a sample lands, so each probe is tagged with the
    /// link state it actually experienced.
    pub fn is_loaded(&self) -> bool {
        self.loaded.load(Ordering::Relaxed)
    }
    pub fn add(&self, t: f64, rtt: Option<f64>) {
        let loaded = self.is_loaded();
        if let Ok(mut s) = self.series.lock() {
            s.add(t, rtt, loaded);
        }
    }

    /// A probe reached the wire. Whatever happens to it now — a reply, or
    /// silence — is a fact about the network, so the refusal run resets.
    pub fn transmitted(&self) {
        if let Ok(mut r) = self.refusals.lock() {
            if r.consecutive > 0 {
                *r = Refusals::default();
            }
        }
    }

    /// The kernel refused the send: nothing reached the wire, so nothing was
    /// asked and **no sample is recorded**, unless the daemon has said that
    /// refusals are lost probes for now ([`Self::count_refusals_as_lost`]).
    /// Returns `true` exactly on the transition into [`Blocked`], so the
    /// caller logs the reason once rather than at every cadence.
    pub fn refused(&self, wall: f64, reason: &str) -> bool {
        if self.refusals_count_as_lost() {
            self.add(wall, None);
        }
        let Ok(mut r) = self.refusals.lock() else {
            return false;
        };
        r.consecutive = r.consecutive.saturating_add(1);
        r.reason = Some(reason.to_string());
        if r.since.is_none() {
            r.since = Some(wall);
        }
        r.consecutive == BLOCKED_AFTER_REFUSALS
    }

    /// `Some` while this instrument cannot put probes on the wire at all.
    /// Its silence is this machine's doing and its leg must read unknown,
    /// never lost.
    pub fn blocked(&self) -> Option<Blocked> {
        let r = self.refusals.lock().ok()?;
        if r.consecutive < BLOCKED_AFTER_REFUSALS {
            return None;
        }
        Some(Blocked {
            reason: r.reason.clone()?,
            since: r.since?,
        })
    }
    /// Sleep until `d` from now, or until [`Self::stop`], whichever is
    /// first: one wait to a deadline on the monotonic clock, which a stop
    /// ends at once (2026-09-24).
    ///
    /// A deadline, never a sum of the naps asked for. An idle Mac with its
    /// display asleep wakes a process late from a short sleep: a Mac
    /// Studio and a MacBook Air took about 165 ms for each 50 ms step, so a
    /// one-second TCP interval ran 3.3 s, a minute held 37 samples instead
    /// of about 120, and one lost probe read as 2.6 % loss and twelve points
    /// of Responsiveness (2026-09-24). A wake that comes early, or for no
    /// reason, waits again for what is left; a late one is not added to.
    ///
    /// One wait, not steps. The sleep used to wake every 50 ms to look at
    /// the stop flag; with the ICMP sockets' 50 ms polls, a laptop's eleven
    /// probe threads woke about 220 times a second between probes, which
    /// kept its processor out of its deep idle states (2026-10-08). The
    /// stop rings a bell instead.
    pub fn sleep(&self, d: Duration) {
        self.sleep_with(d, Instant::now, |left| self.wait_for_stop(left));
    }

    /// [`Self::sleep`] on the clock `now`, waiting with `nap`, which may
    /// return before what it is asked for: a test's fake clock, or the
    /// real wait for a stop.
    fn sleep_with(&self, d: Duration, now: impl Fn() -> Instant, mut nap: impl FnMut(Duration)) {
        let deadline = now() + d;
        while !self.stopped() {
            let t = now();
            if t >= deadline {
                break;
            }
            nap(deadline - t);
        }
    }

    /// Wait at most `d` for [`Self::stop`]. The flag is looked at with the
    /// lock held, and the stopper rings with it held, so a stop between the
    /// look and the wait still wakes it.
    fn wait_for_stop(&self, d: Duration) {
        let held = self
            .stop
            .lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.stopped() {
            return;
        }
        let _ = self.stop.bell.wait_timeout(held, d);
    }
}

/// A running probe. Dropping it stops the thread.
pub struct ProbeHandle {
    pub key: String,
    pub kind: Kind,
    pub target: String,
    control: ProbeControl,
    thread: Option<JoinHandle<()>>,
}

impl ProbeHandle {
    /// A handle with no thread behind it: a fake prober's instrument, whose
    /// series is fed by a test. Everything else about it behaves the same.
    pub fn detached(key: &str, kind: Kind, target: &str, control: ProbeControl) -> ProbeHandle {
        ProbeHandle {
            key: key.into(),
            kind,
            target: target.into(),
            control,
            thread: None,
        }
    }

    pub fn control(&self) -> &ProbeControl {
        &self.control
    }

    pub fn set_interval(&self, seconds: f64) {
        let floor = match self.kind {
            Kind::Icmp => PING_INTERVAL_FLOOR_S,
            Kind::Tcp | Kind::Quic => TCP_INTERVAL_FLOOR_S,
            Kind::Dns => dns::DNS_PROBE_INTERVAL_S,
            Kind::Http => http::HTTP_PROBE_INTERVAL_S,
            Kind::DnsCommon => dns_common::DNS_COMMON_INTERVAL_S,
        };
        self.control.set_interval(f64::max(floor, seconds));
    }

    pub fn interval(&self) -> f64 {
        self.control.interval()
    }

    /// `Some` while this instrument cannot transmit. A caller reading a leg
    /// must treat that leg as unknown: an instrument that never sent a
    /// packet has learned nothing about the network, and reporting its
    /// silence as loss would blame the subscriber's router for our refusal.
    pub fn blocked(&self) -> Option<Blocked> {
        self.control.blocked()
    }

    pub fn stop(&mut self) {
        self.control.stop();
        if let Some(t) = self.thread.take() {
            // A lookup or a request can be out for seconds and cannot be
            // cancelled; the rebuild that stops it must not wait on it. The
            // thread sees the flag when its sample ends and exits on its own.
            if matches!(self.kind, Kind::Dns | Kind::Http | Kind::DnsCommon) {
                drop(t);
            } else {
                let _ = t.join();
            }
        }
    }
}

impl Drop for ProbeHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start a TCP-handshake instrument (port of `TcpProbe`).
pub fn spawn_tcp(
    key: &str,
    target: &str,
    port: u16,
    series: SharedSeries,
    interval_s: f64,
    loaded: Arc<AtomicBool>,
) -> ProbeHandle {
    let control = ProbeControl::new(series, f64::max(TCP_INTERVAL_FLOOR_S, interval_s), loaded);
    let (c, t) = (control.clone(), target.to_string());
    let thread = std::thread::Builder::new()
        .name(format!("tcp-{key}"))
        .spawn(move || tcp::run(&t, port, c))
        .expect("spawn probe thread");
    ProbeHandle {
        key: key.into(),
        kind: Kind::Tcp,
        target: format!("{target}:{port}"),
        control,
        thread: Some(thread),
    }
}

/// Start a QUIC handshake instrument (`quic`): one handshake per interval to
/// `target:port`, presenting `sni`. The TLS configuration is built here,
/// once per thread; a machine whose trust store cannot be read gets an
/// error at spawn rather than a probe that fails every second.
pub fn spawn_quic(
    key: &str,
    target: &quic::Target,
    series: SharedSeries,
    interval_s: f64,
    loaded: Arc<AtomicBool>,
) -> io::Result<ProbeHandle> {
    let tls = quic::platform_tls()?;
    let control = ProbeControl::new(series, f64::max(TCP_INTERVAL_FLOOR_S, interval_s), loaded);
    let (c, s) = (control.clone(), target.sni.clone());
    let remote = target.addr();
    let thread = std::thread::Builder::new()
        .name(format!("quic-{key}"))
        .spawn(move || {
            let counters = quic::run(remote, &s, c, tls);
            log::debug!("quic probe to {remote} stopped: {counters:?}");
        })?;
    Ok(ProbeHandle {
        key: key.into(),
        kind: Kind::Quic,
        target: remote.to_string(),
        control,
        thread: Some(thread),
    })
}

/// Start a name-lookup instrument (`dns`): one lookup of a fresh label under
/// `zone` through the system resolver per interval, never faster than
/// [`dns::DNS_PROBE_INTERVAL_S`]. Each recorded sample's first configured
/// server goes to `trail` (2026-12-10).
pub fn spawn_dns(
    key: &str,
    zone: &str,
    series: SharedSeries,
    loaded: Arc<AtomicBool>,
    trail: dns_server::SharedTrail,
) -> io::Result<ProbeHandle> {
    let control = ProbeControl::new(series, dns::DNS_PROBE_INTERVAL_S, loaded);
    let (c, z) = (control.clone(), zone.to_string());
    let thread = std::thread::Builder::new()
        .name(format!("dns-{key}"))
        .spawn(move || {
            let note = dns_server::Note::new(trail, crate::platform::egress);
            dns::run(&z, c, crate::platform::resolvers, note)
        })?;
    Ok(ProbeHandle {
        key: key.into(),
        kind: Kind::Dns,
        target: zone.to_string(),
        control,
        thread: Some(thread),
    })
}

/// Start a common-name lookup instrument (`dns-common`): one of the spec's
/// ten names asked of the system's own resolvers directly, one every
/// [`dns_common::DNS_COMMON_INTERVAL_S`]. The resolvers are read here for
/// the handle's target and again by the thread as it runs; each sample's
/// server goes to `trail` (2026-12-10).
pub fn spawn_dns_common(
    key: &str,
    series: SharedSeries,
    loaded: Arc<AtomicBool>,
    trail: dns_server::SharedTrail,
) -> io::Result<ProbeHandle> {
    let control = ProbeControl::new(series, dns_common::DNS_COMMON_INTERVAL_S, loaded);
    let c = control.clone();
    let target = dns_common::ResolverPool::new(crate::platform::resolvers()).describe();
    let thread = std::thread::Builder::new()
        .name(format!("dns-common-{key}"))
        .spawn(move || {
            let note = dns_server::Note::new(trail, crate::platform::egress);
            dns_common::run(
                c,
                crate::platform::resolvers,
                dns_common::udp_exchange,
                note,
                crate::awake::awake_now,
            )
        })?;
    Ok(ProbeHandle {
        key: key.into(),
        kind: Kind::DnsCommon,
        target,
        control,
        thread: Some(thread),
    })
}

/// Start a time-to-first-byte instrument (`http`): one request on a fresh
/// connection per interval to the vetted address, never faster than
/// [`http::HTTP_PROBE_INTERVAL_S`]. The phases go to `phases`, the total to
/// `series`.
pub fn spawn_http(
    key: &str,
    target: &http::Target,
    user_agent: &str,
    series: SharedSeries,
    phases: http::PhaseSeries,
    loaded: Arc<AtomicBool>,
) -> io::Result<ProbeHandle> {
    let tls = http::platform_tls()?;
    let control = ProbeControl::new(series, http::HTTP_PROBE_INTERVAL_S, loaded);
    let (c, t, ua) = (control.clone(), target.clone(), user_agent.to_string());
    let thread = std::thread::Builder::new()
        .name(format!("http-{key}"))
        .spawn(move || http::run(t, tls, ua, c, phases))?;
    Ok(ProbeHandle {
        key: key.into(),
        kind: Kind::Http,
        target: format!("{}{} via {}", target.host, target.path, target.addr()),
        control,
        thread: Some(thread),
    })
}

/// An interface a probe's echoes are pinned to, whatever the routing table
/// says about their destination: the router probed on the physical link
/// while a tunnel routes the LAN it stands on (2026-10-11,
/// `design/vpn.md`). Linux pins by name (`SO_BINDTODEVICE`,
/// unprivileged since Linux 5.7), macOS by index (`IP_BOUND_IF`); Windows
/// has no pin here, so a pinned probe is refused there and the router stays
/// unprobed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    /// The interface's name (`wlo1`, `en0`).
    pub iface: String,
    /// Its index; 0 when the platform gave none.
    pub index: u32,
}

/// Start an ICMP echo instrument (port of `PingProbe`) on this platform,
/// pinned to `pin`'s interface when there is one. A pin this machine cannot
/// apply is refused here, before the thread, so the caller hears it at once
/// rather than the echoes leaving by the route the pin was meant to avoid.
pub fn spawn_icmp(
    key: &str,
    target: IpAddr,
    pin: Option<&Pin>,
    series: SharedSeries,
    interval_s: f64,
    loaded: Arc<AtomicBool>,
) -> io::Result<ProbeHandle> {
    if let Some(p) = pin {
        check_pin(p)?;
    }
    let pin = pin.cloned();
    let control = ProbeControl::new(series, f64::max(PING_INTERVAL_FLOOR_S, interval_s), loaded);
    let c = control.clone();
    let shown = match &pin {
        Some(p) => format!("{target} on {}", p.iface),
        None => target.to_string(),
    };
    let thread = std::thread::Builder::new()
        .name(format!("icmp-{key}"))
        .spawn(move || icmp_run(target, pin, c))?;
    Ok(ProbeHandle {
        key: key.into(),
        kind: Kind::Icmp,
        target: shown,
        control,
        thread: Some(thread),
    })
}

/// Whether a pinned echo socket can be had here and the router's replies
/// can reach it (`icmp_unix::replies_reach`). On Linux a refused socket is
/// let through: the probe then falls back to `ping -I`, as an unpinned one
/// falls back to `ping`.
#[cfg(unix)]
fn check_pin(pin: &Pin) -> io::Result<()> {
    // Before the socket, so the `ping -I` fallback never runs where the
    // replies would be dropped either.
    icmp_unix::replies_reach(pin)?;
    match icmp_unix::open(Some(pin)) {
        Ok(_) => Ok(()),
        Err(e) if cfg!(target_os = "linux") && e.kind() == io::ErrorKind::PermissionDenied => {
            Ok(())
        }
        Err(e) => Err(e),
    }
}

#[cfg(not(unix))]
fn check_pin(_pin: &Pin) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "pinning an echo to an interface is not built for this platform",
    ))
}

/// The paired probe (`pair`): one echo to the router and one to the
/// internet anchor back to back each tick, writing their difference
/// (`design/paired-legs.md`). The sockets (on Windows, the ICMP
/// helper handle) open here, before the thread, so a machine that cannot
/// have them hears it at once and keeps the subtracted far leg.
/// The pairs whose router did not answer go to `silent`, each with the
/// anchor's round trip or `None` (`design/wifi-loss.md`).
/// `Unsupported` for IPv6, and off Unix and Windows. With `router_pin` the
/// router's echo is pinned to that interface ([`Pin`]); the anchor's
/// follows its route, which the pin's condition already has leaving by it.
#[allow(clippy::too_many_arguments)]
pub fn spawn_pair(
    key: &str,
    router: IpAddr,
    anchor: IpAddr,
    router_pin: Option<&Pin>,
    series: SharedSeries,
    silent: SharedSeries,
    interval_s: f64,
    loaded: Arc<AtomicBool>,
) -> io::Result<ProbeHandle> {
    #[cfg(any(unix, windows))]
    {
        let opened = pair::open(router, anchor, router_pin)?;
        let control =
            ProbeControl::new(series, f64::max(PING_INTERVAL_FLOOR_S, interval_s), loaded);
        let c = control.clone();
        let thread = std::thread::Builder::new()
            .name(format!("pair-{key}"))
            .spawn(move || {
                if let Err(e) = pair::run(&opened, &c, &silent) {
                    log::warn!("paired probe: {e}");
                }
            })?;
        Ok(ProbeHandle {
            key: key.into(),
            kind: Kind::Icmp,
            target: format!("{router} + {anchor}"),
            control,
            thread: Some(thread),
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (
            key, router, anchor, router_pin, series, silent, interval_s, loaded,
        );
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the paired probe is not built for this platform yet",
        ))
    }
}

/// The per-platform ICMP loop, restarted with backoff if it fails.
fn icmp_run(target: IpAddr, pin: Option<Pin>, control: ProbeControl) {
    let mut backoff = 1.0f64;
    while !control.stopped() {
        let result = icmp_run_once(target, pin.as_ref(), &control);
        if control.stopped() {
            break;
        }
        match result {
            Ok(()) => backoff = 1.0,
            Err(e) => {
                log::warn!("icmp probe to {target}: {e}; retrying in {backoff:.0} s");
                control.sleep(Duration::from_secs_f64(backoff));
                backoff = f64::min(backoff * 2.0, 30.0);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn icmp_run_once(target: IpAddr, pin: Option<&Pin>, control: &ProbeControl) -> io::Result<()> {
    match icmp_unix::run(target, pin, control) {
        Err(e) if matches!(e.kind(), io::ErrorKind::PermissionDenied) => {
            log::warn!("ICMP datagram sockets are not permitted here; falling back to ping(8)");
            ping_cmd::run(target, pin, control)
        }
        other => other,
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
fn icmp_run_once(target: IpAddr, pin: Option<&Pin>, control: &ProbeControl) -> io::Result<()> {
    icmp_unix::run(target, pin, control)
}

/// `spawn_icmp` refuses a pin here, so there is none to apply.
#[cfg(windows)]
fn icmp_run_once(target: IpAddr, _pin: Option<&Pin>, control: &ProbeControl) -> io::Result<()> {
    icmp_windows::run(target, control)
}

/// Bookkeeping shared by every ICMP backend: which sequence numbers are
/// still unanswered, and the reference's grace rule for calling them lost.
pub struct Pending {
    entries: Vec<(u16, std::time::Instant, f64)>,
}

impl Default for Pending {
    fn default() -> Self {
        Self::new()
    }
}

impl Pending {
    pub fn new() -> Pending {
        Pending {
            entries: Vec::new(),
        }
    }
    pub fn push(&mut self, seq: u16, sent: std::time::Instant, wall: f64) {
        self.entries.push((seq, sent, wall));
    }
    /// When the oldest request's grace runs out and [`Pending::expire`]
    /// calls it lost: how long a reply is worth waiting for.
    pub fn next_expiry(&self, grace_s: f64) -> Option<std::time::Instant> {
        let grace = Duration::from_secs_f64(grace_s.max(0.0));
        self.entries.iter().map(|e| e.1 + grace).min()
    }
    /// Remove and return the send instant of `seq`, if still pending.
    pub fn take(&mut self, seq: u16) -> Option<(std::time::Instant, f64)> {
        let pos = self.entries.iter().position(|e| e.0 == seq)?;
        let (_, sent, wall) = self.entries.remove(pos);
        Some((sent, wall))
    }
    /// Port of `PingProbe._expire`: everything older than the grace period is
    /// a loss, stamped at the time it was sent.
    pub fn expire(&mut self, grace_s: f64, control: &ProbeControl) {
        let now = std::time::Instant::now();
        let mut i = 0;
        while i < self.entries.len() {
            if now.duration_since(self.entries[i].1).as_secs_f64() > grace_s {
                let (_, _, wall) = self.entries.remove(i);
                control.add(wall, None);
            } else {
                i += 1;
            }
        }
    }
    /// Forget everything outstanding without a sample: the probe thread
    /// itself stopped running (a suspend, a stopped process, a paused VM),
    /// so nobody watched these probes' grace periods and neither "answered"
    /// nor "lost" is known. Their replies, if the kernel buffered any, are
    /// then unmatched and ignored rather than timed across the freeze.
    pub fn forget(&mut self) -> usize {
        let n = self.entries.len();
        self.entries.clear();
        n
    }

    pub fn drain_as_lost(&mut self, control: &ProbeControl) {
        for (_, _, wall) in self.entries.drain(..) {
            control.add(wall, None);
        }
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reply is waited for until the next send or the oldest request's
    /// grace, whichever is first, in one wait rather than 50 ms steps
    /// (2026-10-14), and never longer than a stop may be kept waiting.
    #[test]
    fn a_reply_is_waited_for_until_the_send_or_the_grace_not_in_steps() {
        let t = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(
            reply_wait(t, t + ms(180), None),
            ms(180),
            "to the next send"
        );
        assert_eq!(
            reply_wait(t, t + ms(180), Some(t + ms(40))),
            ms(40),
            "to the grace"
        );
        assert_eq!(
            reply_wait(t, t + ms(900), None),
            REPLY_WAIT_MAX,
            "a stop waits no longer"
        );
        assert_eq!(
            reply_wait(t, t, None),
            ms(1),
            "never zero, which a socket refuses"
        );
        assert_eq!(reply_wait(t + ms(5), t, Some(t)), ms(1), "past due");
    }

    #[test]
    fn the_oldest_requests_grace_is_when_waiting_ends() {
        let t = Instant::now();
        let mut p = Pending::new();
        assert_eq!(p.next_expiry(2.25), None, "nothing out");
        p.push(1, t + Duration::from_millis(500), 1.5);
        p.push(2, t, 1.0);
        assert_eq!(p.next_expiry(2.25), Some(t + Duration::from_millis(2250)));
        p.take(2);
        assert_eq!(p.next_expiry(2.25), Some(t + Duration::from_millis(2750)));
    }

    fn control() -> ProbeControl {
        ProbeControl::new(
            Arc::new(Mutex::new(Series::new(60.0))),
            0.5,
            Arc::new(AtomicBool::new(false)),
        )
    }

    /// A fake monotonic clock for `sleep_with`: only a nap moves it.
    struct Clock(std::cell::Cell<Instant>);

    impl Clock {
        fn new() -> Clock {
            Clock(std::cell::Cell::new(Instant::now()))
        }
        fn now(&self) -> Instant {
            self.0.get()
        }
        fn pass(&self, d: Duration) {
            self.0.set(self.0.get() + d);
        }
    }

    /// A sleep between probes is one wait, ended by its deadline. It used
    /// to wake every 50 ms to look for a stop: twenty wakes for a
    /// one-second interval, in each of eleven probe threads (2026-10-08).
    #[test]
    fn a_sleep_wakes_once_at_its_deadline() {
        let c = control();
        let clock = Clock::new();
        let t0 = clock.now();
        let mut naps = Vec::new();
        c.sleep_with(
            Duration::from_secs(1),
            || clock.now(),
            |d| {
                naps.push(d);
                clock.pass(d);
            },
        );
        assert_eq!(naps, [Duration::from_secs(1)], "one wait, for all of it");
        assert_eq!(clock.now() - t0, Duration::from_secs(1));
    }

    /// A Mac Studio on 2026-09-24: macOS woke the agent about 115 ms late
    /// from every 50 ms step. A sleep that counted down the steps it asked
    /// for kept every late wake and ran a one-second interval in 3.3 s.
    /// Sleeping to a deadline in one wait pays the lateness once.
    #[test]
    fn a_late_wake_does_not_stretch_a_sleep() {
        let c = control();
        let clock = Clock::new();
        let t0 = clock.now();
        let late = Duration::from_millis(115);
        let mut naps = 0;
        c.sleep_with(
            Duration::from_secs(1),
            || clock.now(),
            |d| {
                naps += 1;
                clock.pass(d + late);
            },
        );
        assert_eq!(naps, 1, "a late wake past the deadline is the end");
        assert_eq!(clock.now() - t0, Duration::from_secs(1) + late);
    }

    /// A wait can return before it was asked to: a spurious wake of the
    /// condition variable, or a signal. The sleep is never cut short by
    /// one, and each wait after it asks only for what is left to the
    /// deadline, never the whole interval again.
    #[test]
    fn an_early_wake_sleeps_on_to_the_deadline() {
        let c = control();
        let clock = Clock::new();
        let t0 = clock.now();
        let mut asked = Vec::new();
        c.sleep_with(
            Duration::from_secs(1),
            || clock.now(),
            |d| {
                asked.push(d);
                // The first two waits return after 100 ms.
                clock.pass(if asked.len() <= 2 {
                    Duration::from_millis(100)
                } else {
                    d
                });
            },
        );
        let ms: Vec<u128> = asked.iter().map(Duration::as_millis).collect();
        assert_eq!(ms, [1000, 900, 800]);
        assert_eq!(clock.now() - t0, Duration::from_secs(1), "not early");
    }

    /// A stop wakes a probe sleeping toward a far deadline at once, as the
    /// 50 ms steps used to, without the steps: a rebuild joins the ICMP,
    /// TCP and QUIC threads and must not wait out their intervals. And a
    /// sleep asked for after the stop does not wait at all.
    #[test]
    fn a_stop_ends_a_long_sleep_at_once() {
        let c = control();
        let sleeper = c.clone();
        let (started, sleeping) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            started.send(()).unwrap();
            let t = Instant::now();
            sleeper.sleep(Duration::from_secs(30));
            t.elapsed()
        });
        sleeping.recv().unwrap();
        // Long enough for the thread to be in its wait, which is the case
        // this is about; a stop before the wait ends the sleep at once too.
        std::thread::sleep(Duration::from_millis(20));
        let t = Instant::now();
        c.stop();
        let slept = thread.join().unwrap();
        // Bounds far below the 30 s a missed stop would sleep, with room
        // for a loaded runner's wake and join (2026-12-11: 100 ms and
        // 10 ms against real scheduling were the class of bound that
        // failed release runs on 2026-12-10).
        assert!(
            t.elapsed() < Duration::from_secs(1),
            "the stop took {:?} to end the sleep",
            t.elapsed()
        );
        assert!(slept < Duration::from_secs(5), "slept {slept:?}");
        let t = Instant::now();
        c.sleep(Duration::from_secs(30));
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    }

    /// How many times the thread named `name` has blocked, from Linux's
    /// own count of its voluntary context switches: one a wake.
    #[cfg(target_os = "linux")]
    fn wakes_of(name: &str) -> u64 {
        for task in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
            let comm = std::fs::read_to_string(task.path().join("comm")).unwrap_or_default();
            if comm.trim_end() != name {
                continue;
            }
            let status = std::fs::read_to_string(task.path().join("status")).unwrap();
            return status
                .lines()
                .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))
                .and_then(|v| v.trim().parse().ok())
                .unwrap();
        }
        panic!("no thread named {name}");
    }

    /// An echo pinned to an interface is answered where that interface
    /// leads (loopback here, by name on Linux and by index on macOS), and
    /// says which interface in its target. A pin the system refuses is
    /// refused at the spawn, before any echo could leave unpinned: an
    /// interface that does not exist, here.
    #[cfg(unix)]
    #[test]
    fn a_pinned_echo_is_answered_on_its_interface_and_a_bad_pin_is_refused_at_once() {
        use socket2::{Domain, Protocol, Socket, Type};
        use std::net::{IpAddr, Ipv4Addr};

        if Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4)).is_err() {
            eprintln!("no unprivileged ICMP here; nothing to run");
            return;
        }
        let name = if cfg!(target_os = "linux") {
            "lo"
        } else {
            "lo0"
        };
        let c = std::ffi::CString::new(name).unwrap();
        // SAFETY: a NUL-terminated name; the call reads nothing else.
        let index = unsafe { libc::if_nametoindex(c.as_ptr()) };
        let pin = Pin {
            iface: name.into(),
            index,
        };
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let series = Arc::new(Mutex::new(Series::new(60.0)));
        let loaded = || Arc::new(AtomicBool::new(false));
        if icmp_unix::replies_reach(&pin).is_err() {
            // A machine filtering loopback strictly: the pin is refused.
            let refused = spawn_icmp("pinned", lo, Some(&pin), series, 0.2, loaded());
            assert!(refused.is_err(), "strict reverse-path filtering refuses");
            return;
        }
        let mut probe = spawn_icmp("pinned", lo, Some(&pin), series.clone(), 0.2, loaded())
            .expect("pinned to loopback");
        assert_eq!(probe.target, format!("127.0.0.1 on {name}"));
        let deadline = Instant::now() + Duration::from_secs(10);
        while series.lock().unwrap().len() < 5 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        probe.stop();
        let samples = series.lock().unwrap().all();
        assert!(samples.len() >= 5, "{} echoes in 10 s", samples.len());
        assert!(samples.iter().all(|p| p.rtt.is_some()), "{samples:?}");

        let nowhere = Pin {
            iface: "hs-nowhere0".into(),
            index: u32::MAX - 7,
        };
        let refused = spawn_icmp("nowhere", lo, Some(&nowhere), series, 0.2, loaded());
        assert!(refused.is_err(), "a pin to no interface must be refused");
    }

    /// The probes between their probes, on the real loops, against this
    /// machine: an ICMP echo and a paired probe every half second and a
    /// TCP handshake every second wake a few times for each probe, where
    /// each used to wake every 50 ms whatever it was doing (forty times in
    /// these two seconds, 2026-10-08). And each stops at once.
    #[cfg(target_os = "linux")]
    #[test]
    fn idle_probes_wake_for_their_probes_and_not_between_them() {
        use socket2::{Domain, Protocol, Socket, Type};
        use std::net::{IpAddr, Ipv4Addr};

        if Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4)).is_err() {
            eprintln!("no unprivileged ICMP here; nothing to run");
            return;
        }
        let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let series = || Arc::new(Mutex::new(Series::new(60.0)));
        let loaded = || Arc::new(AtomicBool::new(false));
        let (icmp_s, pair_s, tcp_s) = (series(), series(), series());
        let mut probes = vec![
            spawn_icmp("wake", lo, None, icmp_s.clone(), 0.5, loaded()).unwrap(),
            spawn_pair(
                "wake",
                lo,
                lo,
                None,
                pair_s.clone(),
                series(),
                0.5,
                loaded(),
            )
            .unwrap(),
            spawn_tcp("wake", &lo.to_string(), port, tcp_s.clone(), 1.0, loaded()),
        ];
        let deadline = Instant::now() + Duration::from_secs(10);
        while [&icmp_s, &pair_s, &tcp_s]
            .iter()
            .any(|s| s.lock().unwrap().len() < 2)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(50));
        }
        let names = ["icmp-wake", "pair-wake", "tcp-wake"];
        let before: Vec<u64> = names.iter().map(|n| wakes_of(n)).collect();
        std::thread::sleep(Duration::from_secs(2));
        for (name, before) in names.iter().zip(before) {
            let wakes = wakes_of(name) - before;
            eprintln!("{name}: {wakes} wakes in 2 s");
            assert!(wakes < 20, "{name} woke {wakes} times in 2 s");
        }
        for p in &mut probes {
            let t = Instant::now();
            p.stop();
            assert!(
                t.elapsed() < Duration::from_millis(200),
                "{} took {:?} to stop",
                p.key,
                t.elapsed()
            );
        }
        for s in [&icmp_s, &pair_s, &tcp_s] {
            let samples = s.lock().unwrap().all();
            assert!(samples.len() >= 2 && samples.iter().all(|p| p.rtt.is_some()));
        }
    }

    /// The real wait is not cut short: a sleep lasts what was asked.
    #[test]
    fn a_real_sleep_lasts_what_was_asked() {
        let c = control();
        let t = Instant::now();
        c.sleep(Duration::from_millis(30));
        assert!(
            t.elapsed() >= Duration::from_millis(30),
            "{:?}",
            t.elapsed()
        );
    }

    fn samples(c: &ProbeControl) -> Vec<crate::series::Sample> {
        c.series.lock().unwrap().since(3600.0, 1_000.0)
    }

    /// The bug this catches, seen on a Mac where macOS Local Network
    /// privacy answered every `sendto` to the on-link gateway with
    /// EHOSTUNREACH: the agent recorded a loss per refused send, the local
    /// leg read 100 % packet loss, and the arbiter told the subscriber
    /// their router had stopped answering pings — about a router that had
    /// never been asked, and that answered `/sbin/ping` on the same machine
    /// with zero loss. A send that never reached the wire is not a
    /// measurement of anybody's network.
    #[test]
    fn a_refused_send_is_not_a_lost_packet() {
        let c = control();
        for i in 0..10 {
            c.refused(100.0 + i as f64, "No route to host (os error 65)");
        }
        assert!(
            samples(&c).is_empty(),
            "a refused send must record no sample at all; the gap stays a gap"
        );
    }

    #[test]
    fn a_stalled_probe_thread_forgets_its_pending_probes_without_a_sample() {
        let c = control();
        let mut p = Pending::new();
        let t0 = std::time::Instant::now();
        p.push(1, t0, 100.0);
        p.push(2, t0, 100.5);
        assert!(
            thread_stalled(10.0, 13.0, 0.5),
            "3 s against a 2.25 s grace"
        );
        assert!(!thread_stalled(10.0, 10.05, 0.5), "an ordinary pass");
        assert_eq!(p.forget(), 2);
        assert!(p.take(1).is_none(), "a buffered reply to it is unmatched");
        assert!(samples(&c).is_empty(), "neither answered nor lost is known");
    }

    /// One refusal is a hiccup, the same way one lost probe is never an
    /// event; two in a row is this machine refusing to measure, and it says
    /// so with the reason and the moment the run began.
    #[test]
    fn two_refusals_in_a_row_block_the_instrument_and_one_does_not() {
        let c = control();
        assert!(!c.refused(100.0, "Permission denied (os error 13)"));
        assert_eq!(c.blocked(), None, "one refusal is not a verdict");
        assert!(c.refused(100.5, "Permission denied (os error 13)"));
        let b = c.blocked().expect("blocked after two refusals");
        assert_eq!(b.reason, "Permission denied (os error 13)");
        assert_eq!(b.since, 100.0, "the run is stamped where it began");
        // Only the transition logs, so a permanently blocked probe does not
        // fill the log at its cadence.
        assert!(!c.refused(101.0, "Permission denied (os error 13)"));
    }

    /// A probe that gets out again is measuring the network once more, and
    /// its silence from then on is the network's to explain.
    #[test]
    fn a_send_that_reaches_the_wire_clears_the_block() {
        let c = control();
        c.refused(100.0, "Network is down (os error 50)");
        c.refused(100.5, "Network is down (os error 50)");
        assert!(c.blocked().is_some());
        c.transmitted();
        assert_eq!(c.blocked(), None);
        // And a loss recorded after that is a real one.
        c.add(101.0, None);
        assert_eq!(samples(&c).len(), 1);
    }

    /// While the daemon says so — nothing gets out and the Wi-Fi is still
    /// associated, the router behind a mesh node gone — a refused send is
    /// the router not answering: a lost probe, still counted as a refusal
    /// so the state can be seen to hold and to end
    /// (design/blocked-and-no-network.md). Off again, it is a gap as before.
    #[test]
    fn a_refused_send_is_a_lost_probe_only_while_the_daemon_says_so() {
        let c = control();
        c.count_refusals_as_lost(true);
        c.refused(100.0, "No route to host (os error 65)");
        c.refused(100.5, "No route to host (os error 65)");
        let s = samples(&c);
        assert_eq!(s.len(), 2, "each refused send is a lost probe: {s:?}");
        assert!(s.iter().all(|p| p.rtt.is_none()));
        assert!(c.blocked().is_some(), "and still a refusal run");
        c.count_refusals_as_lost(false);
        c.refused(101.0, "No route to host (os error 65)");
        assert_eq!(samples(&c).len(), 2, "off, a refusal records nothing");
    }

    /// A firewall or a sandbox refusing this program, in each platform's
    /// words, against a machine with no way out. Only the first is this
    /// machine's doing.
    #[test]
    fn a_permission_refusal_is_told_from_an_unreachable_network_by_its_words() {
        for permission in [
            "Permission denied (os error 13)",
            "Operation not permitted (os error 1)",
            "An attempt was made to access a socket in a way forbidden by its access permissions. (os error 10013)",
        ] {
            assert!(refused_for_permission(permission), "{permission}");
        }
        for unreachable in [
            "No route to host (os error 65)",
            "No route to host (os error 113)",
            "Network is unreachable (os error 51)",
            "Network is unreachable (os error 101)",
            "Network is down (os error 50)",
            "Can't assign requested address (os error 49)",
            "A socket operation was attempted to an unreachable network. (os error 10051)",
            "A socket operation was attempted to an unreachable host. (os error 10065)",
            "the name did not resolve",
        ] {
            assert!(!refused_for_permission(unreachable), "{unreachable}");
        }
        let b = Blocked {
            reason: "Operation not permitted (os error 1)".into(),
            since: 1.0,
        };
        assert!(b.for_permission());
    }
}
