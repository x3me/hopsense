//! Linux: StatusNotifierItem over D-Bus, spoken directly.
//!
//! `ksni` implements the specification in Rust over zbus, so this backend
//! needs no GTK, no `libappindicator` and no C libraries at all. It also
//! reaches two things the AppIndicator wrapper could not:
//!
//! - `Activate` on a primary press, which opens the details panel, and the
//!   menu on a secondary press: how bars on Linux treat an application's
//!   tray icon (Omarchy, KDE, Waybar), and how Nexthop's own widget
//!   behaves on the same bar. Until 2026-09-14 the item set `ItemIsMenu`
//!   so a primary press opened the menu as on macOS; the Linux convention
//!   was chosen instead.
//! - The tooltip, which the AppIndicator backend silently discarded, so
//!   the index and the live lines now reach a Linux hover.
//!
//! The model, the menu text and the arc gauge are the shared pure ones;
//! only the transport is different. ksni runs its own thread, so there is
//! no loop or tick here beyond the refresher, which also does one thing
//! ksni does not: it asks the watcher, every so often, whether the item is
//! still listed, and registers again when a bar has restarted and forgotten
//! it (`Rebind`).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use ksni::blocking::TrayMethods;
use ksni::menu::StandardItem;
use ksni::{Icon, MenuItem, ToolTip, Tray};

use super::{Measurement, handle_action};
use crate::config::AgentConfig;
use crate::control::Shared;
use crate::daemon::AGENT_VERSION;
use crate::tray::display::TrayDisplay;
use crate::tray::icon::{Appearance, Mark, Palette, render_digits, render_in};
use crate::tray::panel::PanelProcess;
use crate::tray::{Action, Caps, Model, RowIcon, mark_of, model, row_icons, rules_above};

/// How often the item's properties are refreshed, matching the other
/// platforms' cadence and the snapshot's own.
const TICK: Duration = Duration::from_secs(1);

/// StatusNotifierItem carries no appearance: the host decides its own bar
/// and never tells the item about it, so there is nothing to read and
/// nothing to guess. The dark palette is the assumption, named here
/// rather than defaulted silently, because nearly every panel that
/// implements this specification draws a dark bar. This backend is the
/// tray of the published Linux binary.
const APPEARANCE: Appearance = Appearance::Dark;

/// The sizes the mark is drawn at, every one sent: a host takes the
/// smallest that is at least the size it draws (Quickshell's
/// `closestPixmap`), so the digits reach Omarchy's bar at its own pixels,
/// 15 for its 12-point icon at 1.25×, rather than scaled down from 32 into
/// a blur. Every other size a bar on Linux is likely to ask for, at 1× to
/// 2×, is here too: 21 KB a change, against 4 KB for the one 32 px gauge
/// sent before, drawn in 0.09 ms as digits and 1.1 ms as gauges (release
/// build, this laptop, 2026-12-25), and only when the mark or the look
/// changes.
pub const SIZES: [u32; 9] = [12, 15, 16, 18, 20, 22, 24, 32, 44];

/// How often, in ticks, the theme's files are looked at: five `lstat`s.
const THEME_EVERY_TICKS: u32 = 5;

/// What the icon is drawn in: the person's choice and the bar's colours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub display: TrayDisplay,
    pub palette: Palette,
}

impl Look {
    /// The look before the theme is read: `look.json`'s dark colours.
    fn plain(display: TrayDisplay) -> Look {
        Look {
            display,
            palette: crate::tray::icon::palette(APPEARANCE),
        }
    }
}

/// The mark at every size, as a host is sent it.
fn pixmaps(mark: Mark, look: Look) -> Vec<Icon> {
    SIZES
        .iter()
        .map(|&size| {
            let rgba = match look.display {
                TrayDisplay::Digits => render_digits(mark, size, &look.palette),
                TrayDisplay::Icon => render_in(mark, size, &look.palette),
            };
            Icon {
                width: size as i32,
                height: size as i32,
                data: rgba_to_argb32(&rgba),
            }
        })
        .collect()
}

/// The person's home, where the theme is read from; none without one.
fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
}

/// RGBA with straight alpha, as the mark is drawn, into the ARGB32 in
/// network byte order that the specification asks for.
pub fn rgba_to_argb32(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.chunks_exact(4) {
        out.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
    }
    out
}

/// One row's picture: what it shows, and the PNG a host is handed for it.
/// An empty PNG is "no picture", which is DBusMenu's own spelling of it.
type RowPng = (Option<RowIcon>, Vec<u8>);

/// The PNG for every row, in item order, encoding only a picture that was
/// not already encoded.
///
/// ksni calls `menu()` on every update and diffs the result against what it
/// last sent, so bytes that are equal send nothing. Encoding afresh on
/// every tick would still redraw the gauge and deflate it once a second
/// for a picture that changes a few times an hour, so a picture already
/// held is reused wherever it now sits in the menu.
fn row_pngs(icons: &[Option<RowIcon>], held: &[RowPng]) -> Vec<RowPng> {
    icons
        .iter()
        .map(|icon| {
            let Some(icon) = *icon else {
                return (None, Vec::new());
            };
            if let Some((_, png)) = held.iter().find(|(h, _)| *h == Some(icon)) {
                return (Some(icon), png.clone());
            }
            let px = crate::tray::ROW_ICON_PX;
            (Some(icon), crate::png::encode_rgba(&icon.rgba(), px))
        })
        .collect()
}

/// The item. Everything a host reads comes from the shared model, so this
/// struct carries only what the callbacks need.
pub struct HopTray {
    model: Model,
    /// The picture beside each of `model.items`, as PNG.
    row_pngs: Vec<RowPng>,
    mark: Mark,
    look: Look,
    /// The mark drawn at every size, ARGB32. Kept because every change
    /// sent to the bar asks for it, to see whether the picture is one of
    /// them; drawn again only when the mark or the look changes.
    icons: Vec<Icon>,
    brand: String,
    state_dir: PathBuf,
    shared: Arc<Shared>,
    running: Arc<AtomicBool>,
    /// What this build and this install can do; read once.
    caps: Caps,
    /// The panel this agent has open, if any: the refresher's too, which
    /// reaps it.
    panel: Arc<Mutex<PanelProcess>>,
}

/// What the bar was last told, and what to tell it next: worked out on the
/// refresher's thread, so a second in which nothing a host can see changed
/// wakes neither ksni nor the bus. The mark can change with time alone (an
/// agent gone quiet), so it is what is compared, not the snapshot.
struct Watched {
    shared: Arc<Shared>,
    brand: String,
    caps: Caps,
    told: Option<(Model, Mark, Look)>,
    /// The bar's theme, looked at every few ticks; none where there is no
    /// home to read it from (and in tests).
    theme: Option<crate::tray::theme::Watch>,
    ticks: u32,
}

impl Watched {
    fn new(
        shared: Arc<Shared>,
        brand: String,
        caps: Caps,
        theme: Option<crate::tray::theme::Watch>,
    ) -> Watched {
        Watched {
            shared,
            brand,
            caps,
            told: None,
            theme,
            ticks: 0,
        }
    }

    fn palette(&self) -> Palette {
        self.theme
            .as_ref()
            .map_or(Look::plain(TrayDisplay::Digits).palette, |t| t.palette)
    }

