//! Linux `nl80211` generic-netlink message builders and parsers for reading
//! the active Wi-Fi link without spawning `iw(8)` (2026-12-05).
//!
//! Kept pure (no socket calls here) so the wire format is unit-tested on
//! every platform, mirroring `bsd_route.rs`. The live `AF_NETLINK` /
//! `NETLINK_GENERIC` socket calls sit in `linux.rs`.
//!
//! Constants are taken from Linux UAPI `<linux/netlink.h>`,
//! `<linux/genetlink.h>`, and `<linux/nl80211.h>`.
//!
//! Since 2026-12-25 it also reads the `mlme` multicast group's
//! notifications (the `kicks` module, `design/wifi-drops.md`): who sent a
//! deauthentication or disassociation frame and its reason code, and the
//! first sign of the next association landing.

use crate::wifi::{LinkInfo, StationInfo};

pub const NLMSG_HDRLEN: usize = 16;
pub const GENLMSGHDR_LEN: usize = 4;
const NLA_HDRLEN: usize = 4;

pub const NLM_F_REQUEST: u16 = 0x0001;
pub const NLM_F_DUMP_INTR: u16 = 0x0010;
const NLM_F_ROOT: u16 = 0x0100;
const NLM_F_MATCH: u16 = 0x0200;
pub const NLM_F_DUMP: u16 = NLM_F_ROOT | NLM_F_MATCH;

pub const NLMSG_NOOP: u16 = 0x0001;
pub const NLMSG_ERROR: u16 = 0x0002;
pub const NLMSG_DONE: u16 = 0x0003;

/// `GENL_MIN_ID == NLMSG_MIN_TYPE`: netlink message types below `0x10` are
/// reserved for core control messages (`NLMSG_NOOP`, `NLMSG_ERROR`,
/// `NLMSG_DONE`, `NLMSG_OVERRUN`), so no valid generic-netlink family has
/// an id below `0x10` (2026-12-05).
pub const GENL_MIN_ID: u16 = 0x0010;
/// `GENL_ID_CTRL == GENL_MIN_ID == NLMSG_MIN_TYPE`.
pub const GENL_ID_CTRL: u16 = GENL_MIN_ID;
pub const CTRL_CMD_NEWFAMILY: u8 = 1;
pub const CTRL_CMD_GETFAMILY: u8 = 3;
pub const CTRL_ATTR_FAMILY_ID: u16 = 1;
pub const CTRL_ATTR_FAMILY_NAME: u16 = 2;
pub const CTRL_ATTR_MCAST_GROUPS: u16 = 7;
pub const CTRL_ATTR_MCAST_GRP_NAME: u16 = 1;
pub const CTRL_ATTR_MCAST_GRP_ID: u16 = 2;
/// `NL80211_MULTICAST_GROUP_MLME`: authentication, association and their
/// endings, as `iw event` reads them without privilege.
pub const MLME_GROUP: &str = "mlme";

/// Strips `NLA_F_NESTED` (`1 << 15`) and `NLA_F_NET_BYTEORDER` (`1 << 14`).
const NLA_TYPE_MASK: u16 = 0x3fff;

pub const NL80211_CMD_GET_STATION: u8 = 17;
pub const NL80211_CMD_NEW_STATION: u8 = 19;
pub const NL80211_CMD_GET_SCAN: u8 = 32;
pub const NL80211_CMD_NEW_SCAN_RESULTS: u8 = 34;
pub const NL80211_CMD_AUTHENTICATE: u8 = 37;
pub const NL80211_CMD_ASSOCIATE: u8 = 38;
pub const NL80211_CMD_DEAUTHENTICATE: u8 = 39;
pub const NL80211_CMD_DISASSOCIATE: u8 = 40;
pub const NL80211_CMD_CONNECT: u8 = 46;
pub const NL80211_CMD_ROAM: u8 = 47;

pub const NL80211_ATTR_IFINDEX: u16 = 3;
pub const NL80211_ATTR_MAC: u16 = 6;
pub const NL80211_ATTR_STA_INFO: u16 = 21;
pub const NL80211_ATTR_BSS: u16 = 47;
pub const NL80211_ATTR_FRAME: u16 = 51;
pub const NL80211_ATTR_STATUS_CODE: u16 = 72;

pub const NL80211_BSS_BSSID: u16 = 1;
pub const NL80211_BSS_FREQUENCY: u16 = 2;
/// The probe response's information elements, or the newest of either frame.
pub const NL80211_BSS_INFORMATION_ELEMENTS: u16 = 6;
pub const NL80211_BSS_SIGNAL_MBM: u16 = 7;
pub const NL80211_BSS_STATUS: u16 = 9;
pub const NL80211_BSS_BEACON_IES: u16 = 11;
pub const NL80211_BSS_MLD_ADDR: u16 = 22;

pub const NL80211_BSS_STATUS_ASSOCIATED: u32 = 1;
pub const NL80211_BSS_STATUS_IBSS_JOINED: u32 = 2;

pub const NL80211_STA_INFO_INACTIVE_TIME: u16 = 1;
pub const NL80211_STA_INFO_SIGNAL: u16 = 7;
pub const NL80211_STA_INFO_TX_BITRATE: u16 = 8;
pub const NL80211_STA_INFO_RX_PACKETS: u16 = 9;
pub const NL80211_STA_INFO_TX_PACKETS: u16 = 10;
pub const NL80211_STA_INFO_TX_RETRIES: u16 = 11;
pub const NL80211_STA_INFO_TX_FAILED: u16 = 12;
pub const NL80211_STA_INFO_SIGNAL_AVG: u16 = 13;
pub const NL80211_STA_INFO_RX_BITRATE: u16 = 14;
pub const NL80211_STA_INFO_BEACON_LOSS: u16 = 18;
pub const NL80211_STA_INFO_RX_DROP_MISC: u16 = 28;

/// IEEE 802.11 element 11, BSS Load: the station count, the channel
/// utilisation out of 255 and the admission capacity, five bytes.
const EID_BSS_LOAD: u8 = 11;
/// The SSID element (IEEE Std 802.11-2020, 9.4.2.2).
const EID_SSID: u8 = 0;
const BSS_LOAD_LEN: usize = 5;

pub const NL80211_RATE_INFO_BITRATE: u16 = 1;
pub const NL80211_RATE_INFO_MCS: u16 = 2;
pub const NL80211_RATE_INFO_40_MHZ_WIDTH: u16 = 3;
pub const NL80211_RATE_INFO_BITRATE32: u16 = 5;
pub const NL80211_RATE_INFO_VHT_MCS: u16 = 6;
pub const NL80211_RATE_INFO_80_MHZ_WIDTH: u16 = 8;
pub const NL80211_RATE_INFO_80P80_MHZ_WIDTH: u16 = 9;
pub const NL80211_RATE_INFO_160_MHZ_WIDTH: u16 = 10;
pub const NL80211_RATE_INFO_10_MHZ_WIDTH: u16 = 11;
pub const NL80211_RATE_INFO_5_MHZ_WIDTH: u16 = 12;
pub const NL80211_RATE_INFO_HE_MCS: u16 = 13;
pub const NL80211_RATE_INFO_320_MHZ_WIDTH: u16 = 18;
pub const NL80211_RATE_INFO_EHT_MCS: u16 = 19;

fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn push_nla(out: &mut Vec<u8>, attr_type: u16, payload: &[u8]) {
    let len = NLA_HDRLEN + payload.len();
    out.extend_from_slice(&(len as u16).to_ne_bytes());
    out.extend_from_slice(&attr_type.to_ne_bytes());
    out.extend_from_slice(payload);
    out.resize(out.len() + (align4(len) - len), 0);
}

