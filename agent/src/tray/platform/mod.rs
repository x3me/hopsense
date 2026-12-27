//! The tray's platform layer: everything that is not the event loop lives
//! here, and each backend supplies only its loop.
//!
//! - `tao_loop`: Windows and macOS, on the tao event loop. The status item
//!   is built inside that loop, which macOS requires.
//! - `ksni_tray`: Linux behind the `tray-linux` feature, speaking
//!   StatusNotifierItem over D-Bus with no GTK and no C libraries.
//! - `mac_probe`: macOS only, and only ever asked what the system made of
//!   the item.
//! - `mac_reopen`: macOS only, the "opened again" event, taken from
//!   AppKit by a handler of our own so it never enters tao.
//!
//! Both draw the same pure model (`tray::model`), the same arc gauge and
//! the same row icons (`tray::row_icons`), and answer a click through the
//! same [`handle_action`]; the tao loop drives `Ui`, refreshed by setting
//! text rather than rebuilding, and the Linux one `ksni_tray::HopTray`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_os = "linux"))]
use std::time::Instant;

use hopsense_core::weburl::Target;

// An item that can carry a picture, on both toolkits: the Score row's gauge
// and the hops' dots (`tray::row_icon`). Windows used the plain item until
// 2026-09-14; muda draws an `IconMenuItem`'s image there too, at the
// menu's small-icon size.
#[cfg(not(target_os = "linux"))]
use tray_icon::menu::IconMenuItem as MenuItem;
#[cfg(not(target_os = "linux"))]
use tray_icon::menu::{Menu, PredefinedMenuItem};
#[cfg(not(target_os = "linux"))]
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};

use super::Action;
use super::Caps;
#[cfg(not(target_os = "linux"))]
use super::icon::{Appearance, Mark, render};
use super::panel::PanelProcess;
#[cfg(not(target_os = "linux"))]
use super::{Model, RowIcon, mark_of, model, row_icons, title};
use crate::config::AgentConfig;
use crate::control::Shared;
use crate::daemon::{AGENT_VERSION, Daemon, PAUSE_S};

#[cfg(all(target_os = "linux", feature = "tray-linux"))]
mod ksni_tray;

#[cfg(all(target_os = "linux", feature = "tray-linux"))]
pub(crate) fn wake_shutdown() {
    ksni_tray::wake_shutdown();
}

#[cfg(not(all(target_os = "linux", feature = "tray-linux")))]
pub(crate) fn wake_shutdown() {}
#[cfg(target_os = "macos")]
mod mac_dialog;
#[cfg(target_os = "macos")]
mod mac_menu;
#[cfg(target_os = "macos")]
mod mac_probe;
#[cfg(target_os = "macos")]
mod mac_reopen;
#[cfg(any(windows, target_os = "macos"))]
mod tao_loop;

/// A copy opened from its disk image or a translocated folder offers to
/// move itself to Applications (`macinstall`, 2026-10-06). `true` when it
/// was moved and this process should end: the moved copy opens once it has,
/// and the disk image is ejected.
#[cfg(target_os = "macos")]
pub fn offer_move(brand: &str) -> bool {
    use crate::macinstall::{Place, hand_over, move_bundle, place_of, read_only};
    let Some(bundle) = std::env::current_exe()
        .ok()
        .and_then(|e| crate::macbundle::bundle_of(&e))
    else {
        return false;
    };
    let home = dirs::home_dir();
    let (from, volume) = match place_of(&bundle.root, home.as_deref()) {
        Place::Volume(v) if read_only(&v) => ("its disk image", Some(v)),
        Place::Translocated => ("the folder it was downloaded to", None),
        _ => return false,
    };
    let yes = mac_dialog::confirm(
        &format!("Move {brand} to Applications?"),
        &format!(
            "{brand} is running from {from}, so it cannot update itself or start when you \
             log in. Move it to your Applications folder? It keeps its connection and history."
        ),
        "Move to Applications",
        "Not now",
    );
    if yes != Some(true) {
        log::info!("move to Applications: not now");
        return false;
    }
    match move_bundle(&bundle, home.as_deref()) {
        Ok(dest) => match hand_over(&dest, volume.as_deref()) {
            Ok(()) => {
                log::info!(
                    "moved to {}; it opens once this copy has quit",
                    dest.display()
                );
                true
            }
            Err(e) => {
                mac_dialog::inform(
                    &format!("{brand} was moved"),
                    &format!("Open it from {}. ({e})", dest.display()),
                );
                false
            }
        },
        Err(why) => {
            mac_dialog::inform(&format!("{brand} could not be moved"), &why);
            false
        }
    }
}

/// The size to draw at before the item exists to be asked.
///
/// macOS: `tray-icon` scales the image to 18 points, so 36 is that at 2×,
/// which is what nearly every Mac in service has. The real number comes
/// from [`mac_probe::look`] a moment later, off the window the item was
/// actually placed in. Linux sends every size a bar may draw
/// (`ksni_tray::SIZES`) and asks none.
#[cfg(target_os = "macos")]
const FALLBACK_ICON_SIZE: u32 = 36;
#[cfg(windows)]
const FALLBACK_ICON_SIZE: u32 = 32;

/// The size to draw the mark at, in device pixels: the platform's own
/// metric where it has one, the fallback where it does not. Never a
/// constant baked in for one platform.
#[cfg(not(target_os = "linux"))]
pub fn icon_size() -> u32 {
    #[cfg(windows)]
    {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
        // SAFETY: no preconditions; 0 means the metric is unavailable,
        // which falls through to the default below.
        let n = unsafe { GetSystemMetrics(SM_CXSMICON) };
        if n >= 8 {
            return (n as u32).min(256);
        }
    }
    FALLBACK_ICON_SIZE
}

/// Which bar the mark is being drawn on, asked of the system.
///
/// The mark is not a template image — the band's colour is the whole
/// point of it — so it has to know whether it is landing on a dark strip
/// or a near-white one. Windows keeps that in one registry value; the
/// taskbar follows `SystemUsesLightTheme`, which is a different setting
/// from the one applications follow, and it is the taskbar's that decides
/// what is behind a tray icon.
///
/// Dark on anything unreadable: both desktops ship a dark bar by default,
/// and the dark palette is the one the design page draws.
#[cfg(not(target_os = "linux"))]
pub fn appearance() -> Appearance {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
        use windows::core::w;
        let mut value: u32 = 0;
        let mut size = std::mem::size_of::<u32>() as u32;
        // SAFETY: the two paths are static wide literals; the buffer and
        // its length describe the same `u32`, which is what
        // `RRF_RT_REG_DWORD` asks for.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("SystemUsesLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some(std::ptr::from_mut(&mut value).cast()),
                Some(&mut size),
            )
        };
        if rc == ERROR_SUCCESS && value == 1 {
            return Appearance::Light;
        }
    }
    Appearance::Dark
}

/// The menu, plus a handle on every item so a refresh can set its text.
/// Rebuilding closes an open menu under the user's cursor, so the menu is
/// built once per shape and only its labels change afterwards.
#[cfg(not(target_os = "linux"))]
pub struct MenuHandles {
    pub menu: Menu,
    items: Vec<MenuItem>,
    /// What was actually applied to those items, in order. The toolkit's
    /// own state cannot be read back, so this is the bookkeeping.
    applied: MenuPlan,
}

/// What the menu should be: the items in order, their labels and which of
/// them are clickable. No toolkit in it, deliberately.
///
/// Every rule worth a test lives here rather than in the code that talks to
/// muda, because on macOS a `muda::Menu` can only exist on the main thread
/// and `cargo test` runs each test on a worker: a test that built a real
/// menu panicked before it could assert anything, which is how the tray
/// bugs of 2026-09-08 reached a Mac in the first place.
#[cfg(not(target_os = "linux"))]
#[derive(Clone, Debug, PartialEq)]
pub struct MenuPlan {
    pub actions: Vec<Action>,
    pub labels: Vec<String>,
    pub enabled: Vec<bool>,
    /// The picture beside each row, by what it shows rather than by its
    /// pixels, so a refresh redraws a row only when its picture changed.
    pub icons: Vec<Option<RowIcon>>,
    /// The rows written otherwise than the toolkit writes them (macOS).
    pub styles: Vec<Option<RowStyle>>,
}

/// A row in bold, at this size in points and in this colour.
#[cfg(not(target_os = "linux"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowStyle {
    pub size: u8,
    pub rgb: [u8; 3],
}

/// The Score row in the band's colour, and an update that waits in the
/// colour of how much it matters. Only AppKit's menus take a style.
#[cfg(not(target_os = "linux"))]
fn row_style(action: Action, m: &Model, on: Appearance) -> Option<RowStyle> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let palette = super::icon::palette(on);
    let (size, rgb) = match action {
        Action::Score => (
            16,
            m.score
                .map(|n| super::icon::band_colour(n, on))
                .unwrap_or(palette.ink),
        ),
        Action::Update if m.update_required => (13, palette.bad),
        Action::Update if m.update_available => (13, palette.warn),
        _ => return None,
    };
    Some(RowStyle { size, rgb })
}

#[cfg(not(target_os = "linux"))]
pub fn menu_plan(m: &Model, on: Appearance) -> MenuPlan {
    MenuPlan {
        actions: m.items.iter().map(|i| i.action).collect(),
        labels: m.items.iter().map(|i| i.label.clone()).collect(),
        enabled: m.items.iter().map(enabled_for).collect(),
        icons: row_icons(m, on),
        styles: m.items.iter().map(|i| row_style(i.action, m, on)).collect(),
    }
}

