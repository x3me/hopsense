//! Why the Wi-Fi dropped: the `kicks` module (`design/wifi-drops.md`), a
//! port of Nexthop's `linkevents.py` and `LinkWatch._blame`.
//!
//! A BSSID change or a gap in the link is only a fact: the computer was on
//! one radio and then on another, or on none for a while. Whether that was
//! this computer's decision, the access point's, or a link that fell over
//! is three problems with three owners. The kernel says which: every
//! deauthentication and disassociation frame this computer sends or
//! receives is reported on `nl80211`'s `mlme` multicast group, with its
//! sender, its receiver and its 802.11 reason code, and the authentication
//! that follows is reported too.
//!
//! - The access point as the sender is a kick ([`By::Ap`]).
//! - This computer as the sender with the next authentication within
//!   [`ROAM_FOLLOW_S`] is a roam it chose ([`By::ThisComputer`]): Linux's
//!   mac80211 sends that frame from inside the call that starts the next
//!   authentication, so the delay is milliseconds.
//! - Anything else this computer sent is a drop ([`By::Link`]): a lost link
//!   is followed by a scan first, and its delay is seconds.
//!
//! The frames' addresses are compared with the access point's and dropped:
//! they are held in memory, at most [`MAX_FRAMES`] of them, and never
//! stored or sent. What is kept is the [`Cause`]: who, the code and its
//! words, from `spec/wifi-reasons.json`.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use crate::platform::nl80211::Mlme;

/// A frame this computer sent followed by the next authentication within
/// this long is a roam: the two sit orders of magnitude apart (Nexthop's
/// `ROAM_FOLLOW_S`).
pub const ROAM_FOLLOW_S: f64 = 1.0;
/// The most frames kept (Nexthop's `MAX_CAUSES`).
pub const MAX_FRAMES: usize = 64;
/// How far before the link was last seen a frame may lie and still be the
/// one that ended it: the readings are a second apart.
pub const WINDOW_SLACK_S: f64 = 2.0;
/// A wait shorter than this is not said: it is the roam's own handshake.
pub const SAID_FROM_S: f64 = 0.5;

/// Who ended the association.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum By {
    /// The access point sent the frame: a kick.
    Ap,
    /// This computer sent it on its way to another access point: a roam.
    ThisComputer,
    /// This computer sent it because the link was lost: a drop.
    Link,
}

impl By {
    pub fn word(self) -> &'static str {
        match self {
            By::Ap => "ap",
            By::ThisComputer => "this-computer",
            By::Link => "link",
        }
    }
}

/// Why an association ended, as the history keeps it and the wire carries
/// it past the upload gate. No address.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cause {
    pub by: By,
    /// The frame's 802.11 reason code.
    pub reason: u16,
    /// The code's words for its sender, absent for a code with none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason_text: Option<String>,
}

impl Cause {
    /// `reason 4: inactivity`, or `reason 77` for a code with no words.
    pub fn phrase(&self) -> String {
        reason_phrase(self.reason, self.by == By::Ap)
    }

    /// `kicked by the access point (reason 4: inactivity)`, the clause an
    /// event's sentence carries; `None` for a roam, whose sentence is its
    /// own.
    pub fn clause(&self) -> Option<String> {
        let lead = self.lead()?;
        Some(format!("{lead} ({})", self.phrase()))
    }

    /// `detail` with this cause's ` (reason …)` taken out, for a row that
    /// keeps the code behind an (i); `detail` as it is when it does not
    /// carry it (a roam, or words from another release).
    pub fn without_reason(&self, detail: &str) -> String {
        detail.replacen(&format!(" ({})", self.phrase()), "", 1)
    }

    /// `kicked by the access point`, without the code: the panel's row,
    /// with the code behind its (i).
    pub fn lead(&self) -> Option<&'static str> {
        let w = words();
        match self.by {
            By::Ap => Some(w.by.ap.as_str()),
            By::Link => Some(w.by.link.as_str()),
            By::ThisComputer => None,
        }
    }
}

// ------------------------------------------------------------------ words

