//! Windows Wi-Fi link details without a location permission.
//!
//! Primary source: `wlan_intf_opcode_realtime_connection_quality`, which
//! Microsoft documents as omitting location-sensitive information and
//! therefore needing no location access: true dBm RSSI, centre frequency,
//! bandwidth, PHY, rates. It is not in the `windows` 0.61 bindings yet, so
//! the opcode value and the two structs are declared here from the SDK's
//! `wlanapi.h`, and the call is probed at runtime: a build without it
//! answers with an error or a short buffer, and the reader falls back to
//! the classic ungated opcodes (`channel_number`, `current_connection`'s
//! percentage signal quality on the builds where it is still ungated).
//!
//! Never queried for its own sake: anything that returns the SSID or
//! BSSID. The connection attributes struct carries both. The BSSID is read
//! from it (2026-10-05): on the builds where the struct is ungated, it is
//! the one signal that a move between access points of the same network
//! happened, so it is kept in `LinkInfo::bssid`, in memory, for the link
//! watch to compare, exactly as the Linux reader keeps `iw`'s. It is never
//! stored or sent. The SSID is read from it too since 2026-12-25, cleaned,
//! for this computer's own surfaces only (design/wifi-names.md): never
//! stored or sent. The realtime opcode, the source on 24H2 and later, omits
//! both, and no call is made to get them there: Windows gives them only
//! with Location, which the agent never asks for.
//!
//! Not compiled on the Linux development machine except through the
//! windows-gnu cross build, which lints it and links its tests; built and
//! unit-tested (parsers only) on a real Windows by CI's windows-msvc job,
//! and run for real only on a Windows box: see `agent/TESTING-WINDOWS.md`.

use std::ffi::c_void;

use std::sync::Mutex;
use windows::Win32::Foundation::HANDLE;

use windows::Win32::NetworkManagement::WiFi::{
    DOT11_PHY_TYPE, WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST, WLAN_INTF_OPCODE,
    WLAN_STATISTICS, WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle,
    WlanQueryInterface, dot11_phy_type_eht, dot11_phy_type_erp, dot11_phy_type_he,
    dot11_phy_type_ht, dot11_phy_type_ofdm, dot11_phy_type_vht, wlan_intf_opcode_channel_number,
    wlan_intf_opcode_current_connection, wlan_intf_opcode_statistics,
};

use super::Route;
use crate::wifi::{FrameCounters, LinkInfo, channel_to_freq, signal_quality_to_dbm};

/// The previous frame counters, so a reading can be turned into the
/// minute's window. Cumulative totals never leave the machine.
static PREVIOUS: Mutex<Option<FrameCounters>> = Mutex::new(None);

/// `wlan_intf_opcode_realtime_connection_quality` in `wlanapi.h`: the entry
/// after `secondary_sta_synchronized_connections` (18) in the enumeration.
pub const OPCODE_REALTIME_CONNECTION_QUALITY: WLAN_INTF_OPCODE = WLAN_INTF_OPCODE(19);

/// `WLAN_RATE_SET` (wlanapi.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct WlanRateSet {
    pub rate_set_length: u32,
    pub rate_set: [u16; 126],
}

/// `WLAN_REALTIME_CONNECTION_QUALITY_LINK_INFO` (wlanapi.h).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RealtimeLinkInfo {
    pub link_id: u8,
    pub channel_center_frequency_mhz: u32,
    pub bandwidth: u32,
    pub rssi: i32,
    pub rate_set: WlanRateSet,
}

/// `WLAN_REALTIME_CONNECTION_QUALITY` (wlanapi.h), first link inline.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RealtimeConnectionQuality {
    pub phy_type: i32,
    pub link_quality: u32,
    pub rx_rate_kbps: u32,
    pub tx_rate_kbps: u32,
    pub is_mlo_connection: i32,
    pub num_links: u32,
    pub links: [RealtimeLinkInfo; 1],
}

pub fn phy_name(phy: DOT11_PHY_TYPE) -> Option<String> {
    let s = match phy {
        p if p == dot11_phy_type_eht => "be",
        p if p == dot11_phy_type_he => "ax",
        p if p == dot11_phy_type_vht => "ac",
        p if p == dot11_phy_type_ht => "n",
        p if p == dot11_phy_type_erp => "g",
        p if p == dot11_phy_type_ofdm => "a",
        _ => return None,
    };
    Some(s.into())
}

