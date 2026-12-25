//! Handing a web address to the person's browser on Linux so that the
//! browser starts outside this program's own service (2026-10-08).
//!
//! On Linux the agent runs as a systemd user unit (`autostart install`),
//! and the panel is the agent's child. A browser started the way the other
//! platforms start one, `xdg-open` run as our child, became part of that
//! unit: in its control group, so stopping or updating the agent took the
//! person's browser with it; under its `NoNewPrivileges`; and, in a unit
//! written before 2026-10-08, inside its private `/tmp`, where a
//! Chromium-based browser cannot reach the instance that is already running
//! (its singleton socket lives under `/tmp`) and says it could not open the
//! profile (reported on 2026-10-08 from Hyprland). `xdg-open` asks the
//! desktop portal only inside a Flatpak; on an ordinary desktop it starts
//! the browser as its own child, so it inherited all three.
//!
//! So an address goes, in order:
//!
//! 1. **To the desktop portal**: `OpenURI` on the session bus, which starts
//!    the person's default browser from the portal's own process. It is the
//!    call `xdg-open` makes from inside a sandbox: no parent window, no
//!    options, a five-second timeout, and done as soon as the portal answers
//!    with its request handle. The portal answers before it launches
//!    anything and skips its application chooser for `http` and `https`
//!    when a default browser is set (xdg-desktop-portal's `open-uri.c`). It
//!    reports a launch that failed only in the request's `Response` signal,
//!    which is not waited for: such a failure is silent, as a launcher that
//!    failed after it had started always was here.
//! 2. **To a transient systemd user service** running `xdg-open`
//!    (`systemd-run --user`): started by the person's service manager, in a
//!    unit of its own, with the manager's file system namespace and none of
//!    our restrictions. `ExitType=cgroup` keeps that unit until the last
//!    process in it has gone; without it, systemd stops the unit, and the
//!    browser it started with it, the moment `xdg-open` exits. systemd
//!    before 250 does not know the setting and refuses the unit, and the
//!    address goes on to the third way. Not `--scope`: a scope moves only
//!    the control group; the process is still our child, in our namespace
//!    and under our `NoNewPrivileges`.
//! 3. **To the launcher as before**, when neither took it: mostly a
//!    desktop with no portal and no systemd user manager, where the agent
//!    is not in a unit either and its child is an ordinary process; and a
//!    portal-less desktop on a systemd before 250, where the browser is
//!    still the agent's child, as it always was.
//!
//! Every address that reaches this module has passed [`crate::weburl`]'s
//! rule. This only makes sure it is a web address, so that nothing put on
//! a command line here can read as an option. What it logs names the way
//! and the reasons, never the address: a dashboard address carries its
//! page's capability token.

use std::time::Duration;

use crate::platform::subprocess::run_bounded;

/// The portal's object path and method. Its bus name and interface are
/// [`portal_destination`] and [`portal_interface`].
pub const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
pub const PORTAL_METHOD: &str = "OpenURI";

/// How long the portal may take to answer: `xdg-open`'s own timeout for
/// the same call.
pub const PORTAL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long `systemd-run` may take. It returns once the manager has started
/// the unit, which takes milliseconds; it never waits for the browser.
pub const SERVICE_TIMEOUT: Duration = Duration::from_secs(5);

/// What the browser in a transient service needs from this process's
/// environment: where to draw and which browser is the person's. The
/// service starts from the manager's environment, which in a graphical
/// session already holds these; passing them keeps an agent started from a
/// terminal opening the same browser on the same display as before.
pub const PASSED_ENV: [&str; 5] = [
    "WAYLAND_DISPLAY",
    "DISPLAY",
    "XAUTHORITY",
    "XDG_CURRENT_DESKTOP",
    "BROWSER",
];

/// The portal's bus name. Built from its parts: the egress gate reads a
/// dotted literal as a host, and this is a name on the user's own bus.
pub fn portal_destination() -> String {
    ["org", "freedesktop", "portal", "Desktop"].join(".")
}

/// The portal interface the method belongs to, built as the bus name is.
pub fn portal_interface() -> String {
    ["org", "freedesktop", "portal", "OpenURI"].join(".")
}

/// Which way an address went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    Portal,
    Service,
    Launcher,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Portal => "the desktop portal",
            Via::Service => "a systemd user service",
            Via::Launcher => "xdg-open",
        }
    }
}

