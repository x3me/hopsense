//! Wi-Fi link state, where the platform gives it without a location
//! permission. Port of `nexthopd/net.py::wifi_link` / `wifi_station`
//! (0.2.26) for Linux (`iw`), the ungated WLAN opcodes on Windows, and
//! CoreWLAN on macOS (`platform::macos_wifi`).
//!
//! What leaves the machine is the [`crate::wire::Link`] object: RSSI in
//! dBm, band, width, rates, PHY. The BSSID is kept in memory only, for
//! change detection, and is never persisted or sent. The SSID is read where
//! the platform gives it without a permission (since 2026-12-25), cleaned,
//! and shown on this computer only: never stored, never sent
//! (`crate::wifinames`, design/wifi-names.md).

use crate::wire::Link;

/// One reading of the link.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LinkInfo {
    /// In memory only: for reassociation detection. Never stored, never sent.
    pub bssid: Option<String>,
    /// The network's name, cleaned (`wifinames::ssid_from_bytes`), where the
    /// platform gives it without a permission: Linux, and Windows before 11
    /// 24H2. In memory and in `live.json` only; never stored, never sent.
    pub ssid: Option<String>,
    /// In memory only, on macOS, which never reads a BSSID: how many times
    /// CoreWLAN has announced that the access point changed since the agent
    /// started (`bssidDidChange`, an event that carries no address). The
    /// link watch compares two readings' counts. `None` where the platform
    /// has no such announcement or the subscription was refused. Never
    /// stored, never sent.
    pub ap_changes: Option<u64>,
    pub rssi_dbm: Option<i32>,
    /// The noise floor in dBm, where the platform gives it (macOS through
    /// CoreWLAN). With the RSSI it is the SNR, which is the macOS
    /// substitute for the retry counters that platform does not have.
    pub noise_dbm: Option<i32>,
    pub freq_mhz: Option<u32>,
    pub width_mhz: Option<u32>,
    pub tx_mbps: Option<f64>,
    pub rx_mbps: Option<f64>,
    /// `ax`, `ac`, `n`, `be`, `a`, `g` — the PHY generation, when known.
    pub phy: Option<String>,
    /// Airtime health over the last minute, where the platform counts it
    /// (Windows). `None` on a platform without the counters, and on the
    /// minute after a counter reset.
    pub quality: Option<LinkQuality>,
    /// Where the reading came from, for `doctor` and the log.
    pub source: &'static str,
}

/// The 802.11 frame counters, cumulative since the adapter came up. The
/// wire never carries these: a total that has been climbing since boot
/// says nothing about the last minute, so the agent publishes the
/// percentages a window of them yields (`LinkQuality`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCounters {
    pub transmitted: u64,
    pub retries: u64,
    pub ack_failures: u64,
    pub fcs_errors: u64,
}

/// What a minute of those counters says, in percent of the frames the
/// radio transmitted in that minute.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LinkQuality {
    pub retry_pct: f64,
    pub ack_failure_pct: f64,
    pub fcs_error_pct: f64,
}

impl FrameCounters {
    /// The window between two readings, or `None` when it says nothing:
    /// a counter that went backwards (an adapter reset, a resume from
    /// sleep) has no window, and a minute in which the radio transmitted
    /// no frame has no denominator. Neither is reported as zero.
    ///
    /// The percentages can exceed 100 in principle, because these are
    /// retries *per frame*: the reference allows that on Linux for the
    /// same reason (mac80211 counts every retransmission of a frame), and
    /// Windows counts the same way. The clamp below is therefore not
    /// about the physics; it is the last guard against a counter that
    /// wrapped or reset between two readings without going backwards.
    pub fn window(&self, previous: &FrameCounters) -> Option<LinkQuality> {
        let d = |now: u64, before: u64| now.checked_sub(before);
        let transmitted = d(self.transmitted, previous.transmitted)?;
        let retries = d(self.retries, previous.retries)?;
        let ack_failures = d(self.ack_failures, previous.ack_failures)?;
        let fcs_errors = d(self.fcs_errors, previous.fcs_errors)?;
        // Also a reset: everything else moved but the frame count did not.
        if transmitted == 0 {
            return None;
        }
        let pct = |n: u64| (n as f64 / transmitted as f64 * 100.0).clamp(0.0, 100.0);
        Some(LinkQuality {
            retry_pct: crate::round::round_half_even(pct(retries), 1),
            ack_failure_pct: crate::round::round_half_even(pct(ack_failures), 1),
            fcs_error_pct: crate::round::round_half_even(pct(fcs_errors), 1),
        })
    }
}