/// The appearance of the menu itself, which is not always the bar's.
///
/// macOS draws its menus in the system appearance, so the one reading
/// serves both. A Win32 popup menu is drawn light unless the process opts
/// into dark menus through an undocumented uxtheme call, which neither
/// `tray-icon` nor `muda` makes, so the menu is light even under a dark
/// taskbar `[I]`: the pictures take the light palette there, which also
/// keeps enough contrast on a dark menu should that ever change.
#[cfg(not(target_os = "linux"))]
fn menu_appearance() -> Appearance {
    #[cfg(target_os = "macos")]
    {
        mac_probe::system_appearance()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Appearance::Light
    }
}

/// Where a plan is carried out. The real one sets muda items; the test one
/// records what it was asked to do.
#[cfg(not(target_os = "linux"))]
pub trait MenuSink {
    fn set_text(&mut self, i: usize, text: &str);
    fn set_enabled(&mut self, i: usize, on: bool);
    fn set_icon(&mut self, i: usize, icon: Option<RowIcon>);
    /// `text` is the row's label, which the toolkit already has.
    fn set_style(&mut self, i: usize, text: &str, style: Option<RowStyle>);
}

/// Apply `next` to whatever `applied` describes. `false` when the shape
/// changed (an item appeared, vanished or moved) and the caller must
/// rebuild instead.
///
/// Both the label and the enabled flag are applied: the item set does not
/// change between unenrolled and enrolled, so a refresh that set only the
/// text left "Open dashboard" greyed for the life of the process, since it
/// was born disabled from the snapshot published before the first tick.
#[cfg(not(target_os = "linux"))]
pub fn apply_plan(applied: &mut MenuPlan, next: &MenuPlan, sink: &mut impl MenuSink) -> bool {
    if applied.actions != next.actions {
        return false;
    }
    for i in 0..next.actions.len() {
        let relabelled = applied.labels[i] != next.labels[i];
        if relabelled {
            sink.set_text(i, &next.labels[i]);
            applied.labels[i].clone_from(&next.labels[i]);
        }
        if applied.enabled[i] != next.enabled[i] {
            sink.set_enabled(i, next.enabled[i]);
            applied.enabled[i] = next.enabled[i];
        }
        if applied.icons[i] != next.icons[i] {
            sink.set_icon(i, next.icons[i]);
            applied.icons[i] = next.icons[i];
        }
        if applied.styles[i] != next.styles[i] || (relabelled && next.styles[i].is_some()) {
            sink.set_style(i, &next.labels[i], next.styles[i]);
            applied.styles[i] = next.styles[i];
        }
    }
    true
}

/// Whether an item is clickable. One place, because the refresh has to
/// agree with the build: About is an information line everywhere except
/// Windows, where it opens a message box.
#[cfg(not(target_os = "linux"))]
fn enabled_for(item: &super::Item) -> bool {
    // The one item the model marks disabled and the platform enables: it is
    // an information line in the model, and a row that opens a window has
    // to be clickable. There is no platform test here because there is no
    // longer a platform question — `model` emits the row only where
    // `Caps::about_window` says clicking it does something.
    item.enabled || item.action == Action::About
}

#[cfg(not(target_os = "linux"))]
pub fn build_menu(m: &Model) -> MenuHandles {
    let menu = Menu::new();
    let plan = menu_plan(m, menu_appearance());
    let mut items = Vec::new();
    for (i, (item, rule)) in m.items.iter().zip(super::rules_above(&m.items)).enumerate() {
        // Two rules: one under the verdict, one above the actions.
        if rule {
            let _ = menu.append(&PredefinedMenuItem::separator());
        }
        let mi = MenuItem::with_id(
            item.action.id(),
            &item.label,
            plan.enabled[i],
            muda_icon(plan.icons[i]),
            None,
        );
        let _ = menu.append(&mi);
        items.push(mi);
    }
    let mut sink = MudaSink {
        items: &mut items,
        menu: &menu,
    };
    for (i, style) in plan.styles.iter().enumerate() {
        if style.is_some() {
            sink.set_style(i, &plan.labels[i], *style);
        }
    }
    MenuHandles {
        menu,
        items,
        applied: plan,
    }
}

/// A row picture as the toolkit takes it. Full colour, not a template
/// image: the colour is what the picture says. `None` for a row without
/// one, and for pixels the toolkit refused, which leaves the row a label.
#[cfg(not(target_os = "linux"))]
fn muda_icon(icon: Option<RowIcon>) -> Option<tray_icon::menu::Icon> {
    let icon = icon?;
    let px = super::ROW_ICON_PX;
    tray_icon::menu::Icon::from_rgba(icon.rgba(), px, px).ok()
}

#[cfg(not(target_os = "linux"))]
struct MudaSink<'a> {
    items: &'a mut [MenuItem],
    menu: &'a Menu,
}

#[cfg(not(target_os = "linux"))]
impl MenuSink for MudaSink<'_> {
    fn set_text(&mut self, i: usize, text: &str) {
        self.items[i].set_text(text);
    }
    fn set_enabled(&mut self, i: usize, on: bool) {
        self.items[i].set_enabled(on);
    }
    fn set_icon(&mut self, i: usize, icon: Option<RowIcon>) {
        self.items[i].set_icon(muda_icon(icon));
    }
    fn set_style(&mut self, _i: usize, text: &str, style: Option<RowStyle>) {
        #[cfg(target_os = "macos")]
        mac_menu::style(self.menu, text, style);
        #[cfg(not(target_os = "macos"))]
        let _ = (self.menu, text, style);
    }
}

/// Carry `m` to the live menu. `false` when the shape changed and the menu
/// must be rebuilt. Every decision is in `apply_plan`; this only holds the
/// toolkit end of it.
#[cfg(not(target_os = "linux"))]
fn refresh_menu(handles: &mut MenuHandles, m: &Model) -> bool {
    let next = menu_plan(m, menu_appearance());
    let mut sink = MudaSink {
        items: &mut handles.items,
        menu: &handles.menu,
    };
    apply_plan(&mut handles.applied, &next, &mut sink)
}

#[cfg(windows)]
fn show_about(text: &str, title: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK, MessageBoxW};
    use windows::core::HSTRING;
    let text = HSTRING::from(text);
    let title = HSTRING::from(title);
    // SAFETY: both strings outlive the call; no window handle is needed.
    unsafe {
        MessageBoxW(None, &text, &title, MB_OK | MB_ICONINFORMATION);
    }
}

#[cfg(not(windows))]
fn show_about(_text: &str, _title: &str) {}

/// Ask a yes-or-no question in the platform's own dialog: `true` only for
/// an explicit yes. The Windows dialog's buttons are its own OK and Cancel,
/// with Cancel the default, so Enter does not leave a service.
#[cfg(windows)]
fn confirm(title: &str, text: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        IDOK, MB_DEFBUTTON2, MB_ICONWARNING, MB_OKCANCEL, MB_SETFOREGROUND, MessageBoxW,
    };
    use windows::core::HSTRING;
    let text = HSTRING::from(format!("{text}\n\nChoose OK to leave."));
    let title = HSTRING::from(title);
    // SAFETY: both strings outlive the call; no window handle is needed.
    unsafe {
        MessageBoxW(
            None,
            &text,
            &title,
            MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SETFOREGROUND,
        ) == IDOK
    }
}

#[cfg(target_os = "macos")]
fn confirm(title: &str, text: &str) -> bool {
    mac_dialog::confirm(title, text, "Leave", "Cancel").unwrap_or_else(|| {
        log::warn!("leave: not on the main thread; no dialog, nothing done");
        false
    })
}

/// Say how a leave the tray asked for went, once, in the platform's own
/// dialog. Linux never gets here: its tray has no dialog and the panel says.
#[cfg(windows)]
fn tell(title: &str, text: &str) {
    show_about(text, title);
}

#[cfg(target_os = "macos")]
fn tell(title: &str, text: &str) {
    mac_dialog::inform(title, text);
}

/// "Leave this service", clicked: ask in the tray's own dialog and hand the
/// loop the request. Nothing leaves on the click alone. Offered only where
/// there is a dialog ([`super::leave_in_menu`]); on Linux, Leave is in the
/// panel's Settings, which asks and hands the loop the request itself.
fn leave_from_tray(shared: &Shared, caps: Caps) {
    let snap = shared.snapshot();
    if !snap.enrolled || snap.leaving || !super::leave_in_menu(caps) {
        return;
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let (title, text) = super::leave_confirmation(&snap);
        if confirm(&title, &text) {
            log::info!("leave: confirmed in the tray's dialog");
            shared.request_leave();
        } else {
            log::info!("leave: cancelled");
        }
    }
    // `Caps::detect` never says there is a dialog here.
    #[cfg(not(any(windows, target_os = "macos")))]
    log::warn!("leave: this build has no dialog; Leave is in the panel's Settings");
}

/// Everything the platform will say about the item it gave us: the
/// rectangle both desktops report, and on macOS what AppKit says about the
/// status item itself. "It was created" is not evidence that anything is
/// on screen, and twice it was read as if it were.
///
/// `settled` is false while the bar may not have laid the item out yet, so
/// an empty rectangle is reported as normal rather than as a finding. A
/// launch on two healthy Macs printed a zero rectangle at creation and a
/// real one by ten seconds, and the alarming wording on that first line
/// cost a round.
#[cfg(not(target_os = "linux"))]
fn item_report(tray: &TrayIcon, settled: bool) -> String {
    let rect = format!("rect {}", rect_report(tray, settled));
    #[cfg(target_os = "macos")]
    {
        format!("{rect}; {}", mac_probe::report(tray))
    }
    #[cfg(not(target_os = "macos"))]
    {
        rect
    }
}