fn build_genl_msg(msg_type: u16, flags: u16, seq: u32, cmd: u8, attrs: &[u8]) -> Vec<u8> {
    let total = NLMSG_HDRLEN + GENLMSGHDR_LEN + attrs.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(total as u32).to_ne_bytes());
    out.extend_from_slice(&msg_type.to_ne_bytes());
    out.extend_from_slice(&flags.to_ne_bytes());
    out.extend_from_slice(&seq.to_ne_bytes());
    out.extend_from_slice(&0u32.to_ne_bytes()); // nlmsg_pid: kernel fills on send
    out.push(cmd);
    out.push(1); // version
    out.extend_from_slice(&0u16.to_ne_bytes()); // reserved
    out.extend_from_slice(attrs);
    out
}

/// Iterate valid netlink attributes inside `buf`, stripping `NLA_F_NESTED`
/// and `NLA_F_NET_BYTEORDER` flags from the attribute type.
struct NlaIter<'a> {
    buf: &'a [u8],
    off: usize,
}

impl<'a> NlaIter<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, off: 0 }
    }
}

impl<'a> Iterator for NlaIter<'a> {
    type Item = (u16, &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        if self.off + NLA_HDRLEN > self.buf.len() {
            return None;
        }
        let len = u16::from_ne_bytes([self.buf[self.off], self.buf[self.off + 1]]) as usize;
        let raw_ty = u16::from_ne_bytes([self.buf[self.off + 2], self.buf[self.off + 3]]);
        if len < NLA_HDRLEN || self.off + len > self.buf.len() {
            self.off = self.buf.len();
            return None;
        }
        let payload = &self.buf[self.off + NLA_HDRLEN..self.off + len];
        let step = align4(len);
        self.off = self.off.saturating_add(step).min(self.buf.len());
        Some((raw_ty & NLA_TYPE_MASK, payload))
    }
}

/// Outcome of reading a Wi-Fi link through `nl80211`.
///
/// Separating `Disconnected` from `Unavailable` ensures a disconnected radio
/// does not fall back to spawning `iw(8)` every second.
// One is made a read and taken apart at once: a box would be an allocation
// for nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Connected(BssInfo, Option<StationLink>),
    Disconnected,
    Unavailable,
}

/// Build `CTRL_CMD_GETFAMILY` asking generic netlink for the `nl80211` id.
pub fn get_family_request(seq: u32) -> Vec<u8> {
    let mut attrs = Vec::new();
    push_nla(&mut attrs, CTRL_ATTR_FAMILY_NAME, b"nl80211\0");
    build_genl_msg(GENL_ID_CTRL, NLM_F_REQUEST, seq, CTRL_CMD_GETFAMILY, &attrs)
}

/// Build `NL80211_CMD_GET_SCAN` dump request (reads the kernel's cached BSS
/// table; never triggers an active off-channel scan).
pub fn get_scan_request(family_id: u16, seq: u32, ifindex: u32) -> Vec<u8> {
    let mut attrs = Vec::new();
    push_nla(&mut attrs, NL80211_ATTR_IFINDEX, &ifindex.to_ne_bytes());
    build_genl_msg(
        family_id,
        NLM_F_REQUEST | NLM_F_DUMP,
        seq,
        NL80211_CMD_GET_SCAN,
        &attrs,
    )
}

/// Build `NL80211_CMD_GET_STATION` for one associated peer `bssid`.
pub fn get_station_request(family_id: u16, seq: u32, ifindex: u32, bssid: [u8; 6]) -> Vec<u8> {
    let mut attrs = Vec::new();
    push_nla(&mut attrs, NL80211_ATTR_IFINDEX, &ifindex.to_ne_bytes());
    push_nla(&mut attrs, NL80211_ATTR_MAC, &bssid);
    build_genl_msg(
        family_id,
        NLM_F_REQUEST,
        seq,
        NL80211_CMD_GET_STATION,
        &attrs,
    )
}

/// A notification as the kernel multicasts it (sequence 0, no flags): the
/// wiphy, the interface and `attrs`. For tests and recorded fixtures; the
/// agent never sends one.
pub fn mlme_message(family_id: u16, cmd: u8, attrs: &[(u16, &[u8])]) -> Vec<u8> {
    let mut a = Vec::new();
    push_nla(&mut a, 1, &0u32.to_ne_bytes()); // NL80211_ATTR_WIPHY
    push_nla(&mut a, NL80211_ATTR_IFINDEX, &3u32.to_ne_bytes());
    for (ty, data) in attrs {
        push_nla(&mut a, *ty, data);
    }
    build_genl_msg(family_id, 0, 0, cmd, &a)
}

/// An 802.11 management frame of `subtype` from `sa` to `da` with `body`,
/// as `NL80211_ATTR_FRAME` carries it. For tests and fixtures.
pub fn mgmt_frame_bytes(subtype: u8, sa: [u8; 6], da: [u8; 6], body: &[u8]) -> Vec<u8> {
    let mut f = vec![subtype << 4, 0, 0x3a, 0x01];
    f.extend_from_slice(&da);
    f.extend_from_slice(&sa);
    f.extend_from_slice(&sa); // the BSSID field: the sender's, either way here
    f.extend_from_slice(&[0x10, 0x00]);
    f.extend_from_slice(body);
    f
}

/// Parsed reply state for a single-message generic netlink response.
#[derive(Clone, Debug, PartialEq)]
pub enum MsgReply<T> {
    /// Relevant answer decoded.
    Value(T),
    /// Packet held only unrelated sequences or `NLMSG_NOOP`; keep reading.
    Continue,
    /// Kernel returned `NLMSG_ERROR` with a negative errno (`code`) or frame
    /// was malformed (`None`).
    Error(Option<i32>),
}

/// Parse the `nl80211` family id out of a `CTRL_CMD_NEWFAMILY` packet.
pub fn parse_family_id(buf: &[u8], seq: u32) -> MsgReply<u16> {
    match parse_family(buf, seq, MLME_GROUP) {
        MsgReply::Value((id, _)) => MsgReply::Value(id),
        MsgReply::Continue => MsgReply::Continue,
        MsgReply::Error(e) => MsgReply::Error(e),
    }
}

/// The family id out of a `CTRL_CMD_NEWFAMILY` packet, with the id of its
/// multicast group named `group` when it lists one.
pub fn parse_family(buf: &[u8], seq: u32, group: &str) -> MsgReply<(u16, Option<u32>)> {
    let mut off = 0usize;
    while off + NLMSG_HDRLEN <= buf.len() {
        let len = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        if len < NLMSG_HDRLEN || off + len > buf.len() {
            return MsgReply::Error(None);
        }
        let ty = u16::from_ne_bytes([buf[off + 4], buf[off + 5]]);
        let msg_seq = u32::from_ne_bytes(buf[off + 8..off + 12].try_into().unwrap());
        let msg = &buf[off..off + len];
        off = off.saturating_add(align4(len));
        if ty == NLMSG_NOOP || msg_seq != seq {
            continue;
        }
        if ty == NLMSG_ERROR {
            if msg.len() < NLMSG_HDRLEN + 4 {
                return MsgReply::Error(None);
            }
            let code = i32::from_ne_bytes(msg[NLMSG_HDRLEN..NLMSG_HDRLEN + 4].try_into().unwrap());
            if code == 0 {
                continue;
            }
            return MsgReply::Error(Some(code));
        }
        if ty != GENL_ID_CTRL || msg.len() < NLMSG_HDRLEN + GENLMSGHDR_LEN {
            continue;
        }
        if msg[NLMSG_HDRLEN] != CTRL_CMD_NEWFAMILY {
            continue;
        }
        let mut id = None;
        let mut group_id = None;
        for (attr, data) in NlaIter::new(&msg[NLMSG_HDRLEN + GENLMSGHDR_LEN..]) {
            match attr {
                CTRL_ATTR_FAMILY_ID if data.len() == 2 => {
                    let v = u16::from_ne_bytes([data[0], data[1]]);
                    if v >= GENL_MIN_ID {
                        id = Some(v);
                    }
                }
                CTRL_ATTR_MCAST_GROUPS => group_id = mcast_group(data, group),
                _ => {}
            }
        }
        return match id {
            Some(id) => MsgReply::Value((id, group_id)),
            None => MsgReply::Error(None),
        };
    }
    MsgReply::Continue
}

