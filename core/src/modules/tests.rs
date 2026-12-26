//! The rule of `decide`, row by row, and the store, the document and the
//! panel's files around it.

use super::*;

/// A built module of each kind, so the rule is held apart from what this
/// release happens to have built.
fn built(class: Class, local: bool, upload: Upload, servers_only: bool) -> Manifest {
    Manifest {
        name: "test",
        title: "Test",
        versions: &["test@1"],
        local,
        class,
        upload,
        servers_only,
        platforms: ALL_OS,
        nexthop: true,
        default_on: false,
        told_as: "tests",
        reads: "It reads nothing.",
        cost: "Nothing.",
    }
}

const PERSONAL: Here = Here {
    os: "linux",
    server: false,
};
const SERVER: Here = Here {
    os: "linux",
    server: true,
};

fn inputs(choice: Choice, sink_on: bool, here: Here) -> Inputs {
    Inputs {
        choice,
        sink_on,
        server: here.server,
        enrolled: true,
    }
}

/// One row: the module, the install, the choice, the sink; and the state,
/// who it is by, whether it runs and uploads, and what the sink is told.
struct Row {
    why: &'static str,
    m: Manifest,
    here: Here,
    choice: Choice,
    sink_on: bool,
    state: State,
    by: Option<By>,
    runs: bool,
    uploads: bool,
    said: Option<Said>,
}

