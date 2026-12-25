# This computer's own traffic

A slow connection is often this computer's own download or backup. The
agent counts this computer's bytes each way over twelve seconds, compares
them with the line's last speed check, and says so quietly while it is
busy. When this computer is using most of the line and the delay has made
the index low, the tray names this computer as the cause, and the Wi-Fi and
internet alerts hold. Decided 2026-10-04, amended 2026-11-15.

Tiers: `[V]` primary source · `[R]` our own measurement or code · `[I]`
inference · `[D]` decision.

## The reading `[R]`

One reading, made by the agent and published in `live.json` as
`own_traffic` (`agent/src/own_traffic.rs`). The panel, the tooltip, the
tray's case and the alerts all read it. None of them derives its own.

- **The rate each way over 12 s** (`own_traffic::WINDOW_S`), from the same
  interface counters the load tag reads, in a separate window. The load
  tag's 3 s sample is a burst detector: one second of a page load at the
  line's full rate reads as a third of the line. Twelve seconds is four of
  those windows. A burst is diluted, a download shows within about a dozen
  seconds of starting, and it goes as soon after it stops. Nothing is
  published until the window spans its whole length, so a fresh start
  never reports half a second as a rate.
- **Counted once, on the physical interface.** The counters are read for
  the default route of the main table, which is the physical interface
  (see [vpn.md](vpn.md)). A tunnel interface carries the same traffic again
  on the inside and is never read.
- **The agent's own speed check is excluded.** While a check runs the
  window is cleared on every tick, and the first counter reading after it
  ends becomes the new base. None of the check's bytes can be inside a
  difference. Without this rule a test read 200 Mbps of the check as this
  computer's.
- **Every seam starts it again**: a gap, a wake, a wall-clock step, a pause,
  a rebuild, a lost route, a counter that goes backwards
  ([unwatched-time.md](unwatched-time.md)).
- **The line** is the newest passed speed check on this network, through
  this tunnel, that Speed would still count: none older than three hours
  (`SPEED_FRESH_S`) and none from before the last Wi-Fi band change
  (`own_traffic::line_of`, see [speed-check.md](speed-check.md)). It is the
  newest check, not Speed's median, because the question is what the line
  carried last. Down and up are taken separately. The line is read from the
  store at each publication, from the rows Speed reads, so a new check or a
  band change applies at once.
- **The share** is each direction's rate over that direction's line. A
  share above 1 is possible and honest: the line is faster now than its
  check.

## The levels

| Level | With a line | Without one |
|---|---|---|
| `busy` | either direction at 10 % of its line, never under 1 Mbps | either direction at 5 Mbps |
| `most` | either direction at 70 % of its line | never |

- **10 %, never under 1 Mbps** is the agent's existing definition of
  "carrying traffic" (`load::busy_floor_bps`, `BUSY_FLOOR_FRACTION`,
  `BUSY_FLOOR_BPS`), applied to each direction, so this reading and the
  load tag agree where they overlap. `[R]`
- **5 Mbps with no line** is one 1080p video stream, already the streaming
  profile's `fail` anchor in `spec/apps.json`, where its sources are
  recorded. Under that a computer is doing something, but nothing that
  fills a line. `[V]` via apps.json.
- **70 % for `most`** is the point where what is left of the line is less
  than half of what this computer uses, which a person would call "most".
  It is a sentence threshold, not a score, so it lives in
  `spec/verdict.json` (`own_traffic.most_share`) beside the words it
  decides. `[D]`
- **No line, no share.** With no check Speed would count (and none kept
  through a transfer, below) there is no share, no `most`, no tray case
  and no hold. Only the absolute figure above 5 Mbps is said, as a figure.

## What each surface says `[R]`

The words are `spec/verdict.json`'s (`own_traffic`, `sentences.busy`,
`sentences.busy_tether`, `sentences_short.busy`).

| Surface | Quiet | Busy | Most of the line |
|---|---|---|---|
| Panel, under This machine | nothing | ↓ 42 Mbps and a meter | ↓ 164 Mbps, an amber meter, "most of your line" |
| Panel (i) | – | the exact figures | the exact figures |
| Tooltip, after the sentence | nothing | This computer: 42 Mbps down | This computer: 164 Mbps down · most of your line |
| Tray case (with the gate below) | – | – | Slow because this computer is using most of your line |
| Menu | – | – | This computer is busy |

