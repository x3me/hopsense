//! Wi-Fi link state on macOS, through CoreWLAN.
//!
//! Empirical check 1 (answered on macOS 26.4.1, Apple silicon, recorded in
//! the platform-surface doc) settled what a plain command-line tool may
//! read with `CLLocationManager().authorizationStatus == .notDetermined`
//! and no prompt: `rssiValue`, `noiseMeasurement`, `transmitRate`,
//! `activePHYMode` and `wlanChannel` (number, band, width) all answer;
//! `ssid()`, `bssid()` and `countryCode()` return nil because they are
//! location-gated.
//!
//! **This module never calls the gated selectors.** Not because they fail
//! today, but because the network's name and the access point's address
//! are exactly what the product promises never to collect; a test greps
//! this file to keep that true. The BSSID's one internal use elsewhere —
//! spotting a reassociation — is served on macOS by CoreWLAN's own
//! announcement that the BSSID changed (`bssidDidChange`, a delegate
//! callback that carries only the interface's name), counted in
//! [`LinkInfo::ap_changes`] (2026-10-05),
//! and by a channel or band change and a gap in the snapshot as before.
//!
//! Bindings: `objc2-core-wlan` covers `CWWiFiClient`, `CWInterface` and
//! `CWChannel`, so no Objective-C shim is needed. Every read is optional:
//! a missing framework, a powered-off radio or a zero sentinel leaves that
//! one field `None` and the others still report.

use crate::wifi::LinkInfo;

/// Where the readings come from. The real implementation talks to
/// CoreWLAN; tests use recorded values from the Mac.
pub trait WifiSource {
    /// `true` when there is a Wi-Fi interface at all.
    fn available(&self) -> bool;
    /// dBm, or `None` when the radio is off or the value is the zero
    /// sentinel CoreWLAN uses for "no measurement".
    fn rssi_dbm(&self) -> Option<i32>;
    fn noise_dbm(&self) -> Option<i32>;
    /// Mbps; `transmitRate` is the negotiated transmit rate. There is no
    /// receive rate in CoreWLAN, so `rx` stays unknown.
    fn tx_rate_mbps(&self) -> Option<f64>;
    /// `CWPHYMode` raw value.
    fn phy_mode(&self) -> Option<i64>;
    /// `(channel number, CWChannelBand raw, CWChannelWidth raw)`.
    fn channel(&self) -> Option<(i64, i64, i64)>;
    /// How many times the system has announced that the access point
    /// changed, or `None` when nobody is listening.
    fn ap_changes(&self) -> Option<u64> {
        None
    }
}

/// `CWPHYMode` → the same strings the Windows reader produces.
pub fn phy_name(mode: i64) -> Option<&'static str> {
    Some(match mode {
        1 => "a",
        2 => "b",
        3 => "g",
        4 => "n",
        5 => "ac",
        6 => "ax",
        // `kCWPHYMode11be` is not in every SDK yet; 7 is its value where it
        // exists, and an unknown mode is unknown, never guessed.
        7 => "be",
        _ => return None,
    })
}

/// `CWChannelWidth` → MHz.
pub fn width_mhz(width: i64) -> Option<u32> {
    Some(match width {
        1 => 20,
        2 => 40,
        3 => 80,
        4 => 160,
        _ => return None,
    })
}

/// `(channel number, CWChannelBand)` → centre frequency in MHz, the
/// inverse of the reference's `_freq_to_channel`. Band 1 is 2.4 GHz,
/// 2 is 5 GHz, 3 is 6 GHz; an unknown band cannot be mapped.
pub fn band_mhz(channel: i64, band: i64) -> Option<u32> {
    let ch = u32::try_from(channel).ok()?;
    match band {
        1 => match ch {
            14 => Some(2484),
            1..=13 => Some(2407 + 5 * ch),
            _ => None,
        },
        2 => (1..=196).contains(&ch).then_some(5000 + 5 * ch),
        3 => (1..=233).contains(&ch).then_some(5950 + 5 * ch),
        _ => None,
    }
}

