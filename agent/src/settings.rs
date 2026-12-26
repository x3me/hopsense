//! A person's own settings for this computer (2026-12-25): the speed of
//! the plan they pay for, how often the speed check runs, and whether it
//! runs on a phone's hotspot or a metered connection. Nexthop's
//! `planDownMbps`/`planUpMbps`, `contentSpeedIntervalMin` and
//! `meteredCare`, ported as rules of this agent's own
//! (`design/speed-check.md`, *A person's settings*).
//!
//! - **The plan is display only.** A surface may say "85 % of your plan";
//!   nothing scores from it. Speed is judged against this line's own
//!   normal, as the model has it, and never against a figure a person
//!   typed.
//! - **The interval only makes checks rarer.** The check runs every
//!   `max(the service's interval, the person's)`: a person can save data,
//!   never spend more of it than the schedule allows. The rules that bring
//!   a check forward (a network change, a band change, a low reading
//!   checked again) stay as they are.
//! - **Metered checks are off unless the person turns them on**, as every
//!   release before: a check skips a phone's hotspot and a link the
//!   system calls metered. On, it runs there too, at the cost each check
//!   says (`check_max_bytes`).
//!
//! Kept in the store's meta as one JSON value, beside `updates_allowed`.
//! Written by `hopsense-agent settings set` from its own connection (the
//! running agent sees the store's `data_version` move) and by the panel's
//! request file, which the agent takes, checks and saves.

use std::path::Path;

use hopsense_core::store::Store;
use serde::{Deserialize, Serialize};

/// Where the settings live between restarts.
pub const META_SETTINGS: &str = "local_settings";
/// The panel's request to change them, in the state directory.
pub const REQUEST: &str = "panel-settings.json";
/// A plan above this is a typing error, not a line (100 Gbit/s).
pub const PLAN_MAX_MBPS: f64 = 100_000.0;
/// The least plan a person may type.
pub const PLAN_MIN_MBPS: f64 = 0.1;
/// The longest interval a person may choose: once a day.
pub const INTERVAL_MAX_MIN: u64 = 1440;
/// The shortest: the scheduler's own floor. A choice below the service's
/// interval changes nothing, because the larger of the two is kept.
pub const INTERVAL_MIN_MIN: u64 = crate::daemon::CONTENT_INTERVAL_MIN_FLOOR;

/// The person's settings, each `None` or `false` until chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalSettings {
    /// The plan's download and upload, Mbit/s, as the person typed them.
    pub plan_down_mbps: Option<f64>,
    pub plan_up_mbps: Option<f64>,
    /// How often the speed check runs, in minutes; `None` keeps the
    /// service's (or the built-in) schedule.
    pub check_interval_min: Option<u64>,
    /// The speed check runs on a phone's hotspot and a metered link too.
    pub metered_checks: bool,
}

/// One setting by its name, as the command line and the contract say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    PlanDown,
    PlanUp,
    CheckInterval,
    MeteredChecks,
}

impl Key {
    pub const ALL: [Key; 4] = [
        Key::PlanDown,
        Key::PlanUp,
        Key::CheckInterval,
        Key::MeteredChecks,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Key::PlanDown => "plan_down_mbps",
            Key::PlanUp => "plan_up_mbps",
            Key::CheckInterval => "check_interval_min",
            Key::MeteredChecks => "metered_checks",
        }
    }

    pub fn parse(name: &str) -> Option<Key> {
        Key::ALL.into_iter().find(|k| k.name() == name)
    }

    /// What `settings` says a value may be.
    pub fn takes(self) -> String {
        match self {
            Key::PlanDown | Key::PlanUp => {
                format!("Mbit/s from {PLAN_MIN_MBPS} to {PLAN_MAX_MBPS}, or none")
            }
            Key::CheckInterval => format!(
                "minutes from {INTERVAL_MIN_MIN} to {INTERVAL_MAX_MIN}, or default; never more often than the service's schedule"
            ),
            Key::MeteredChecks => "on or off".into(),
        }
    }
}

