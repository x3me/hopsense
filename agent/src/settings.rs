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
//! - **The tray icon on Linux** (`tray_icon`, 2026-12-26): in the bar unless
//!   turned off, and applied at once, the agent measuring either way
//!   (`design/bar-icon.md`, *Hiding the icon*). macOS and Windows have no
//!   such key: there the icon is the way in.
//!
//! Kept in the store's meta as one JSON value, beside `updates_allowed`.
//! Written by `hopsense-agent settings set` from its own connection (the
//! running agent sees the store's `data_version` move) and by the panel's
//! request file, which the agent takes, checks and saves.
//!
//! `hopsense-agent settings` also shows and sets the notification switches
//! (`notify_*`), which stay where the panel has kept them since 2026-10-04
//! (`crate::notices`, their own meta value).

use std::path::Path;

use hopsense_core::store::Store;
use serde::{Deserialize, Deserializer, Serialize};

use crate::notices::NoticeSettings;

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
/// Whether this system offers the tray icon's switch: Linux, where a
/// launcher entry and `hopsense-agent open` reach the details window
/// without it. On macOS and Windows the icon is the only way in, and an
/// engine (`config::ENGINE`, design/engine.md) has no icon at all.
pub const TRAY_ICON_HERE: bool = cfg!(target_os = "linux") && !crate::config::ENGINE;

/// The tray icon's choice, where one was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IconChoice {
    /// The person turned it on.
    On,
    /// The person turned it off: nothing but their own `on` reverses it.
    Off,
    /// Off in the Nexthop plugin's name (`modules defaults nexthop`):
    /// hidden while a reader streams `live`, the plugin's bar widget, and
    /// back once none has for a while (`Daemon::tray_hidden_now`).
    Nexthop,
}

impl IconChoice {
    fn parse(v: &str) -> Option<IconChoice> {
        match v {
            "on" => Some(IconChoice::On),
            "off" => Some(IconChoice::Off),
            "nexthop" => Some(IconChoice::Nexthop),
            _ => None,
        }
    }

    /// Who chose it, as `live.settings.tray_icon_by` says it.
    pub fn by(self) -> &'static str {
        match self {
            IconChoice::On | IconChoice::Off => "you",
            IconChoice::Nexthop => "nexthop",
        }
    }
}

/// A stored choice read back; anything else is no choice, so a value from
/// a later release never takes the other settings away with it.
fn lenient_icon<'de, D: Deserializer<'de>>(d: D) -> Result<Option<IconChoice>, D::Error> {
    let raw = Option::<serde_json::Value>::deserialize(d)?;
    Ok(raw
        .as_ref()
        .and_then(|v| v.as_str())
        .and_then(IconChoice::parse))
}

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
    /// Whether the Linux tray icon is in the bar: no choice (it is), the
    /// person's, or Nexthop's (2026-12-26). Never set off Linux.
    #[serde(deserialize_with = "lenient_icon")]
    pub tray_icon: Option<IconChoice>,
}

/// One setting by its name, as the command line and the contract say it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    PlanDown,
    PlanUp,
    CheckInterval,
    MeteredChecks,
    /// Linux only.
    TrayIcon,
    /// The notification switches (`crate::notices::NoticeSettings`).
    NotifyOutages,
    NotifyWifi,
    NotifyQuality,
}