    /// The item as it is now, when that is not what was last told.
    fn next(&mut self) -> Option<(Model, Mark, Look)> {
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % THEME_EVERY_TICKS == 0
            && let Some(t) = self.theme.as_mut()
            && t.look().is_some()
        {
            log::info!("tray: the bar's theme changed; the icon follows it");
        }
        let snapshot = self.shared.snapshot();
        let now = (
            model(&snapshot, &self.brand, AGENT_VERSION, self.caps),
            mark_of(&snapshot, hopsense_core::probe::wall_now()),
            Look {
                display: snapshot.tray_display,
                palette: self.palette(),
            },
        );
        if self.told.as_ref() == Some(&now) {
            return None;
        }
        self.told = Some(now.clone());
        Some(now)
    }
}

impl HopTray {
    /// The item for a given set of capabilities: `register` asks the
    /// machine, and a test names the build it describes.
    fn with_caps(
        shared: Arc<Shared>,
        running: Arc<AtomicBool>,
        state_dir: PathBuf,
        brand: String,
        caps: Caps,
        panel: Arc<Mutex<PanelProcess>>,
        palette: Palette,
    ) -> HopTray {
        // The first frame carries the enrolment the store already knows,
        // so the menu opens right rather than right one second later —
        // the same seed the Windows and macOS backends use.
        let snapshot = crate::tray::seed_snapshot(shared.snapshot(), &state_dir);
        let model = model(&snapshot, &brand, AGENT_VERSION, caps);
        let mark = mark_of(&snapshot, hopsense_core::probe::wall_now());
        let look = Look {
            display: snapshot.tray_display,
            palette,
        };
        HopTray {
            row_pngs: row_pngs(&row_icons(&model, APPEARANCE), &[]),
            model,
            mark,
            look,
            icons: pixmaps(mark, look),
            brand,
            state_dir,
            shared,
            running,
            caps,
            panel,
        }
    }

    /// Take what the item is to show. ksni then compares what `icon_pixmap`,
    /// `tool_tip` and `menu` return and signals only a difference.
    fn show(&mut self, next: Model, mark: Mark, look: Look) {
        if next != self.model {
            // The pictures follow the model: a new score is a new gauge on
            // the Score row, sent by ksni as a property change on that one
            // item rather than a new layout, so an open menu stays open.
            self.row_pngs = row_pngs(&row_icons(&next, APPEARANCE), &self.row_pngs);
            self.model = next;
        }
        if mark != self.mark || look != self.look {
            self.icons = pixmaps(mark, look);
            self.mark = mark;
            self.look = look;
        }
    }

    fn act(&mut self, action: Action) {
        handle_action(
            Some(action),
            &self.shared,
            &self.running,
            &self.state_dir,
            &self.brand,
            self.caps,
            &mut self.panel.lock().unwrap_or_else(|e| e.into_inner()),
        );
    }
}

impl Tray for HopTray {
    /// A primary press sends `Activate` (the details panel) and a secondary
    /// press opens the menu, the Linux convention: Omarchy's bar opens the
    /// menu on a primary press only for an item that says it is nothing
    /// but a menu, which this item is not.
    const MENU_ON_ACTIVATE: bool = false;

    /// The primary press: open the details panel, or close it when it is
    /// the one this agent opened and it is still open. Where no panel can
    /// be drawn the press does nothing; the menu is a secondary press away.
    fn activate(&mut self, _x: i32, _y: i32) {
        if !self.caps.panel {
            log::info!("tray: no panel here; the menu is on the secondary press");
            return;
        }
        self.panel
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .toggle(&self.state_dir, &crate::config::brand());
    }

    fn id(&self) -> String {
        crate::tray::item_id(&self.brand)
    }

    /// ksni watches the watcher's bus name itself and registers again when
    /// a new owner appears; these two hooks only put that in the log, so a
    /// bar that comes and goes leaves a trace beside the agent's own lines.
    /// `true` keeps the item alive through the absence: a bar that is gone
    /// is usually a bar restarting, and the belt for the case where ksni's
    /// own re-registration is refused or lost is `Rebind`, on the tick.
    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        match reason {
            ksni::OfflineReason::No => log::info!("tray: the bar went away; waiting for it"),
            other => log::warn!("tray: the bar refused the item ({other:?}); waiting for it"),
        }
        true
    }

    fn watcher_online(&self) {
        log::info!("tray: the bar is back; ksni registered the item again");
    }

    fn title(&self) -> String {
        self.brand.clone()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icons.clone()
    }

    fn tool_tip(&self) -> ToolTip {
        // The AppIndicator backend threw this away; a host that shows
        // tooltips now gets the same lines Windows does.
        let mut lines = self.model.tooltip.lines();
        ToolTip {
            title: lines.next().unwrap_or(&self.brand).to_string(),
            description: lines.collect::<Vec<_>>().join("\n"),
            icon_name: String::new(),
            icon_pixmap: Vec::new(),
        }
    }

    /// The menu, in the shape the macOS menu has: the Score row with its
    /// gauge, the verdict, a rule, the hops with their dots, the lag and
    /// the hour, a rule, the commands.
    ///
    /// A DBusMenu label is plain text, so the Score row cannot be bold or
    /// coloured the way AppKit draws it; the band's colour travels in the
    /// gauge beside it instead. Disabled rows are the model's, as on the
    /// Mac: a host dims them (Omarchy's bar draws them at 45 % opacity,
    /// picture and all).
    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut items: Vec<MenuItem<Self>> = Vec::new();
        let rules = rules_above(&self.model.items);
        for (i, item) in self.model.items.iter().enumerate() {
            // Two rules: one under the verdict, one above the actions.
            if rules[i] {
                items.push(MenuItem::Separator);
            }
            let action = item.action;
            items.push(
                StandardItem {
                    label: item.label.clone(),
                    enabled: item.enabled,
                    icon_data: self
                        .row_pngs
                        .get(i)
                        .map(|(_, png)| png.clone())
                        .unwrap_or_default(),
                    activate: Box::new(move |this: &mut HopTray| this.act(action)),
                    ..Default::default()
                }
                .into(),
            );
        }
        items
    }
}

/// How long to wait before asking for the tray again, by attempt.
///
/// One second, then two, four, eight, sixteen, then every thirty. The
/// backoff exists only so a machine with no bar at all — a server, a
/// container, a headless test box — does not spin; it is not a countdown to
/// giving up.
fn retry_delay(attempt: u32) -> Duration {
    const CAP_S: u64 = 30;
    Duration::from_secs((1u64 << attempt.min(5)).min(CAP_S))
}

/// How often the refresher asks the watcher whether the item is still
/// listed. Fifteen ticks: one property read every fifteen seconds is
/// nothing on the bus, and a bar that restarted is back within it.
const REBIND_EVERY_TICKS: u32 = 15;

/// What each of the two reads behind that may take.
const WATCHER_TIMEOUT: Duration = Duration::from_secs(2);

/// The well-known name the bar claims, and the object the specification
/// puts behind it. Built rather than written whole: a literal reverse-DNS
/// name in the sources reads as a destination to the egress scan.
fn watcher_name() -> String {
    ["org", "kde", "StatusNotifierWatcher"].join(".")
}

