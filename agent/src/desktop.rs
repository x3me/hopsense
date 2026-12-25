//! Desktop notifications (2026-09-18).
//!
//! Until now the agent's notices went only to `live.json`, where nothing
//! showed them. They reach the desktop now, but only a few, on purpose:
//! - the version that just updated itself says so, and so does an update
//!   asked for that did not start or did not finish;
//! - an outage that has lasted `OUTAGE_NOTICE_AFTER_S` is announced, and
//!   its end;
//! - since 2026-10-04, the three quality alerts (`notices.rs`: the Wi-Fi,
//!   the internet, websites), each behind a switch in the panel;
//! - a report the tray saved where no panel could open, or why it could
//!   not.
//!
//! A pop-up for every blip would be a reason to turn them all off.
//!
//! Where they go:
//! - **Linux**: `org.freedesktop.Notifications` on the session bus, when
//!   built with the tray. No permission is asked.
//! - **macOS**: the user notification centre. macOS asks the person once
//!   ([`prepare`], at the app's start) and remembers the answer; a refusal
//!   means nothing is shown, which is their call.
//! - **Windows** (2026-10-04): a toast under HopSense's own
//!   AppUserModelID ([`app_user_model_id`]), never another app's. An
//!   unpackaged desktop app needs that ID known to Windows before it may
//!   show a toast: the installer gives its Start-menu shortcut the ID, and
//!   [`prepare`] registers the app's name and icon for it, per user, and
//!   sets it for the process. No permission is asked; Settings ›
//!   System › Notifications turns it off per app.
//!
//! Showing never blocks the loop: each notice is posted from its own short
//! thread, and a failure is logged, never retried.

/// The ID Windows files this app's toasts under: the brand's one
/// reverse-DNS identifier, the one the macOS bundle and its LaunchAgent
/// carry (`io.hopsense.<slug>`), so a machine knows the app by one name
/// and a white-label build gets its own. It keeps Microsoft's rules for an
/// AppUserModelID (at most 128 characters, no spaces, dot-separated) and
/// never changes between versions, because Windows keeps a person's
/// notification settings under it. The installer's `brand.iss` takes it
/// from here (`config::Brand::iss_defines`), so the Start-menu shortcut
/// and the running agent cannot disagree.
pub fn app_user_model_id(slug: &str) -> String {
    crate::autostart::launch_agent_label(slug)
}

/// The toast as Windows takes it: the generic template, the title on the
/// first line and the body on the second, both escaped as the Task
/// Scheduler XML is (`autostart::xml_escape`): text, never markup.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn toast_xml(title: &str, body: &str) -> String {
    use crate::autostart::xml_escape;
    format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        xml_escape(title),
        xml_escape(body)
    )
}

/// Where the loop's desktop notices go. A trait so the daemon's tests can
/// count them without a desktop.
pub trait Notifier {
    fn show(&self, title: &str, body: &str);
}

/// The desktop this agent runs on.
pub struct SystemNotifier;

impl Notifier for SystemNotifier {
    fn show(&self, title: &str, body: &str) {
        let (title, body) = (title.to_string(), body.to_string());
        let spawned = std::thread::Builder::new()
            .name("notify".into())
            .spawn(move || platform::show(&title, &body));
        if let Err(e) = spawned {
            log::info!("notification not shown: {e}");
        }
    }
}

/// Get ready to show notices, once, at the app's start. macOS asks for
/// permission, the moment someone is most likely to be there to answer.
/// Windows sets the process's AppUserModelID and registers the app's name
/// and icon for it, before the measurement thread or any window exists, so
/// even the first notice of a run is attributed. `state_dir` is where the
/// toast's icon file is kept. The Linux tray has nothing to prepare and
/// does not call it.
#[cfg(any(windows, target_os = "macos"))]
pub fn prepare(state_dir: &std::path::Path) {
    platform::prepare(state_dir);
}

#[cfg(all(target_os = "linux", feature = "tray-linux"))]
mod platform {
    use std::collections::HashMap;