/// Airtime health from `iw station dump` (Linux only; Windows has its own
/// counters, macOS has none).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StationInfo {
    pub tx_retries: Option<u64>,
    pub tx_failed: Option<u64>,
    pub beacon_loss: Option<u64>,
    pub rx_drop_misc: Option<u64>,
    pub tx_packets: Option<u64>,
    pub rx_packets: Option<u64>,
    pub signal_avg_dbm: Option<i32>,
    pub inactive_ms: Option<u64>,
}

/// Port of `net._num`: the first number in a string.
pub fn first_number(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_ascii_digit() || (c == '-' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            i += 1;
            let mut seen_dot = false;
            while i < bytes.len() {
                let d = bytes[i] as char;
                if d.is_ascii_digit() {
                    i += 1;
                } else if d == '.'
                    && !seen_dot
                    && i + 1 < bytes.len()
                    && bytes[i + 1].is_ascii_digit()
                {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            return text[start..i].parse().ok();
        }
        i += 1;
    }
    None
}

/// The band a centre frequency belongs to, as the reference labels it.
pub fn band_of(freq_mhz: u32) -> &'static str {
    if freq_mhz >= 5955 {
        "6 GHz"
    } else if freq_mhz >= 4900 {
        "5 GHz"
    } else {
        "2.4 GHz"
    }
}

/// Port of `net._freq_to_channel`.
pub fn freq_to_channel(freq_mhz: u32) -> Option<u32> {
    let f = freq_mhz;
    if f == 2484 {
        return Some(14);
    }
    if (2412..=2472).contains(&f) {
        return Some((f - 2407) / 5);
    }
    if (5160..=5885).contains(&f) {
        return Some((f - 5000) / 5);
    }
    if (5955..=7115).contains(&f) {
        return Some((f - 5950) / 5);
    }
    None
}

/// The inverse for platforms that report a channel number and nothing else
/// (Windows `wlan_intf_opcode_channel_number`). Channels above 14 are read
/// as 5 GHz: without the band, 6 GHz channel numbers are ambiguous and the
/// honest answer is the common one, labelled as such by the caller.
pub fn channel_to_freq(channel: u32) -> Option<u32> {
    match channel {
        0 => None,
        14 => Some(2484),
        1..=13 => Some(2407 + 5 * channel),
        15..=200 => Some(5000 + 5 * channel),
        _ => None,
    }
}

/// Windows' classic `wlanSignalQuality`: 0–100 mapping linearly onto
/// −100…−50 dBm (2 dB per step), per the WLAN_ASSOCIATION_ATTRIBUTES docs.
pub fn signal_quality_to_dbm(quality: u32) -> i32 {
    let q = quality.min(100) as i32;
    -100 + q / 2
}

/// Port of `net.wifi_link`'s parser over `iw dev <iface> link` output.
/// `None` when not connected or unparsable.
pub fn parse_iw_link(raw: &str) -> Option<LinkInfo> {
    if raw.contains("Not connected") {
        return None;
    }
    let mut info = LinkInfo {
        source: "iw",
        ..LinkInfo::default()
    };
    if let Some(rest) = raw.split("Connected to ").nth(1) {
        let mac: String = rest.chars().take(17).collect();
        if mac.len() == 17 && mac.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            info.bssid = Some(mac.to_ascii_lowercase());
        }
    }
    for line in raw.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("SSID:") {
            info.ssid = crate::wifinames::ssid_from_bytes(&crate::wifinames::unescape_iw(v.trim()));
        } else if let Some(v) = line.strip_prefix("freq:") {
            info.freq_mhz = first_number(v).map(|f| f as u32);
        } else if let Some(v) = line.strip_prefix("signal:") {
            info.rssi_dbm = first_number(v).map(|f| f as i32);
        } else if let Some(v) = line.strip_prefix("rx bitrate:") {
            info.rx_mbps = first_number(v);
        } else if let Some(v) = line.strip_prefix("tx bitrate:") {
            info.tx_mbps = first_number(v);
            if let Some(pos) = v.find("MHz") {
                let before = &v[..pos];
                let digits: String = before
                    .chars()
                    .rev()
                    .take_while(|c| c.is_ascii_digit())
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                info.width_mhz = digits.parse().ok();
            }
            for (tag, phy) in [
                ("EHT-MCS", "be"),
                ("HE-MCS", "ax"),
                ("VHT-MCS", "ac"),
                ("HT-MCS", "n"),
            ] {
                if v.contains(tag) {
                    info.phy = Some(phy.into());
                    break;
                }
            }
        }
    }
    if info.bssid.is_none() && info.rssi_dbm.is_none() && info.freq_mhz.is_none() {
        return None;
    }
    Some(info)
}