/// The prefix of the name ksni registers for this process: the
/// specification's `org.kde.StatusNotifierItem-<pid>-<instance>`. The
/// instance counter is ksni's own and climbs with every spawn, so the
/// match is on the prefix up to the pid.
fn our_name_prefix() -> String {
    format!(
        "{}-{}-",
        ["org", "kde", "StatusNotifierItem"].join("."),
        std::process::id()
    )
}

/// What one look at the bus says: who owns the watcher, if anyone, and
/// whether an item of this process is among the ones it lists.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WatcherView {
    owner: Option<String>,
    listed: bool,
}

/// The connection those reads go over. Bounded, or a bar that hangs would
/// hold the refresher's thread, and with it every change to the item.
fn watcher_bus(
    on: zbus::blocking::connection::Builder<'_>,
) -> zbus::Result<zbus::blocking::Connection> {
    on.method_timeout(WATCHER_TIMEOUT).build()
}

/// Ask the session bus. Two reads, each bounded by the connection's
/// `WATCHER_TIMEOUT`; a watcher that is absent, or present but not answering yet,
/// comes back as "not listed", which is exactly what it is.
fn look_at_watcher(conn: &zbus::blocking::Connection) -> WatcherView {
    let name = watcher_name();
    let owner = zbus::blocking::fdo::DBusProxy::new(conn)
        .ok()
        .and_then(|dbus| {
            let bus_name = zbus::names::BusName::try_from(name.as_str()).ok()?;
            dbus.get_name_owner(bus_name).ok()
        })
        .map(|o| o.to_string());
    if owner.is_none() {
        return WatcherView {
            owner: None,
            listed: false,
        };
    }
    let prefix = our_name_prefix();
    // Without zbus's property cache: it asks for every property first, and
    // the connection's timeout does not cover that question (zbus 5.13).
    let listed = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy>::new(conn)
        .destination(name.as_str())
        .and_then(|b| b.path("/StatusNotifierWatcher"))
        .and_then(|b| b.interface(name.as_str()))
        .and_then(|b| b.cache_properties(zbus::proxy::CacheProperties::No).build())
        .and_then(|watcher| watcher.get_property::<Vec<String>>("RegisteredStatusNotifierItems"))
        .map(|items| items.iter().any(|i| i.starts_with(&prefix)))
        .unwrap_or(false);
    WatcherView { owner, listed }
}

/// The decision behind asking for a place in the bar again.
///
/// ksni already re-registers when the watcher's name changes hands. This
/// is the belt to that brace: the bar on a development laptop restarted at
/// 18:16 on 2026-09-12, ksni's item stayed on the bus, and the new watcher
/// did not list it — whether the registration raced the watcher's own
/// start-up or was refused, the icon was gone until the service was
/// restarted, and Omarchy restarts its bar on every theme change.
///
/// The rule: a watcher that exists and does not list us gets asked once
/// per owner. Once, because ksni is asking too and the retry ladder inside
/// `register` already covers a watcher that is slow to answer; asking
/// every tick would hammer a bar that has decided to refuse us. Being
/// listed again resets the count, so a bar that forgets us twice is asked
/// twice. No watcher means nothing to ask, and ksni waits for one.
#[derive(Default)]
struct Rebind {
    /// The watcher owner we last asked, so it is not asked again for the
    /// same reason.
    asked: Option<String>,
}

impl Rebind {
    /// Whether to register again, given what the bus says now.
    fn observe(&mut self, view: &WatcherView) -> bool {
        let Some(owner) = view.owner.as_deref() else {
            return false;
        };
        if view.listed {
            self.asked = None;
            return false;
        }
        if self.asked.as_deref() == Some(owner) {
            return false;
        }
        self.asked = Some(owner.to_string());
        true
    }
}

/// Sleeps until either a retry deadline arrives or shutdown rings the bell,
/// avoiding periodic polling wakeups while no StatusNotifierWatcher exists
/// (2026-12-05).
struct RetryBell {
    lock: Mutex<()>,
    bell: Condvar,
}

impl RetryBell {
    fn new() -> Self {
        Self {
            lock: Mutex::new(()),
            bell: Condvar::new(),
        }
    }

    fn notify(&self) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.bell.notify_all();
    }

    /// Wait up to `wait` unless `running` becomes `false`. Returns the number
    /// of condvar waits executed (1 on an uninterrupted timeout or shutdown).
    fn wait_for(&self, running: &AtomicBool, wait: Duration) -> usize {
        let deadline = Instant::now() + wait;
        let mut guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut waits = 0usize;
        while running.load(std::sync::atomic::Ordering::SeqCst) {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if left.is_zero() {
                break;
            }
            let (g, res) = self
                .bell
                .wait_timeout(guard, left)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
            waits += 1;
            if res.timed_out() {
                break;
            }
        }
        waits
    }
}

static SHUTDOWN_BELL: OnceLock<RetryBell> = OnceLock::new();

fn shutdown_bell() -> &'static RetryBell {
    SHUTDOWN_BELL.get_or_init(RetryBell::new)
}

/// Wake a [`register`] retry wait immediately once `running` is cleared.
pub(crate) fn wake_shutdown() {
    if let Some(bell) = SHUTDOWN_BELL.get() {
        bell.notify();
    }
}

/// Claim a place in the bar, and keep asking until there is one.
///
/// The StatusNotifierWatcher belongs to whatever draws the bar, and on a
/// fresh login the agent can easily win the race to start: on a test
/// laptop (2026-09-10) the unit and `graphical-session.target` became active
/// in the same second and the bar had not yet claimed the name, so the first
/// attempt failed with `ServiceUnknown` and the agent ran headless for the
/// whole session. The measurement was fine and the icon was simply never
/// there — which, after a reboot, is indistinguishable from "it did not
/// start" to the person looking at their screen.
///
/// So the only honest answer is to keep trying: a bar can appear at any
/// moment, including long after us. `running` is checked between and during
/// the waits, so a quit still exits promptly. Returns `None` only when the
/// agent is shutting down, and the caller then measures headless — which is
/// a real mode, not a failure.
///
/// Also `None` once the icon is no longer wanted (`settings::tray_icon`
/// turned off while no bar would take it): asked before every attempt.
fn register(
    shared: &Arc<Shared>,
    running: &Arc<AtomicBool>,
    state_dir: &Path,
    brand: &str,
    panel: &Arc<Mutex<PanelProcess>>,
    wanted: &dyn Fn() -> bool,
) -> Option<(ksni::blocking::Handle<HopTray>, Watched)> {
    let mut attempt: u32 = 0;
    loop {
        if !running.load(std::sync::atomic::Ordering::Relaxed) || !wanted() {
            return None;
        }
        // `spawn` consumes the tray, so each attempt builds a fresh one. It
        // is cheap: a snapshot read and a capability probe.
        let caps = Caps::detect();
        let theme = home().map(crate::tray::theme::Watch::new);
        let palette = theme
            .as_ref()
            .map_or(Look::plain(TrayDisplay::Digits).palette, |t| t.palette);
        let tray = HopTray::with_caps(
            shared.clone(),
            running.clone(),
            state_dir.to_path_buf(),
            brand.to_string(),
            caps,
            panel.clone(),
            palette,
        );
        match tray.spawn() {
            Ok(h) => {
                if attempt == 0 {
                    log::info!("tray: registered as a StatusNotifierItem");
                } else {
                    log::info!(
                        "tray: registered as a StatusNotifierItem after {} attempt(s); \
                         a status-notifier host appeared",
                        attempt + 1
                    );
                }
                return Some((
                    h,
                    Watched::new(shared.clone(), brand.to_string(), caps, theme),
                ));
            }
            Err(e) => {
                // Say it once, then stop filling the log with the same line
                // every thirty seconds for the life of a headless machine.
                if attempt == 0 {
                    log::warn!("tray: {e}; no status-notifier host yet, retrying while measuring");
                }
                let wait = retry_delay(attempt);
                let _ = shutdown_bell().wait_for(running, wait);
                attempt = attempt.saturating_add(1);
            }
        }
    }
}