#[test]
fn every_row_of_the_rule() {
    use Choice::*;
    let light = built(Class::Light, true, Upload::Asked, false);
    let data = built(Class::Data, true, Upload::Asked, false);
    let private = built(Class::Private, true, Upload::Never, false);
    let capacity = built(Class::Data, false, Upload::Asked, true);
    let mut light_default = light;
    light_default.default_on = true;
    let rows = [
        // 1. The person's off wins everywhere, a server included.
        Row {
            why: "off over the sink on a person's computer",
            m: light,
            here: PERSONAL,
            choice: Off,
            sink_on: true,
            state: State::Off,
            by: Some(By::You),
            runs: false,
            uploads: false,
            said: Some(Said::Off),
        },
        Row {
            why: "off over the sink on a server",
            m: capacity,
            here: SERVER,
            choice: Off,
            sink_on: true,
            state: State::Off,
            by: Some(By::You),
            runs: false,
            uploads: false,
            said: Some(Said::Off),
        },
        Row {
            why: "off over the module's own default",
            m: light_default,
            here: PERSONAL,
            choice: Off,
            sink_on: false,
            state: State::Off,
            by: Some(By::You),
            runs: false,
            uploads: false,
            said: None,
        },
        // 2. The person's on runs a local module whatever the sink says.
        Row {
            why: "on, a local module, the sink silent",
            m: data,
            here: PERSONAL,
            choice: On,
            sink_on: false,
            state: State::On,
            by: Some(By::You),
            runs: true,
            uploads: false,
            said: None,
        },
        Row {
            why: "on, a local module, the sink asking: it uploads",
            m: data,
            here: PERSONAL,
            choice: On,
            sink_on: true,
            state: State::On,
            by: Some(By::You),
            runs: true,
            uploads: true,
            said: Some(Said::On),
        },
        Row {
            why: "on, a module that never uploads, the sink asking",
            m: private,
            here: PERSONAL,
            choice: On,
            sink_on: true,
            state: State::On,
            by: Some(By::You),
            runs: true,
            uploads: false,
            said: Some(Said::On),
        },
        Row {
            why: "on, not local: still needs the sink",
            m: capacity,
            here: SERVER,
            choice: On,
            sink_on: false,
            state: State::Off,
            by: None,
            runs: false,
            uploads: false,
            said: None,
        },
        Row {
            why: "on, not local, the sink asking",
            m: capacity,
            here: SERVER,
            choice: On,
            sink_on: true,
            state: State::On,
            by: Some(By::You),
            runs: true,
            uploads: true,
            said: Some(Said::On),
        },
        // 3. The plugin's default is an on in its name, and never uploads.
        Row {
            why: "the plugin's on, the sink silent",
            m: private,
            here: PERSONAL,
            choice: Nexthop,
            sink_on: false,
            state: State::On,
            by: Some(By::Nexthop),
            runs: true,
            uploads: false,
            said: None,
        },
        Row {
            why: "the plugin's on, the sink asking: runs, sends nothing, waits",
            m: data,
            here: PERSONAL,
            choice: Nexthop,
            sink_on: true,
            state: State::On,
            by: Some(By::Nexthop),
            runs: true,
            uploads: false,
            said: Some(Said::Waiting),
        },
        Row {
            why: "the plugin's on for a module that is not local is no choice",
            m: capacity,
            here: SERVER,
            choice: Nexthop,
            sink_on: true,
            state: State::On,
            by: Some(By::Server),
            runs: true,
            uploads: true,
            said: Some(Said::On),
        },
        // 4. The sink's on with no choice.
        Row {
            why: "a server: the sink's on is enough",
            m: capacity,
            here: SERVER,
            choice: Unset,
            sink_on: true,
            state: State::On,
            by: Some(By::Server),
            runs: true,
            uploads: true,
            said: Some(Said::On),
        },
        Row {
            why: "a server, a data module that is local",
            m: data,
            here: SERVER,
            choice: Unset,
            sink_on: true,
            state: State::On,
            by: Some(By::Server),
            runs: true,
            uploads: true,
            said: Some(Said::On),
        },
        Row {
            why: "a person's computer: a light module follows the sink",
            m: light,
            here: PERSONAL,
            choice: Unset,
            sink_on: true,
            state: State::On,
            by: Some(By::Provider),
            runs: true,
            uploads: true,
            said: Some(Said::On),
        },
        Row {
            why: "a person's computer: a data module waits for the person",
            m: data,
            here: PERSONAL,
            choice: Unset,
            sink_on: true,
            state: State::Waiting,
            by: None,
            runs: false,
            uploads: false,
            said: Some(Said::Waiting),
        },
        Row {
            why: "a person's computer: a private module waits for the person",
            m: private,
            here: PERSONAL,
            choice: Unset,
            sink_on: true,
            state: State::Waiting,
            by: None,
            runs: false,
            uploads: false,
            said: Some(Said::Waiting),
        },
        // 5. Otherwise off, or the module's own default.
        Row {
            why: "nothing asked, nothing chosen",
            m: data,
            here: PERSONAL,
            choice: Unset,
            sink_on: false,
            state: State::Off,
            by: None,
            runs: false,
            uploads: false,
            said: None,
        },
        Row {
            why: "nothing asked on a server",
            m: capacity,
            here: SERVER,
            choice: Unset,
            sink_on: false,
            state: State::Off,
            by: None,
            runs: false,
            uploads: false,
            said: None,
        },
        Row {
            why: "a module on by default",
            m: light_default,
            here: PERSONAL,
            choice: Unset,
            sink_on: false,
            state: State::On,
            by: Some(By::Default),
            runs: true,
            uploads: false,
            said: None,
        },
        // Unavailable whatever was chosen.
        Row {
            why: "a servers-only module on a person's computer",
            m: capacity,
            here: PERSONAL,
            choice: On,
            sink_on: true,
            state: State::Unavailable,
            by: None,
            runs: false,
            uploads: false,
            said: None,
        },
        Row {
            why: "a no said ahead of a module this install cannot run is kept",
            m: capacity,
            here: PERSONAL,
            choice: Off,
            sink_on: false,
            state: State::Unavailable,
            by: Some(By::You),
            runs: false,
            uploads: false,
            said: None,
        },
    ];
    for r in rows {
        let d = decide(&r.m, r.here, inputs(r.choice, r.sink_on, r.here));
        assert_eq!(
            (d.state, d.by, d.runs, d.uploads, d.said),
            (r.state, r.by, r.runs, r.uploads, r.said),
            "{}",
            r.why
        );
    }
}

