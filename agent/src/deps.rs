//! What the daemon depends on and cannot unit-test through: the clock, the
//! platform's network reads, the probes, and the sink. Each is a trait with
//! a real implementation here and a scripted fake under `cfg(test)`, so the
//! loop can be driven tick by tick without sleeping or networking — the
//! testing doctrine's rule 3: anything with a clock is tested with a fake
//! clock.

use std::io;
use std::net::IpAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use hopsense_core::capacity::{CapacityPlan, CapacityResult, CloudflareOpen, run_capacity};
use hopsense_core::content::{self, ContentResult, Sizes, Transfer};
use hopsense_core::identity::Identity;
use hopsense_core::platform::{self, Counters, Route};
use hopsense_core::probe::dns_server::SharedTrail;
use hopsense_core::probe::http::{PhaseSeries, Target as HttpTarget};
use hopsense_core::probe::quic::Target as QuicTarget;
use hopsense_core::probe::{self, Pin, ProbeHandle, SharedSeries, wall_now};
use hopsense_core::vpn::Egress;
use hopsense_core::wifi::LinkInfo;
use hopsense_core::wire::{
    AgentVersion, Client, EnvelopeNotes, IngestResponse, LeaveResponse, WireError,
};

pub trait Clock {
    /// Wall-clock seconds since the epoch.
    fn now(&self) -> f64;
    /// Seconds on a clock that counts through suspend and never steps
    /// (`hopsense_core::awake`). Only differences mean anything.
    fn awake(&self) -> f64;
}

pub struct RealClock;

impl Clock for RealClock {
    fn now(&self) -> f64 {
        wall_now()
    }
    fn awake(&self) -> f64 {
        hopsense_core::awake::awake_now()
    }
}

pub trait Net {
    fn default_route(&self) -> io::Result<Option<Route>>;
    /// The newest reading of the default route that is available without
    /// waiting: `None` before the first reading, `Some(None)` when there is
    /// no route. The loop compares this every tick (`Daemon::follow_route`),
    /// so it must never block it.
    fn latest_route(&self) -> Option<Option<Route>>;
    fn gateway_mac(&self, route: &Route) -> Option<String>;
    fn counters(&self, route: &Route) -> Option<Counters>;
    fn metered(&self, route: &Route) -> Option<bool>;
    fn wifi_link(&self, route: &Route) -> Option<LinkInfo>;
    /// The air around the Wi-Fi link, once a minute, where the platform
    /// gives it without a prompt (Linux only: on macOS and Windows a scan
    /// sits behind the Location permission, which the agent never asks for,
    /// so those platforms answer `None`).
    fn air_report(
        &self,
        _route: &Route,
        _own: Option<&LinkInfo>,
    ) -> Option<hopsense_core::wifi::AirReport> {
        None
    }
    /// Listen for the Wi-Fi's disconnection notices (the `kicks` module):
    /// each one into `frames` until the handle is dropped. `None` where the
    /// platform has none (only Linux does) or refused the subscription.
    fn listen_mlme(&self, _frames: hopsense_core::kicks::Shared) -> Option<Box<dyn Send>> {
        None
    }
    /// A reader of the system's TCP table off the loop (the `apps` and
    /// `sockets` modules, `modules::apps`), alive until dropped. `None`
    /// where the platform has none (only Linux does).
    fn socket_sampler(&self) -> Option<Box<dyn crate::modules::apps::Sampler>> {
        None
    }
    /// The device's UTC offset now, seconds east.
    fn tz_offset_s(&self) -> Option<i32>;
    /// Every address a name has, for vetting a probe config.
    fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>>;
    /// Whether this machine reaches `ip` directly on its own network, for
    /// vetting a probe config (`platform::on_link`, security review S12).
    fn on_link(&self, _ip: IpAddr) -> bool {
        false
    }
    /// The destinations whose routes the follower reads besides the
    /// router's (`Paths`): the probe targets, keyed. Replaces the last set.
    fn set_route_targets(&self, targets: Vec<(String, IpAddr)>);
    /// The newest reading of those routes, without waiting; `None` before
    /// the first.
    fn latest_paths(&self) -> Option<Paths>;
}

/// Which interface each probe destination's route leaves by, read off the
/// loop by the route follower (`platform::egress`): what decides whether
/// the probes are measuring through a VPN (`hopsense_core::vpn`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paths {
    /// Bumped on every reading, so a change can be required to hold across
    /// two of them.
    pub seq: u64,
    /// The router's own address and the route to it.
    pub gateway: Option<(IpAddr, Option<Egress>)>,
    /// `(key, address, route)` per target, as set by `set_route_targets`.
    pub targets: Vec<(String, IpAddr, Option<Egress>)>,
}

impl Paths {
    /// The route of target `key` at `ip`, if this reading has it.
    pub fn of(&self, key: &str, ip: IpAddr) -> Option<&Egress> {
        self.targets
            .iter()
            .find(|(k, a, _)| k == key && *a == ip)
            .and_then(|(_, _, e)| e.as_ref())
    }
}

pub struct RealNet;

/// How often the route follower reads the default route. The loop compares
/// every tick; a new gateway is noticed within this long.
pub const ROUTE_FOLLOW_S: f64 = 1.0;

/// The route follower's shared state: its latest readings, and the targets
/// the loop asked it to follow.
#[derive(Default)]
struct Follower {
    route: std::sync::Mutex<Option<Option<Route>>>,
    targets: std::sync::Mutex<Vec<(String, IpAddr)>>,
    paths: std::sync::Mutex<Option<Paths>>,
}

/// Read the default route, and the route each probe destination takes, off
/// the loop, once a second, on a thread of its own. All three platforms now
/// read routing tables in-process (procfs/rtnetlink on Linux, `NET_RT_DUMP`
/// sysctl and a `PF_ROUTE` socket on macOS, `GetBestRoute2` on Windows), and
/// keeping them here ensures the measurement loop never stalls on a kernel
/// table walk or lock. Started on first use; lives as long as the process.
fn route_follower() -> &'static std::sync::Arc<Follower> {
    static SLOT: std::sync::OnceLock<std::sync::Arc<Follower>> = std::sync::OnceLock::new();
    SLOT.get_or_init(|| {
        let shared = std::sync::Arc::new(Follower::default());
        let writer = shared.clone();
        let started = std::thread::Builder::new()
            .name("route-follow".into())
            .spawn(move || {
                let mut seq = 0u64;
                let mut pass = platform::RoutePass::new();
                loop {
                    let (gateway, targets) = {
                        // A failed read is not "no route": the last good reading
                        // stands until the next one.
                        let route = pass.default_route();
                        if let Ok(route) = &route {
                            if let Ok(mut s) = writer.route.lock() {
                                *s = Some(route.clone());
                            }
                        }
                        let gateway = route
                            .ok()
                            .flatten()
                            .and_then(|r| r.gateway)
                            .map(|gw| (gw, pass.egress(gw)));
                        let targets = writer.targets.lock().map(|t| t.clone()).unwrap_or_default();
                        let targets = targets
                            .into_iter()
                            .map(|(key, ip)| {
                                let e = pass.egress(ip);
                                (key, ip, e)
                            })
                            .collect();
                        pass.finish();
                        (gateway, targets)
                    };
                    seq += 1;
                    if let Ok(mut p) = writer.paths.lock() {
                        *p = Some(Paths {
                            seq,
                            gateway,
                            targets,
                        });
                    }
                    std::thread::sleep(std::time::Duration::from_secs_f64(ROUTE_FOLLOW_S));
                }
            });
        if let Err(e) = started {
            log::warn!("route follower: no thread for it ({e}); routes are read at rebuilds only");
        }
        shared
    })
}

/// Shared state for [`AsyncSlot`], kept behind an `Arc` so the worker thread
/// stops cleanly when a test drops its slot.
#[cfg(any(target_os = "linux", test))]
struct SlotInner<K, Req, Val> {
    state: std::sync::Mutex<SlotState<K, Req, Val>>,
    wake: std::sync::Condvar,
}

#[cfg(any(target_os = "linux", test))]
struct SlotState<K, Req, Val> {
    active_key: Option<K>,
    pending: Option<(K, Req)>,
    latest: Option<(K, Val)>,
    closed: bool,
}

/// Non-blocking single-worker reader that keeps slow platform queries off the
/// daemon's measurement loop (2026-12-05).
///
/// Calling [`AsyncSlot::poll`] records the newest `(key, req)`, wakes the
/// worker via a condvar, and returns immediately with the latest completed
/// reading for `key` (or `None` before the first completes, or after `key`
/// changes). Repeated polls while a read is in flight coalesce into a single
/// pending re-read and never spawn extra threads; replies that finish after
/// `key` moved on are discarded. When `consume` is true (`air_report`), each
/// completed value is returned once so station counters are never diffed
/// against the same snapshot twice.
#[cfg(any(target_os = "linux", test))]
struct AsyncSlot<K, Req, Val> {
    inner: Arc<SlotInner<K, Req, Val>>,
    consume: bool,
}

#[cfg(any(target_os = "linux", test))]
impl<K, Req, Val> AsyncSlot<K, Req, Val>
where
    K: PartialEq + Clone + Send + 'static,
    Req: Send + 'static,
    Val: Clone + Send + 'static,
{
    fn new<F>(name: &str, consume: bool, mut read: F) -> Self
    where
        F: FnMut(Req) -> Val + Send + 'static,
    {
        let inner = Arc::new(SlotInner {
            state: std::sync::Mutex::new(SlotState {
                active_key: None,
                pending: None,
                latest: None,
                closed: false,
            }),
            wake: std::sync::Condvar::new(),
        });
        let worker = inner.clone();
        let started = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                loop {
                    let (key, req) = {
                        let Ok(mut guard) = worker.state.lock() else {
                            return;
                        };
                        while guard.pending.is_none() && !guard.closed {
                            guard = match worker.wake.wait(guard) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                        if guard.closed && guard.pending.is_none() {
                            return;
                        }
                        match guard.pending.take() {
                            Some(item) => item,
                            None => continue,
                        }
                    };
                    let val = read(req);
                    if let Ok(mut guard) = worker.state.lock() {
                        if guard.active_key.as_ref() == Some(&key) {
                            guard.latest = Some((key, val));
                        }
                    }
                }
            });
        if let Err(e) = started {
            log::warn!("{name}: no worker thread ({e}); readings stay empty");
        }
        Self { inner, consume }
    }

    fn poll(&self, key: &K, req: Req) -> Option<Val> {
        let mut guard = self.inner.state.lock().ok()?;
        if guard.active_key.as_ref() != Some(key) {
            guard.active_key = Some(key.clone());
            guard.latest = None;
        }
        let out = if self.consume {
            guard.latest.take().map(|(_, v)| v)
        } else {
            guard.latest.as_ref().map(|(_, v)| v.clone())
        };
        guard.pending = Some((key.clone(), req));
        self.inner.wake.notify_one();
        out
    }
}

#[cfg(any(target_os = "linux", test))]
impl<K, Req, Val> Drop for AsyncSlot<K, Req, Val> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.state.lock() {
            guard.closed = true;
            guard.pending = None;
            self.inner.wake.notify_one();
        }
    }
}

/// Linux's link-metadata reads can wait on D-Bus, or on the programs they
/// fall back to (`iw`, `nmcli`); keep each on its own worker so `air_report`
/// (a call for every access point around, once a minute) cannot delay the
/// per-second `wifi_link` reading (2026-12-05).
#[cfg(target_os = "linux")]
struct LinkFollowers {
    wifi: AsyncSlot<Route, Route, Option<LinkInfo>>,
    air: AsyncSlot<Route, (Route, Option<LinkInfo>), Option<hopsense_core::wifi::AirReport>>,
    metered: AsyncSlot<Route, Route, Option<bool>>,
}

#[cfg(target_os = "linux")]
fn link_followers() -> &'static LinkFollowers {
    static SLOT: std::sync::OnceLock<LinkFollowers> = std::sync::OnceLock::new();
    SLOT.get_or_init(|| LinkFollowers {
        wifi: AsyncSlot::new("wifi-link", false, |r| platform::wifi_link(&r)),
        air: AsyncSlot::new("wifi-air", true, |(r, own): (Route, Option<LinkInfo>)| {
            platform::air_report(&r, own.as_ref())
        }),
        metered: AsyncSlot::new("link-metered", false, |r| platform::metered(&r)),
    })
}