/// `spec/wifi-reasons.json`, which the sink holds a copy of.
pub const WORDS_JSON: &str = include_str!("../../spec/wifi-reasons.json");

#[derive(Debug, Deserialize)]
pub struct Words {
    pub version: String,
    pub by: ByWords,
    pub rejoined: String,
    pub reason: String,
    pub reason_bare: String,
    pub reasons: BTreeMap<u16, Entry>,
    pub ap_reasons: BTreeMap<u16, Entry>,
    pub this_computer_reasons: BTreeMap<u16, Entry>,
}

#[derive(Debug, Deserialize)]
pub struct ByWords {
    pub ap: String,
    pub link: String,
}

#[derive(Debug, Deserialize)]
pub struct Entry {
    pub words: String,
    pub source: String,
}

pub fn words() -> &'static Words {
    static WORDS: OnceLock<Words> = OnceLock::new();
    WORDS.get_or_init(|| serde_json::from_str(WORDS_JSON).expect("spec/wifi-reasons.json"))
}

/// A code's words for its sender: the sender's own for the three codes
/// whose meaning depends on it, else the code's.
pub fn reason_words(code: u16, by_ap: bool) -> Option<&'static str> {
    let w = words();
    let side = if by_ap {
        &w.ap_reasons
    } else {
        &w.this_computer_reasons
    };
    side.get(&code)
        .or_else(|| w.reasons.get(&code))
        .map(|e| e.words.as_str())
}

/// `reason 2: previous authentication no longer valid`; our words only,
/// never anything from the air.
pub fn reason_phrase(code: u16, by_ap: bool) -> String {
    let w = words();
    match reason_words(code, by_ap) {
        Some(words) => w
            .reason
            .replace("{code}", &code.to_string())
            .replace("{words}", words),
        None => w.reason_bare.replace("{code}", &code.to_string()),
    }
}

/// The first letter in capitals, for a clause that leads its sentence.
pub fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

// ------------------------------------------------------------------ frames

/// One frame that ended an association, in memory only.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Frame {
    at: f64,
    sa: [u8; 6],
    da: [u8; 6],
    reason: u16,
    /// When the next authentication was seen, once it has been.
    next_at: Option<f64>,
}

/// The newest frames, for the link watch to ask about.
#[derive(Debug, Default)]
pub struct Frames {
    ring: VecDeque<Frame>,
    /// Notifications taken, for the measurement of what it costs.
    pub taken: u64,
}

/// The listener's ring, shared with the link watch.
pub type Shared = Arc<Mutex<Frames>>;

pub fn shared() -> Shared {
    Arc::new(Mutex::new(Frames::default()))
}

/// What was seen of the frame that ended an association.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen {
    pub at: f64,
    /// The access point sent it.
    pub by_ap: bool,
    pub reason: u16,
    /// Seconds from it to the next authentication, `None` if none yet.
    pub follow_s: Option<f64>,
}

impl Frames {
    /// Keep one notification, seen at `at`.
    pub fn note(&mut self, at: f64, event: Mlme) {
        self.taken = self.taken.saturating_add(1);
        match event {
            Mlme::Ended { sa, da, reason, .. } => {
                if self.ring.len() == MAX_FRAMES {
                    self.ring.pop_front();
                }
                self.ring.push_back(Frame {
                    at,
                    sa,
                    da,
                    reason,
                    next_at: None,
                });
            }
            // Only the newest frame is still waiting for its follow-up.
            Mlme::Next => {
                if let Some(f) = self.ring.back_mut().filter(|f| f.next_at.is_none()) {
                    f.next_at = Some(at);
                }
            }
        }
    }

    /// The newest frame within `window` seconds of `now` that ended an
    /// association with `bssid`, either way (Nexthop's `cause_for`).
    pub fn seen(&self, bssid: [u8; 6], now: f64, window: f64) -> Option<Seen> {
        for f in self.ring.iter().rev() {
            if now - f.at > window {
                break;
            }
            if f.sa != bssid && f.da != bssid {
                continue;
            }
            return Some(Seen {
                at: f.at,
                by_ap: f.sa == bssid,
                reason: f.reason,
                follow_s: f.next_at.map(|n| (n - f.at).max(0.0)),
            });
        }
        None
    }

