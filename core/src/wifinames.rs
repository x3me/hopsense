//! The Wi-Fi network's name and the person's own names for access points,
//! shown on this computer and nowhere else (design/wifi-names.md).
//!
//! - **The network's name** (SSID) is read where the platform gives it
//!   without asking for anything: on Linux from the access point's own
//!   elements in the scan entry the link reading already asks for, on
//!   Windows from the connection attributes on the builds where they are
//!   not behind Location (before 11 24H2). macOS gives it only with
//!   Location, which the agent never asks for.
//! - **An access point's name** is the person's: a line `bssid,ap_name` in
//!   [`ACCESS_POINTS_FILE`], beside `config.toml` in the state folder, the
//!   shape of Nexthop's `bssid_to_ap_inventory.csv` so that file can be
//!   copied as it is.
//!
//! Both are text a stranger may choose (an SSID is 32 bytes a neighbour
//! sets), so every one is passed through [`clean_name`] before anything
//! holds it. Neither is stored with an address, sent, or put in a report:
//! the BSSID stays in memory as before, and a name reaches the history only
//! as the words of a local event ([`ApPair`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// The 802.11 maximum is 32 bytes, so an SSID never decodes to more than 32
/// characters.
pub const SSID_MAX_CHARS: usize = 32;
/// An access point's name, as shown.
pub const NAME_MAX_CHARS: usize = 64;
/// A name longer than this in the file is not a name: the line is passed
/// over (Nexthop's rule).
pub const NAME_IN_FILE_MAX_CHARS: usize = 128;
/// The person's names for their access points, in the state folder.
pub const ACCESS_POINTS_FILE: &str = "access-points.csv";
/// The most of the file read; a longer one names nothing.
pub const FILE_MAX_BYTES: usize = 128 * 1024;
/// The most names kept from it.
pub const MAX_NAMES: usize = 4096;
/// How often the file's size and time are looked at, at most.
pub const CHECK_EVERY_S: f64 = 10.0;

/// What stands in for a character that may not be shown.
const REPLACEMENT: char = '\u{FFFD}';

/// Nexthop's `net.clean_name` (0.2.61): a name safe to show, log and put in
/// a line of text, at most `limit` characters.
///
/// Every character that is not shown as itself becomes U+FFFD, so a name
/// made to look like another reads as tampered with rather than as the
/// other one with a piece missing: the controls (a newline would forge a
/// line), the format characters (the bidi overrides that reverse what
/// follows, the zero-width joiners), the line and paragraph separators,
/// and the noncharacters. Letters, marks, digits, punctuation, symbols,
/// ordinary spaces and emoji pass untouched. Unassigned code points are not
/// told apart (there is no table of them here); they show as a box, never
/// as something else.
pub fn clean_name(text: &str, limit: usize) -> String {
    text.chars()
        .take(limit)
        .map(|c| if shown_as_itself(c) { c } else { REPLACEMENT })
        .collect()
}

fn shown_as_itself(c: char) -> bool {
    !(c.is_control() || format_char(c) || matches!(c, '\u{2028}' | '\u{2029}') || nonchar(c))
}

/// Unicode's general category Cf (format), as of Unicode 16.
fn format_char(c: char) -> bool {
    matches!(c as u32,
        0x00AD
        | 0x0600..=0x0605
        | 0x061C
        | 0x06DD
        | 0x070F
        | 0x0890..=0x0891
        | 0x08E2
        | 0x180E
        | 0x200B..=0x200F
        | 0x202A..=0x202E
        | 0x2060..=0x2064
        | 0x2066..=0x206F
        | 0xFEFF
        | 0xFFF9..=0xFFFB
        | 0x110BD
        | 0x110CD
        | 0x13430..=0x1343F
        | 0x1BCA0..=0x1BCA3
        | 0x1D173..=0x1D17A
        | 0xE0001
        | 0xE0020..=0xE007F)
}

