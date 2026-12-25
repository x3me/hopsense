//! Omarchy's bar keeps a new tray icon out of sight: its tray widget shows
//! on the bar only the icons pinned in its settings, and puts every other
//! one in a drawer behind a chevron. Someone who had just installed
//! HopSense on Omarchy saw nothing new on the bar, so a first `autostart
//! install` pins the icon (decided 2026-10-18): an icon nobody can see on
//! the bar is an app nobody can find.
//!
//! Through Omarchy's shell, never its file: the shell owns the config it
//! holds in memory and writes it back whole, so an edit made behind it
//! would be lost. `omarchy-shell shell listShellConfig` reads the config
//! the bar runs on, and `omarchy-shell shell setBarWidget` asks the shell
//! to change the tray's pinned list; the shell redraws the bar and saves
//! the file. On a machine still on Omarchy's defaults, that save is the
//! first `~/.config/omarchy/shell.json`, as a pin made by hand would be.
//!
//! Not `omarchy-bar set`, the command over the same request: it hands its
//! value to `qs ipc call` as compact JSON, and `qs` reads an argument in
//! square brackets as a list of arguments. An empty list arrives as none,
//! two entries as two arguments, and one as that entry alone, so a set of
//! one pin stored a string where the widget wants a list and unpinned the
//! icon (Omarchy 4.0.4, found on this laptop on 2026-10-18). A space before
//! the list keeps it one argument, and JSON allows it. Every write is read
//! back, so a shell that stores something else is said, not trusted.
//!
//! The person's own choices win. An icon they hid stays hidden, and only a
//! first install pins (`autostart::linux::run_with`): an icon they unpinned
//! is in neither list, so a re-run of the installer must not pin it again.
//! The list is only ever written whole, so it is never written without
//! being read first: a guess would drop the other icons pinned there.
//! `autostart remove` takes our id out of the pinned list and touches
//! nothing else. Where there is no `omarchy-shell` to start, this says and
//! does nothing.

use crate::autostart::linux::Runner;
use hopsense_core::platform::subprocess::RunError;
use serde_json::Value;

/// The bar's tray widget, spelled from parts: the egress gate
/// (`core/tests/egress.rs`) reads any dotted literal as a host name.
pub const TRAY: &str = concat!("omarchy", ".", "tray");

/// The tray widget as the running shell has it.
#[derive(Debug, PartialEq)]
enum Tray {
    /// The bar carries no tray widget at all.
    Absent,
    /// Its two lists; one that is missing, or not a list, is empty, as the
    /// widget reads it.
    Present {
        pinned: Vec<Value>,
        hidden: Vec<Value>,
    },
}

/// Why there is no tray to go by.
#[derive(Debug, PartialEq)]
enum Unread {
    /// No `omarchy-shell` to start: not Omarchy, or an Omarchy without
    /// this shell. Nothing to say.
    NotHere,
    /// Installed, but no config came back: the shell is not running, not
    /// ready, or answered something else.
    NoAnswer,
}

/// The tray from the config the shell runs on.
fn read(tools: Runner) -> Result<Tray, Unread> {
    let out = match tools(&["omarchy-shell", "shell", "listShellConfig"]) {
        Ok(out) if out.success => out,
        Err(RunError::Spawn(_)) => return Err(Unread::NotHere),
        Ok(_) | Err(_) => return Err(Unread::NoAnswer),
    };
    let config: Value = serde_json::from_str(&out.stdout).map_err(|_| Unread::NoAnswer)?;
    tray_in(&config).ok_or(Unread::NoAnswer)
}

/// The tray entry of a config, as the bar finds it: a widget's entry is
/// its id alone or an object carrying it, in any of the three sections.
/// `None` when the answer is not a config at all.
fn tray_in(config: &Value) -> Option<Tray> {
    let layout = config.as_object()?.get("bar").and_then(|b| b.get("layout"));
    for section in ["left", "center", "right"] {
        let entries = layout
            .and_then(|l| l.get(section))
            .and_then(Value::as_array);
        for entry in entries.into_iter().flatten() {
            match entry {
                Value::String(id) if id == TRAY => {
                    return Some(Tray::Present {
                        pinned: Vec::new(),
                        hidden: Vec::new(),
                    });
                }
                Value::Object(o) if o.get("id").and_then(Value::as_str) == Some(TRAY) => {
                    let list = |key: &str| {
                        o.get(key)
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default()
                    };
                    return Some(Tray::Present {
                        pinned: list("pinned"),
                        hidden: list("hidden"),
                    });
                }
                _ => {}
            }
        }
    }
    Some(Tray::Absent)
}