impl Net for RealNet {
    fn default_route(&self) -> io::Result<Option<Route>> {
        platform::default_route()
    }
    fn listen_mlme(&self, frames: hopsense_core::kicks::Shared) -> Option<Box<dyn Send>> {
        platform::listen_mlme(frames)
    }
    #[cfg(target_os = "linux")]
    fn socket_sampler(&self) -> Option<Box<dyn crate::modules::apps::Sampler>> {
        crate::modules::apps::Threaded::start()
            .map(|t| Box::new(t) as Box<dyn crate::modules::apps::Sampler>)
    }
    fn latest_route(&self) -> Option<Option<Route>> {
        route_follower().route.lock().ok().and_then(|s| s.clone())
    }
    fn set_route_targets(&self, targets: Vec<(String, IpAddr)>) {
        if let Ok(mut t) = route_follower().targets.lock() {
            *t = targets;
        }
    }
    fn latest_paths(&self) -> Option<Paths> {
        route_follower().paths.lock().ok().and_then(|p| p.clone())
    }
    fn gateway_mac(&self, route: &Route) -> Option<String> {
        platform::gateway_mac(route)
    }
    fn counters(&self, route: &Route) -> Option<Counters> {
        platform::counters(route)
    }
    fn metered(&self, route: &Route) -> Option<bool> {
        #[cfg(target_os = "linux")]
        {
            link_followers()
                .metered
                .poll(route, route.clone())
                .flatten()
        }
        #[cfg(not(target_os = "linux"))]
        {
            platform::metered(route)
        }
    }
    fn wifi_link(&self, route: &Route) -> Option<LinkInfo> {
        #[cfg(target_os = "linux")]
        {
            link_followers().wifi.poll(route, route.clone()).flatten()
        }
        #[cfg(not(target_os = "linux"))]
        {
            platform::wifi_link(route)
        }
    }
    fn air_report(
        &self,
        route: &Route,
        own: Option<&LinkInfo>,
    ) -> Option<hopsense_core::wifi::AirReport> {
        #[cfg(target_os = "linux")]
        {
            link_followers()
                .air
                .poll(route, (route.clone(), own.cloned()))
                .flatten()
        }
        #[cfg(not(target_os = "linux"))]
        {
            platform::air_report(route, own)
        }
    }
    fn tz_offset_s(&self) -> Option<i32> {
        platform::tz_offset_s()
    }
    fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        use std::net::ToSocketAddrs;
        Ok((host, 0).to_socket_addrs()?.map(|a| a.ip()).collect())
    }
    fn on_link(&self, ip: IpAddr) -> bool {
        platform::on_link(ip)
    }
}

pub trait Prober {
    /// The paired probe (`probe::pair`): one echo to the router and one to
    /// the internet anchor back to back each tick, their difference written
    /// to `series` (`design/paired-legs.md`). The pairs whose router
    /// did not answer go to `silent` with the anchor's outcome
    /// (`design/wifi-loss.md`). An error means this
    /// machine has no paired probe and the far leg is subtracted. With
    /// `router_pin` the router's echo is pinned to that interface
    /// (`probe::Pin`).
    #[allow(clippy::too_many_arguments)]
    fn spawn_pair(
        &self,
        key: &str,
        router: IpAddr,
        anchor: IpAddr,
        router_pin: Option<&Pin>,
        series: SharedSeries,
        silent: SharedSeries,
        interval_s: f64,
        loaded: Arc<AtomicBool>,
    ) -> io::Result<ProbeHandle>;
    /// An ICMP echo instrument, pinned to `pin`'s interface when there is
    /// one; a pin this machine cannot apply is an error, never an echo
    /// left to the route.
    fn spawn_icmp(
        &self,
        key: &str,
        target: IpAddr,
        pin: Option<&Pin>,
        series: SharedSeries,
        interval_s: f64,
        loaded: Arc<AtomicBool>,
    ) -> io::Result<ProbeHandle>;
    fn spawn_tcp(
        &self,
        key: &str,
        target: &str,
        port: u16,
        series: SharedSeries,
        interval_s: f64,
        loaded: Arc<AtomicBool>,
    ) -> ProbeHandle;
    fn spawn_quic(
        &self,
        key: &str,
        target: &QuicTarget,
        series: SharedSeries,
        interval_s: f64,
        loaded: Arc<AtomicBool>,
    ) -> io::Result<ProbeHandle>;
    /// A name-lookup instrument under `zone` (`dns`, 2026-09-13), noting
    /// each sample's first configured server in `trail` (2026-12-10).
    fn spawn_dns(
        &self,
        key: &str,
        zone: &str,
        series: SharedSeries,
        loaded: Arc<AtomicBool>,
        trail: SharedTrail,
    ) -> io::Result<ProbeHandle>;
    /// A time-to-first-byte instrument (`http`, 2026-09-13).
    fn spawn_http(
        &self,
        key: &str,
        target: &HttpTarget,
        series: SharedSeries,
        phases: PhaseSeries,
        loaded: Arc<AtomicBool>,
    ) -> io::Result<ProbeHandle>;
    /// A common-name lookup instrument against the system's own resolvers
    /// (`dns-common`, 2026-09-20), noting each sample's server in `trail`
    /// (2026-12-10).
    fn spawn_dns_common(
        &self,
        key: &str,
        series: SharedSeries,
        loaded: Arc<AtomicBool>,
        trail: SharedTrail,
    ) -> io::Result<ProbeHandle>;
}

pub struct RealProber;

impl Prober for RealProber {
    fn spawn_pair(
        &self,
        key: &str,
        router: IpAddr,
        anchor: IpAddr,
        router_pin: Option<&Pin>,
        series: SharedSeries,
        silent: SharedSeries,
        interval_s: f64,
        loaded: Arc<AtomicBool>,
    ) -> io::Result<ProbeHandle> {
        probe::spawn_pair(
            key, router, anchor, router_pin, series, silent, interval_s, loaded,
        )
    }
    fn spawn_icmp(
        &self,
        key: &str,
        target: IpAddr,
        pin: Option<&Pin>,
        series: SharedSeries,
        interval_s: f64,
        loaded: Arc<AtomicBool>,
    ) -> io::Result<ProbeHandle> {
        probe::spawn_icmp(key, target, pin, series, interval_s, loaded)
    }
    fn spawn_tcp(
        &self,
        key: &str,
        target: &str,
        port: u16,
        series: SharedSeries,
        interval_s: f64,
        loaded: Arc<AtomicBool>,
    ) -> ProbeHandle {
        probe::spawn_tcp(key, target, port, series, interval_s, loaded)
    }
    fn spawn_quic(
        &self,
        key: &str,
        target: &QuicTarget,
        series: SharedSeries,
        interval_s: f64,
        loaded: Arc<AtomicBool>,
    ) -> io::Result<ProbeHandle> {
        probe::spawn_quic(key, target, series, interval_s, loaded)
    }
    fn spawn_dns(
        &self,
        key: &str,
        zone: &str,
        series: SharedSeries,
        loaded: Arc<AtomicBool>,
        trail: SharedTrail,
    ) -> io::Result<ProbeHandle> {
        probe::spawn_dns(key, zone, series, loaded, trail)
    }
    fn spawn_http(
        &self,
        key: &str,
        target: &HttpTarget,
        series: SharedSeries,
        phases: PhaseSeries,
        loaded: Arc<AtomicBool>,
    ) -> io::Result<ProbeHandle> {
        let user_agent = format!(
            "hopsense-agent/{} ({})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS
        );
        probe::spawn_http(key, target, &user_agent, series, phases, loaded)
    }
    fn spawn_dns_common(
        &self,
        key: &str,
        series: SharedSeries,
        loaded: Arc<AtomicBool>,
        trail: SharedTrail,
    ) -> io::Result<ProbeHandle> {
        probe::spawn_dns_common(key, series, loaded, trail)
    }
}

/// One upload, as the daemon hands it to the sink.
#[derive(Clone, Debug, PartialEq)]
pub struct IngestRequest {
    pub device_id: String,
    pub agent_version: String,
    pub probe_config_version: u64,
    /// What the agent can do with an install instruction, on the envelope
    /// (`design/updates.md`).
    pub can_update: Option<String>,
    /// The hash of the token minted for a new dashboard link, while the
    /// sink asks for one (`hopsense_core::dashlink`).
    pub dashboard_token_hash: Option<String>,
    /// The modules this agent runs, on the envelope (`MODULES_SUPPORTED`):
    /// a sink serves a machine only those.
    pub modules: Option<Vec<String>>,
    /// For each module the sink serves, the person's answer, on the
    /// envelope (`modules_said`).
    pub modules_said: Option<std::collections::BTreeMap<String, String>>,
    pub lines: Vec<String>,
}

/// `Send + Sync`: the calls run on the upload worker, never on the
/// measurement thread.
pub trait Sink: Send + Sync {
    fn ingest(&self, identity: &Identity, req: &IngestRequest)
    -> Result<IngestResponse, WireError>;
    /// `GET /v1/version` for this platform.
    fn version(&self) -> Result<AgentVersion, WireError>;
    /// `POST /v1/leave`: ask the sink to stop this device, before it leaves.
    fn leave(&self, identity: &Identity, device_id: &str) -> Result<LeaveResponse, WireError>;
}

/// The real sink: protocol v1 over HTTPS.
pub struct HttpSink(pub Client);

impl Sink for HttpSink {
    fn ingest(
        &self,
        identity: &Identity,
        req: &IngestRequest,
    ) -> Result<IngestResponse, WireError> {
        let response = self.0.ingest(
            identity,
            &req.device_id,
            &req.agent_version,
            req.probe_config_version,
            &EnvelopeNotes {
                can_update: req.can_update.clone(),
                dashboard_token_hash: req.dashboard_token_hash.clone(),
                modules: req.modules.clone(),
                modules_said: req.modules_said.clone(),
            },
            &req.lines,
        );
        // Installer notices are not brand-specific. The macOS updater
        // gets its notice from its own catalogue, so an ingest response
        // cannot overwrite it with another brand's installer version.
        #[cfg(target_os = "macos")]
        if crate::tray::update::available() && self.0.base_url().starts_with("https://") {
            return response.map(|mut r| {
                r.agent = None;
                r
            });
        }
        response
    }
    fn version(&self) -> Result<AgentVersion, WireError> {
        #[cfg(target_os = "macos")]
        if crate::tray::update::available() && self.0.base_url().starts_with("https://") {
            return self
                .0
                .mac_update_version(&crate::config::brand().slug, platform::arch());
        }
        self.0.version(platform::os_name(), platform::arch())
    }
    fn leave(&self, identity: &Identity, device_id: &str) -> Result<LeaveResponse, WireError> {
        // Its own clients: the upload client waits thirty seconds, and a
        // person is watching this one (`leave::LEAVE_BUDGET_S`).
        crate::leave::ask_sink_over_https(self.0.base_url(), identity, device_id)
    }
}

/// The brand's update feed, asked by an agent with no account
/// (`design/updates.md`, "An agent with no account"): the sinks' own update
/// paths on the brand pack's `updates` origin, and nothing else there.
/// `Send + Sync`: asked on the upload worker, never on the loop.
pub trait UpdateFeed: Send + Sync {
    /// The origin it asks, an https origin with no trailing `/`.
    fn origin(&self) -> &str;
    /// The newest release this platform is offered there, in the version
    /// notice's shape: `0.0.0` when the feed offers none (`204`), so a
    /// manifest taken down withdraws an offer already heard.
    fn latest(&self) -> Result<AgentVersion, WireError>;
}

/// Which manifest a platform's version comes from: `(platform, arch)` in
/// the feed's path. macOS and Linux ask their own. Windows has no feed of
/// its own (it installs nothing, decision 6) and reads only the version of
/// the Linux x86_64 manifest, never its archive: a release is one version
/// on every platform. None for an architecture with no release.
pub fn feed_path(os: &str, arch: &str) -> Option<(&'static str, &'static str)> {
    let arch = match arch {
        "x86_64" => "x86_64",
        "aarch64" | "arm64" => "arm64",
        _ => return None,
    };
    match os {
        "linux" => Some(("linux", arch)),
        "macos" => Some(("darwin", arch)),
        "windows" if arch == "x86_64" => Some(("linux", "x86_64")),
        _ => None,
    }
}

/// The real feed: the agent's own client (HTTPS, no redirects, bounded
/// reads, `Client::update_manifest`), and the brand website's download
/// page for a build that cannot install, when the page is on the same
/// origin.
pub struct HttpFeed {
    client: Client,
    origin: String,
    download_page: Option<String>,
}