    /// Forget every frame: a fresh watch, or the module switched off.
    pub fn clear(&mut self) {
        self.ring.clear();
    }

    pub fn len(&self) -> usize {
        self.ring.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }
}

/// Who ended it, by Nexthop's rule (`LinkWatch._blame`): the access point
/// as the sender is a kick; this computer as the sender, with no
/// disconnection confirmed (`gap_s` `None`) and the next authentication
/// within [`ROAM_FOLLOW_S`], is a roam; anything else is a drop.
pub fn blame(seen: &Seen, gap_s: Option<f64>) -> Cause {
    let by = if seen.by_ap {
        By::Ap
    } else if gap_s.is_none() && seen.follow_s.is_some_and(|f| f < ROAM_FOLLOW_S) {
        By::ThisComputer
    } else {
        By::Link
    };
    Cause {
        by,
        reason: seen.reason,
        reason_text: reason_words(seen.reason, by == By::Ap).map(str::to_string),
    }
}

/// A BSSID as the link reading holds it (`02:00:00:00:00:aa`), as bytes.
pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut out = [0u8; 6];
    let mut parts = s.split(':');
    for b in &mut out {
        let p = parts.next()?;
        if p.len() != 2 {
            return None;
        }
        *b = u8::from_str_radix(p, 16).ok()?;
    }
    parts.next().is_none().then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::nl80211::Ending;

    const AP: [u8; 6] = [0x02, 0, 0, 0, 0, 0xaa];
    const OTHER: [u8; 6] = [0x02, 0, 0, 0, 0, 0xbb];
    const ME: [u8; 6] = [0x02, 0, 0, 0, 0, 0x01];

    fn ended(sa: [u8; 6], da: [u8; 6], reason: u16) -> Mlme {
        Mlme::Ended {
            frame: Ending::Deauth,
            sa,
            da,
            reason,
        }
    }

    #[test]
    fn the_words_are_nexthops_and_every_entry_names_its_source() {
        let w = words();
        assert_eq!(w.version, "1.0.0");
        for side in [&w.reasons, &w.ap_reasons, &w.this_computer_reasons] {
            for (code, e) in side {
                assert!(!e.words.is_empty(), "{code}");
                assert!(e.source.contains("802.11"), "{code}: {}", e.source);
                assert!(e.source.contains(&format!("code {code}")), "{code}");
            }
        }
        // The three whose meaning depends on the sender, and only those.
        let sided: Vec<_> = w.ap_reasons.keys().copied().collect();
        assert_eq!(sided, vec![3, 4, 8]);
        assert_eq!(
            w.this_computer_reasons.keys().copied().collect::<Vec<_>>(),
            sided
        );
        assert!(sided.iter().all(|c| !w.reasons.contains_key(c)));
        assert_eq!(reason_phrase(4, true), "reason 4: inactivity");
        assert_eq!(reason_phrase(4, false), "reason 4: beacon loss");
        assert_eq!(
            reason_phrase(2, false),
            "reason 2: previous authentication no longer valid"
        );
        assert_eq!(reason_phrase(77, true), "reason 77");
    }

    #[test]
    fn the_access_point_as_sender_is_a_kick() {
        let mut f = Frames::default();
        f.note(100.0, ended(AP, ME, 4));
        f.note(100.004, Mlme::Next);
        let seen = f.seen(AP, 101.0, 3.0).unwrap();
        assert!(seen.by_ap);
        let c = blame(&seen, None);
        assert_eq!(c.by, By::Ap);
        assert_eq!(c.reason_text.as_deref(), Some("inactivity"));
        assert_eq!(
            c.clause().as_deref(),
            Some("kicked by the access point (reason 4: inactivity)")
        );
    }

    #[test]
    fn this_computer_moving_on_at_once_is_a_roam_and_after_a_scan_a_drop() {
        let mut f = Frames::default();
        f.note(100.0, ended(ME, AP, 3));
        f.note(100.003, Mlme::Next);
        let roam = blame(&f.seen(AP, 101.0, 3.0).unwrap(), None);
        assert_eq!(roam.by, By::ThisComputer);
        assert_eq!(roam.clause(), None, "a roam keeps its own sentence");

        let mut f = Frames::default();
        f.note(100.0, ended(ME, AP, 4));
        f.note(103.2, Mlme::Next);
        let seen = f.seen(AP, 104.0, 5.0).unwrap();
        assert!((seen.follow_s.unwrap() - 3.2).abs() < 1e-9);
        let drop = blame(&seen, None);
        assert_eq!(drop.by, By::Link);
        assert_eq!(
            drop.clause().as_deref(),
            Some("dropped by this computer (reason 4: beacon loss)")
        );
        // No follow-up seen yet is no roam either.
        let mut f = Frames::default();
        f.note(100.0, ended(ME, AP, 3));
        assert_eq!(blame(&f.seen(AP, 100.5, 3.0).unwrap(), None).by, By::Link);
        // A confirmed disconnection is never a roam, however quick the
        // follow-up was.
        let mut f = Frames::default();
        f.note(100.0, ended(ME, AP, 3));
        f.note(100.001, Mlme::Next);
        assert_eq!(
            blame(&f.seen(AP, 110.0, 12.0).unwrap(), Some(9.0)).by,
            By::Link
        );
    }

    #[test]
    fn only_a_frame_about_this_access_point_and_within_the_window_counts() {
        let mut f = Frames::default();
        f.note(100.0, ended(OTHER, ME, 4));
        assert_eq!(f.seen(AP, 101.0, 3.0), None, "another access point's");
        f.note(100.0, ended(AP, ME, 4));
        assert_eq!(f.seen(AP, 104.0, 3.0), None, "too long ago");
        assert!(f.seen(AP, 102.0, 3.0).is_some());
        // The newest wins; the follow-up goes only to the newest.
        f.note(101.0, ended(AP, ME, 15));
        f.note(101.5, Mlme::Next);
        f.note(101.7, Mlme::Next);
        let s = f.seen(AP, 102.0, 3.0).unwrap();
        assert_eq!((s.reason, s.follow_s), (15, Some(0.5)));
    }

    #[test]
    fn the_ring_is_bounded() {
        let mut f = Frames::default();
        for i in 0..(MAX_FRAMES as u16 * 3) {
            f.note(f64::from(i), ended(AP, ME, i));
        }
        assert_eq!(f.len(), MAX_FRAMES);
        assert_eq!(f.taken, MAX_FRAMES as u64 * 3);
        f.clear();
        assert!(f.is_empty());
    }

    #[test]
    fn a_bssid_is_read_back_only_whole() {
        assert_eq!(parse_mac("02:00:00:00:00:aa"), Some(AP));
        assert_eq!(parse_mac("02:00:00:00:00"), None);
        assert_eq!(parse_mac("02:00:00:00:00:aa:01"), None);
        assert_eq!(parse_mac("02:00:00:00:00:zz"), None);
        assert_eq!(parse_mac("2:00:00:00:00:aa"), None);
        assert_eq!(parse_mac(""), None);
    }

    #[test]
    fn the_cause_on_the_wire_has_no_address_and_its_words() {
        let c = Cause {
            by: By::Ap,
            reason: 4,
            reason_text: Some("inactivity".into()),
        };
        assert_eq!(
            serde_json::to_string(&c).unwrap(),
            r#"{"by":"ap","reason":4,"reason_text":"inactivity"}"#
        );
        let bare = Cause {
            by: By::Link,
            reason: 77,
            reason_text: None,
        };
        assert_eq!(
            serde_json::to_string(&bare).unwrap(),
            r#"{"by":"link","reason":77}"#
        );
        assert_eq!(capitalised("kicked"), "Kicked");
        assert_eq!(
            c.without_reason("Kicked by the access point (reason 4: inactivity) \u{b7} rejoined"),
            "Kicked by the access point \u{b7} rejoined"
        );
        assert_eq!(
            c.without_reason("Roamed to another access point"),
            "Roamed to another access point"
        );
    }
}
