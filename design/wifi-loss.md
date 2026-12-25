# Loss on the Wi-Fi leg

A Wi-Fi that drops one packet in thirty without slowing the rest is said
in words, beside the index and never inside it. The figure is the near
leg's loss over the last ten minutes on this network, read from the
paired probe (`paired-legs.md`): the smaller of the share of pairs whose
router echo was lost and the share whose anchor echo was. It is amber
from 0.5 % and red from 3 %. Decided 2026-10-14; amended 2026-11-15 for a
line already below good.

## Why it exists `[R]`

Before this, nothing in the tray's cases looked at loss. Blame was
apportioned by each hop's share of the round trip, and a lost packet is in
no percentile. Two Macs on one home Wi-Fi lost 2.6 % and 3.9 % of their
echoes to the router for five hours one night, while a Linux laptop beside
them on the same router and channel lost none. Both Macs' trays said "Your
connection is fine" and their Wi-Fi legs were green; only the panel's loss
strips showed it.

## The rule

`score::local_loss` (`model/src/score.rs`), with `LossMinute` as its input:

- **Window**: the minutes that closed in the last ten minutes
  (`LOCAL_LOSS_WINDOW_S`, 600 s) on the network the machine is on now.
  Another network's minutes are not this one's
  (`reliability-per-network.md`).
- **Coverage**: fewer than eight such minutes holding pairs
  (`LOCAL_LOSS_MIN_MINUTES`) and nothing is said.
- **A minute with no reading**: one with no `pairs`, or whose router
  answered none of its pairs. A silent router is not a lossy link; a router
  that is down is an outage, which has its own case.
- **The figure**: sum the window's pairs, router echoes lost and anchor
  echoes lost; `loss` is the smaller of the two shares.
- **The bands**, decided on the unrounded share: `warn` from 0.5 %
  (`LOCAL_LOSS_WARN`), `bad` from 3 % (`LOCAL_LOSS_BAD`). These are the
  video-call profile's loss anchors in `spec/apps.json`, each with its
  source there.

### Why the smaller of two losses

The two echoes of a pair cross the link in the same instant. A packet lost
on the link is lost to the anchor too, so the anchor's loss bounds the
link's. A router that drops echoes addressed to itself while it forwards
traffic (a busy control plane) loses only its own echoes, and the smaller
figure says nothing about it.

Both shares count every pair, including those whose router went
unanswered, so a burst that takes both echoes of a pair counts against
both. The far leg (`wan`) counts only pairs whose router answered, so it
cannot serve here; that is why the minute row carries `pairs` as well.

The known limit is kept rather than hidden. When the line past the router
loses q and the router drops its own echoes at x, the Wi-Fi is given the
smaller of x and q. The guard is biased to say less.

### Why not the ICMP instrument's own loss

A standby instrument probes at a tenth of the rate (`STANDBY_FACTOR` in
`agent/src/daemon.rs`). On one Mac it stood by 86 % of the time, so ten
minutes held about 120 of its echoes against 1,200 pairs, and its coarse
share would have decided the figure. The pairs already exist and cost no
new traffic.

## Where it shows

- **The tray, its tooltip and the panel's headline**: `Case::LocalLoss`
  takes the place of "Your connection is fine" when the index is at or
  above the blame floor. Below the floor see the amendment.
- **The panel's near leg**: its colour is the worse of its latency band and
  its loss band, whatever the sentence says.
- **The tray's mark** keeps drawing the index.
- **No desktop notification** in place of "fine". The tray and panel are
  enough.

The words are in `spec/verdict.json` (`local_loss`, since 1.19.0), in the
past tense with their window: "Your Wi-Fi lost 3.9% of packets in the last
10 minutes". A ten-second drop leaves its lost packets in the window after
it has ended, so "is losing" would be false. On a cable it is the home
network, on a phone hotspot the link to the phone, never the ISP. The
menu's short forms carry no figure: "Wi-Fi packet loss", "Network packet
loss", "Phone link packet loss".

## On the wire

The minute row's `pairs` (`spec/protocol-v1.md`, `minute::PairCounts`):
`count`, `router_lost` and `anchor_lost` for the minute, every pair
included. Absent when the paired probe did not run (an older agent, a
Linux without unprivileged ICMP, a pool with no ICMP anchor); such a minute
is no reading. A sink refuses a `count` under 1 or over 100,000, or a loss
outside 0..`count`.

The pairs whose router went unanswered are kept with their anchor's
outcome by the probe's book (`Book::take_silent`, `core/src/probe/pair.rs`)
in a second series beside the written pairs, on Unix and Windows alike.

## One rule, two runtimes

`core/tests/local_loss_vectors.rs` writes `spec/local-loss-vectors.json`
from the Rust function and a sink verifies it. The cases cover the
coverage floor, both thresholds exactly, a router dropping its own echoes,
loss past the router alone, minutes with a silent router or no pairs,
another network's minutes, the window's edge and an older agent's minutes.

The agent keeps the last minutes' evidence in memory, read from the store
once, and computes the figure on each live tick against the current
network, with no store read per tick. It reaches `live.json`
(`local_loss`) and the tray.

## Amended 2026-11-15: below good, a loss that is most of the Lag

Below the blame floor the hop is chosen by each leg's share of the round
trip at p95. A Wi-Fi losing 4 % of its pairs with no added delay has a Lag
whose loss charge alone takes Responsiveness to about 77 and the index to
79, and the split by the tails then blamed the leg past the router: "Everything
past your router is slow", beside a near leg drawn red for that loss. At 1 %
the index stayed above the floor and the loss was said. More loss turned the
right answer into the wrong one. Tests on both runtimes showed it.

The rule since: below the floor, after the latency gate and after this
computer's own traffic, and before any hop is chosen by the delay, when the
near leg's band is `warn` or `bad` and its loss accounts for more than half
of the Lag the index was scored from, the case is the Wi-Fi's loss
(`score::local_loss_share_of_lag`, `local_loss_owns_lag`,
`LOCAL_LOSS_LAG_SHARE` 0.5).

- The Wi-Fi's part of the Lag is the Lag's loss charge times the near
  leg's loss over the scored window's loss, with the near leg's figure
  capped at the window's own. It never accounts for more of the Lag than
  the Lag's loss; with no loss in the scored window it is none.
- The Lag is the one Responsiveness was scored from (`scored_from`); the
  tray's snapshot carries its parts.
- The words are the loss case's own; `verdict.json` 1.22.0 states the rule
  in `local_loss.note`. Below good this case raises the Wi-Fi's desktop
  alert, by that alert's own ten minutes, switch and cooldown.
- What keeps its answer: loss past the router, an amber Wi-Fi under a slow
  line whose loss is under half of the Lag, a machine that cannot pair,
  Speed's case, and every case that outranks the hop. The index and its
  pillars are untouched.

## Known limit

No hysteresis: a Wi-Fi sitting at 0.5 % (six lost echoes in 1,200) can turn
amber and back from one minute to the next. Ten minutes of pairs smooth
most of it. If it shows on a real machine, the end can be put lower than
the start.