impl Key {
    pub const ALL: [Key; 8] = [
        Key::PlanDown,
        Key::PlanUp,
        Key::CheckInterval,
        Key::MeteredChecks,
        Key::TrayIcon,
        Key::NotifyOutages,
        Key::NotifyWifi,
        Key::NotifyQuality,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Key::PlanDown => "plan_down_mbps",
            Key::PlanUp => "plan_up_mbps",
            Key::CheckInterval => "check_interval_min",
            Key::MeteredChecks => "metered_checks",
            Key::TrayIcon => "tray_icon",
            Key::NotifyOutages => "notify_outages",
            Key::NotifyWifi => "notify_wifi",
            Key::NotifyQuality => "notify_quality",
        }
    }

    pub fn parse(name: &str) -> Option<Key> {
        Key::ALL.into_iter().find(|k| k.name() == name)
    }

    /// Whether this system has the setting: every one but `tray_icon`,
    /// which is Linux's alone.
    pub fn here(self) -> bool {
        self != Key::TrayIcon || TRAY_ICON_HERE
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
            Key::MeteredChecks
            | Key::TrayIcon
            | Key::NotifyOutages
            | Key::NotifyWifi
            | Key::NotifyQuality => "on or off".into(),
        }
    }
}

/// `on`, `off` and their synonyms, or nothing.
fn on_off(v: &str) -> Option<bool> {
    match v {
        "on" | "true" | "yes" => Some(true),
        "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Why a tray icon cannot be chosen here, in no brand's name: an engine
/// has none, and on macOS and Windows the icon is the way in.
pub const NO_TRAY_ICON_HERE: &str = if crate::config::ENGINE {
    "tray_icon: this engine has no tray icon; the program that runs it shows what it measures"
} else {
    "tray_icon: only on Linux; on macOS and Windows the icon is the way in"
};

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
            tray_icon: self.tray_icon.filter(|_| TRAY_ICON_HERE),
        }
    }

    /// Whether the Linux tray icon is turned off, by the person or in
    /// Nexthop's name.
    pub fn tray_icon_off(&self) -> bool {
        self.tray_icon.is_some_and(|c| c != IconChoice::On)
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
                self.metered_checks = on_off(v).ok_or_else(refused)?;
            }
            Key::TrayIcon if !TRAY_ICON_HERE => return Err(NO_TRAY_ICON_HERE.into()),
            // No `default`: once a person has chosen, the choice is never
            // handed back to a default, as for the modules.
            Key::TrayIcon => {
                self.tray_icon = Some(if on_off(v).ok_or_else(refused)? {
                    IconChoice::On
                } else {
                    IconChoice::Off
                });
            }
            Key::NotifyOutages | Key::NotifyWifi | Key::NotifyQuality => {
                return Err(format!("{}: not one of these settings", key.name()));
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
            Key::TrayIcon => match self.tray_icon {
                None | Some(IconChoice::On) => "on".into(),
                Some(IconChoice::Off) => "off".into(),
                Some(IconChoice::Nexthop) => "off (by Nexthop)".into(),
            },
            Key::NotifyOutages | Key::NotifyWifi | Key::NotifyQuality => String::new(),
        }
    }

    /// The minutes between scheduled checks: the service's interval (never
    /// below the floor), or the person's when it is longer.
    pub fn check_every_min(&self, served_min: u64) -> u64 {
        let served = served_min.max(crate::daemon::CONTENT_INTERVAL_MIN_FLOOR);
        self.check_interval_min.map_or(served, |m| m.max(served))
    }
}

/// `modules defaults nexthop`'s half here: the tray icon off in the
/// plugin's name, on Linux and only where no choice was made, as the
/// module defaults are written. `true` when it wrote. A person who turns
/// the icon on afterwards has chosen, and the defaults never come back
/// over it.
pub fn nexthop_default(store: &Store) -> Result<bool, String> {
    let mut s = LocalSettings::load(store);
    if !TRAY_ICON_HERE || s.tray_icon.is_some() {
        return Ok(false);
    }
    s.tray_icon = Some(IconChoice::Nexthop);
    s.save(store)?;
    Ok(true)
}

/// Every setting `hopsense-agent settings` shows: the person's own, and
/// the notification switches, each kept where it always was.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct All {
    pub local: LocalSettings,
    pub notices: NoticeSettings,
}

impl All {
    pub fn load(store: &Store) -> All {
        All {
            local: LocalSettings::load(store),
            notices: NoticeSettings::load(store),
        }
    }