impl HttpFeed {
    /// The feed of the compiled-in brand pack; none for a pack without an
    /// update origin, which keeps every build before it as it was.
    pub fn for_brand(brand: &crate::config::Brand) -> Option<HttpFeed> {
        let origin = brand.updates_origin()?;
        let download_page = hopsense_core::weburl::brand_page(&brand.website, "/download")
            .ok()
            .filter(|page| {
                hopsense_core::weburl::Target::Download
                    .check(page.as_str(), Some(&origin))
                    .is_ok()
            })
            .map(|page| page.as_str().to_string());
        Some(HttpFeed {
            client: Client::new(
                &origin,
                crate::daemon::AGENT_VERSION,
                platform::os_name(),
                platform::arch(),
            ),
            origin,
            download_page,
        })
    }
}

impl UpdateFeed for HttpFeed {
    fn origin(&self) -> &str {
        &self.origin
    }
    fn latest(&self) -> Result<AgentVersion, WireError> {
        let (os, arch) = feed_path(platform::os_name(), platform::arch())
            .ok_or_else(|| WireError::Decode("no update feed for this platform".into()))?;
        let latest = self
            .client
            .update_manifest(os, &crate::config::brand().slug, arch)?
            .map_or_else(|| "0.0.0".to_string(), |m| m.version);
        Ok(AgentVersion {
            latest,
            download_url: self.download_page.clone(),
            sha256: None,
            notes_url: None,
            min_supported: None,
        })
    }
}

#[cfg(test)]
mod feed_tests {
    use super::*;

    #[test]
    fn each_platform_reads_its_own_feed_and_windows_reads_only_a_version() {
        assert_eq!(feed_path("linux", "x86_64"), Some(("linux", "x86_64")));
        assert_eq!(feed_path("linux", "aarch64"), Some(("linux", "arm64")));
        assert_eq!(feed_path("macos", "aarch64"), Some(("darwin", "arm64")));
        assert_eq!(feed_path("macos", "x86_64"), Some(("darwin", "x86_64")));
        assert_eq!(feed_path("windows", "x86_64"), Some(("linux", "x86_64")));
        assert_eq!(feed_path("windows", "aarch64"), None);
        assert_eq!(feed_path("linux", "riscv64"), None);
        assert_eq!(feed_path("freebsd", "x86_64"), None);
    }

    /// A pack without `updates` has no feed, as every build before it; the
    /// download page is offered only from the update origin itself.
    #[test]
    fn the_feed_is_the_packs_and_its_download_page_is_on_its_origin() {
        let pack: crate::config::Brand =
            toml::from_str("name = \"Acme\"\nslug = \"acme\"\n").unwrap();
        assert!(HttpFeed::for_brand(&pack).is_none());
        let site = ["https:", "", "acme", "example"]
            .join("/")
            .replace("/acme/", "/acme.");
        let same = crate::config::Brand {
            updates: site.clone(),
            website: site.clone(),
            ..pack.clone()
        };
        let feed = HttpFeed::for_brand(&same).unwrap();
        assert_eq!(feed.origin(), site);
        assert_eq!(
            feed.download_page.as_deref(),
            Some(format!("{site}/download").as_str())
        );
        let apart = crate::config::Brand {
            updates: site.replace("acme.", "updates."),
            website: site,
            ..pack
        };
        let feed = HttpFeed::for_brand(&apart).unwrap();
        assert_eq!(feed.download_page, None);
    }
}

/// A content check in flight. The real runner works on a thread; the fake
/// answers at once, so the loop test that polls it needs one tick.
pub struct ContentTicket {
    rx: std::sync::mpsc::Receiver<ContentResult>,
    /// Which part of the check is running (`content::Phase`), set by the
    /// check's own thread.
    phase: std::sync::Arc<std::sync::atomic::AtomicU8>,
}

impl ContentTicket {
    #[cfg(test)]
    pub fn ready(result: ContentResult) -> ContentTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(result);
        ContentTicket {
            rx,
            phase: Default::default(),
        }
    }
    /// Which part of the check is running.
    pub fn phase(&self) -> content::Phase {
        content::Phase::from_u8(self.phase.load(std::sync::atomic::Ordering::Relaxed))
    }
    /// The result, once; `None` while still running.
    pub fn try_take(&self) -> Option<ContentResult> {
        self.rx.try_recv().ok()
    }
}

pub trait ContentRunner {
    fn start(&self, sizes: Sizes) -> ContentTicket;
    /// One reachability check (`hopsense_core::reach`), over the same
    /// transport and to the same host as the content check, off the loop.
    fn reach(&self) -> ReachTicket;
    /// While names fail, ask this machine's resolvers and the public ones
    /// directly which of them resolve a fresh name under `zone`
    /// (`probe::dns_check`), off the loop.
    fn lookup_check(&self, zone: String) -> LookupCheckTicket;
}

/// A lookup check in flight; the fake answers at once.
pub struct LookupCheckTicket {
    rx: std::sync::mpsc::Receiver<hopsense_core::probe::dns_check::Check>,
}

impl LookupCheckTicket {
    #[cfg(test)]
    pub fn ready(result: hopsense_core::probe::dns_check::Check) -> LookupCheckTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(result);
        LookupCheckTicket { rx }
    }
    /// The result, once; `None` while still running, and for good when the
    /// thread could not be spawned.
    pub fn try_take(&self) -> Option<hopsense_core::probe::dns_check::Check> {
        self.rx.try_recv().ok()
    }
}

/// A reachability check in flight; the fake answers at once.
pub struct ReachTicket {
    rx: std::sync::mpsc::Receiver<hopsense_core::reach::Reach>,
}

impl ReachTicket {
    #[cfg(test)]
    pub fn ready(result: hopsense_core::reach::Reach) -> ReachTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = tx.send(result);
        ReachTicket { rx }
    }
    /// A ticket nothing has answered yet, and the sender that will.
    #[cfg(test)]
    pub fn pending() -> (
        std::sync::mpsc::Sender<hopsense_core::reach::Reach>,
        ReachTicket,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (tx, ReachTicket { rx })
    }
    /// The result, once; `None` while still running.
    pub fn try_take(&self) -> Option<hopsense_core::reach::Reach> {
        self.rx.try_recv().ok()
    }
}

/// Runs the reference's check over HTTPS on its own thread.
pub struct ThreadedContent {
    pub transfer: Arc<dyn Transfer>,
}

impl ContentRunner for ThreadedContent {
    fn start(&self, sizes: Sizes) -> ContentTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        let transfer = self.transfer.clone();
        let phase: std::sync::Arc<std::sync::atomic::AtomicU8> = Default::default();
        let set = phase.clone();
        let _ = std::thread::Builder::new()
            .name("content-check".into())
            .spawn(move || {
                let r = content::content_test_with(&transfer, sizes, &wall_now, &set);
                let _ = tx.send(r);
            });
        ContentTicket { rx, phase }
    }
    fn reach(&self) -> ReachTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        let transfer = self.transfer.clone();
        // A thread that cannot be spawned drops its sender; the watch reads
        // that as silence after its budget, never as the internet.
        let _ = std::thread::Builder::new()
            .name("reach".into())
            .spawn(move || {
                let _ = tx.send(hopsense_core::reach::check(transfer.as_ref()));
            });
        ReachTicket { rx }
    }
    fn lookup_check(&self, zone: String) -> LookupCheckTicket {
        use hopsense_core::platform;
        use hopsense_core::probe::{dns_check, dns_common};
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new()
            .name("lookup-check".into())
            .spawn(move || {
                let configured: Vec<std::net::IpAddr> =
                    platform::resolvers().into_iter().map(|a| a.ip()).collect();
                let check = dns_check::check(
                    &zone,
                    &configured,
                    &dns_common::udp_exchange,
                    &platform::egress,
                );
                let _ = tx.send(check);
            });
        LookupCheckTicket { rx }
    }
}

/// One part of a capacity run as it finished: when it started on the wall
/// clock (its record's `ts`), and what it measured.
#[derive(Clone, Debug, PartialEq)]
pub struct CapacityPart {
    pub started: f64,
    pub result: CapacityResult,
}

/// A capacity run in flight (`modules::runner`). No part starts until the
/// loop says so ([`CapacityTicket::proceed`]), so the loop can charge the
/// part's whole allowance to the day before it starts: a process that ends
/// mid-part leaves it charged. Parts arrive one at a time as each finishes,
/// in the order they were planned; the thread has gone when the channel is
/// closed.
pub struct CapacityTicket {
    rx: std::sync::mpsc::Receiver<CapacityPart>,
    go: Box<dyn Fn()>,
}

impl CapacityTicket {
    /// Each part answered the moment it is let go: what the fake answers.
    #[cfg(test)]
    pub fn ready(parts: Vec<CapacityPart>) -> CapacityTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        let queued = std::cell::RefCell::new(std::collections::VecDeque::from(parts));
        CapacityTicket {
            rx,
            go: Box::new(move || {
                if let Some(p) = queued.borrow_mut().pop_front() {
                    let _ = tx.send(p);
                }
            }),
        }
    }
    /// A run nothing has answered yet, the sender that will, and how many
    /// parts the loop has let go; the thread is gone when the sender is
    /// dropped.
    #[cfg(test)]
    pub fn pending() -> (
        std::sync::mpsc::Sender<CapacityPart>,
        Rc<std::cell::Cell<usize>>,
        CapacityTicket,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        let gone = Rc::new(std::cell::Cell::new(0));
        let count = gone.clone();
        (
            tx,
            gone,
            CapacityTicket {
                rx,
                go: Box::new(move || count.set(count.get() + 1)),
            },
        )
    }
    /// Let the next part start.
    pub fn proceed(&self) {
        (self.go)();
    }
    /// The parts finished since the last look, in order, and whether the
    /// thread has gone (it could not be spawned, or ended).
    pub fn take(&self) -> (Vec<CapacityPart>, bool) {
        let mut parts = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(p) => parts.push(p),
                Err(std::sync::mpsc::TryRecvError::Empty) => return (parts, false),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return (parts, true),
            }
        }
    }
}

/// Runs a capacity module's parts off the loop, one after another.
pub trait CapacityRunner {
    /// Run `plans` in order, each once the ticket lets it go; `stop` ends
    /// the part in flight at once.
    fn start(&self, plans: Vec<CapacityPlan>, stop: Arc<AtomicBool>) -> CapacityTicket;
}

/// One named thread a run, never joined, to Cloudflare's speed endpoint
/// (`capacity::CloudflareOpen`). Nothing is spawned until a run starts: a
/// machine with no module switched on has no thread for one. The thread
/// waits for the loop before each part and ends when the ticket is
/// dropped.
pub struct ThreadedCapacity;

impl CapacityRunner for ThreadedCapacity {
    fn start(&self, plans: Vec<CapacityPlan>, stop: Arc<AtomicBool>) -> CapacityTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        if let Err(e) = std::thread::Builder::new()
            .name("capacity".into())
            .spawn(move || {
                for plan in plans {
                    if go_rx.recv().is_err() {
                        return;
                    }
                    let started = wall_now();
                    let result =
                        run_capacity(&CloudflareOpen, &plan, &stop, &std::time::Instant::now);
                    if tx.send(CapacityPart { started, result }).is_err() {
                        return;
                    }
                }
            })
        {
            log::warn!("capacity: no thread for it: {e}");
        }
        CapacityTicket {
            rx,
            go: Box::new(move || {
                let _ = go_tx.send(());
            }),
        }
    }
}

/// A trace in flight (`modules::trace`): each target's trace arrives as it
/// finishes, in the order asked; the thread has gone when the channel is
/// closed.
pub struct TraceTicket {
    rx: std::sync::mpsc::Receiver<crate::modules::trace::TracePart>,
}

impl TraceTicket {
    /// Every part answered at once: what the fake answers.
    #[cfg(test)]
    pub fn ready(parts: Vec<crate::modules::trace::TracePart>) -> TraceTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        for p in parts {
            let _ = tx.send(p);
        }
        TraceTicket { rx }
    }
    /// A trace nothing has answered yet, and the sender that will.
    #[cfg(test)]
    pub fn pending() -> (
        std::sync::mpsc::Sender<crate::modules::trace::TracePart>,
        TraceTicket,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        (tx, TraceTicket { rx })
    }
    /// The parts finished since the last look, and whether the thread has
    /// gone.
    pub fn take(&self) -> (Vec<crate::modules::trace::TracePart>, bool) {
        let mut parts = Vec::new();
        loop {
            match self.rx.try_recv() {
                Ok(p) => parts.push(p),
                Err(std::sync::mpsc::TryRecvError::Empty) => return (parts, false),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => return (parts, true),
            }
        }
    }
}