/// The rectangle the item occupies, as the tray crate reports it. On macOS
/// this is the button's window frame, so a zero size means the menu bar
/// has laid out nothing for the item.
#[cfg(not(target_os = "linux"))]
fn rect_report(tray: &TrayIcon, settled: bool) -> String {
    let laid_out = match tray.rect() {
        Some(r) if r.size.width > 0 && r.size.height > 0 => {
            return format!(
                "{}x{} at ({:.0}, {:.0})",
                r.size.width, r.size.height, r.position.x, r.position.y
            );
        }
        Some(_) => "zero-sized: the platform knows the item and gives it no space",
        None => "none: the platform reports no rectangle for it",
    };
    if settled {
        laid_out.to_string()
    } else {
        "not laid out yet (normal at creation)".to_string()
    }
}

/// The item's picture, and never `None` without saying so.
///
/// A tray item with no icon and no title is invisible: the process runs,
/// the log is clean, and nothing appears in the menu bar. That happened on
/// macOS, so both halves are covered here — a failed arc falls back to a
/// plain disc, and every failure is logged with the size that produced it.
#[cfg(not(target_os = "linux"))]
fn icon_for(mark: Mark, size: u32, on: Appearance) -> Option<Icon> {
    // `render` never draws below 8 px, so ask for what it will give:
    // a length that disagrees with the width is the one way `from_rgba`
    // fails for pixels we produced ourselves.
    let size = size.max(8);
    match Icon::from_rgba(render(mark, size, on), size, size) {
        Ok(icon) => Some(icon),
        Err(e) => {
            log::warn!("tray: the mark at {size}px was refused ({e}); drawing a plain disc");
            match Icon::from_rgba(crate::tray::icon::disc(mark, size, on), size, size) {
                Ok(icon) => Some(icon),
                Err(e) => {
                    log::error!(
                        "tray: even a plain disc at {size}px was refused ({e}); \
                         the item will show its title alone"
                    );
                    None
                }
            }
        }
    }
}

/// The operating system's launcher: the default browser for a web
/// address, and for anything else whatever the platform associates with
/// it. Nothing calls this directly; every address reaches it through
/// [`crate::weblaunch::launch_with`], which holds it to the launch policy.
///
/// Detached: the call returns once the launcher has started, never when it
/// is done. A default browser that asks which browser to use (Omarchy's
/// browser picker waits up to five minutes for a choice), or one that stays
/// in the foreground, held the tray's thread for as long, and the menu with
/// it; the panel froze the same way (2026-09-27). A launcher that fails
/// after it started says so itself; only one that cannot start is an error
/// here.
#[cfg(not(target_os = "linux"))]
fn system_opener(url: &str) -> std::io::Result<()> {
    open::that_detached(url)
}

/// On Linux the browser must start outside the agent's systemd unit, or it
/// lives in the unit's control group and dies with the next restart, and
/// runs under the unit's restrictions (2026-10-08, a Chromium that could
/// not open its profile): the portal first, then a user service, then
/// `xdg-open` (`crate::weblaunch::linux`). On a thread of its own, because
/// the portal may take seconds to start and the tray must not wait for it;
/// what happened is logged there, by reason, never with the address.
#[cfg(target_os = "linux")]
fn system_opener(url: &str) -> std::io::Result<()> {
    let url = url.to_string();
    std::thread::Builder::new()
        .name("open-url".into())
        .spawn(move || {
            let _ = crate::weblaunch::linux::open(&url);
        })
        .map(|_| ())
}

/// The Local Network pane of System Settings.
#[cfg(target_os = "macos")]
const LOCAL_NETWORK_SETTINGS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork";

/// "Allow router access…" (design/blocked-and-no-network.md): say why,
/// then either reopen the app the way a person opening it would, so macOS
/// can ask, or open the Local Network pane for a Mac that already said no.
/// macOS lists an app there only after it has asked, so reopening comes
/// first. Returns true when this process should quit for the reopen.
#[cfg(target_os = "macos")]
fn allow_router(brand: &str, opener: &mut dyn FnMut(&str) -> std::io::Result<()>) -> bool {
    let (title, message) = super::allow_router_dialog(brand);
    match mac_dialog::confirm(
        &title,
        &message,
        &format!("Reopen {brand}"),
        "Open Settings",
    ) {
        Some(true) => match reopen_when_gone() {
            Ok(()) => true,
            Err(e) => {
                log::warn!("allow-router: reopen: {e}");
                false
            }
        },
        Some(false) => {
            if let Err(e) = opener(LOCAL_NETWORK_SETTINGS) {
                log::warn!("allow-router: settings: {e}");
            }
            false
        }
        None => false,
    }
}

/// Only macOS asks per app; the menu offers the item nowhere else.
#[cfg(not(target_os = "macos"))]
fn allow_router(_brand: &str, _opener: &mut dyn FnMut(&str) -> std::io::Result<()>) -> bool {
    log::warn!("allow-router: this platform does not ask per app");
    false
}

/// Launch this app again through LaunchServices once this process has
/// gone. A detached shell waits for this PID to exit (bounded, 30 s), then
/// `open`s the bundle: a launch macOS treats as the person opening the app,
/// which it can put its local-network question on. It says `run`, as the
/// login item does, so the new copy starts as quietly as this one ends: a
/// bare launch is a person's, and shows a window. Should the job be
/// running again first, `open` asks it to show its window instead.
#[cfg(target_os = "macos")]
fn reopen_when_gone() -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    let exe = std::env::current_exe()?;
    let bundle = crate::macbundle::bundle_of(&exe)
        .ok_or_else(|| std::io::Error::other("not running from an app bundle"))?;
    Command::new("/bin/sh")
        .arg("-c")
        .arg(REOPEN_SCRIPT)
        .arg(&bundle.root)
        .arg(std::process::id().to_string())
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

/// [`reopen_when_gone`]'s shell: `$0` the bundle, `$1` this process.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const REOPEN_SCRIPT: &str = r#"i=0; while kill -0 "$1" 2>/dev/null && [ $i -lt 150 ]; do sleep 0.2; i=$((i+1)); done; exec /usr/bin/open "$0" --args run"#;

/// Open a sink-supplied address for a device enrolled with `sink`, if the
/// policy allows it. A refusal or a failure is logged by reason only.
fn open_url(
    target: Target,
    url: &str,
    sink: Option<&str>,
    opener: &mut dyn FnMut(&str) -> std::io::Result<()>,
) {
    let _ = crate::weblaunch::launch_with(target, url, sink, opener);
}

/// "Download a report" where no panel can open to choose the hours in (no
/// WebView2 on Windows 10, no WebKitGTK on Linux): the last hour's report
/// file, saved to Downloads, and a notification that says where, so the
/// click is never answered by nothing. Read from the state directory the
/// loop writes; the store is in WAL mode, so this reader does not disturb
/// the measurement loop.
fn download_report(state_dir: &Path) {
    use crate::desktop::Notifier;
    let saved = dirs::download_dir()
        .filter(|d| d.is_dir())
        .ok_or_else(|| "There is no Downloads folder to save it in.".to_owned())
        .and_then(|dir| {
            let file = crate::report_file(state_dir, hopsense_core::reportfile::HOURS[0])?;
            hopsense_core::reportfile::save_in(&file, &dir)
        });
    match saved {
        Ok(path) => {
            log::info!("report: saved {}", path.display());
            crate::desktop::SystemNotifier.show(
                "Report saved",
                &format!(
                    "{}\nYour provider can open it at hopsense.net/report.",
                    path.display()
                ),
            );
        }
        Err(e) => {
            log::warn!("report: not saved: {e}");
            crate::desktop::SystemNotifier.show("Report not saved", &e);
        }
    }
}

/// What the clipboard holds, for the enrolment dialog to offer. Read once,
/// at the moment the dialog opens, and shown only to the person whose
/// clipboard it is. A failure is nothing to report: an empty field is a
/// perfectly good dialog.
#[cfg(target_os = "macos")]
fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new()
        .and_then(|mut c| c.get_text())
        .ok()
        .filter(|t| !t.trim().is_empty() && t.len() <= 4096)
}

/// Ask for an enrolment code and enrol with it.
///
/// The whole point of the item: on macOS this is the only way in that
/// does not involve a terminal. It runs on the main thread, inside the
/// menu handler, because AppKit is modal here — the loop keeps measuring
/// on its own thread throughout.
#[cfg(target_os = "macos")]
fn enrol_from_dialog(shared: &Shared, state_dir: &Path, brand: &str) {
    use crate::enroldialog::{self, Outcome};
    let Some(mut prompt) = mac_dialog::AppKitPrompt::new(brand) else {
        log::warn!("enrol: not on the main thread; no dialog");
        return;
    };
    let clipboard = clipboard_text();
    match enroldialog::run(
        &mut prompt,
        state_dir,
        brand,
        clipboard.as_deref(),
        // A build with a sink compiled in can take a bare code; without
        // one the dialog says to paste the whole link instead.
        Some(crate::config::brand().default_sink.as_str()).filter(|s| !s.is_empty()),
    ) {
        Outcome::Enrolled(done) => {
            // The menu must be right on this click, not on the loop's
            // next publication a couple of seconds later.
            shared.mark_enrolled(
                &done.device_id,
                &done.sink,
                &done.tenant,
                done.dashboard_url.as_deref(),
            );
            // And the measurement loop must pick up the new identity
            // rather than staying unenrolled until the process restarts.
            shared.request_identity_reload();
            log::info!(
                "enrolled from the tray as {} with {}",
                done.device_id,
                done.tenant
            );
            // Once, here, so the person sees their own page immediately.
            if let Some(url) = &done.dashboard_url {
                open_url(
                    Target::Dashboard,
                    url,
                    Some(done.sink.as_str()),
                    &mut system_opener,
                );
            }
        }
        Outcome::Cancelled => log::info!("enrol: cancelled"),
        Outcome::Failed(why) => log::warn!("enrol: {why}"),
    }
}