/// The id of the multicast group named `name` in `CTRL_ATTR_MCAST_GROUPS`:
/// a nest of nests, each with a NUL-terminated name and a `u32` id.
fn mcast_group(groups: &[u8], name: &str) -> Option<u32> {
    for (_, grp) in NlaIter::new(groups) {
        let (mut grp_name, mut grp_id) = (None, None);
        for (attr, data) in NlaIter::new(grp) {
            match attr {
                CTRL_ATTR_MCAST_GRP_NAME => {
                    grp_name = Some(data.split(|b| *b == 0).next().unwrap_or(data));
                }
                CTRL_ATTR_MCAST_GRP_ID if data.len() == 4 => {
                    grp_id = Some(u32::from_ne_bytes(data.try_into().unwrap()));
                }
                _ => {}
            }
        }
        if grp_name == Some(name.as_bytes()) {
            return grp_id.filter(|id| *id != 0);
        }
    }
    None
}

/// Which frame ended an association.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    Deauth,
    Disassoc,
}

/// One `mlme` notification the `kicks` module keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mlme {
    /// A deauthentication or disassociation frame, sent or received by
    /// this computer: its sender (`sa`), its receiver (`da`) and its reason
    /// code. The two addresses are compared with the access point's and
    /// dropped; they are never stored or sent.
    Ended {
        frame: Ending,
        sa: [u8; 6],
        da: [u8; 6],
        reason: u16,
    },
    /// The first sign of the next association landing: a successful
    /// authentication or association response, a connection made, or a
    /// roam the driver did itself.
    Next,
}

/// The most notifications one datagram is read for: the kernel sends one
/// per message, and anything past this is not ours to keep.
pub const MLME_PER_PACKET: usize = 16;

/// The 802.11 management frame header: frame control, duration, three
/// addresses and the sequence control.
const MGMT_HDR: usize = 24;
const SUBTYPE_ASSOC_RESP: u8 = 0x1;
const SUBTYPE_REASSOC_RESP: u8 = 0x3;
const SUBTYPE_DISASSOC: u8 = 0xa;
const SUBTYPE_AUTH: u8 = 0xb;
const SUBTYPE_DEAUTH: u8 = 0xc;

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

/// The management frame `NL80211_ATTR_FRAME` carries, as one notification.
/// A frame whose type is not management, or too short for its own field,
/// is nothing: a forged frame the kernel refused comes as another command
/// (`UNPROT_DEAUTHENTICATE`) and never reaches here.
fn mgmt_frame(cmd: u8, f: &[u8]) -> Option<Mlme> {
    let fc = *f.first()?;
    if fc & 0x0c != 0 || f.len() < MGMT_HDR {
        return None;
    }
    let subtype = fc >> 4;
    let addr = |at: usize| -> [u8; 6] { f[at..at + 6].try_into().unwrap() };
    match (cmd, subtype) {
        (NL80211_CMD_DEAUTHENTICATE, SUBTYPE_DEAUTH)
        | (NL80211_CMD_DISASSOCIATE, SUBTYPE_DISASSOC) => Some(Mlme::Ended {
            frame: if subtype == SUBTYPE_DEAUTH {
                Ending::Deauth
            } else {
                Ending::Disassoc
            },
            da: addr(4),
            sa: addr(10),
            reason: le16(f, MGMT_HDR)?,
        }),
        // Algorithm, sequence, then the status.
        (NL80211_CMD_AUTHENTICATE, SUBTYPE_AUTH) => {
            (le16(f, MGMT_HDR + 4)? == 0).then_some(Mlme::Next)
        }
        // Capabilities, then the status.
        (NL80211_CMD_ASSOCIATE, SUBTYPE_ASSOC_RESP | SUBTYPE_REASSOC_RESP) => {
            (le16(f, MGMT_HDR + 2)? == 0).then_some(Mlme::Next)
        }
        _ => None,
    }
}

/// The notifications in one datagram from the `mlme` group, at most
/// [`MLME_PER_PACKET`], into `out`. Anything that is not the `nl80211`
/// family, or not one of the commands kept, is passed over; a datagram
/// that lies about its lengths ends the reading of it.
pub fn parse_mlme_packet(buf: &[u8], family_id: u16, out: &mut Vec<Mlme>) {
    let mut off = 0usize;
    let mut kept = 0usize;
    while off + NLMSG_HDRLEN <= buf.len() && kept < MLME_PER_PACKET {
        let len = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        if len < NLMSG_HDRLEN || off + len > buf.len() {
            return;
        }
        let ty = u16::from_ne_bytes([buf[off + 4], buf[off + 5]]);
        let msg = &buf[off..off + len];
        off = off.saturating_add(align4(len));
        if ty != family_id || msg.len() < NLMSG_HDRLEN + GENLMSGHDR_LEN {
            continue;
        }
        let cmd = msg[NLMSG_HDRLEN];
        let attrs = NlaIter::new(&msg[NLMSG_HDRLEN + GENLMSGHDR_LEN..]);
        let event = match cmd {
            NL80211_CMD_DEAUTHENTICATE
            | NL80211_CMD_DISASSOCIATE
            | NL80211_CMD_AUTHENTICATE
            | NL80211_CMD_ASSOCIATE => attrs
                .filter(|(a, _)| *a == NL80211_ATTR_FRAME)
                .find_map(|(_, f)| mgmt_frame(cmd, f)),
            NL80211_CMD_CONNECT => attrs
                .filter(|(a, d)| *a == NL80211_ATTR_STATUS_CODE && d.len() == 2)
                .any(|(_, d)| u16::from_ne_bytes([d[0], d[1]]) == 0)
                .then_some(Mlme::Next),
            NL80211_CMD_ROAM => Some(Mlme::Next),
            _ => None,
        };
        if let Some(e) = event {
            out.push(e);
            kept += 1;
        }
    }
}

/// The currently associated access point from `NL80211_CMD_GET_SCAN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BssInfo {
    pub bssid: [u8; 6],
    pub freq_mhz: Option<u32>,
    /// Fallback signal in dBm (`NL80211_BSS_SIGNAL_MBM / 100`) when
    /// `GET_STATION` carries none.
    pub signal_dbm: Option<i32>,
    /// What the access point says of its own channel, where it does.
    pub load: Option<BssLoad>,
    /// Over several links at once (Wi-Fi 7): the access point's one address
    /// for all of them, where `bssid` is this link's.
    pub mld: Option<[u8; 6]>,
    /// The network's name, as the access point's SSID element carries it.
    pub ssid: Option<Ssid>,
}

/// An SSID element's bytes, at most 32 (the 802.11 maximum), held without
/// an allocation so the scan entry stays plain data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ssid {
    bytes: [u8; 32],
    len: u8,
}

