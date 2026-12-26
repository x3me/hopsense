//! The Wi-Fi link watch: port of `nexthopd/daemon.py::LinkWatch` (0.2.26)
//! minus the pieces no desktop platform can support. Reassociations are
//! detected from a BSSID change or a gap in the link and recorded with
//! their duration. Who ended the previous association is claimed only on
//! Linux, from the frames the `kicks` module hears
//! (`hopsense_core::kicks`, design/wifi-drops.md, since 2026-12-25):
//! neither Windows nor macOS gives an 802.11 reason code. Rate
//! drops are recorded only under traffic, as the reference does, because
//! power save renegotiates a low bitrate the moment the link idles.
//!
//! On macOS there is no BSSID at all: it is location-gated and the agent
//! does not ask for it. CoreWLAN announces each change of it instead, with
//! no address (since 2026-10-05), and the
//! reading counts the announcements (`LinkInfo::ap_changes`): one between
//! two readings is a roam, more is the access point going and coming back.
//! Without them a reassociation is recognised by what is observable — a
//! gap in the link snapshot (the shared path), or the band changing. A
//! channel change on the same access point is not a reassociation on any
//! platform. Windows reads a BSSID only on its older Wi-Fi path (before 11
//! 24H2); on the newer one it has neither, so only a gap or a band change
//! shows there.

use hopsense_core::kicks::{self, Cause};
use hopsense_core::load::TRAFFIC_FLOOR_BPS;
use hopsense_core::store::Store;
use hopsense_core::wifi::{self, LinkInfo};
use hopsense_core::wifinames::{ApNames, ApPair};
use std::sync::Arc;

/// How often `sample` does anything: the caller runs twice a second, once
/// a second is plenty, and the gap wording depends on it.
pub const SAMPLE_S: f64 = 1.0;

/// `Connected · 5 GHz · 866 Mbps`, with whatever the platform gave.
fn connected_detail(link: &LinkInfo) -> String {
    let mut parts = vec!["Connected".to_string()];
    if let Some(f) = link.freq_mhz {
        parts.push(wifi::band_of(f).to_string());
    }
    if let Some(tx) = link.tx_mbps {
        parts.push(format!("{} Mbps", tx.round() as i64));
    }
    parts.join(" \u{b7} ")
}

/// A drop only counts when the rate stays below this fraction of the
/// recent ceiling for a sustained stretch.
pub const LOW_FRACTION: f64 = 0.4;
pub const RECOVER_FRACTION: f64 = 0.6;
pub const SUSTAIN_S: f64 = 10.0;
/// Consecutive empty link reads before the link counts as genuinely gone.
pub const GAP_SAMPLES: u32 = 5;
/// The ceiling's decay per sample: a half-life of a few minutes.
pub const CEILING_DECAY: f64 = 0.998;
/// Below this ceiling a drop means nothing.
pub const MIN_CEILING_MBPS: f64 = 100.0;

pub fn short_duration(seconds: f64) -> String {
    let s = seconds.round().max(1.0) as i64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min", s / 60)
    } else {
        format!("{} h {} min", s / 3600, (s % 3600) / 60)
    }
}

/// `· channel 149 → 161`, the reference's clause (`daemon.py:422`), or
/// nothing.
///
/// Both ends or neither: an arrow with one end names a transition we did
/// not observe. A frequency the channel table does not know (a platform
/// reporting something out of band) is a missing end like any other.
fn channel_clause(before: Option<u32>, now: Option<u32>) -> Option<String> {
    let (a, b) = (before?, now?);
    if a == b {
        return None;
    }
    let (ca, cb) = (wifi::freq_to_channel(a)?, wifi::freq_to_channel(b)?);
    Some(format!(" \u{b7} channel {ca} \u{2192} {cb}"))
}

/// `· −43 → −53 dBm`, the reference's clause (`daemon.py:424`), or nothing.
///
/// The same rule: both readings or no clause. The house form for a level in
/// dBm is a real minus sign, as the device page and the path chain print it.
fn signal_clause(before: Option<i32>, now: Option<i32>) -> Option<String> {
    let (a, b) = (before?, now?);
    Some(format!(" \u{b7} {} \u{2192} {} dBm", minus(a), minus(b)))
}

/// A signal level with U+2212, not a hyphen: `−53`.
fn minus(dbm: i32) -> String {
    if dbm < 0 {
        format!("\u{2212}{}", -(dbm as i64))
    } else {
        dbm.to_string()
    }
}

pub struct LinkWatch {
    prev: Option<LinkInfo>,
    last_link_t: Option<f64>,
    gap_count: u32,
    disassociated: bool,
    rate_ceiling: f64,
    /// When the tx rate went low, so a content check can wait for it.
    pub low_since: Option<f64>,
    low_floor: Option<f64>,
    rate_event_id: Option<i64>,
    /// The open `disassociate` event, closed when the link returns.
    gap_event_id: Option<i64>,
    last_sample: f64,
    /// When the current association began (or was first seen): the settle
    /// window for a content check starts here.
    pub assoc_since: Option<f64>,
    /// The latest reading, for the minute row and the operator's window.
    pub latest: Option<LinkInfo>,
    /// Set when the band changed, and taken by the daemon: a check run on
    /// the other band says nothing about this one.
    pub band_changed: Option<f64>,
    /// The `kicks` module's frames while it runs (Linux), set by the daemon.
    pub kicks: Option<kicks::Shared>,
    /// A cause may leave with its event: the module's upload gate
    /// (`modules::decide`), set by the daemon.
    pub kicks_upload: bool,
    /// The person's names for access points (`access-points.csv`), set by
    /// the daemon when the file changes: a roam, a disconnection and an
    /// association keep the names of the access points they were about in
    /// the history, never their addresses (design/wifi-names.md).
    pub ap_names: Arc<ApNames>,
}

impl Default for LinkWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl LinkWatch {
    /// Whether the Wi-Fi is associated as far as the newest reading says:
    /// `latest` goes when a gap is confirmed. With a mesh the association
    /// can hold while the router behind the access point is gone, and that
    /// is the case the daemon needs told apart from the Wi-Fi itself
    /// dropping (design/blocked-and-no-network.md).
    pub fn associated(&self) -> bool {
        self.latest.is_some() && !self.disassociated
    }

    pub fn new() -> LinkWatch {
        LinkWatch {
            prev: None,
            last_link_t: None,
            gap_count: 0,
            disassociated: false,
            rate_ceiling: 0.0,
            low_since: None,
            low_floor: None,
            rate_event_id: None,
            gap_event_id: None,
            last_sample: 0.0,
            assoc_since: None,
            latest: None,
            band_changed: None,
            kicks: None,
            kicks_upload: false,
            ap_names: Arc::default(),
        }
    }

    /// Forget the association: a route change is a fresh network. What was
    /// open is closed first, never dropped: an open row is never queued, so
    /// the sink never heard of the disconnection, and the next start closed
    /// it as one second long with its end unknown.
    ///
    /// A rate drop ends at the change. A disconnection ends there too: on
    /// Wi-Fi (`wifi`) the link did come back, on another network, so it
    /// keeps the length that was measured, an upper bound like every
    /// disconnection's. On a cable nothing says the Wi-Fi came back, and it
    /// says so, as one open when watching stopped does.
    pub fn reset(&mut self, now: f64, wifi: bool, store: &Store) {
        self.close_rate_event(now, store);
        if wifi {
            let gap = self.last_link_t.map_or(0.0, |s| now - s);
            let cause = self.ended_by(now, Some(gap));
            self.close_gap_event(now, gap, "", cause, store);
        }
        self.lose_sight(now, store);
    }