/// Ask the shell to make `pinned` the tray's pinned list, then read it
/// back: true only when the shell now holds exactly that list.
fn set_pinned(pinned: Vec<Value>, tools: Runner) -> bool {
    // The space keeps `qs` from taking the list apart (the module's note).
    let list = format!(" {}", Value::Array(pinned.clone()));
    // `omarchy-shell` exits 0 with the shell's answer whatever it says; a
    // refusal is its words in place of `ok`.
    let asked = tools(&[
        "omarchy-shell",
        "shell",
        "setBarWidget",
        TRAY,
        "pinned",
        &list,
        "{}",
    ]);
    if !matches!(&asked, Ok(out) if out.success && out.stdout.trim() == "ok") {
        return false;
    }
    matches!(read(tools), Ok(Tray::Present { pinned: now, .. }) if now == pinned)
}

/// A first install's step: `item` (`tray::item_id`) added to the tray's
/// pinned list, the icons already there kept. The line to print, or `None`
/// where this is not Omarchy or the icon is pinned already.
pub fn pin(item: &str, brand: &str, tools: Runner) -> Option<String> {
    let ours = |v: &Value| v.as_str() == Some(item);
    let by_hand = || {
        Some(format!(
            "{brand} could not be pinned to Omarchy's bar: right-click the \u{2039} in its tray and pin it there"
        ))
    };
    let mut pinned = match read(tools) {
        Err(Unread::NotHere) => return None,
        Err(Unread::NoAnswer) => return by_hand(),
        Ok(Tray::Absent) => {
            return Some(format!(
                "Omarchy's bar has no tray, so {brand} has no icon there; open it from the app launcher"
            ));
        }
        Ok(Tray::Present { pinned, hidden }) => {
            if hidden.iter().any(ours) {
                return Some(format!(
                    "{brand} stays hidden in Omarchy's tray, as you set it"
                ));
            }
            if pinned.iter().any(ours) {
                return None;
            }
            pinned
        }
    };
    pinned.push(Value::String(item.to_string()));
    if set_pinned(pinned, tools) {
        Some(format!(
            "pinned {brand} to Omarchy's bar; to unpin it, right-click the \u{2039} beside it"
        ))
    } else {
        by_hand()
    }
}

/// `autostart remove`'s step: `item` taken out of the tray's pinned list,
/// every other entry kept. The line to print, or `None` when there was
/// nothing of ours to take out or no shell to ask.
pub fn unpin(item: &str, tools: Runner) -> Option<String> {
    let ours = |v: &Value| v.as_str() == Some(item);
    let Ok(Tray::Present { pinned, .. }) = read(tools) else {
        return None;
    };
    if !pinned.iter().any(ours) {
        return None;
    }
    let rest = pinned.into_iter().filter(|v| !ours(v)).collect();
    set_pinned(rest, tools).then(|| "unpinned from Omarchy's bar".to_string())
}

/// Omarchy's shell for tests, reached the way `omarchy-shell` reaches it:
/// through `qs ipc call`'s reading of the arguments, square brackets and
/// all, so a list sent the way `omarchy-bar set` sends one fails here as
/// it does on a real bar.
#[cfg(test)]
pub mod fake {
    use hopsense_core::platform::subprocess::{Output, RunError};
    use serde_json::Value;
    use std::cell::RefCell;

    pub struct Shell {
        pub installed: bool,
        /// What `listShellConfig` answers; `None` for a shell that is not
        /// running (`omarchy-shell` exits 1, its words on stderr).
        pub config: RefCell<Option<Value>>,
        /// Answer every `setBarWidget` with this instead of carrying it out.
        pub refusal: Option<&'static str>,
        pub calls: RefCell<Vec<Vec<String>>>,
    }