struct Wlan(HANDLE);

impl Drop for Wlan {
    fn drop(&mut self) {
        // SAFETY: the handle came from WlanOpenHandle and is closed once.
        unsafe {
            WlanCloseHandle(self.0, None);
        }
    }
}

fn open() -> Option<Wlan> {
    let mut negotiated = 0u32;
    let mut handle = HANDLE::default();
    // SAFETY: out-pointers to live locals.
    let rc = unsafe { WlanOpenHandle(2, None, &mut negotiated, &mut handle) };
    if rc != 0 {
        return None;
    }
    Some(Wlan(handle))
}

/// The WLAN interface whose GUID matches the route's interface id (the
/// GUID's `Debug` rendering, the same string `platform::win` produces).
fn interface_guid(wlan: &Wlan, route: &Route) -> Option<windows::core::GUID> {
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    // SAFETY: the list is allocated by the API and freed with WlanFreeMemory.
    unsafe {
        if WlanEnumInterfaces(wlan.0, None, &mut list) != 0 || list.is_null() {
            return None;
        }
        let l = &*list;
        let items =
            std::slice::from_raw_parts(l.InterfaceInfo.as_ptr(), l.dwNumberOfItems as usize);
        let found = items
            .iter()
            .find(|i| format!("{:?}", i.InterfaceGuid) == route.iface_id)
            .or_else(|| items.first())
            .map(|i| i.InterfaceGuid);
        WlanFreeMemory(list as *const c_void);
        found
    }
}

/// One `WlanQueryInterface` call, the answer copied out and freed. `None`
/// on any error code; the size is returned so a caller can check the shape.
fn query(wlan: &Wlan, guid: &windows::core::GUID, opcode: WLAN_INTF_OPCODE) -> Option<Vec<u8>> {
    let mut size = 0u32;
    let mut data: *mut c_void = std::ptr::null_mut();
    // SAFETY: out-pointers to live locals; the buffer is freed below.
    unsafe {
        let rc = WlanQueryInterface(wlan.0, guid, opcode, None, &mut size, &mut data, None);
        if rc != 0 || data.is_null() || size == 0 {
            return None;
        }
        let bytes = std::slice::from_raw_parts(data as *const u8, size as usize).to_vec();
        WlanFreeMemory(data as *const c_void);
        Some(bytes)
    }
}

/// `02:00:00:19:d6:20`, the way the Linux reader keeps `iw`'s, so the link
/// watch compares like with like. All zeros is no access point at all.
pub fn bssid_text(mac: &[u8; 6]) -> Option<String> {
    if mac.iter().all(|b| *b == 0) {
        return None;
    }
    Some(
        mac.iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":"),
    )
}

/// Decode a realtime-quality answer, if it is at least as large as the
/// struct we know: a shorter buffer means a different build's shape and is
/// not read.
pub fn decode_realtime(bytes: &[u8]) -> Option<LinkInfo> {
    if bytes.len() < std::mem::size_of::<RealtimeConnectionQuality>() {
        return None;
    }
    // SAFETY: length checked; the struct is plain data with no invariants.
    let q: RealtimeConnectionQuality =
        unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const RealtimeConnectionQuality) };
    if q.num_links == 0 {
        return None;
    }
    let link = q.links[0];
    Some(LinkInfo {
        bssid: None,
        ssid: None,
        ap_changes: None,
        rssi_dbm: Some(link.rssi),
        // Windows has no noise floor in the ungated surface; it has the
        // 802.11 retry counters instead.
        noise_dbm: None,
        freq_mhz: Some(link.channel_center_frequency_mhz).filter(|f| *f > 0),
        width_mhz: Some(link.bandwidth).filter(|w| *w > 0),
        tx_mbps: Some(q.tx_rate_kbps as f64 / 1000.0).filter(|r| *r > 0.0),
        // The realtime opcode reports both directions, unlike CoreWLAN.
        rx_mbps: Some(q.rx_rate_kbps as f64 / 1000.0).filter(|r| *r > 0.0),
        phy: phy_name(DOT11_PHY_TYPE(q.phy_type)),
        quality: None,
        source: "wlan-realtime",
    })
}

