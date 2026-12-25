//! Addresses a sink hands the agent: what is kept of them, and the one door
//! to the operating system's URL launcher.
//!
//! The rule itself is `hopsense_core::weburl`'s, shared with the panel; this
//! module adds what the agent needs around it. [`accept`] is the ingress
//! half — used where a sink's answer is stored, so a refused address never
//! reaches the state directory. [`launch_with`] is the launch half — every
//! call to the launcher goes through it, with the launcher passed in, so a
//! test can show that a hostile address never reaches one.
//!
//! What is logged names the reason and never the address: a dashboard
//! address carries its page's capability token.

use hopsense_core::weburl::{Refused, Target};

/// `value`, from a sink's answer for a device enrolled with `sink`, if the
/// policy would open it; otherwise `None`, with a warning saying why.
pub fn accept(target: Target, value: Option<String>, sink: Option<&str>) -> Option<String> {
    let value = value?;
    match target.check(&value, sink) {
        Ok(_) => Some(value),
        Err(why) => {
            log::warn!(
                "the sink's {} address was refused and not kept: {why}",
                target.as_str()
            );
            None
        }
    }
}

/// [`accept`] without the warning, for a stored value re-read on every
/// refresh: its refusal was logged when it arrived, or is logged on the
/// click that would have opened it.
pub fn allowed(target: Target, value: Option<String>, sink: Option<&str>) -> Option<String> {
    value.filter(|v| target.check(v, sink).is_ok())
}

/// Why nothing was opened.
#[derive(Debug)]
#[cfg_attr(
    not(any(
        windows,
        target_os = "macos",
        all(target_os = "linux", feature = "tray-linux")
    )),
    allow(dead_code)
)]
pub enum LaunchError {
    Refused(Refused),
    Failed(std::io::Error),
}