/// The stricter gate: not enrolled, nothing leaves, whoever turned it on.
#[test]
fn nothing_uploads_unenrolled() {
    for m in [
        built(Class::Light, true, Upload::Asked, false),
        built(Class::Data, false, Upload::Asked, true),
    ] {
        for choice in [Choice::On, Choice::Unset] {
            let d = decide(
                &m,
                SERVER,
                Inputs {
                    enrolled: false,
                    ..inputs(choice, true, SERVER)
                },
            );
            assert!(d.runs && !d.uploads, "{choice:?} {m:?}");
        }
    }
}

/// A module that never uploads never does, the sink's on and server mode
/// alike.
#[test]
fn upload_never_is_never() {
    let m = built(Class::Private, true, Upload::Never, false);
    for here in [PERSONAL, SERVER] {
        for choice in [Choice::On, Choice::Unset, Choice::Nexthop] {
            assert!(!decide(&m, here, inputs(choice, true, here)).uploads);
        }
    }
}

/// `kicks` as built: on by its own default on every Linux install, which
/// never uploads; the sink's section is its consent, a person's on too; the
/// plugin's on and a Mac are what they are for every module.
#[test]
fn kicks_runs_by_default_and_uploads_only_when_the_sink_asks() {
    let m = *manifest("kicks").unwrap();
    let d = |choice, sink_on| decide(&m, PERSONAL, inputs(choice, sink_on, PERSONAL));
    let quiet = d(Choice::Unset, false);
    assert_eq!(
        (quiet.state, quiet.by, quiet.runs, quiet.uploads, quiet.said),
        (State::On, Some(By::Default), true, false, None)
    );
    let asked = d(Choice::Unset, true);
    assert_eq!(
        (asked.by, asked.runs, asked.uploads, asked.said),
        (Some(By::Provider), true, true, Some(Said::On))
    );
    let mine = d(Choice::On, true);
    assert_eq!(
        (mine.by, mine.uploads, mine.said),
        (Some(By::You), true, Some(Said::On))
    );
    let off = d(Choice::Off, true);
    assert_eq!(
        (off.state, off.runs, off.uploads, off.said),
        (State::Off, false, false, Some(Said::Off))
    );
    assert!(!d(Choice::Off, false).runs, "off with no sink is off too");
    let plugin = d(Choice::Nexthop, true);
    assert_eq!(
        (plugin.by, plugin.runs, plugin.uploads, plugin.said),
        (Some(By::Nexthop), true, false, Some(Said::Waiting))
    );
    let mac = Here {
        os: "macos",
        server: false,
    };
    let on_mac = decide(&m, mac, inputs(Choice::Unset, true, mac));
    assert_eq!(
        (on_mac.state, on_mac.runs, on_mac.uploads),
        (State::Unavailable, false, false)
    );
    // A server follows its section as for every module.
    let server = decide(&m, SERVER, inputs(Choice::Unset, true, SERVER));
    assert_eq!((server.by, server.uploads), (Some(By::Server), true));
}

#[test]
fn the_manifests_name_what_the_envelope_advertises() {
    let built: Vec<&str> = MANIFESTS
        .iter()
        .filter(|m| m.advertised())
        .flat_map(|m| m.versions.iter().copied())
        .collect();
    assert_eq!(built, crate::wire::MODULES_SUPPORTED);
    // Every module is built; the two that never upload are not named to a
    // sink, which has no section for them.
    assert!(MANIFESTS.iter().all(Manifest::built));
    let unnamed: Vec<&str> = MANIFESTS
        .iter()
        .filter(|m| !m.advertised())
        .map(|m| m.name)
        .collect();
    assert_eq!(unnamed, ["apps", "sockets"]);
    for m in MANIFESTS {
        for v in m.versions {
            assert_eq!(v.split('@').next(), Some(m.name), "{v}");
        }
        let consent = m.consent();
        let ending = match m.upload {
            Upload::Never => ENDING_NEVER,
            Upload::Asked => ENDING_ASKED,
        };
        assert!(consent.ends_with(ending), "{}: {consent}", m.name);
        assert!(!m.cost.is_empty() && !m.title.is_empty());
    }
    let names: Vec<&str> = MANIFESTS.iter().map(|m| m.name).collect();
    assert_eq!(
        names,
        ["apps", "sockets", "peak", "kicks", "capacity", "trace"]
    );
    // The design's defaults: kicks on everywhere, the four Nexthop's.
    let nexthop: Vec<&str> = MANIFESTS
        .iter()
        .filter(|m| m.nexthop)
        .map(|m| m.name)
        .collect();
    assert_eq!(nexthop, ["apps", "sockets", "peak", "kicks"]);
    assert!(
        MANIFESTS
            .iter()
            .filter(|m| m.default_on)
            .all(|m| m.name == "kicks")
    );
    for name in ["apps", "sockets"] {
        assert_eq!(manifest(name).unwrap().upload, Upload::Never);
    }
}

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("history.db")).unwrap();
    (dir, store)
}