/// Runs a trace module's targets off the loop, one after another.
pub trait TraceRunner {
    fn start(
        &self,
        jobs: Vec<crate::modules::trace::TraceJob>,
        stop: Arc<AtomicBool>,
    ) -> TraceTicket;
}

/// One named thread a trace, never joined, ended when its targets are
/// done; nothing is spawned on a machine with the module off.
pub struct ThreadedTrace;

impl TraceRunner for ThreadedTrace {
    fn start(
        &self,
        jobs: Vec<crate::modules::trace::TraceJob>,
        stop: Arc<AtomicBool>,
    ) -> TraceTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = std::thread::Builder::new()
            .name("trace".into())
            .spawn(move || {
                for job in jobs {
                    if stop.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    let started = wall_now();
                    let result = hopsense_core::pathtrace::trace(job.dest, job.ident, &stop);
                    let part = crate::modules::trace::TracePart {
                        target: job.target,
                        dest: job.dest,
                        started,
                        result,
                    };
                    if tx.send(part).is_err() {
                        return;
                    }
                }
            })
        {
            log::warn!("trace: no thread for it: {e}");
        }
        TraceTicket { rx }
    }
}

/// An upload in flight. The answer arrives here or never; `try_take` is
/// the only way to read it, so the measurement loop cannot be made to wait
/// on the network by accident.
pub struct UploadTicket {
    rx: std::sync::mpsc::Receiver<Result<IngestResponse, WireError>>,
}

impl UploadTicket {
    /// The answer, once; `None` while the call is still out. A worker that
    /// went away without answering is a failed upload, not a pending one.
    pub fn try_take(&self) -> Option<Result<IngestResponse, WireError>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(WireError::Network(
                "the upload worker ended without an answer".into(),
            ))),
        }
    }
}

/// A `GET /v1/version` in flight; same contract as [`UploadTicket`].
pub struct VersionTicket {
    rx: std::sync::mpsc::Receiver<Result<AgentVersion, WireError>>,
}

impl VersionTicket {
    pub fn try_take(&self) -> Option<Result<AgentVersion, WireError>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(WireError::Network(
                "the version worker ended without an answer".into(),
            ))),
        }
    }
}

/// A `POST /v1/leave` in flight; same contract as [`UploadTicket`].
pub struct LeaveTicket {
    rx: std::sync::mpsc::Receiver<Result<LeaveResponse, WireError>>,
}

impl LeaveTicket {
    pub fn try_take(&self) -> Option<Result<LeaveResponse, WireError>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(WireError::Network(
                "the leave worker ended without an answer".into(),
            ))),
        }
    }
}

/// An enrolment in flight: the panel's Connect (2026-10-24), run off the
/// loop because it waits on the sink. Same contract as [`UploadTicket`].
pub struct EnrolTicket {
    rx: std::sync::mpsc::Receiver<Result<crate::enrol::Enrolled, crate::enrol::Failure>>,
}

impl EnrolTicket {
    pub fn try_take(&self) -> Option<Result<crate::enrol::Enrolled, crate::enrol::Failure>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(
                crate::enrol::Failure::Other("the enrolment worker ended without an answer".into()),
            )),
        }
    }
}

/// A question to a home service while signing in to connect (2026-10-24):
/// has a home taken this computer in? Same contract as [`UploadTicket`].
pub struct PairTicket {
    rx: std::sync::mpsc::Receiver<Result<hopsense_core::wire::PairAnswer, WireError>>,
}

impl PairTicket {
    pub fn try_take(&self) -> Option<Result<hopsense_core::wire::PairAnswer, WireError>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(WireError::Network(
                "the pairing worker ended without an answer".into(),
            ))),
        }
    }
}

/// Runs the sink's calls off the measurement thread.
///
/// The loop hands over everything a call needs by value — its own copy of
/// the identity, the batch it peeked — and reads the answer back on a later
/// tick. It never waits. What it does with the answer (ack the queue, back
/// off, apply a probe config, note a version) stays on the loop, where the
/// store lives: this moves the wait, not the decisions. The measurement
/// thread stalling for the client's 30 s timeout on a sink that accepted
/// the connection and hung is what wrote `away for 30 s` on a Mac that had
/// not slept in six days (2026-09-12).
pub trait UploadRunner {
    fn ingest(&self, sink: Arc<dyn Sink>, identity: Identity, req: IngestRequest) -> UploadTicket;
    fn version(&self, sink: Arc<dyn Sink>) -> VersionTicket;
    /// The brand's update feed, for an agent with no account: the answer
    /// is read as `version`'s is.
    fn feed(&self, feed: Arc<dyn UpdateFeed>) -> VersionTicket;
    fn leave(&self, sink: Arc<dyn Sink>, identity: Identity, device_id: String) -> LeaveTicket;
    /// Enrol this computer (`enrol::perform`), which writes its identity
    /// and the sink's answer into the state folder before it returns.
    fn enrol(&self, state_dir: std::path::PathBuf, sink: String, code: String) -> EnrolTicket;
    /// Ask `service` whether a home has taken in the computer holding
    /// `secret` (`POST /v1/pair`).
    fn pair(&self, service: String, secret: String) -> PairTicket;
}

/// One named thread per call, never joined: a call that hangs holds its
/// thread for the client's timeout and no longer, and nothing waits for it.
/// The loop allows one upload in flight at a time, so this is bounded by
/// construction; a thread that cannot be spawned drops its sender and the
/// ticket reads as a failed call.
pub struct ThreadedUpload;

impl UploadRunner for ThreadedUpload {
    fn ingest(&self, sink: Arc<dyn Sink>, identity: Identity, req: IngestRequest) -> UploadTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = std::thread::Builder::new()
            .name("upload".into())
            .spawn(move || {
                let _ = tx.send(sink.ingest(&identity, &req));
            })
        {
            log::warn!("upload: no thread for it: {e}");
        }
        UploadTicket { rx }
    }
    fn version(&self, sink: Arc<dyn Sink>) -> VersionTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = std::thread::Builder::new()
            .name("version-check".into())
            .spawn(move || {
                let _ = tx.send(sink.version());
            })
        {
            log::warn!("version check: no thread for it: {e}");
        }
        VersionTicket { rx }
    }
    fn feed(&self, feed: Arc<dyn UpdateFeed>) -> VersionTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = std::thread::Builder::new()
            .name("version-check".into())
            .spawn(move || {
                let _ = tx.send(feed.latest());
            })
        {
            log::warn!("version check: no thread for it: {e}");
        }
        VersionTicket { rx }
    }
    fn leave(&self, sink: Arc<dyn Sink>, identity: Identity, device_id: String) -> LeaveTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = std::thread::Builder::new()
            .name("leave".into())
            .spawn(move || {
                let _ = tx.send(sink.leave(&identity, &device_id));
            })
        {
            log::warn!("leave: no thread for it: {e}");
        }
        LeaveTicket { rx }
    }
    fn enrol(&self, state_dir: std::path::PathBuf, sink: String, code: String) -> EnrolTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = std::thread::Builder::new()
            .name("enrol".into())
            .spawn(move || {
                let _ = tx.send(crate::enrol::perform(&state_dir, &sink, &code));
            })
        {
            log::warn!("enrol: no thread for it: {e}");
        }
        EnrolTicket { rx }
    }
    fn pair(&self, service: String, secret: String) -> PairTicket {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = std::thread::Builder::new()
            .name("pair".into())
            .spawn(move || {
                let client = hopsense_core::wire::Client::new(
                    &service,
                    crate::daemon::AGENT_VERSION,
                    hopsense_core::platform::os_name(),
                    hopsense_core::platform::arch(),
                );
                let _ = tx.send(client.pair(&secret));
            })
        {
            log::warn!("pair: no thread for it: {e}");
        }
        PairTicket { rx }
    }
}

/// Builds the sink at an address (`Deps::sink_for`).
pub type SinkFor = Rc<dyn Fn(&str) -> Arc<dyn Sink>>;

/// Everything the daemon is given from outside.
pub struct Deps {
    pub clock: Rc<dyn Clock>,
    pub net: Rc<dyn Net>,
    pub prober: Rc<dyn Prober>,
    pub sink: Option<Arc<dyn Sink>>,
    /// The brand's update feed (`HttpFeed::for_brand`), asked only while
    /// this computer has no account; none for a brand without one.
    pub feed: Option<Arc<dyn UpdateFeed>>,
    pub content: Rc<dyn ContentRunner>,
    /// Where a capacity module's runs go (`modules::runner`).
    pub capacity: Rc<dyn CapacityRunner>,
    /// Where a trace module's runs go (`modules::trace`).
    pub trace: Rc<dyn TraceRunner>,
    /// Whether this agent runs as a server (`modules::server_mode`), read
    /// once at start: the only install a capacity run to Cloudflare may
    /// start on in part 1.
    pub server_mode: bool,
    /// Where the sink's calls run; the loop only ever polls their tickets.
    pub upload: Rc<dyn UploadRunner>,
    /// A sink at another address: the one the sink names as its own, when
    /// the agent moves (the upload answer's `sink_url`).
    pub sink_for: SinkFor,
    /// The desktop's notifications (`desktop.rs`).
    pub notifier: Rc<dyn crate::desktop::Notifier>,
}

#[cfg(test)]
pub mod fakes {
    /// Records what would have popped up on the desktop.
    #[derive(Default)]
    pub struct FakeNotifier {
        pub shown: std::cell::RefCell<Vec<(String, String)>>,
    }

    impl FakeNotifier {
        pub fn new() -> std::rc::Rc<FakeNotifier> {
            std::rc::Rc::new(FakeNotifier::default())
        }

        pub fn titles(&self) -> Vec<String> {
            self.shown.borrow().iter().map(|(t, _)| t.clone()).collect()
        }
    }

    impl crate::desktop::Notifier for FakeNotifier {
        fn show(&self, title: &str, body: &str) {
            self.shown
                .borrow_mut()
                .push((title.to_string(), body.to_string()));
        }
    }

    use std::cell::{Cell, RefCell};
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use hopsense_core::bench::Kind;
    use hopsense_core::platform::IfaceKind;
    use hopsense_core::probe::ProbeControl;
    use hopsense_core::vpn::TunnelType;

    use super::*;

    pub struct FakeClock {
        t: Cell<f64>,
        awake: Cell<f64>,
    }

    impl FakeClock {
        pub fn new(t: f64) -> Rc<FakeClock> {
            Rc::new(FakeClock {
                t: Cell::new(t),
                awake: Cell::new(5_000.0),
            })
        }
        /// Time passes to `t`: both clocks move by the same amount.
        pub fn set(&self, t: f64) {
            let d = t - self.t.get();
            self.advance(d);
        }
        /// Time passes: both clocks move, as they do across a suspend too.
        pub fn advance(&self, s: f64) {
            self.t.set(self.t.get() + s);
            self.awake.set(self.awake.get() + s);
        }
        /// The wall clock is set: it moves, time does not.
        pub fn step_wall(&self, s: f64) {
            self.t.set(self.t.get() + s);
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> f64 {
            self.t.get()
        }
        fn awake(&self) -> f64 {
            self.awake.get()
        }
    }