fn plan_ok(v: f64) -> bool {
    v.is_finite() && (PLAN_MIN_MBPS..=PLAN_MAX_MBPS).contains(&v)
}

fn interval_ok(v: u64) -> bool {
    (INTERVAL_MIN_MIN..=INTERVAL_MAX_MIN).contains(&v)
}

impl LocalSettings {
    /// Each value within its bounds, and the rest as if never chosen: an
    /// edited database or an odd request never reaches the scheduler.
    pub fn clean(self) -> LocalSettings {
        LocalSettings {
            plan_down_mbps: self.plan_down_mbps.filter(|v| plan_ok(*v)),
            plan_up_mbps: self.plan_up_mbps.filter(|v| plan_ok(*v)),
            check_interval_min: self.check_interval_min.filter(|v| interval_ok(*v)),
            metered_checks: self.metered_checks,
        }
    }

    /// What was saved, or nothing chosen.
    pub fn load(store: &Store) -> LocalSettings {
        store
            .meta_get(META_SETTINGS)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str::<LocalSettings>(&s).ok())
            .unwrap_or_default()
            .clean()
    }

    pub fn save(&self, store: &Store) -> Result<(), String> {
        let json = serde_json::to_string(&self.clean()).map_err(|e| e.to_string())?;
        store
            .meta_set(META_SETTINGS, &json)
            .map_err(|e| e.to_string())
    }

    /// `key` set to the words `value`, or why it cannot be.
    pub fn with(mut self, key: Key, value: &str) -> Result<LocalSettings, String> {
        let v = value.trim();
        let cleared = matches!(v, "none" | "default" | "");
        let refused = || format!("{}: {}", key.name(), key.takes());
        match key {
            Key::PlanDown | Key::PlanUp => {
                let parsed = if cleared {
                    None
                } else {
                    Some(
                        v.parse::<f64>()
                            .ok()
                            .filter(|x| plan_ok(*x))
                            .ok_or_else(refused)?,
                    )
                };
                if key == Key::PlanDown {
                    self.plan_down_mbps = parsed;
                } else {
                    self.plan_up_mbps = parsed;
                }
            }
            Key::CheckInterval => {
                self.check_interval_min = if cleared {
                    None
                } else {
                    Some(
                        v.parse::<u64>()
                            .ok()
                            .filter(|x| interval_ok(*x))
                            .ok_or_else(refused)?,
                    )
                };
            }
            Key::MeteredChecks => {
                self.metered_checks = match v {
                    "on" | "true" | "yes" => true,
                    "off" | "false" | "no" => false,
                    _ => return Err(refused()),
                };
            }
        }
        Ok(self)
    }

    /// `key`'s value as `settings get` prints it.
    pub fn words(&self, key: Key) -> String {
        let num = |v: Option<f64>| v.map_or("none".into(), |v| format!("{v}"));
        match key {
            Key::PlanDown => num(self.plan_down_mbps),
            Key::PlanUp => num(self.plan_up_mbps),
            Key::CheckInterval => self
                .check_interval_min
                .map_or("default".into(), |m| m.to_string()),
            Key::MeteredChecks => if self.metered_checks { "on" } else { "off" }.into(),
        }
    }

    /// The minutes between scheduled checks: the service's interval (never
    /// below the floor), or the person's when it is longer.
    pub fn check_every_min(&self, served_min: u64) -> u64 {
        let served = served_min.max(crate::daemon::CONTENT_INTERVAL_MIN_FLOOR);
        self.check_interval_min.map_or(served, |m| m.max(served))
    }
}

/// The settings as `live.json` says them: the choices, and what they make
/// of the schedule on this install.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Published {
    #[serde(flatten)]
    pub chosen: LocalSettings,
    /// The minutes between scheduled checks now.
    pub check_every_min: u64,
    /// The most one check can move on this install, both ways, bytes: the
    /// cost a person turning on metered checks is told.
    pub check_max_bytes: u64,
}