/// Port of `net.wifi_station`'s parser over `iw dev <iface> station dump`.
pub fn parse_iw_station(raw: &str) -> StationInfo {
    let mut out = StationInfo::default();
    for line in raw.lines() {
        let s = line.trim();
        let take_u = |prefix: &str, slot: &mut Option<u64>| -> bool {
            if let Some(v) = s.strip_prefix(prefix) {
                *slot = first_number(v).map(|f| f as u64);
                true
            } else {
                false
            }
        };
        if take_u("tx retries:", &mut out.tx_retries)
            || take_u("tx failed:", &mut out.tx_failed)
            || take_u("beacon loss:", &mut out.beacon_loss)
            || take_u("rx drop misc:", &mut out.rx_drop_misc)
            || take_u("tx packets:", &mut out.tx_packets)
            || take_u("rx packets:", &mut out.rx_packets)
            || take_u("inactive time:", &mut out.inactive_ms)
        {
            continue;
        }
        if let Some(v) = s.strip_prefix("signal avg:") {
            out.signal_avg_dbm = first_number(v).map(|f| f as i32);
        }
    }
    out
}

/// The air around the link, read once a minute where the platform gives it
/// without a permission prompt (Linux, 2026-09-24).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AirReport {
    /// The access point's BSS Load: channel utilisation in percent, and
    /// its client count. `None` when it does not advertise one.
    pub ap_load_pct: Option<f64>,
    pub ap_stations: Option<u32>,
    /// Other access points on our frequency, and the strongest of them
    /// (0–100). `None` when there is no list to read.
    pub co_channel_aps: Option<u32>,
    pub co_channel_best_pct: Option<u32>,
    /// The station counters, for a retry window against the last minute's.
    pub station: Option<StationInfo>,
}

/// The associated access point's BSS Load from `iw dev <if> scan dump`:
/// `(channel utilisation %, station count)`. Only the block marked
/// `-- associated` is read; a cached neighbour's load is not ours.
pub fn parse_bss_load(dump: &str) -> (Option<f64>, Option<u32>) {
    let mut ours = false;
    let (mut load, mut stations) = (None, None);
    for line in dump.lines() {
        if line.starts_with("BSS ") {
            ours = line.contains("-- associated");
            continue;
        }
        if !ours {
            continue;
        }
        let s = line.trim().trim_start_matches("* ").trim();
        if let Some(v) = s.strip_prefix("station count:") {
            stations = first_number(v).map(|f| f as u32);
        } else if let Some(v) = s.strip_prefix("channel utilisation:") {
            // "96/255"
            let v = v.trim();
            if let Some((n, d)) = v.split_once('/') {
                if let (Ok(n), Ok(d)) = (n.trim().parse::<f64>(), d.trim().parse::<f64>()) {
                    if d > 0.0 && (0.0..=d).contains(&n) {
                        load = Some(crate::round::round_half_even(n / d * 100.0, 1));
                    }
                }
            }
        }
    }
    (load, stations)
}