    pub struct FakeNet {
        pub route: RefCell<Option<Route>>,
        /// What `wifi_link` answers; scripted per test.
        pub link: RefCell<Option<LinkInfo>>,
        air: RefCell<Option<hopsense_core::wifi::AirReport>>,
        /// The fake resolver: host -> addresses. Unknown hosts do not resolve.
        pub dns: RefCell<HashMap<String, Vec<IpAddr>>>,
        /// gateway address -> hardware address, as the neighbour cache
        /// would answer for each gateway it has seen.
        pub macs: RefCell<HashMap<String, String>>,
        /// Optional per-call readings for neighbour-cache races.
        pub gateway_mac_reads: RefCell<VecDeque<Option<String>>>,
        /// How many times the neighbour cache, the Wi-Fi link and the
        /// link's cost were read: each was a process on some platform
        /// (`arp`, `iw`, `nmcli`).
        pub gateway_mac_calls: Cell<usize>,
        pub wifi_link_calls: Cell<usize>,
        pub metered_calls: Cell<usize>,
        pub counters: Cell<Option<Counters>>,
        /// Another interface's own counters (a tunnel's), and every
        /// interface the daemon asked for: what a VPN counted once proves.
        pub iface_counters: RefCell<HashMap<String, Counters>>,
        pub counters_asked: RefCell<std::collections::BTreeSet<String>>,
        pub metered: Cell<Option<bool>>,
        /// The targets the daemon last asked the follower to read.
        pub route_targets: RefCell<Vec<(String, IpAddr)>>,
        /// Per-destination routes: an address here leaves by that egress;
        /// `tunnel_all` sends every other target (not the router) through
        /// one; anything else leaves by the default route's interface.
        pub egress: RefCell<HashMap<IpAddr, Option<Egress>>>,
        pub tunnel_all: RefCell<Option<Egress>>,
        pub paths_seq: Cell<u64>,
        /// Addresses this machine reaches directly on its own network
        /// (`on_link`); none unless a test puts them there.
        pub lan: RefCell<std::collections::HashSet<IpAddr>>,
        /// The `kicks` listener: the frames it was handed, how many of its
        /// handles are alive, and whether the subscription is refused.
        pub mlme_frames: RefCell<Option<hopsense_core::kicks::Shared>>,
        pub mlme_live: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        pub mlme_refused: Cell<bool>,
        /// The system's TCP table as the `apps` reader would read it, what
        /// it was asked and how many readers are alive.
        pub sockets: Rc<RefCell<FakeSockets>>,
    }

    /// The fake TCP table (`modules::apps`): each ask answered at once
    /// with the connections and counters set here.
    #[derive(Default)]
    pub struct FakeSockets {
        pub socks: Vec<hopsense_core::sockets::Sock>,
        pub counters: Option<(u64, u64)>,
        /// Each ask: when, and whether names were asked.
        pub asked: Vec<(f64, bool)>,
        pending: Option<f64>,
        pub alive: usize,
        pub refused: bool,
        /// The next readings fail, or come back cut short (a partial
        /// table), as many as each says.
        pub fail: usize,
        pub truncate: usize,
        /// What the walk for names says on each reading with names.
        pub walk: Option<hopsense_core::sockets::WalkStats>,
    }

    struct FakeSampler(Rc<RefCell<FakeSockets>>);
    impl crate::modules::apps::Sampler for FakeSampler {
        fn ask(&self, now: f64, names: bool, _route: Option<Route>) {
            let mut t = self.0.borrow_mut();
            t.asked.push((now, names));
            t.pending = Some(now);
        }
        fn take(&self) -> Option<hopsense_core::sockets::Sample> {
            let mut t = self.0.borrow_mut();
            let at = t.pending.take()?;
            let names = t.asked.last().is_some_and(|a| a.1);
            if t.fail > 0 {
                t.fail -= 1;
                return Some(hopsense_core::sockets::Sample {
                    t: at,
                    failed: true,
                    ..Default::default()
                });
            }
            let truncated = t.truncate > 0;
            if truncated {
                t.truncate -= 1;
            }
            let keep = if truncated {
                t.socks.len() / 2
            } else {
                t.socks.len()
            };
            Some(hopsense_core::sockets::Sample {
                t: at,
                truncated,
                walk: if names { t.walk } else { None },
                socks: t
                    .socks
                    .iter()
                    .skip(t.socks.len() - keep)
                    .cloned()
                    .map(|mut s| {
                        if !names && matches!(s.owner, hopsense_core::sockets::Owner::Program(_)) {
                            s.owner = hopsense_core::sockets::Owner::Unnamed;
                        }
                        s
                    })
                    .collect(),
                counters: t.counters,
                ..Default::default()
            })
        }
    }
    impl Drop for FakeSampler {
        fn drop(&mut self) {
            self.0.borrow_mut().alive -= 1;
        }
    }

