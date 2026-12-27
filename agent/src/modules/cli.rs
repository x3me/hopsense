//! `hopsense-agent modules`: the person's switch from a terminal, and the
//! Omarchy plugin's (`design/modules.md`).
//!
//! - `modules` or `modules list`: one line per module, its state, who set
//!   it and its cost; `--json` prints the local-v1 document
//!   (`spec/local-v1.md`, *`modules`*). Reads only, and creates nothing.
//! - `modules on <name>…`: each module's consent text, then `y/N` on a
//!   terminal; without one it needs `--yes`.
//! - `modules off <name>…`: at once. A run in progress stops on the
//!   running agent's next look, within a second or two.
//! - `modules defaults nexthop`: an `on` in the Nexthop plugin's name for
//!   each of its modules with no choice yet, never over one; and on a
//!   Linux desktop, where nobody chose, the tray icon off in its name
//!   (`settings::nexthop_default`): the plugin's widget is the bar's
//!   surface then (design/bar-icon.md, *Hiding the icon*).
//! - `modules told nexthop`: the person saw what that turned on.
//!
//! There is no `reset`: once a person has chosen, the choice is never
//! handed back to a default. The running agent reads the store again when
//! another process has written it (`modules::switch`).

use std::path::Path;

use hopsense_core::modules::{self as m, By, Doc, Here, State};
use hopsense_core::store::Store;

use crate::leave::cli::Console;

/// What was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Verb {
    List,
    On(Vec<String>),
    Off(Vec<String>),
    DefaultsNexthop,
    ToldNexthop,
}

/// The words after `modules`, or the usage line.
pub(crate) fn parse(args: &[String]) -> Result<Verb, String> {
    let usage = "modules [list | on <name>… | off <name>… | defaults nexthop | told nexthop] [--json] [--yes]";
    let names = |rest: &[String]| {
        if rest.is_empty() {
            Err(format!("name a module: {usage}"))
        } else {
            Ok(rest.to_vec())
        }
    };
    match args.split_first() {
        None => Ok(Verb::List),
        Some((verb, rest)) => match (verb.as_str(), rest) {
            ("list", []) => Ok(Verb::List),
            ("on", rest) => names(rest).map(Verb::On),
            ("off", rest) => names(rest).map(Verb::Off),
            ("defaults", [who]) if who == "nexthop" => Ok(Verb::DefaultsNexthop),
            ("told", [who]) if who == "nexthop" => Ok(Verb::ToldNexthop),
            _ => Err(usage.to_string()),
        },
    }
}

/// Whether `verb` writes, so the caller makes the state folder first.
pub(crate) fn writes(verb: &Verb) -> bool {
    !matches!(verb, Verb::List)
}

/// The document for this install, read without writing: a computer with
/// no history yet has made no choice and is served nothing.
pub(crate) fn doc(state_dir: &Path, here: Here, v: u32) -> Result<Doc, String> {
    let db = state_dir.join("history.db");
    let store = if db.exists() {
        Some(
            Store::open_read_only(&db)
                .map_err(|e| format!("the history could not be read: {e}"))?,
        )
    } else {
        None
    };
    let enrolled = hopsense_core::identity::Identity::load(state_dir)
        .ok()
        .flatten()
        .is_some_and(|i| i.enrolled());
    Ok(m::doc(store.as_ref(), here, enrolled, v))
}

/// A module's state as the list says it.
fn state_words(e: &m::Entry) -> String {
    match e.state {
        State::On => "on".into(),
        State::Off => "off".into(),
        State::Waiting => "waiting for you".into(),
        State::Unavailable => e.why.map_or("unavailable", |w| w.words()).into(),
    }
}

/// The list's lines: name, state, by whom, and cost.
pub(crate) fn lines(doc: &Doc) -> Vec<String> {
    let width = doc.modules.iter().map(|e| e.name.len()).max().unwrap_or(0);
    let mut out: Vec<String> = doc
        .modules
        .iter()
        .map(|e| {
            let by = match (e.state, e.by) {
                (State::Unavailable, Some(By::You)) => " (off by you)".into(),
                (State::Unavailable, _) | (_, None) => String::new(),
                (_, Some(By::Default)) => " (by default)".into(),
                (_, Some(b)) => format!(" (by {})", b.words()),
            };
            format!(
                "{:width$}  {}{by} · {}",
                e.name,
                state_words(e),
                e.cost,
                width = width
            )
        })
        .collect();
    if let Some(line) = doc.defaults.as_ref().and_then(|d| d.line.as_deref()) {
        out.push(String::new());
        out.push(line.to_string());
    }
    out
}

/// One question on the terminal, `[y/N]`; `None` when the input ends.
fn ask(console: &mut Console<'_>, question: &str) -> Option<bool> {
    loop {
        let _ = write!(console.out, "{question} [y/N] ");
        let _ = console.out.flush();
        let mut line = String::new();
        match console.input.read_line(&mut line) {
            Ok(0) | Err(_) => {
                let _ = writeln!(console.out);
                return None;
            }
            Ok(_) => {}
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "" | "n" | "no" => return Some(false),
            "y" | "yes" => return Some(true),
            _ => {}
        }
    }
}