/// What a menu action does, for whichever backend received it. Returns
/// `true` when the agent should quit. Shared so the two backends cannot
/// drift on what a click means.
pub fn handle_action(
    action: Option<Action>,
    shared: &Shared,
    running: &AtomicBool,
    state_dir: &Path,
    brand: &str,
    caps: Caps,
    panel: &mut PanelProcess,
) -> bool {
    handle_action_with(
        action,
        shared,
        running,
        state_dir,
        brand,
        caps,
        panel,
        &mut system_opener,
    )
}

/// [`handle_action`] with the launcher passed in, so a test can click
/// "Open dashboard" and "Update available" on hostile addresses and see
/// that nothing is handed to it.
#[allow(clippy::too_many_arguments)]
fn handle_action_with(
    action: Option<Action>,
    shared: &Shared,
    running: &AtomicBool,
    state_dir: &Path,
    brand: &str,
    caps: Caps,
    panel: &mut PanelProcess,
    opener: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> bool {
    let now = hopsense_core::probe::wall_now();
    let snap = shared.snapshot();
    match action {
        Some(Action::Enrol) => {
            #[cfg(target_os = "macos")]
            enrol_from_dialog(shared, state_dir, brand);
            // Elsewhere the panel's Connect (2026-10-24); the menu offers
            // the item only with a panel (`tray::Caps::panel`).
            #[cfg(not(target_os = "macos"))]
            if caps.panel {
                panel.open_at(state_dir, &crate::config::brand(), super::panel::AT_CONNECT);
            } else {
                log::warn!("enrol: this build has no dialog; use `hopsense-agent enrol`");
            }
        }
        Some(Action::Panel | Action::Score) => panel.open(state_dir, &crate::config::brand()),
        Some(Action::OpenDashboard) => {
            if let Some(u) = &snap.dashboard_url {
                open_url(Target::Dashboard, u, snap.sink.as_deref(), opener);
            }
        }
        Some(Action::DownloadReport) => {
            if caps.panel {
                panel.open_at(
                    state_dir,
                    &crate::config::brand(),
                    super::panel::AT_DOWNLOAD,
                );
            } else {
                download_report(state_dir);
            }
        }
        Some(Action::Pause) => shared.pause_for(now, PAUSE_S),
        Some(Action::Resume) => shared.resume(),
        Some(Action::Update) => {
            // Where the agent can install itself — macOS through the signed
            // helper, Linux in-process since 2026-09-21 — it does, and the
            // download page is what is left for a platform that cannot.
            if super::update::can_install(super::update::available(), snap.update_origin.as_deref())
            {
                // macOS: the loop installs, with no window
                // (design/updates.md), and with nothing newer
                // known it asks the sink first ("Check for updates"); its
                // "Updating to …" line reaches `live.json` and the panel,
                // and the menu folds it into the Quit row as it does
                // "Updated to …".
                #[cfg(target_os = "macos")]
                shared.request_update();
                #[cfg(not(target_os = "macos"))]
                if let Err(e) = super::update::launch(state_dir, snap.update_origin.as_deref()) {
                    show_about(&e, &format!("Update {brand}"));
                }
                return false;
            }
            // Held to the origin updates come from: the sink's, or with
            // no account the brand's (its website's download page).
            if let Some(u) = snap.update.as_ref().and_then(|u| u.download_url.clone()) {
                open_url(Target::Download, &u, snap.update_origin.as_deref(), opener);
            }
        }
        Some(Action::Leave) => leave_from_tray(shared, caps),
        Some(Action::About) => {
            let about = super::about_text(&snap, brand, AGENT_VERSION);
            log::info!("about: {}", about.replace('\n', " | "));
            show_about(&about, &format!("About {brand}"));
        }
        Some(Action::Quit) => {
            shared.quit();
            running.store(false, Ordering::SeqCst);
            wake_shutdown();
            return true;
        }
        Some(Action::AllowRouter) => {
            if allow_router(brand, opener) {
                shared.quit();
                running.store(false, Ordering::SeqCst);
                wake_shutdown();
                return true;
            }
        }
        Some(Action::CompatibilityStatus)
        | Some(Action::Experience)
        | Some(Action::HopNear)
        | Some(Action::HopIsp)
        | Some(Action::HopInternet)
        | Some(Action::RoundTrip)
        | Some(Action::Spark)
        | Some(Action::Updated)
        | Some(Action::Checking)
        | None => {}
    }
    false
}

/// Everything the two loops share: the icon, the menu and what a click
/// means. A backend calls [`Ui::refresh`] on its own cadence and
/// [`Ui::on_menu_event`] for each menu id it receives.
#[cfg(not(target_os = "linux"))]
pub struct Ui {
    tray: TrayIcon,
    handles: MenuHandles,
    current: Model,
    mark: Mark,
    size: u32,
    /// The bar the mark is drawn for. Read back from the platform on
    /// every tick, so switching the desktop to light and back redraws
    /// the mark rather than leaving a washed-out green on white.
    appearance: Appearance,
    last_title: String,
    /// When the item was built, and how many of the three readings have
    /// been logged (see `refresh`).
    created: Instant,
    probes: u8,
    /// macOS was hiding the item at startup and we asked for it back.
    /// Always false elsewhere; read on every platform by `reading`.
    unhidden: bool,
    /// The last rectangle published for the panel, and when. The panel is
    /// a separate process and cannot ask the toolkit where our icon is.
    anchor: Option<(super::anchor::Rect, f64)>,
    /// How many of the six design states the `HOPSENSE_TRAY_SHOT` walk has
    /// put on the bar and photographed. `None` when the variable is unset,
    /// which is every shipped run.
    shot_walk: Option<usize>,
    brand: String,
    state_dir: PathBuf,
    shared: Arc<Shared>,
    running: Arc<AtomicBool>,
    /// What this build and this install can do. Read once: neither answer
    /// can change while the process lives.
    caps: Caps,
    /// The panel this agent has open, if any.
    panel: PanelProcess,
    /// A person opened the app, or opened it again while it runs (macOS):
    /// when, and how, until a tick shows the window that answers it.
    open_asked: Option<(Instant, &'static str)>,
    pub quitting: bool,
}

/// How long a person's opening waits for the item's first place on the
/// bar before the details window opens anyway, in the corner the panel
/// falls back to (`Ui::open_if_asked`).
#[cfg(not(target_os = "linux"))]
const OPEN_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(not(target_os = "linux"))]
impl Ui {
    /// Build the tray. `None` when there is no desktop to draw on, which
    /// is not an error: the caller stays headless.
    pub fn new(
        shared: Arc<Shared>,
        running: Arc<AtomicBool>,
        state_dir: PathBuf,
        brand: String,
    ) -> Option<Ui> {
        // The loop publishes its first snapshot a tick from now, so the
        // enrolment details are read here for the first frame; without
        // them the menu is built as if unenrolled.
        let snapshot = super::seed_snapshot(shared.snapshot(), &state_dir);
        let caps = Caps::detect();
        // The one permission question notifications need (macOS), asked
        // as the app comes up, while someone is there to answer it.
        // Windows prepares earlier, before the measurement thread (main.rs).
        #[cfg(target_os = "macos")]
        crate::desktop::prepare(&state_dir);
        let current = model(&snapshot, &brand, AGENT_VERSION, caps);
        let handles = build_menu(&current);
        let size = icon_size();
        let appearance = appearance();
        let mark = mark_of(&snapshot, hopsense_core::probe::wall_now());
        let mut builder = TrayIconBuilder::new()
            .with_menu(Box::new(handles.menu.clone()))
            .with_tooltip(&current.tooltip)
            .with_menu_on_left_click(true);
        if let Some(icon) = icon_for(mark, size, appearance) {
            builder = builder.with_icon(icon);
        }
        let tray = match builder.build() {
            Ok(t) => t,
            Err(e) => {
                log::error!("tray: {e}; running headless");
                return None;
            }
        };
        let mut ui = Ui {
            tray,
            handles,
            current,
            mark,
            size,
            appearance,
            last_title: String::new(),
            created: Instant::now(),
            probes: 0,
            unhidden: false,
            anchor: None,
            shot_walk: std::env::var_os("HOPSENSE_TRAY_SHOT").map(|_| 0),
            brand,
            state_dir,
            shared,
            running,
            caps,
            panel: PanelProcess::default(),
            open_asked: None,
            quitting: false,
        };
        ui.set_title();
        // A status item macOS is hiding reports itself as created, carries
        // our image on its button, and occupies no space: the state a
        // person reaches by holding Command and dragging an item off the
        // menu bar, which macOS then remembers for the application. Ask
        // once, and let the later readings show whether it took.
        //
        // The asking is a debug line, because on a healthy launch it never
        // happens and the log should be three clean lines. The fact that
        // it happened rides on every reading instead, at info: once the
        // item is shown it reports `visible true` like any other, so
        // nothing else would record that we had to intervene.
        #[cfg(target_os = "macos")]
        {
            ui.unhidden = mac_probe::show_if_hidden(&ui.tray);
            if ui.unhidden {
                log::debug!(
                    "tray: macOS was hiding the item (Command-dragged off the bar at some point, or no room); asked it to show"
                );
            }
        }
        // Now that there is an item, ask it what the bar will actually
        // rasterise. Before this the size and the appearance are a
        // fallback: on macOS the image is scaled to 18 points whatever we
        // hand it, so a 1× menu bar squashed a 44 px drawing into 18 real
        // pixels and the mark came out as mush.
        if ui.fit_to_bar() {
            log::debug!(
                "tray: the bar wants {}px on a {:?} background; redrawn for it",
                ui.size,
                ui.appearance
            );
        }
        // What the item is, and what the platform makes of it. The second
        // half is the part that matters: "created" alone was printed by
        // three Macs with nothing in the menu bar, so the line carries the
        // platform's own account of the item, and `refresh` reads it again
        // at ten and sixty seconds.
        log::info!(
            "tray: item created; id {}, mark {}px, title {:?}, {} menu entries, {}",
            ui.tray.id().0,
            ui.size,
            ui.last_title,
            ui.current.items.len(),
            ui.reading(false)
        );
        Some(ui)
    }

    /// Put each of the six design states on the real bar in turn and
    /// write back what the bar made of it.
    ///
    /// `HOPSENSE_TRAY_SHOT` names a directory; without it this is a
    /// `None` and costs one branch a second. It exists because the tray
    /// has now cost four rounds of bugs that a single look would have
    /// caught, and because a menu bar cannot be photographed from a
    /// remote shell — `mac_probe::snapshot` explains why reading the
    /// button back is the closer question anyway.
    ///
    /// Returns the mark this tick should show, so the walk overrides the
    /// live one until it has been all the way round.
    fn shot_walk(&mut self) -> Option<Mark> {
        let dir = std::env::var_os("HOPSENSE_TRAY_SHOT")?;
        let step = self.shot_walk?;
        let states = crate::tray::icon::design_states();
        // The picture is taken of what the *previous* tick set, because
        // the bar has had a tick to lay that one out by now. That is also
        // why the walk runs one tick past the last state rather than
        // stopping on it: otherwise the sixth is set and never seen.
        if let Some(prev) = step.checked_sub(1).and_then(|i| states.get(i)) {
            let path = std::path::Path::new(&dir).join(format!(
                "{}-{}px-{}.png",
                prev.0,
                self.size,
                match self.appearance {
                    Appearance::Dark => "dark",
                    Appearance::Light => "light",
                }
            ));
            #[cfg(target_os = "macos")]
            match mac_probe::snapshot(&self.tray, &path) {
                Ok(()) => log::info!("tray: wrote {}", path.display()),
                Err(e) => log::warn!("tray: no picture of {}: {e}", prev.0),
            }
            #[cfg(not(target_os = "macos"))]
            log::warn!(
                "tray: {} cannot be read back on this platform",
                path.display()
            );
        }
        match states.get(step) {
            Some((name, mark)) => {
                self.shot_walk = Some(step + 1);
                log::info!("tray: showing {name} for the shot walk");
                Some(*mark)
            }
            None => {
                self.shot_walk = None;
                log::info!("tray: the shot walk is done; back to the live mark");
                None
            }
        }
    }

    /// Publish the item's rectangle for the panel to hang under.
    ///
    /// Cheap and quiet: `anchor::due` decides, and a failure is one
    /// warning rather than a line a second, because a panel with no
    /// anchor falls back to the platform's tray corner and still opens.
    fn publish_anchor(&mut self, now: f64) {
        let Some(r) = self.tray.rect() else {
            return;
        };
        let rect = super::anchor::Rect {
            x: r.position.x,
            y: r.position.y,
            w: f64::from(r.size.width),
            h: f64::from(r.size.height),
        };
        if !super::anchor::due(self.anchor, rect, now) {
            return;
        }
        match super::anchor::write(&self.state_dir, rect, now) {
            Ok(()) => self.anchor = Some((rect, now)),
            Err(e) => {
                // Once: the next tick would say the same thing.
                if self.anchor.is_none() {
                    log::warn!("tray: could not publish the panel's anchor: {e}");
                }
                self.anchor = Some((rect, now));
            }
        }
    }

    /// What the bar will actually draw: how many device pixels the image
    /// becomes, and whether the strip behind it is dark or light. macOS
    /// can be asked directly once the item exists; elsewhere it is the
    /// system metric and the theme setting.
    fn bar_wants(&self) -> (u32, Appearance) {
        #[cfg(target_os = "macos")]
        if let Some(look) = mac_probe::look(&self.tray) {
            return look;
        }
        (icon_size(), appearance())
    }

    /// Redraw the mark if the bar has changed its mind about the size or
    /// the appearance. `true` when it did.
    fn fit_to_bar(&mut self) -> bool {
        let (size, appearance) = self.bar_wants();
        if size == self.size && appearance == self.appearance {
            return false;
        }
        self.size = size;
        self.appearance = appearance;
        if let Some(icon) = icon_for(self.mark, size, appearance) {
            let _ = self.tray.set_icon(Some(icon));
        }
        true
    }

    /// macOS draws a title beside the icon. Windows ignores it, and a
    /// Linux AppIndicator has no room for one either, so both carry the
    /// index in the tooltip's lines instead.
    fn set_title(&mut self) {
        if !cfg!(target_os = "macos") {
            return;
        }
        let t = title(&self.shared.snapshot(), &self.brand);
        if t != self.last_title {
            log::debug!("tray: title {:?} -> {t:?}", self.last_title);
            self.tray.set_title(Some(&t));
            self.last_title = t;
        }
    }

    /// Redraw whatever changed since the last tick.
    pub fn refresh(&mut self) {
        // A dismissed panel is reaped here rather than at the next click,
        // so it never sits in the process table as a zombie.
        self.panel.reap();
        // Three readings, at the first tick and then at ten and sixty
        // seconds. One reading a second after creation cannot tell "never
        // laid out" from "not laid out yet", and that is the difference
        // between a bug and a premature log line.
        let age = self.created.elapsed().as_secs();
        let due = match age {
            0..=9 => 1,
            10..=59 => 2,
            _ => 3,
        };
        if due > self.probes {
            self.probes = due;
            log::info!(
                "tray: at {age}s; title {:?}, mark {:?}, {}",
                self.last_title,
                self.mark.state,
                self.reading(age >= 10)
            );
        }
        let now = hopsense_core::probe::wall_now();
        self.publish_anchor(now);
        // A leave this tray asked for has finished: say how, once. Modal, on
        // the event loop's own thread, like the dialog that asked.
        if let Some(outcome) = self.shared.take_leave_notice() {
            let title = match outcome.state {
                hopsense_core::leave::State::Left => format!("{} left the service", self.brand),
                _ => format!("{} did not leave the service", self.brand),
            };
            tell(&title, &outcome.message);
        }
        let snapshot = self.shared.snapshot();
        let next = model(&snapshot, &self.brand, AGENT_VERSION, self.caps);
        let live_mark = mark_of(&snapshot, now);
        let next_mark = self.shot_walk().unwrap_or(live_mark);
        let (next_size, next_appearance) = self.bar_wants();
        if next_mark != self.mark || next_size != self.size || next_appearance != self.appearance {
            if let Some(icon) = icon_for(next_mark, next_size, next_appearance) {
                let _ = self.tray.set_icon(Some(icon));
            }
            self.mark = next_mark;
            self.size = next_size;
            self.appearance = next_appearance;
        }
        if next != self.current {
            if next.tooltip != self.current.tooltip {
                let _ = self.tray.set_tooltip(Some(&next.tooltip));
            }
            if !refresh_menu(&mut self.handles, &next) {
                // The shape changed (enrolment, an update notice): a
                // rebuild is the only way, and it is rare.
                self.handles = build_menu(&next);
                self.tray
                    .set_menu(Some(Box::new(self.handles.menu.clone())));
            }
            self.current = next;
        }
        self.set_title();
        // A copy opened from elsewhere asked this one to show its window
        // (`crate::opened`): one open(2) a tick, refused while there is no
        // file.
        #[cfg(target_os = "macos")]
        if crate::opened::take(&self.state_dir, now) {
            self.ask_to_open("opened again, as another copy");
        }
        self.open_if_asked();
    }

    /// A person opened the app, or opened it again while it runs. The
    /// window that answers it opens on a coming tick ([`Ui::open_if_asked`]),
    /// never inside the event that asked: opened again, that event is
    /// macOS's Apple event, and the enrolment dialog is modal.
    pub fn ask_to_open(&mut self, how: &'static str) {
        self.open_asked.get_or_insert((Instant::now(), how));
    }

    /// Show what opening the app shows (`tray::opened_action`): the menu's
    /// own click on the item it leads with. The details window hangs from
    /// the item, so it waits for the item's first place on the bar this
    /// session, at most [`OPEN_WAIT`], rather than opening in the corner
    /// while the bar is still laying the item out.
    fn open_if_asked(&mut self) {
        let Some((asked, how)) = self.open_asked else {
            return;
        };
        let snapshot = super::seed_snapshot(self.shared.snapshot(), &self.state_dir);
        let action = super::opened_action(&snapshot, self.caps);
        if action == Some(Action::Panel) && self.anchor.is_none() && asked.elapsed() < OPEN_WAIT {
            return;
        }
        self.open_asked = None;
        let Some(action) = action else {
            log::info!("{how}; this install has no window to show");
            return;
        };
        let what = if action == Action::Enrol {
            "the enrolment dialog"
        } else {
            "the details"
        };
        log::info!("{how}; showing {what}");
        self.on_menu_event(action.id());
        // The dialog is modal: a copy opened while it was up asked for
        // what was already on screen.
        #[cfg(target_os = "macos")]
        if action == Action::Enrol {
            crate::opened::discard(&self.state_dir);
        }
    }

    /// What a menu id does, through the shared handler.
    pub fn on_menu_event(&mut self, id: &str) {
        let action = Action::from_id(id);
        if matches!(action, Some(Action::Panel | Action::Leave)) {
            // The panel hangs from the anchor, and the anchor is only as
            // current as the last tick. macOS parks an item it has no room
            // for thousands of pixels off screen and brings it back when
            // the frontmost app's menus shrink (seen on a MacBook Air, macOS 26.3.1,
            // 2026-09-15: x -6270 a minute after 3760), so a click soon after
            // it came back found the parked rectangle and the panel opened
            // in the top-left corner. The item was just clicked, so it is on
            // screen now: publish it before the panel reads it.
            self.anchor = None;
            self.publish_anchor(hopsense_core::probe::wall_now());
        }
        if handle_action(
            action,
            &self.shared,
            &self.running,
            &self.state_dir,
            &self.brand,
            self.caps,
            &mut self.panel,
        ) {
            self.quitting = true;
        }
    }

    /// One line about the item for the log. `settled` says whether the
    /// bar has had time to lay it out, which decides whether an empty
    /// rectangle is normal or a finding.
    fn reading(&self, settled: bool) -> String {
        let report = item_report(&self.tray, settled);
        if self.unhidden {
            format!("{report}; was hidden at start, asked to show")
        } else {
            report
        }
    }

    /// Whether the measurement loop is still meant to run.
    pub fn should_exit(&self) -> bool {
        self.quitting || !self.running.load(Ordering::Relaxed)
    }
}

#[cfg(all(test, not(target_os = "linux")))]
mod tests {
    use super::*;
    use crate::control::Snapshot;
    use crate::tray::row_icon;

    /// The build these tests describe: the Score row every tray has, a
    /// panel installed, no enrolment dialog. Named rather than
    /// `Caps::detect`, so a menu plan is the same shape on every machine
    /// that runs the suite — the plan's whole point is that the indices in
    /// it mean one thing.
    const CAPS: Caps = Caps {
        rich_menu: true,
        updater: false,
        enrol_dialog: false,
        confirm_dialog: false,
        panel: true,
        about_window: false,
        local_network: false,
        wide_menu: false,
    };

    /// The appearance the plans are made for. Either would do; the test
    /// that switches appearance names both.
    const ON: Appearance = Appearance::Light;

    fn enrolled(dashboard: bool) -> Snapshot {
        Snapshot {
            enrolled: true,
            has_data: true,
            index: Some(94),
            band: Some("excellent".into()),
            tenant: Some("Example ISP".into()),
            device_id: Some("d_01ABCDEFGHIJ".into()),
            dashboard_url: dashboard.then(|| "https://sink.example/d/x".into()),
            ..Snapshot::default()
        }
    }

    /// Records what a plan asked the toolkit to do. A real `muda::Menu`
    /// cannot be built here: macOS allows it only on the main thread and
    /// `cargo test` runs on a worker.
    #[derive(Default)]
    struct Recorder {
        texts: Vec<(usize, String)>,
        enables: Vec<(usize, bool)>,
        icons: Vec<(usize, Option<RowIcon>)>,
        styles: Vec<(usize, String, Option<RowStyle>)>,
    }

    impl MenuSink for Recorder {
        fn set_text(&mut self, i: usize, text: &str) {
            self.texts.push((i, text.to_string()));
        }
        fn set_enabled(&mut self, i: usize, on: bool) {
            self.enables.push((i, on));
        }
        fn set_icon(&mut self, i: usize, icon: Option<RowIcon>) {
            self.icons.push((i, icon));
        }
        fn set_style(&mut self, i: usize, text: &str, style: Option<RowStyle>) {
            self.styles.push((i, text.to_string(), style));
        }
    }

    /// A styled row is a copy of its label that hides the label: written
    /// again when the text, the colour or the appearance changed, and not on
    /// a tick that moved another row.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_row_is_styled_again_only_when_what_it_says_or_its_colour_changed() {
        let apply = |applied: &mut MenuPlan, m: &Model, on| {
            let mut rec = Recorder::default();
            assert!(apply_plan(applied, &menu_plan(m, on), &mut rec));
            rec.styles
        };
        let mut s = enrolled(true);
        let first = model(&s, "HopSense", "0.1.0", CAPS);
        let mut applied = menu_plan(&first, ON);
        assert!(applied.styles[0].is_some(), "the Score row");
        assert_eq!(applied.styles.iter().flatten().count(), 1);

        // Another row's figure moved: no styling.
        s.legs.internet_ms = Some(31.4);
        s.legs.total_ms = Some(35.7);
        let moved = model(&s, "HopSense", "0.1.0", CAPS);
        assert_ne!(moved, first);
        assert_eq!(apply(&mut applied, &moved, ON), []);

        // The same band, another number: the copy would be out of date.
        s.index = Some(s.index.unwrap() - 1);
        let lower = model(&s, "HopSense", "0.1.0", CAPS);
        let styled = apply(&mut applied, &lower, ON);
        assert_eq!(styled.len(), 1);
        assert_eq!((styled[0].0, &styled[0].1), (0, &lower.items[0].label));

        // The appearance alone: the same words in another colour.
        let other = match ON {
            Appearance::Dark => Appearance::Light,
            Appearance::Light => Appearance::Dark,
        };
        let styled = apply(&mut applied, &lower, other);
        assert_eq!(styled.len(), 1);
        assert_ne!(styled[0].2, menu_plan(&lower, ON).styles[0]);
        assert_eq!(apply(&mut applied, &lower, other), []);

        // A row no longer styled is given back to AppKit.
        let mut bare = menu_plan(&lower, other);
        bare.styles[0] = None;
        let mut rec = Recorder::default();
        assert!(apply_plan(&mut applied, &bare, &mut rec));
        assert_eq!(rec.styles, [(0, lower.items[0].label.clone(), None)]);
    }

    /// The Score row's gauge follows the score in place: a new index is a
    /// new picture on the row that already exists, not a rebuild that
    /// closes the menu under the cursor, and a tick that changes nothing
    /// the picture shows draws nothing.
    #[test]
    fn a_score_change_redraws_the_gauge_in_place_and_nothing_else() {
        let mut s = enrolled(true);
        let first = model(&s, "HopSense", "0.1.0", CAPS);
        assert_eq!(first.items[0].action, Action::Score);
        let mut applied = menu_plan(&first, ON);
        assert!(
            matches!(applied.icons[0], Some(RowIcon::Gauge(..))),
            "{:?}",
            applied.icons
        );

        s.index = Some(58);
        s.band = Some("fair".into());
        let second = model(&s, "HopSense", "0.1.0", CAPS);
        let mut rec = Recorder::default();
        assert!(apply_plan(&mut applied, &menu_plan(&second, ON), &mut rec));
        assert_eq!(rec.icons.len(), 1, "only the gauge: {:?}", rec.icons);
        assert_eq!(rec.icons[0].0, 0);
        assert_eq!(applied.icons, menu_plan(&second, ON).icons);

        // The same picture again: nothing to draw.
        let mut rec = Recorder::default();
        assert!(apply_plan(&mut applied, &menu_plan(&second, ON), &mut rec));
        assert!(rec.icons.is_empty());

        // The menu switching appearance redraws every picture, because
        // every colour in them changes.
        let mut rec = Recorder::default();
        assert!(apply_plan(
            &mut applied,
            &menu_plan(&second, Appearance::Dark),
            &mut rec
        ));
        let pictured = second
            .items
            .iter()
            .filter(|i| row_icon(i.action, &second, Appearance::Dark).is_some())
            .count();
        assert_eq!(rec.icons.len(), pictured);
    }

    /// The bug as it was seen: the item set is the same before and after
    /// enrolment, so the menu is never rebuilt, and an item born disabled
    /// stayed disabled for the life of the process.
    #[test]
    fn a_refresh_applies_the_enabled_flag_not_only_the_label() {
        let before = model(&enrolled(false), "HopSense", "0.1.0", CAPS);
        let mut applied = menu_plan(&before, ON);
        let dash = before
            .items
            .iter()
            .position(|i| i.action == Action::OpenDashboard)
            .expect("the dashboard item");
        assert!(!applied.enabled[dash], "greyed with no URL");

        // The dashboard URL arrives with the first published snapshot.
        let after = model(&enrolled(true), "HopSense", "0.1.0", CAPS);
        assert_eq!(
            after.items.len(),
            before.items.len(),
            "the shape does not change, which is why a refresh must do this"
        );
        let mut rec = Recorder::default();
        assert!(
            apply_plan(&mut applied, &menu_plan(&after, ON), &mut rec),
            "no rebuild needed"
        );
        assert!(
            applied.enabled[dash],
            "the refresh must enable it, not wait for a rebuild that never comes"
        );
        assert!(
            rec.enables.contains(&(dash, true)),
            "and it must reach the toolkit, not only the bookkeeping"
        );

        // And it goes back when the URL does.
        let mut rec = Recorder::default();
        assert!(apply_plan(&mut applied, &menu_plan(&before, ON), &mut rec));
        assert!(!applied.enabled[dash]);
        assert!(rec.enables.contains(&(dash, false)));
    }

    #[test]
    fn a_label_only_change_does_not_rebuild_the_menu() {
        let mut a = enrolled(true);
        let first = model(&a, "HopSense", "0.1.0", CAPS);
        let mut applied = menu_plan(&first, ON);
        let flags_before = applied.enabled.clone();

        // A different round trip: labels move, the shape does not.
        a.legs.total_ms = Some(412.0);
        let second = model(&a, "HopSense", "0.1.0", CAPS);
        assert_ne!(first.items, second.items, "the labels did change");
        let mut rec = Recorder::default();
        assert!(
            apply_plan(&mut applied, &menu_plan(&second, ON), &mut rec),
            "a label change is applied in place"
        );
        assert!(!rec.texts.is_empty(), "and the new text was set");
        assert!(rec.enables.is_empty(), "nothing else moved");
        assert!(rec.icons.is_empty(), "no picture changed");
        assert_eq!(applied.enabled, flags_before, "nothing else moved");

        // An item appearing is a shape change, and that does need a rebuild.
        let mut with_update = enrolled(true);
        with_update.update = Some(crate::version::UpdateNotice {
            latest: "9.9.9".into(),
            download_url: Some("https://sink.example/dl".into()),
            ..crate::version::UpdateNotice::default()
        });
        let third = model(&with_update, "HopSense", "0.1.0", CAPS);
        let mut rec = Recorder::default();
        assert!(
            !apply_plan(&mut applied, &menu_plan(&third, ON), &mut rec),
            "an added item cannot be applied in place"
        );
        assert!(
            rec.texts.is_empty() && rec.enables.is_empty() && rec.icons.is_empty(),
            "and it touches nothing on the way out, so a rebuild is not racing a half-applied menu"
        );
    }

    /// A plan is only worth testing if the build really follows it.
    #[test]
    fn the_plan_is_what_the_build_would_apply() {
        let m = model(&enrolled(true), "HopSense", "0.1.0", CAPS);
        let plan = menu_plan(&m, ON);
        assert_eq!(plan.actions.len(), m.items.len());
        for (i, item) in m.items.iter().enumerate() {
            assert_eq!(plan.actions[i], item.action);
            assert_eq!(plan.labels[i], item.label);
            assert_eq!(plan.enabled[i], enabled_for(item));
            assert_eq!(plan.icons[i], row_icon(item.action, &m, ON));
        }
    }

    #[test]
    fn about_is_a_row_only_where_it_does_something() {
        // Where clicking it opens nothing there is no row at all: the
        // version rides on Quit instead.
        assert!(
            !model(&enrolled(true), "HopSense", "0.1.0", CAPS)
                .items
                .iter()
                .any(|i| i.action == Action::About),
            "an About row that would only state a version"
        );
        // Where it does open something, the model still calls it disabled —
        // it is an information line there too — and the platform enables it.
        // One rule, used by the build and the refresh alike, so a refresh
        // cannot disable what the build enabled.
        let win = model(&enrolled(true), "HopSense", "0.1.0", Caps::WINDOWS);
        let about = win
            .items
            .iter()
            .find(|i| i.action == Action::About)
            .expect("the About line where About opens a window");
        assert!(!about.enabled, "the model keeps it an information line");
        assert!(
            enabled_for(about),
            "but a row that opens a window is clickable"
        );
    }
}

