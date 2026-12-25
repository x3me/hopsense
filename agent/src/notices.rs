//! Quality alerts on the desktop (since 2026-10-04).
//!
//! The tray's case, held long enough, becomes one notification saying
//! where the trouble is, and its end a second. Four categories, each
//! from the cases `tray::verdict::case_of` already decides:
//!
//! | Category | Cases | Held for |
//! |---|---|---|
//! | Wi-Fi | `Local`; `LocalLoss` below good | 10 min |
//! | Internet | `Isp`, `Beyond`, `SpeedLow` | 15 min |
//! | Websites | `LookupsFailing` | 5 min |
//! | Part of the internet | `PartUnreachable` | 5 min, as Websites |
//!
//! The rules, in the order `QualityWatch::observe` applies them:
//!
//! 1. Nothing while the measurements are paused, during an outage (the
//!    outage notices speak for those), on a sign-in page, or with no way
//!    out. Whatever was held is forgotten, and an alert that was shown is
//!    not followed by "back to normal": its end was not watched.
//! 2. Only watched time counts. A look more than `leg::UNWATCHED_AFTER_S`
//!    after the last, or a seam the loop reports (`lost_sight`), starts
//!    every run again and forgets the alerts shown, as an outage's end
//!    nobody saw is never announced.
//! 3. A run belongs to one network: a different fingerprint starts again.
//! 4. A category is held across its own cases (`Isp` to `Beyond` to
//!    `SpeedLow` is one internet run); the form is the one current when
//!    the alert is shown.
//! 5. At most one alert per category per network in `COOLDOWN_S`.
//! 6. Only once this network has been watched for an hour, Reliability's
//!    own floor (`score::RELIABILITY_MIN_WATCHED_S`, from
//!    `Store::reliability`): a machine's first minutes somewhere new are
//!    not yet its normal.
//! 7. The person's switches (`NoticeSettings`). A category switched off
//!    forgets what it held, so no "back to normal" follows either.
//! 8. "Back to normal" only for an alert that was shown, once the case has
//!    been out of its category for `RECOVERED_AFTER_S`.
//! 9. While this computer is using most of the line (`crate::own_traffic`,
//!    design/own-traffic.md), the Wi-Fi and internet
//!    categories hold: their runs start again and nothing fires, because
//!    this computer's own download explains a slowdown on the Wi-Fi, past
//!    the router and in Speed alike. An alert already shown is forgotten
//!    rather than followed by "back to normal": what ended it was the
//!    download, not the line recovering. Websites is not held: a load
//!    does not stop names resolving.
//!
//! Pure but for `NoticeSettings::load`/`save` and the request file, so the
//! tests drive every rule on every platform.

use std::collections::HashMap;
use std::path::Path;

use hopsense_core::leg::UNWATCHED_AFTER_S;
use hopsense_core::store::Store;
use serde::{Deserialize, Serialize};

use crate::control::Snapshot;
use crate::own_traffic::Level;
use crate::tray::verdict::{self, Case, NoticeForm};

/// Where the switches live between restarts.
pub const META_NOTICES: &str = "notices";
/// The panel's request to change them, in the state directory.
pub const REQUEST: &str = "panel-notices.json";

pub const WIFI_AFTER_S: f64 = 600.0;
pub const INTERNET_AFTER_S: f64 = 900.0;
pub const WEBSITES_AFTER_S: f64 = 300.0;
/// How long a case must have left its category before an alert that was
/// shown is followed by its end: a case that dips out for a tick and
/// returns is the same trouble.
pub const RECOVERED_AFTER_S: f64 = 120.0;
pub const COOLDOWN_S: f64 = 4.0 * 3600.0;
/// How long a reading of the watched time is reused while an alert waits
/// on it: a day's lookback is not a query for every two seconds.
const HISTORY_FRESH_S: f64 = 60.0;

/// The person's three switches, all on unless turned off. Update notices
/// have none: an update that installed is always said.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoticeSettings {
    /// Outages and their recovery (`Daemon::announce_outage`).
    pub outages: bool,
    /// The Wi-Fi alert.
    pub wifi: bool,
    /// The internet and websites alerts.
    pub quality: bool,
}

impl Default for NoticeSettings {
    fn default() -> Self {
        Self {
            outages: true,
            wifi: true,
            quality: true,
        }
    }
}

impl NoticeSettings {
    /// What was saved, or all on. An unreadable value is not a no.
    pub fn load(store: &Store) -> Self {
        store
            .meta_get(META_NOTICES)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, store: &Store) -> Result<(), String> {
        let json = serde_json::to_string(self).map_err(|e| e.to_string())?;
        store
            .meta_set(META_NOTICES, &json)
            .map_err(|e| e.to_string())
    }
}