impl Ssid {
    pub fn new(raw: &[u8]) -> Option<Ssid> {
        if raw.len() > 32 {
            return None;
        }
        let mut bytes = [0u8; 32];
        bytes[..raw.len()].copy_from_slice(raw);
        Some(Ssid {
            bytes,
            len: raw.len() as u8,
        })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

impl BssInfo {
    /// The address the kernel keeps the station under.
    pub fn station(&self) -> [u8; 6] {
        self.mld.unwrap_or(self.bssid)
    }
}

/// The access point's BSS Load element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BssLoad {
    pub stations: u16,
    /// Channel utilisation, out of 255.
    pub utilisation: u8,
}

impl BssLoad {
    pub fn pct(self) -> f64 {
        crate::round::round_half_even(self.utilisation as f64 / 255.0 * 100.0, 1)
    }
}

/// The BSS Load element among a frame's information elements; one of any
/// other length is not it, as `iw` has it.
fn parse_bss_load(ies: &[u8]) -> Option<BssLoad> {
    let body = element(ies, EID_BSS_LOAD)?;
    (body.len() == BSS_LOAD_LEN).then(|| BssLoad {
        stations: u16::from_le_bytes([body[0], body[1]]),
        utilisation: body[2],
    })
}

/// The SSID element (id 0) among a frame's information elements; one longer
/// than 32 bytes is not an SSID.
fn parse_ssid(ies: &[u8]) -> Option<Ssid> {
    Ssid::new(element(ies, EID_SSID)?)
}

/// The body of the first element `want` among information elements, or
/// nothing when it is absent or the elements run short before it.
fn element(ies: &[u8], want: u8) -> Option<&[u8]> {
    let mut rest = ies;
    while let [id, len, tail @ ..] = rest {
        let body = tail.get(..*len as usize)?;
        if *id == want {
            return Some(body);
        }
        rest = &tail[body.len()..];
    }
    None
}

/// Progress after feeding one `recv()` packet of a `GET_SCAN` multipart dump.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DumpStep {
    More,
    Done,
    Error(Option<i32>),
}

/// Accumulate associated BSS state from one `NL80211_CMD_GET_SCAN` datagram.
pub fn parse_scan_packet(
    buf: &[u8],
    family_id: u16,
    seq: u32,
    found: &mut Option<BssInfo>,
    interrupted: &mut bool,
) -> DumpStep {
    let mut off = 0usize;
    while off + NLMSG_HDRLEN <= buf.len() {
        let len = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        if len < NLMSG_HDRLEN || off + len > buf.len() {
            return DumpStep::Error(None);
        }
        let ty = u16::from_ne_bytes([buf[off + 4], buf[off + 5]]);
        let flags = u16::from_ne_bytes([buf[off + 6], buf[off + 7]]);
        let msg_seq = u32::from_ne_bytes(buf[off + 8..off + 12].try_into().unwrap());
        let msg = &buf[off..off + len];
        off = off.saturating_add(align4(len));
        if ty == NLMSG_NOOP || msg_seq != seq {
            continue;
        }
        if flags & NLM_F_DUMP_INTR != 0 {
            *interrupted = true;
        }
        if ty == NLMSG_DONE {
            return DumpStep::Done;
        }
        if ty == NLMSG_ERROR {
            if msg.len() < NLMSG_HDRLEN + 4 {
                return DumpStep::Error(None);
            }
            let code = i32::from_ne_bytes(msg[NLMSG_HDRLEN..NLMSG_HDRLEN + 4].try_into().unwrap());
            if code == 0 {
                return DumpStep::Done;
            }
            return DumpStep::Error(Some(code));
        }
        if ty != family_id || msg.len() < NLMSG_HDRLEN + GENLMSGHDR_LEN {
            continue;
        }
        if msg[NLMSG_HDRLEN] != NL80211_CMD_NEW_SCAN_RESULTS || found.is_some() {
            continue;
        }
        for (attr, data) in NlaIter::new(&msg[NLMSG_HDRLEN + GENLMSGHDR_LEN..]) {
            if attr == NL80211_ATTR_BSS {
                if let Some(bss) = parse_bss_attr(data) {
                    *found = Some(bss);
                    break;
                }
            }
        }
    }
    DumpStep::More
}

fn parse_bss_attr(buf: &[u8]) -> Option<BssInfo> {
    let mut bssid: Option<[u8; 6]> = None;
    let mut freq_mhz: Option<u32> = None;
    let mut signal_dbm: Option<i32> = None;
    let mut associated = false;
    let (mut elements, mut beacon) = (None, None);
    let mut mld = None;
    for (attr, data) in NlaIter::new(buf) {
        match attr {
            NL80211_BSS_INFORMATION_ELEMENTS => elements = Some(data),
            NL80211_BSS_BEACON_IES => beacon = Some(data),
            NL80211_BSS_BSSID if data.len() == 6 => {
                bssid = Some(data.try_into().unwrap());
            }
            NL80211_BSS_MLD_ADDR => mld = data.try_into().ok(),
            NL80211_BSS_FREQUENCY if data.len() == 4 => {
                freq_mhz = Some(u32::from_ne_bytes(data.try_into().unwrap()));
            }
            NL80211_BSS_SIGNAL_MBM if data.len() == 4 => {
                let mbm = i32::from_ne_bytes(data.try_into().unwrap());
                signal_dbm = Some(mbm / 100);
            }
            NL80211_BSS_STATUS if data.len() == 4 => {
                let st = u32::from_ne_bytes(data.try_into().unwrap());
                associated =
                    st == NL80211_BSS_STATUS_ASSOCIATED || st == NL80211_BSS_STATUS_IBSS_JOINED;
            }
            _ => {}
        }
    }
    if !associated {
        return None;
    }
    Some(BssInfo {
        bssid: bssid?,
        freq_mhz,
        signal_dbm,
        load: elements.or(beacon).and_then(parse_bss_load),
        mld,
        ssid: elements.or(beacon).and_then(parse_ssid),
    })
}

/// Signal and rate attributes from `NL80211_CMD_GET_STATION`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StationLink {
    pub rssi_dbm: Option<i32>,
    pub tx_mbps: Option<f64>,
    pub rx_mbps: Option<f64>,
    pub width_mhz: Option<u32>,
    pub phy: Option<&'static str>,
    /// The frame counters, for the minute's retry window.
    pub counters: StationInfo,
}

fn u32_of(data: &[u8]) -> Option<u64> {
    Some(u32::from_ne_bytes(data.try_into().ok()?).into())
}

#[derive(Default)]
struct RateInfo {
    mbps: Option<f64>,
    width_mhz: Option<u32>,
    phy: Option<&'static str>,
}

fn parse_rate_info(buf: &[u8]) -> RateInfo {
    let mut rate16: Option<u16> = None;
    let mut rate32: Option<u32> = None;
    let mut width_mhz: Option<u32> = None;
    let mut has_eht = false;
    let mut has_he = false;
    let mut has_vht = false;
    let mut has_ht = false;
    for (attr, data) in NlaIter::new(buf) {
        match attr {
            NL80211_RATE_INFO_BITRATE if data.len() == 2 => {
                rate16 = Some(u16::from_ne_bytes([data[0], data[1]]));
            }
            NL80211_RATE_INFO_BITRATE32 if data.len() == 4 => {
                rate32 = Some(u32::from_ne_bytes(data.try_into().unwrap()));
            }
            NL80211_RATE_INFO_320_MHZ_WIDTH => width_mhz = Some(320),
            NL80211_RATE_INFO_160_MHZ_WIDTH | NL80211_RATE_INFO_80P80_MHZ_WIDTH => {
                width_mhz = Some(160);
            }
            NL80211_RATE_INFO_80_MHZ_WIDTH => width_mhz = Some(80),
            NL80211_RATE_INFO_40_MHZ_WIDTH => width_mhz = Some(40),
            NL80211_RATE_INFO_10_MHZ_WIDTH => width_mhz = Some(10),
            NL80211_RATE_INFO_5_MHZ_WIDTH => width_mhz = Some(5),
            NL80211_RATE_INFO_EHT_MCS => has_eht = true,
            NL80211_RATE_INFO_HE_MCS => has_he = true,
            NL80211_RATE_INFO_VHT_MCS => has_vht = true,
            NL80211_RATE_INFO_MCS => has_ht = true,
            _ => {}
        }
    }
    let mbps = rate32
        .map(|v| v as f64 / 10.0)
        .or_else(|| rate16.map(|v| v as f64 / 10.0));
    let phy = if has_eht {
        Some("be")
    } else if has_he {
        Some("ax")
    } else if has_vht {
        Some("ac")
    } else if has_ht {
        Some("n")
    } else {
        None
    };
    RateInfo {
        mbps,
        width_mhz,
        phy,
    }
}