    /// Save the half `key` is in.
    pub fn save(&self, store: &Store, key: Key) -> Result<(), String> {
        match key {
            Key::NotifyOutages | Key::NotifyWifi | Key::NotifyQuality => self.notices.save(store),
            _ => self.local.save(store),
        }
    }

    /// `key` set to the words `value`, or why it cannot be.
    pub fn with(mut self, key: Key, value: &str) -> Result<All, String> {
        let switch = match key {
            Key::NotifyOutages => &mut self.notices.outages,
            Key::NotifyWifi => &mut self.notices.wifi,
            Key::NotifyQuality => &mut self.notices.quality,
            _ => {
                self.local = self.local.with(key, value)?;
                return Ok(self);
            }
        };
        *switch = on_off(value.trim()).ok_or_else(|| format!("{}: {}", key.name(), key.takes()))?;
        Ok(self)
    }

    /// `key`'s value as `settings get` prints it.
    pub fn words(&self, key: Key) -> String {
        let word = |on: bool| if on { "on" } else { "off" }.to_string();
        match key {
            Key::NotifyOutages => word(self.notices.outages),
            Key::NotifyWifi => word(self.notices.wifi),
            Key::NotifyQuality => word(self.notices.quality),
            _ => self.local.words(key),
        }
    }
}

/// What a person is told after setting the tray icon from a terminal: how
/// to reach HopSense without it.
pub fn tray_icon_said(s: &LocalSettings) -> &'static str {
    if s.tray_icon_off() {
        "The icon leaves the bar now and HopSense keeps measuring. Open it with `hopsense-agent open`, or HopSense in the app launcher."
    } else {
        "The icon is back in the bar within a few seconds."
    }
}

/// The settings as `live.json` says them: the choices, and what they make
/// of the schedule on this install.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Published {
    #[serde(flatten)]
    pub chosen: LocalSettings,
    /// This system offers the tray icon's switch (Linux), so `tray_icon`
    /// is a choice a reader may show.
    #[serde(default)]
    pub tray_icon_offered: bool,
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
///
/// Only the settings it names change, from `current`: the speed check's
/// section names its four, and the bar's section `tray_icon` alone
/// (2026-12-26), so neither undoes the other's. A `null` clears a plan or
/// the interval; `tray_icon` takes `on` or `off`, and only on Linux.
pub fn take_request(state_dir: &Path, now: f64, current: LocalSettings) -> Option<LocalSettings> {
    let path = state_dir.join(REQUEST);
    let read = hopsense_core::support::read_state_file(&path, 4096);
    if !matches!(read, Ok(None)) {
        let _ = std::fs::remove_file(&path);
    }
    let bytes = read.ok()??;
    let req = serde_json::from_slice::<serde_json::Value>(&bytes).ok()?;
    let req = req.as_object()?;
    let t = req.get("t").and_then(serde_json::Value::as_f64)?;
    if req.get("kind").and_then(serde_json::Value::as_str) != Some("settings")
        || !t.is_finite()
        || now - t > 600.0
        || t - now > 60.0
    {
        return None;
    }
    let plan = |v: &serde_json::Value| -> Option<Option<f64>> {
        match v {
            serde_json::Value::Null => Some(None),
            v => v.as_f64().filter(|x| plan_ok(*x)).map(Some),
        }
    };
    let mut next = current;
    for (key, v) in req {
        match key.as_str() {
            "plan_down_mbps" => next.plan_down_mbps = plan(v)?,
            "plan_up_mbps" => next.plan_up_mbps = plan(v)?,
            "check_interval_min" => {
                next.check_interval_min = match v {
                    serde_json::Value::Null => None,
                    v => Some(v.as_u64().filter(|x| interval_ok(*x))?),
                }
            }
            "metered_checks" => next.metered_checks = v.as_bool()?,
            "tray_icon" if TRAY_ICON_HERE => {
                next.tray_icon = match v.as_str()? {
                    "on" => Some(IconChoice::On),
                    "off" => Some(IconChoice::Off),
                    _ => return None,
                }
            }
            "tray_icon" => return None,
            // `kind`, `t`, and what a later panel may add.
            _ => {}
        }
    }
    Some(next)
}