/// The link as the wire carries it, from whatever the source could read.
/// `None` when there is no Wi-Fi interface or nothing at all answered.
pub fn read(source: &dyn WifiSource) -> Option<LinkInfo> {
    if !source.available() {
        return None;
    }
    let rssi = source.rssi_dbm();
    let noise = source.noise_dbm();
    let tx = source.tx_rate_mbps().filter(|r| *r > 0.0);
    let phy = source.phy_mode().and_then(phy_name).map(String::from);
    let (band, width) = match source.channel() {
        Some((ch, band, width)) => (band_mhz(ch, band), width_mhz(width)),
        None => (None, None),
    };
    if rssi.is_none() && noise.is_none() && tx.is_none() && phy.is_none() && band.is_none() {
        return None;
    }
    Some(LinkInfo {
        // Never read: location-gated, and the product does not collect it.
        bssid: None,
        ssid: None,
        ap_changes: source.ap_changes(),
        rssi_dbm: rssi,
        noise_dbm: noise,
        freq_mhz: band,
        width_mhz: width,
        tx_mbps: tx,
        // CoreWLAN has no receive rate.
        rx_mbps: None,
        phy,
        // macOS has no Wi-Fi frame counters at all (surface doc row 9);
        // the noise floor above is what it offers instead.
        quality: None,
        source: "corewlan",
    })
}