/// The measurement loop on its own thread, so the platform's event loop
/// can own the main one.
pub struct Measurement {
    pub thread: Option<std::thread::JoinHandle<()>>,
    pub started_ok: Arc<AtomicBool>,
    // Only `join` reads it, which the event-loop platforms call; the Linux
    // tray only waits (2026-12-26).
    #[cfg_attr(all(target_os = "linux", feature = "tray-linux"), allow(dead_code))]
    running: Arc<AtomicBool>,
}

impl Measurement {
    pub fn start(
        cfg: AgentConfig,
        state_dir: PathBuf,
        running: Arc<AtomicBool>,
        shared: Arc<Shared>,
    ) -> Measurement {
        let started_ok = Arc::new(AtomicBool::new(false));
        let ok = started_ok.clone();
        let stop = running.clone();
        let bell = shared.clone();
        let thread = std::thread::Builder::new()
            .name("measurement".into())
            .spawn(move || {
                match Daemon::new_with_shared(cfg, &state_dir, running.clone(), shared) {
                    Ok(mut d) => {
                        ok.store(true, Ordering::Relaxed);
                        d.run();
                    }
                    Err(e) => {
                        log::error!("cannot start: {e}");
                        running.store(false, Ordering::SeqCst);
                    }
                }
                wake_shutdown();
                // A Linux tray out of the bar sleeps on this bell.
                bell.ring_tray();
            })
            .expect("spawn the measurement thread");
        Measurement {
            thread: Some(thread),
            started_ok,
            running: stop,
        }
    }