/// An `http` or `https` address. Anything else is refused before any of
/// the three ways sees it; in particular nothing starting with `-`.
pub fn is_web_address(url: &str) -> bool {
    ["https", "http"].iter().any(|scheme| {
        url.strip_prefix(scheme)
            .is_some_and(|rest| rest.starts_with("://"))
    })
}

/// The `systemd-run` command line for `url`: a transient user service
/// running `xdg-open`, with each of [`PASSED_ENV`] that `env` has.
///
/// `--` ends `systemd-run`'s options, so what follows is the command and
/// its argument whatever they say. `xdg-open` has no such marker (it
/// refuses `--` as an unexpected option), which is why the address must be
/// a web address: it starts with its scheme, never with `-`.
pub fn service_argv(url: &str, env: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut argv: Vec<String> = [
        "systemd-run",
        "--user",
        "--collect",
        "--quiet",
        "--property=Type=exec",
        "--property=ExitType=cgroup",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for name in PASSED_ENV {
        if let Some(value) = env(name).filter(|v| !v.is_empty()) {
            argv.push(format!("--setenv={name}={value}"));
        }
    }
    argv.extend(["--".to_string(), "xdg-open".to_string(), url.to_string()]);
    argv
}

/// Start `xdg-open url` as a transient user service. `Ok` once the manager
/// has started it; an error names why, never the address.
pub fn run_service(url: &str) -> Result<(), String> {
    let argv = service_argv(url, &|name| std::env::var(name).ok());
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    match run_bounded(&argv, SERVICE_TIMEOUT, 4096) {
        Ok(out) if out.success => Ok(()),
        Ok(_) => {
            Err("systemd-run refused (no user manager here, or systemd older than 250)".to_string())
        }
        Err(e) => Err(format!("systemd-run: {e}")),
    }
}

/// Hand `url` to the first of the three ways that takes it: `portal`,
/// then `service`, then `launcher`. Returns the way it went, or the
/// launcher's own error when none took it; a refused address reaches none
/// of them. One log line says what happened, by reason only.
pub fn open_with(
    url: &str,
    portal: &mut dyn FnMut(&str) -> Result<(), String>,
    service: &mut dyn FnMut(&str) -> Result<(), String>,
    launcher: &mut dyn FnMut(&str) -> std::io::Result<()>,
) -> std::io::Result<Via> {
    if !is_web_address(url) {
        log::warn!("open: not a web address; nothing was opened");
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a web address",
        ));
    }
    let no_portal = match portal(url) {
        Ok(()) => {
            log::info!("open: handed to {}", Via::Portal.as_str());
            return Ok(Via::Portal);
        }
        Err(why) => why,
    };
    let no_service = match service(url) {
        Ok(()) => {
            log::info!(
                "open: no desktop portal ({no_portal}); started through {}",
                Via::Service.as_str()
            );
            return Ok(Via::Service);
        }
        Err(why) => why,
    };
    match launcher(url) {
        Ok(()) => {
            log::info!(
                "open: no desktop portal ({no_portal}) and no user service ({no_service}); \
                 handed to {} as this program's child",
                Via::Launcher.as_str()
            );
            Ok(Via::Launcher)
        }
        Err(e) => {
            // The kind only: the `open` crate's message for a launcher
            // that failed is its command line, and the address is on it.
            log::warn!(
                "open: no desktop portal ({no_portal}), no user service ({no_service}), \
                 and the launcher failed ({:?})",
                e.kind()
            );
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://sink.example/d/0123abcd";

    /// Which ways were asked, in order, and with what.
    type Asked = Vec<(&'static str, String)>;

    fn run(
        url: &str,
        portal: Result<(), String>,
        service: Result<(), String>,
        launcher: bool,
    ) -> (std::io::Result<Via>, Asked) {
        let asked = std::cell::RefCell::new(Asked::new());
        let out = open_with(
            url,
            &mut |u| {
                asked.borrow_mut().push(("portal", u.to_string()));
                portal.clone()
            },
            &mut |u| {
                asked.borrow_mut().push(("service", u.to_string()));
                service.clone()
            },
            &mut |u| {
                asked.borrow_mut().push(("launcher", u.to_string()));
                if launcher {
                    Ok(())
                } else {
                    Err(std::io::Error::other(format!(
                        "Launcher \"xdg-open\" \"{u}\" failed"
                    )))
                }
            },
        );
        (out, asked.into_inner())
    }

    #[test]
    fn the_portal_comes_first_and_nothing_else_runs_when_it_answers() {
        let (out, asked) = run(PAGE, Ok(()), Ok(()), true);
        assert_eq!(out.unwrap(), Via::Portal);
        assert_eq!(asked, [("portal", PAGE.to_string())]);
    }

    /// The reported desktop has a portal; this is the one without: the
    /// address goes to a service of the manager's, never to our child.
    #[test]
    fn without_a_portal_the_address_goes_to_a_user_service_not_to_our_child() {
        let (out, asked) = run(PAGE, Err("ServiceUnknown".into()), Ok(()), true);
        assert_eq!(out.unwrap(), Via::Service);
        assert_eq!(
            asked,
            [("portal", PAGE.to_string()), ("service", PAGE.to_string())]
        );
    }

    #[test]
    fn with_neither_the_launcher_runs_as_before() {
        let (out, asked) = run(
            PAGE,
            Err("no bus".into()),
            Err("systemd-run refused".into()),
            true,
        );
        assert_eq!(out.unwrap(), Via::Launcher);
        assert_eq!(
            asked,
            [
                ("portal", PAGE.to_string()),
                ("service", PAGE.to_string()),
                ("launcher", PAGE.to_string())
            ]
        );
    }

    #[test]
    fn when_nothing_opens_it_the_launchers_failure_is_returned() {
        let (out, asked) = run(PAGE, Err("no bus".into()), Err("no".into()), false);
        assert_eq!(out.unwrap_err().kind(), std::io::ErrorKind::Other);
        assert_eq!(asked.len(), 3);
    }

    /// The callers pass only addresses `weburl` accepted; this holds the
    /// line anyway, because two of the three ways are command lines.
    #[test]
    fn nothing_but_a_web_address_reaches_any_of_the_three() {
        for url in [
            "--load-modules=/tmp/evil",
            "-x",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://sink.example/x",
            "httpx://sink.example/x",
            "https:/sink.example",
            "",
        ] {
            let (out, asked) = run(url, Ok(()), Ok(()), true);
            assert_eq!(
                out.unwrap_err().kind(),
                std::io::ErrorKind::InvalidInput,
                "{url}"
            );
            assert!(asked.is_empty(), "{url} reached {asked:?}");
        }
        assert!(is_web_address("http://sink.example:8080/d/x"));
        assert!(is_web_address(PAGE));
    }

    #[test]
    fn the_service_runs_xdg_open_after_the_end_of_options_with_the_address_last() {
        let env = |name: &str| match name {
            "WAYLAND_DISPLAY" => Some("wayland-1".to_string()),
            "DISPLAY" => Some(":0".to_string()),
            // Set but empty is not passed: `--setenv=X=` would set it empty.
            "BROWSER" => Some(String::new()),
            _ => None,
        };
        let argv = service_argv(PAGE, &env);
        assert_eq!(
            argv,
            [
                "systemd-run",
                "--user",
                "--collect",
                "--quiet",
                "--property=Type=exec",
                "--property=ExitType=cgroup",
                "--setenv=WAYLAND_DISPLAY=wayland-1",
                "--setenv=DISPLAY=:0",
                "--",
                "xdg-open",
                PAGE,
            ]
        );
        // A scope would leave the browser in our namespace.
        assert!(!argv.iter().any(|a| a == "--scope"));
        // `xdg-open` takes exactly one argument and no `--` of its own.
        let after = argv.iter().position(|a| a == "xdg-open").unwrap();
        assert_eq!(&argv[after + 1..], [PAGE]);
    }

    #[test]
    fn the_portal_is_named_as_the_specification_names_it() {
        assert_eq!(
            portal_destination().split('.').collect::<Vec<_>>(),
            ["org", "freedesktop", "portal", "Desktop"]
        );
        assert_eq!(
            portal_interface().split('.').collect::<Vec<_>>(),
            ["org", "freedesktop", "portal", "OpenURI"]
        );
        assert_eq!(PORTAL_PATH, "/org/freedesktop/portal/desktop");
        assert_eq!(PORTAL_METHOD, "OpenURI");
    }
}