/// The 66 noncharacters: U+FDD0 to U+FDEF and the last two of every plane.
fn nonchar(c: char) -> bool {
    let n = c as u32;
    (0xFDD0..=0xFDEF).contains(&n) || n & 0xFFFE == 0xFFFE
}

/// A name as shown: cleaned, and nothing when nothing but spaces is left.
fn shown(text: &str, limit: usize) -> Option<String> {
    let name = clean_name(text.trim_matches(' '), limit);
    (!name.trim().is_empty()).then_some(name)
}

/// The network's name from the bytes the access point sent: nothing for a
/// hidden network (no bytes, or all of them zero), else the bytes as UTF-8
/// with anything that is not replaced, cleaned and at most 32 characters.
/// Zeros after the name are padding, not part of it.
pub fn ssid_from_bytes(raw: &[u8]) -> Option<String> {
    let raw = &raw[..raw.len().min(32)];
    let end = raw.iter().rposition(|b| *b != 0)? + 1;
    shown(&String::from_utf8_lossy(&raw[..end]), SSID_MAX_CHARS)
}

/// `iw` prints every byte of an SSID outside printable ASCII, and a
/// backslash, as `\xNN`: the bytes back (Nexthop's `_unescape_iw_ssid`).
pub fn unescape_iw(text: &str) -> Vec<u8> {
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && b.get(i + 1) == Some(&b'x') {
            let hex = b
                .get(i + 2..i + 4)
                .and_then(|h| std::str::from_utf8(h).ok());
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// An access point's address as six bytes, from `02:00:00:19:d6:20` or
/// `02-00-00-19-D6-20`.
pub fn parse_bssid(text: &str) -> Option<[u8; 6]> {
    let text = text.trim();
    if text.len() != 17 {
        return None;
    }
    let sep = text.as_bytes()[2];
    if sep != b':' && sep != b'-' {
        return None;
    }
    let mut out = [0u8; 6];
    let mut parts = text.split(sep as char);
    for slot in &mut out {
        let p = parts.next()?;
        if p.len() != 2 || !p.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        *slot = u8::from_str_radix(p, 16).ok()?;
    }
    parts.next().is_none().then_some(out)
}

/// The person's names for access points, by address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApNames {
    by_bssid: HashMap<[u8; 6], String>,
}

impl ApNames {
    /// The file's names. A header names its columns, `bssid` and `ap_name`
    /// (or `name`), in any order and any case, as Nexthop's file does; a
    /// file whose first line is already an address and a name has none.
    /// A line with no valid address, no name or a name over
    /// [`NAME_IN_FILE_MAX_CHARS`] is passed over, a later line for the same
    /// address wins, and at most [`MAX_NAMES`] are kept. Bytes that are not
    /// UTF-8 show as U+FFFD in the name they are in.
    pub fn parse(bytes: &[u8]) -> ApNames {
        let mut names = ApNames::default();
        if bytes.len() > FILE_MAX_BYTES {
            return names;
        }
        let text = String::from_utf8_lossy(bytes);
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
        let mut records = Records::new(text);
        let Some(first) = records.next() else {
            return names;
        };
        let column = |want: &[&str]| {
            first
                .iter()
                .position(|f| want.iter().any(|w| f.trim().eq_ignore_ascii_case(w)))
        };
        let (at_bssid, at_name, headed) = match (column(&["bssid"]), column(&["ap_name", "name"])) {
            (Some(b), Some(n)) => (b, n, true),
            _ if first.first().and_then(|f| parse_bssid(f)).is_some() => (0, 1, false),
            // A header without the two columns: nothing says which is which.
            _ => return names,
        };
        let rows = (!headed).then_some(first).into_iter().chain(records);
        for row in rows {
            let (Some(addr), Some(name)) = (row.get(at_bssid), row.get(at_name)) else {
                continue;
            };
            let Some(addr) = parse_bssid(addr) else {
                continue;
            };
            if name.trim().chars().count() > NAME_IN_FILE_MAX_CHARS {
                continue;
            }
            let Some(name) = shown(name, NAME_MAX_CHARS) else {
                continue;
            };
            if names.by_bssid.len() >= MAX_NAMES && !names.by_bssid.contains_key(&addr) {
                continue;
            }
            names.by_bssid.insert(addr, name);
        }
        names
    }

    /// The name of the access point at `bssid`, as a link reading holds it.
    pub fn get(&self, bssid: &str) -> Option<&str> {
        if self.by_bssid.is_empty() {
            return None;
        }
        self.by_bssid.get(&parse_bssid(bssid)?).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.by_bssid.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_bssid.is_empty()
    }
}

/// The double quote, named: a quote character literal reads to the egress
/// test as a string left open.
const QUOTE: char = '\u{22}';

/// Comma-separated records with RFC 4180's quotes (`"Hall, upstairs"`,
/// `""` for a quote inside them); a line break inside quotes is part of
/// the field, and [`clean_name`] makes it a U+FFFD.
struct Records<'a> {
    rest: std::str::Chars<'a>,
    done: bool,
}