/// Run `verb` on `store`, saying what happened on `console`. The exit
/// code: 0 done, 1 the store refused, 2 a name or an answer it cannot take.
pub(crate) fn act(
    store: &Store,
    here: Here,
    verb: &Verb,
    yes: bool,
    now: i64,
    console: &mut Console<'_>,
) -> i32 {
    match verb {
        Verb::List => 0,
        Verb::Off(names) | Verb::On(names) => {
            let on = matches!(verb, Verb::On(_));
            // Every name first, so a typo turns nothing on or off.
            let mut known = Vec::new();
            for name in names {
                match m::manifest(name) {
                    Some(manifest) => known.push(manifest),
                    None => {
                        let _ = writeln!(console.err, "{}", m::Refused::Unknown(name.clone()));
                        return 2;
                    }
                }
            }
            let mut code = 0;
            for manifest in known {
                if on {
                    if let Err(why) = manifest.availability(here) {
                        let _ = writeln!(
                            console.err,
                            "{}",
                            m::Refused::Unavailable(manifest.name, why)
                        );
                        code = 2;
                        continue;
                    }
                    let _ = writeln!(console.out, "{}: {}", manifest.title, manifest.consent());
                    if !yes {
                        if !console.interactive {
                            let _ = writeln!(
                                console.err,
                                "not turned on: run again with --yes to agree without a terminal"
                            );
                            code = 2;
                            continue;
                        }
                        if ask(console, &format!("Turn on {}?", manifest.name)) != Some(true) {
                            let _ = writeln!(console.out, "{} left as it was", manifest.name);
                            continue;
                        }
                    }
                }
                match m::set_choice(store, here, manifest.name, on) {
                    Ok(()) => {
                        let _ = writeln!(
                            console.out,
                            "{} turned {}",
                            manifest.name,
                            if on { "on" } else { "off" }
                        );
                    }
                    Err(e) => {
                        let _ = writeln!(console.err, "{e}");
                        code = 1;
                    }
                }
            }
            code
        }
        Verb::DefaultsNexthop => {
            let wrote = m::defaults_nexthop(store, here, now).and_then(|wrote| {
                // Not on a server, which draws no icon to hide.
                let icon = !here.server && crate::settings::nexthop_default(store)?;
                Ok((wrote, icon))
            });
            match wrote {
                Ok((wrote, false)) if wrote.is_empty() => {
                    let _ = writeln!(
                        console.out,
                        "nothing changed: every module has a choice, or is not in this version"
                    );
                    0
                }
                Ok((wrote, icon)) => {
                    if !wrote.is_empty() {
                        let _ = writeln!(console.out, "on, by Nexthop: {}", wrote.join(", "));
                    }
                    if icon {
                        let _ = writeln!(
                            console.out,
                            "tray icon off, by Nexthop: its widget is on the bar; `settings set tray_icon on` brings the icon back"
                        );
                    }
                    0
                }
                Err(e) => {
                    let _ = writeln!(console.err, "modules: {e}");
                    1
                }
            }
        }
        Verb::ToldNexthop => match m::told_nexthop(store, now) {
            Ok(()) => 0,
            Err(e) => {
                let _ = writeln!(console.err, "modules: {e}");
                1
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn the_words_it_takes() {
        assert_eq!(parse(&[]), Ok(Verb::List));
        assert_eq!(parse(&s(&["list"])), Ok(Verb::List));
        assert_eq!(
            parse(&s(&["on", "peak", "kicks"])),
            Ok(Verb::On(s(&["peak", "kicks"])))
        );
        assert_eq!(
            parse(&s(&["off", "capacity"])),
            Ok(Verb::Off(s(&["capacity"])))
        );
        assert_eq!(
            parse(&s(&["defaults", "nexthop"])),
            Ok(Verb::DefaultsNexthop)
        );
        assert_eq!(parse(&s(&["told", "nexthop"])), Ok(Verb::ToldNexthop));
        for bad in [
            &["on"][..],
            &["reset"],
            &["defaults"],
            &["defaults", "other"],
            &["list", "x"],
        ] {
            assert!(parse(&s(bad)).is_err(), "{bad:?}");
        }
    }

    struct Said {
        out: Vec<u8>,
        err: Vec<u8>,
        code: i32,
    }

    fn run(
        store: &Store,
        here: Here,
        verb: Verb,
        yes: bool,
        interactive: bool,
        typed: &str,
    ) -> Said {
        let mut input = std::io::Cursor::new(typed.as_bytes().to_vec());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = act(
            store,
            here,
            &verb,
            yes,
            1000,
            &mut Console {
                interactive,
                input: &mut input,
                out: &mut out,
                err: &mut err,
            },
        );
        Said { out, err, code }
    }

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("history.db")).unwrap();
        (dir, store)
    }

    const SERVER: Here = Here {
        os: "linux",
        server: true,
    };

    /// `on` shows the consent text and asks; no answer, no terminal or a
    /// no keeps nothing, `--yes` agrees.
    #[test]
    fn on_shows_the_consent_and_asks() {
        let (_d, st) = store();
        let consent = m::manifest("capacity").unwrap().consent();
        let asked = run(&st, SERVER, Verb::On(s(&["capacity"])), false, true, "n\n");
        let out = String::from_utf8(asked.out).unwrap();
        assert!(out.contains(&consent), "{out}");
        assert!(out.contains("[y/N]"), "{out}");
        assert_eq!(m::choice(&st, "capacity"), m::Choice::Unset);
        let piped = run(&st, SERVER, Verb::On(s(&["capacity"])), false, false, "");
        assert_eq!(piped.code, 2);
        assert!(String::from_utf8(piped.err).unwrap().contains("--yes"));
        assert_eq!(m::choice(&st, "capacity"), m::Choice::Unset);
        let agreed = run(&st, SERVER, Verb::On(s(&["capacity"])), false, true, "y\n");
        assert_eq!(agreed.code, 0);
        assert_eq!(m::choice(&st, "capacity"), m::Choice::On);
        let off = run(&st, SERVER, Verb::Off(s(&["capacity"])), false, false, "");
        assert_eq!(off.code, 0, "off needs no question");
        assert_eq!(m::choice(&st, "capacity"), m::Choice::Off);
        let yes = run(&st, SERVER, Verb::On(s(&["capacity"])), true, false, "");
        assert_eq!(yes.code, 0);
        assert_eq!(m::choice(&st, "capacity"), m::Choice::On);
    }

    const MAC: Here = Here {
        os: "macos",
        server: false,
    };

    /// A module this system cannot run says so and is not turned on; a
    /// name nobody knows turns nothing on or off.
    #[test]
    fn a_module_not_for_this_system_or_unknown_is_refused() {
        let (_d, st) = store();
        let apps = run(&st, MAC, Verb::On(s(&["apps"])), true, false, "");
        assert_eq!(apps.code, 2);
        assert!(
            String::from_utf8(apps.err)
                .unwrap()
                .contains("not on this system")
        );
        assert_eq!(m::choice(&st, "apps"), m::Choice::Unset);
        let typo = run(
            &st,
            SERVER,
            Verb::Off(s(&["capacity", "nonesuch"])),
            true,
            false,
            "",
        );
        assert_eq!(typo.code, 2);
        assert_eq!(m::choice(&st, "capacity"), m::Choice::Unset, "nothing done");
    }

    const DESKTOP: Here = Here {
        os: "linux",
        server: false,
    };

    /// Nexthop's defaults take the tray icon out of the bar where nobody
    /// chose, once; a person's `on` stands; a server has no icon to hide.
    #[test]
    fn nexthop_defaults_hide_the_icon_only_where_nobody_chose() {
        use crate::settings::{IconChoice, LocalSettings};
        let (_d, st) = store();
        let first = run(&st, DESKTOP, Verb::DefaultsNexthop, false, false, "");
        assert_eq!(first.code, 0);
        let out = String::from_utf8(first.out).unwrap();
        let icon = LocalSettings::load(&st).tray_icon;
        if !crate::settings::TRAY_ICON_HERE {
            assert_eq!(icon, None, "no icon to hide here");
            return;
        }
        assert_eq!(icon, Some(IconChoice::Nexthop));
        assert!(out.contains("tray icon off, by Nexthop"), "{out}");
        let again = run(&st, DESKTOP, Verb::DefaultsNexthop, false, false, "");
        let out = String::from_utf8(again.out).unwrap();
        assert!(out.contains("nothing changed"), "{out}");
        // The person brings it back, and the defaults leave it.
        LocalSettings {
            tray_icon: Some(IconChoice::On),
            ..LocalSettings::load(&st)
        }
        .save(&st)
        .unwrap();
        run(&st, DESKTOP, Verb::DefaultsNexthop, false, false, "");
        assert_eq!(LocalSettings::load(&st).tray_icon, Some(IconChoice::On));
        let (_d, server) = store();
        run(&server, SERVER, Verb::DefaultsNexthop, false, false, "");
        assert_eq!(LocalSettings::load(&server).tray_icon, None, "a server");
    }

    #[test]
    fn the_list_says_state_by_and_cost() {
        let (_d, st) = store();
        m::set_choice(&st, SERVER, "trace", false).unwrap();
        let doc = m::doc(Some(&st), SERVER, true, 1);
        let lines = lines(&doc);
        let trace = lines.iter().find(|l| l.starts_with("trace")).unwrap();
        assert!(
            trace.contains("off (by you) · A few kilobytes a trace."),
            "{trace}"
        );
        let apps = lines.iter().find(|l| l.starts_with("apps")).unwrap();
        assert!(
            apps.contains("off · One read of the system's table"),
            "{apps}"
        );
        let on_mac = super::lines(&m::doc(Some(&st), MAC, false, 1));
        let apps = on_mac.iter().find(|l| l.starts_with("apps")).unwrap();
        assert!(apps.contains("not on this system"), "{apps}");
    }
}