/// Other access points on our frequency among `(frequency, strength 0–100,
/// BSSID)`: how many, and the strongest of them. Our own access point's
/// other networks share its first five octets and are not neighbours.
pub fn neighbours<'a>(
    seen: impl Iterator<Item = (u32, u32, &'a str)>,
    own_bssid: Option<&str>,
    freq_mhz: u32,
) -> (u32, Option<u32>) {
    let own_prefix = own_bssid.map(|b| b.to_ascii_lowercase()).and_then(|b| {
        let parts: Vec<&str> = b.split(':').collect();
        (parts.len() == 6).then(|| parts[..5].join(":"))
    });
    let (mut count, mut best) = (0u32, None::<u32>);
    for (freq, strength, bssid) in seen {
        let ours = own_prefix
            .as_ref()
            .is_some_and(|p| bssid.to_ascii_lowercase().starts_with(p.as_str()));
        if freq != freq_mhz || ours {
            continue;
        }
        count += 1;
        best = best.max(Some(strength));
    }
    (count, best)
}

/// The same from NetworkManager's terse list (`nmcli -t -f
/// FREQ,SIGNAL,BSSID dev wifi list --rescan no`), in a build that does not
/// speak to it over D-Bus.
pub fn parse_nmcli_neighbours(
    text: &str,
    own_bssid: Option<&str>,
    freq_mhz: u32,
) -> (u32, Option<u32>) {
    let rows: Vec<(u32, u32, String)> = text
        .lines()
        .filter_map(|line| {
            // Terse output escapes the colons inside a field with a backslash.
            let mut fields: Vec<String> = vec![String::new()];
            let mut chars = line.chars();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => fields.last_mut()?.extend(chars.next()),
                    ':' => fields.push(String::new()),
                    _ => fields.last_mut()?.push(c),
                }
            }
            let [freq, strength, bssid] = <[String; 3]>::try_from(fields).ok()?;
            let freq = first_number(&freq)? as u32;
            Some((freq, strength.trim().parse().ok()?, bssid))
        })
        .collect();
    neighbours(
        rows.iter().map(|(f, s, b)| (*f, *s, b.as_str())),
        own_bssid,
        freq_mhz,
    )
}

/// A retry counter still at zero after this many frames is one the driver
/// does not keep: Intel's iwlwifi reports "tx retries: 0" after 1.9 million
/// frames (2026-09-24), and 0 % retries from it would be a figure wrong in
/// direction.
pub const RETRIES_UNKEPT_AFTER_FRAMES: u64 = 100_000;

/// Retries and failed frames over the window between two station dumps, in
/// percent of the frames transmitted in it: `(retry %, failed %)`, each
/// `None` without its counter, and both `None` without a frame sent or
/// across a counter reset.
pub fn station_window(prev: &StationInfo, now: &StationInfo) -> (Option<f64>, Option<f64>) {
    let d = |a: Option<u64>, b: Option<u64>| -> Option<u64> { b?.checked_sub(a?) };
    let Some(sent) = d(prev.tx_packets, now.tx_packets).filter(|n| *n > 0) else {
        return (None, None);
    };
    let pct = |n: u64| crate::round::round_half_even(n as f64 / sent as f64 * 100.0, 1);
    let unkept = now.tx_retries == Some(0)
        && now
            .tx_packets
            .is_some_and(|p| p >= RETRIES_UNKEPT_AFTER_FRAMES);
    // Per attempt on mac80211, so above 100 % is a real reading; above the
    // sink's bound (`MaxRetryPct`, 1000) it is a broken one, and not sent.
    let retries = if unkept {
        None
    } else {
        d(prev.tx_retries, now.tx_retries)
            .map(pct)
            .filter(|p| *p <= 1000.0)
    };
    (retries, d(prev.tx_failed, now.tx_failed).map(pct))
}

/// Put a minute's air report on the wire's link, with the retry window
/// `station_window` gave.
pub fn apply_air(link: &mut Link, air: &AirReport, window: (Option<f64>, Option<f64>)) {
    link.ap_load_pct = air.ap_load_pct;
    link.ap_stations = air.ap_stations;
    link.co_channel_aps = air.co_channel_aps;
    link.co_channel_best_pct = air.co_channel_best_pct;
    // Windows sends its own counters on the link; where it did, they stand.
    if link.retry_pct.is_none() && link.ack_failure_pct.is_none() {
        link.retry_pct = window.0;
        link.ack_failure_pct = window.1;
    }
}