/// Hand `url` to `opener` if, and only if, the policy allows it for
/// `target` on a device enrolled with `sink`. A refusal is logged and the
/// opener is not called.
#[cfg_attr(
    not(any(
        windows,
        target_os = "macos",
        all(target_os = "linux", feature = "tray-linux")
    )),
    allow(dead_code)
)]
pub fn launch_with(
    target: Target,
    url: &str,
    sink: Option<&str>,
    opener: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> Result<(), LaunchError> {
    let result = match target.check(url, sink) {
        Ok(checked) => opener(checked.as_str()).map_err(LaunchError::Failed),
        Err(why) => Err(LaunchError::Refused(why)),
    };
    if let Err(e) = &result {
        log::warn!("open {}: {e}", target.as_str());
    }
    result
}

/// The Linux launcher (2026-10-08): the address goes to the desktop portal,
/// then to a transient systemd user service, and only then to `xdg-open`
/// as this process's child, so the browser starts outside the agent's unit
/// (`hopsense_core::browser` says why and in what order). The portal is
/// asked over the session bus with the same zbus the tray speaks.
#[cfg(all(target_os = "linux", feature = "tray-linux"))]
pub mod linux {
    use std::collections::HashMap;

    use hopsense_core::browser::{self, Via};
    use zbus::zvariant::Value;

    /// `OpenURI(parent_window, uri, options)`: no parent window (the tray
    /// has none to name), the address, and no options, as `xdg-open` asks.
    pub type Body<'a> = (&'a str, &'a str, HashMap<&'a str, Value<'a>>);

    pub fn portal_body(url: &str) -> Body<'_> {
        ("", url, HashMap::new())
    }

    /// Ask the portal on `conn`. `Ok` once it has answered with its request
    /// handle; the launch itself is the portal's (`browser`, step 1).
    pub fn portal_on(conn: &zbus::blocking::Connection, url: &str) -> Result<(), String> {
        conn.call_method(
            Some(browser::portal_destination().as_str()),
            browser::PORTAL_PATH,
            Some(browser::portal_interface().as_str()),
            browser::PORTAL_METHOD,
            &portal_body(url),
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    /// The portal on this session's bus, with `xdg-open`'s five seconds.
    fn portal(url: &str) -> Result<(), String> {
        let conn = zbus::blocking::connection::Builder::session()
            .map(|b| b.method_timeout(browser::PORTAL_TIMEOUT))
            .and_then(|b| b.build())
            .map_err(|e| e.to_string())?;
        portal_on(&conn, url)
    }

    /// All three ways, in order, on the calling thread.
    pub fn open(url: &str) -> std::io::Result<Via> {
        browser::open_with(url, &mut portal, &mut browser::run_service, &mut |u| {
            open::that_detached(u)
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use zbus::zvariant::Type;

        /// The method's signature is `ssa{sv}`: a body of any other shape
        /// is refused by the portal before it looks at the address.
        #[test]
        fn the_portal_is_asked_with_the_specifications_arguments() {
            assert_eq!(<Body<'_> as Type>::SIGNATURE.to_string(), "(ssa{sv})");
            let (parent, uri, options) = portal_body("https://sink.example/d/0123abcd");
            assert_eq!(parent, "");
            assert_eq!(uri, "https://sink.example/d/0123abcd");
            assert!(options.is_empty());
        }

        /// A bus of the test's own: a `dbus-daemon` with no service
        /// directories, so nothing on it can be activated, least of all
        /// this machine's real portal, which would open a browser.
        struct PrivateBus {
            daemon: std::process::Child,
            address: String,
            _dir: tempfile::TempDir,
        }

        impl PrivateBus {
            /// `None` where there is no `dbus-daemon` to run.
            fn start() -> Option<PrivateBus> {
                use std::io::BufRead;
                let dir = tempfile::tempdir().ok()?;
                let config = dir.path().join("bus-config");
                std::fs::write(
                    &config,
                    format!(
                        "<busconfig>\n  <type>session</type>\n  \
                         <listen>unix:path={}</listen>\n  <auth>EXTERNAL</auth>\n  \
                         <policy context=\"default\">\n    \
                         <allow send_destination=\"*\" eavesdrop=\"true\"/>\n    \
                         <allow eavesdrop=\"true\"/>\n    <allow own=\"*\"/>\n  \
                         </policy>\n</busconfig>\n",
                        dir.path().join("bus").display()
                    ),
                )
                .ok()?;
                let mut daemon = std::process::Command::new("dbus-daemon")
                    .arg(format!("--config-file={}", config.display()))
                    .args(["--nofork", "--print-address=1"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .ok()?;
                let mut address = String::new();
                let read = daemon
                    .stdout
                    .take()
                    .map(|out| std::io::BufReader::new(out).read_line(&mut address));
                if !matches!(read, Some(Ok(n)) if n > 0) {
                    let _ = daemon.kill();
                    let _ = daemon.wait();
                    return None;
                }
                Some(PrivateBus {
                    daemon,
                    address: address.trim().to_string(),
                    _dir: dir,
                })
            }

            fn connect(&self) -> zbus::blocking::Connection {
                zbus::blocking::connection::Builder::address(self.address.as_str())
                    .unwrap()
                    .method_timeout(std::time::Duration::from_secs(5))
                    .build()
                    .unwrap()
            }
        }

        impl Drop for PrivateBus {
            fn drop(&mut self) {
                let _ = self.daemon.kill();
                let _ = self.daemon.wait();
            }
        }

        /// What a fake portal on the private bus was asked.
        type Asked = (String, String, String, String, String, usize);

        /// The real call, over a real bus, to a stand-in that answers the
        /// way the portal does: with a request handle, before anything is
        /// launched.
        #[test]
        fn the_call_reaches_the_portal_with_its_names_and_returns_on_the_handle() {
            let Some(bus) = PrivateBus::start() else {
                eprintln!("no dbus-daemon here; the call is checked by its signature only");
                return;
            };
            let portal = zbus::blocking::connection::Builder::address(bus.address.as_str())
                .unwrap()
                .name(browser::portal_destination())
                .unwrap()
                .build()
                .unwrap();
            let (tx, rx) = std::sync::mpsc::channel::<Asked>();
            // Listening before the call is made: a stream sees only what
            // arrives after it exists, and one opened in the thread missed
            // a call that came first, which then timed out (the v0.1.63
            // release job, 2026-10-11).
            let incoming = zbus::blocking::MessageIterator::from(&portal);
            std::thread::spawn(move || {
                for msg in incoming.flatten() {
                    let header = msg.header();
                    if header.member().map(|m| m.as_str()) != Some(browser::PORTAL_METHOD) {
                        continue;
                    }
                    let body = msg.body();
                    let (parent, uri, options): (String, String, HashMap<String, Value>) =
                        body.deserialize().unwrap();
                    let path = zbus::zvariant::ObjectPath::try_from(
                        "/org/freedesktop/portal/desktop/request/1_1/t",
                    )
                    .unwrap();
                    portal.reply(&header, &path).unwrap();
                    let _ = tx.send((
                        header
                            .destination()
                            .map(|d| d.to_string())
                            .unwrap_or_default(),
                        header.path().map(|p| p.to_string()).unwrap_or_default(),
                        header
                            .interface()
                            .map(|i| i.to_string())
                            .unwrap_or_default(),
                        parent,
                        uri,
                        options.len(),
                    ));
                    return;
                }
            });
            let url = "https://sink.example/d/0123abcd";
            portal_on(&bus.connect(), url).expect("the portal answered");
            let asked = rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("the portal was asked");
            assert_eq!(
                asked,
                (
                    browser::portal_destination(),
                    browser::PORTAL_PATH.to_string(),
                    browser::portal_interface(),
                    String::new(),
                    url.to_string(),
                    0
                )
            );
        }

        /// A desktop without a portal says so at once, and the caller
        /// moves on to the next way rather than waiting.
        #[test]
        fn a_bus_without_a_portal_is_an_error_not_a_wait() {
            let Some(bus) = PrivateBus::start() else {
                eprintln!("no dbus-daemon here; skipped");
                return;
            };
            let t = std::time::Instant::now();
            let err = portal_on(&bus.connect(), "https://sink.example/d/0123abcd")
                .expect_err("nobody owns the portal's name on this bus");
            assert!(
                t.elapsed() < std::time::Duration::from_secs(2),
                "{:?}",
                t.elapsed()
            );
            assert!(
                !err.contains("sink.example"),
                "the error names the address: {err}"
            );
        }
    }
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchError::Refused(why) => write!(f, "refused, nothing was opened: {why}"),
            // The kind only: the `open` crate's message for a launcher that
            // exited non-zero is the command's `Debug`, arguments and all,
            // and the argument is the address.
            LaunchError::Failed(e) => write!(f, "the launcher failed ({:?})", e.kind()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SINK: Option<&str> = Some("https://sink.example");

    #[test]
    fn a_hostile_address_never_reaches_the_launcher() {
        for (target, url) in [
            (Target::Dashboard, "file:///etc/passwd"),
            (Target::Dashboard, "javascript:alert(1)"),
            (Target::Dashboard, "ms-settings:privacy"),
            (Target::Dashboard, "https://evil.example/d/x"),
            (Target::Dashboard, "http://sink.example/d/x"),
            (Target::Dashboard, "https://user:pw@sink.example/d/x"),
            (Target::Dashboard, "/d/x"),
            (Target::Download, "file:///C:/Windows/System32/calc.exe"),
            (Target::Download, "https://downloads.example/setup.exe"),
            (Target::Download, "\\\\server.example\\share\\setup.exe"),
        ] {
            let mut opened = Vec::new();
            let out = launch_with(target, url, SINK, &mut |u| {
                opened.push(u.to_string());
                Ok(())
            });
            assert!(matches!(out, Err(LaunchError::Refused(_))), "{url}");
            assert!(opened.is_empty(), "{url} reached the launcher");
        }
    }

    #[test]
    fn nothing_is_opened_before_enrolment() {
        let mut calls = 0;
        let out = launch_with(
            Target::Dashboard,
            "https://sink.example/d/x",
            None,
            &mut |_| {
                calls += 1;
                Ok(())
            },
        );
        assert!(matches!(out, Err(LaunchError::Refused(Refused::NoSink))));
        assert_eq!(calls, 0);
    }

    #[test]
    fn the_sinks_own_page_is_handed_on_exactly_as_given() {
        let mut opened = Vec::new();
        launch_with(
            Target::Dashboard,
            "https://sink.example/d/0123abcd",
            SINK,
            &mut |u| {
                opened.push(u.to_string());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(opened, ["https://sink.example/d/0123abcd"]);
        // A launcher that fails is reported as a failure, not a refusal.
        let out = launch_with(
            Target::Download,
            "https://sink.example/download/windows/x86_64",
            SINK,
            &mut |u| {
                // What `open` says when the launcher exits non-zero.
                Err(std::io::Error::other(format!(
                    "Launcher \"xdg-open\" \"{u}\" failed with ExitStatus(1)"
                )))
            },
        );
        let err = out.unwrap_err();
        assert!(matches!(err, LaunchError::Failed(_)));
        assert!(
            !err.to_string().contains("sink.example"),
            "the launcher's message carries the address; the log line must not: {err}"
        );
    }

    #[test]
    fn accept_keeps_a_good_address_and_drops_a_hostile_one() {
        assert_eq!(
            accept(
                Target::Dashboard,
                Some("https://sink.example/d/x".into()),
                SINK
            ),
            Some("https://sink.example/d/x".into())
        );
        assert_eq!(
            accept(Target::Dashboard, Some("file:///etc/passwd".into()), SINK),
            None
        );
        assert_eq!(accept(Target::Dashboard, None, SINK), None);
        assert_eq!(
            allowed(
                Target::Download,
                Some("https://evil.example/dl".into()),
                SINK
            ),
            None
        );
        assert_eq!(
            allowed(
                Target::Download,
                Some("https://sink.example/dl".into()),
                SINK
            ),
            Some("https://sink.example/dl".into())
        );
    }
}
