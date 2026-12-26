# The Wi-Fi's names

Which Wi-Fi a computer is on, and which access point of it, is the first
thing a person asks when the near leg goes bad: "is it the hallway one
again?". Since 2026-12-25 the agent says both on this computer: the
network's name (SSID) where the platform gives it without asking for
anything, and the person's own name for each access point from a file they
write. Neither leaves the computer. The code is `core/src/wifinames.rs`
(the cleaning, the file and the pair an event keeps), the readers in
`core/src/platform/nl80211.rs`, `core/src/wifi.rs` (`iw`) and
`core/src/platform/win_wlan.rs`, `agent/src/linkwatch.rs` (the events) and
the panel's `view.rs`. The rules are Nexthop's (`net.clean_name`,
`ApInventory`, 0.2.49 to 0.2.61) `[R]`.

Tiers: `[V]` primary source · `[R]` our own measurement or code · `[I]`
inference · `[D]` decision.

## Where the network's name comes from

- **Linux** `[R]`: the scan entry of the associated access point, which the
  link reading already asks `nl80211` for, carries the access point's own
  information elements; the SSID is element 0 (IEEE Std 802.11-2020,
  9.4.2.2) `[V]`. No call, no process and no permission is added. The
  probe answer's elements are read before the beacon's, because a hidden
  network's beacon carries zeros. Where `nl80211` is not available the
  `iw dev <iface> link` fallback's `SSID:` line is read, `iw`'s `\xNN`
  escapes turned back into bytes.
- **Windows** `[R]`: the connection attributes the older Wi-Fi path already
  reads (`wlan_intf_opcode_current_connection`) carry it, on the builds
  where they are not behind Location (before 11 24H2). On 24H2 and later
  the agent reads the link from the realtime opcode, which omits it, and
  no call is made to get it: the panel's (i) says the name is not
  available there without Location.
- **macOS**: CoreWLAN returns no SSID or BSSID without Location, and the
  agent never asks for it (`platform/macos_wifi.rs`, whose source test
  forbids the calls). The panel's (i) says so.

No platform is asked for a permission, and none prompts.

## Clean before anything holds it

An SSID is 32 bytes a neighbour chooses, and a name in the file is text the
person pasted from anywhere: either reaches a line the person reads. Before
any of them is kept, `clean_name` (Nexthop's, 0.2.61) makes every character
that is not shown as itself a U+FFFD, so a name made to look like another
reads as tampered with rather than as the other with a piece missing:

- the controls, C0 and C1 (a newline once forged lines in Nexthop's
  report);
- the format characters (Unicode's Cf: the bidi overrides that reverse
  what follows, the zero-width joiners, the tag characters);
- the line and paragraph separators, and the noncharacters.

Letters, marks, digits, punctuation, symbols, spaces and emoji pass
untouched. An SSID is decoded as UTF-8 with anything that is not replaced,
zeros after it dropped as padding, at most 32 characters; an access point's
name at most 64. Unassigned code points are not told apart (no table of
them is carried): they show as a box, never as something else. Every
surface renders the names as text, never as markup.

## The person's names for access points

A file beside `config.toml` in the agent's state folder,
`access-points.csv` (`~/.local/state/hopsense/` on Linux, `~/Library/
Application Support/HopSense/` on a Mac, `%LOCALAPPDATA%\HopSense\` on
Windows), in the shape of Nexthop's `bssid_to_ap_inventory.csv`, so a
person moving from the Omarchy plugin copies theirs as it is:

```
bssid,ap_name
02:00:00:19:d6:20,Upstairs hallway
02:00:00:19:d6:24,"Kitchen, by the door"
```

- The header names its columns, `bssid` and `ap_name` (or `name`), in any
  order and case. A file whose first line is already an address and a name
  needs none; a header without both columns names nothing.
- Addresses with colons or dashes, in either case. Quotes as in RFC 4180.
  A later line for an address wins. A line without a valid address or a
  name, or with a name over 128 characters, is passed over.
- Bounded: at most 128 KB read, at most 4,096 names kept. The file is read
  through the support collector's door: never through a link, nothing but
  a regular file (a FIFO is never opened), so a missing, linked, too long
  or odd file names nothing.
- **Reloaded when it changes, at no cost per tick.** While the route is on
  Wi-Fi the agent looks at the file's size, time and identity at most every
  ten seconds (one `lstat`) and reads it again only when one of them
  changed; off Wi-Fi it does not look at all. A name is then a hash lookup
  by the address the link reading already holds in memory.

A person on macOS or on Windows 11 24H2 can write the file, but the agent
has no address to look up there, so no name is shown.

## What is kept and what is said

- **`live.json`** carries `link_names` beside `link`, never inside it:
  `link` is the minute row's object, and the minute row is uploaded. The
  local interface publishes them as `live.link.ssid` and `live.link.ap_name`
  (`spec/local-v1.md`). The access point's address is not published: a
  reader that shows names needs only names, and an address is the one
  thing about a network that locates it.
- **The panel's header** says "On Wi-Fi · Home-5G · Upstairs hallway", one
  clause cut where the window ends, and an (i) after it says where the
  names come from, the file's path, and that they stay on this computer.
- **Events.** A `roam`, `band-change`, `disassociate` or `associate` keeps
  the names of the access points it was about beside it in the history
  (store v7's `ap`: `from` the one left, `to` the one joined), never the
  addresses: the BSSID stays in memory only, as before
  ([wifi-drops](wifi-drops.md)). The event's own sentence is unchanged.
  The panel's event row adds "· Kitchen → Upstairs hallway", and `events`
  in the local interface carries the pair as `ap`. The name is the one the
  file gave when the event happened: a renamed access point does not
  rename the past.
- **Nothing leaves.** No name is in the minute row, an event's queued
  record, the report file, the support report or the log; the network's
  name is not stored at all. The fingerprint is built as before, from the
  router's addresses and the interface, never a name
  (`core/src/fingerprint.rs`). `EGRESS.md` is unchanged: no destination is
  added. The `mcp` tools do not carry the names either.

Tests hold each of these: the upload over the wire of an enrolled agent
with names in hand (`the_networks_and_access_points_names_stay_on_this_computer`),
the queued records of a named roam, the report file built from a named
history, and fuzz targets for the file's parser and the cleaning.

## What it costs

Measured 2026-12-25 on a Linux laptop, release build
(`the_names_own_cost`, run by hand) `[R]`: decoding and cleaning an SSID
213 ns, once a second with the link reading; looking at the file 213 ns
(one `lstat`), at most every ten seconds; a name's lookup 53 ns, each time
`live.json` is composed (every 2 s or 10 s); reading a file of 40 names
again 24.5 µs, only after it changed. About 0.3 µs a second in all, under a
millionth of a core, and no wakeup: every step rides on a reading the loop
already makes. The whole agent, the release before and after side by side
on the same laptop and Wi-Fi (headless, not enrolled, a file naming the
access point, 300 s after a 30 s start, twice): 0.307 % and 0.300 % of a
core, then 0.290 % and 0.270 %; 24.1 and 24.6 context switches a second,
then 23.1 and 23.1. No difference the measurement can see. `live.json`
grows by the two names, about 60 bytes (2.87 to 2.94 KB). The history
gains a column that stays empty unless the person names their access
points.

## Not yet

- Location is never asked for, so a Mac, and a Windows 11 24H2 machine,
  show no network name. Asking would put a permission prompt in front of a
  measurement agent, the kind that once left a machine unmeasured.
- The tray shows no names: its menu on Omarchy is 232 px wide and already
  full.