/// The wire's `link` object for a Wi-Fi interface: what the platform gave,
/// nothing invented. `kind` is always `wifi` here.
pub fn link_of(info: Option<&LinkInfo>) -> Link {
    let mut link = Link::of_kind("wifi");
    if let Some(i) = info {
        link.rssi_dbm = i.rssi_dbm;
        link.noise_dbm = i.noise_dbm;
        link.band_mhz = i.freq_mhz;
        link.width_mhz = i.width_mhz;
        link.tx_rate_mbps = i.tx_mbps.map(|m| m.round() as u32);
        link.rx_rate_mbps = i.rx_mbps.map(|m| m.round() as u32);
        link.phy = i.phy.clone();
        if let Some(q) = i.quality {
            link.retry_pct = Some(q.retry_pct);
            link.ack_failure_pct = Some(q.ack_failure_pct);
            link.fcs_error_pct = Some(q.fcs_error_pct);
        }
    }
    link
}

#[cfg(test)]
mod tests {
    use super::*;

    const IW_LINK: &str = include_str!("../tests/fixtures/iw-link.txt");

    // Real output from this project's own laptop, 2026-09-24 (Intel AX,
    // NetworkManager): the associated block first, a neighbour's after.
    const SCAN_DUMP: &str = "BSS b4:86:18:8c:25:fe(on wlo1) -- associated\n\tlast seen: 635798.779s [boottime]\n\tfreq: 5745.0\n\tBSS Load:\n\t\t * station count: 10\n\t\t * channel utilisation: 96/255\n\t\t * available admission capacity: 0 [*32us]\nBSS 11:22:33:44:55:66(on wlo1)\n\tBSS Load:\n\t\t * station count: 40\n\t\t * channel utilisation: 250/255\n";

    #[test]
    fn the_associated_access_points_load_is_read_and_a_neighbours_is_not() {
        assert_eq!(parse_bss_load(SCAN_DUMP), (Some(37.6), Some(10)));
        // An access point that advertises none: absent, never zero.
        assert_eq!(
            parse_bss_load("BSS b4:86:18:8c:25:fe(on wlo1) -- associated\n\tfreq: 5745.0\n"),
            (None, None)
        );
        assert_eq!(parse_bss_load(""), (None, None));
    }

    #[test]
    fn neighbours_on_our_channel_leave_out_our_own_access_point() {
        let list = "5745 MHz:95:B4\\:86\\:18\\:8C\\:25\\:FD\n\
                    5745 MHz:60:AA\\:BB\\:CC\\:DD\\:EE\\:01\n\
                    5745 MHz:72:AA\\:BB\\:CC\\:DD\\:EF\\:02\n\
                    2437 MHz:100:B4\\:86\\:18\\:8C\\:25\\:FA\n";
        assert_eq!(
            parse_nmcli_neighbours(list, Some("b4:86:18:8c:25:fe"), 5745),
            (2, Some(72))
        );
        // Without our own BSSID nothing is left out.
        assert_eq!(parse_nmcli_neighbours(list, None, 5745), (3, Some(95)));
        assert_eq!(parse_nmcli_neighbours("", None, 5745), (0, None));
    }

    #[test]
    fn neighbours_count_the_same_from_either_reader() {
        // The list above, as NetworkManager's properties give it.
        let aps = [
            (5745, 95, "B4:86:18:8C:25:FD"),
            (5745, 60, "AA:BB:CC:DD:EE:01"),
            (5745, 72, "AA:BB:CC:DD:EF:02"),
            (2437, 100, "B4:86:18:8C:25:FA"),
        ];
        let seen = |own| neighbours(aps.iter().copied(), own, 5745);
        assert_eq!(seen(Some("b4:86:18:8c:25:fe")), (2, Some(72)));
        assert_eq!(seen(None), (3, Some(95)));
        assert_eq!(neighbours(std::iter::empty(), None, 5745), (0, None));
        // An address that is not one leaves nothing out.
        assert_eq!(seen(Some("b4:86")), (3, Some(95)));
    }