impl<'a> Records<'a> {
    fn new(text: &'a str) -> Self {
        Records {
            rest: text.chars(),
            done: false,
        }
    }
}

impl Iterator for Records<'_> {
    type Item = Vec<String>;

    fn next(&mut self) -> Option<Vec<String>> {
        loop {
            if self.done {
                return None;
            }
            let mut fields = vec![String::new()];
            let mut quoted = false;
            let mut any = false;
            loop {
                let Some(c) = self.rest.next() else {
                    self.done = true;
                    break;
                };
                any = true;
                let field = fields.last_mut().expect("one field at least");
                match c {
                    QUOTE if quoted => {
                        if self.rest.clone().next() == Some(QUOTE) {
                            self.rest.next();
                            field.push(QUOTE);
                        } else {
                            quoted = false;
                        }
                    }
                    QUOTE if field.trim().is_empty() => {
                        field.clear();
                        quoted = true;
                    }
                    ',' if !quoted => fields.push(String::new()),
                    '\n' if !quoted => break,
                    '\r' if !quoted => {}
                    _ => field.push(c),
                }
            }
            if !any {
                return None;
            }
            // A blank line is no record.
            if fields.len() == 1 && fields[0].trim().is_empty() {
                continue;
            }
            return Some(fields);
        }
    }
}

/// What the file was when it was last read: a change of any of these reads
/// it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    ino: u64,
}

/// [`ApNames`] from the file, read again when it changes, looked at no more
/// often than every [`CHECK_EVERY_S`].
///
/// Looking is one `lstat`: nothing is read while the size, the time and
/// the file's identity stay as they were. The file is read through the
/// support collector's door (no link followed, nothing but a regular
/// file, at most [`FILE_MAX_BYTES`]); a link, a folder, a FIFO or a file
/// too long names nothing, as a missing one does.
#[derive(Debug)]
pub struct ApInventory {
    path: PathBuf,
    looked_at: Option<f64>,
    stamp: Option<Stamp>,
    names: Arc<ApNames>,
}

impl ApInventory {
    pub fn new(path: PathBuf) -> Self {
        ApInventory {
            path,
            looked_at: None,
            stamp: None,
            names: Arc::new(ApNames::default()),
        }
    }