    /// `Notify(app_name, replaces_id, app_icon, summary, body, actions,
    /// hints, expire_timeout)`. The icon is the brand's hicolor name that
    /// `autostart install` writes; a desktop without it shows its own.
    pub fn show(title: &str, body: &str) {
        let brand = crate::config::brand();
        let sent = (|| -> zbus::Result<()> {
            let conn = zbus::blocking::Connection::session()?;
            let hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
            conn.call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &(
                    brand.name.as_str(),
                    0u32,
                    brand.slug.as_str(),
                    title,
                    body,
                    Vec::<&str>::new(),
                    hints,
                    -1i32,
                ),
            )?;
            Ok(())
        })();
        match sent {
            Ok(()) => log::info!("notification shown: {title}"),
            Err(e) => log::info!("notification not shown ({title}): {e}"),
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::Bool;
    use objc2_foundation::{NSBundle, NSError, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotificationRequest,
        UNUserNotificationCenter,
    };

    /// The notification centre, or `None` outside an app bundle: there the
    /// framework aborts the process rather than answering.
    fn center() -> Option<Retained<UNUserNotificationCenter>> {
        NSBundle::mainBundle().bundleIdentifier()?;
        Some(UNUserNotificationCenter::currentNotificationCenter())
    }

    pub fn prepare(_state_dir: &std::path::Path) {
        let Some(center) = center() else {
            return;
        };
        let answered = RcBlock::new(|granted: Bool, _error: *mut NSError| {
            log::info!("notifications allowed: {}", granted.as_bool());
        });
        center.requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &answered,
        );
    }

    pub fn show(title: &str, body: &str) {
        let Some(center) = center() else {
            log::info!("notification not shown ({title}): not running from the app");
            return;
        };
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        content.setBody(&NSString::from_str(body));
        let id = format!(
            "notice-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&id),
            &content,
            None,
        );
        center.addNotificationRequest_withCompletionHandler(&request, None);
        log::info!("notification posted: {title}");
    }
}

/// Windows: a WinRT toast under the app's own AppUserModelID, through the
/// `windows` crate, with no PowerShell and no other app's identity.
///
/// What an unpackaged desktop app needs, from Microsoft:
/// - A Start-menu shortcut carrying `System.AppUserModel.ID`: "Without a
///   valid shortcut installed in the Start screen or in All Programs, you
///   cannot raise a toast notification from a desktop app", and Microsoft
///   recommends the installer create it (*How to enable desktop toast
///   notifications through an AppUserModelID*,
///   <https://learn.microsoft.com/en-us/previous-versions/windows/desktop/legacy/hh802762(v=vs.85)>).
///   `installer/hopsense.iss` gives its shortcut the ID.
/// - The name and icon a toast shows for the ID come from
///   `HKCU\Software\Classes\AppUserModelId\<ID>`, values `DisplayName` and
///   `IconUri`, which is how Microsoft's notification library registers an
///   unpackaged app
///   (<https://learn.microsoft.com/en-us/answers/questions/821564/how-to-discover-display-name-and-icon-location-for>).
///   Written here at every start, so a machine that updated itself is
///   registered like one that was installed; the installer removes the key.
/// - The process states its ID before it shows any UI
///   (`SetCurrentProcessExplicitAppUserModelID`, *Application User Model
///   IDs*, <https://learn.microsoft.com/en-us/windows/win32/shell/appids>),
///   and the notifier is created for that ID by name
///   (`ToastNotificationManager.CreateToastNotifierWithId`,
///   <https://learn.microsoft.com/en-us/uwp/api/windows.ui.notifications.toastnotificationmanager.createtoastnotifierwithid>),
///   so a toast never depends on which thread asked.
///
/// No COM activator is registered: a click on one of these toasts opens
/// nothing, which they do not need (each is one sentence; the detail is in
/// the menu and the panel).
///
/// No tray balloon as a fallback: `tray-icon` has no balloon call, so one
/// would need a second notification-area icon beside the tray's own, and a
/// person would see two of us.
#[cfg(windows)]
mod platform {
    use std::path::Path;
    use std::sync::Mutex;

    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::core::HSTRING;

    /// The toast's icon, in the state directory: the application icon the
    /// macOS bundle carries, from the tray mark's own drawing code.
    const ICON_FILE: &str = "notification-icon.png";
    const ICON_SIZE: u32 = 256;

    /// A failure is logged once a run for each kind: a refusal that will
    /// recur at every notice is not news the second time.
    fn log_once(kind: &'static str, message: String) {
        static SAID: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
        let Ok(mut said) = SAID.lock() else {
            return;
        };
        if !said.contains(&kind) {
            said.push(kind);
            log::info!("{message}");
        }
    }