/// Parse one `NL80211_CMD_NEW_STATION` reply packet.
pub fn parse_station_packet(buf: &[u8], family_id: u16, seq: u32) -> MsgReply<StationLink> {
    let mut off = 0usize;
    while off + NLMSG_HDRLEN <= buf.len() {
        let len = u32::from_ne_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        if len < NLMSG_HDRLEN || off + len > buf.len() {
            return MsgReply::Error(None);
        }
        let ty = u16::from_ne_bytes([buf[off + 4], buf[off + 5]]);
        let msg_seq = u32::from_ne_bytes(buf[off + 8..off + 12].try_into().unwrap());
        let msg = &buf[off..off + len];
        off = off.saturating_add(align4(len));
        if ty == NLMSG_NOOP || msg_seq != seq {
            continue;
        }
        if ty == NLMSG_ERROR {
            if msg.len() < NLMSG_HDRLEN + 4 {
                return MsgReply::Error(None);
            }
            let code = i32::from_ne_bytes(msg[NLMSG_HDRLEN..NLMSG_HDRLEN + 4].try_into().unwrap());
            if code == 0 {
                continue;
            }
            return MsgReply::Error(Some(code));
        }
        if ty != family_id || msg.len() < NLMSG_HDRLEN + GENLMSGHDR_LEN {
            continue;
        }
        if msg[NLMSG_HDRLEN] != NL80211_CMD_NEW_STATION {
            continue;
        }
        let mut out = StationLink::default();
        for (attr, data) in NlaIter::new(&msg[NLMSG_HDRLEN + GENLMSGHDR_LEN..]) {
            if attr != NL80211_ATTR_STA_INFO {
                continue;
            }
            for (sa, sdata) in NlaIter::new(data) {
                match sa {
                    NL80211_STA_INFO_SIGNAL if !sdata.is_empty() => {
                        out.rssi_dbm = Some(sdata[0] as i8 as i32);
                    }
                    NL80211_STA_INFO_TX_BITRATE => {
                        let r = parse_rate_info(sdata);
                        out.tx_mbps = r.mbps;
                        out.width_mhz = r.width_mhz;
                        out.phy = r.phy;
                    }
                    NL80211_STA_INFO_RX_BITRATE => {
                        out.rx_mbps = parse_rate_info(sdata).mbps;
                    }
                    NL80211_STA_INFO_INACTIVE_TIME => out.counters.inactive_ms = u32_of(sdata),
                    NL80211_STA_INFO_RX_PACKETS => out.counters.rx_packets = u32_of(sdata),
                    NL80211_STA_INFO_TX_PACKETS => out.counters.tx_packets = u32_of(sdata),
                    NL80211_STA_INFO_TX_RETRIES => out.counters.tx_retries = u32_of(sdata),
                    NL80211_STA_INFO_TX_FAILED => out.counters.tx_failed = u32_of(sdata),
                    NL80211_STA_INFO_BEACON_LOSS => out.counters.beacon_loss = u32_of(sdata),
                    NL80211_STA_INFO_RX_DROP_MISC => {
                        out.counters.rx_drop_misc = sdata.try_into().ok().map(u64::from_ne_bytes);
                    }
                    NL80211_STA_INFO_SIGNAL_AVG if !sdata.is_empty() => {
                        out.counters.signal_avg_dbm = Some(sdata[0] as i8 as i32);
                    }
                    _ => {}
                }
            }
        }
        return MsgReply::Value(out);
    }
    MsgReply::Continue
}

/// Format a 6-byte BSSID as lowercase colon-separated hex (in-memory only,
/// never stored or uploaded).
pub fn format_mac(b: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5]
    )
}