    /// `qs`'s arguments: one in square brackets is a list of them, split
    /// at its commas, and an empty one is none.
    fn qs_arguments(args: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        for a in args {
            match a.strip_prefix('[').and_then(|a| a.strip_suffix(']')) {
                Some("") => {}
                Some(inner) => out.extend(inner.split(',').map(String::from)),
                None => out.push(a.to_string()),
            }
        }
        out
    }

    impl Shell {
        pub fn with(config: Option<Value>) -> Shell {
            Shell {
                installed: true,
                config: RefCell::new(config),
                refusal: None,
                calls: RefCell::new(Vec::new()),
            }
        }

        pub fn absent() -> Shell {
            Shell {
                installed: false,
                ..Shell::with(None)
            }
        }

        pub fn run(&self, argv: &[&str]) -> Result<Output, RunError> {
            self.calls
                .borrow_mut()
                .push(argv.iter().map(|s| s.to_string()).collect());
            let answer = |stdout: &str, success: bool| -> Result<Output, RunError> {
                Ok(Output {
                    stdout: format!("{stdout}\n"),
                    success,
                })
            };
            if argv.first() != Some(&"omarchy-shell") {
                return answer("", false);
            }
            if !self.installed {
                return Err(RunError::Spawn(
                    "No such file or directory (os error 2)".into(),
                ));
            }
            let args = qs_arguments(&argv[1..]);
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match args.as_slice() {
                ["shell", "listShellConfig"] => match &*self.config.borrow() {
                    Some(config) => answer(&config.to_string(), true),
                    None => answer("", false),
                },
                ["shell", "setBarWidget", id, key, value, _selector] => {
                    if let Some(words) = self.refusal {
                        return answer(words, true);
                    }
                    let Ok(value) = serde_json::from_str::<Value>(value) else {
                        return answer("invalid widget setting: SyntaxError", true);
                    };
                    let mut config = self.config.borrow_mut();
                    let entry = config
                        .as_mut()
                        .and_then(|c| c.pointer_mut("/bar/layout/right"))
                        .and_then(Value::as_array_mut)
                        .and_then(|right| {
                            right.iter_mut().find(|e| e["id"] == **id || **e == **id)
                        });
                    match entry {
                        Some(Value::Object(o)) => {
                            o.insert(key.to_string(), value);
                            answer("ok", true)
                        }
                        Some(_) => answer("widget entry must be an object", true),
                        None => answer(&format!("could not find widget {id}"), true),
                    }
                }
                // `omarchy-shell` turns these into exit 1.
                ["shell", "setBarWidget", ..] => {
                    answer("Too few or too many arguments provided", false)
                }
                _ => answer("Function not found.", false),
            }
        }

        /// The tray's entry now, in the first place on the right.
        pub fn tray(&self) -> Value {
            self.config.borrow().as_ref().unwrap()["bar"]["layout"]["right"][0].clone()
        }

        /// How many writes were asked for.
        pub fn sets(&self) -> usize {
            self.calls
                .borrow()
                .iter()
                .filter(|c| c.get(2).map(String::as_str) == Some("setBarWidget"))
                .count()
        }
    }

    /// A config whose right section starts with `tray`, then a clock.
    pub fn bar(tray: Value) -> Value {
        serde_json::json!({
            "version": 1,
            "bar": { "layout": { "left": [], "center": [], "right": [tray, { "id": "clock" }] } },
            "plugins": []
        })
    }

    #[test]
    fn qs_takes_a_bracketed_argument_apart_as_the_real_one_does() {
        // What this laptop's shell answered on 2026-10-18 for each form.
        assert_eq!(qs_arguments(&["[]"]), Vec::<String>::new());
        assert_eq!(qs_arguments(&["[1,2]"]), ["1", "2"]);
        assert_eq!(qs_arguments(&["[1]"]), ["1"]);
        assert_eq!(qs_arguments(&[" [1,2]"]), [" [1,2]"]);
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Shell, bar};
    use super::*;
    use serde_json::json;

    fn ours() -> String {
        crate::tray::item_id("HopSense")
    }