    /// A fake listener: alive until dropped, as the real one's thread.
    struct FakeListener(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl Drop for FakeListener {
        fn drop(&mut self) {
            self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    impl FakeNet {
        pub fn new() -> Rc<FakeNet> {
            Rc::new(FakeNet {
                route: RefCell::new(Some(Route {
                    iface: "eth0".into(),
                    iface_index: 2,
                    iface_id: "2".into(),
                    kind: IfaceKind::Ethernet,
                    gateway: Some("192.168.1.1".parse().unwrap()),
                })),
                macs: RefCell::new(HashMap::from([(
                    "192.168.1.1".to_string(),
                    "aa:bb:cc:dd:ee:01".to_string(),
                )])),
                gateway_mac_reads: RefCell::new(VecDeque::new()),
                gateway_mac_calls: Cell::new(0),
                wifi_link_calls: Cell::new(0),
                metered_calls: Cell::new(0),
                counters: Cell::new(Some(Counters::default())),
                iface_counters: RefCell::new(HashMap::new()),
                counters_asked: RefCell::new(Default::default()),
                metered: Cell::new(None),
                route_targets: RefCell::new(Vec::new()),
                egress: RefCell::new(HashMap::new()),
                tunnel_all: RefCell::new(None),
                paths_seq: Cell::new(0),
                lan: RefCell::new(std::collections::HashSet::new()),
                mlme_frames: RefCell::new(None),
                mlme_live: Default::default(),
                mlme_refused: Cell::new(false),
                sockets: Default::default(),
                link: RefCell::new(None),
                air: RefCell::new(None),
                dns: RefCell::new(HashMap::from([
                    (
                        "speed.cloudflare.com".to_string(),
                        vec!["203.0.113.20".parse().unwrap()],
                    ),
                    (
                        "dns.google".to_string(),
                        vec!["203.0.113.30".parse().unwrap()],
                    ),
                ])),
            })
        }
        pub fn set_dns(&self, host: &str, addrs: &[&str]) {
            self.dns.borrow_mut().insert(
                host.into(),
                addrs.iter().map(|a| a.parse().unwrap()).collect(),
            );
        }
        pub fn set_link(&self, link: Option<LinkInfo>) {
            *self.link.borrow_mut() = link;
        }
        /// What the next minutes' air reports say.
        pub fn set_air(&self, air: Option<hopsense_core::wifi::AirReport>) {
            *self.air.borrow_mut() = air;
        }
        /// No default route: the Wi-Fi went away.
        pub fn drop_route(&self) {
            *self.route.borrow_mut() = None;
        }
        pub fn set_route(&self, iface: &str, gateway: &str, mac: &str) {
            self.set_route_on(iface, IfaceKind::Wifi, gateway, mac);
        }
        /// A route by an interface of `kind`: the Wi-Fi is interface 7, as
        /// `set_route` has always made it, the cable 8.
        pub fn set_route_on(&self, iface: &str, kind: IfaceKind, gateway: &str, mac: &str) {
            let index = if kind == IfaceKind::Ethernet { 8 } else { 7 };
            *self.route.borrow_mut() = Some(Route {
                iface: iface.into(),
                iface_index: index,
                iface_id: index.to_string(),
                kind,
                gateway: Some(gateway.parse().unwrap()),
            });
            self.macs.borrow_mut().insert(gateway.into(), mac.into());
        }
        /// A full tunnel: every probe target's route leaves by `iface`, a
        /// tunnel of type `tunnel`, and the router stays on the LAN.
        pub fn tunnel_everything(&self, iface: &str, tunnel: TunnelType) {
            *self.tunnel_all.borrow_mut() = Some(Egress {
                iface: iface.into(),
                index: 40,
                gateway: None,
                tunnel: Some(tunnel),
            });
        }
        /// The tunnel is down and its routes are gone.
        pub fn untunnel(&self) {
            *self.tunnel_all.borrow_mut() = None;
            self.egress.borrow_mut().clear();
        }
        /// One destination's route, set by hand (a split tunnel, a router
        /// reached through the tunnel).
        pub fn route_address(&self, ip: &str, egress: Option<Egress>) {
            self.egress.borrow_mut().insert(ip.parse().unwrap(), egress);
        }

        /// Advance the counters, as traffic would: bytes, and one packet
        /// per 1500 bytes so the two rates move together plausibly.
        pub fn add_bytes(&self, rx: u64, tx: u64) {
            self.add_traffic(rx, tx, rx.div_ceil(1500), tx.div_ceil(1500));
        }

        /// Advance every counter by hand, for the tests that care about
        /// packets on their own.
        pub fn add_traffic(&self, rx: u64, tx: u64, rxp: u64, txp: u64) {
            if let Some(c) = self.counters.get() {
                self.counters.set(Some(Counters {
                    rx_bytes: c.rx_bytes + rx,
                    tx_bytes: c.tx_bytes + tx,
                    rx_packets: c.rx_packets + rxp,
                    tx_packets: c.tx_packets + txp,
                }));
            }
        }

        /// The ARP cache after a roam: the same route, the same gateway,
        /// and briefly no MAC for it. Real machines do this on every roam
        /// and it is what turned a roam into four "different network"
        /// events on 2026-09-10.
        pub fn forget_gateway_macs(&self) {
            self.macs.borrow_mut().clear();
        }

        /// The entry coming back, without touching the route: the same
        /// network the machine never left.
        pub fn remember_gateway_mac(&self, gateway: &str, mac: &str) {
            self.macs.borrow_mut().insert(gateway.into(), mac.into());
        }

        /// Advance another interface's counters: a tunnel carrying the same
        /// traffic inside it that the physical interface carries outside.
        pub fn add_iface_bytes(&self, iface: &str, rx: u64, tx: u64) {
            let mut all = self.iface_counters.borrow_mut();
            let c = all.entry(iface.to_string()).or_default();
            c.rx_bytes += rx;
            c.tx_bytes += tx;
        }

        /// A counter that went backwards: an interface that bounced.
        pub fn reset_counters(&self) {
            self.counters.set(Some(Counters::default()));
        }
    }

    impl Net for FakeNet {
        fn default_route(&self) -> io::Result<Option<Route>> {
            Ok(self.route.borrow().clone())
        }
        fn listen_mlme(&self, frames: hopsense_core::kicks::Shared) -> Option<Box<dyn Send>> {
            if self.mlme_refused.get() {
                return None;
            }
            *self.mlme_frames.borrow_mut() = Some(frames);
            self.mlme_live
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(Box::new(FakeListener(self.mlme_live.clone())))
        }
        fn socket_sampler(&self) -> Option<Box<dyn crate::modules::apps::Sampler>> {
            if self.sockets.borrow().refused {
                return None;
            }
            self.sockets.borrow_mut().alive += 1;
            Some(Box::new(FakeSampler(self.sockets.clone())))
        }
        fn latest_route(&self) -> Option<Option<Route>> {
            Some(self.route.borrow().clone())
        }
        fn gateway_mac(&self, route: &Route) -> Option<String> {
            self.gateway_mac_calls.set(self.gateway_mac_calls.get() + 1);
            if let Some(answer) = self.gateway_mac_reads.borrow_mut().pop_front() {
                return answer;
            }
            let gw = route.gateway?.to_string();
            self.macs.borrow().get(&gw).cloned()
        }
        fn counters(&self, route: &Route) -> Option<Counters> {
            self.counters_asked.borrow_mut().insert(route.iface.clone());
            if let Some(c) = self.iface_counters.borrow().get(&route.iface) {
                return Some(*c);
            }
            self.counters.get()
        }
        fn metered(&self, _route: &Route) -> Option<bool> {
            self.metered_calls.set(self.metered_calls.get() + 1);
            self.metered.get()
        }
        fn air_report(
            &self,
            route: &Route,
            _own: Option<&LinkInfo>,
        ) -> Option<hopsense_core::wifi::AirReport> {
            if route.kind != IfaceKind::Wifi {
                return None;
            }
            self.air.borrow().clone()
        }
        fn wifi_link(&self, route: &Route) -> Option<LinkInfo> {
            self.wifi_link_calls.set(self.wifi_link_calls.get() + 1);
            if route.kind != IfaceKind::Wifi {
                return None;
            }
            self.link.borrow().clone()
        }
        fn tz_offset_s(&self) -> Option<i32> {
            Some(19800) // a device in India
        }
        fn resolve(&self, host: &str) -> io::Result<Vec<IpAddr>> {
            self.dns
                .borrow()
                .get(host)
                .cloned()
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such host"))
        }
        fn on_link(&self, ip: IpAddr) -> bool {
            self.lan.borrow().contains(&ip)
        }
        fn set_route_targets(&self, targets: Vec<(String, IpAddr)>) {
            *self.route_targets.borrow_mut() = targets;
        }
        fn latest_paths(&self) -> Option<Paths> {
            let route = self.route.borrow().clone();
            let physical = route.as_ref().map(|r| Egress {
                iface: r.iface.clone(),
                index: r.iface_index,
                gateway: r.gateway,
                tunnel: None,
            });
            let of = |ip: IpAddr, target: bool| -> Option<Egress> {
                if let Some(e) = self.egress.borrow().get(&ip) {
                    return e.clone();
                }
                if target {
                    if let Some(t) = self.tunnel_all.borrow().clone() {
                        return Some(t);
                    }
                }
                physical.clone()
            };
            self.paths_seq.set(self.paths_seq.get() + 1);
            Some(Paths {
                seq: self.paths_seq.get(),
                gateway: route
                    .as_ref()
                    .and_then(|r| r.gateway)
                    .map(|gw| (gw, of(gw, false))),
                targets: self
                    .route_targets
                    .borrow()
                    .iter()
                    .map(|(k, ip)| (k.clone(), *ip, of(*ip, true)))
                    .collect(),
            })
        }
    }

    /// Scripted content checks: each `start` pops the next result (or a
    /// default "ok" one) and records the sizes it was asked for.
    pub struct FakeContent {
        pub started: RefCell<Vec<Sizes>>,
        results: RefCell<VecDeque<ContentResult>>,
        pub clock: Rc<FakeClock>,
        /// What every reachability check answers: the internet, with no
        /// address, unless a test says otherwise.
        reach: RefCell<hopsense_core::reach::Reach>,
        reach_checks: std::cell::Cell<usize>,
        /// What every lookup check answers (nothing settled, unless a test
        /// says otherwise), and the zones it was asked about.
        lookup: RefCell<hopsense_core::probe::dns_check::Check>,
        pub lookup_zones: RefCell<Vec<String>>,
        /// When set, the next check is held open: no result until the test
        /// sends one, and its phase is the test's to set.
        pub hold_next: std::cell::Cell<bool>,
        #[allow(clippy::type_complexity)]
        pub held: RefCell<
            Option<(
                std::sync::mpsc::Sender<ContentResult>,
                std::sync::Arc<std::sync::atomic::AtomicU8>,
            )>,
        >,
    }

    impl FakeContent {
        pub fn new(clock: Rc<FakeClock>) -> Rc<FakeContent> {
            Rc::new(FakeContent {
                started: RefCell::new(Vec::new()),
                results: RefCell::new(VecDeque::new()),
                clock,
                reach: RefCell::new(hopsense_core::reach::Reach {
                    verdict: hopsense_core::reach::Verdict::Open,
                    proof: None,
                }),
                reach_checks: std::cell::Cell::new(0),
                lookup: RefCell::new(Default::default()),
                lookup_zones: RefCell::new(Vec::new()),
                hold_next: std::cell::Cell::new(false),
                held: RefCell::new(None),
            })
        }
        /// What the network answers a reachability check with from now on.
        pub fn set_reach(&self, r: hopsense_core::reach::Reach) {
            *self.reach.borrow_mut() = r;
        }
        pub fn reach_checks(&self) -> usize {
            self.reach_checks.get()
        }
        /// What the resolvers answer a lookup check with from now on.
        pub fn set_lookup(&self, c: hopsense_core::probe::dns_check::Check) {
            *self.lookup.borrow_mut() = c;
        }
        pub fn push(&self, r: ContentResult) {
            self.results.borrow_mut().push_back(r);
        }
        pub fn ok(down: f64, up: f64, started: f64) -> ContentResult {
            ContentResult {
                trace: None,
                ok: true,
                engine: "cloudflare".into(),
                down_mbps: Some(down),
                up_mbps: Some(up),
                bytes: 14_000_000,
                started,
                ended: started + 4.0,
                first_request: None,
                failure: None,
            }
        }
        pub fn failed(started: f64) -> ContentResult {
            ContentResult {
                trace: None,
                ok: false,
                engine: "cloudflare".into(),
                down_mbps: None,
                up_mbps: None,
                bytes: 0,
                started,
                ended: started + 30.0,
                first_request: None,
                failure: Some("down:http-429".into()),
            }
        }
        pub fn count(&self) -> usize {
            self.started.borrow().len()
        }
    }

    impl ContentRunner for FakeContent {
        fn start(&self, sizes: Sizes) -> ContentTicket {
            self.started.borrow_mut().push(sizes);
            if self.hold_next.replace(false) {
                let (tx, rx) = std::sync::mpsc::channel();
                let phase: std::sync::Arc<std::sync::atomic::AtomicU8> = Default::default();
                *self.held.borrow_mut() = Some((tx, phase.clone()));
                return ContentTicket { rx, phase };
            }
            let now = self.clock.now();
            let r = self
                .results
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| FakeContent::ok(200.0, 40.0, now));
            ContentTicket::ready(r)
        }
        fn reach(&self) -> ReachTicket {
            self.reach_checks.set(self.reach_checks.get() + 1);
            ReachTicket::ready(self.reach.borrow().clone())
        }
        fn lookup_check(&self, zone: String) -> LookupCheckTicket {
            self.lookup_zones.borrow_mut().push(zone);
            LookupCheckTicket::ready(self.lookup.borrow().clone())
        }
    }

    /// Scripted capacity runs: each `start` records its plans and its stop
    /// flag, and answers every part at once as a run that went well, all
    /// stamped with the same start (the loop spaces their records), unless
    /// `hold_next` keeps the run open for the test to answer.
    pub struct FakeCapacity {
        pub started: RefCell<Vec<Vec<CapacityPlan>>>,
        pub stops: RefCell<Vec<Arc<AtomicBool>>>,
        pub clock: Rc<FakeClock>,
        pub hold_next: Cell<bool>,
        pub held: RefCell<Option<std::sync::mpsc::Sender<CapacityPart>>>,
        /// How many parts the loop has let go in the held run.
        pub held_gone: RefCell<Option<Rc<Cell<usize>>>>,
    }

    impl FakeCapacity {
        pub fn new(clock: Rc<FakeClock>) -> Rc<FakeCapacity> {
            Rc::new(FakeCapacity {
                started: RefCell::new(Vec::new()),
                stops: RefCell::new(Vec::new()),
                clock,
                hold_next: Cell::new(false),
                held: RefCell::new(None),
                held_gone: RefCell::new(None),
            })
        }
        pub fn count(&self) -> usize {
            self.started.borrow().len()
        }
        /// A part that went well: 70 Mbps a connection, 48 MB carried and
        /// 49 MB on the wire, within its allowance as a part always is.
        pub fn ok(plan: &CapacityPlan) -> CapacityResult {
            CapacityResult {
                direction: plan.direction,
                streams: plan.streams,
                seconds: plan.seconds,
                mbps: Some(70.0 * f64::from(plan.streams)),
                bytes: 48_000_000,
                wire_bytes: 49_000_000,
                retrans_pct: Some(0.14),
                rtt_ms: Some(4.8),
                ooo_pct: None,
                failure: None,
            }
        }
    }

    impl CapacityRunner for FakeCapacity {
        fn start(&self, plans: Vec<CapacityPlan>, stop: Arc<AtomicBool>) -> CapacityTicket {
            self.started.borrow_mut().push(plans.clone());
            self.stops.borrow_mut().push(stop);
            if self.hold_next.replace(false) {
                let (tx, gone, ticket) = CapacityTicket::pending();
                *self.held.borrow_mut() = Some(tx);
                *self.held_gone.borrow_mut() = Some(gone);
                return ticket;
            }
            let started = self.clock.now();
            CapacityTicket::ready(
                plans
                    .iter()
                    .map(|p| CapacityPart {
                        started,
                        result: FakeCapacity::ok(p),
                    })
                    .collect(),
            )
        }
    }

    /// Scripted traces: each `start` records its jobs and its stop flag
    /// and answers every job at once with `path` (four hops, reached),
    /// stamped at the clock's now, unless `hold_next` keeps it open.
    pub struct FakeTrace {
        pub started: RefCell<Vec<Vec<crate::modules::trace::TraceJob>>>,
        pub stops: RefCell<Vec<Arc<AtomicBool>>>,
        pub clock: Rc<FakeClock>,
        pub path: RefCell<hopsense_core::pathtrace::TraceResult>,
        pub hold_next: Cell<bool>,
        pub held: RefCell<Option<std::sync::mpsc::Sender<crate::modules::trace::TracePart>>>,
    }

    impl FakeTrace {
        pub fn new(clock: Rc<FakeClock>) -> Rc<FakeTrace> {
            Rc::new(FakeTrace {
                started: RefCell::new(Vec::new()),
                stops: RefCell::new(Vec::new()),
                clock,
                path: RefCell::new(FakeTrace::path("198.51.100.2")),
                hold_next: Cell::new(false),
                held: RefCell::new(None),
            })
        }
        pub fn count(&self) -> usize {
            self.started.borrow().len()
        }
        /// Four hops to the anchor, the third at `third`.
        pub fn path(third: &str) -> hopsense_core::pathtrace::TraceResult {
            let hop = |ttl: u8, addr: &str| hopsense_core::wire::TraceHop {
                ttl,
                addr: Some(addr.into()),
                ms: Some(f64::from(ttl)),
                others: vec![],
            };
            hopsense_core::pathtrace::TraceResult {
                hops: vec![
                    hop(1, "203.0.113.1"),
                    hop(2, "203.0.113.2"),
                    hop(3, third),
                    hop(4, "1.1.1.1"),
                ],
                reached: true,
                failure: None,
            }
        }
    }

    impl TraceRunner for FakeTrace {
        fn start(
            &self,
            jobs: Vec<crate::modules::trace::TraceJob>,
            stop: Arc<AtomicBool>,
        ) -> TraceTicket {
            self.started.borrow_mut().push(jobs.clone());
            self.stops.borrow_mut().push(stop);
            if self.hold_next.replace(false) {
                let (tx, ticket) = TraceTicket::pending();
                *self.held.borrow_mut() = Some(tx);
                return ticket;
            }
            let now = self.clock.now();
            TraceTicket::ready(
                jobs.into_iter()
                    .map(|j| crate::modules::trace::TracePart {
                        target: j.target,
                        dest: j.dest,
                        started: now,
                        result: self.path.borrow().clone(),
                    })
                    .collect(),
            )
        }
    }

    #[derive(Clone, Debug, PartialEq)]
    pub struct Spawn {
        pub key: String,
        pub kind: Kind,
        pub target: String,
        pub interval_s: f64,
        /// The interface a pinned echo was pinned to.
        pub pin: Option<String>,
    }

    /// Records every spawn and keeps the series it was handed, so a test can
    /// feed scripted samples per instrument at the fake clock's time.
    pub struct FakeProber {
        pub spawned: RefCell<Vec<Spawn>>,
        series: RefCell<HashMap<String, SharedSeries>>,
        loaded: RefCell<HashMap<String, Arc<AtomicBool>>>,
        phases: RefCell<HashMap<String, PhaseSeries>>,
        /// The server trail of each DNS instrument (2026-12-10), so a test
        /// can say which server a sample asked.
        trails: RefCell<HashMap<String, SharedTrail>>,
        /// Keys whose losses are charged late, and how late: a real ICMP
        /// probe records an unanswered ping only when its grace period runs
        /// out, stamped when it was sent (`probe::Pending::expire`).
        late_losses: RefCell<HashMap<String, f64>>,
        /// Losses waiting for their grace period: `(key, sent, due)`.
        overdue: RefCell<Vec<(String, f64, f64)>>,
        /// Whether this machine has the paired probe. Off by default, so a
        /// test that does not ask keeps the subtracted far leg it was
        /// written against; `with_pairs` turns it on.
        pairs: std::cell::Cell<bool>,
        /// Whether a pinned echo can be had (Linux and macOS); `no_pins`
        /// makes this machine refuse every pin, as Windows does.
        pins: std::cell::Cell<bool>,
    }

    impl FakeProber {
        pub fn new() -> Rc<FakeProber> {
            Rc::new(FakeProber {
                spawned: RefCell::new(Vec::new()),
                series: RefCell::new(HashMap::new()),
                loaded: RefCell::new(HashMap::new()),
                phases: RefCell::new(HashMap::new()),
                trails: RefCell::new(HashMap::new()),
                late_losses: RefCell::new(HashMap::new()),
                overdue: RefCell::new(Vec::new()),
                pairs: std::cell::Cell::new(false),
                pins: std::cell::Cell::new(true),
            })
        }
        /// The server trail the newest spawn of the DNS instrument `key` was
        /// handed.
        pub fn trail(&self, key: &str) -> Option<SharedTrail> {
            self.trails.borrow().get(key).cloned()
        }
        /// From now on every pinned spawn is refused, as on Windows.
        pub fn no_pins(&self) {
            self.pins.set(false);
        }
        fn pin_refused(&self, pin: Option<&Pin>) -> io::Result<()> {
            if pin.is_some() && !self.pins.get() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "pinning an echo to an interface is not built for this platform",
                ));
            }
            Ok(())
        }
        /// From now on this machine has the paired probe; its series is fed
        /// under the key `pair` like any other.
        pub fn with_pairs(&self) {
            self.pairs.set(true);
        }
        /// From now on a loss fed for `key` lands in its series only once
        /// `grace_s` has passed on the feed clock, stamped when it was fed —
        /// the ICMP probe's real shape, behind replies that came after it.
        pub fn late_losses(&self, key: &str, grace_s: f64) {
            self.late_losses.borrow_mut().insert(key.into(), grace_s);
        }
        /// One completed request's phases for the `http` instrument `key`.
        pub fn feed_phases(&self, key: &str, t: f64, connect: f64, tls: f64, wait: f64) {
            if let Some(p) = self.phases.borrow().get(key) {
                for (s, v) in [(&p.connect, connect), (&p.tls, tls), (&p.wait, wait)] {
                    s.lock().unwrap().add(t, Some(v), false);
                }
            }
        }
        /// One sample for the instrument `key`, tagged with the load flag
        /// the daemon set, exactly as a real probe would.
        pub fn feed(&self, key: &str, t: f64, rtt: Option<f64>) {
            let late = rtt.is_none() && self.late_losses.borrow().contains_key(key);
            if late {
                let grace = self.late_losses.borrow()[key];
                self.overdue.borrow_mut().push((key.into(), t, t + grace));
            } else {
                self.add(key, t, rtt);
            }
            // Then whatever has come due lands behind it, stamped when it
            // was sent: the reply that just arrived sits in front of an
            // older loss, which is the order the real probe produces.
            let due: Vec<(String, f64)> = {
                let mut overdue = self.overdue.borrow_mut();
                let (now_due, later): (Vec<_>, Vec<_>) = overdue
                    .drain(..)
                    .partition(|(k, _, at)| k == key && *at <= t);
                *overdue = later;
                now_due.into_iter().map(|(k, sent, _)| (k, sent)).collect()
            };
            for (k, sent) in due {
                self.add(&k, sent, None);
            }
        }
        fn add(&self, key: &str, t: f64, rtt: Option<f64>) {
            let loaded = self
                .loaded
                .borrow()
                .get(key)
                .map(|l| l.load(Ordering::Relaxed))
                .unwrap_or(false);
            if let Some(s) = self.series.borrow().get(key) {
                s.lock().unwrap().add(t, rtt, loaded);
            }
        }
        pub fn keys(&self) -> Vec<String> {
            let mut k: Vec<String> = self.series.borrow().keys().cloned().collect();
            k.sort();
            k
        }
        pub fn spawn_count(&self) -> usize {
            self.spawned.borrow().len()
        }
        fn register(
            &self,
            key: &str,
            kind: Kind,
            target: &str,
            series: SharedSeries,
            interval_s: f64,
            loaded: Arc<AtomicBool>,
        ) -> ProbeHandle {
            self.spawned.borrow_mut().push(Spawn {
                key: key.into(),
                kind,
                target: target.into(),
                interval_s,
                pin: None,
            });
            self.series.borrow_mut().insert(key.into(), series.clone());
            self.loaded.borrow_mut().insert(key.into(), loaded.clone());
            ProbeHandle::detached(
                key,
                kind,
                target,
                ProbeControl::new(series, interval_s, loaded),
            )
        }
    }