/// Combine the associated BSS entry and optional station rates/signal into
/// [`LinkInfo`], matching `wifi::parse_iw_link`'s field semantics.
pub fn build_link_info(bss: BssInfo, sta: Option<StationLink>) -> LinkInfo {
    let sta = sta.unwrap_or_default();
    LinkInfo {
        bssid: Some(format_mac(bss.bssid)),
        ssid: bss
            .ssid
            .and_then(|s| crate::wifinames::ssid_from_bytes(s.bytes())),
        rssi_dbm: sta.rssi_dbm.or(bss.signal_dbm),
        freq_mhz: bss.freq_mhz,
        width_mhz: sta.width_mhz,
        tx_mbps: sta.tx_mbps,
        rx_mbps: sta.rx_mbps,
        phy: sta.phy.map(str::to_string),
        source: "nl80211",
        ..LinkInfo::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NLA_F_NESTED: u16 = 1 << 15;

    fn nlmsg_error(seq: u32, errno: i32) -> Vec<u8> {
        let total = NLMSG_HDRLEN + 4;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&(total as u32).to_ne_bytes());
        out.extend_from_slice(&NLMSG_ERROR.to_ne_bytes());
        out.extend_from_slice(&0u16.to_ne_bytes());
        out.extend_from_slice(&seq.to_ne_bytes());
        out.extend_from_slice(&0u32.to_ne_bytes());
        out.extend_from_slice(&errno.to_ne_bytes());
        out
    }

    fn nlmsg_done(seq: u32, flags: u16) -> Vec<u8> {
        let total = NLMSG_HDRLEN;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&(total as u32).to_ne_bytes());
        out.extend_from_slice(&NLMSG_DONE.to_ne_bytes());
        out.extend_from_slice(&flags.to_ne_bytes());
        out.extend_from_slice(&seq.to_ne_bytes());
        out.extend_from_slice(&0u32.to_ne_bytes());
        out
    }

    fn scan_msg(
        family_id: u16,
        seq: u32,
        bssid: [u8; 6],
        freq: u32,
        sig_mbm: i32,
        status: Option<u32>,
    ) -> Vec<u8> {
        let mut bss = Vec::new();
        push_nla(&mut bss, NL80211_BSS_BSSID, &bssid);
        push_nla(&mut bss, NL80211_BSS_FREQUENCY, &freq.to_ne_bytes());
        push_nla(&mut bss, NL80211_BSS_SIGNAL_MBM, &sig_mbm.to_ne_bytes());
        if let Some(st) = status {
            push_nla(&mut bss, NL80211_BSS_STATUS, &st.to_ne_bytes());
        }
        let mut top = Vec::new();
        push_nla(&mut top, NL80211_ATTR_BSS | NLA_F_NESTED, &bss);
        build_genl_msg(family_id, 0, seq, NL80211_CMD_NEW_SCAN_RESULTS, &top)
    }

    #[test]
    fn family_id_parses_and_handles_wrong_seq_and_errors() {
        let req = get_family_request(7);
        assert!(req.len() >= NLMSG_HDRLEN + GENLMSGHDR_LEN);

        let mut attrs = Vec::new();
        push_nla(&mut attrs, CTRL_ATTR_FAMILY_NAME, b"nl80211\0");
        push_nla(&mut attrs, CTRL_ATTR_FAMILY_ID, &29u16.to_ne_bytes());
        let reply = build_genl_msg(GENL_ID_CTRL, 0, 7, CTRL_CMD_NEWFAMILY, &attrs);
        assert_eq!(parse_family_id(&reply, 7), MsgReply::Value(29));
        assert_eq!(parse_family_id(&reply, 8), MsgReply::Continue);
        assert_eq!(
            parse_family_id(&nlmsg_error(7, -2), 7),
            MsgReply::Error(Some(-2))
        );
        assert_eq!(parse_family_id(&reply[..18], 7), MsgReply::Error(None));
    }

    #[test]
    fn scan_dump_picks_associated_bss_across_multiple_packets() {
        let fam = 29;
        let seq = 42;
        // Synthetic locally-administered MACs (02:00:00:...) only.
        let neighbour = [0x02, 0x00, 0x00, 0x00, 0x00, 0x01];
        let authing = [0x02, 0x00, 0x00, 0x00, 0x00, 0x02];
        let associated = [0x02, 0x00, 0x00, 0x00, 0x00, 0x03];

        let scan_req = get_scan_request(fam, seq, 2);
        assert!(scan_req.len() >= NLMSG_HDRLEN + GENLMSGHDR_LEN);
        let sta_req = get_station_request(fam, seq, 2, associated);
        assert!(sta_req.len() >= NLMSG_HDRLEN + GENLMSGHDR_LEN);
        let mut pkt1 = scan_msg(fam, seq, neighbour, 2412, -7100, None);
        pkt1.extend(scan_msg(fam, seq, authing, 5180, -6000, Some(0)));
        let mut found = None;
        let mut intr = false;
        assert_eq!(
            parse_scan_packet(&pkt1, fam, seq, &mut found, &mut intr),
            DumpStep::More
        );
        assert_eq!(found, None);

        let mut pkt2 = scan_msg(
            fam,
            seq,
            associated,
            5745,
            -4250,
            Some(NL80211_BSS_STATUS_ASSOCIATED),
        );
        pkt2.extend(nlmsg_done(seq, NLM_F_DUMP_INTR));
        assert_eq!(
            parse_scan_packet(&pkt2, fam, seq, &mut found, &mut intr),
            DumpStep::Done
        );
        assert!(intr);
        assert_eq!(
            found,
            Some(BssInfo {
                bssid: associated,
                freq_mhz: Some(5745),
                signal_dbm: Some(-42),
                load: None,
                mld: None,
                ssid: None,
            })
        );
    }

    #[test]
    fn station_reply_decodes_signal_bitrate32_width_and_phy() {
        let fam = 29;
        let seq = 99;
        let mut tx = Vec::new();
        push_nla(&mut tx, NL80211_RATE_INFO_BITRATE, &650u16.to_ne_bytes());
        push_nla(
            &mut tx,
            NL80211_RATE_INFO_BITRATE32,
            &11342u32.to_ne_bytes(),
        );
        push_nla(&mut tx, NL80211_RATE_INFO_80_MHZ_WIDTH, &[]);
        push_nla(&mut tx, NL80211_RATE_INFO_HE_MCS, &[11u8]);

        let mut rx = Vec::new();
        push_nla(
            &mut rx,
            NL80211_RATE_INFO_BITRATE32,
            &10806u32.to_ne_bytes(),
        );

        let mut sta = Vec::new();
        push_nla(&mut sta, NL80211_STA_INFO_SIGNAL, &[(-39i8) as u8]);
        push_nla(&mut sta, NL80211_STA_INFO_TX_BITRATE | NLA_F_NESTED, &tx);
        push_nla(&mut sta, NL80211_STA_INFO_RX_BITRATE | NLA_F_NESTED, &rx);

        let mut top = Vec::new();
        push_nla(&mut top, NL80211_ATTR_STA_INFO | NLA_F_NESTED, &sta);
        let msg = build_genl_msg(fam, 0, seq, NL80211_CMD_NEW_STATION, &top);

        let parsed = match parse_station_packet(&msg, fam, seq) {
            MsgReply::Value(s) => s,
            other => panic!("expected Value, got {other:?}"),
        };
        let bss = BssInfo {
            bssid: [0x02, 0x00, 0x00, 0x00, 0x00, 0xaa],
            freq_mhz: Some(5745),
            signal_dbm: Some(-41),
            load: None,
            mld: None,
            ssid: None,
        };
        let link = build_link_info(bss, Some(parsed));
        assert_eq!(link.source, "nl80211");
        assert_eq!(link.bssid.as_deref(), Some("02:00:00:00:00:aa"));
        assert_eq!(
            link.rssi_dbm,
            Some(-39),
            "station signal overrides BSS signal"
        );
        assert_eq!(link.freq_mhz, Some(5745));
        assert_eq!(link.width_mhz, Some(80));
        assert_eq!(link.tx_mbps, Some(1134.2));
        assert_eq!(link.rx_mbps, Some(1080.6));
        assert_eq!(link.phy.as_deref(), Some("ax"));
        assert_ne!(Outcome::Disconnected, Outcome::Unavailable);

        // Without station info, BSS fallback signal still populates LinkInfo.
        let fallback = build_link_info(bss, None);
        assert_eq!(fallback.rssi_dbm, Some(-41));
        assert_eq!(fallback.tx_mbps, None);
        assert_eq!(fallback.source, "nl80211");
    }

    /// One scan entry of the associated access point with these two sets of
    /// information elements.
    fn scan_with_ies(probe: Option<&[u8]>, beacon: Option<&[u8]>) -> Option<BssInfo> {
        let mut bss = Vec::new();
        push_nla(&mut bss, NL80211_BSS_BSSID, &[2, 0, 0, 0, 0, 3]);
        if let Some(b) = probe {
            push_nla(&mut bss, NL80211_BSS_INFORMATION_ELEMENTS, b);
        }
        push_nla(
            &mut bss,
            NL80211_BSS_STATUS,
            &NL80211_BSS_STATUS_ASSOCIATED.to_ne_bytes(),
        );
        if let Some(b) = beacon {
            push_nla(&mut bss, NL80211_BSS_BEACON_IES, b);
        }
        parse_bss_attr(&bss)
    }

    #[test]
    fn the_networks_name_is_the_ssid_element_cleaned_and_never_the_beacons_over_it() {
        let ssid = |p: Option<&[u8]>, b: Option<&[u8]>| {
            build_link_info(scan_with_ies(p, b).unwrap(), None).ssid
        };
        let mut ies = vec![0, 10];
        ies.extend_from_slice(b"HomeNet-5G");
        ies.extend_from_slice(&[11, 5, 10, 0, 96, 0, 0]);
        assert_eq!(ssid(Some(&ies), None).as_deref(), Some("HomeNet-5G"));
        // A hidden network's beacon carries zeros; the probe answer's name
        // is the one read, and with only the beacon there is none.
        let hidden = [0u8, 4, 0, 0, 0, 0];
        assert_eq!(
            ssid(Some(&ies), Some(&hidden)).as_deref(),
            Some("HomeNet-5G")
        );
        assert_eq!(ssid(None, Some(&hidden)), None);
        // A name with a newline and a bidi override is shown as tampered.
        let mut odd = vec![0u8, 0];
        odd.extend_from_slice("a\nb\u{202E}c".as_bytes());
        odd[1] = (odd.len() - 2) as u8;
        assert_eq!(
            ssid(Some(&odd), None).as_deref(),
            Some("a\u{FFFD}b\u{FFFD}c")
        );
        // An element longer than 32 bytes is not an SSID; one that runs past
        // the elements is nothing.
        let mut long = vec![0u8, 33];
        long.extend_from_slice(&[b'a'; 33]);
        assert_eq!(ssid(Some(&long), None), None);
        assert_eq!(ssid(Some(&[0, 9, b'a']), None), None);
        // The name never reaches the wire object.
        let link = build_link_info(scan_with_ies(Some(&ies), None).unwrap(), None);
        let wire = serde_json::to_string(&crate::wifi::link_of(Some(&link))).unwrap();
        assert!(
            !wire.contains("HomeNet") && !wire.contains("ssid"),
            "{wire}"
        );
    }

    #[test]
    fn the_access_points_load_is_read_from_its_elements_as_iw_prints_it() {
        // SSID "x", then BSS Load: 10 stations, 96/255, no capacity.
        let ies = [0, 1, b'x', 11, 5, 10, 0, 96, 0, 0];
        let load = |p: Option<&[u8]>, b: Option<&[u8]>| scan_with_ies(p, b).unwrap().load;
        assert_eq!(
            load(Some(&ies), None),
            Some(BssLoad {
                stations: 10,
                utilisation: 96
            })
        );
        assert_eq!(load(Some(&ies), None).unwrap().pct(), 37.6);
        // `iw scan dump` prints the first set, and the beacon's only when
        // there is no other.
        let busier = [11, 5, 12, 0, 200, 0, 0];
        assert_eq!(load(Some(&ies), Some(&busier)).unwrap().stations, 10);
        assert_eq!(load(None, Some(&busier)).unwrap().stations, 12);
        // None advertised, a wrong length, cut short: absent, never zero.
        assert_eq!(load(Some(&[0, 1, b'x']), None), None);
        assert_eq!(load(Some(&[11, 4, 10, 0, 96, 0]), None), None);
        assert_eq!(load(Some(&[11, 5, 10, 0]), None), None);
        assert_eq!(load(Some(&[11]), None), None);
        assert_eq!(load(None, None), None);
    }

    #[test]
    fn the_station_is_asked_for_by_the_address_of_all_its_links() {
        let one = scan_with_ies(None, None).unwrap();
        assert_eq!(one.station(), one.bssid);
        let mut bss = Vec::new();
        push_nla(&mut bss, NL80211_BSS_BSSID, &[2, 0, 0, 0, 0, 3]);
        push_nla(
            &mut bss,
            NL80211_BSS_STATUS,
            &NL80211_BSS_STATUS_ASSOCIATED.to_ne_bytes(),
        );
        push_nla(&mut bss, NL80211_BSS_MLD_ADDR, &[2, 0, 0, 0, 0, 9]);
        let several = parse_bss_attr(&bss).unwrap();
        assert_eq!(several.bssid, [2, 0, 0, 0, 0, 3]);
        assert_eq!(several.station(), [2, 0, 0, 0, 0, 9]);
    }

    #[test]
    fn the_station_reply_carries_the_counters_iw_prints() {
        let mut sta = Vec::new();
        push_nla(
            &mut sta,
            NL80211_STA_INFO_INACTIVE_TIME,
            &20u32.to_ne_bytes(),
        );
        push_nla(
            &mut sta,
            NL80211_STA_INFO_RX_PACKETS,
            &50_083_937u32.to_ne_bytes(),
        );
        push_nla(
            &mut sta,
            NL80211_STA_INFO_TX_PACKETS,
            &4_490_767u32.to_ne_bytes(),
        );
        push_nla(
            &mut sta,
            NL80211_STA_INFO_TX_RETRIES,
            &123_456u32.to_ne_bytes(),
        );
        push_nla(&mut sta, NL80211_STA_INFO_TX_FAILED, &78u32.to_ne_bytes());
        push_nla(&mut sta, NL80211_STA_INFO_SIGNAL_AVG, &[(-63i8) as u8]);
        push_nla(&mut sta, NL80211_STA_INFO_BEACON_LOSS, &0u32.to_ne_bytes());
        push_nla(
            &mut sta,
            NL80211_STA_INFO_RX_DROP_MISC,
            &12u64.to_ne_bytes(),
        );
        let mut top = Vec::new();
        push_nla(&mut top, NL80211_ATTR_STA_INFO | NLA_F_NESTED, &sta);
        let msg = build_genl_msg(29, 0, 5, NL80211_CMD_NEW_STATION, &top);
        let MsgReply::Value(got) = parse_station_packet(&msg, 29, 5) else {
            panic!("no value");
        };
        assert_eq!(
            got.counters,
            StationInfo {
                tx_retries: Some(123_456),
                tx_failed: Some(78),
                beacon_loss: Some(0),
                rx_drop_misc: Some(12),
                tx_packets: Some(4_490_767),
                rx_packets: Some(50_083_937),
                signal_avg_dbm: Some(-63),
                inactive_ms: Some(20),
            }
        );
        // A driver that keeps none of them says so by leaving them out.
        let mut top = Vec::new();
        push_nla(&mut top, NL80211_ATTR_STA_INFO | NLA_F_NESTED, &[]);
        let msg = build_genl_msg(29, 0, 5, NL80211_CMD_NEW_STATION, &top);
        assert!(matches!(
            parse_station_packet(&msg, 29, 5),
            MsgReply::Value(s) if s.counters == StationInfo::default()
        ));
    }

    const AP: [u8; 6] = [0x02, 0, 0, 0, 0, 0xaa];
    const ME: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];

    fn mlme(cmd: u8, frame: &[u8]) -> Vec<Mlme> {
        let msg = mlme_message(29, cmd, &[(NL80211_ATTR_FRAME, frame)]);
        let mut out = Vec::new();
        parse_mlme_packet(&msg, 29, &mut out);
        out
    }

    #[test]
    fn the_family_reply_names_the_mlme_group() {
        let mut groups = Vec::new();
        for (i, (name, id)) in [
            ("config", 5u32),
            ("scan", 6),
            ("regulatory", 7),
            ("mlme", 8),
        ]
        .into_iter()
        .enumerate()
        {
            let mut g = Vec::new();
            push_nla(
                &mut g,
                CTRL_ATTR_MCAST_GRP_NAME,
                format!("{name}\0").as_bytes(),
            );
            push_nla(&mut g, CTRL_ATTR_MCAST_GRP_ID, &id.to_ne_bytes());
            push_nla(&mut groups, (i + 1) as u16 | NLA_F_NESTED, &g);
        }
        let mut attrs = Vec::new();
        push_nla(&mut attrs, CTRL_ATTR_FAMILY_ID, &29u16.to_ne_bytes());
        push_nla(&mut attrs, CTRL_ATTR_FAMILY_NAME, b"nl80211\0");
        push_nla(&mut attrs, CTRL_ATTR_MCAST_GROUPS | NLA_F_NESTED, &groups);
        let reply = build_genl_msg(GENL_ID_CTRL, 0, 4, CTRL_CMD_NEWFAMILY, &attrs);
        assert_eq!(
            parse_family(&reply, 4, MLME_GROUP),
            MsgReply::Value((29, Some(8)))
        );
        assert_eq!(parse_family(&reply, 4, "nan"), MsgReply::Value((29, None)));
        assert_eq!(parse_family_id(&reply, 4), MsgReply::Value(29));
    }

    #[test]
    fn a_deauthentication_says_who_sent_it_and_why() {
        // Received from the access point, reason 4 (inactivity).
        let kick = mgmt_frame_bytes(SUBTYPE_DEAUTH, AP, ME, &4u16.to_le_bytes());
        assert_eq!(
            mlme(NL80211_CMD_DEAUTHENTICATE, &kick),
            vec![Mlme::Ended {
                frame: Ending::Deauth,
                sa: AP,
                da: ME,
                reason: 4
            }]
        );
        // Sent by this computer, reason 3 (leaving), as a disassociation.
        let leave = mgmt_frame_bytes(SUBTYPE_DISASSOC, ME, AP, &3u16.to_le_bytes());
        assert_eq!(
            mlme(NL80211_CMD_DISASSOCIATE, &leave),
            vec![Mlme::Ended {
                frame: Ending::Disassoc,
                sa: ME,
                da: AP,
                reason: 3
            }]
        );
        // The reason code is little-endian on the air.
        let big = mgmt_frame_bytes(SUBTYPE_DEAUTH, AP, ME, &[0x22, 0x01]);
        assert!(matches!(
            mlme(NL80211_CMD_DEAUTHENTICATE, &big)[..],
            [Mlme::Ended { reason: 0x0122, .. }]
        ));
    }

    #[test]
    fn only_a_successful_authentication_or_association_is_the_next_one() {
        let auth = |status: u16| {
            let mut body = vec![0, 0, 2, 0];
            body.extend_from_slice(&status.to_le_bytes());
            mgmt_frame_bytes(SUBTYPE_AUTH, AP, ME, &body)
        };
        assert_eq!(mlme(NL80211_CMD_AUTHENTICATE, &auth(0)), vec![Mlme::Next]);
        assert!(mlme(NL80211_CMD_AUTHENTICATE, &auth(1)).is_empty());
        let assoc = |sub: u8, status: u16| {
            let mut body = vec![0x31, 0x04];
            body.extend_from_slice(&status.to_le_bytes());
            body.extend_from_slice(&[1, 0xc0]);
            mgmt_frame_bytes(sub, AP, ME, &body)
        };
        assert_eq!(
            mlme(NL80211_CMD_ASSOCIATE, &assoc(SUBTYPE_ASSOC_RESP, 0)),
            vec![Mlme::Next]
        );
        assert_eq!(
            mlme(NL80211_CMD_ASSOCIATE, &assoc(SUBTYPE_REASSOC_RESP, 0)),
            vec![Mlme::Next]
        );
        assert!(mlme(NL80211_CMD_ASSOCIATE, &assoc(SUBTYPE_ASSOC_RESP, 17)).is_empty());
        // A connection made, or a roam the driver did itself.
        let ok = mlme_message(
            29,
            NL80211_CMD_CONNECT,
            &[(NL80211_ATTR_STATUS_CODE, &0u16.to_ne_bytes())],
        );
        let failed = mlme_message(
            29,
            NL80211_CMD_CONNECT,
            &[(NL80211_ATTR_STATUS_CODE, &1u16.to_ne_bytes())],
        );
        let roam = mlme_message(29, NL80211_CMD_ROAM, &[]);
        let mut out = Vec::new();
        parse_mlme_packet(&[ok, failed, roam].concat(), 29, &mut out);
        assert_eq!(out, vec![Mlme::Next, Mlme::Next]);
    }

    #[test]
    fn anything_else_on_the_group_is_passed_over() {
        let kick = mgmt_frame_bytes(SUBTYPE_DEAUTH, AP, ME, &4u16.to_le_bytes());
        // Another family, another command, a frame that is not management,
        // the wrong subtype for the command, a frame cut short.
        let other_family = mlme_message(
            30,
            NL80211_CMD_DEAUTHENTICATE,
            &[(NL80211_ATTR_FRAME, &kick)],
        );
        let unprotected = mlme_message(29, 70, &[(NL80211_ATTR_FRAME, &kick)]);
        let mut data = kick.clone();
        data[0] |= 0x08;
        let not_mgmt = mlme_message(
            29,
            NL80211_CMD_DEAUTHENTICATE,
            &[(NL80211_ATTR_FRAME, &data)],
        );
        let wrong = mlme_message(29, NL80211_CMD_DISASSOCIATE, &[(NL80211_ATTR_FRAME, &kick)]);
        let short = mlme_message(
            29,
            NL80211_CMD_DEAUTHENTICATE,
            &[(NL80211_ATTR_FRAME, &kick[..25])],
        );
        let no_frame = mlme_message(29, NL80211_CMD_DEAUTHENTICATE, &[]);
        let mut out = Vec::new();
        parse_mlme_packet(
            &[other_family, unprotected, not_mgmt, wrong, short, no_frame].concat(),
            29,
            &mut out,
        );
        assert!(out.is_empty(), "{out:?}");
        // A datagram of many is read for at most MLME_PER_PACKET.
        let one = mlme_message(
            29,
            NL80211_CMD_DEAUTHENTICATE,
            &[(NL80211_ATTR_FRAME, &kick)],
        );
        parse_mlme_packet(&one.repeat(40), 29, &mut out);
        assert_eq!(out.len(), MLME_PER_PACKET);
    }

    proptest::proptest! {
        /// Whatever the kernel, or something answering in its place, sends:
        /// an answer or none, never a panic and never a loop.
        #[test]
        fn no_bytes_break_the_wifi_parsers(mut b in proptest::collection::vec(proptest::num::u8::ANY, 0..600)) {
            let _ = parse_bss_attr(&b);
            let _ = parse_bss_load(&b);
            let (mut found, mut intr) = (None, false);
            let _ = parse_scan_packet(&b, 29, 1, &mut found, &mut intr);
            let _ = parse_station_packet(&b, 29, 1);
            let _ = parse_family(&b, 1, MLME_GROUP);
            let _ = mcast_group(&b, MLME_GROUP);
            let mut events = Vec::new();
            parse_mlme_packet(&b, 29, &mut events);
            assert!(events.len() <= MLME_PER_PACKET);
            for cmd in [37, 38, 39, 40] {
                let _ = mgmt_frame(cmd, &b);
            }
            // The same behind a header that is believed.
            if b.len() >= NLMSG_HDRLEN + GENLMSGHDR_LEN {
                let len = b.len() as u32;
                b[0..4].copy_from_slice(&len.to_ne_bytes());
                b[4..6].copy_from_slice(&29u16.to_ne_bytes());
                b[8..12].copy_from_slice(&1u32.to_ne_bytes());
                b[NLMSG_HDRLEN] = NL80211_CMD_NEW_SCAN_RESULTS;
                let _ = parse_scan_packet(&b, 29, 1, &mut found, &mut intr);
                b[NLMSG_HDRLEN] = NL80211_CMD_NEW_STATION;
                let _ = parse_station_packet(&b, 29, 1);
            }
        }
    }

    #[test]
    fn rate_info_maps_every_phy_and_width_and_survives_malformed_nlas() {
        for (attr, want_phy) in [
            (NL80211_RATE_INFO_EHT_MCS, "be"),
            (NL80211_RATE_INFO_HE_MCS, "ax"),
            (NL80211_RATE_INFO_VHT_MCS, "ac"),
            (NL80211_RATE_INFO_MCS, "n"),
        ] {
            let mut b = Vec::new();
            push_nla(&mut b, attr, &[1u8]);
            push_nla(&mut b, NL80211_RATE_INFO_BITRATE, &3000u16.to_ne_bytes());
            let r = parse_rate_info(&b);
            assert_eq!(r.phy, Some(want_phy));
            assert_eq!(r.mbps, Some(300.0));
        }
        for (attr, want_w) in [
            (NL80211_RATE_INFO_320_MHZ_WIDTH, 320),
            (NL80211_RATE_INFO_160_MHZ_WIDTH, 160),
            (NL80211_RATE_INFO_80P80_MHZ_WIDTH, 160),
            (NL80211_RATE_INFO_80_MHZ_WIDTH, 80),
            (NL80211_RATE_INFO_40_MHZ_WIDTH, 40),
            (NL80211_RATE_INFO_10_MHZ_WIDTH, 10),
            (NL80211_RATE_INFO_5_MHZ_WIDTH, 5),
        ] {
            let mut b = Vec::new();
            push_nla(&mut b, attr, &[]);
            assert_eq!(parse_rate_info(&b).width_mhz, Some(want_w));
        }
        // Zero-length or oversized NLA headers terminate instead of looping.
        assert_eq!(NlaIter::new(&[0, 0, 1, 0]).count(), 0);
        assert_eq!(NlaIter::new(&[2, 0, 1, 0]).count(), 0);
        assert_eq!(NlaIter::new(&[200, 0, 1, 0, 1, 2]).count(), 0);
        let mut found = None;
        let mut intr = false;
        assert_eq!(
            parse_scan_packet(&[0u8; 16], 29, 1, &mut found, &mut intr),
            DumpStep::Error(None)
        );
    }
}