    /// Stop the loop before waiting, including when Windows Restart Manager
    /// destroys the event loop without the user choosing Quit first.
    ///
    /// Two intents live in this type and they must not be confused: this
    /// one *ends* the measurement, for the paths where the platform's event
    /// loop is already gone and nothing else will. A caller that only wants
    /// to sit until the loop ends on its own uses [`Measurement::wait`].
    /// The Linux tray called this one (from PR #7, 2026-09-11, until
    /// 2026-09-12) and so stopped the agent one second after the icon
    /// registered: 0.1.9 and 0.1.10 tray builds exited with "the agent was
    /// being stopped" and code 0, and nobody saw it because the published
    /// Linux asset is headless and the only tray build was a developer's own.
    #[cfg_attr(all(target_os = "linux", feature = "tray-linux"), allow(dead_code))]
    pub fn join(&mut self) -> i32 {
        self.running.store(false, Ordering::SeqCst);
        wake_shutdown();
        self.wait()
    }

    /// Wait for the loop to end on its own, without asking it to.
    ///
    /// What the Linux tray does after registering the item: there is no
    /// event loop on that platform, so the tray's thread has nothing to do
    /// but sit here until Quit clears `running` through the shared control,
    /// or a signal does, or the loop fails to start. `running` is not
    /// touched, which is the whole difference from [`Measurement::join`].
    pub fn wait(&mut self) -> i32 {
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if self.started_ok.load(Ordering::Relaxed) {
            0
        } else {
            1
        }
    }
}