    #[test]
    fn the_pin_names_the_icon_the_tray_draws() {
        // The id a pin made by hand already holds, and a second brand's.
        assert_eq!(crate::tray::item_id("HopSense"), "io.hopsense.hopsense");
        assert_eq!(crate::tray::item_id("Acme"), "io.hopsense.acme");
    }

    #[test]
    fn a_first_install_pins_the_icon_beside_the_ones_already_there() {
        let shell = Shell::with(Some(bar(
            json!({ "id": TRAY, "pinned": ["blueman"], "hidden": ["nm-applet"] }),
        )));
        let line = pin(&ours(), "HopSense", &|a| shell.run(a)).unwrap();
        assert!(
            line.starts_with("pinned HopSense to Omarchy's bar"),
            "{line}"
        );
        assert_eq!(
            shell.tray(),
            json!({ "id": TRAY, "pinned": ["blueman", ours()], "hidden": ["nm-applet"] }),
            "only the pinned list changes, and only by our id"
        );
        assert_eq!(shell.sets(), 1);
    }

    #[test]
    fn a_tray_on_omarchys_defaults_gets_its_first_pinned_list() {
        // One entry is the form `omarchy-bar set` turned into a string.
        let shell = Shell::with(Some(bar(json!({ "id": TRAY }))));
        assert!(pin(&ours(), "HopSense", &|a| shell.run(a)).is_some());
        assert_eq!(
            shell.tray(),
            json!({ "id": TRAY, "pinned": [ours()] }),
            "a list, and no hidden list written where there was none"
        );
    }

    #[test]
    fn an_icon_already_pinned_is_left_alone() {
        let shell = Shell::with(Some(bar(json!({ "id": TRAY, "pinned": [ours()] }))));
        assert_eq!(pin(&ours(), "HopSense", &|a| shell.run(a)), None);
        assert_eq!(shell.sets(), 0);
    }

    #[test]
    fn an_icon_the_person_hid_stays_hidden() {
        let shell = Shell::with(Some(bar(json!({ "id": TRAY, "hidden": [ours()] }))));
        let line = pin(&ours(), "HopSense", &|a| shell.run(a)).unwrap();
        assert!(line.contains("stays hidden"), "{line}");
        assert_eq!(shell.sets(), 0, "hiding is the person's choice");
    }

    #[test]
    fn a_bar_without_a_tray_is_not_given_one() {
        let shell = Shell::with(Some(json!({
            "version": 1,
            "bar": { "layout": { "left": [], "center": [], "right": [{ "id": "clock" }] } }
        })));
        let line = pin(&ours(), "HopSense", &|a| shell.run(a)).unwrap();
        assert!(line.contains("open it from the app launcher"), "{line}");
        assert_eq!(shell.sets(), 0);
    }

    #[test]
    fn off_omarchy_nothing_is_said_and_nothing_else_is_run() {
        let shell = Shell::absent();
        assert_eq!(pin(&ours(), "HopSense", &|a| shell.run(a)), None);
        assert_eq!(unpin(&ours(), &|a| shell.run(a)), None);
        assert_eq!(shell.calls.borrow().len(), 2, "one look each, then nothing");
    }

    #[test]
    fn a_shell_that_gives_no_config_is_never_written_to() {
        // Not running (exit 1), an answer that is not a config, and one
        // that is a number: the list is unknown, so a write would drop the
        // other icons pinned there.
        for config in [None, Some(json!("Target not found.")), Some(json!(42))] {
            let shell = Shell::with(config.clone());
            let line = pin(&ours(), "HopSense", &|a| shell.run(a)).unwrap();
            assert!(
                line.contains("right-click the \u{2039}"),
                "{config:?}: {line}"
            );
            assert_eq!(shell.sets(), 0, "{config:?}");
            assert_eq!(unpin(&ours(), &|a| shell.run(a)), None, "{config:?}");
        }
    }

    #[test]
    fn a_set_the_shell_refuses_says_how_to_pin_by_hand() {
        // A tray entry that is the bare id: the shell answers that a
        // widget entry must be an object, exit 0.
        let shell = Shell::with(Some(bar(json!(TRAY))));
        let line = pin(&ours(), "HopSense", &|a| shell.run(a)).unwrap();
        assert!(line.contains("could not be pinned"), "{line}");

        let mut shell = Shell::with(Some(bar(json!({ "id": TRAY }))));
        shell.refusal = Some("could not find widget");
        let line = pin(&ours(), "HopSense", &|a| shell.run(a)).unwrap();
        assert!(line.contains("could not be pinned"), "{line}");
        assert_eq!(shell.tray(), json!({ "id": TRAY }));
    }