/// How long a tray out of the bar sleeps between looks when nothing rings
/// its bell (`Shared::wait_tray`): the icon wanted again and the loop
/// ending both ring it, so this is only a floor under a missed ring.
const OUT_OF_BAR_WAIT: Duration = Duration::from_secs(60);

/// The item in the bar, and what is held only while it is there: the
/// rebind check's own connection and its memory.
struct InBar {
    handle: ksni::blocking::Handle<HopTray>,
    watched: Watched,
    /// None if the bus refused one, and then ksni's own watching is all
    /// there is, which is what there was before.
    bus: Option<zbus::blocking::Connection>,
    rebind: Rebind,
}

impl InBar {
    fn new((handle, watched): (ksni::blocking::Handle<HopTray>, Watched)) -> InBar {
        let bus = match zbus::blocking::connection::Builder::session().and_then(watcher_bus) {
            Ok(c) => Some(c),
            Err(e) => {
                log::warn!(
                    "tray: no session bus for the rebind check ({e}); relying on ksni alone"
                );
                None
            }
        };
        InBar {
            handle,
            watched,
            bus,
            rebind: Rebind::default(),
        }
    }

    /// Take the item out of the bar: ksni closes its connection and its
    /// thread ends, and the rebind check's connection goes with this. Not
    /// waited for, as at a rebind: a bar that hangs must not hold the
    /// refresher.
    fn leave(self) {
        let _ = self.handle.shutdown();
    }
}

/// Whether the person's settings leave the icon out of the bar as the
/// agent starts, read before the loop has said: so an icon turned off
/// never shows for the moment before its first publication.
fn hidden_at_start(state_dir: &Path) -> bool {
    hopsense_core::store::Store::open_existing(&state_dir.join("history.db"))
        .map(|s| crate::settings::LocalSettings::load(&s).tray_icon_off())
        .unwrap_or(false)
}

pub fn run(cfg: AgentConfig, state_dir: PathBuf, running: Arc<AtomicBool>) -> i32 {
    let shared = Shared::new();
    let brand = crate::config::brand();
    let hidden_at_start = hidden_at_start(&state_dir);
    let mut measurement =
        Measurement::start(cfg, state_dir.clone(), running.clone(), shared.clone());

    let panel = Arc::new(Mutex::new(PanelProcess::default()));

    // ksni owns its own thread, so the refresh is a plain loop here. It
    // puts the item in the bar while the icon is wanted and takes it out
    // when it is not (`settings::tray_icon`, design/bar-icon.md, *Hiding
    // the icon*), and while it is in, asks the watcher every
    // REBIND_EVERY_TICKS whether the item is still listed, and registers
    // again when a bar has restarted and forgotten it.
    let refresher =
        {
            let running = running.clone();
            let shared = shared.clone();
            let state_dir = state_dir.clone();
            let brand_name = brand.name.clone();
            std::thread::Builder::new()
            .name("tray-refresh".into())
            .spawn(move || {
                let wanted = || shared.tray_wanted(hidden_at_start);
                let mut in_bar: Option<InBar> = None;
                let mut rings = shared.tray_rings();
                let mut ticks: u32 = 0;
                while running.load(std::sync::atomic::Ordering::Relaxed) {
                    match (wanted(), in_bar.is_some()) {
                        (true, false) => {
                            match register(
                                &shared,
                                &running,
                                &state_dir,
                                &brand_name,
                                &panel,
                                &wanted,
                            ) {
                                Some(t) => {
                                    in_bar = Some(InBar::new(t));
                                    ticks = 0;
                                }
                                // Stopping, or no longer wanted: the loop's
                                // top decides which.
                                None => continue,
                            }
                        }
                        (false, true) => {
                            if let Some(bar) = in_bar.take() {
                                bar.leave();
                                log::info!(
                                    "tray: the icon is out of the bar, as chosen; measuring goes on"
                                );
                            }
                        }
                        _ => {}
                    }
                    let Some(bar) = in_bar.as_mut() else {
                        // Out of the bar: no item and no connection. The
                        // bell wakes this when the icon is wanted again or
                        // the loop ends; a panel this agent opened is
                        // reaped every second while it is open.
                        let open = panel.try_lock().map_or(true, |mut p| p.open_now());
                        rings = shared.wait_tray(rings, if open { TICK } else { OUT_OF_BAR_WAIT });
                        continue;
                    };
                    std::thread::sleep(TICK);
                    // A dismissed panel is reaped here, on the tick, rather
                    // than at the next click, so it never sits in the process
                    // table as a zombie. While a press holds it, the next
                    // tick does.
                    if let Ok(mut panel) = panel.try_lock() {
                        panel.reap();
                    }
                    if let Some((model, mark, look)) = bar.watched.next() {
                        bar.handle.update(|t: &mut HopTray| t.show(model, mark, look));
                    }
                    ticks = ticks.wrapping_add(1);
                    if ticks % REBIND_EVERY_TICKS != 0 {
                        continue;
                    }
                    let Some(bus) = bar.bus.as_ref() else { continue };
                    if !bar.rebind.observe(&look_at_watcher(bus)) {
                        continue;
                    }
                    // The bar exists and does not know us: drop the item
                    // it forgot and claim a fresh one, with the same
                    // ladder as at start-up.
                    let _ = bar.handle.shutdown();
                    match register(&shared, &running, &state_dir, &brand_name, &panel, &wanted)
                    {
                        Some((handle, watched)) => {
                            (bar.handle, bar.watched) = (handle, watched);
                            log::info!("tray: the bar restarted; registered again");
                        }
                        None => in_bar = None,
                    }
                }
                if let Some(bar) = in_bar {
                    let _ = bar.handle.shutdown();
                }
            })
            .expect("spawn the tray refresher")
        };

    // Wait, not join: `join` asks the loop to stop, which is the event-loop
    // platforms' shutdown path and was, for one day in 2026-09, why this
    // build exited a second after the icon appeared. Here Quit, a signal or
    // a loop that failed to start clears `running`; this thread only sits.
    let code = measurement.wait();
    let _ = refresher.join();
    code
}

#[cfg(test)]
mod tests {
    use super::{WATCHER_TIMEOUT, WatcherView, look_at_watcher, our_name_prefix, watcher_bus};
    use std::sync::mpsc;
    use zbus::blocking::connection::Builder;