/// Run the measurement loop and this platform's tray. `opened`: a person
/// opened the app (macOS), which shows a window once the item is up.
pub fn run(cfg: AgentConfig, state_dir: PathBuf, running: Arc<AtomicBool>, opened: bool) -> i32 {
    #[cfg(any(windows, target_os = "macos"))]
    {
        tao_loop::run(cfg, state_dir, running, opened)
    }
    #[cfg(all(target_os = "linux", feature = "tray-linux"))]
    {
        // `hopsense-agent open` is how Linux opens its window
        // (`launcher.rs`); nothing starts the tray bare there.
        let _ = opened;
        ksni_tray::run(cfg, state_dir, running)
    }
}

/// Every click that opens a sink-supplied address, with the launcher
/// replaced by a recorder. Not gated by platform: this is the one place
/// the three backends share, and it runs wherever the tray builds.
#[cfg(test)]
mod launch_tests {
    use super::*;
    use crate::control::Snapshot;
    use crate::version::UpdateNotice;

    const SINK: &str = "https://sink.example";

    const HOSTILE: &[&str] = &[
        "file:///etc/passwd",
        "file:///C:/Windows/System32/calc.exe",
        "javascript:alert(1)",
        "ms-settings:privacy",
        "x-custom-handler://sink.example/run?arg=1",
        "\\\\server.example\\share\\setup.exe",
        "/d/0123abcd",
        "https://evil.example/d/0123abcd",
        "https://sink.example.evil.example/d/0123abcd",
        "https://sink.example:8443/d/0123abcd",
        "http://sink.example/d/0123abcd",
        "https://user:pw@sink.example/d/0123abcd",
        "https://sink.example\\@evil.example/d/0123abcd",
    ];