    #[test]
    fn a_retry_counter_the_driver_does_not_keep_is_no_figure() {
        let at = |packets, retries, failed| StationInfo {
            tx_packets: Some(packets),
            tx_retries: Some(retries),
            tx_failed: Some(failed),
            ..StationInfo::default()
        };
        assert_eq!(
            station_window(&at(10_000, 100, 2), &at(12_000, 300, 6)),
            (Some(10.0), Some(0.2))
        );
        // iwlwifi: still zero after 1.9 million frames.
        assert_eq!(
            station_window(&at(1_891_000, 0, 1), &at(1_893_000, 0, 3)),
            (None, Some(0.1))
        );
        // Nothing sent, or the counters restarted: no window.
        assert_eq!(station_window(&at(5, 1, 0), &at(5, 1, 0)), (None, None));
        assert_eq!(
            station_window(&at(9_000, 1, 0), &at(10, 0, 0)),
            (None, None)
        );
    }

    #[test]
    fn the_air_report_lands_on_the_link_and_windows_counters_stand() {
        let air = AirReport {
            ap_load_pct: Some(37.6),
            ap_stations: Some(10),
            co_channel_aps: Some(2),
            co_channel_best_pct: Some(72),
            station: None,
        };
        let mut link = Link::of_kind("wifi");
        apply_air(&mut link, &air, (Some(4.0), Some(0.1)));
        assert_eq!((link.ap_load_pct, link.ap_stations), (Some(37.6), Some(10)));
        assert_eq!(
            (link.co_channel_aps, link.co_channel_best_pct),
            (Some(2), Some(72))
        );
        assert_eq!(
            (link.retry_pct, link.ack_failure_pct),
            (Some(4.0), Some(0.1))
        );
        let mut windows = Link::of_kind("wifi");
        windows.retry_pct = Some(9.0);
        apply_air(&mut windows, &air, (Some(4.0), Some(0.1)));
        assert_eq!(windows.retry_pct, Some(9.0));
    }

    #[test]
    fn parses_the_reference_iw_link_fixture() {
        let l = parse_iw_link(IW_LINK).unwrap();
        assert_eq!(l.bssid.as_deref(), Some("02:00:00:19:d6:20"));
        assert_eq!(
            l.freq_mhz,
            Some(5180),
            "the float quirk `5180.0` reads as 5180"
        );
        assert_eq!(l.rssi_dbm, Some(-64));
        assert_eq!(l.rx_mbps, Some(309.7));
        assert_eq!(l.tx_mbps, Some(458.8));
        assert_eq!(l.width_mhz, Some(40));
        assert_eq!(l.phy.as_deref(), Some("ax"));
        assert_eq!(band_of(5180), "5 GHz");
        assert_eq!(freq_to_channel(5180), Some(36));
        let link = link_of(Some(&l));
        assert_eq!(link.kind, "wifi");
        assert_eq!(link.rssi_dbm, Some(-64));
        assert_eq!(link.noise_dbm, None, "iw does not report a noise floor");
        assert_eq!(
            link.retry_pct, None,
            "`iw link` has no counters; Linux's retries come from the station dump"
        );
        assert_eq!(link.ack_failure_pct, None);
        assert_eq!(link.fcs_error_pct, None);
        assert_eq!(link.tx_rate_mbps, Some(459));
        // The SSID in the fixture never reaches the wire object.
        let json = serde_json::to_string(&link).unwrap();
        assert!(!json.contains("ssid"), "{json}");
        assert!(!json.contains("02:00:00"), "no BSSID on the wire: {json}");
    }

    #[test]
    fn the_ssid_is_read_in_memory_and_neither_name_nor_bssid_serialised() {
        // The network's name is read for this computer's own surfaces, and
        // decides nothing else: the same reading under another name differs
        // only in it.
        let renamed = IW_LINK.replace("HomeNet-5G", "Another-Name");
        let (a, b) = (
            parse_iw_link(IW_LINK).unwrap(),
            parse_iw_link(&renamed).unwrap(),
        );
        assert_eq!(a.ssid.as_deref(), Some("HomeNet-5G"));
        assert_eq!(b.ssid.as_deref(), Some("Another-Name"));
        assert_eq!(
            LinkInfo {
                ssid: None,
                ..a.clone()
            },
            LinkInfo { ssid: None, ..b }
        );
        // The BSSID exists in memory for change detection only, and neither
        // reaches the wire object.
        assert!(a.bssid.is_some());
        let wire = serde_json::to_value(link_of(Some(&a))).unwrap();
        assert!(wire.get("bssid").is_none());
        assert!(wire.get("ssid").is_none());
        let text = wire.to_string();
        assert!(
            !text.contains("HomeNet") && !text.contains("02:00:00"),
            "{text}"
        );
    }