    impl Prober for FakeProber {
        fn spawn_pair(
            &self,
            key: &str,
            router: IpAddr,
            anchor: IpAddr,
            router_pin: Option<&Pin>,
            series: SharedSeries,
            _silent: SharedSeries,
            interval_s: f64,
            loaded: Arc<AtomicBool>,
        ) -> io::Result<ProbeHandle> {
            if !self.pairs.get() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "no paired probe",
                ));
            }
            self.pin_refused(router_pin)?;
            let h = self.register(
                key,
                Kind::Icmp,
                &format!("{router} + {anchor}"),
                series,
                interval_s,
                loaded,
            );
            self.spawned.borrow_mut().last_mut().unwrap().pin = router_pin.map(|p| p.iface.clone());
            Ok(h)
        }
        fn spawn_icmp(
            &self,
            key: &str,
            target: IpAddr,
            pin: Option<&Pin>,
            series: SharedSeries,
            interval_s: f64,
            loaded: Arc<AtomicBool>,
        ) -> io::Result<ProbeHandle> {
            self.pin_refused(pin)?;
            let h = self.register(
                key,
                Kind::Icmp,
                &target.to_string(),
                series,
                interval_s,
                loaded,
            );
            self.spawned.borrow_mut().last_mut().unwrap().pin = pin.map(|p| p.iface.clone());
            Ok(h)
        }
        fn spawn_tcp(
            &self,
            key: &str,
            target: &str,
            port: u16,
            series: SharedSeries,
            interval_s: f64,
            loaded: Arc<AtomicBool>,
        ) -> ProbeHandle {
            self.register(
                key,
                Kind::Tcp,
                &format!("{target}:{port}"),
                series,
                interval_s,
                loaded,
            )
        }
        fn spawn_quic(
            &self,
            key: &str,
            target: &QuicTarget,
            series: SharedSeries,
            interval_s: f64,
            loaded: Arc<AtomicBool>,
        ) -> io::Result<ProbeHandle> {
            Ok(self.register(
                key,
                Kind::Quic,
                &format!("{} sni={}", target.addr(), target.sni),
                series,
                interval_s,
                loaded,
            ))
        }
        fn spawn_dns(
            &self,
            key: &str,
            zone: &str,
            series: SharedSeries,
            loaded: Arc<AtomicBool>,
            trail: SharedTrail,
        ) -> io::Result<ProbeHandle> {
            self.trails.borrow_mut().insert(key.into(), trail);
            Ok(self.register(
                key,
                Kind::Dns,
                zone,
                series,
                hopsense_core::probe::dns::DNS_PROBE_INTERVAL_S,
                loaded,
            ))
        }
        fn spawn_http(
            &self,
            key: &str,
            target: &HttpTarget,
            series: SharedSeries,
            phases: PhaseSeries,
            loaded: Arc<AtomicBool>,
        ) -> io::Result<ProbeHandle> {
            self.phases.borrow_mut().insert(key.into(), phases);
            Ok(self.register(
                key,
                Kind::Http,
                &format!("{}{} via {}", target.host, target.path, target.addr()),
                series,
                hopsense_core::probe::http::HTTP_PROBE_INTERVAL_S,
                loaded,
            ))
        }
        fn spawn_dns_common(
            &self,
            key: &str,
            series: SharedSeries,
            loaded: Arc<AtomicBool>,
            trail: SharedTrail,
        ) -> io::Result<ProbeHandle> {
            self.trails.borrow_mut().insert(key.into(), trail);
            Ok(self.register(
                key,
                Kind::DnsCommon,
                "the system's resolvers",
                series,
                hopsense_core::probe::dns_common::DNS_COMMON_INTERVAL_S,
                loaded,
            ))
        }
    }

    /// Records every request; answers from a script, then "accepted all".
    ///
    /// `Sync`, because the trait is: the real sink is called on the upload
    /// worker. In these tests it is called by [`FakeUpload`], and it charges
    /// a call made OUTSIDE that worker context — that is, on the measurement
    /// thread — its wall time to the fake clock (`hang`). That is how a loop
    /// test tells an upload on its own thread from an upload inline: the
    /// former costs the loop nothing, the latter costs it the hang.
    pub struct FakeSink {
        requests: Mutex<Vec<IngestRequest>>,
        responses: Mutex<VecDeque<Result<IngestResponse, WireError>>>,
        version_calls: AtomicUsize,
        version_answer: Mutex<Option<AgentVersion>>,
        /// Every `leave` call's device id, and what the next one answers.
        leave_calls: Mutex<Vec<String>>,
        leave_answers: Mutex<VecDeque<Result<LeaveResponse, WireError>>>,
        /// Wall seconds a call costs whoever waits for it.
        hang_s: Mutex<f64>,
        clock: Rc<FakeClock>,
    }

    // `Rc<FakeClock>` is not `Send`, and `Sink: Send + Sync` — but nothing
    // here ever leaves the test's thread: the fake runner answers on the
    // caller's thread. The assertion of that is `FakeUpload`, which spawns
    // nothing.
    unsafe impl Send for FakeSink {}
    unsafe impl Sync for FakeSink {}

    thread_local! {
        /// Set while [`FakeUpload`] is making a call on the loop's behalf.
        static IN_WORKER: Cell<bool> = const { Cell::new(false) };
    }

    impl FakeSink {
        pub fn new(clock: Rc<FakeClock>) -> Arc<FakeSink> {
            Arc::new(FakeSink {
                requests: Mutex::new(Vec::new()),
                responses: Mutex::new(VecDeque::new()),
                version_calls: AtomicUsize::new(0),
                version_answer: Mutex::new(None),
                leave_calls: Mutex::new(Vec::new()),
                leave_answers: Mutex::new(VecDeque::new()),
                hang_s: Mutex::new(0.0),
                clock,
            })
        }
        pub fn push(&self, r: Result<IngestResponse, WireError>) {
            self.responses.lock().unwrap().push_back(r);
        }
        pub fn accepted(n: usize) -> IngestResponse {
            IngestResponse {
                protocol_version: 1,
                accepted: n,
                duplicates: 0,
                rejected: vec![],
                probe_config: None,
                agent: None,
                install: None,
                sink_url: None,
                dashboard_link: None,
                now_on: None,
                badge: None,
            }
        }
        pub fn calls(&self) -> usize {
            self.requests.lock().unwrap().len()
        }
        pub fn requests(&self) -> Vec<IngestRequest> {
            self.requests.lock().unwrap().clone()
        }
        pub fn version_calls(&self) -> usize {
            self.version_calls.load(Ordering::Relaxed)
        }
        pub fn set_version_answer(&self, a: Option<AgentVersion>) {
            *self.version_answer.lock().unwrap() = a;
        }
        /// What the next `leave` answers; `{"left": true}` when none is
        /// scripted.
        pub fn push_leave_answer(&self, a: Result<LeaveResponse, WireError>) {
            self.leave_answers.lock().unwrap().push_back(a);
        }
        pub fn leave_calls(&self) -> Vec<String> {
            self.leave_calls.lock().unwrap().clone()
        }
        /// A sink that accepts the connection and then says nothing for
        /// `seconds`: the shape that once stalled agents on a live sink.
        pub fn hang(&self, seconds: f64) {
            *self.hang_s.lock().unwrap() = seconds;
        }
        fn charge_the_caller(&self) {
            let hang = *self.hang_s.lock().unwrap();
            if hang > 0.0 && !IN_WORKER.with(|w| w.get()) {
                self.clock.advance(hang);
            }
        }
    }

    impl Sink for FakeSink {
        fn ingest(
            &self,
            _identity: &Identity,
            req: &IngestRequest,
        ) -> Result<IngestResponse, WireError> {
            self.charge_the_caller();
            self.requests.lock().unwrap().push(req.clone());
            let scripted = self.responses.lock().unwrap().pop_front();
            match scripted {
                Some(r) => r,
                None => Ok(FakeSink::accepted(req.lines.len())),
            }
        }
        fn version(&self) -> Result<AgentVersion, WireError> {
            self.charge_the_caller();
            self.version_calls.fetch_add(1, Ordering::Relaxed);
            match self.version_answer.lock().unwrap().clone() {
                Some(v) => Ok(v),
                None => Err(WireError::Server {
                    status: 404,
                    body: "no_release".into(),
                }),
            }
        }
        fn leave(&self, _identity: &Identity, device_id: &str) -> Result<LeaveResponse, WireError> {
            self.charge_the_caller();
            self.leave_calls.lock().unwrap().push(device_id.into());
            let scripted = self.leave_answers.lock().unwrap().pop_front();
            scripted.unwrap_or(Ok(LeaveResponse { left: true }))
        }
    }

    /// The brand's update feed in a test: a scripted answer, and every
    /// call counted, so a test can show it was asked, or never.
    pub struct FakeFeed {
        origin: String,
        calls: AtomicUsize,
        /// The answer; an error is a network failure with these words.
        answer: Mutex<Result<AgentVersion, String>>,
    }

    impl FakeFeed {
        pub fn new(origin: &str) -> Arc<FakeFeed> {
            Arc::new(FakeFeed {
                origin: origin.into(),
                calls: AtomicUsize::new(0),
                answer: Mutex::new(Ok(AgentVersion {
                    latest: "0.0.0".into(),
                    download_url: None,
                    sha256: None,
                    notes_url: None,
                    min_supported: None,
                })),
            })
        }
        pub fn offer(&self, latest: &str) {
            self.answer(Ok(AgentVersion {
                latest: latest.into(),
                download_url: None,
                sha256: None,
                notes_url: None,
                min_supported: None,
            }));
        }
        pub fn answer(&self, a: Result<AgentVersion, String>) {
            *self.answer.lock().unwrap() = a;
        }
        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }

    impl UpdateFeed for FakeFeed {
        fn origin(&self) -> &str {
            &self.origin
        }
        fn latest(&self) -> Result<AgentVersion, WireError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.answer
                .lock()
                .unwrap()
                .clone()
                .map_err(WireError::Network)
        }
    }

    enum Job {
        Ingest {
            sink: Arc<dyn Sink>,
            // Boxed: the identity is the big variant and clippy is right
            // that a queue of these should not carry it inline.
            identity: Box<Identity>,
            req: IngestRequest,
            tx: std::sync::mpsc::Sender<Result<IngestResponse, WireError>>,
        },
        Version {
            sink: Arc<dyn Sink>,
            tx: std::sync::mpsc::Sender<Result<AgentVersion, WireError>>,
        },
        Feed {
            feed: Arc<dyn UpdateFeed>,
            tx: std::sync::mpsc::Sender<Result<AgentVersion, WireError>>,
        },
        Leave {
            sink: Arc<dyn Sink>,
            identity: Box<Identity>,
            device_id: String,
            tx: std::sync::mpsc::Sender<Result<LeaveResponse, WireError>>,
        },
        Enrol {
            answer: Box<dyn FnOnce() -> EnrolAnswer>,
            tx: std::sync::mpsc::Sender<EnrolAnswer>,
        },
        Pair {
            answer: Result<hopsense_core::wire::PairAnswer, WireError>,
            tx: std::sync::mpsc::Sender<Result<hopsense_core::wire::PairAnswer, WireError>>,
        },
    }

    type EnrolAnswer = Result<crate::enrol::Enrolled, crate::enrol::Failure>;

    /// What the fake does when asked to enrol: the state folder, the sink and
    /// the code it was given, and the answer.
    pub type FakeEnrol = Rc<dyn Fn(&std::path::Path, &str, &str) -> EnrolAnswer>;

    /// The runner the loop tests use. Immediate by default: the sink is
    /// asked at `start` and the ticket is ready, so a test that ticks once
    /// sees the upload's effect at once, as the loop tests always have.
    /// `defer` makes it behave like the thread it stands in for: the call
    /// is recorded and stays pending until the test runs it, which is how a
    /// test holds a sink call open for thirty seconds of fake time while
    /// the loop keeps ticking. Nothing here spawns a thread.
    pub struct FakeUpload {
        deferred: Cell<bool>,
        pending: RefCell<VecDeque<Job>>,
        /// How an enrolment is answered; unreachable until a test says.
        pub enrolment: RefCell<Option<FakeEnrol>>,
        /// Every enrolment asked for, as (sink, code).
        pub enrolled: RefCell<Vec<(String, String)>>,
        /// How each pairing question is answered, in turn; `waiting` once
        /// they run out.
        pub pairing: RefCell<VecDeque<Result<hopsense_core::wire::PairAnswer, WireError>>>,
        /// Every pairing question asked, as (service, secret).
        pub paired: RefCell<Vec<(String, String)>>,
    }

    impl FakeUpload {
        pub fn new() -> Rc<FakeUpload> {
            Rc::new(FakeUpload {
                deferred: Cell::new(false),
                pending: RefCell::new(VecDeque::new()),
                enrolment: RefCell::new(None),
                enrolled: RefCell::new(Vec::new()),
                pairing: RefCell::new(VecDeque::new()),
                paired: RefCell::new(Vec::new()),
            })
        }
        /// From now on, calls stay open until `run_pending`.
        pub fn defer(&self) {
            self.deferred.set(true);
        }
        /// Back to answering at once; calls already pending stay pending.
        pub fn resume(&self) {
            self.deferred.set(false);
        }
        pub fn pending(&self) -> usize {
            self.pending.borrow().len()
        }
        fn run(job: Job) {
            IN_WORKER.with(|w| w.set(true));
            match job {
                Job::Ingest {
                    sink,
                    identity,
                    req,
                    tx,
                } => {
                    let _ = tx.send(sink.ingest(&identity, &req));
                }
                Job::Version { sink, tx } => {
                    let _ = tx.send(sink.version());
                }
                Job::Feed { feed, tx } => {
                    let _ = tx.send(feed.latest());
                }
                Job::Leave {
                    sink,
                    identity,
                    device_id,
                    tx,
                } => {
                    let _ = tx.send(sink.leave(&identity, &device_id));
                }
                Job::Enrol { answer, tx } => {
                    let _ = tx.send(answer());
                }
                Job::Pair { answer, tx } => {
                    let _ = tx.send(answer);
                }
            }
            IN_WORKER.with(|w| w.set(false));
        }
        /// Make the oldest pending call and deliver its answer; `false` if
        /// there was none.
        pub fn run_pending(&self) -> bool {
            let job = self.pending.borrow_mut().pop_front();
            match job {
                Some(job) => {
                    FakeUpload::run(job);
                    true
                }
                None => false,
            }
        }
        fn dispatch(&self, job: Job) {
            if self.deferred.get() {
                self.pending.borrow_mut().push_back(job);
            } else {
                FakeUpload::run(job);
            }
        }
    }

    impl UploadRunner for FakeUpload {
        fn ingest(
            &self,
            sink: Arc<dyn Sink>,
            identity: Identity,
            req: IngestRequest,
        ) -> UploadTicket {
            let (tx, rx) = std::sync::mpsc::channel();
            self.dispatch(Job::Ingest {
                sink,
                identity: Box::new(identity),
                req,
                tx,
            });
            UploadTicket { rx }
        }
        fn version(&self, sink: Arc<dyn Sink>) -> VersionTicket {
            let (tx, rx) = std::sync::mpsc::channel();
            self.dispatch(Job::Version { sink, tx });
            VersionTicket { rx }
        }
        fn feed(&self, feed: Arc<dyn UpdateFeed>) -> VersionTicket {
            let (tx, rx) = std::sync::mpsc::channel();
            self.dispatch(Job::Feed { feed, tx });
            VersionTicket { rx }
        }
        fn leave(&self, sink: Arc<dyn Sink>, identity: Identity, device_id: String) -> LeaveTicket {
            let (tx, rx) = std::sync::mpsc::channel();
            self.dispatch(Job::Leave {
                sink,
                identity: Box::new(identity),
                device_id,
                tx,
            });
            LeaveTicket { rx }
        }
        fn enrol(&self, state_dir: std::path::PathBuf, sink: String, code: String) -> EnrolTicket {
            let (tx, rx) = std::sync::mpsc::channel();
            self.enrolled
                .borrow_mut()
                .push((sink.clone(), code.clone()));
            let with = self.enrolment.borrow().clone();
            let answer: Box<dyn FnOnce() -> EnrolAnswer> = Box::new(move || match with {
                Some(with) => with(&state_dir, &sink, &code),
                None => Err(crate::enrol::Failure::Unreachable {
                    host: crate::enrol::host_of(&sink),
                    why: "no fake sink".into(),
                }),
            });
            self.dispatch(Job::Enrol { answer, tx });
            EnrolTicket { rx }
        }
        fn pair(&self, service: String, secret: String) -> PairTicket {
            let (tx, rx) = std::sync::mpsc::channel();
            self.paired.borrow_mut().push((service, secret));
            let answer = self
                .pairing
                .borrow_mut()
                .pop_front()
                .unwrap_or(Ok(hopsense_core::wire::PairAnswer::Waiting));
            self.dispatch(Job::Pair { answer, tx });
            PairTicket { rx }
        }
    }
}