#[test]
fn a_module_not_built_or_not_for_this_system_says_so_and_refuses_on() {
    let (_d, s) = store();
    let mac = Here {
        os: "macos",
        server: false,
    };
    assert_eq!(
        set_choice(&s, mac, "apps", true),
        Err(Refused::Unavailable("apps", Unavailable::Platform))
    );
    assert_eq!(choice(&s, "apps"), Choice::Unset);
    // A no ahead of it is kept.
    set_choice(&s, mac, "apps", false).unwrap();
    assert_eq!(choice(&s, "apps"), Choice::Off);
    assert!(matches!(
        set_choice(&s, mac, "nonesuch", false),
        Err(Refused::Unknown(_))
    ));
    let doc = doc(Some(&s), mac, false, 1);
    let apps = doc.modules.iter().find(|e| e.name == "apps").unwrap();
    assert_eq!(apps.state, State::Unavailable);
    assert_eq!(apps.why, Some(Unavailable::Platform));
    assert_eq!(apps.by, Some(By::You), "the no is the person's");
    // A module listed ahead of its release: none is now, so a made-up one.
    let ahead = Manifest {
        versions: &[],
        ..built(Class::Private, true, Upload::Never, false)
    };
    assert_eq!(ahead.availability(PERSONAL), Err(Unavailable::NotBuilt));
    let d = decide(&ahead, PERSONAL, inputs(Choice::On, false, PERSONAL));
    assert_eq!((d.state, d.runs), (State::Unavailable, false));
    assert_eq!(ahead.version(), None);
    assert_eq!(Unavailable::NotBuilt.words(), "not in this version yet");
}

/// `apps` and `sockets` on a person's Linux computer: off with no choice,
/// on by the person or the plugin, never anything the sink decides (they
/// have no section), and never an upload.
#[test]
fn apps_and_sockets_are_the_persons_alone() {
    let (_d, s) = store();
    for name in ["apps", "sockets"] {
        let m = manifest(name).unwrap();
        assert_eq!(
            (m.class, m.local, m.upload),
            (Class::Private, true, Upload::Never)
        );
        assert_eq!(m.availability(PERSONAL), Ok(()));
        let none = decide(m, PERSONAL, inputs(Choice::Unset, false, PERSONAL));
        assert_eq!((none.state, none.runs), (State::Off, false), "{name}");
        for choice in [Choice::On, Choice::Nexthop] {
            let d = decide(m, PERSONAL, inputs(choice, false, PERSONAL));
            assert!(
                d.runs && !d.uploads && d.said.is_none(),
                "{name} {choice:?}"
            );
        }
        set_choice(&s, PERSONAL, name, true).unwrap();
        assert_eq!(choice(&s, name), Choice::On);
    }
}

#[test]
fn a_servers_only_module_is_switched_on_a_server_only() {
    let (_d, s) = store();
    let server = Here {
        os: "linux",
        server: true,
    };
    assert_eq!(
        set_choice(&s, PERSONAL, "capacity", true),
        Err(Refused::Unavailable("capacity", Unavailable::ServersOnly))
    );
    set_choice(&s, server, "capacity", false).unwrap();
    assert_eq!(choice(&s, "capacity"), Choice::Off);
    set_choice(&s, server, "capacity", true).unwrap();
    assert_eq!(choice(&s, "capacity"), Choice::On);
}