/// The panel's request, taken once: the file is removed whatever it holds,
/// and only a whole, recent request is acted on, as the tray display's is.
/// Opened without following a link, read only while a regular file of at
/// most 4 KB. A value out of bounds is refused with the whole request, so
/// a half-applied set never happens.
pub fn take_request(state_dir: &Path, now: f64) -> Option<LocalSettings> {
    let path = state_dir.join(REQUEST);
    let read = hopsense_core::support::read_state_file(&path, 4096);
    if !matches!(read, Ok(None)) {
        let _ = std::fs::remove_file(&path);
    }
    let bytes = read.ok()??;
    #[derive(Deserialize)]
    struct Request {
        kind: String,
        t: f64,
        #[serde(flatten)]
        settings: LocalSettings,
    }
    let req = serde_json::from_slice::<Request>(&bytes).ok()?;
    if req.kind != "settings" || !req.t.is_finite() || now - req.t > 600.0 || req.t - now > 60.0 {
        return None;
    }
    (req.settings.clean() == req.settings).then_some(req.settings)
}

/// `hopsense-agent settings`: what was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verb {
    /// Every setting, or one.
    Get(Option<Key>),
    Set(Key, String),
}

pub const USAGE: &str = "settings [get [<key>] | set <key> <value>]; keys: plan_down_mbps, plan_up_mbps, check_interval_min, metered_checks";

pub fn parse(args: &[String]) -> Result<Verb, String> {
    let key = |name: &str| Key::parse(name).ok_or_else(|| format!("no setting {name}: {USAGE}"));
    match args {
        [] => Ok(Verb::Get(None)),
        [get] if get == "get" => Ok(Verb::Get(None)),
        [get, name] if get == "get" => Ok(Verb::Get(Some(key(name)?))),
        [set, name, value] if set == "set" => Ok(Verb::Set(key(name)?, value.clone())),
        _ => Err(USAGE.into()),
    }
}