/// The panel's request, taken once: the file is removed whatever it holds,
/// and only a whole, recent request is acted on, as the check request is.
pub fn take_request(state_dir: &Path, now: f64) -> Option<NoticeSettings> {
    let path = state_dir.join(REQUEST);
    let mut file = std::fs::File::open(&path).ok()?;
    let read = hopsense_core::wire::read_capped(&mut file, 4096);
    drop(file);
    let _ = std::fs::remove_file(&path);
    #[derive(Deserialize)]
    struct Request {
        kind: String,
        t: f64,
        outages: bool,
        wifi: bool,
        quality: bool,
    }
    let Ok((bytes, false)) = read else {
        return None;
    };
    let req = serde_json::from_slice::<Request>(&bytes).ok()?;
    if req.kind != "notices" || !req.t.is_finite() || now - req.t > 600.0 || req.t - now > 60.0 {
        return None;
    }
    Some(NoticeSettings {
        outages: req.outages,
        wifi: req.wifi,
        quality: req.quality,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Wifi,
    Internet,
    Websites,
    /// Part of the internet not answering while the rest does, with the
    /// websites alert's timing and switch: what a person meets is the same,
    /// some websites will not load. A category of its own, so failing names
    /// and an unreachable part each say themselves once.
    Part,
}

impl Category {
    const ALL: [Category; 4] = [
        Category::Wifi,
        Category::Internet,
        Category::Websites,
        Category::Part,
    ];

    pub fn after_s(self) -> f64 {
        match self {
            Category::Wifi => WIFI_AFTER_S,
            Category::Internet => INTERNET_AFTER_S,
            Category::Websites | Category::Part => WEBSITES_AFTER_S,
        }
    }

    fn allowed(self, s: &NoticeSettings) -> bool {
        match self {
            Category::Wifi => s.wifi,
            Category::Internet | Category::Websites | Category::Part => s.quality,
        }
    }

    /// Whether this computer using most of the line explains this
    /// category's trouble, so it waits (rule 9). A slow Wi-Fi, a slow line
    /// past the router and a low Speed can all be a download; failing
    /// names cannot.
    fn held_by_own_traffic(self) -> bool {
        match self {
            Category::Wifi | Category::Internet => true,
            // Nor does a load make a network stop answering.
            Category::Websites | Category::Part => false,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Which of `verdict.json`'s `notices` forms is said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Wifi,
    WifiWired,
    WifiTether,
    Internet,
    InternetWired,
    InternetTether,
    InternetVpn,
    Speed,
    Websites,
    Part,
    PartWired,
}

impl Form {
    #[cfg(test)]
    pub const ALL: [Form; 11] = [
        Form::Wifi,
        Form::WifiWired,
        Form::WifiTether,
        Form::Internet,
        Form::InternetWired,
        Form::InternetTether,
        Form::InternetVpn,
        Form::Speed,
        Form::Websites,
        Form::Part,
        Form::PartWired,
    ];

    /// The form's key in `verdict.json`.
    #[cfg(test)]
    pub fn key(self) -> &'static str {
        match self {
            Form::Wifi => "wifi",
            Form::WifiWired => "wifi_wired",
            Form::WifiTether => "wifi_tether",
            Form::Internet => "internet",
            Form::InternetWired => "internet_wired",
            Form::InternetTether => "internet_tether",
            Form::InternetVpn => "internet_vpn",
            Form::Speed => "speed",
            Form::Websites => "websites",
            Form::Part => "part",
            Form::PartWired => "part_wired",
        }
    }

    pub fn category(self) -> Category {
        match self {
            Form::Wifi | Form::WifiWired | Form::WifiTether => Category::Wifi,
            Form::Internet
            | Form::InternetWired
            | Form::InternetTether
            | Form::InternetVpn
            | Form::Speed => Category::Internet,
            Form::Websites => Category::Websites,
            Form::Part | Form::PartWired => Category::Part,
        }
    }

    fn words(self) -> &'static NoticeForm {
        let n = &verdict::spec().notices;
        match self {
            Form::Wifi => &n.wifi,
            Form::WifiWired => &n.wifi_wired,
            Form::WifiTether => &n.wifi_tether,
            Form::Internet => &n.internet,
            Form::InternetWired => &n.internet_wired,
            Form::InternetTether => &n.internet_tether,
            Form::InternetVpn => &n.internet_vpn,
            Form::Speed => &n.speed,
            Form::Websites => &n.websites,
            Form::Part => &n.part,
            Form::PartWired => &n.part_wired,
        }
    }

    pub fn alert(self) -> Notice {
        let (title, body) = &self.words().alert;
        Notice { title, body }
    }

    pub fn recovered(self) -> Notice {
        let (title, body) = &self.words().recovered;
        Notice { title, body }
    }
}

/// The form for the tray's case on this path, or none when the case is in
/// no category. On a phone hotspot the near stop is the phone and nothing
/// past it is the ISP's alone; through a VPN everything past the router is
/// one leg with the tunnel. Neither names the ISP, as no tray sentence
/// does; a hotspot is said before a VPN, as the tray says it.
pub fn form_of(s: &Snapshot) -> Option<Form> {
    let legs = &s.legs;
    match verdict::case_of(s) {
        Case::Local if legs.tether => Some(Form::WifiTether),
        Case::Local if legs.wireless => Some(Form::Wifi),
        Case::Local => Some(Form::WifiWired),
        Case::Isp | Case::Beyond if legs.tether => Some(Form::InternetTether),
        Case::Isp | Case::Beyond if legs.vpn => Some(Form::InternetVpn),
        Case::Isp | Case::Beyond if legs.wireless => Some(Form::Internet),
        Case::Isp | Case::Beyond => Some(Form::InternetWired),
        Case::SpeedLow => Some(Form::Speed),
        Case::LookupsFailing => Some(Form::Websites),
        // "Not in your Wi-Fi" on Wi-Fi and on a phone's hotspot, which a
        // person reaches over Wi-Fi; "not in your network" on a cable.
        Case::PartUnreachable if legs.wireless || legs.tether => Some(Form::Part),
        Case::PartUnreachable => Some(Form::PartWired),
        // Below good the loss is what slowed things down, and it is the
        // Wi-Fi's: the Wi-Fi's alert, by its timing and switch, where the
        // hop split had raised "It is not your Wi-Fi" (2026-11-15).
        Case::LocalLoss if below_good(s) && legs.tether => Some(Form::WifiTether),
        Case::LocalLoss if below_good(s) && legs.wireless => Some(Form::Wifi),
        Case::LocalLoss if below_good(s) => Some(Form::WifiWired),
        // In place of fine it is said in the tray and the panel, never on
        // the desktop: the tray and the panel are enough (decided 2026-10-14,
        // design/wifi-loss.md).
        Case::LocalLoss => None,
        // This computer blocking the probes is no fault of the Wi-Fi, the
        // line or the names, so it raises none of their alerts; the tray
        // and the panel say it while it lasts.
        Case::InternetBlocked => None,
        _ => None,
    }
}

/// The index under the blame floor: a case there explains a slowdown.
fn below_good(s: &Snapshot) -> bool {
    s.index
        .is_some_and(|i| i < verdict::spec().dominance.blame_below_index)
}

/// A notification to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: &'static str,
    pub body: &'static str,
}

/// One look: the snapshot the tray was just given, on this network.
pub struct Look<'a> {
    pub now: f64,
    pub snapshot: &'a Snapshot,
    /// The network's fingerprint; `None` with no network to be on.
    pub network: Option<&'a str>,
    pub settings: NoticeSettings,
}