/// The classic path: percentage signal quality and rates from the
/// connection attributes (ungated on Windows 10, location-gated on 11
/// 24H2+, in which case this answers `None`), the channel from its own
/// ungated opcode. The BSSID is kept in memory for the link watch and the
/// SSID for this computer's own surfaces (the module's header).
pub fn decode_classic(conn: Option<&[u8]>, channel: Option<&[u8]>) -> Option<LinkInfo> {
    let mut info = LinkInfo {
        source: "wlan-classic",
        ..LinkInfo::default()
    };
    let mut any = false;
    if let Some(bytes) = conn {
        if bytes.len() >= std::mem::size_of::<WLAN_CONNECTION_ATTRIBUTES>() {
            // SAFETY: length checked; plain data.
            let c: WLAN_CONNECTION_ATTRIBUTES = unsafe {
                std::ptr::read_unaligned(bytes.as_ptr() as *const WLAN_CONNECTION_ATTRIBUTES)
            };
            let a = c.wlanAssociationAttributes;
            info.bssid = bssid_text(&a.dot11Bssid);
            let ssid = &a.dot11Ssid;
            let len = (ssid.uSSIDLength as usize).min(ssid.ucSSID.len());
            info.ssid = crate::wifinames::ssid_from_bytes(&ssid.ucSSID[..len]);
            info.rssi_dbm = Some(signal_quality_to_dbm(a.wlanSignalQuality));
            info.rx_mbps = Some(a.ulRxRate as f64 / 1000.0).filter(|r| *r > 0.0);
            info.tx_mbps = Some(a.ulTxRate as f64 / 1000.0).filter(|r| *r > 0.0);
            info.phy = phy_name(a.dot11PhyType);
            any = true;
        }
    }
    if let Some(bytes) = channel {
        if bytes.len() >= 4 {
            let ch = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            info.freq_mhz = channel_to_freq(ch);
            any = any || info.freq_mhz.is_some();
        }
    }
    if any { Some(info) } else { None }
}

/// `WLAN_STATISTICS.PhyCounters[0]`: the 802.11 frame counters, ungated
/// and available to a standard user. Cumulative since the adapter came
/// up, so the caller turns two readings into a window.
pub fn decode_counters(bytes: &[u8]) -> Option<FrameCounters> {
    if bytes.len() < std::mem::size_of::<WLAN_STATISTICS>() {
        return None;
    }
    // SAFETY: length checked; the struct is plain data with no invariants.
    let st: WLAN_STATISTICS =
        unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const WLAN_STATISTICS) };
    if st.dwNumberOfPhys == 0 {
        return None;
    }
    let phy = st.PhyCounters[0];
    Some(FrameCounters {
        transmitted: phy.ullTransmittedFrameCount,
        retries: phy.ullRetryCount,
        ack_failures: phy.ullACKFailureCount,
        fcs_errors: phy.ullFCSErrorCount,
    })
}