    /// Click `action` with `snap` published; what reached the launcher.
    fn click(action: Action, snap: Snapshot) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::default();
        *shared.snapshot.lock().unwrap() = snap;
        let running = AtomicBool::new(true);
        let mut panel = PanelProcess::default();
        let mut opened = Vec::new();
        let quit = handle_action_with(
            Some(action),
            &shared,
            &running,
            dir.path(),
            "HopSense",
            Caps::NONE,
            &mut panel,
            &mut |u| {
                opened.push(u.to_string());
                Ok(())
            },
        );
        assert!(!quit);
        opened
    }

    fn enrolled(dashboard: Option<&str>, download: Option<&str>) -> Snapshot {
        Snapshot {
            enrolled: true,
            sink: Some(SINK.into()),
            update_origin: Some(SINK.into()),
            device_id: Some("d_01ABC".into()),
            dashboard_url: dashboard.map(str::to_string),
            update: download.map(|d| UpdateNotice {
                latest: "99.0.0".into(),
                download_url: Some(d.into()),
                ..UpdateNotice::default()
            }),
            ..Snapshot::default()
        }
    }

    #[test]
    fn open_dashboard_never_hands_a_hostile_address_to_the_launcher() {
        for url in HOSTILE {
            assert_eq!(
                click(Action::OpenDashboard, enrolled(Some(url), None)),
                Vec::<String>::new(),
                "{url} reached the launcher"
            );
        }
    }

    /// macOS asks the signed updater first; a test process has none beside
    /// it, so the browser fallback is what runs there too.
    #[test]
    fn update_never_hands_a_hostile_address_to_the_launcher() {
        for url in HOSTILE {
            assert_eq!(
                click(Action::Update, enrolled(None, Some(url))),
                Vec::<String>::new(),
                "{url} reached the launcher"
            );
        }
    }

    #[test]
    fn the_sinks_own_pages_are_opened() {
        let page = "https://sink.example/d/0123456789abcdef0123456789abcdef";
        assert_eq!(
            click(Action::OpenDashboard, enrolled(Some(page), None)),
            [page]
        );
        let installer = "https://sink.example/download/windows/x86_64";
        assert_eq!(
            click(Action::Update, enrolled(None, Some(installer))),
            [installer]
        );
    }

    /// With no account (2026-12-24) a build that cannot install (Windows)
    /// opens the brand website's download page, held to the update origin
    /// as an enrolled machine's installer is held to its sink: the page on
    /// that origin opens, and an address anywhere else does not.
    #[test]
    fn with_no_account_the_download_page_on_the_update_origin_is_opened() {
        let origin = "https://updates.example";
        let no_account = |download: &str| Snapshot {
            enrolled: false,
            sink: None,
            device_id: None,
            update_origin: Some(origin.into()),
            ..enrolled(None, Some(download))
        };
        let page = "https://updates.example/download";
        assert_eq!(click(Action::Update, no_account(page)), [page]);
        for url in HOSTILE
            .iter()
            .copied()
            .chain(["https://sink.example/download"])
        {
            assert_eq!(
                click(Action::Update, no_account(url)),
                Vec::<String>::new(),
                "{url} reached the launcher"
            );
        }
        let nowhere = Snapshot {
            update_origin: None,
            ..no_account(page)
        };
        assert_eq!(
            click(Action::Update, nowhere),
            Vec::<String>::new(),
            "a brand without an update origin opens nothing"
        );
    }

    /// With nothing that can ask first, the click does nothing at all: no
    /// request reaches the loop and nothing is opened.
    #[test]
    fn leave_never_leaves_on_the_click_alone() {
        let dir = tempfile::tempdir().unwrap();
        let shared = Shared::default();
        *shared.snapshot.lock().unwrap() = enrolled(None, None);
        let running = AtomicBool::new(true);
        let mut panel = PanelProcess::default();
        let mut opened = Vec::new();
        // No dialog and no panel (`Caps::NONE`), and Linux's tray, which
        // leaves Leave to the panel's Settings (`leave_in_menu`): neither
        // asks the loop to leave.
        for caps in [Caps::NONE, Caps::LINUX] {
            assert!(!handle_action_with(
                Some(Action::Leave),
                &shared,
                &running,
                dir.path(),
                "HopSense",
                caps,
                &mut panel,
                &mut |u| {
                    opened.push(u.to_string());
                    Ok(())
                },
            ));
            assert!(!shared.control().leave, "{caps:?}");
        }
        assert!(opened.is_empty());
    }

    #[test]
    fn nothing_is_opened_without_an_enrolled_sink() {
        let mut snap = enrolled(
            Some("https://sink.example/d/x"),
            Some("https://sink.example/dl"),
        );
        snap.sink = None;
        snap.update_origin = None;
        assert!(click(Action::OpenDashboard, snap.clone()).is_empty());
        assert!(click(Action::Update, snap).is_empty());
    }
}

/// The real Linux opener, run in a child process of this test binary with
/// everything it could reach replaced: the session bus is a path with
/// nothing behind it (no portal), and `systemd-run` and `xdg-open` are
/// fakes first on `PATH` that write down what they were given. Nothing
/// here may reach this machine's real portal or user manager: either would
/// open a real browser on the screen of whoever runs the tests.
///
/// Two things are held. A launcher that takes its time must not hold the
/// caller (2026-09-27: the browser picker held the panel and the tray until
/// a browser was chosen). And without a portal the address goes to a user
/// service before it ever reaches `xdg-open` as the agent's child
/// (2026-10-08), always the address the policy passed and always after the
/// end of `systemd-run`'s options.
#[cfg(all(test, target_os = "linux"))]
mod opener_tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    const PAGE: &str = "https://sink.example/d/0123abcd";

    /// The half that runs in the child, and only there.
    #[test]
    #[ignore = "run in a child process by the tests below"]
    fn opener_in_a_child() {
        let Some(expect) = std::env::var_os("HOPSENSE_OPENER_CHILD") else {
            return;
        };
        let t = Instant::now();
        let via = crate::weblaunch::linux::open(PAGE).expect("something took the address");
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "the opener waited {:?} for its launcher",
            t.elapsed()
        );
        assert_eq!(via.as_str(), expect.to_string_lossy());
    }

    /// A fake that appends its name and each argument, bracketed, to the
    /// shared record, then does `then`.
    fn fake(dir: &Path, name: &str, then: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\nline='{name}'\nfor a in \"$@\"; do line=\"$line [$a]\"; done\n\
                 printf '%s\\n' \"$line\" >> \"$HOPSENSE_OPENER_RECORD\"\n{then}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Run the child with `systemd-run` exiting `service_exit` and
    /// `xdg-open` doing `launcher`; returns what the fakes wrote down,
    /// waiting up to `want` lines for a detached launcher to write.
    fn child(service_exit: u8, launcher: &str, expect: &str, want: usize) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record");
        fake(dir.path(), "systemd-run", &format!("exit {service_exit}"));
        fake(dir.path(), "xdg-open", launcher);
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tray::platform::opener_tests::opener_in_a_child",
                "--ignored",
                "--nocapture",
            ])
            .env("HOPSENSE_OPENER_CHILD", expect)
            .env("HOPSENSE_OPENER_RECORD", &record)
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", dir.path().join("no-bus").display()),
            )
            .env("XDG_RUNTIME_DIR", dir.path())
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{said}");
        assert!(said.contains("1 passed"), "the child ran nothing: {said}");
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let lines: Vec<String> = std::fs::read_to_string(&record)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect();
            if lines.len() >= want || Instant::now() > deadline {
                return lines;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn without_a_portal_the_address_goes_to_a_user_service_after_the_end_of_options() {
        let record = child(0, "exit 0", "a systemd user service", 1);
        assert_eq!(record.len(), 1, "{record:?}");
        let line = &record[0];
        assert!(line.starts_with("systemd-run [--user] "), "{line}");
        assert!(line.contains(" [--property=ExitType=cgroup] "), "{line}");
        assert!(
            line.ends_with(&format!(" [--] [xdg-open] [{PAGE}]")),
            "the address must be the last word, after `--` and xdg-open: {line}"
        );
        assert!(!line.contains("[--scope]"), "{line}");
    }

    #[test]
    fn a_slow_launcher_does_not_hold_the_tray() {
        let record = child(1, "sleep 5", "xdg-open", 2);
        assert_eq!(record.len(), 2, "{record:?}");
        assert!(record[0].starts_with("systemd-run "), "{record:?}");
        // Without a portal or a user manager: the launcher, given exactly
        // the address and nothing an option could hide in.
        assert_eq!(record[1], format!("xdg-open [{PAGE}]"));
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;

    #[test]
    fn external_shutdown_stops_measurement_before_joining() {
        let running = Arc::new(AtomicBool::new(true));
        let worker_running = running.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while worker_running.load(Ordering::Relaxed) && std::time::Instant::now() < deadline {
                std::thread::yield_now();
            }
            tx.send(!worker_running.load(Ordering::Relaxed)).unwrap();
        });
        let mut measurement = Measurement {
            thread: Some(thread),
            started_ok: Arc::new(AtomicBool::new(true)),
            running,
        };
        assert_eq!(measurement.join(), 0);
        assert!(
            rx.recv().unwrap(),
            "join waited without asking the worker to stop"
        );
        assert_eq!(measurement.join(), 0, "a second shutdown is harmless");
    }

    /// The Linux tray bug: it waited for the loop with `join`, which asks
    /// the loop to stop, so the agent ended a second after the icon
    /// registered. `wait` leaves `running` alone until the worker stops
    /// on its own accord.
    #[test]
    fn wait_leaves_running_true_until_the_worker_stops_itself() {
        let running = Arc::new(AtomicBool::new(true));
        let worker_running = running.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            // A short life of its own: it ends because it decides to, and
            // reports whether anyone told it to stop first.
            let end = std::time::Instant::now() + std::time::Duration::from_millis(150);
            let mut told_to_stop = false;
            while std::time::Instant::now() < end {
                if !worker_running.load(Ordering::Relaxed) {
                    told_to_stop = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            tx.send(told_to_stop).unwrap();
        });
        let mut measurement = Measurement {
            thread: Some(thread),
            started_ok: Arc::new(AtomicBool::new(true)),
            running: running.clone(),
        };
        assert_eq!(measurement.wait(), 0);
        assert!(
            !rx.recv().unwrap(),
            "wait asked the worker to stop; that is join's job"
        );
        assert!(
            running.load(Ordering::Relaxed),
            "wait never clears running; the worker ended on its own"
        );
        assert_eq!(measurement.join(), 0, "a later join is still harmless");
    }
}