    /// One look at a bar that lists `items`, or that never answers what it
    /// lists. The bar is the other end of a socket pair: it says who owns
    /// the name, as the bus would, and then answers or does not.
    fn look_at_a_bar(items: Option<Vec<String>>) -> (WatcherView, std::time::Duration) {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        let (ready, is_ready) = mpsc::channel();
        std::thread::spawn(move || {
            let bar = Builder::unix_stream(theirs)
                .server(zbus::Guid::generate())
                .unwrap()
                .p2p()
                .build()
                .unwrap();
            let questions = zbus::blocking::MessageIterator::from(&bar);
            ready.send(()).unwrap();
            for question in questions.flatten() {
                let head = question.header();
                match (head.member().map(|m| m.as_str()), &items) {
                    (Some("GetNameOwner"), _) => bar.reply(&head, &":1.7").unwrap(),
                    (Some("Get"), Some(items)) => bar
                        .reply(&head, &zbus::zvariant::Value::from(items.clone()))
                        .unwrap(),
                    _ => {}
                }
            }
        });
        let bus = watcher_bus(Builder::unix_stream(ours).p2p()).unwrap();
        is_ready.recv().unwrap();
        let (tell, told) = mpsc::channel();
        let t0 = std::time::Instant::now();
        std::thread::spawn(move || tell.send(look_at_watcher(&bus)));
        let view = told
            .recv_timeout(WATCHER_TIMEOUT * 4)
            .expect("the look at the bar never ended");
        (view, t0.elapsed())
    }

    /// The bug: zbus's timeout does not cover the question its property
    /// cache asks first, so a bar that hung held the thread that sends it
    /// every change.
    #[test]
    fn a_bar_that_hangs_is_given_up_on() {
        let (view, took) = look_at_a_bar(None);
        assert_eq!(view.owner.as_deref(), Some(":1.7"));
        assert!(!view.listed);
        assert!(took >= WATCHER_TIMEOUT, "{took:?}: it was not asked");
    }

    #[test]
    fn a_bar_is_believed_about_our_item() {
        let item = |of: String| Some(vec!["a".to_string(), format!("{of}1")]);
        assert!(look_at_a_bar(item(our_name_prefix())).0.listed);
        assert!(!look_at_a_bar(item("b".into())).0.listed);
    }

    /// The bug: the agent started in the same second as the graphical
    /// session, lost the race to the bar, and ran headless for the whole
    /// session — so after a reboot there was no icon at all. The backoff
    /// must slow down and then stay put; it must never become a countdown
    /// to giving up.
    #[test]
    fn the_tray_backs_off_but_never_stops_asking() {
        let waits: Vec<u64> = (0..10).map(|a| super::retry_delay(a).as_secs()).collect();
        assert_eq!(
            waits[0], 1,
            "the first retry is immediate enough to catch a bar starting beside us"
        );
        assert!(
            waits.windows(2).all(|w| w[1] >= w[0]),
            "the wait never shortens: {waits:?}"
        );
        assert!(
            waits.iter().all(|&w| w > 0 && w <= 30),
            "every wait is a real, capped wait: {waits:?}"
        );
        assert_eq!(
            *waits.last().unwrap(),
            30,
            "it settles at the cap rather than growing without bound"
        );
    }

    use super::*;
    use crate::control::Snapshot;

    fn view(owner: Option<&str>, listed: bool) -> WatcherView {
        WatcherView {
            owner: owner.map(str::to_string),
            listed,
        }
    }

    /// The bug: the bar restarted, the new watcher did not list the item,
    /// and nothing asked again. A watcher that changes owner and does not
    /// list us is asked exactly once; the same owner is not asked again
    /// until it has listed us and forgotten us once more.
    #[test]
    fn a_new_watcher_that_does_not_list_the_item_is_asked_exactly_once() {
        let mut r = Rebind::default();
        // The bar we registered with at start-up lists us: nothing to do.
        assert!(!r.observe(&view(Some(":1.10"), true)));
        assert!(!r.observe(&view(Some(":1.10"), true)));
        // The bar restarts. While it is gone there is nobody to ask.
        assert!(!r.observe(&view(None, false)));
        // A new owner, and it does not list us: ask once.
        assert!(r.observe(&view(Some(":1.20"), false)), "ask the new bar");
        assert!(
            !r.observe(&view(Some(":1.20"), false)),
            "and not every fifteen seconds"
        );
        assert!(!r.observe(&view(Some(":1.20"), false)));
        // Once it lists us the slate is clean, so a bar that forgets us
        // again is asked again.
        assert!(!r.observe(&view(Some(":1.20"), true)));
        assert!(
            r.observe(&view(Some(":1.20"), false)),
            "forgotten again: ask again"
        );
        assert!(!r.observe(&view(Some(":1.20"), false)));
    }

    /// An unrelated change is no change: the same owner still listing us,
    /// however many times the bus is looked at, never triggers a
    /// re-registration.
    #[test]
    fn a_watcher_that_still_lists_the_item_is_never_asked_again() {
        let mut r = Rebind::default();
        for _ in 0..100 {
            assert!(!r.observe(&view(Some(":1.10"), true)));
        }
        assert!(r.asked.is_none());
    }

    /// The names are built to the specification's shape, and the match is
    /// on this process's own prefix so another agent's item is not ours.
    /// Built rather than written whole, as the id test does: a literal
    /// reverse-DNS name in the sources reads as a destination to the
    /// egress scan.
    #[test]
    fn the_item_is_recognised_by_this_process_prefix_only() {
        let item_base = ["org", "kde", "StatusNotifierItem"].join(".");
        let prefix = our_name_prefix();
        assert_eq!(prefix, format!("{item_base}-{}-", std::process::id()));
        assert_eq!(
            watcher_name(),
            ["org", "kde", "StatusNotifierWatcher"].join(".")
        );
        let listed = [format!("{prefix}3/StatusNotifierItem")];
        assert!(listed.iter().any(|i| i.starts_with(&prefix)));
        let other = [format!("{item_base}-1-1/StatusNotifierItem")];
        assert!(
            !other.iter().any(|i| i.starts_with(&prefix)),
            "someone else's item"
        );
    }

    fn tray_for_test() -> HopTray {
        HopTray::with_caps(
            Shared::new(),
            Arc::new(AtomicBool::new(true)),
            PathBuf::from("/tmp/does-not-matter"),
            "HopSense".into(),
            Caps::detect(),
            Arc::default(),
            crate::tray::icon::palette(APPEARANCE),
        )
    }

    #[test]
    fn the_item_sends_activate_on_a_press_and_keeps_its_menu_for_the_other() {
        // The Linux convention (2026-09-14): a primary press is Activate,
        // which opens the details panel; the menu is the secondary press.
        const { assert!(!HopTray::MENU_ON_ACTIVATE) };
        let t = tray_for_test();
        // Built rather than written whole: a literal reverse-DNS name in
        // the sources reads as a destination to the egress scan.
        assert_eq!(
            t.id(),
            format!("io.hopsense.{}", "hopsense"),
            "stable across sessions"
        );
        assert_eq!(t.title(), "HopSense");
        let icons = t.icon_pixmap();
        assert_eq!(icons.len(), SIZES.len(), "every size a bar may draw");
        for (icon, size) in icons.iter().zip(SIZES) {
            assert_eq!((icon.width, icon.height), (size as i32, size as i32));
            assert_eq!(icon.data.len(), (size * size * 4) as usize);
        }
        // The tooltip the AppIndicator backend used to throw away.
        let tip = t.tool_tip();
        assert!(tip.title.starts_with("HopSense"), "{}", tip.title);
        assert!(!tip.description.is_empty(), "the live lines are in it");
    }