/// CoreWLAN's announcements that the access point changed, counted
/// (2026-10-05). The delegate is told
/// *that* the BSSID changed and is given the interface's name, nothing else,
/// so the count is everything this learns; the address itself stays behind
/// the Location permission the agent never asks for. Delivery to a process
/// without that permission was observed on a Mac Studio before this was
/// relied on.
#[cfg(target_os = "macos")]
mod ap_watch {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol};
    use objc2::{AllocAnyThread, define_class, msg_send};
    use objc2_core_wlan::{CWEventDelegate, CWEventType, CWWiFiClient};
    use objc2_foundation::NSString;

    static ANNOUNCED: AtomicU64 = AtomicU64::new(0);
    static WATCHING: OnceLock<bool> = OnceLock::new();

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "HopSenseAccessPointWatch"]
        struct AccessPointWatch;

        unsafe impl NSObjectProtocol for AccessPointWatch {}

        unsafe impl CWEventDelegate for AccessPointWatch {
            #[unsafe(method(bssidDidChangeForWiFiInterfaceWithName:))]
            fn access_point_changed(&self, _interface: &NSString) {
                ANNOUNCED.fetch_add(1, Ordering::Relaxed);
            }
        }
    );

    impl AccessPointWatch {
        fn new() -> Retained<Self> {
            let this = Self::alloc().set_ivars(());
            // SAFETY: NSObject's designated initialiser.
            unsafe { msg_send![super(this), init] }
        }
    }

    /// The announcements so far, or `None` when CoreWLAN refused the
    /// subscription. The first call subscribes.
    pub fn announced() -> Option<u64> {
        WATCHING
            .get_or_init(subscribe)
            .then(|| ANNOUNCED.load(Ordering::Relaxed))
    }

    fn subscribe() -> bool {
        // SAFETY: the shared client is the process's one instance; the
        // delegate implements the protocol it is set for; the event type is
        // one of CoreWLAN's own constants.
        unsafe {
            let client = CWWiFiClient::sharedWiFiClient();
            let watch = AccessPointWatch::new();
            let delegate: &AnyObject = &watch;
            client.setDelegate(Some(delegate));
            match client.startMonitoringEventWithType_error(CWEventType::BSSIDDidChange) {
                Ok(()) => {
                    // The delegate property is weak: both live as long as
                    // the process does.
                    std::mem::forget(watch);
                    std::mem::forget(client);
                    true
                }
                Err(e) => {
                    client.setDelegate(None);
                    log::warn!("corewlan: no access point announcements: {e}");
                    false
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod corewlan {
    use objc2_core_wlan::{CWChannelBand, CWChannelWidth, CWInterface, CWWiFiClient};

    use super::WifiSource;

    pub struct CoreWlan {
        interface: Option<objc2::rc::Retained<CWInterface>>,
    }

    impl CoreWlan {
        /// The default Wi-Fi interface, or a source that answers `None` to
        /// everything when there is none.
        pub fn open() -> CoreWlan {
            // SAFETY: `sharedWiFiClient` and `interface` take no arguments
            // and return an autoreleased object or nil; both are read-only.
            let interface = unsafe { CWWiFiClient::sharedWiFiClient().interface() };
            CoreWlan { interface }
        }
    }

    impl WifiSource for CoreWlan {
        fn available(&self) -> bool {
            // SAFETY: `powerOn` is a read-only accessor.
            self.interface
                .as_ref()
                .is_some_and(|i| unsafe { i.powerOn() })
        }
        fn rssi_dbm(&self) -> Option<i32> {
            let i = self.interface.as_ref()?;
            // SAFETY: read-only accessor. Zero is CoreWLAN's "no value".
            let v = unsafe { i.rssiValue() };
            (v != 0).then_some(v as i32)
        }
        fn noise_dbm(&self) -> Option<i32> {
            let i = self.interface.as_ref()?;
            // SAFETY: read-only accessor.
            let v = unsafe { i.noiseMeasurement() };
            (v != 0).then_some(v as i32)
        }
        fn tx_rate_mbps(&self) -> Option<f64> {
            let i = self.interface.as_ref()?;
            // SAFETY: read-only accessor.
            let v = unsafe { i.transmitRate() };
            (v > 0.0).then_some(v)
        }
        fn phy_mode(&self) -> Option<i64> {
            let i = self.interface.as_ref()?;
            // SAFETY: read-only accessor.
            let v = unsafe { i.activePHYMode() };
            (v.0 != 0).then_some(v.0 as i64)
        }
        fn channel(&self) -> Option<(i64, i64, i64)> {
            let i = self.interface.as_ref()?;
            // SAFETY: read-only accessors; `wlanChannel` may be nil.
            unsafe {
                let ch = i.wlanChannel()?;
                let number = ch.channelNumber() as i64;
                let band = ch.channelBand();
                let width = ch.channelWidth();
                if number == 0 || band == CWChannelBand::BandUnknown {
                    return None;
                }
                let width = if width == CWChannelWidth::WidthUnknown {
                    0
                } else {
                    width.0 as i64
                };
                Some((number, band.0 as i64, width))
            }
        }
        fn ap_changes(&self) -> Option<u64> {
            // Only while there is an interface to have changed on.
            self.interface.as_ref()?;
            super::ap_watch::announced()
        }
    }
}

/// The platform entry point: read the link now.
///
/// In a pool of its own. Each accessor makes CoreWLAN autorelease what it
/// creates (a request and an XPC proxy per property, and the reply's
/// containers), and a thread Rust starts drains its implicit pool only when
/// it exits. The measurement loop's thread never does, so every read since
/// the first Mac build stayed in memory: about 1.8 KB a read, 159 MB of an
/// agent's 175 MB live heap after 2 days 7 hours (a heap census of the
/// running agent, 2026-12-13).
#[cfg(target_os = "macos")]
pub fn wifi_link() -> Option<LinkInfo> {
    drained(|| read(&corewlan::CoreWlan::open()))
}

/// Runs `f` in an autorelease pool drained as it returns. Every
/// Objective-C call made on a thread that lives on (the loop, a worker)
/// goes through here; the main thread's run loop drains its own pool after
/// each event, so the tray's calls need none.
#[cfg(target_os = "macos")]
pub(crate) fn drained<T>(f: impl FnOnce() -> T) -> T {
    objc2::rc::autoreleasepool(|_| f())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exactly what a Mac Studio reported in empirical check 1.
    struct MacStudio;

    impl WifiSource for MacStudio {
        fn available(&self) -> bool {
            true
        }
        fn rssi_dbm(&self) -> Option<i32> {
            Some(-54)
        }
        fn noise_dbm(&self) -> Option<i32> {
            Some(-95)
        }
        fn tx_rate_mbps(&self) -> Option<f64> {
            Some(600.0)
        }
        fn phy_mode(&self) -> Option<i64> {
            Some(6)
        }
        fn channel(&self) -> Option<(i64, i64, i64)> {
            Some((149, 2, 3))
        }
    }

    /// A radio that is on but says nothing useful (every zero sentinel).
    struct Silent;

    impl WifiSource for Silent {
        fn available(&self) -> bool {
            true
        }
        fn rssi_dbm(&self) -> Option<i32> {
            None
        }
        fn noise_dbm(&self) -> Option<i32> {
            None
        }
        fn tx_rate_mbps(&self) -> Option<f64> {
            None
        }
        fn phy_mode(&self) -> Option<i64> {
            None
        }
        fn channel(&self) -> Option<(i64, i64, i64)> {
            None
        }
    }

    struct NoInterface;

    impl WifiSource for NoInterface {
        fn available(&self) -> bool {
            false
        }
        fn rssi_dbm(&self) -> Option<i32> {
            Some(-54)
        }
        fn noise_dbm(&self) -> Option<i32> {
            None
        }
        fn tx_rate_mbps(&self) -> Option<f64> {
            None
        }
        fn phy_mode(&self) -> Option<i64> {
            None
        }
        fn channel(&self) -> Option<(i64, i64, i64)> {
            None
        }
    }

    #[test]
    fn the_mac_studio_reading_becomes_the_link_the_wire_carries() {
        let l = read(&MacStudio).expect("a reading");
        assert_eq!(l.rssi_dbm, Some(-54));
        assert_eq!(l.noise_dbm, Some(-95), "SNR is 41 dB on this link");
        assert_eq!(l.tx_mbps, Some(600.0));
        assert_eq!(
            l.rx_mbps, None,
            "CoreWLAN has no receive rate; unknown, not zero"
        );
        assert_eq!(l.phy.as_deref(), Some("ax"), "PHY mode 6");
        assert_eq!(l.freq_mhz, Some(5745), "channel 149 in the 5 GHz band");
        assert_eq!(l.width_mhz, Some(80));
        assert_eq!(l.bssid, None, "never read");
        assert_eq!(l.source, "corewlan");
    }

    #[test]
    fn the_announcement_count_rides_in_memory_and_never_on_the_wire() {
        // A Mac Studio after its Wi-Fi went off and on (2026-10-05): two
        // announcements, gone and back.
        struct Announced;
        impl WifiSource for Announced {
            fn available(&self) -> bool {
                true
            }
            fn rssi_dbm(&self) -> Option<i32> {
                Some(-48)
            }
            fn noise_dbm(&self) -> Option<i32> {
                None
            }
            fn tx_rate_mbps(&self) -> Option<f64> {
                None
            }
            fn phy_mode(&self) -> Option<i64> {
                None
            }
            fn channel(&self) -> Option<(i64, i64, i64)> {
                Some((149, 2, 3))
            }
            fn ap_changes(&self) -> Option<u64> {
                Some(2)
            }
        }
        let l = read(&Announced).unwrap();
        assert_eq!(l.ap_changes, Some(2));
        assert_eq!(
            read(&MacStudio).unwrap().ap_changes,
            None,
            "nobody listening"
        );
        let wire = serde_json::to_string(&crate::wifi::link_of(Some(&l))).unwrap();
        assert!(
            !wire.contains("ap_changes") && !wire.contains("bssid"),
            "{wire}"
        );
    }

    #[test]
    fn a_partial_reading_reports_what_it_has_and_nothing_more() {
        // Only the channel answers: band and width are known, the rest is
        // not, and no number is invented for them.
        struct ChannelOnly;
        impl WifiSource for ChannelOnly {
            fn available(&self) -> bool {
                true
            }
            fn rssi_dbm(&self) -> Option<i32> {
                None
            }
            fn noise_dbm(&self) -> Option<i32> {
                None
            }
            fn tx_rate_mbps(&self) -> Option<f64> {
                None
            }
            fn phy_mode(&self) -> Option<i64> {
                None
            }
            fn channel(&self) -> Option<(i64, i64, i64)> {
                Some((6, 1, 2))
            }
        }
        let l = read(&ChannelOnly).unwrap();
        assert_eq!(l.freq_mhz, Some(2437));
        assert_eq!(l.width_mhz, Some(40));
        assert_eq!(l.rssi_dbm, None);
        assert_eq!(l.tx_mbps, None);
        assert_eq!(l.phy, None);
        // Nothing at all, and no interface at all, are both no link.
        assert!(read(&Silent).is_none(), "a silent radio reports no link");
        assert!(read(&NoInterface).is_none(), "no interface, no link");
    }

    #[test]
    fn enum_mappings_match_the_sdk_and_refuse_what_they_do_not_know() {
        for (mode, name) in [
            (1, "a"),
            (2, "b"),
            (3, "g"),
            (4, "n"),
            (5, "ac"),
            (6, "ax"),
            (7, "be"),
        ] {
            assert_eq!(phy_name(mode), Some(name));
        }
        assert_eq!(phy_name(0), None, "kCWPHYModeNone");
        assert_eq!(phy_name(99), None);
        assert_eq!(width_mhz(1), Some(20));
        assert_eq!(width_mhz(2), Some(40));
        assert_eq!(width_mhz(3), Some(80));
        assert_eq!(width_mhz(4), Some(160));
        assert_eq!(width_mhz(0), None, "kCWChannelWidthUnknown");
        // 2.4 GHz, 5 GHz and 6 GHz, against the reference's mapping.
        assert_eq!(band_mhz(1, 1), Some(2412));
        assert_eq!(band_mhz(6, 1), Some(2437));
        assert_eq!(band_mhz(14, 1), Some(2484));
        assert_eq!(band_mhz(15, 1), None, "no channel 15 in 2.4 GHz");
        assert_eq!(band_mhz(36, 2), Some(5180));
        assert_eq!(band_mhz(149, 2), Some(5745));
        assert_eq!(band_mhz(1, 3), Some(5955));
        assert_eq!(band_mhz(233, 3), Some(7115));
        assert_eq!(band_mhz(149, 0), None, "kCWChannelBandUnknown");
        assert_eq!(band_mhz(-1, 2), None);
        // Round-trips through the reference's own channel mapping.
        for (ch, band) in [(1, 1), (6, 1), (36, 2), (149, 2)] {
            let mhz = band_mhz(ch, band).unwrap();
            assert_eq!(crate::wifi::freq_to_channel(mhz), Some(ch as u32));
        }
    }

    /// The product promises it never collects the network's name or the
    /// access point's address. On macOS those selectors would answer nil
    /// today anyway; this asserts we do not even ask.
    #[test]
    fn this_module_never_names_the_gated_selectors() {
        // Code lines only: the module's own documentation explains which
        // selectors are gated, and must be allowed to name them.
        let src = include_str!("macos_wifi.rs");
        let code: String = src
            .split("mod tests {")
            .next()
            .unwrap()
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                !t.starts_with("//") && !t.starts_with("/*") && !t.starts_with('*')
            })
            .collect::<Vec<_>>()
            .join("\n");
        for selector in ["ssid(", "bssid(", "countryCode(", "hardwareAddress("] {
            assert!(
                !code.contains(selector),
                "{selector} must never be called: it is location-gated and we do not want it"
            );
        }
        assert!(code.contains("rssiValue"), "the ungated reads are here");
        assert!(code.contains("noiseMeasurement"));
        assert!(code.contains("wlanChannel"));
    }

    /// The leak's shape and its cure, without Wi-Fi: on a thread that lives
    /// on, an object autoreleased outside a pool is still alive afterwards
    /// (only the thread's exit would free it), and one autoreleased inside
    /// `drained` is freed by the time `drained` returns.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_object_autoreleased_on_a_worker_is_freed_by_drained_and_only_by_it() {
        use objc2::rc::Retained;
        use objc2::runtime::NSObject;
        use objc2::{AllocAnyThread, define_class, msg_send};
        use std::sync::atomic::{AtomicUsize, Ordering};

        static FREED: AtomicUsize = AtomicUsize::new(0);
        struct Counted;
        impl Drop for Counted {
            fn drop(&mut self) {
                FREED.fetch_add(1, Ordering::SeqCst);
            }
        }
        define_class!(
            #[unsafe(super(NSObject))]
            #[name = "HopSenseDrainProbe"]
            #[ivars = Counted]
            struct DrainProbe;
        );
        fn made() -> Retained<DrainProbe> {
            let this = DrainProbe::alloc().set_ivars(Counted);
            // SAFETY: NSObject's designated initialiser.
            unsafe { msg_send![super(this), init] }
        }

        let (outside, inside) = std::thread::spawn(|| {
            let base = FREED.load(Ordering::SeqCst);
            let _ = Retained::autorelease_ptr(made());
            let outside = FREED.load(Ordering::SeqCst) - base;
            drained(|| {
                let _ = Retained::autorelease_ptr(made());
            });
            (outside, FREED.load(Ordering::SeqCst) - base - outside)
        })
        .join()
        .unwrap();
        assert_eq!(
            outside, 0,
            "outside a pool nothing is freed while the thread lives"
        );
        assert_eq!(inside, 1, "drained frees what was autoreleased inside it");
    }

    /// What the agent's own loop does, on real Wi-Fi: 2,000 reads on a
    /// thread that outlives them leave the heap where it was. Before the
    /// pool they left about 1.8 KB each. Needs a Wi-Fi interface, so it is
    /// run by hand:
    /// `cargo test -p hopsense-core wifi_reads_leave -- --ignored --nocapture`
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "needs a Wi-Fi interface; run by hand on a Mac"]
    fn wifi_reads_leave_the_heap_where_it_was() {
        #[repr(C)]
        #[derive(Default)]
        struct MallocStatistics {
            blocks_in_use: u32,
            size_in_use: usize,
            max_size_in_use: usize,
            size_allocated: usize,
        }
        unsafe extern "C" {
            fn malloc_zone_statistics(zone: *mut std::ffi::c_void, stats: *mut MallocStatistics);
        }
        fn in_use() -> i64 {
            let mut s = MallocStatistics::default();
            // SAFETY: a null zone asks for every zone's sum; `s` is ours.
            unsafe { malloc_zone_statistics(std::ptr::null_mut(), &mut s) };
            s.size_in_use as i64
        }
        let (read, grown) = std::thread::spawn(|| {
            let read = wifi_link().is_some();
            let before = in_use();
            for _ in 0..2_000 {
                let _ = wifi_link();
            }
            (read, in_use() - before)
        })
        .join()
        .unwrap();
        assert!(read, "no Wi-Fi link to read on this machine");
        println!("2,000 reads left {grown} bytes in use");
        assert!(grown < 256 * 1024, "{grown} bytes stayed after 2,000 reads");
    }
}