    fn aumid() -> HSTRING {
        HSTRING::from(super::app_user_model_id(&crate::config::brand().slug))
    }

    /// One `REG_SZ` value under `HKCU\<subkey>`, the key created when it
    /// is missing (`RegSetKeyValueW` does both). The data is UTF-16 with
    /// its terminating NUL, its length in bytes.
    fn set_user_string(subkey: &str, name: &str, value: &str) -> Result<(), String> {
        let data: Vec<u8> = value
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let rc = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(subkey),
                &HSTRING::from(name),
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                data.len() as u32,
            )
        };
        rc.ok().map_err(|e| format!("{name}: {e}"))
    }

    pub fn prepare(state_dir: &Path) {
        let id = aumid();
        if let Err(e) = unsafe { SetCurrentProcessExplicitAppUserModelID(&id) } {
            log_once(
                "process-id",
                format!("notifications: process ID not set: {e}"),
            );
        }
        let subkey = format!(r"Software\Classes\AppUserModelId\{id}");
        if let Err(e) = set_user_string(&subkey, "DisplayName", &crate::config::brand().name) {
            log_once("register", format!("notifications: not registered ({e})"));
            return;
        }
        let icon = state_dir.join(ICON_FILE);
        let png = crate::png::encode_rgba(&crate::tray::icon::app_icon(ICON_SIZE), ICON_SIZE);
        let icon_set = std::fs::write(&icon, png)
            .map_err(|e| format!("{}: {e}", icon.display()))
            .and_then(|()| set_user_string(&subkey, "IconUri", &icon.to_string_lossy()));
        if let Err(e) = icon_set {
            log_once("icon", format!("notifications: no icon ({e})"));
        }
        log::info!("notifications: registered as {id}");
    }

    pub fn show(title: &str, body: &str) {
        let shown = (|| -> windows::core::Result<()> {
            let xml = XmlDocument::new()?;
            xml.LoadXml(&HSTRING::from(super::toast_xml(title, body)))?;
            let toast = ToastNotification::CreateToastNotification(&xml)?;
            ToastNotificationManager::CreateToastNotifierWithId(&aumid())?.Show(&toast)
        })();
        match shown {
            Ok(()) => log::info!("notification shown: {title}"),
            Err(e) => log_once("show", format!("notification not shown ({title}): {e}")),
        }
    }
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    all(target_os = "linux", feature = "tray-linux")
)))]
mod platform {
    pub fn show(title: &str, _body: &str) {
        log::info!("notification not shown ({title}): no desktop notifications on this build");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toasts_text_is_text_never_markup() {
        let xml = toast_xml("Tom & Jerry's <router>", "say \"hi\" > 5 & <b>bold</b>");
        assert_eq!(
            xml,
            "<toast><visual><binding template=\"ToastGeneric\">\
             <text>Tom &amp; Jerry's &lt;router&gt;</text>\
             <text>say &quot;hi&quot; &gt; 5 &amp; &lt;b&gt;bold&lt;/b&gt;</text>\
             </binding></visual></toast>"
        );
        // Only the template's own tags open: nothing in the text became
        // one. An apostrophe means nothing in element text and stays.
        assert_eq!(xml.matches('<').count(), 10, "{xml}");
    }

    #[test]
    fn plain_text_passes_through_unchanged() {
        assert!(
            toast_xml("Internet back · 3 min — ok", "")
                .contains("<text>Internet back · 3 min — ok</text><text></text>")
        );
    }

    #[test]
    fn the_windows_id_is_the_brands_one_identifier_and_keeps_the_rules() {
        let slug = &crate::config::brand().slug;
        let id = app_user_model_id(slug);
        assert_eq!(id, crate::autostart::launch_agent_label(slug));
        assert_eq!(app_user_model_id("acme"), "io.hopsense.acme");
        // Microsoft: at most 128 characters, no spaces, dot-separated
        // sections (https://learn.microsoft.com/en-us/windows/win32/shell/appids).
        assert!(id.len() <= 128, "{id}");
        assert!(!id.contains(char::is_whitespace), "{id}");
        assert!(
            id.split('.').count() >= 2 && id.split('.').all(|s| !s.is_empty()),
            "{id}"
        );
    }
}