/// `defaults nexthop` writes only where there is no choice, never over
/// one, and keeps its first time; an unreadable stored value is no
/// choice and never an on.
#[test]
fn the_plugins_defaults_never_rewrite_a_choice() {
    let (_d, s) = store();
    // Of the four, `peak` is built everywhere and `kicks` on Linux only:
    // a Mac gets the peak test alone.
    let mac = Here {
        os: "macos",
        server: false,
    };
    let (_m, on_mac) = store();
    assert_eq!(defaults_nexthop(&on_mac, mac, 1000).unwrap(), vec!["peak"]);
    let here = Here {
        os: "linux",
        server: false,
    };
    assert_eq!(
        defaults_nexthop(&s, here, 1000).unwrap(),
        vec!["apps", "sockets", "peak", "kicks"]
    );
    assert_eq!(
        s.meta_get(&defaults_key()).unwrap().as_deref(),
        Some("1000")
    );
    defaults_nexthop(&s, here, 2000).unwrap();
    assert_eq!(
        s.meta_get(&defaults_key()).unwrap().as_deref(),
        Some("1000"),
        "the first run's time is kept"
    );
    // The ones it wrote are said once.
    let d = doc(Some(&s), here, false, 1);
    assert_eq!(
        d.defaults,
        Some(Defaults {
            by: "nexthop".into(),
            at: Some(1000),
            told: false,
            line: Some(
                "Apps, socket timing, the peak test and Wi-Fi drop reasons are on, as in Nexthop."
                    .into()
            )
        })
    );
    // An unreadable choice is no choice: nothing is on in its name.
    s.meta_set(&choice_key("apps"), "garbage").unwrap();
    assert_eq!(choice(&s, "apps"), Choice::Unset);
    assert_eq!(
        doc(Some(&s), here, false, 1)
            .defaults
            .and_then(|d| d.line)
            .as_deref(),
        Some("Socket timing, the peak test and Wi-Fi drop reasons are on, as in Nexthop.")
    );
    let d = doc(Some(&on_mac), mac, false, 1);
    assert_eq!(
        d.defaults.and_then(|d| d.line).as_deref(),
        Some("The peak test is on, as in Nexthop.")
    );
    // Nothing is on in its name once the person said no to it, so nobody
    // is told anything.
    set_choice(&on_mac, mac, "peak", false).unwrap();
    let d = doc(Some(&on_mac), mac, false, 1);
    assert_eq!(
        d.defaults,
        Some(Defaults {
            by: "nexthop".into(),
            at: Some(1000),
            told: true,
            line: None
        })
    );
}

/// The same rule over a store, with a Nexthop on written by hand as a
/// later release's `defaults nexthop` would: the line is shown until told,
/// a person's off then wins and stays through another run.
#[test]
fn told_once_and_off_stays_off() {
    let (_d, s) = store();
    s.meta_set(&defaults_key(), "1000").unwrap();
    s.meta_set(&choice_key("kicks"), "nexthop").unwrap();
    s.meta_set(&choice_key("peak"), "nexthop").unwrap();
    let here = Here {
        os: "linux",
        server: false,
    };
    let d = doc(Some(&s), here, false, 1);
    assert_eq!(
        d.defaults.as_ref().unwrap().line.as_deref(),
        Some("The peak test and Wi-Fi drop reasons are on, as in Nexthop.")
    );
    // What a run of the defaults would write for the other two.
    s.meta_set(&choice_key("apps"), "nexthop").unwrap();
    s.meta_set(&choice_key("sockets"), "nexthop").unwrap();
    // The line itself, from the names.
    assert_eq!(
        told_line(&["apps", "sockets", "peak", "kicks"]).as_deref(),
        Some("Apps, socket timing, the peak test and Wi-Fi drop reasons are on, as in Nexthop.")
    );
    assert_eq!(
        told_line(&["peak"]).as_deref(),
        Some("The peak test is on, as in Nexthop.")
    );
    assert_eq!(told_line(&[]), None);
    told_nexthop(&s, 1100).unwrap();
    assert_eq!(s.meta_get(&told_key()).unwrap().as_deref(), Some("1100"));
    set_choice(&s, here, "kicks", false).unwrap();
    defaults_nexthop(&s, here, 1200).unwrap();
    assert_eq!(choice(&s, "kicks"), Choice::Off, "off stays off");
    assert_eq!(
        s.meta_get(&told_key()).unwrap().as_deref(),
        Some("1100"),
        "nothing new written, so not told again"
    );
}