#[derive(Clone, Copy, Debug, Default)]
struct Run {
    /// Since when the category has held, watched throughout.
    since: Option<f64>,
    /// The alert shown and not yet followed by its end.
    shown: Option<Shown>,
}

#[derive(Clone, Copy, Debug)]
struct Shown {
    form: Form,
    /// Since when the case has been out of the category.
    left: Option<f64>,
}

#[derive(Debug, Default)]
pub struct QualityWatch {
    last: Option<f64>,
    network: Option<String>,
    runs: [Run; 4],
    /// When each category last alerted on each network.
    told: HashMap<(Category, String), f64>,
    /// The last reading of the watched-time gate: when, and its answer.
    history: Option<(f64, bool)>,
}

impl QualityWatch {
    /// The loop lost sight (`Daemon::lose_sight`): what was held was not
    /// watched to its end.
    pub fn lost_sight(&mut self) {
        self.runs = Default::default();
    }

    /// `history_ok` says whether this network has been watched long
    /// enough; it is asked only when an alert is otherwise due.
    pub fn observe(&mut self, look: Look, history_ok: impl FnOnce() -> bool) -> Vec<Notice> {
        let now = look.now;
        let s = look.snapshot;
        if self
            .last
            .is_some_and(|last| now < last || now - last > UNWATCHED_AFTER_S)
        {
            self.lost_sight();
        }
        self.last = Some(now);
        let quiet = s.paused
            || s.outage_since.is_some()
            || s.captive_since.is_some()
            || matches!(
                s.state.as_str(),
                "paused" | "no-route" | "captive" | "local-down" | "wan-down" | "tunnel-down"
            );
        let Some(network) = look.network.filter(|_| !quiet) else {
            self.lost_sight();
            return Vec::new();
        };
        if self.network.as_deref() != Some(network) {
            self.lost_sight();
            self.network = Some(network.to_string());
            self.history = None;
        }
        let current = form_of(s);
        let busy = s.own.is_some_and(|o| o.level == Level::Most);
        let mut history_ok = Some(history_ok);
        let mut out = Vec::new();
        for category in Category::ALL {
            let run = &mut self.runs[category.index()];
            if !category.allowed(&look.settings) {
                *run = Run::default();
                continue;
            }
            if busy && category.held_by_own_traffic() {
                *run = Run::default();
                continue;
            }
            let Some(form) = current.filter(|f| f.category() == category) else {
                run.since = None;
                if let Some(shown) = run.shown.as_mut() {
                    let left = *shown.left.get_or_insert(now);
                    if now - left >= RECOVERED_AFTER_S {
                        out.push(shown.form.recovered());
                        run.shown = None;
                    }
                }
                continue;
            };
            let since = *run.since.get_or_insert(now);
            if let Some(shown) = run.shown.as_mut() {
                shown.left = None;
                continue;
            }
            let key = (category, network.to_string());
            let due = now - since >= category.after_s()
                && self.told.get(&key).is_none_or(|t| now - t >= COOLDOWN_S);
            if !due {
                continue;
            }
            let watched = match self.history {
                Some((at, ok)) if now - at < HISTORY_FRESH_S => ok,
                _ => {
                    let ok = history_ok.take().is_some_and(|f| f());
                    self.history = Some((now, ok));
                    ok
                }
            };
            if !watched {
                continue;
            }
            let mut notice = form.alert();
            // Whose DNS server it is, when a check has settled it: never a
            // public one, which only the panel's (i) names (2026-11-04).
            if form == Form::Websites {
                if let Some(f) = &s.lookups_cause {
                    notice.body = f.alert();
                }
            }
            out.push(notice);
            run.shown = Some(Shown { form, left: None });
            self.told.insert(key, now);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Legs;

    const NET: &str = "net-a";
    /// The loop looks every two seconds; a run starts at the first look that
    /// sees it, so it has held `after` one look after `run(after)`.
    const LOOK: f64 = 2.0;

    /// A snapshot whose case is `Local` on Wi-Fi: delay made the index low
    /// and the near leg holds most of the round trip.
    fn wifi_slow() -> Snapshot {
        Snapshot {
            state: "ok".into(),
            has_data: true,
            enrolled: true,
            index: Some(50),
            responsiveness: Some(40.0),
            legs: Legs {
                local_ms: Some(80.0),
                internet_ms: Some(20.0),
                total_ms: Some(100.0),
                wireless: true,
                local_p95: Some(80.0),
                internet_p95: Some(20.0),
                ..Legs::default()
            },
            ..Snapshot::default()
        }
    }

    /// `Beyond`: the leg past the router holds the round trip.
    fn internet_slow() -> Snapshot {
        let mut s = wifi_slow();
        s.legs.local_ms = Some(3.0);
        s.legs.internet_ms = Some(97.0);
        s.legs.local_p95 = Some(3.0);
        s.legs.internet_p95 = Some(97.0);
        s
    }

    fn speed_low() -> Snapshot {
        let mut s = wifi_slow();
        s.responsiveness = Some(95.0);
        s.reliability = Some(100.0);
        s.speed.score = Some(30.0);
        s.speed.scored = true;
        s
    }

    fn lookups_failing() -> Snapshot {
        Snapshot {
            state: "ok".into(),
            has_data: true,
            index: Some(95),
            lookups_failing_since: Some(0.0),
            ..Snapshot::default()
        }
    }

    fn healthy() -> Snapshot {
        Snapshot {
            state: "ok".into(),
            has_data: true,
            index: Some(95),
            responsiveness: Some(95.0),
            legs: Legs {
                wireless: true,
                ..Legs::default()
            },
            ..Snapshot::default()
        }
    }

    struct Clock {
        w: QualityWatch,
        t: f64,
        settings: NoticeSettings,
        history: bool,
        asked: usize,
    }

    impl Clock {
        fn new() -> Self {
            Self {
                w: QualityWatch::default(),
                t: 1_000_000.0,
                settings: NoticeSettings::default(),
                history: true,
                asked: 0,
            }
        }

        /// Looks every two seconds, as the loop does, for `seconds`.
        fn run(&mut self, seconds: f64, s: &Snapshot) -> Vec<Notice> {
            self.run_on(seconds, s, NET)
        }

        fn run_on(&mut self, seconds: f64, s: &Snapshot, net: &str) -> Vec<Notice> {
            let mut out = Vec::new();
            let end = self.t + seconds;
            while self.t < end {
                self.t += 2.0;
                let history = self.history;
                let asked = &mut self.asked;
                out.extend(self.w.observe(
                    Look {
                        now: self.t,
                        snapshot: s,
                        network: Some(net),
                        settings: self.settings,
                    },
                    || {
                        *asked += 1;
                        history
                    },
                ));
            }
            out
        }
    }

    fn titles(n: &[Notice]) -> Vec<&'static str> {
        n.iter().map(|n| n.title).collect()
    }

    /// The same snapshot with this computer using most of its line, or
    /// only some of it.
    fn own(mut s: Snapshot, level: Level) -> Snapshot {
        s.own = Some(crate::own_traffic::Reading {
            down_mbps: 160.0,
            line_down_mbps: Some(200.0),
            down_share: Some(0.8),
            down_busy: true,
            level,
            ..Default::default()
        });
        s
    }

    #[test]
    fn the_cases_map_to_their_forms() {
        assert_eq!(form_of(&wifi_slow()), Some(Form::Wifi));
        let mut wired = wifi_slow();
        wired.legs.wireless = false;
        assert_eq!(form_of(&wired), Some(Form::WifiWired));
        let mut phone = wifi_slow();
        phone.legs.tether = true;
        assert_eq!(form_of(&phone), Some(Form::WifiTether));
        assert_eq!(form_of(&internet_slow()), Some(Form::Internet));
        let mut wired = internet_slow();
        wired.legs.wireless = false;
        assert_eq!(form_of(&wired), Some(Form::InternetWired));
        let mut tunnel = internet_slow();
        tunnel.legs.vpn = true;
        assert_eq!(form_of(&tunnel), Some(Form::InternetVpn));
        // A hotspot through a VPN is said as the hotspot, as the tray does.
        tunnel.legs.tether = true;
        assert_eq!(form_of(&tunnel), Some(Form::InternetTether));
        let mut isp = internet_slow();
        isp.legs.isp_ms = Some(90.0);
        isp.legs.internet_ms = Some(7.0);
        isp.legs.isp_p95 = Some(90.0);
        isp.legs.internet_p95 = Some(7.0);
        assert_eq!(verdict::case_of(&isp), Case::Isp);
        assert_eq!(form_of(&isp), Some(Form::Internet));
        assert_eq!(form_of(&speed_low()), Some(Form::Speed));
        assert_eq!(form_of(&lookups_failing()), Some(Form::Websites));
        assert_eq!(form_of(&healthy()), None);
    }

    #[test]
    fn part_of_the_internet_has_the_websites_timing_and_the_links_words() {
        let mut s = wifi_slow();
        s.part_unreachable_since = Some(0.0);
        s.legs.wireless = true;
        assert_eq!(form_of(&s), Some(Form::Part));
        s.legs.wireless = false;
        assert_eq!(form_of(&s), Some(Form::PartWired));
        s.legs.tether = true;
        assert_eq!(form_of(&s), Some(Form::Part));
        assert_eq!(Form::Part.category().after_s(), WEBSITES_AFTER_S);
        assert!(!Category::Part.held_by_own_traffic());
        let off = NoticeSettings {
            quality: false,
            ..NoticeSettings::default()
        };
        assert!(!Category::Part.allowed(&off));
        assert!(Category::Part.allowed(&NoticeSettings::default()));
        // Its own category: failing names and an unreachable part each
        // say themselves once.
        assert_ne!(Form::Part.category(), Form::Websites.category());
    }

    #[test]
    fn every_form_says_the_spec_words() {
        let spec: serde_json::Value =
            serde_json::from_str(include_str!("../../spec/verdict.json")).unwrap();
        for form in Form::ALL {
            let words = &spec["notices"][form.key()];
            for (part, notice) in [("alert", form.alert()), ("recovered", form.recovered())] {
                let pair = &words[part];
                assert_eq!(
                    notice.title,
                    pair[0].as_str().unwrap(),
                    "{} {part}",
                    form.key()
                );
                assert_eq!(
                    notice.body,
                    pair[1].as_str().unwrap(),
                    "{} {part}",
                    form.key()
                );
                assert!(!notice.title.is_empty() && !notice.body.is_empty());
                // A notification is read in a glance; the platforms cut a
                // title near fifty characters.
                assert!(notice.title.chars().count() <= 50, "{}", notice.title);
            }
        }
        // The table's own words, as approved.
        assert_eq!(
            Form::Wifi.alert().title,
            "Your Wi-Fi is slowing things down"
        );
        assert_eq!(
            Form::Wifi.alert().body,
            "The line past your router is fine."
        );
        assert_eq!(Form::Internet.alert().title, "Your internet is struggling");
        assert!(
            Form::Internet
                .alert()
                .body
                .starts_with("It is not your Wi-Fi")
        );
        assert_eq!(Form::Websites.alert().title, "Websites may not load");
        assert_eq!(
            Form::Websites.alert().body,
            "Name lookups are failing while the connection answers."
        );
        // Neither a hotspot's nor a tunnel's words name the ISP.
        for form in [Form::WifiTether, Form::InternetTether, Form::InternetVpn] {
            for n in [form.alert(), form.recovered()] {
                assert!(!format!("{} {}", n.title, n.body).contains("ISP"));
            }
        }
    }

    #[test]
    fn each_category_waits_its_own_time() {
        for (s, after, form) in [
            (wifi_slow(), WIFI_AFTER_S, Form::Wifi),
            (internet_slow(), INTERNET_AFTER_S, Form::Internet),
            (lookups_failing(), WEBSITES_AFTER_S, Form::Websites),
        ] {
            let mut c = Clock::new();
            assert!(c.run(after, &s).is_empty(), "{form:?} before its time");
            assert_eq!(c.run(LOOK, &s), vec![form.alert()], "{form:?} at its time");
            // Once: the trouble going on is not news.
            assert!(c.run(3600.0, &s).is_empty());
        }
    }

    #[test]
    fn an_interruption_starts_the_run_again() {
        let mut c = Clock::new();
        c.run(WIFI_AFTER_S - 60.0, &wifi_slow());
        c.run(LOOK, &healthy());
        assert!(c.run(WIFI_AFTER_S, &wifi_slow()).is_empty());
        assert_eq!(
            titles(&c.run(LOOK, &wifi_slow())),
            vec!["Your Wi-Fi is slowing things down"]
        );
    }

    #[test]
    fn the_internet_run_holds_across_its_cases() {
        let mut c = Clock::new();
        c.run(INTERNET_AFTER_S / 2.0, &internet_slow());
        // Speed the lowest pillar for the rest: the same category, and the
        // form is the one current when the alert is shown.
        let out = c.run(INTERNET_AFTER_S / 2.0 + LOOK, &speed_low());
        assert_eq!(out, vec![Form::Speed.alert()]);
    }

    #[test]
    fn the_end_is_said_only_after_an_alert_and_two_minutes_out() {
        let mut c = Clock::new();
        // Never shown: nothing to follow up.
        c.run(WIFI_AFTER_S - 60.0, &wifi_slow());
        assert!(c.run(600.0, &healthy()).is_empty());
        // Shown, and out for less than two minutes: not over.
        assert_eq!(c.run(WIFI_AFTER_S + LOOK, &wifi_slow()).len(), 1);
        assert!(c.run(RECOVERED_AFTER_S - 4.0, &healthy()).is_empty());
        // Back in before the two minutes: the same trouble, no second alert.
        assert!(c.run(60.0, &wifi_slow()).is_empty());
        assert!(c.run(RECOVERED_AFTER_S, &healthy()).is_empty());
        assert_eq!(c.run(LOOK, &healthy()), vec![Form::Wifi.recovered()]);
        assert!(c.run(600.0, &healthy()).is_empty());
    }

    #[test]
    fn the_end_is_said_in_the_alerts_own_form() {
        let mut c = Clock::new();
        let mut wired = wifi_slow();
        wired.legs.wireless = false;
        c.run(WIFI_AFTER_S + LOOK, &wired);
        let out = c.run(RECOVERED_AFTER_S + LOOK, &healthy());
        assert_eq!(titles(&out), vec!["Your network is back to normal"]);
    }

    #[test]
    fn once_per_category_per_network_in_four_hours() {
        let mut c = Clock::new();
        assert_eq!(c.run(WIFI_AFTER_S + LOOK, &wifi_slow()).len(), 1);
        assert_eq!(c.run(RECOVERED_AFTER_S + LOOK, &healthy()).len(), 1);
        // Back within the four hours: not said again.
        assert!(c.run(3600.0, &wifi_slow()).is_empty());
        assert!(c.run(RECOVERED_AFTER_S + LOOK, &healthy()).is_empty());
        // Another category is its own.
        assert_eq!(c.run(WEBSITES_AFTER_S + LOOK, &lookups_failing()).len(), 1);
        c.run(RECOVERED_AFTER_S + LOOK, &healthy());
        // Another network is its own.
        assert_eq!(
            c.run_on(WIFI_AFTER_S + LOOK, &wifi_slow(), "net-b").len(),
            1
        );
        c.run_on(RECOVERED_AFTER_S + LOOK, &healthy(), "net-b");
        // Past the four hours, said again here.
        c.run(COOLDOWN_S, &healthy());
        assert_eq!(
            c.run(WIFI_AFTER_S + LOOK, &wifi_slow()),
            vec![Form::Wifi.alert()]
        );
    }

    #[test]
    fn not_before_an_hour_watched_on_this_network() {
        let mut c = Clock::new();
        c.history = false;
        assert!(c.run(WIFI_AFTER_S + 600.0, &wifi_slow()).is_empty());
        // Asked when due, and not on every look: once a minute at most.
        assert!(c.asked >= 1 && c.asked <= 11, "asked {} times", c.asked);
        c.history = true;
        let out = c.run(HISTORY_FRESH_S + LOOK, &wifi_slow());
        assert_eq!(out, vec![Form::Wifi.alert()]);
        // Never asked while nothing is due.
        let asked = c.asked;
        c.run(COOLDOWN_S, &healthy());
        assert_eq!(c.asked, asked);
    }

    #[test]
    fn nothing_while_paused_or_during_an_outage() {
        let mut paused = wifi_slow();
        paused.paused = true;
        paused.state = "paused".into();
        let mut outage = wifi_slow();
        outage.state = "wan-down".into();
        outage.outage_since = Some(0.0);
        let mut gone = wifi_slow();
        gone.state = "no-route".into();
        for quiet in [paused, outage, gone] {
            let mut c = Clock::new();
            assert!(c.run(3600.0, &quiet).is_empty(), "{}", quiet.state);
            // And it breaks a run: the time before does not count.
            c.run(WIFI_AFTER_S - 60.0, &wifi_slow());
            c.run(LOOK, &quiet);
            assert!(c.run(WIFI_AFTER_S, &wifi_slow()).is_empty());
            // An alert shown before it is not followed by its end.
            assert_eq!(c.run(LOOK, &wifi_slow()).len(), 1);
            c.run(60.0, &quiet);
            assert!(c.run(600.0, &healthy()).is_empty(), "{}", quiet.state);
        }
    }

    #[test]
    fn unwatched_time_never_counts() {
        // A gap in the looking past the unwatched horizon starts again.
        let mut c = Clock::new();
        c.run(WIFI_AFTER_S - 60.0, &wifi_slow());
        c.t += UNWATCHED_AFTER_S + 1.0;
        assert!(c.run(WIFI_AFTER_S, &wifi_slow()).is_empty());
        assert_eq!(c.run(LOOK, &wifi_slow()).len(), 1);
        // A skipped pass within it carries, as a leg's run does.
        let mut c = Clock::new();
        c.run(WIFI_AFTER_S - 60.0, &wifi_slow());
        c.t += UNWATCHED_AFTER_S - LOOK;
        assert_eq!(c.run(60.0, &wifi_slow()).len(), 1);
        // The loop's own seam does the same, and an alert shown before it
        // is not followed by its end.
        let mut c = Clock::new();
        c.run(WIFI_AFTER_S - 60.0, &wifi_slow());
        c.w.lost_sight();
        assert!(c.run(WIFI_AFTER_S, &wifi_slow()).is_empty());
        assert_eq!(c.run(LOOK, &wifi_slow()).len(), 1);
        c.w.lost_sight();
        assert!(c.run(600.0, &healthy()).is_empty());
        // A clock that steps back is a seam too.
        let mut c = Clock::new();
        c.run(WIFI_AFTER_S - 60.0, &wifi_slow());
        c.t -= 120.0;
        assert!(c.run(WIFI_AFTER_S, &wifi_slow()).is_empty());
    }

    #[test]
    fn a_new_network_starts_again() {
        let mut c = Clock::new();
        c.run(WIFI_AFTER_S - 60.0, &wifi_slow());
        assert!(c.run_on(WIFI_AFTER_S, &wifi_slow(), "net-b").is_empty());
        assert_eq!(c.run_on(LOOK, &wifi_slow(), "net-b").len(), 1);
        // The alert was about the other network: moving back says nothing.
        assert!(c.run(600.0, &healthy()).is_empty());
    }

    #[test]
    fn each_switch_turns_its_alerts_off() {
        let off = |f: fn(&mut NoticeSettings)| {
            let mut s = NoticeSettings::default();
            f(&mut s);
            s
        };
        let cases = [
            (off(|s| s.wifi = false), wifi_slow(), WIFI_AFTER_S),
            (
                off(|s| s.quality = false),
                internet_slow(),
                INTERNET_AFTER_S,
            ),
            (
                off(|s| s.quality = false),
                lookups_failing(),
                WEBSITES_AFTER_S,
            ),
        ];
        for (settings, s, after) in cases {
            let mut c = Clock::new();
            c.settings = settings;
            assert!(c.run(after + 600.0, &s).is_empty(), "{settings:?}");
        }
        // The outages switch is not theirs.
        let mut c = Clock::new();
        c.settings = off(|s| s.outages = false);
        assert_eq!(c.run(WIFI_AFTER_S + LOOK, &wifi_slow()).len(), 1);
        // Switched off after an alert: no end follows.
        c.settings = off(|s| s.wifi = false);
        assert!(c.run(600.0, &healthy()).is_empty());
        // Wi-Fi off leaves the internet on.
        let mut c = Clock::new();
        c.settings = off(|s| s.wifi = false);
        assert_eq!(c.run(INTERNET_AFTER_S + LOOK, &internet_slow()).len(), 1);
    }

    /// This computer using most of the line holds the Wi-Fi, internet and
    /// speed alerts (rule 9, design/own-traffic.md): their
    /// runs start again and nothing fires. Websites is not held.
    #[test]
    fn this_computer_using_most_of_the_line_holds_the_alerts_it_explains() {
        for (s, after) in [
            (wifi_slow(), WIFI_AFTER_S),
            (internet_slow(), INTERNET_AFTER_S),
            (speed_low(), INTERNET_AFTER_S),
        ] {
            let busy = own(s.clone(), Level::Most);
            let mut c = Clock::new();
            assert!(
                c.run(after + 3600.0, &busy).is_empty(),
                "{:?} held while this computer fills the line",
                form_of(&s)
            );
            // The run restarts: time before the download does not count.
            c.run(after - 60.0, &s);
            c.run(LOOK, &busy);
            assert!(c.run(after, &s).is_empty(), "{:?}", form_of(&s));
            assert_eq!(
                c.run(LOOK, &s).len(),
                1,
                "{:?} after its own time",
                form_of(&s)
            );
            // Only most of the line holds: some of it is not the reason.
            let mut c = Clock::new();
            let some = own(s.clone(), Level::Busy);
            assert_eq!(c.run(after + LOOK, &some).len(), 1, "{:?}", form_of(&s));
        }
        // Failing names are not a load's doing.
        let mut c = Clock::new();
        let names = own(lookups_failing(), Level::Most);
        assert_eq!(
            c.run(WEBSITES_AFTER_S + LOOK, &names),
            vec![Form::Websites.alert()]
        );
    }

    /// An alert already shown that becomes this computer's download is not
    /// followed by "back to normal": what ended it was the download.
    #[test]
    fn an_alert_that_becomes_this_computers_traffic_has_no_end_said() {
        let mut c = Clock::new();
        assert_eq!(c.run(WIFI_AFTER_S + LOOK, &wifi_slow()).len(), 1);
        assert!(c.run(600.0, &own(wifi_slow(), Level::Most)).is_empty());
        assert!(c.run(600.0, &healthy()).is_empty(), "no back to normal");
        // And within the four hours the same trouble is not said again.
        assert!(c.run(WIFI_AFTER_S + LOOK, &wifi_slow()).is_empty());
    }

    #[test]
    fn the_switches_persist_and_default_on() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(NoticeSettings::load(&store), NoticeSettings::default());
        let s = NoticeSettings {
            outages: false,
            wifi: true,
            quality: false,
        };
        s.save(&store).unwrap();
        assert_eq!(NoticeSettings::load(&store), s);
        // An unreadable value is not a no.
        store.meta_set(META_NOTICES, "garbage").unwrap();
        assert_eq!(NoticeSettings::load(&store), NoticeSettings::default());
        // A missing switch is on.
        store.meta_set(META_NOTICES, r#"{"wifi":false}"#).unwrap();
        let partial = NoticeSettings::load(&store);
        assert!(!partial.wifi && partial.outages && partial.quality);
    }

    #[test]
    fn the_request_is_taken_once_and_only_when_whole_and_recent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(REQUEST);
        let now = 1_000_000.0;
        let write = |body: &str| std::fs::write(&path, body).unwrap();
        write(r#"{"kind":"notices","t":1000000,"outages":false,"wifi":true,"quality":false}"#);
        assert_eq!(
            take_request(dir.path(), now),
            Some(NoticeSettings {
                outages: false,
                wifi: true,
                quality: false
            })
        );
        assert!(!path.exists());
        assert_eq!(take_request(dir.path(), now), None);
        for stale in [
            r#"{"kind":"notices","t":990000,"outages":false,"wifi":true,"quality":true}"#,
            r#"{"kind":"content-check","t":1000000,"outages":false,"wifi":true,"quality":true}"#,
            r#"{"kind":"notices","t":1000000,"wifi":true}"#,
            "not json",
        ] {
            write(stale);
            assert_eq!(take_request(dir.path(), now), None, "{stale}");
            assert!(!path.exists());
        }
    }

    /// A Wi-Fi that retries (4 ms at the median, 60 at the tail) under a
    /// line 16 ms away (22 at the tail), with the index at 78 because of
    /// the delay: the desktop says the Wi-Fi after its ten minutes, and the
    /// internet's alert ("It is not your Wi-Fi") is never raised, at
    /// fifteen minutes or after. The median's split raised that one.
    #[test]
    fn a_wi_fi_that_retries_is_alerted_as_the_wi_fi_never_as_the_internet() {
        let mut s = wifi_slow();
        s.index = Some(78);
        s.responsiveness = Some(76.8);
        s.legs = Legs {
            local_ms: Some(4.0),
            internet_ms: Some(16.0),
            total_ms: Some(20.0),
            wireless: true,
            local_p95: Some(60.0),
            internet_p95: Some(22.0),
            ..Legs::default()
        };
        assert_eq!(form_of(&s), Some(Form::Wifi));
        let mut c = Clock::new();
        let out = c.run(INTERNET_AFTER_S + 3600.0, &s);
        assert_eq!(out, vec![Form::Wifi.alert()]);
        assert!(!out.contains(&Form::Internet.alert()), "{out:?}");
    }

    /// This computer refusing every probe to the internet (verdict.json
    /// 1.21.0) is no fault of the Wi-Fi, the line or the names: a slow
    /// Wi-Fi, a slow internet or low Speed beside it raise nothing, however
    /// long it holds, and the case breaks their runs. Failing names are
    /// said above it, with their own alert, as before.
    #[test]
    fn an_internet_this_computer_refuses_raises_no_alert() {
        let refuse = |mut s: Snapshot| {
            s.internet_blocked = Some("Operation not permitted (os error 1)".into());
            s
        };
        for s in [wifi_slow(), internet_slow(), speed_low(), healthy()] {
            let blocked = refuse(s.clone());
            assert_eq!(form_of(&blocked), None, "{:?}", verdict::case_of(&blocked));
            let mut c = Clock::new();
            assert!(c.run(4.0 * 3600.0, &blocked).is_empty());
        }
        let mut c = Clock::new();
        c.run(WIFI_AFTER_S - 60.0, &wifi_slow());
        c.run(LOOK, &refuse(wifi_slow()));
        assert!(c.run(WIFI_AFTER_S - 60.0, &wifi_slow()).is_empty());
    }

    /// The Wi-Fi losing 4 % with no added delay, its loss most of the Lag
    /// that pulled the index to 79 (the tray's `LocalLoss` below good).
    fn wifi_losing() -> Snapshot {
        let mut s = wifi_slow();
        s.index = Some(79);
        s.responsiveness = Some(76.9);
        s.legs.local_ms = Some(3.0);
        s.legs.internet_ms = Some(15.0);
        s.legs.local_p95 = Some(6.0);
        s.legs.internet_p95 = Some(25.0);
        s.local_loss = Some(hopsense_core::score::LocalLoss {
            loss: 0.04,
            band: "bad".into(),
            minutes: 10,
            router: 0.04,
            anchor: 0.04,
        });
        s.scored_lag_parts = hopsense_core::score::lag_parts(&hopsense_core::series::Stats {
            count: 120,
            loss: Some(0.04),
            p50: Some(18.0),
            p75: Some(20.0),
            p95: Some(30.0),
            jitter: Some(3.0),
            last: Some(20.0),
            max: Some(40.0),
        });
        s
    }

    /// Below good, the Wi-Fi's loss is the Wi-Fi's: its alert after its ten
    /// minutes, and "It is not your Wi-Fi" never, where the internet's
    /// fired after fifteen (2026-11-15).
    #[test]
    fn wi_fi_loss_that_lowers_the_score_raises_the_wi_fis_alert() {
        let s = wifi_losing();
        assert_eq!(form_of(&s), Some(Form::Wifi));
        let mut c = Clock::new();
        let out = c.run(WIFI_AFTER_S + LOOK, &s);
        assert_eq!(out, vec![Form::Wifi.alert()]);
        let later = c.run(INTERNET_AFTER_S, &s);
        assert!(later.is_empty(), "{later:?}");
        let mut wired = s.clone();
        wired.legs.wireless = false;
        assert_eq!(form_of(&wired), Some(Form::WifiWired));
        let mut phone = s.clone();
        phone.legs.tether = true;
        assert_eq!(form_of(&phone), Some(Form::WifiTether));
    }

    /// In place of fine the loss stays off the desktop (2026-10-14: "the
    /// tray and panel are enough").
    #[test]
    fn wi_fi_loss_on_a_good_line_raises_no_alert() {
        let mut s = wifi_losing();
        s.index = Some(90);
        s.responsiveness = Some(92.0);
        assert_eq!(verdict::case_of(&s), Case::LocalLoss);
        assert_eq!(form_of(&s), None);
        let mut c = Clock::new();
        assert!(c.run(2.0 * INTERNET_AFTER_S, &s).is_empty());
    }
}