pub fn wifi_link(route: &Route) -> Option<LinkInfo> {
    let wlan = open()?;
    let guid = interface_guid(&wlan, route)?;
    // The airtime counters, as a window against the previous reading.
    let quality = query(&wlan, &guid, wlan_intf_opcode_statistics)
        .as_deref()
        .and_then(decode_counters)
        .and_then(|now| {
            let mut guard = PREVIOUS.lock().ok()?;
            let window = guard.as_ref().and_then(|prev| now.window(prev));
            *guard = Some(now);
            window
        });
    let mut info = if let Some(info) = query(&wlan, &guid, OPCODE_REALTIME_CONNECTION_QUALITY)
        .as_deref()
        .and_then(decode_realtime)
    {
        info
    } else {
        let conn = query(&wlan, &guid, wlan_intf_opcode_current_connection);
        let channel = query(&wlan, &guid, wlan_intf_opcode_channel_number);
        decode_classic(conn.as_deref(), channel.as_deref())?
    };
    info.quality = quality;
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn realtime_struct_is_the_sdk_layout() {
        // From wlanapi.h: UCHAR + 3×ULONG/LONG (with padding) + WLAN_RATE_SET.
        assert_eq!(std::mem::size_of::<WlanRateSet>(), 4 + 126 * 2);
        assert_eq!(std::mem::size_of::<RealtimeLinkInfo>(), 4 + 4 + 4 + 4 + 256);
        assert_eq!(
            std::mem::size_of::<RealtimeConnectionQuality>(),
            6 * 4 + std::mem::size_of::<RealtimeLinkInfo>()
        );
    }

    #[test]
    fn a_short_statistics_buffer_is_not_decoded() {
        assert!(decode_counters(&[0u8; 16]).is_none());
        let mut zeroed = vec![0u8; std::mem::size_of::<WLAN_STATISTICS>()];
        assert!(
            decode_counters(&zeroed).is_none(),
            "dwNumberOfPhys = 0 means there are no counters to read"
        );
        // With one PHY the counters decode; the offsets are the struct's.
        let st = WLAN_STATISTICS {
            dwNumberOfPhys: 1,
            ..Default::default()
        };
        // SAFETY: plain data, written into a buffer of its own size.
        unsafe {
            std::ptr::copy_nonoverlapping(
                &st as *const _ as *const u8,
                zeroed.as_mut_ptr(),
                std::mem::size_of::<WLAN_STATISTICS>(),
            );
        }
        assert_eq!(decode_counters(&zeroed), Some(FrameCounters::default()));
    }

    /// The struct as `current_connection` answers it, in a buffer of its
    /// own size.
    fn connection_bytes(c: &WLAN_CONNECTION_ATTRIBUTES) -> Vec<u8> {
        let mut buf = vec![0u8; std::mem::size_of::<WLAN_CONNECTION_ATTRIBUTES>()];
        // SAFETY: plain data, written into a buffer of its own size.
        unsafe {
            std::ptr::copy_nonoverlapping(
                c as *const _ as *const u8,
                buf.as_mut_ptr(),
                std::mem::size_of::<WLAN_CONNECTION_ATTRIBUTES>(),
            );
        }
        buf
    }

    #[test]
    fn the_classic_path_keeps_the_bssid_and_the_name_in_memory_and_sends_neither() {
        let mut c = WLAN_CONNECTION_ATTRIBUTES::default();
        let name = b"HomeNet-5G";
        c.wlanAssociationAttributes.dot11Ssid.uSSIDLength = name.len() as u32;
        c.wlanAssociationAttributes.dot11Ssid.ucSSID[..name.len()].copy_from_slice(name);
        c.wlanAssociationAttributes.dot11Bssid = [0x02, 0x00, 0x00, 0x19, 0xD6, 0x20];
        c.wlanAssociationAttributes.wlanSignalQuality = 70;
        c.wlanAssociationAttributes.ulTxRate = 866_000;
        let info = decode_classic(Some(&connection_bytes(&c)), None).unwrap();
        // Lower case with colons, as the Linux reader keeps it, so a move
        // between two access points compares the same way on both.
        assert_eq!(info.bssid.as_deref(), Some("02:00:00:19:d6:20"));
        assert_eq!(info.tx_mbps, Some(866.0));
        // The network's name is kept for this computer, and never reaches
        // the wire.
        assert_eq!(info.ssid.as_deref(), Some("HomeNet-5G"));
        let wire = serde_json::to_string(&crate::wifi::link_of(Some(&info))).unwrap();
        assert!(!wire.contains("bssid") && !wire.contains("ssid"), "{wire}");
        assert!(
            !wire.contains("02:00:00") && !wire.contains("d6:20") && !wire.contains("HomeNet"),
            "{wire}"
        );
        // A length past the field's 32 bytes reads the 32 there are.
        c.wlanAssociationAttributes.dot11Ssid.uSSIDLength = 4000;
        let info = decode_classic(Some(&connection_bytes(&c)), None).unwrap();
        assert_eq!(
            info.ssid.as_deref(),
            Some("HomeNet-5G"),
            "the zeros after it are not shown"
        );
    }

    #[test]
    fn no_access_point_is_no_bssid() {
        assert_eq!(bssid_text(&[0; 6]), None);
        assert_eq!(
            bssid_text(&[0xAA, 0, 0, 0, 0, 1]).as_deref(),
            Some("aa:00:00:00:00:01")
        );
        let c = WLAN_CONNECTION_ATTRIBUTES::default();
        let info = decode_classic(Some(&connection_bytes(&c)), None).unwrap();
        assert_eq!(info.bssid, None);
    }

    #[test]
    fn a_short_buffer_is_not_decoded() {
        assert!(decode_realtime(&[0u8; 8]).is_none());
        assert!(decode_classic(Some(&[0u8; 8]), None).is_none());
        // A channel alone still gives a band.
        let ch = 36u32.to_ne_bytes();
        let info = decode_classic(None, Some(&ch)).unwrap();
        assert_eq!(info.freq_mhz, Some(5180));
        assert_eq!(info.rssi_dbm, None, "no signal invented");
    }
}