    #[test]
    fn iws_escaped_ssid_is_its_text_again_cleaned() {
        let raw = IW_LINK.replace("HomeNet-5G", r"Caf\xc3\xa9\x0aline");
        let l = parse_iw_link(&raw).unwrap();
        assert_eq!(l.ssid.as_deref(), Some("Caf\u{e9}\u{FFFD}line"));
        // A hidden network prints an empty name.
        let hidden = IW_LINK.replace("HomeNet-5G", "");
        assert_eq!(parse_iw_link(&hidden).unwrap().ssid, None);
    }

    #[test]
    fn not_connected_and_garbage_are_none() {
        assert_eq!(parse_iw_link("Not connected.\n"), None);
        assert_eq!(parse_iw_link(""), None);
        assert_eq!(parse_iw_link("some unrelated text\n"), None);
    }

    #[test]
    fn station_dump_counters() {
        let raw = "Station b4:a2:5c:19:d6:20 (on wlo1)\n\tinactive time:\t20 ms\n\trx packets:\t50083937\n\ttx packets:\t4490767\n\ttx retries:\t123456\n\ttx failed:\t78\n\tbeacon loss:\t0\n\trx drop misc:\t12\n\tsignal avg:\t-63 dBm\n";
        let s = parse_iw_station(raw);
        assert_eq!(s.tx_retries, Some(123456));
        assert_eq!(s.tx_failed, Some(78));
        assert_eq!(s.beacon_loss, Some(0));
        assert_eq!(s.rx_drop_misc, Some(12));
        assert_eq!(s.tx_packets, Some(4490767));
        assert_eq!(s.rx_packets, Some(50083937));
        assert_eq!(s.signal_avg_dbm, Some(-63));
        assert_eq!(s.inactive_ms, Some(20));
        assert_eq!(parse_iw_station(""), StationInfo::default());
    }

    #[test]
    fn a_window_of_frame_counters_becomes_percentages_or_nothing() {
        let first = FrameCounters {
            transmitted: 1_000_000,
            retries: 40_000,
            ack_failures: 3_000,
            fcs_errors: 1_000,
        };
        // A minute later: 10,000 frames, 1,200 retries, 300 ACK failures,
        // 50 FCS errors.
        let second = FrameCounters {
            transmitted: 1_010_000,
            retries: 41_200,
            ack_failures: 3_300,
            fcs_errors: 1_050,
        };
        let q = second.window(&first).expect("a window");
        assert_eq!(q.retry_pct, 12.0);
        assert_eq!(q.ack_failure_pct, 3.0);
        assert_eq!(q.fcs_error_pct, 0.5);

        // A counter that went backwards is a reset: no window, not a
        // negative and not a huge number.
        let reset = FrameCounters {
            transmitted: 500,
            retries: 10,
            ..FrameCounters::default()
        };
        assert_eq!(reset.window(&first), None, "the adapter reset its counters");
        // The radio transmitted nothing this minute: no denominator, so
        // nothing to say — never a division by zero.
        assert_eq!(second.window(&second), None, "no frames, no percentage");
        // Retries above the frame count are possible per frame; the clamp
        // is the guard against a wrap, not a claim about the physics.
        let heavy = FrameCounters {
            transmitted: 1_010_000,
            retries: 40_000 + 20_000,
            ..second
        };
        assert_eq!(heavy.window(&first).unwrap().retry_pct, 100.0);
    }

    /// A platform reader that keeps the previous counters, as the Windows
    /// one does: two readings make a window, a reset makes nothing.
    struct CountingSource {
        previous: std::cell::Cell<Option<FrameCounters>>,
    }

    impl CountingSource {
        fn new() -> CountingSource {
            CountingSource {
                previous: std::cell::Cell::new(None),
            }
        }
        /// One reading, as `win_wlan::wifi_link` composes it.
        fn read(&self, now: FrameCounters) -> LinkInfo {
            let quality = self.previous.get().and_then(|prev| now.window(&prev));
            self.previous.set(Some(now));
            LinkInfo {
                rssi_dbm: Some(-61),
                tx_mbps: Some(144.0),
                rx_mbps: Some(144.0),
                quality,
                source: "wlan-realtime",
                ..LinkInfo::default()
            }
        }
    }