    /// The file beside `config.toml` in a state folder.
    pub fn in_state_dir(state_dir: &Path) -> Self {
        Self::new(state_dir.join(ACCESS_POINTS_FILE))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Look at the file if [`CHECK_EVERY_S`] has passed (or the clock went
    /// back), and read it again if it changed. True when the names changed.
    pub fn refresh(&mut self, now: f64) -> bool {
        if self
            .looked_at
            .is_some_and(|t| (0.0..CHECK_EVERY_S).contains(&(now - t)))
        {
            return false;
        }
        self.looked_at = Some(now);
        let stamp = stamp_of(&self.path);
        if stamp == self.stamp {
            return false;
        }
        self.stamp = stamp;
        let names = match stamp {
            Some(_) => match crate::support::read_state_file(&self.path, FILE_MAX_BYTES) {
                Ok(Some(bytes)) => ApNames::parse(&bytes),
                _ => ApNames::default(),
            },
            None => ApNames::default(),
        };
        if names == *self.names {
            return false;
        }
        self.names = Arc::new(names);
        true
    }

    /// The names as last read.
    pub fn names(&self) -> Arc<ApNames> {
        self.names.clone()
    }
}

/// The file's size, time and identity, never through a link: a link or
/// anything but a regular file has none, so it names nothing.
fn stamp_of(path: &Path) -> Option<Stamp> {
    let m = std::fs::symlink_metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    Some(Stamp {
        len: m.len(),
        modified: m.modified().ok(),
        #[cfg(unix)]
        ino: std::os::unix::fs::MetadataExt::ino(&m),
    })
}

/// The access points a Wi-Fi event was about, by the person's names, kept
/// with the event in the history only (store v7): never queued, never in
/// a report. `from` is the one it left, `to` the one it joined.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApPair {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
}

impl ApPair {
    /// The pair, or nothing when neither end has a name.
    pub fn of(from: Option<&str>, to: Option<&str>) -> Option<ApPair> {
        let pair = ApPair {
            from: from.map(str::to_string),
            to: to.map(str::to_string),
        };
        (pair.from.is_some() || pair.to.is_some()).then_some(pair)
    }