    /// The loop lost sight of the link (asleep, stopped, the clock
    /// stepped): the next reading is a first sighting, never a move from
    /// the last one before the hole. A laptop that slept on one network
    /// and woke on another recorded a roam "· 31 min gap" two seconds
    /// before its network change (2026-10-06). What was open ends where
    /// watching did, and a disconnection says its end was not seen.
    pub fn lose_sight(&mut self, watched_until: f64, store: &Store) {
        self.close_rate_event(watched_until, store);
        if let Some(id) = self.gap_event_id.take() {
            let detail = "Disconnected \u{b7} the agent stopped watching before it came back, \
                          so how long is not known";
            if let Err(e) = store.close_event_with_detail(id, watched_until as i64, detail) {
                log::error!("store: close disassociate: {e}");
            }
        }
        // What the daemon set stays: the module runs on, the names hold.
        let (frames, upload) = (self.kicks.take(), self.kicks_upload);
        let names = std::mem::take(&mut self.ap_names);
        *self = LinkWatch::new();
        self.kicks = frames;
        self.kicks_upload = upload;
        self.ap_names = names;
    }

    /// The person's name for the access point a reading is on.
    fn ap_name<'a>(&'a self, link: Option<&LinkInfo>) -> Option<&'a str> {
        self.ap_names.get(link?.bssid.as_deref()?)
    }

    /// Keep the names of the access points left and joined beside the
    /// event `id`, when either has one. Local only: nothing is queued.
    fn name_aps(
        &self,
        store: &Store,
        id: Option<i64>,
        from: Option<&LinkInfo>,
        to: Option<&LinkInfo>,
    ) {
        let (Some(id), Some(pair)) = (id, ApPair::of(self.ap_name(from), self.ap_name(to))) else {
            return;
        };
        if let Err(e) = store.set_event_ap(id, &pair) {
            log::error!("store: access point names: {e}");
        }
    }

    /// Who ended the association with the access point last read, if the
    /// `kicks` module heard the frame since the link was last seen up, with
    /// how long after it the next authentication came. `gap_s` is the
    /// disconnection's length when one was confirmed.
    fn ended_by(&self, now: f64, gap_s: Option<f64>) -> Option<(Cause, Option<f64>)> {
        self.ended_by_at(self.prev.as_ref()?, self.last_link_t, now, gap_s)
    }

    #[cfg(test)]
    pub fn gap_open(&self) -> bool {
        self.gap_event_id.is_some()
    }

    fn instant(store: &Store, ts: f64, kind: &str, severity: &str, detail: &str) -> Option<i64> {
        match store.open_event(ts as i64, kind, severity, "local", detail) {
            Ok(id) => {
                let _ = store.close_event(id, ts as i64);
                log::info!("link event: {kind}: {detail}");
                Some(id)
            }
            Err(e) => {
                log::error!("store: link event: {e}");
                None
            }
        }
    }

    /// Whether [`LinkWatch::sample`] would take a reading now, so the caller
    /// reads the link only then: on Linux a reading is a process (`iw dev
    /// link`), and the loop runs twice a second.
    pub fn due(&self, now: f64) -> bool {
        now - self.last_sample >= SAMPLE_S
    }

    /// Port of `LinkWatch.sample`, once a second. `link` is `None` when the
    /// read failed or the interface is not on Wi-Fi.
    pub fn sample(&mut self, now: f64, link: Option<&LinkInfo>, traffic_bps: f64, store: &Store) {
        if !self.due(now) {
            return;
        }
        self.last_sample = now;

        let Some(link) = link.filter(|l| l.bssid.is_some() || l.rssi_dbm.is_some()) else {
            // An empty read is a hiccup until it persists: `iw` times out
            // now and then, and a link that flaps inside the window makes
            // no event at all rather than a storm of them.
            self.gap_count += 1;
            if self.gap_count == GAP_SAMPLES {
                self.disassociated = true;
                self.close_rate_event(now, store);
                self.rate_ceiling = 0.0;
                self.latest = None;
                // Open it at the moment the link was last seen, not when
                // we noticed: the duration is what the person felt.
                let began = self.last_link_t.unwrap_or(now);
                match store.open_event(
                    began as i64,
                    "disassociate",
                    "warn",
                    "local",
                    "Disconnected",
                ) {
                    Ok(id) => {
                        self.gap_event_id = Some(id);
                        self.name_aps(store, Some(id), self.prev.as_ref(), None);
                        log::info!("link event: disassociate");
                    }
                    Err(e) => log::error!("store: disassociate: {e}"),
                }
            }
            return;
        };
        self.gap_count = 0;
        self.latest = Some(link.clone());

        let since = self.last_link_t;
        self.last_link_t = Some(now);
        let prev = self.prev.replace(link.clone());
        let bssid = link.bssid.clone().unwrap_or_default();
        let prev_bssid = prev
            .as_ref()
            .and_then(|p| p.bssid.clone())
            .unwrap_or_default();

        let Some(prev) = prev else {
            // The daemon's first sighting of an existing link is not an
            // association: logging it stamped every restart into the log.
            // It is still where the settle window starts.
            self.disassociated = false;
            self.assoc_since = Some(now);
            return;
        };

        if self.disassociated {
            // Back after a confirmed gap. The disassociation event carries
            // the duration; the association says what came back.
            self.disassociated = false;
            self.assoc_since = Some(now);
            let gap = since.map(|s| now - s).unwrap_or(0.0);
            // `prev` is the last reading before the gap, so the pair either
            // side of the disconnection is in hand here and nowhere else.
            let signal = signal_clause(prev.rssi_dbm, link.rssi_dbm);
            let cause = self.ended_by_at(&prev, since, now, Some(gap));
            self.close_gap_event(now, gap, signal.as_deref().unwrap_or(""), cause, store);
            let id = Self::instant(store, now, "associate", "info", &connected_detail(link));
            self.name_aps(store, id, None, Some(link));
            self.rate_ceiling = 0.0;
            self.close_rate_event(now, store);
            return;
        }

        // A band change is the most informative thing that can happen to a
        // link, so when a roam and a band change coincide only the band
        // change is emitted. It is also the one macOS can report, having
        // no BSSID at all.
        let band_before = prev.freq_mhz.map(wifi::band_of);
        let band_now = link.freq_mhz.map(wifi::band_of);
        // macOS's announcements between the two readings. One is one change
        // from an access point to another: a roam, as a BSSID change is
        // elsewhere. More means the access point went and came back, maybe
        // the same one, so it is said as what it was: a short disconnection.
        let announced = match (prev.ap_changes, link.ap_changes) {
            (Some(a), Some(b)) => b.saturating_sub(a),
            _ => 0,
        };
        let roamed =
            (!bssid.is_empty() && !prev_bssid.is_empty() && bssid != prev_bssid) || announced == 1;
        match (band_before, band_now) {
            (Some(a), Some(b)) if a != b => {
                let id = Self::instant(
                    store,
                    now,
                    "band-change",
                    "info",
                    &format!("Moved to {b} from {a}"),
                );
                self.name_aps(store, id, Some(&prev), Some(link));
                self.rate_ceiling = 0.0;
                self.assoc_since = Some(now);
                self.band_changed = Some(now);
                self.close_rate_event(now, store);
                return;
            }
            _ => {}
        }
        if roamed {
            let gap = since.map(|s| now - s).unwrap_or(0.0);
            let mut detail = "Roamed to another access point".to_string();
            // Only a gap we actually saw: consecutive samples are a second
            // apart, so a change between two of them means no gap to name.
            let seen_gap = gap > SAMPLE_S * 1.5;
            if seen_gap {
                detail.push_str(&format!(" \u{b7} {} gap", short_duration(gap)));
            }
            // The two facts the reference puts on a roam beside the move
            // itself: which channel it landed on, and what the signal did.
            // A roam that changed channel used to report neither, because
            // this branch returns before the channel-change block below.
            let mut facts = String::new();
            if let Some(c) = channel_clause(prev.freq_mhz, link.freq_mhz) {
                facts.push_str(&c);
            }
            if let Some(c) = signal_clause(prev.rssi_dbm, link.rssi_dbm) {
                facts.push_str(&c);
            }
            detail.push_str(&facts);
            match self.ended_by_at(&prev, since, now, None) {
                Some((cause, follow)) => {
                    // Nexthop's sentence for a kick or a drop: who and why,
                    // that it came back elsewhere, and how long after, from
                    // the frames when they say, else the gap the readings
                    // saw. A roam this computer chose keeps its own.
                    let told = match cause.clause() {
                        Some(clause) => {
                            let mut t = format!(
                                "{} \u{b7} {}",
                                kicks::capitalised(&clause),
                                kicks::words().rejoined
                            );
                            let down = follow
                                .filter(|f| *f >= kicks::SAID_FROM_S)
                                .or(seen_gap.then_some(gap));
                            if let Some(d) = down {
                                t.push_str(&format!(" after {}", short_duration(d)));
                            }
                            t.push_str(&facts);
                            t
                        }
                        None => detail.clone(),
                    };
                    let id = self.caused(store, now, "roam", "info", &told, &detail, &cause);
                    self.name_aps(store, id, Some(&prev), Some(link));
                }
                None => {
                    let id = Self::instant(store, now, "roam", "info", &detail);
                    self.name_aps(store, id, Some(&prev), Some(link));
                }
            }
            self.rate_ceiling = 0.0;
            self.assoc_since = Some(now);
            self.close_rate_event(now, store);
            return;
        }
        if announced >= 2 {
            self.short_drop(since, now, &prev, link, store);
            return;
        }
        // Same band, different channel: the reference's own event.
        if let (Some(a), Some(b)) = (prev.freq_mhz, link.freq_mhz) {
            if a != b {
                if let (Some(ca), Some(cb)) = (wifi::freq_to_channel(a), wifi::freq_to_channel(b)) {
                    Self::instant(
                        store,
                        now,
                        "channel-change",
                        "info",
                        &format!("Changed channel \u{b7} {ca} \u{2192} {cb}"),
                    );
                }
            }
        }

        let Some(tx) = link.tx_mbps.filter(|t| *t > 0.0) else {
            return;
        };
        if traffic_bps < TRAFFIC_FLOOR_BPS {
            // Idle: whatever power save negotiated is unobservable.
            self.close_rate_event(now, store);
            return;
        }
        self.rate_ceiling = f64::max(tx, self.rate_ceiling * CEILING_DECAY);
        if self.rate_ceiling < MIN_CEILING_MBPS {
            return;
        }
        if tx < self.rate_ceiling * LOW_FRACTION {
            self.low_floor = Some(self.low_floor.map_or(tx, |f| f.min(tx)));
            match self.low_since {
                None => self.low_since = Some(now),
                Some(s) if self.rate_event_id.is_none() && now - s >= SUSTAIN_S => {
                    let detail = format!(
                        "Tx rate dropped to {} Mbps",
                        self.low_floor.unwrap_or(tx).round() as i64
                    );
                    match store.open_event(s as i64, "rate-drop", "warn", "local", &detail) {
                        Ok(id) => {
                            self.rate_event_id = Some(id);
                            log::info!("link event: rate-drop: {detail}");
                        }
                        Err(e) => log::error!("store: rate-drop: {e}"),
                    }
                }
                _ => {}
            }
        } else if tx >= self.rate_ceiling * RECOVER_FRACTION {
            self.close_rate_event(now, store);
        }
    }

    /// A disconnection the system announced but too short for the gap rule
    /// to confirm: the access point went and came back between two readings
    /// (macOS's announcements, above). Recorded as the gap rule records one,
    /// from the last reading with the link to the first after it, so its
    /// duration is an upper bound like every other `disassociate`'s.
    fn short_drop(
        &mut self,
        since: Option<f64>,
        now: f64,
        prev: &LinkInfo,
        link: &LinkInfo,
        store: &Store,
    ) {
        let began = since.unwrap_or(now);
        match store.open_event(
            began as i64,
            "disassociate",
            "warn",
            "local",
            "Disconnected",
        ) {
            Ok(id) => self.gap_event_id = Some(id),
            Err(e) => log::error!("store: disassociate: {e}"),
        }
        let signal = signal_clause(prev.rssi_dbm, link.rssi_dbm);
        self.close_gap_event(
            now,
            now - began,
            signal.as_deref().unwrap_or(""),
            None,
            store,
        );
        Self::instant(store, now, "associate", "info", &connected_detail(link));
        self.rate_ceiling = 0.0;
        self.assoc_since = Some(now);
        self.close_rate_event(now, store);
    }

    /// [`LinkWatch::ended_by`] for the reading `prev`, last seen at `since`.
    fn ended_by_at(
        &self,
        prev: &LinkInfo,
        since: Option<f64>,
        now: f64,
        gap_s: Option<f64>,
    ) -> Option<(Cause, Option<f64>)> {
        let frames = self.kicks.as_ref()?;
        let ap = kicks::parse_mac(prev.bssid.as_deref()?)?;
        let since = since?;
        let seen = frames
            .lock()
            .ok()?
            .seen(ap, now, now - since + kicks::WINDOW_SLACK_S)?;
        Some((kicks::blame(&seen, gap_s), seen.follow_s))
    }

    /// An instant event with its cause: `told` in the history, `plain` on
    /// the wire, the cause beside it past the upload gate.
    #[allow(clippy::too_many_arguments)]
    fn caused(
        &self,
        store: &Store,
        ts: f64,
        kind: &str,
        severity: &str,
        told: &str,
        plain: &str,
        cause: &Cause,
    ) -> Option<i64> {
        match store.put_caused_instant(
            ts as i64,
            kind,
            severity,
            "local",
            told,
            plain,
            cause,
            self.kicks_upload,
        ) {
            Ok(id) => {
                log::info!("link event: {kind}: {told} ({})", cause.by.word());
                Some(id)
            }
            Err(e) => {
                log::error!("store: link event: {e}");
                None
            }
        }
    }

    /// Close the disassociation with the duration it lasted, with what the
    /// signal did across it when both sides of it were read, and with who
    /// ended it when the `kicks` module heard (Nexthop's kick or drop: a
    /// confirmed disconnection is never a roam).
    fn close_gap_event(
        &mut self,
        now: f64,
        gap: f64,
        signal: &str,
        cause: Option<(Cause, Option<f64>)>,
        store: &Store,
    ) {
        if let Some(id) = self.gap_event_id.take() {
            let plain = format!("Disconnected \u{b7} {}{signal}", short_duration(gap));
            let done = match cause.as_ref().and_then(|(c, _)| Some((c, c.clause()?))) {
                Some((c, clause)) => {
                    let told = format!(
                        "Disconnected \u{b7} {} \u{b7} {clause}{signal}",
                        short_duration(gap)
                    );
                    store
                        .close_event_caused(id, now as i64, &told, &plain, c, self.kicks_upload)
                        .map(|_| told)
                }
                None => store
                    .close_event_with_detail(id, now as i64, &plain)
                    .map(|_| plain),
            };
            match done {
                Ok(detail) => log::info!("link event: {detail}"),
                Err(e) => log::error!("store: close disassociate: {e}"),
            }
        }
    }

    fn close_rate_event(&mut self, now: f64, store: &Store) {
        if let Some(id) = self.rate_event_id.take() {
            let _ = store.close_event(id, now as i64);
            log::info!("link event: rate-drop closed");
        }
        self.low_since = None;
        self.low_floor = None;
    }

    #[cfg(test)]
    pub fn rate_drop_open(&self) -> bool {
        self.rate_event_id.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(bssid: &str, rssi: i32, freq: u32, tx: f64) -> LinkInfo {
        LinkInfo {
            bssid: Some(bssid.into()),
            ssid: None,
            ap_changes: None,
            rssi_dbm: Some(rssi),
            noise_dbm: None,
            freq_mhz: Some(freq),
            width_mhz: Some(80),
            tx_mbps: Some(tx),
            rx_mbps: Some(tx),
            phy: Some("ax".into()),
            quality: None,
            source: "test",
        }
    }

    /// macOS: no BSSID anywhere, so the frequency is the only signal.
    fn mac_link(rssi: i32, freq: u32, tx: f64) -> LinkInfo {
        LinkInfo {
            bssid: None,
            ssid: None,
            ap_changes: None,
            rssi_dbm: Some(rssi),
            noise_dbm: Some(-95),
            freq_mhz: Some(freq),
            width_mhz: Some(80),
            tx_mbps: Some(tx),
            rx_mbps: None,
            phy: Some("ax".into()),
            quality: None,
            source: "corewlan",
        }
    }

    /// macOS with CoreWLAN's announcements counted so far.
    fn announced(rssi: i32, freq: u32, count: u64) -> LinkInfo {
        LinkInfo {
            ap_changes: Some(count),
            ..mac_link(rssi, freq, 600.0)
        }
    }

    fn kinds(store: &Store) -> Vec<(String, String)> {
        store
            .events(1e9, 100, 1e9)
            .unwrap()
            .into_iter()
            .rev()
            .map(|e| (e.kind, e.detail))
            .collect()
    }

    /// The person's names ride on the events in the history, the
    /// addresses nowhere, and the queued records carry neither.
    #[test]
    fn a_roam_and_a_disconnection_keep_the_access_points_names_and_never_send_them() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.ap_names = Arc::new(ApNames::parse(
            b"bssid,ap_name\n02:00:00:00:00:01,Kitchen\n02:00:00:00:00:02,Upstairs hallway\n",
        ));
        let a = link("02:00:00:00:00:01", -50, 5180, 600.0);
        let b = link("02:00:00:00:00:02", -55, 5180, 600.0);
        let unnamed = link("02:00:00:00:00:09", -60, 5180, 600.0);
        w.sample(100.0, Some(&a), 0.0, &s);
        w.sample(101.0, Some(&b), 0.0, &s);
        // To an access point nobody named, and then gone and back.
        w.sample(102.0, Some(&unnamed), 0.0, &s);
        w.sample(103.0, Some(&a), 0.0, &s);
        w.sample(104.0, Some(&a), 0.0, &s);
        for t in 105..=111 {
            w.sample(t as f64, None, 0.0, &s);
        }
        w.sample(112.0, Some(&b), 0.0, &s);
        let events: Vec<_> = s.events(1e9, 100, 1e9).unwrap().into_iter().rev().collect();
        let said: Vec<(&str, Option<String>)> = events
            .iter()
            .map(|e| (e.kind.as_str(), e.ap.as_ref().and_then(ApPair::clause)))
            .collect();
        assert_eq!(
            said,
            [
                ("roam", Some("Kitchen \u{2192} Upstairs hallway".into())),
                ("roam", Some("from Upstairs hallway".into())),
                ("roam", Some("to Kitchen".into())),
                ("disassociate", Some("from Kitchen".into())),
                ("associate", Some("to Upstairs hallway".into())),
            ]
        );
        // The sentence itself is unchanged: names are beside it.
        assert!(
            events[0]
                .detail
                .starts_with("Roamed to another access point \u{b7}")
        );
        assert!(
            !events.iter().any(|e| e.detail.contains("Kitchen")),
            "{events:?}"
        );
        let queued: Vec<String> = s
            .queue_peek(100)
            .unwrap()
            .into_iter()
            .map(|(_, l)| l)
            .collect();
        assert_eq!(queued.len(), 5, "{queued:?}");
        for line in &queued {
            for secret in ["Kitchen", "Upstairs", "02:00:00", "\"ap\""] {
                assert!(!line.contains(secret), "{secret} queued: {line}");
            }
        }
        // A new file's names are what later events say; a sleep keeps them.
        w.lose_sight(113.0, &s);
        assert_eq!(w.ap_names.len(), 2);
    }

    /// Nobody named anything: no names column is written at all.
    #[test]
    fn without_names_an_event_keeps_none() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -50, 5180, 600.0)),
            0.0,
            &s,
        );
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:02", -50, 5180, 600.0)),
            0.0,
            &s,
        );
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].ap, None);
    }

    #[test]
    fn one_announcement_on_a_mac_is_a_roam_with_what_the_signal_did() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.sample(100.0, Some(&announced(-44, 5745, 3)), 0.0, &s);
        w.sample(101.0, Some(&announced(-50, 5745, 3)), 0.0, &s);
        assert!(kinds(&s).is_empty(), "no announcement, no event");
        w.sample(102.0, Some(&announced(-72, 5745, 4)), 0.0, &s);
        let k = kinds(&s);
        assert_eq!(k.len(), 1, "{k:?}");
        assert_eq!(k[0].0, "roam");
        assert_eq!(
            k[0].1,
            "Roamed to another access point \u{b7} \u{2212}50 \u{2192} \u{2212}72 dBm"
        );
        assert_eq!(w.assoc_since, Some(102.0));
        // Onto another channel: the roam says so, as on Linux.
        w.sample(103.0, Some(&announced(-42, 5805, 5)), 0.0, &s);
        let k = kinds(&s);
        assert_eq!(
            k.len(),
            2,
            "one roam, not a roam and a channel change: {k:?}"
        );
        assert_eq!(
            k[1].1,
            "Roamed to another access point \u{b7} channel 149 \u{2192} 161 \
             \u{b7} \u{2212}72 \u{2192} \u{2212}42 dBm"
        );
    }

    #[test]
    fn two_announcements_on_a_mac_are_a_short_disconnection_never_a_roam() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.sample(100.0, Some(&announced(-44, 5745, 0)), 0.0, &s);
        // Two empty reads: under the gap rule's five, so nothing yet.
        w.sample(101.0, None, 0.0, &s);
        w.sample(102.0, None, 0.0, &s);
        assert!(kinds(&s).is_empty());
        // Back with the access point gone and come back: maybe the same
        // one, so no claim that it moved.
        w.sample(103.0, Some(&announced(-46, 5745, 2)), 0.0, &s);
        let k = kinds(&s);
        assert_eq!(k.len(), 2, "{k:?}");
        assert_eq!(k[0].0, "disassociate");
        assert_eq!(
            k[0].1,
            "Disconnected \u{b7} 3 s \u{b7} \u{2212}44 \u{2192} \u{2212}46 dBm"
        );
        assert_eq!(
            k[1],
            (
                "associate".into(),
                "Connected \u{b7} 5 GHz \u{b7} 600 Mbps".into()
            )
        );
        assert!(!w.gap_open(), "closed where it was opened");
        assert!(k.iter().all(|(kind, _)| kind != "roam"));
        let ev = &s.events(1e9, 10, 1e9).unwrap();
        let drop = ev.iter().find(|e| e.kind == "disassociate").unwrap();
        assert_eq!(drop.ts, 100, "from the last reading with the link");
    }

    #[test]
    fn announcements_with_a_band_change_or_a_count_missing_say_no_more_than_before() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.sample(100.0, Some(&announced(-44, 5745, 0)), 0.0, &s);
        // The band change outranks the roam, as a BSSID change's does.
        w.sample(101.0, Some(&announced(-60, 2437, 1)), 0.0, &s);
        let k = kinds(&s);
        assert_eq!(k.len(), 1, "{k:?}");
        assert_eq!(k[0].0, "band-change");
        // A reading without the count (the subscription refused, or no
        // interface for a moment) compares with nothing.
        w.sample(102.0, Some(&mac_link(-60, 2437, 600.0)), 0.0, &s);
        w.sample(103.0, Some(&announced(-61, 2437, 9)), 0.0, &s);
        assert_eq!(kinds(&s).len(), 1, "no count on one side, no event");
    }

    #[test]
    fn first_sighting_is_not_an_association_and_a_hiccup_is_not_a_storm() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        let a = link("02:00:00:00:00:01", -60, 5180, 400.0);
        w.sample(100.0, Some(&a), 0.0, &s);
        assert_eq!(w.assoc_since, Some(100.0));
        assert!(
            kinds(&s).is_empty(),
            "a restart must not log an association"
        );
        // Four empty reads, then the link is back: a flapping link makes
        // no event at all, not a pair per flap.
        for i in 1..=4 {
            w.sample(100.0 + i as f64, None, 0.0, &s);
        }
        w.sample(105.0, Some(&a), 0.0, &s);
        for i in 1..=4 {
            w.sample(105.0 + i as f64, None, 0.0, &s);
        }
        w.sample(110.0, Some(&a), 0.0, &s);
        assert!(kinds(&s).is_empty(), "two hiccups, no events");
        assert!(!w.gap_open());
    }

    #[test]
    fn a_confirmed_gap_disconnects_and_the_return_connects() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        let a = link("02:00:00:00:00:01", -60, 5180, 866.0);
        w.sample(100.0, Some(&a), 0.0, &s);
        for i in 1..=5 {
            w.sample(100.0 + i as f64, None, 0.0, &s);
        }
        assert!(w.gap_open(), "five empty reads is a disconnection");
        assert!(w.latest.is_none());
        w.sample(112.0, Some(&a), 0.0, &s);
        let ev = s.events(1e9, 10, 1e9).unwrap();
        let dis = ev.iter().find(|e| e.kind == "disassociate").unwrap();
        assert_eq!(dis.severity, "warn");
        assert_eq!(dis.leg, "local");
        assert_eq!(
            dis.detail,
            "Disconnected \u{b7} 12 s \u{b7} \u{2212}60 \u{2192} \u{2212}60 dBm"
        );
        assert_eq!(dis.ts, 100, "timed from when the link was last seen");
        assert!(dis.ended_ts.is_some());
        let assoc = ev.iter().find(|e| e.kind == "associate").unwrap();
        assert_eq!(assoc.severity, "info");
        assert_eq!(assoc.detail, "Connected \u{b7} 5 GHz \u{b7} 866 Mbps");
        assert_eq!(w.assoc_since, Some(112.0));
    }

    // ------------------------------------------------ why it dropped

    const AP1: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];
    const AP2: [u8; 6] = [0x02, 0, 0, 0, 0, 0x02];
    const ME: [u8; 6] = [0x02, 0, 0, 0, 0, 0x99];

    /// A watch with the `kicks` module's frames, and the frames.
    fn kicks_watch(upload: bool) -> (LinkWatch, kicks::Shared) {
        let mut w = LinkWatch::new();
        let frames = kicks::shared();
        w.kicks = Some(frames.clone());
        w.kicks_upload = upload;
        (w, frames)
    }

    fn frame(frames: &kicks::Shared, at: f64, sa: [u8; 6], da: [u8; 6], reason: u16) {
        frames.lock().unwrap().note(
            at,
            hopsense_core::platform::nl80211::Mlme::Ended {
                frame: hopsense_core::platform::nl80211::Ending::Deauth,
                sa,
                da,
                reason,
            },
        );
    }

    fn next(frames: &kicks::Shared, at: f64) {
        frames
            .lock()
            .unwrap()
            .note(at, hopsense_core::platform::nl80211::Mlme::Next);
    }

    /// The upload queue's event lines, parsed.
    fn queued(s: &Store) -> Vec<serde_json::Value> {
        s.queue_peek(100)
            .unwrap()
            .into_iter()
            .filter_map(|(_, l)| serde_json::from_str::<serde_json::Value>(&l).ok())
            .filter(|v| v["type"] == "event")
            .collect()
    }

    #[test]
    fn the_access_point_ending_it_is_a_kick_on_the_roam() {
        let s = Store::open_in_memory().unwrap();
        let (mut w, frames) = kicks_watch(false);
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -70, 5180, 866.0)),
            0.0,
            &s,
        );
        frame(&frames, 100.4, AP1, ME, 4);
        next(&frames, 100.405);
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:02", -50, 5745, 866.0)),
            0.0,
            &s,
        );
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, "roam", "no new kind: the sinks' tallies hold");
        assert_eq!(
            ev[0].detail,
            "Kicked by the access point (reason 4: inactivity) \u{b7} rejoined another access point \u{b7} channel 36 \u{2192} 149 \u{b7} \u{2212}70 \u{2192} \u{2212}50 dBm"
        );
        assert_eq!(ev[0].cause.as_ref().map(|c| c.by), Some(kicks::By::Ap));
        // Not past the gate: the plain sentence, no cause, no address.
        let q = queued(&s);
        assert_eq!(
            q[0]["detail"],
            "Roamed to another access point \u{b7} channel 36 \u{2192} 149 \u{b7} \u{2212}70 \u{2192} \u{2212}50 dBm"
        );
        assert!(q[0].get("cause").is_none());
        assert!(!q[0].to_string().contains("02:00"));
    }

    #[test]
    fn past_the_gate_the_cause_rides_on_the_event_without_an_address() {
        let s = Store::open_in_memory().unwrap();
        let (mut w, frames) = kicks_watch(true);
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -70, 5180, 866.0)),
            0.0,
            &s,
        );
        frame(&frames, 100.4, AP1, ME, 4);
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:02", -50, 5180, 866.0)),
            0.0,
            &s,
        );
        let q = queued(&s);
        assert_eq!(
            q[0]["cause"],
            serde_json::json!({"by": "ap", "reason": 4, "reason_text": "inactivity"})
        );
        assert_eq!(
            q[0]["detail"],
            "Roamed to another access point \u{b7} \u{2212}70 \u{2192} \u{2212}50 dBm"
        );
        assert!(!q[0].to_string().contains("02:00"));
    }

    #[test]
    fn this_computer_moving_on_at_once_keeps_the_roams_sentence() {
        let s = Store::open_in_memory().unwrap();
        let (mut w, frames) = kicks_watch(true);
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -70, 5180, 866.0)),
            0.0,
            &s,
        );
        frame(&frames, 100.6, ME, AP1, 3);
        next(&frames, 100.603);
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:02", -50, 5180, 866.0)),
            0.0,
            &s,
        );
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert_eq!(
            ev[0].detail,
            "Roamed to another access point \u{b7} \u{2212}70 \u{2192} \u{2212}50 dBm"
        );
        assert_eq!(
            ev[0].cause.as_ref().map(|c| (c.by, c.reason)),
            Some((kicks::By::ThisComputer, 3))
        );
        // A frame this computer sent with the next one seconds later is a
        // drop: the link was lost first.
        frame(&frames, 101.2, ME, AP2, 4);
        next(&frames, 103.5);
        w.sample(
            102.0,
            Some(&link("02:00:00:00:00:02", -50, 5180, 866.0)),
            0.0,
            &s,
        );
        w.sample(
            104.0,
            Some(&link("02:00:00:00:00:01", -60, 5180, 866.0)),
            0.0,
            &s,
        );
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert_eq!(
            ev[0].detail,
            "Dropped by this computer (reason 4: beacon loss) \u{b7} rejoined another access point after 2 s \u{b7} \u{2212}50 \u{2192} \u{2212}60 dBm"
        );
    }

    #[test]
    fn a_disconnection_says_who_ended_it() {
        let s = Store::open_in_memory().unwrap();
        let (mut w, frames) = kicks_watch(true);
        let a = link("02:00:00:00:00:01", -60, 5180, 866.0);
        w.sample(100.0, Some(&a), 0.0, &s);
        frame(&frames, 100.5, ME, AP1, 4);
        for i in 1..=5 {
            w.sample(100.0 + i as f64, None, 0.0, &s);
        }
        next(&frames, 111.0);
        w.sample(112.0, Some(&a), 0.0, &s);
        let ev = s.events(1e9, 10, 1e9).unwrap();
        let dis = ev.iter().find(|e| e.kind == "disassociate").unwrap();
        assert_eq!(
            dis.detail,
            "Disconnected \u{b7} 12 s \u{b7} dropped by this computer (reason 4: beacon loss) \u{b7} \u{2212}60 \u{2192} \u{2212}60 dBm"
        );
        assert_eq!(
            dis.cause.as_ref().map(|c| c.by),
            Some(kicks::By::Link),
            "never a roam once confirmed"
        );
        let q = queued(&s);
        let line = q.iter().find(|l| l["kind"] == "disassociate").unwrap();
        assert_eq!(
            line["detail"],
            "Disconnected \u{b7} 12 s \u{b7} \u{2212}60 \u{2192} \u{2212}60 dBm"
        );
        assert_eq!(line["cause"]["by"], "link");
        // The access point ending it is a kick, whoever came back.
        let s = Store::open_in_memory().unwrap();
        let (mut w, frames) = kicks_watch(false);
        w.sample(200.0, Some(&a), 0.0, &s);
        frame(&frames, 200.2, AP1, ME, 15);
        for i in 1..=5 {
            w.sample(200.0 + i as f64, None, 0.0, &s);
        }
        w.sample(207.0, Some(&a), 0.0, &s);
        let dis = s
            .events(1e9, 10, 1e9)
            .unwrap()
            .into_iter()
            .find(|e| e.kind == "disassociate")
            .unwrap();
        assert!(
            dis.detail
                .contains("kicked by the access point (reason 15: 4-way handshake timeout)"),
            "{}",
            dis.detail
        );
    }

    #[test]
    fn a_frame_about_another_access_point_or_too_old_explains_nothing() {
        let s = Store::open_in_memory().unwrap();
        let (mut w, frames) = kicks_watch(true);
        frame(&frames, 90.0, AP1, ME, 4);
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -70, 5180, 866.0)),
            0.0,
            &s,
        );
        frame(&frames, 100.5, [2, 0, 0, 0, 0, 7], ME, 4);
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:02", -50, 5180, 866.0)),
            0.0,
            &s,
        );
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert_eq!(ev[0].cause, None);
        assert!(ev[0].detail.starts_with("Roamed to another access point"));
        // And the module off: no frames to ask.
        w.kicks = None;
        frame(&frames, 101.5, AP2, ME, 4);
        w.sample(
            102.0,
            Some(&link("02:00:00:00:00:01", -70, 5180, 866.0)),
            0.0,
            &s,
        );
        assert_eq!(s.events(1e9, 10, 1e9).unwrap()[0].cause, None);
    }

    #[test]
    fn losing_sight_keeps_the_module_running() {
        let s = Store::open_in_memory().unwrap();
        let (mut w, _frames) = kicks_watch(true);
        w.lose_sight(100.0, &s);
        assert!(w.kicks.is_some() && w.kicks_upload);
    }

    #[test]
    fn a_bssid_change_in_the_same_band_is_a_roam() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -60, 5180, 866.0)),
            0.0,
            &s,
        );
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:02", -50, 5180, 866.0)),
            0.0,
            &s,
        );
        let k = kinds(&s);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].0, "roam");
        assert_eq!(
            k[0].1, "Roamed to another access point \u{b7} \u{2212}60 \u{2192} \u{2212}50 dBm",
            "consecutive samples: no gap to name, but the signal moved"
        );
        assert!(!k[0].1.contains("02:00"), "no BSSID in the detail");
        // After a gap the roam names it.
        for i in 1..=5 {
            w.sample(101.0 + i as f64, None, 0.0, &s);
        }
        w.sample(
            109.0,
            Some(&link("02:00:00:00:00:03", -55, 5180, 866.0)),
            0.0,
            &s,
        );
        let k = kinds(&s);
        assert!(
            k.iter()
                .any(|(kind, d)| kind == "disassociate" && d.contains("8 s")),
            "a gap that long is a disconnection, not a roam: {k:?}"
        );
    }

    #[test]
    fn a_band_change_says_which_way_and_outranks_a_roam() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        // 5 GHz to 2.4 GHz on another access point: the band change is the
        // more informative of the two, so it is the only event.
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -60, 5745, 866.0)),
            0.0,
            &s,
        );
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:02", -55, 2437, 144.0)),
            0.0,
            &s,
        );
        let k = kinds(&s);
        assert_eq!(k.len(), 1, "one event, not a roam as well: {k:?}");
        assert_eq!(k[0].0, "band-change");
        assert_eq!(k[0].1, "Moved to 2.4 GHz from 5 GHz");
        // And back the other way, on the same access point.
        w.sample(
            102.0,
            Some(&link("02:00:00:00:00:02", -50, 5180, 866.0)),
            0.0,
            &s,
        );
        let k = kinds(&s);
        assert_eq!(k[1].1, "Moved to 5 GHz from 2.4 GHz");
        // 6 GHz is handled the same way.
        w.sample(
            103.0,
            Some(&link("02:00:00:00:00:02", -50, 6115, 1200.0)),
            0.0,
            &s,
        );
        assert_eq!(kinds(&s)[2].1, "Moved to 6 GHz from 5 GHz");
    }

    #[test]
    fn a_channel_change_inside_one_band_says_which_channels() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -60, 5745, 866.0)),
            0.0,
            &s,
        );
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:01", -60, 5180, 866.0)),
            0.0,
            &s,
        );
        let k = kinds(&s);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].0, "channel-change");
        assert_eq!(k[0].1, "Changed channel \u{b7} 149 \u{2192} 36");
    }

    #[test]
    fn without_a_bssid_a_band_change_is_still_reported() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        let a = mac_link(-54, 5745, 600.0);
        w.sample(100.0, Some(&a), 0.0, &s);
        w.sample(101.0, Some(&mac_link(-60, 5745, 400.0)), 0.0, &s);
        assert!(kinds(&s).is_empty(), "a signal change alone is nothing");
        w.sample(102.0, Some(&mac_link(-48, 2437, 200.0)), 0.0, &s);
        let k = kinds(&s);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].0, "band-change");
        assert_eq!(k[0].1, "Moved to 2.4 GHz from 5 GHz");
        assert_eq!(w.assoc_since, Some(102.0));
        // A gap works without a BSSID too.
        for i in 1..=5 {
            w.sample(102.0 + i as f64, None, 0.0, &s);
        }
        w.sample(115.0, Some(&mac_link(-50, 2437, 200.0)), 0.0, &s);
        let k = kinds(&s);
        assert!(k.iter().any(|(kind, d)| kind == "disassociate"
            && d == "Disconnected \u{b7} 13 s \u{b7} \u{2212}48 \u{2192} \u{2212}50 dBm"));
        assert!(k.iter().any(
            |(kind, d)| kind == "associate" && d == "Connected \u{b7} 2.4 GHz \u{b7} 200 Mbps"
        ));
    }

    /// The bug: the roam branch returns before the channel-change block, so
    /// a roam that also changed channel reported neither the roam's channel
    /// nor a channel-change event. Both ends were in hand at the time.
    #[test]
    fn a_roam_that_changed_channel_says_which_channels_and_what_the_signal_did() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        // 5 GHz throughout, so this is a roam and not a band change.
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -43, 5745, 866.0)),
            0.0,
            &s,
        );
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:02", -53, 5805, 866.0)),
            0.0,
            &s,
        );
        let k = kinds(&s);
        assert_eq!(k.len(), 1, "one roam, not a roam and a channel change");
        assert_eq!(k[0].0, "roam");
        assert_eq!(
            k[0].1,
            "Roamed to another access point \u{b7} channel 149 \u{2192} 161 \
             \u{b7} \u{2212}43 \u{2192} \u{2212}53 dBm"
        );
    }

    /// A gap and a channel change on the same roam: the gap leads, because
    /// it is how long the person had nothing, and the transitions follow in
    /// the reference's order.
    #[test]
    fn a_roam_names_the_gap_before_the_transitions() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -43, 5745, 866.0)),
            0.0,
            &s,
        );
        // Four empty reads is a hiccup, not a disconnection, so the link
        // comes back inside the gap window and the change is still a roam.
        for i in 1..=4 {
            w.sample(100.0 + i as f64, None, 0.0, &s);
        }
        w.sample(
            105.0,
            Some(&link("02:00:00:00:00:02", -53, 5805, 866.0)),
            0.0,
            &s,
        );
        let k = kinds(&s);
        assert_eq!(k.len(), 1);
        assert_eq!(
            k[0].1,
            "Roamed to another access point \u{b7} 5 s gap \u{b7} channel 149 \u{2192} 161 \
             \u{b7} \u{2212}43 \u{2192} \u{2212}53 dBm"
        );
    }

    /// An arrow with one end is worse than no arrow. A platform that gave a
    /// frequency once and not the next time, or no signal level at all,
    /// gets no transition rather than half of one.
    #[test]
    fn a_transition_missing_one_of_its_ends_is_not_reported() {
        assert_eq!(channel_clause(None, Some(5805)), None);
        assert_eq!(channel_clause(Some(5745), None), None);
        assert_eq!(channel_clause(Some(5745), Some(5745)), None, "no change");
        // A frequency outside the channel table has no channel number, so
        // there is no pair to print even though both readings exist.
        assert_eq!(channel_clause(Some(5745), Some(4000)), None);
        assert_eq!(signal_clause(None, Some(-53)), None);
        assert_eq!(signal_clause(Some(-43), None), None);
        assert_eq!(signal_clause(None, None), None);

        // And through the watcher: a roam between two readings with no
        // signal level says only that it roamed.
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        let no_signal = |bssid: &str| LinkInfo {
            bssid: Some(bssid.into()),
            ssid: None,
            ap_changes: None,
            rssi_dbm: None,
            noise_dbm: None,
            freq_mhz: Some(5180),
            width_mhz: None,
            tx_mbps: Some(400.0),
            rx_mbps: None,
            phy: None,
            quality: None,
            source: "test",
        };
        w.sample(100.0, Some(&no_signal("02:00:00:00:00:01")), 0.0, &s);
        w.sample(101.0, Some(&no_signal("02:00:00:00:00:02")), 0.0, &s);
        let k = kinds(&s);
        assert_eq!(k.len(), 1);
        assert_eq!(k[0].1, "Roamed to another access point");
    }

    #[test]
    fn no_event_detail_ever_carries_a_network_name_or_an_address() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        let busy = TRAFFIC_FLOOR_BPS * 2.0;
        let mut t = 100.0;
        // A sequence that produces every kind.
        w.sample(
            t,
            Some(&link("02:00:00:00:00:01", -60, 5745, 866.0)),
            busy,
            &s,
        );
        t += 1.0;
        w.sample(
            t,
            Some(&link("02:00:00:00:00:02", -55, 5180, 866.0)),
            busy,
            &s,
        );
        t += 1.0;
        w.sample(
            t,
            Some(&link("02:00:00:00:00:02", -55, 2437, 144.0)),
            busy,
            &s,
        );
        t += 1.0;
        w.sample(
            t,
            Some(&link("02:00:00:00:00:02", -55, 2412, 144.0)),
            busy,
            &s,
        );
        for _ in 0..5 {
            t += 1.0;
            w.sample(t, None, busy, &s);
        }
        t += 1.0;
        w.sample(
            t,
            Some(&link("02:00:00:00:00:02", -55, 2412, 144.0)),
            busy,
            &s,
        );
        let all = kinds(&s);
        let seen: Vec<&str> = all.iter().map(|(k, _)| k.as_str()).collect();
        for want in [
            "roam",
            "band-change",
            "channel-change",
            "disassociate",
            "associate",
        ] {
            assert!(seen.contains(&want), "expected {want} in {seen:?}");
        }
        for (kind, detail) in &all {
            assert!(
                !detail.contains("02:00"),
                "{kind}: a BSSID leaked: {detail}"
            );
            assert!(
                !detail.contains(':'),
                "{kind}: no address shape at all: {detail}"
            );
            for forbidden in ["HomeNet", "SSID", "ssid"] {
                assert!(!detail.contains(forbidden), "{kind}: {detail}");
            }
        }
    }

    #[test]
    fn rate_drop_only_under_traffic_and_only_when_sustained() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        let fast = link("02:00:00:00:00:01", -60, 5180, 400.0);
        let slow = link("02:00:00:00:00:01", -60, 5180, 50.0);
        let busy = TRAFFIC_FLOOR_BPS * 2.0;
        let mut t = 100.0;
        w.sample(t, Some(&fast), busy, &s);
        for _ in 0..5 {
            t += 1.0;
            w.sample(t, Some(&fast), busy, &s);
        }
        // Idle and slow: power save, not a drop.
        for _ in 0..20 {
            t += 1.0;
            w.sample(t, Some(&slow), 0.0, &s);
        }
        assert!(kinds(&s).is_empty(), "idle rate changes are not events");
        // Busy and slow, but only for 5 s: not sustained.
        for _ in 0..5 {
            t += 1.0;
            w.sample(t, Some(&slow), busy, &s);
        }
        assert!(kinds(&s).is_empty());
        assert!(w.low_since.is_some(), "the low spell is being timed");
        // Ten seconds low under traffic: an open rate-drop event.
        for _ in 0..6 {
            t += 1.0;
            w.sample(t, Some(&slow), busy, &s);
        }
        assert!(w.rate_drop_open());
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert_eq!(ev[0].kind, "rate-drop");
        assert_eq!(ev[0].detail, "Tx rate dropped to 50 Mbps");
        assert!(ev[0].ended_ts.is_none(), "open while it lasts");
        // Recovery closes it with its duration.
        t += 1.0;
        w.sample(t, Some(&fast), busy, &s);
        assert!(!w.rate_drop_open());
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert!(ev[0].ended_ts.is_some());
        assert_eq!(
            s.queue_len().unwrap(),
            1,
            "the closed event is queued for upload"
        );
    }

    /// A laptop that slept on one access point and woke on another, on
    /// another network by then, has not roamed: the reading after the hole
    /// is a first sighting (2026-10-06, "Roamed … · 31 min gap" two seconds
    /// before the network change).
    #[test]
    fn a_reading_after_a_hole_is_a_first_sighting_never_a_roam() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.sample(
            100.0,
            Some(&link("02:00:00:00:00:01", -33, 5745, 600.0)),
            0.0,
            &s,
        );
        w.sample(
            101.0,
            Some(&link("02:00:00:00:00:01", -33, 5745, 600.0)),
            0.0,
            &s,
        );
        w.lose_sight(101.0, &s);
        w.sample(
            1960.0,
            Some(&link("02:00:00:00:00:02", -63, 5765, 600.0)),
            0.0,
            &s,
        );
        assert!(kinds(&s).is_empty(), "{:?}", kinds(&s));
        assert_eq!(
            w.assoc_since,
            Some(1960.0),
            "the settle window starts after the hole"
        );
        // It watches on from there: a move now is a roam again.
        w.sample(
            1961.0,
            Some(&link("02:00:00:00:00:03", -60, 5765, 600.0)),
            0.0,
            &s,
        );
        let k = kinds(&s);
        assert_eq!(k.len(), 1, "{k:?}");
        assert_eq!(k[0].0, "roam");
    }

    /// What was open when the watching stopped ends where it did, and a
    /// disconnection whose end nobody saw says so instead of a duration.
    #[test]
    fn what_was_open_at_a_hole_ends_where_watching_did() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        let fast = link("02:00:00:00:00:01", -60, 5180, 400.0);
        let slow = link("02:00:00:00:00:01", -60, 5180, 50.0);
        let busy = TRAFFIC_FLOOR_BPS * 2.0;
        let mut t = 100.0;
        for _ in 0..6 {
            w.sample(t, Some(&fast), busy, &s);
            t += 1.0;
        }
        for _ in 0..12 {
            w.sample(t, Some(&slow), busy, &s);
            t += 1.0;
        }
        assert!(w.rate_drop_open());
        w.lose_sight(t, &s);
        assert!(!w.rate_drop_open());
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert_eq!(ev[0].kind, "rate-drop");
        assert_eq!(
            ev[0].ended_ts,
            Some(t as i64),
            "closed where watching ended"
        );

        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        w.sample(100.0, Some(&fast), 0.0, &s);
        for t in 101..=105 {
            w.sample(f64::from(t), None, 0.0, &s);
        }
        assert!(w.gap_open(), "the gap rule's five empty reads");
        w.lose_sight(106.0, &s);
        assert!(!w.gap_open());
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].kind, "disassociate");
        assert_eq!((ev[0].ts, ev[0].ended_ts), (100, Some(106)));
        assert_eq!(
            ev[0].detail,
            "Disconnected \u{b7} the agent stopped watching before it came back, so how \
             long is not known"
        );
        // The link back after the hole claims no end for that drop.
        w.sample(4000.0, Some(&fast), 0.0, &s);
        assert_eq!(s.events(1e9, 10, 1e9).unwrap().len(), 1);
    }

    /// A route change used to replace the watch and drop what it held
    /// open: the row stayed open, was never queued, and the next start
    /// closed it as one second long. It is closed first.
    #[test]
    fn a_route_change_closes_what_was_open_before_forgetting_it() {
        let fast = link("02:00:00:00:00:01", -60, 5180, 400.0);
        let slow = link("02:00:00:00:00:01", -60, 5180, 50.0);
        let busy = TRAFFIC_FLOOR_BPS * 2.0;
        // A rate drop ends at the change.
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        let mut t = 100.0;
        for _ in 0..6 {
            w.sample(t, Some(&fast), busy, &s);
            t += 1.0;
        }
        for _ in 0..12 {
            w.sample(t, Some(&slow), busy, &s);
            t += 1.0;
        }
        assert!(w.rate_drop_open());
        w.reset(t, true, &s);
        let ev = s.events(1e9, 10, 1e9).unwrap();
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(
            (ev[0].kind.as_str(), ev[0].ended_ts),
            ("rate-drop", Some(t as i64))
        );

        // A disconnection, onto another Wi-Fi network: the length measured.
        for (wifi, detail) in [
            (true, "Disconnected \u{b7} 8 s"),
            (
                false,
                "Disconnected \u{b7} the agent stopped watching before it came back, so how \
                 long is not known",
            ),
        ] {
            let s = Store::open_in_memory().unwrap();
            let mut w = LinkWatch::new();
            w.sample(100.0, Some(&fast), 0.0, &s);
            for t in 101..=105 {
                w.sample(f64::from(t), None, 0.0, &s);
            }
            assert!(w.gap_open());
            w.reset(108.0, wifi, &s);
            assert!(!w.gap_open());
            assert!(w.latest.is_none() && w.assoc_since.is_none());
            let ev = s.events(1e9, 10, 1e9).unwrap();
            assert_eq!(ev.len(), 1, "{ev:?}");
            assert_eq!((ev[0].ts, ev[0].ended_ts), (100, Some(108)));
            assert_eq!(ev[0].detail, detail, "on Wi-Fi: {wifi}");
            let queued = s.queue_peek(10).unwrap();
            assert_eq!(queued.len(), 1, "queued for upload: {queued:?}");
            assert!(queued[0].1.contains("\"disassociate\""));
        }
    }

    #[test]
    fn a_slow_link_never_drops_and_reset_forgets_everything() {
        let s = Store::open_in_memory().unwrap();
        let mut w = LinkWatch::new();
        let slow = link("02:00:00:00:00:01", -70, 2437, 54.0);
        let slower = link("02:00:00:00:00:01", -70, 2437, 6.0);
        let busy = TRAFFIC_FLOOR_BPS * 2.0;
        let mut t = 100.0;
        for _ in 0..30 {
            t += 1.0;
            w.sample(t, Some(&slow), busy, &s);
        }
        for _ in 0..30 {
            t += 1.0;
            w.sample(t, Some(&slower), busy, &s);
        }
        assert!(
            kinds(&s).is_empty(),
            "below MIN_CEILING_MBPS a drop means nothing"
        );
        w.reset(t, true, &s);
        assert_eq!(w.assoc_since, None);
        assert!(w.latest.is_none());
        assert_eq!(short_duration(0.4), "1 s");
        assert_eq!(short_duration(90.0), "1 min");
        assert_eq!(short_duration(3700.0), "1 h 1 min");
    }
}