#[cfg(test)]
mod async_slot_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn blocking_reader_never_stalls_the_loop_thread_and_coalesces() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_w = calls.clone();
        let slot = AsyncSlot::new("test-coalesce", false, move |req: u32| {
            let n = calls_w.fetch_add(1, Ordering::SeqCst);
            let _ = entered_tx.send(req);
            if n == 0 {
                let _ = release_rx.recv_timeout(Duration::from_secs(2));
            }
            req * 10
        });

        let started = Instant::now();
        assert_eq!(slot.poll(&"wlan0", 1), None);
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(1)), Ok(1));
        // Ten more polls while the first read is blocked return immediately
        // and collapse to the single newest pending request (11).
        for req in 2..=11 {
            assert_eq!(slot.poll(&"wlan0", req), None);
        }
        // A poll that blocked would wait for the release, two seconds
        // out; the bound leaves a loaded runner's thread start its room.
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "poll blocked: {:?}",
            started.elapsed()
        );

        release_tx.send(()).unwrap();
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(1)), Ok(11));
        // Wait briefly for the worker to publish 110.
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut got = None;
        while Instant::now() < deadline {
            if let Ok(g) = slot.inner.state.lock() {
                if let Some((_, v)) = g.latest {
                    if v == 110 {
                        got = Some(v);
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(got, Some(110));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "only first + coalesced last ran"
        );
    }

    #[test]
    fn route_change_discards_in_flight_reading_from_previous_route() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let slot = AsyncSlot::new("test-route", false, move |iface: &'static str| {
            let _ = entered_tx.send(iface);
            if iface == "wlan0" {
                let _ = release_rx.recv_timeout(Duration::from_secs(2));
                return "old-link";
            }
            "new-link"
        });

        assert_eq!(slot.poll(&"wlan0", "wlan0"), None);
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(1)), Ok("wlan0"));
        // Switch routes while wlan0's read is still in flight.
        assert_eq!(slot.poll(&"wlan1", "wlan1"), None);
        release_tx.send(()).unwrap();
        assert_eq!(entered_rx.recv_timeout(Duration::from_secs(1)), Ok("wlan1"));

        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Ok(g) = slot.inner.state.lock() {
                if let Some((k, v)) = g.latest {
                    assert_eq!(k, "wlan1", "stale wlan0 reading must never publish");
                    assert_eq!(v, "new-link");
                    break;
                }
            }
            assert!(Instant::now() < deadline, "timed out waiting for wlan1");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn consume_slot_delivers_each_air_report_only_once() {
        let (done_tx, done_rx) = mpsc::channel();
        let (gate_tx, gate_rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_w = calls.clone();
        let slot = AsyncSlot::new("test-air", true, move |seq: u32| {
            let n = calls_w.fetch_add(1, Ordering::SeqCst);
            if n > 0 {
                let _ = gate_rx.recv_timeout(Duration::from_secs(2));
            }
            let _ = done_tx.send(seq);
            seq
        });

        assert_eq!(slot.poll(&"wlan0", 1), None);
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(1)), Ok(1));
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut first = None;
        while Instant::now() < deadline {
            if slot.inner.state.lock().unwrap().latest.is_some() {
                first = slot.poll(&"wlan0", 2);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(first, Some(1));
        // Second call while seq=2 is blocked must return None, not repeat 1.
        assert_eq!(slot.poll(&"wlan0", 3), None);
        let _ = gate_tx.send(());
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_link_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn real_net_link_reads_return_without_blocking_the_caller() {
        let route = Route {
            iface: "wlan0".into(),
            iface_index: 0,
            iface_id: "wlan0".into(),
            kind: platform::IfaceKind::Wifi,
            gateway: None,
        };
        let net = RealNet;
        let t0 = Instant::now();
        let _ = net.wifi_link(&route);
        let wifi_dt = t0.elapsed();
        assert!(
            wifi_dt < Duration::from_millis(100),
            "RealNet::wifi_link blocked the caller for {wifi_dt:?}"
        );
        let t1 = Instant::now();
        let _ = net.air_report(&route, None);
        let air_dt = t1.elapsed();
        assert!(
            air_dt < Duration::from_millis(100),
            "RealNet::air_report blocked the caller for {air_dt:?}"
        );
        let t2 = Instant::now();
        let _ = net.metered(&route);
        let met_dt = t2.elapsed();
        assert!(
            met_dt < Duration::from_millis(100),
            "RealNet::metered blocked the caller for {met_dt:?}"
        );
    }
}