/// The lines `settings` and `settings get` print: `key value`, one each.
pub fn lines(s: &LocalSettings, only: Option<Key>) -> Vec<String> {
    Key::ALL
        .into_iter()
        .filter(|k| only.is_none_or(|o| o == *k))
        .map(|k| format!("{} {}", k.name(), s.words(k)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn nothing_chosen_keeps_every_release_before() {
        let st = Store::open_in_memory().unwrap();
        let none = LocalSettings::load(&st);
        assert_eq!(none, LocalSettings::default());
        assert!(!none.metered_checks, "metered checks stay off by default");
        assert_eq!(none.check_every_min(60), 60);
        assert_eq!(none.check_every_min(5), 15, "never below the floor");
    }

    #[test]
    fn a_chosen_interval_only_makes_checks_rarer() {
        let s = LocalSettings {
            check_interval_min: Some(180),
            ..Default::default()
        };
        assert_eq!(s.check_every_min(60), 180);
        assert_eq!(s.check_every_min(240), 240, "the service's longer one wins");
        let quick = LocalSettings {
            check_interval_min: Some(15),
            ..Default::default()
        };
        assert_eq!(quick.check_every_min(60), 60, "never more often");
    }

    #[test]
    fn kept_between_restarts_and_odd_values_are_not_choices() {
        let st = Store::open_in_memory().unwrap();
        let chosen = LocalSettings {
            plan_down_mbps: Some(300.0),
            plan_up_mbps: Some(50.0),
            check_interval_min: Some(360),
            metered_checks: true,
        };
        chosen.save(&st).unwrap();
        assert_eq!(LocalSettings::load(&st), chosen);
        st.meta_set(
            META_SETTINGS,
            r#"{"plan_down_mbps":-3,"plan_up_mbps":1e9,"check_interval_min":1,"metered_checks":true}"#,
        )
        .unwrap();
        assert_eq!(
            LocalSettings::load(&st),
            LocalSettings {
                metered_checks: true,
                ..Default::default()
            }
        );
        st.meta_set(META_SETTINGS, "not json").unwrap();
        assert_eq!(LocalSettings::load(&st), LocalSettings::default());
    }

    #[test]
    fn the_command_line_takes_each_key_within_its_bounds() {
        let base = LocalSettings::default();
        let set = |k, v: &str| base.with(k, v);
        assert_eq!(
            set(Key::PlanDown, "300").unwrap().plan_down_mbps,
            Some(300.0)
        );
        assert_eq!(set(Key::PlanUp, "0.5").unwrap().plan_up_mbps, Some(0.5));
        assert!(set(Key::PlanDown, "0").is_err());
        assert!(set(Key::PlanDown, "NaN").is_err());
        assert!(set(Key::PlanDown, "200000").is_err());
        assert_eq!(
            set(Key::CheckInterval, "1440").unwrap().check_interval_min,
            Some(1440)
        );
        assert!(set(Key::CheckInterval, "1441").is_err());
        assert!(set(Key::CheckInterval, "14").is_err());
        assert!(set(Key::CheckInterval, "1.5").is_err());
        assert!(set(Key::MeteredChecks, "on").unwrap().metered_checks);
        assert!(set(Key::MeteredChecks, "maybe").is_err());
        let chosen = set(Key::CheckInterval, "120").unwrap();
        assert_eq!(chosen.with(Key::CheckInterval, "default").unwrap(), base);
        let planned = set(Key::PlanDown, "100").unwrap();
        assert_eq!(planned.with(Key::PlanDown, "none").unwrap(), base);
        assert_eq!(
            parse(&s(&["set", "metered_checks", "on"])),
            Ok(Verb::Set(Key::MeteredChecks, "on".into()))
        );
        assert_eq!(parse(&s(&[])), Ok(Verb::Get(None)));
        assert_eq!(
            parse(&s(&["get", "plan_up_mbps"])),
            Ok(Verb::Get(Some(Key::PlanUp)))
        );
        assert!(parse(&s(&["get", "speed"])).is_err());
        assert!(parse(&s(&["set", "plan_up_mbps"])).is_err());
        assert_eq!(
            lines(&planned, None),
            vec![
                "plan_down_mbps 100",
                "plan_up_mbps none",
                "check_interval_min default",
                "metered_checks off"
            ]
        );
    }

    #[test]
    fn a_request_is_taken_once_and_only_whole_recent_and_in_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let put = |body: &str| std::fs::write(dir.path().join(REQUEST), body).unwrap();
        let good = r#"{"kind":"settings","t":1000.0,"plan_down_mbps":100,"plan_up_mbps":null,"check_interval_min":360,"metered_checks":true}"#;
        put(good);
        assert_eq!(
            take_request(dir.path(), 1001.0),
            Some(LocalSettings {
                plan_down_mbps: Some(100.0),
                plan_up_mbps: None,
                check_interval_min: Some(360),
                metered_checks: true,
            })
        );
        assert!(!dir.path().join(REQUEST).exists());
        assert_eq!(take_request(dir.path(), 1001.0), None);
        put(good);
        assert_eq!(take_request(dir.path(), 2000.0), None, "stale");
        put(&good.replace("settings", "tray"));
        assert_eq!(take_request(dir.path(), 1001.0), None, "not ours");
        put(&good.replace("360", "5"));
        assert_eq!(take_request(dir.path(), 1001.0), None, "out of bounds");
        put(&format!(
            r#"{{"kind":"settings","t":1000.0,"pad":"{}"}}"#,
            "x".repeat(5000)
        ));
        assert_eq!(take_request(dir.path(), 1001.0), None, "too long");
        assert!(!dir.path().join(REQUEST).exists());
        #[cfg(unix)]
        {
            let target = dir.path().join("elsewhere.json");
            std::fs::write(&target, good).unwrap();
            std::os::unix::fs::symlink(&target, dir.path().join(REQUEST)).unwrap();
            assert_eq!(
                take_request(dir.path(), 1001.0),
                None,
                "never through a link"
            );
            assert!(target.exists(), "the link's target is left alone");
        }
    }
}