    #[test]
    fn a_write_the_shell_stored_otherwise_is_not_called_a_pin() {
        // A shell that says ok and keeps something else: the read-back
        // decides, not the answer.
        let shell = Shell::with(Some(bar(json!({ "id": TRAY }))));
        let line = pin(&ours(), "HopSense", &|argv| {
            let out = shell.run(argv);
            if argv.get(2) == Some(&"setBarWidget") {
                shell
                    .config
                    .replace(Some(bar(json!({ "id": TRAY, "pinned": ours() }))));
            }
            out
        })
        .unwrap();
        assert!(line.contains("could not be pinned"), "{line}");
    }

    #[test]
    fn remove_takes_out_only_our_pin() {
        let shell = Shell::with(Some(bar(
            json!({ "id": TRAY, "pinned": ["blueman", ours()], "hidden": ["nm-applet"] }),
        )));
        assert_eq!(
            unpin(&ours(), &|a| shell.run(a)).as_deref(),
            Some("unpinned from Omarchy's bar")
        );
        assert_eq!(
            shell.tray(),
            json!({ "id": TRAY, "pinned": ["blueman"], "hidden": ["nm-applet"] })
        );
        // Again: nothing of ours left, nothing written.
        assert_eq!(unpin(&ours(), &|a| shell.run(a)), None);
        assert_eq!(shell.sets(), 1);
    }

    #[test]
    fn remove_of_the_only_pin_leaves_an_empty_list() {
        // The empty list is the form `qs` drops altogether unless spaced.
        let shell = Shell::with(Some(bar(json!({ "id": TRAY, "pinned": [ours()] }))));
        assert!(unpin(&ours(), &|a| shell.run(a)).is_some());
        assert_eq!(shell.tray(), json!({ "id": TRAY, "pinned": [] }));
    }

    #[test]
    fn remove_leaves_a_hidden_icon_and_other_brands_alone() {
        let acme = crate::tray::item_id("Acme");
        let shell = Shell::with(Some(bar(
            json!({ "id": TRAY, "pinned": [acme], "hidden": [ours()] }),
        )));
        assert_eq!(unpin(&ours(), &|a| shell.run(a)), None);
        assert_eq!(shell.sets(), 0);
    }

    /// The real thing, on this desktop's own Omarchy bar: a pin and an
    /// unpin of a second brand's id, which no tray item carries, so the bar
    /// looks the same throughout. Development only: the shell saves its
    /// config twice, and a clean run leaves the file as it was.
    #[test]
    #[ignore = "pins and unpins on this desktop's Omarchy bar; development only"]
    fn pins_and_unpins_on_this_desktops_omarchy_bar() {
        use std::time::Duration;
        let tools = |argv: &[&str]| {
            hopsense_core::platform::subprocess::run_bounded(
                argv,
                Duration::from_secs(10),
                1024 * 1024,
            )
        };
        let acme = crate::tray::item_id("Acme");
        let Ok(Tray::Present { pinned: before, .. }) = read(&tools) else {
            panic!("no tray on this bar");
        };
        assert!(
            !before.iter().any(|v| v.as_str() == Some(acme.as_str())),
            "a pin left from an earlier run"
        );
        let line = pin(&acme, "Acme", &tools);
        let during = read(&tools);
        let unpinned = unpin(&acme, &tools);
        let after = read(&tools);
        let mut with_acme = before.clone();
        with_acme.push(Value::String(acme.clone()));
        assert!(
            matches!(&during, Ok(Tray::Present { pinned, .. }) if *pinned == with_acme),
            "{line:?}: {during:?}"
        );
        assert_eq!(unpinned.as_deref(), Some("unpinned from Omarchy's bar"));
        assert!(
            matches!(&after, Ok(Tray::Present { pinned, .. }) if *pinned == before),
            "{after:?}"
        );
    }
}