#[test]
fn served_sections_are_the_ones_on() {
    use crate::wire::{CapacityCfg, Direction, KicksCfg, Modules, PeakCfg, TraceCfg};
    let capacity = |enabled: bool, target: &str| CapacityCfg {
        enabled,
        targets: vec![target.into()],
        once: None,
        every_min: 60,
        window: None,
        direction: vec![Direction::Down],
        streams: vec![1],
        seconds: 10.0,
        run_mb: 100,
        daily_mb: 1000,
    };
    let trace = TraceCfg {
        enabled: true,
        every_min: 10,
        targets: vec!["cloudflare".into()],
    };
    assert_eq!(served(&Modules::default()), Vec::<&str>::new());
    let both = Modules {
        capacity: Some(capacity(true, "cloudflare")),
        trace: Some(trace.clone()),
        kicks: Some(KicksCfg { enabled: true }),
        peak: Some(PeakCfg { enabled: true }),
    };
    assert_eq!(served(&both), ["capacity", "trace", "kicks", "peak"]);
    let off = Modules {
        capacity: Some(capacity(false, "cloudflare")),
        trace: Some(TraceCfg {
            enabled: false,
            ..trace
        }),
        kicks: Some(KicksCfg { enabled: false }),
        peak: Some(PeakCfg { enabled: false }),
    };
    assert_eq!(served(&off), Vec::<&str>::new());
}

#[test]
fn a_panel_request_is_taken_once_and_answered() {
    let dir = tempfile::tempdir().unwrap();
    let (_d, s) = store();
    let server = Here {
        os: "linux",
        server: true,
    };
    assert_eq!(take(dir.path(), 1000), Taken::Nothing);
    let req = write_choice(dir.path(), "capacity", false, 1000).unwrap();
    let Taken::Request(got) = take(dir.path(), 1001) else {
        panic!("not taken");
    };
    assert_eq!(got, req);
    assert_eq!(take(dir.path(), 1002), Taken::Nothing, "claimed means gone");
    let out = answer(&s, server, &got, 1002);
    assert!(out.ok, "{out:?}");
    assert_eq!(choice(&s, "capacity"), Choice::Off);
    write_outcome(dir.path(), &out).unwrap();
    assert_eq!(read_outcome(dir.path()), Some(out));

    let mac = Here {
        os: "macos",
        server: false,
    };
    let refused = write_choice(dir.path(), "apps", true, 1000).unwrap();
    let out = answer(&s, mac, &refused, 1003);
    assert!(
        !out.ok && out.message.contains("not on this system"),
        "{out:?}"
    );

    let told = write_told(dir.path(), 1000).unwrap();
    assert!(answer(&s, server, &told, 1004).ok);
    assert_eq!(s.meta_get(&told_key()).unwrap().as_deref(), Some("1004"));

    let mine = write_choice(dir.path(), "kicks", false, 1000).unwrap();
    assert!(!withdraw(dir.path(), "someone-else"));
    assert!(withdraw(dir.path(), &mine.id));
    assert_eq!(take(dir.path(), 1000), Taken::Nothing, "withdrawn");

    write_choice(dir.path(), "kicks", false, 1000).unwrap();
    assert!(
        matches!(
            take(dir.path(), 1000 + REQUEST_MAX_AGE_S + 1),
            Taken::Discarded(_)
        ),
        "an old request is not honoured"
    );
    std::fs::write(dir.path().join(REQUEST_FILE), b"{}").unwrap();
    assert!(matches!(take(dir.path(), 1000), Taken::Discarded(_)));
}