- **The panel line** is one line under the path, absent while quiet and on
  a stale snapshot. Each busy direction has a figure beside an arrow icon,
  and a meter shows the larger direction's share. The (i) opens the exact
  figures: the last 12 s each way with their shares, and the speed check
  they are compared with, or "No recent speed check to compare with".
  Visible, never centre stage.
- **The tooltip line** comes straight after the verdict sentence, because
  Windows keeps only the first 128 characters of a tray tooltip.
- **Never the household.** Every word says *this computer*. The agent sees
  no other device, and a test rejects "household", "home", "family" and
  "devices" in the case's words.

## The tray case `[R]`

`Case::Busy` is returned when both hold:

- **the delay made the index low**: an index under the blame floor (80)
  with Responsiveness under it, the gate that lets the tray blame a hop;
- **this computer has used most of the line for 60 s** without a break
  (`own_traffic.sustained_s`), the minute the index's delay is read from.
  A dip below 70 % starts the clock again, so the case never flickers in
  place of a hop's name.

It sits below no network, a sign-in page, the three outages and names
failing, and above the hop cases (Wi-Fi, ISP, beyond) and the degraded
forms. At or above the floor the sentence stays "Your connection is fine":
a download on a line that stays good is no slowdown. The case is a
sentence, not a re-score. The mark keeps the index's band, and the index
and its pillars are untouched.

## The alerts are held `[R]`

This is rule 9 of the desktop alerts (`agent/src/notices.rs`). While the
reading is `most`, the Wi-Fi alert and the internet alert (its speed form
included) hold:

- their runs start again, and nothing fires;
- an alert already shown is forgotten rather than followed by "back to
  normal", because what ended it was the download, not the line
  recovering. The four-hour cooldown still holds.

The websites alert is not held: a download does not stop names resolving.
The hold reads the level as it is now, not the tray case, so a run cannot
build up during the download's first minute. `busy` alone holds nothing.

## Phone hotspots and VPNs `[R]`

- **Tether.** The line is the phone's connection: "most of the phone's
  connection". Scheduled speed checks pause on a hotspot, so there is
  normally no line there, only the figure above 5 Mbps. The tether forms
  speak only after a check the person ran by hand.
- **VPN.** Speed's checks are keyed by the tunnel, so a new tunnel has no
  line until a check runs through it. The share then compares physical
  bytes, which include the tunnel's overhead, with the tunnel's own
  throughput, and reads a few per cent high `[I]`. No word names the ISP.

## The line kept while a transfer lasts (2026-11-15)

No scheduled check runs over this computer's own traffic, so a backup that
outlasted the last check by three hours lost its line, and the delay it
caused was handed to a hop. A loop test of a 160 Mbps transfer on a
200 Mbps line, 3.5 hours after the only check, read busy with no line and
no case `[R]`. So, decided 2026-11-15:

- **A stretch of this computer's traffic without a break**
  (`own_traffic::BusyStretch`), judged as the speed check's deferral
  judges it: this computer above the busy floor within `CONTENT_QUIET_S`.
  It counts once a due check has been put off for it.
- **While it lasts, the line keeps a check that was still fresh when the
  stretch began** (`line_of`'s `busy_since`). A check already stale when
  the transfer started never comes back, and a band change still cuts
  every check before it.
- **What ends it**: 30 s quiet (`CONTENT_QUIET_S`), a look missed for more
  than 6 s (`UNWATCHED_AFTER_S`: a sleep, a gap, a pause), the clock
  stepping, or another network.
- **Speed never reads it.** Only this rule does. Speed still counts nothing
  past its three hours.

## What it does not do

- **Other devices.** A television streaming in the next room fills the
  line, and nothing on this computer can see it. The words never claim
  otherwise.
- **The agent's own update download is counted.** It is this computer's
  traffic, rare and short.
- **Uploads to the sink and the probes are counted.** They are kilobits a
  second, far under any floor.
- **A check the person runs during a download** gives no reading while it
  runs, so for those seconds the line, the hold and the case are absent.