    /// The clause a surface puts after the event's sentence: `Kitchen →
    /// Upstairs hallway`, `to Upstairs hallway`, `from Kitchen`. The same
    /// name at both ends is said once.
    pub fn clause(&self) -> Option<String> {
        match (self.from.as_deref(), self.to.as_deref()) {
            (Some(a), Some(b)) if a == b => Some(format!("at {a}")),
            (Some(a), Some(b)) => Some(format!("{a} \u{2192} {b}")),
            (None, Some(b)) => Some(format!("to {b}")),
            (Some(a), None) => Some(format!("from {a}")),
            (None, None) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_keeps_what_it_legitimately_contains() {
        for name in [
            "Home-5G",
            "Café Wi-Fi",
            "ホーム",
            "Sofia 🏠",
            "a b",
            "Ñandú",
        ] {
            assert_eq!(clean_name(name, NAME_MAX_CHARS), name);
        }
    }

    #[test]
    fn controls_format_characters_and_separators_read_as_tampered_with() {
        // A newline forged a line in Nexthop's report before 0.2.61.
        assert_eq!(
            clean_name("Cafe\ngateway 10.0.0.1", 64),
            "Cafe\u{FFFD}gateway 10.0.0.1"
        );
        assert_eq!(
            clean_name("a\tb\r\x1b[31m", 64),
            "a\u{FFFD}b\u{FFFD}\u{FFFD}[31m"
        );
        // The right-to-left override, which shows what follows it reversed.
        assert_eq!(clean_name("evil\u{202E}gnp", 64), "evil\u{FFFD}gnp");
        for c in [
            '\u{200B}',
            '\u{200D}',
            '\u{2066}',
            '\u{FEFF}',
            '\u{00AD}',
            '\u{E0041}',
        ] {
            assert_eq!(
                clean_name(&format!("x{c}y"), 64),
                "x\u{FFFD}y",
                "{:04X}",
                c as u32
            );
        }
        assert_eq!(clean_name("a\u{2028}b\u{2029}", 64), "a\u{FFFD}b\u{FFFD}");
        assert_eq!(
            clean_name("\u{FDD0}\u{FFFE}\u{10FFFF}", 64),
            "\u{FFFD}\u{FFFD}\u{FFFD}"
        );
        // C1 controls too.
        assert_eq!(clean_name("a\u{0085}b", 64), "a\u{FFFD}b");
    }

    #[test]
    fn a_name_is_cut_at_its_limit_in_characters() {
        let long = "é".repeat(40);
        assert_eq!(clean_name(&long, SSID_MAX_CHARS).chars().count(), 32);
        assert_eq!(clean_name(&"x".repeat(200), NAME_MAX_CHARS).len(), 64);
    }

    #[test]
    fn an_ssid_is_its_bytes_as_utf8_cleaned_and_at_most_32_bytes() {
        assert_eq!(ssid_from_bytes(b"Home-5G").as_deref(), Some("Home-5G"));
        // A hidden network: no bytes, or all of them zero.
        assert_eq!(ssid_from_bytes(b""), None);
        assert_eq!(ssid_from_bytes(&[0; 8]), None);
        assert_eq!(ssid_from_bytes(b"   "), None);
        // Bytes that are not UTF-8 show as replaced, the rest kept.
        assert_eq!(
            ssid_from_bytes(b"Caf\xe9 \xff").as_deref(),
            Some("Caf\u{FFFD} \u{FFFD}")
        );
        // 33 bytes or more: only 32 are an SSID.
        let s = ssid_from_bytes(&[b'a'; 40]).unwrap();
        assert_eq!(s.len(), 32);
        // Padding after the name is not shown; a zero inside it is.
        assert_eq!(ssid_from_bytes(b"Home\0\0\0").as_deref(), Some("Home"));
        assert_eq!(ssid_from_bytes(b"Ho\0me").as_deref(), Some("Ho\u{FFFD}me"));
        // A name made of controls is shown as tampered, not as nothing.
        assert_eq!(ssid_from_bytes(b"\n").as_deref(), Some("\u{FFFD}"));
    }

    #[test]
    fn iws_escapes_become_the_bytes_again() {
        let raw = unescape_iw(r"\xe3\x83\x9b\xe3\x83\xbc\xe3\x83\xa0 Wi-Fi");
        assert_eq!(ssid_from_bytes(&raw).as_deref(), Some("ホーム Wi-Fi"));
        assert_eq!(unescape_iw(r"a\\b"), br"a\\b".to_vec());
        assert_eq!(unescape_iw(r"\x0aX"), b"\nX".to_vec());
        assert_eq!(unescape_iw(r"bad \xZZ end\x"), br"bad \xZZ end\x".to_vec());
    }

    #[test]
    fn an_address_is_six_hex_pairs_with_colons_or_dashes() {
        let want = [0x02, 0x00, 0x00, 0x19, 0xd6, 0x20];
        assert_eq!(parse_bssid("02:00:00:19:d6:20"), Some(want));
        assert_eq!(parse_bssid("02-00-00-19-D6-20"), Some(want));
        assert_eq!(parse_bssid(" 02:00:00:19:D6:20 "), Some(want));
        for bad in [
            "02:00:00:19:d6",
            "02:00:00:19:d6:2g",
            "02:00-00:19:d6:20",
            "0200.0019.d620",
            "",
        ] {
            assert_eq!(parse_bssid(bad), None, "{bad}");
        }
    }

    #[test]
    fn nexthops_file_reads_as_it_is() {
        let file = "bssid,ap_name\n02:00:00:00:00:01,Upstairs hallway\r\n\
                    02:00:00:00:00:02,\"Kitchen, by the door\"\n\
                    02:00:00:00:00:03,\"The \"\"big\"\" one\"\n";
        let n = ApNames::parse(file.as_bytes());
        assert_eq!(n.len(), 3);
        assert_eq!(n.get("02:00:00:00:00:01"), Some("Upstairs hallway"));
        assert_eq!(n.get("02:00:00:00:00:02"), Some("Kitchen, by the door"));
        assert_eq!(n.get("02:00:00:00:00:03"), Some("The \"big\" one"));
        assert_eq!(n.get("02:00:00:00:00:04"), None);
        assert_eq!(n.get("not an address"), None);
    }

    #[test]
    fn the_columns_are_found_by_their_header_in_any_order() {
        let n = ApNames::parse(b"\xef\xbb\xbfName , floor, BSSID\nOffice,2,02-00-00-00-00-0A\n");
        assert_eq!(n.get("02:00:00:00:00:0a"), Some("Office"));
        // No header: an address and a name from the first line.
        let n = ApNames::parse(b"02:00:00:00:00:01,Hall\n\n02:00:00:00:00:02,Den\n");
        assert_eq!(n.len(), 2);
        // A header without the two columns names nothing.
        assert!(ApNames::parse(b"mac,label\n02:00:00:00:00:01,Hall\n").is_empty());
    }

    #[test]
    fn a_bad_line_is_passed_over_and_the_last_one_wins() {
        let long = "x".repeat(NAME_IN_FILE_MAX_CHARS + 1);
        let file = format!(
            "bssid,ap_name\n02:00:00:00:00:01,First\nnot-a-mac,Lost\n\
             02:00:00:00:00:02,\n02:00:00:00:00:03,{long}\n02:00:00:00:00:04\n\
             02:00:00:00:00:01,Second\n02:00:00:00:00:05,Evil\u{202E}\n"
        );
        let n = ApNames::parse(file.as_bytes());
        assert_eq!(n.get("02:00:00:00:00:01"), Some("Second"));
        assert_eq!(n.get("02:00:00:00:00:05"), Some("Evil\u{FFFD}"));
        assert_eq!(n.len(), 2);
        // A name long enough to keep is cut to what is shown.
        let file = format!("02:00:00:00:00:01,{}\n", "y".repeat(100));
        assert_eq!(
            ApNames::parse(file.as_bytes())
                .get("02:00:00:00:00:01")
                .map(str::len),
            Some(NAME_MAX_CHARS)
        );
    }

    #[test]
    fn the_file_is_bounded() {
        assert!(ApNames::parse(&vec![b'a'; FILE_MAX_BYTES + 1]).is_empty());
        let mut file = String::from("bssid,ap_name\n");
        for i in 0..(MAX_NAMES + 10) {
            let b = i.to_be_bytes();
            file.push_str(&format!(
                "02:00:{:02x}:{:02x}:{:02x}:{:02x},n{i}\n",
                b[4], b[5], b[6], b[7]
            ));
        }
        assert!(file.len() <= FILE_MAX_BYTES);
        assert_eq!(ApNames::parse(file.as_bytes()).len(), MAX_NAMES);
    }

    #[test]
    fn the_file_is_read_again_when_it_changes_and_only_then() {
        let dir = tempfile::tempdir().unwrap();
        let mut inv = ApInventory::in_state_dir(dir.path());
        assert!(!inv.refresh(0.0), "no file is no names");
        assert!(inv.names().is_empty());
        std::fs::write(inv.path(), "bssid,ap_name\n02:00:00:00:00:01,Hall\n").unwrap();
        // Not looked at again inside the interval.
        assert!(!inv.refresh(CHECK_EVERY_S - 1.0));
        assert!(inv.names().is_empty());
        assert!(inv.refresh(CHECK_EVERY_S));
        assert_eq!(inv.names().get("02:00:00:00:00:01"), Some("Hall"));
        // Unchanged: nothing read, nothing changed.
        assert!(!inv.refresh(2.0 * CHECK_EVERY_S));
        std::fs::write(inv.path(), "bssid,ap_name\n02:00:00:00:00:01,Landing\n").unwrap();
        assert!(inv.refresh(3.0 * CHECK_EVERY_S));
        assert_eq!(inv.names().get("02:00:00:00:00:01"), Some("Landing"));
        // A clock that went back looks again.
        std::fs::remove_file(inv.path()).unwrap();
        assert!(inv.refresh(0.0));
        assert!(inv.names().is_empty(), "a removed file names nothing");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_or_a_fifo_in_the_files_place_names_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("elsewhere");
        std::fs::write(&real, "02:00:00:00:00:01,Hall\n").unwrap();
        let mut inv = ApInventory::in_state_dir(dir.path());
        std::os::unix::fs::symlink(&real, inv.path()).unwrap();
        assert!(!inv.refresh(0.0));
        assert!(inv.names().is_empty(), "never through a link");
        std::fs::remove_file(inv.path()).unwrap();
        let path = std::ffi::CString::new(inv.path().as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid C string; mkfifo only makes the node.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        assert!(!inv.refresh(CHECK_EVERY_S));
        assert!(inv.names().is_empty(), "a FIFO is never opened");
    }

    /// What the names cost the loop, per operation, in a release build
    /// (run by hand: `cargo test --release -p hopsense-core --lib
    /// wifinames::tests::the_names_own_cost -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn the_names_own_cost() {
        use std::time::Instant;
        let n = 200_000u32;
        let raw = b"HomeNet-5G \xe3\x83\x9b\xe3\x83\xbc\xe3\x83\xa0";
        let t = Instant::now();
        for _ in 0..n {
            std::hint::black_box(ssid_from_bytes(std::hint::black_box(raw)));
        }
        let ssid_ns = t.elapsed().as_nanos() as f64 / n as f64;
        let mut file = String::from("bssid,ap_name\n");
        for i in 0..40u8 {
            file.push_str(&format!("02:00:00:00:00:{i:02x},Access point {i}\n"));
        }
        let names = ApNames::parse(file.as_bytes());
        let t = Instant::now();
        for _ in 0..n {
            std::hint::black_box(names.get(std::hint::black_box("02:00:00:00:00:1f")));
        }
        let get_ns = t.elapsed().as_nanos() as f64 / n as f64;
        let t = Instant::now();
        for _ in 0..1000 {
            std::hint::black_box(ApNames::parse(std::hint::black_box(file.as_bytes())));
        }
        let parse_us = t.elapsed().as_micros() as f64 / 1000.0;
        let dir = tempfile::tempdir().unwrap();
        let mut inv = ApInventory::in_state_dir(dir.path());
        std::fs::write(inv.path(), &file).unwrap();
        inv.refresh(0.0);
        let looks = 20_000u32;
        let t = Instant::now();
        for i in 0..looks {
            // Every call past the interval: one lstat, nothing read.
            std::hint::black_box(inv.refresh((i as f64 + 1.0) * CHECK_EVERY_S));
        }
        let look_ns = t.elapsed().as_nanos() as f64 / looks as f64;
        eprintln!(
            "ssid_from_bytes {ssid_ns:.0} ns · lookup {get_ns:.0} ns · \
             parse 40 names {parse_us:.1} µs · look at the file {look_ns:.0} ns"
        );
    }

    #[test]
    fn a_pair_says_its_ends() {
        let p = |a: Option<&str>, b: Option<&str>| ApPair::of(a, b).and_then(|p| p.clause());
        assert_eq!(
            p(Some("Kitchen"), Some("Hall")).as_deref(),
            Some("Kitchen \u{2192} Hall")
        );
        assert_eq!(p(None, Some("Hall")).as_deref(), Some("to Hall"));
        assert_eq!(p(Some("Kitchen"), None).as_deref(), Some("from Kitchen"));
        assert_eq!(p(Some("Hall"), Some("Hall")).as_deref(), Some("at Hall"));
        assert_eq!(ApPair::of(None, None), None);
        let json = serde_json::to_string(&ApPair::of(None, Some("Hall")).unwrap()).unwrap();
        assert_eq!(json, r#"{"to":"Hall"}"#);
    }
}