    #[test]
    fn the_first_reading_has_no_window_and_the_second_publishes_the_minute() {
        let src = CountingSource::new();
        let first = src.read(FrameCounters {
            transmitted: 1_000_000,
            retries: 40_000,
            ack_failures: 3_000,
            fcs_errors: 1_000,
        });
        assert_eq!(
            first.quality, None,
            "nothing to compare the first reading with"
        );
        assert_eq!(
            link_of(Some(&first)).retry_pct,
            None,
            "and nothing on the wire"
        );

        let second = src.read(FrameCounters {
            transmitted: 1_010_000,
            retries: 41_200,
            ack_failures: 3_300,
            fcs_errors: 1_050,
        });
        let link = link_of(Some(&second));
        assert_eq!(link.retry_pct, Some(12.0));
        assert_eq!(link.ack_failure_pct, Some(3.0));
        assert_eq!(link.fcs_error_pct, Some(0.5));
        assert_eq!(
            link.rx_rate_mbps,
            Some(144),
            "Windows reports both directions"
        );

        // The adapter resets: that minute publishes nothing at all.
        let after_reset = src.read(FrameCounters {
            transmitted: 900,
            retries: 10,
            ..FrameCounters::default()
        });
        assert_eq!(after_reset.quality, None);
        let link = link_of(Some(&after_reset));
        assert_eq!(link.retry_pct, None, "a reset minute is absent, not zero");
        assert_eq!(link.ack_failure_pct, None);
        assert_eq!(link.fcs_error_pct, None);

        // The next minute recovers, measured from the reset reading.
        let recovered = src.read(FrameCounters {
            transmitted: 1_900,
            retries: 110,
            ..FrameCounters::default()
        });
        assert_eq!(recovered.quality.unwrap().retry_pct, 10.0);

        // A minute with no frames transmitted: no denominator, no figure.
        let idle = src.read(FrameCounters {
            transmitted: 1_900,
            retries: 110,
            ..FrameCounters::default()
        });
        assert_eq!(
            idle.quality, None,
            "no frames, no percentage, never a divide by zero"
        );
    }

    #[test]
    fn a_platform_without_counters_sends_none_of_the_three() {
        // The Linux `iw` reader and the macOS CoreWLAN reader both leave
        // `quality` unset, so the fields never reach the wire there.
        let l = parse_iw_link(IW_LINK).unwrap();
        assert_eq!(l.quality, None);
        let link = link_of(Some(&l));
        let json = serde_json::to_string(&link).unwrap();
        for field in ["retry_pct", "ack_failure_pct", "fcs_error_pct"] {
            assert!(!json.contains(field), "{field} must be absent: {json}");
        }
    }

    #[test]
    fn channels_bands_and_quality_mapping() {
        assert_eq!(freq_to_channel(2412), Some(1));
        assert_eq!(freq_to_channel(2484), Some(14));
        assert_eq!(freq_to_channel(5745), Some(149));
        assert_eq!(freq_to_channel(5955), Some(1));
        assert_eq!(freq_to_channel(4000), None);
        assert_eq!(channel_to_freq(1), Some(2412));
        assert_eq!(channel_to_freq(14), Some(2484));
        assert_eq!(channel_to_freq(36), Some(5180));
        assert_eq!(channel_to_freq(0), None);
        assert_eq!(band_of(2437), "2.4 GHz");
        assert_eq!(band_of(5955), "6 GHz");
        assert_eq!(signal_quality_to_dbm(0), -100);
        assert_eq!(signal_quality_to_dbm(100), -50);
        assert_eq!(signal_quality_to_dbm(72), -64);
        assert_eq!(
            signal_quality_to_dbm(250),
            -50,
            "clamped, never above the top"
        );
        assert_eq!(first_number("freq: 5180.0"), Some(5180.0));
        assert_eq!(first_number("signal: -64 dBm"), Some(-64.0));
        assert_eq!(first_number("no digits"), None);
        assert_eq!(first_number("rx bitrate: 309.7 MBit/s"), Some(309.7));
    }
}