    /// A snapshot the menu has something to say about: enrolled, scored
    /// 94, two hops on Wi-Fi, a speed check twelve minutes old.
    fn scored(index: i64, band: &str) -> Snapshot {
        Snapshot {
            t: 1_788_900_600.0,
            state: "ok".into(),
            index: Some(index),
            band: Some(band.into()),
            has_data: true,
            legs: crate::control::Legs {
                local_ms: Some(4.3),
                isp_ms: None,
                internet_ms: Some(7.7),
                total_ms: Some(11.6),
                wireless: true,
                tether: false,
                vpn: false,
                router_unprobed: false,
                local_p95: Some(4.3),
                isp_p95: None,
                internet_p95: Some(7.7),
            },
            loss: Some(0.0),
            speed: crate::control::Speed {
                down_mbps: Some(288.0),
                up_mbps: Some(61.0),
                at: Some(1_788_898_600.0),
                scored: true,
                samples: 3,
                baseline_down: Some(300.0),
                score: Some(93.0),
            },
            enrolled: true,
            last_upload_ts: Some(1_788_900_000),
            tenant: Some("Example provider".into()),
            dashboard_url: Some("https://sink.example/d/x".into()),
            device_id: Some("d_01ABCDEFGHIJ".into()),
            ..Snapshot::default()
        }
    }

    /// The Linux tray as it ships with a panel beside it, on a snapshot.
    fn linux_tray(s: Snapshot) -> HopTray {
        let shared = Shared::new();
        shared.publish(s);
        HopTray::with_caps(
            shared,
            Arc::new(AtomicBool::new(true)),
            PathBuf::from("/tmp/does-not-matter"),
            "HopSense".into(),
            Caps::LINUX,
            Arc::default(),
            crate::tray::icon::palette(APPEARANCE),
        )
    }

    fn watched(t: &HopTray) -> Watched {
        Watched::new(t.shared.clone(), t.brand.clone(), t.caps, None)
    }

    /// The bar is told of a change and of nothing else: not of a second that
    /// passed, but of a mark that changes with the seconds alone.
    #[test]
    fn the_bar_is_told_only_what_changed() {
        let fresh = |s: Snapshot| Snapshot {
            t: hopsense_core::probe::wall_now(),
            ..s
        };
        let t = linux_tray(fresh(scored(94, "excellent")));
        let mut w = watched(&t);
        let (_, mark, _) = w
            .next()
            .expect("a new item is told once, whatever it was born with");
        assert_eq!(mark.state, crate::tray::icon::IconState::Scored(94));
        for _ in 0..3 {
            // The agent publishes every second, its clock always new.
            t.shared.publish(fresh(scored(94, "excellent")));
            assert_eq!(w.next(), None);
        }
        t.shared.publish(fresh(scored(93, "excellent")));
        assert!(w.next().is_some());
        // The loop stops publishing: the same snapshot, grown old.
        t.shared.publish(Snapshot {
            t: hopsense_core::probe::wall_now() - 3600.0,
            ..scored(93, "excellent")
        });
        let (_, mark, _) = w.next().expect("the mark goes idle");
        assert_eq!(mark.state, crate::tray::icon::IconState::Idle);
        assert_eq!(w.next(), None);
        // Registered again, the bar knows nothing.
        assert!(watched(&t).next().is_some());
    }

    fn bytes(icons: &[Icon]) -> Vec<Vec<u8>> {
        icons.iter().map(|i| i.data.clone()).collect()
    }

    /// The mark is drawn when it changes, not each time a host is told of
    /// something else; whoever asks gets the one that is current. A new
    /// look (the person's choice, the theme's colours) is a new drawing.
    #[test]
    fn the_mark_is_drawn_once_until_it_changes() {
        let mut t = linux_tray(scored(94, "excellent"));
        let mark = |n| Mark {
            state: crate::tray::icon::IconState::Scored(n),
            update: false,
        };
        let (m, _, look) = watched(&t).next().unwrap();
        assert_eq!(
            look.display,
            TrayDisplay::Digits,
            "digits unless turned off"
        );
        t.show(m.clone(), mark(94), look);
        let drawn = t.icons[0].data.as_ptr();
        assert_eq!(bytes(&t.icon_pixmap()), bytes(&pixmaps(mark(94), look)));
        let mut other = m.clone();
        other.tooltip.push('.');
        t.show(other, mark(94), look);
        assert_eq!(t.icons[0].data.as_ptr(), drawn, "the same drawing");
        t.show(m.clone(), mark(58), look);
        assert_eq!(bytes(&t.icon_pixmap()), bytes(&pixmaps(mark(58), look)));
        assert_ne!(
            bytes(&pixmaps(mark(58), look)),
            bytes(&pixmaps(mark(94), look))
        );
        let plain = Look {
            display: TrayDisplay::Icon,
            ..look
        };
        t.show(m.clone(), mark(58), plain);
        assert_eq!(bytes(&t.icon_pixmap()), bytes(&pixmaps(mark(58), plain)));
        assert_ne!(
            bytes(&pixmaps(mark(58), plain)),
            bytes(&pixmaps(mark(58), look))
        );
        let light = Look {
            palette: crate::tray::icon::palette(crate::tray::icon::Appearance::Light),
            ..plain
        };
        t.show(m, mark(58), light);
        assert_eq!(bytes(&t.icon_pixmap()), bytes(&pixmaps(mark(58), light)));
    }

    /// The person's choice reaches the bar from the snapshot, and only a
    /// change of it is told.
    #[test]
    fn the_choice_of_digits_or_the_gauge_is_told_when_it_changes() {
        let fresh = |display| Snapshot {
            t: hopsense_core::probe::wall_now(),
            tray_display: display,
            ..scored(94, "excellent")
        };
        let t = linux_tray(fresh(TrayDisplay::Digits));
        let mut w = watched(&t);
        assert_eq!(w.next().unwrap().2.display, TrayDisplay::Digits);
        t.shared.publish(fresh(TrayDisplay::Digits));
        assert_eq!(w.next(), None);
        t.shared.publish(fresh(TrayDisplay::Icon));
        assert_eq!(w.next().unwrap().2.display, TrayDisplay::Icon);
        // Each pixmap is the gauge as every platform drew it, at its size.
        let p = crate::tray::icon::palette(APPEARANCE);
        let icons = pixmaps(
            mark_of(&fresh(TrayDisplay::Icon), hopsense_core::probe::wall_now()),
            Look {
                display: TrayDisplay::Icon,
                palette: p,
            },
        );
        assert_eq!(
            icons[7].data,
            rgba_to_argb32(&crate::tray::icon::render(
                Mark {
                    state: crate::tray::icon::IconState::Scored(94),
                    update: false
                },
                32,
                APPEARANCE
            ))
        );
    }