/// `hopsense-agent settings`: what was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verb {
    /// Every setting, or one.
    Get(Option<Key>),
    Set(Key, String),
}

pub const USAGE: &str = "settings [get [<key>] | set <key> <value>]; keys: plan_down_mbps, plan_up_mbps, check_interval_min, metered_checks, tray_icon (Linux), notify_outages, notify_wifi, notify_quality";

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

/// The lines `settings` and `settings get` print: `key value`, one each,
/// for the settings this system has.
pub fn lines(s: &All, only: Option<Key>) -> Vec<String> {
    Key::ALL
        .into_iter()
        .filter(|k| k.here() && only.is_none_or(|o| o == *k))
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
            tray_icon: TRAY_ICON_HERE.then_some(IconChoice::Off),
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
        let all = All {
            local: planned,
            ..Default::default()
        };
        let mut said = vec![
            "plan_down_mbps 100",
            "plan_up_mbps none",
            "check_interval_min default",
            "metered_checks off",
            "tray_icon on",
            "notify_outages on",
            "notify_wifi on",
            "notify_quality on",
        ];
        if !TRAY_ICON_HERE {
            said.retain(|l| !l.starts_with("tray_icon"));
        }
        assert_eq!(lines(&all, None), said);
    }

    /// The notification switches through the same command, kept where the
    /// panel keeps them: a `notify_*` set changes that switch alone.
    #[test]
    fn the_notification_switches_are_settings_too() {
        let st = Store::open_in_memory().unwrap();
        let all = All::load(&st);
        assert_eq!(all.notices, NoticeSettings::default(), "all on");
        let off = all.with(Key::NotifyWifi, "off").unwrap();
        assert!(!off.notices.wifi);
        assert!(off.notices.outages && off.notices.quality);
        off.save(&st, Key::NotifyWifi).unwrap();
        assert_eq!(
            NoticeSettings::load(&st),
            off.notices,
            "where the panel reads it"
        );
        assert_eq!(
            LocalSettings::load(&st),
            LocalSettings::default(),
            "nothing else"
        );
        assert_eq!(
            lines(&All::load(&st), Some(Key::NotifyWifi)),
            ["notify_wifi off"]
        );
        assert!(all.with(Key::NotifyOutages, "maybe").is_err());
        assert_eq!(
            parse(&s(&["set", "notify_quality", "off"])),
            Ok(Verb::Set(Key::NotifyQuality, "off".into()))
        );
    }

    /// The tray icon: on unless turned off, Linux's alone, and no reset;
    /// Nexthop's defaults turn it off only where nobody chose, and a
    /// person's `on` stands against them.
    #[test]
    fn the_tray_icon_is_a_linux_choice_and_nexthop_never_overrides_one() {
        let st = Store::open_in_memory().unwrap();
        let base = LocalSettings::default();
        assert!(!base.tray_icon_off(), "shown by default");
        if !TRAY_ICON_HERE {
            assert_eq!(
                base.with(Key::TrayIcon, "off"),
                Err(NO_TRAY_ICON_HERE.into())
            );
            assert_eq!(nexthop_default(&st), Ok(false), "nothing to hide here");
            assert_eq!(LocalSettings::load(&st), base);
            return;
        }
        let off = base.with(Key::TrayIcon, "off").unwrap();
        assert_eq!(off.tray_icon, Some(IconChoice::Off));
        assert!(off.tray_icon_off());
        assert!(base.with(Key::TrayIcon, "default").is_err(), "no reset");
        assert_eq!(off.words(Key::TrayIcon), "off");
        // Nexthop's defaults where nobody chose.
        assert_eq!(nexthop_default(&st), Ok(true));
        let by_nexthop = LocalSettings::load(&st);
        assert_eq!(by_nexthop.tray_icon, Some(IconChoice::Nexthop));
        assert!(by_nexthop.tray_icon_off());
        assert_eq!(by_nexthop.words(Key::TrayIcon), "off (by Nexthop)");
        assert_eq!(nexthop_default(&st), Ok(false), "written once");
        // The person turns it back on, and wins for good.
        let on = by_nexthop.with(Key::TrayIcon, "on").unwrap();
        on.save(&st).unwrap();
        assert_eq!(nexthop_default(&st), Ok(false));
        assert_eq!(LocalSettings::load(&st).tray_icon, Some(IconChoice::On));
        // A value from a later release is no choice, and costs nothing else.
        st.meta_set(
            META_SETTINGS,
            r#"{"plan_down_mbps":300,"tray_icon":"sometimes"}"#,
        )
        .unwrap();
        let read = LocalSettings::load(&st);
        assert_eq!(read.tray_icon, None);
        assert_eq!(read.plan_down_mbps, Some(300.0));
    }

    #[test]
    fn a_request_is_taken_once_and_only_whole_recent_and_in_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let put = |body: &str| std::fs::write(dir.path().join(REQUEST), body).unwrap();
        let good = r#"{"kind":"settings","t":1000.0,"plan_down_mbps":100,"plan_up_mbps":null,"check_interval_min":360,"metered_checks":true}"#;
        let held = LocalSettings {
            plan_up_mbps: Some(40.0),
            tray_icon: TRAY_ICON_HERE.then_some(IconChoice::Off),
            ..Default::default()
        };
        let take = |now: f64| take_request(dir.path(), now, held);
        put(good);
        assert_eq!(
            take(1001.0),
            Some(LocalSettings {
                plan_down_mbps: Some(100.0),
                plan_up_mbps: None,
                check_interval_min: Some(360),
                metered_checks: true,
                tray_icon: held.tray_icon,
            }),
            "the four it names; the icon as it was"
        );
        assert!(!dir.path().join(REQUEST).exists());
        assert_eq!(take(1001.0), None);
        put(good);
        assert_eq!(take(2000.0), None, "stale");
        put(&good.replace("settings", "tray"));
        assert_eq!(take(1001.0), None, "not ours");
        put(&good.replace("360", "5"));
        assert_eq!(take(1001.0), None, "out of bounds");
        put(&good.replace("true", "\"yes\""));
        assert_eq!(take(1001.0), None, "not a switch");
        put(&format!(
            r#"{{"kind":"settings","t":1000.0,"pad":"{}"}}"#,
            "x".repeat(5000)
        ));
        assert_eq!(take(1001.0), None, "too long");
        // The bar's section names the icon alone.
        put(r#"{"kind":"settings","t":1000.0,"tray_icon":"on"}"#);
        if TRAY_ICON_HERE {
            assert_eq!(
                take(1001.0),
                Some(LocalSettings {
                    tray_icon: Some(IconChoice::On),
                    ..held
                })
            );
            put(r#"{"kind":"settings","t":1000.0,"tray_icon":"nexthop"}"#);
            assert_eq!(take(1001.0), None, "only the plugin's defaults write that");
        } else {
            assert_eq!(take(1001.0), None, "no tray icon to choose here");
        }
        assert!(!dir.path().join(REQUEST).exists());
        #[cfg(unix)]
        {
            let target = dir.path().join("elsewhere.json");
            std::fs::write(&target, good).unwrap();
            std::os::unix::fs::symlink(&target, dir.path().join(REQUEST)).unwrap();
            assert_eq!(take(1001.0), None, "never through a link");
            assert!(target.exists(), "the link's target is left alone");
        }
    }
}