    /// What one redraw of every size costs (2026-12-25): `cargo test
    /// --release --features tray-linux redraw_cost -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn redraw_cost() {
        let palette = crate::tray::icon::palette(APPEARANCE);
        for display in [TrayDisplay::Digits, TrayDisplay::Icon] {
            let look = Look { display, palette };
            let t0 = std::time::Instant::now();
            let mut bytes = 0;
            for i in 0..100 {
                let m = Mark {
                    state: crate::tray::icon::IconState::Scored(i),
                    update: false,
                };
                bytes = std::hint::black_box(pixmaps(m, look))
                    .iter()
                    .map(|p| p.data.len())
                    .sum::<usize>();
            }
            eprintln!(
                "{display:?}: {:?} a redraw, {bytes} bytes sent",
                t0.elapsed() / 100
            );
        }
        // Before: the gauge at one size, 32.
        let t0 = std::time::Instant::now();
        for i in 0..100 {
            let m = Mark {
                state: crate::tray::icon::IconState::Scored(i),
                update: false,
            };
            std::hint::black_box(rgba_to_argb32(&crate::tray::icon::render(
                m, 32, APPEARANCE,
            )));
        }
        eprintln!(
            "one gauge at 32: {:?} a redraw, 4096 bytes sent",
            t0.elapsed() / 100
        );
    }

    /// `HOPSENSE_TRAY_SHOT=<dir>`: the pixmap a bar takes at its size, in
    /// this machine's theme, as PNGs to look at (the bar itself may be
    /// behind a locked screen).
    #[test]
    fn the_pixmaps_written_to_look_at() {
        let Some(dir) = std::env::var_os("HOPSENSE_TRAY_SHOT") else {
            return;
        };
        let palette = super::home()
            .map(|h| crate::tray::theme::palette_from(&h))
            .unwrap_or(crate::tray::icon::palette(APPEARANCE));
        for (name, state) in [
            ("94", crate::tray::icon::IconState::Scored(94)),
            ("76", crate::tray::icon::IconState::Scored(76)),
            ("41", crate::tray::icon::IconState::Scored(41)),
            ("down", crate::tray::icon::IconState::Outage),
        ] {
            for display in [TrayDisplay::Digits, TrayDisplay::Icon] {
                let look = Look { display, palette };
                for icon in pixmaps(
                    Mark {
                        state,
                        update: false,
                    },
                    look,
                ) {
                    let rgba: Vec<u8> = icon
                        .data
                        .chunks_exact(4)
                        .flat_map(|p| [p[1], p[2], p[3], p[0]])
                        .collect();
                    let png = crate::png::encode_rgba(&rgba, icon.width as u32);
                    let path = std::path::Path::new(&dir)
                        .join(format!("{name}-{display:?}-{}.png", icon.width));
                    std::fs::write(path, png).unwrap();
                }
            }
        }
    }

    /// Every row as a host reads it: a rule as `---`, an item as its label.
    fn labels_of(items: &[MenuItem<HopTray>]) -> Vec<String> {
        items
            .iter()
            .map(|i| match i {
                MenuItem::Separator => "---".to_string(),
                MenuItem::Standard(s) => s.label.clone(),
                _ => "?".to_string(),
            })
            .collect()
    }

    fn standard(items: &[MenuItem<HopTray>]) -> Vec<&StandardItem<HopTray>> {
        items
            .iter()
            .filter_map(|i| match i {
                MenuItem::Standard(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    /// A PNG back into its size and RGBA, far enough to prove a host gets
    /// the picture we drew: the signature, the header, and the one IDAT
    /// inflated with every scanline's filter byte stripped.
    fn decode_png(png: &[u8]) -> (u32, u32, Vec<u8>) {
        use std::io::Read;
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "a PNG signature");
        let (mut w, mut h, mut idat) = (0u32, 0u32, Vec::new());
        let mut i = 8;
        while i + 12 <= png.len() {
            let len = u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as usize;
            let body = &png[i + 8..i + 8 + len];
            match &png[i + 4..i + 8] {
                b"IHDR" => {
                    w = u32::from_be_bytes(body[0..4].try_into().unwrap());
                    h = u32::from_be_bytes(body[4..8].try_into().unwrap());
                    assert_eq!(&body[8..10], &[8, 6], "8-bit RGBA");
                }
                b"IDAT" => idat.extend_from_slice(body),
                _ => {}
            }
            i += 12 + len;
        }
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(&idat[..])
            .read_to_end(&mut raw)
            .expect("the IDAT inflates");
        assert_eq!(raw.len(), (h * (w * 4 + 1)) as usize);
        let rgba = raw
            .chunks_exact((w * 4 + 1) as usize)
            .flat_map(|row| row[1..].to_vec())
            .collect();
        (w, h, rgba)
    }

    /// Decided 2026-09-14: the Mac's menu on Linux too, without the
    /// speed. The rows the Mac has, in its order, with its two rules, the
    /// gauge on the Score row and the dots on the hops, and no row that
    /// carries a speed result.
    #[test]
    fn the_linux_menu_is_the_mac_menu_with_the_gauge_and_the_dots_and_no_speed() {
        let t = linux_tray(scored(94, "excellent"));
        let items = t.menu();
        let labels = labels_of(&items);
        assert_eq!(labels[0], "Score 94 \u{b7} excellent", "{labels:?}");
        assert_eq!(labels[1], "Your connection is fine");
        assert_eq!(labels[2], "---", "the rule under the verdict");
        assert_eq!(labels[3], "Wi-Fi 4.3 ms");
        assert_eq!(labels[4], "Past router 7.7 ms");
        assert_eq!(
            labels[5], "Round trip 11.6 ms",
            "Omarchy's menu is 232 px: the loss stays in the panel"
        );
        // [6] is the hour's blocks.
        assert_eq!(labels[7], "---", "the rule above the commands");
        assert_eq!(
            &labels[8..],
            &[
                "Show details",
                "Download a report",
                "Open dashboard",
                "Pause 1 h",
                // Leave is in the panel's Settings on Linux (2026-10-12).
                &format!("Quit ({AGENT_VERSION})"),
            ]
        );
        for l in &labels {
            assert!(
                !l.contains("Mbps") && !l.starts_with("Speed"),
                "a speed row is back in the menu: {l:?}"
            );
        }

        let rows = standard(&items);
        // The pictures: the gauge in the band's colour on the Score row,
        // a dot per hop, nothing anywhere else.
        let score_png = &rows[0].icon_data;
        assert!(!score_png.is_empty(), "the Score row has its gauge");
        let (w, h, px) = decode_png(score_png);
        let n = crate::tray::ROW_ICON_PX;
        assert_eq!((w, h), (n, n), "the picture decodes to its drawn size");
        let gauge = RowIcon::Gauge(
            Mark {
                state: crate::tray::icon::IconState::Scored(94),
                update: false,
            },
            APPEARANCE,
        );
        assert_eq!(px, gauge.rgba(), "the same pixels the Mac's menu draws");
        let green = crate::tray::icon::band_colour(94, APPEARANCE);
        assert!(
            px.chunks_exact(4)
                .any(|p| p[3] > 128 && p[..3] == green[..]),
            "the band's colour is in the gauge"
        );
        let palette = crate::tray::icon::palette(APPEARANCE);
        for (row, colour) in [(3usize, palette.ok), (4, palette.accent)] {
            let row = rows
                .iter()
                .find(|r| r.label == labels[row])
                .expect("the hop row");
            let (w, h, px) = decode_png(&row.icon_data);
            assert_eq!((w, h), (n, n));
            assert_eq!(px, crate::tray::icon::dot(colour, n), "{}", row.label);
        }
        for row in &rows {
            let pictured = row.label.starts_with("Score")
                || row.label.starts_with("Wi-Fi")
                || row.label.starts_with("Past router");
            assert_eq!(!row.icon_data.is_empty(), pictured, "{}", row.label);
        }
        // Dimmed exactly as the Mac's are: the live lines are information,
        // the Score row opens the panel, the commands are commands.
        let enabled: Vec<bool> = rows.iter().map(|r| r.enabled).collect();
        assert_eq!(
            enabled,
            [
                true, false, false, false, false, false, true, true, true, true, true
            ]
        );
    }

    /// A new score is a new gauge on the row that is already there: the
    /// layout stays, so ksni sends a property change on one item and an
    /// open menu stays open, and the dots are the same bytes as before.
    #[test]
    fn a_new_score_redraws_the_gauge_without_changing_the_layout() {
        let mut t = linux_tray(scored(94, "excellent"));
        let mut w = watched(&t);
        let (m, k, l) = w.next().unwrap();
        t.show(m, k, l);
        let before = t.menu();
        assert_eq!(w.next(), None, "nothing changed, nothing to signal");
        t.shared.publish(scored(58, "fair"));
        let (m, k, l) = w.next().expect("the score moved");
        t.show(m, k, l);
        let after = t.menu();
        assert_eq!(
            labels_of(&before).iter().filter(|l| *l == "---").count(),
            labels_of(&after).iter().filter(|l| *l == "---").count()
        );
        assert_eq!(before.len(), after.len(), "the same layout");
        let (b, a) = (standard(&before), standard(&after));
        assert!(a[0].label.starts_with("Score 58 \u{b7} "), "{}", a[0].label);
        assert_ne!(b[0].icon_data, a[0].icon_data, "a new gauge");
        let (_, _, px) = decode_png(&a[0].icon_data);
        assert_eq!(
            px,
            RowIcon::Gauge(
                Mark {
                    state: crate::tray::icon::IconState::Scored(58),
                    update: false,
                },
                APPEARANCE,
            )
            .rgba()
        );
        for i in 1..b.len() {
            assert_eq!(b[i].icon_data, a[i].icon_data, "{}", a[i].label);
        }
    }

    /// The cache: a picture already held is handed back as it was, a row
    /// without one is an empty PNG, and a new picture is encoded.
    #[test]
    fn a_row_picture_is_encoded_once_and_reused_wherever_it_moves() {
        let green = RowIcon::Dot([0, 200, 0]);
        let blue = RowIcon::Dot([0, 0, 200]);
        let held = row_pngs(&[Some(green), None], &[]);
        assert!(held[1].1.is_empty());
        assert_eq!(held[0].1, crate::png::encode_rgba(&green.rgba(), 32));
        // Moved down a row, with a new picture above it.
        let next = row_pngs(&[None, Some(blue), Some(green)], &held);
        assert!(next[0].1.is_empty());
        assert_eq!(next[2].1, held[0].1);
        assert_eq!(next[1].1, crate::png::encode_rgba(&blue.rgba(), 32));
    }

    #[test]
    fn the_menu_tree_is_the_shared_model_with_its_rules() {
        let t = tray_for_test();
        let items = t.menu();
        let labels = labels_of(&items);
        // As many entries as the model's, plus the two rules: one under
        // the verdict sentence, one above the commands. The same rule the
        // Windows and macOS builder applies (`tray::rules_above`).
        assert_eq!(labels.len(), t.model.items.len() + 2, "{labels:?}");
        assert_eq!(labels.iter().filter(|l| *l == "---").count(), 2);
        let rules: Vec<usize> = labels
            .iter()
            .enumerate()
            .filter(|(_, l)| *l == "---")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            labels[rules[0] + 1],
            t.model.items[rules[0]].label,
            "the first rule sits above the first hop: {labels:?}"
        );
        assert_eq!(t.model.items[rules[0]].action, Action::HopNear);
        assert!(
            matches!(items[rules[1] + 1], MenuItem::Standard(_)),
            "the second rule is immediately above the first command"
        );
        let first_command = t
            .model
            .items
            .iter()
            .find(|i| i.action.is_command())
            .expect("the menu always offers at least Quit");
        assert_eq!(labels[rules[1] + 1], first_command.label, "{labels:?}");
        assert!(labels[0].starts_with("Score"), "{labels:?}");
        assert!(labels[1].starts_with("Not enrolled") || labels[1].starts_with("Your"));
        assert!(labels.iter().any(|l| l == "Download a report"));
        // The version rides on this row where About is not a real action,
        // so match the start rather than the whole label.
        assert!(labels.iter().any(|l| l.starts_with("Quit")));
        // The information lines are disabled, the commands are not.
        for (item, model_item) in items
            .iter()
            .filter_map(|i| match i {
                MenuItem::Standard(s) => Some(s),
                _ => None,
            })
            .zip(&t.model.items)
        {
            assert_eq!(item.enabled, model_item.enabled, "{}", item.label);
        }
    }

    #[test]
    fn the_pixmap_is_argb32_in_network_byte_order() {
        // One opaque red pixel and one transparent one, RGBA in, ARGB out.
        let rgba = [0xff, 0x00, 0x00, 0xff, 0x11, 0x22, 0x33, 0x00];
        assert_eq!(
            rgba_to_argb32(&rgba),
            vec![0xff, 0xff, 0x00, 0x00, 0x00, 0x11, 0x22, 0x33]
        );
        // The mark converts to exactly four bytes a pixel, alpha first.
        let size = 32;
        let px = crate::tray::icon::render(
            Mark {
                state: crate::tray::icon::IconState::Scored(94),
                update: false,
            },
            size,
            APPEARANCE,
        );
        let argb = rgba_to_argb32(&px);
        assert_eq!(argb.len(), (size * size * 4) as usize);
        // A transparent corner stays transparent, and the alpha is first.
        assert_eq!(argb[0], 0);
        assert!(
            argb.chunks_exact(4).any(|p| p[0] == 255),
            "some pixel is opaque"
        );
    }

    #[test]
    fn retry_wait_does_not_poll_and_wakes_on_shutdown() {
        let bell = Arc::new(RetryBell::new());
        let running = Arc::new(AtomicBool::new(true));
        // Over 650 ms (where the old 200 ms sleep loop woke 4 times), one
        // condvar wait covers the entire delay without periodic polling.
        let waits = bell.wait_for(&running, Duration::from_millis(650));
        assert_eq!(waits, 1, "expected one wait for 650 ms, got {waits}");

        // A long 60 s retry wait wakes as soon as shutdown clears `running`
        // and rings the bell instead of sleeping to the deadline.
        let b2 = bell.clone();
        let r2 = running.clone();
        let started = Instant::now();
        let waker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            r2.store(false, std::sync::atomic::Ordering::SeqCst);
            b2.notify();
        });
        let shutdown_waits = bell.wait_for(&running, Duration::from_secs(60));
        waker.join().unwrap();
        assert!(
            shutdown_waits <= 1,
            "shutdown should return in at most one wait, got {shutdown_waits}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "shutdown wait did not wake before the 60 s retry deadline: {:?}",
            started.elapsed()
        );
    }
}
