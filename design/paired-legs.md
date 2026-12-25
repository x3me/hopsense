# The leg past the router, from pairs

The leg past the router is measured through the Wi-Fi rather than despite
it. A paired probe sends one ICMP echo to the router and one to the
internet anchor back to back every tick, and the far leg is the
distribution of their per-pair differences, internet minus router. Where
the probe cannot run, the far leg is subtracted from two independent
medians as before. Decided and built 2026-09-26; Windows since 2026-09-27.

## The fault it removes `[R]`

The far leg used to be a subtraction: the round trip to an internet anchor
minus the round trip to the router (`score::wan_from` for a window,
`score::wan_point_ms` for a chart point), withheld when the router came out
more than 1 ms slower than the internet behind it, because a result wrong
in direction is not a result.

Both round trips cross the Wi-Fi first, and a bad Wi-Fi adds anywhere from
3 to 230 ms to each packet. The router probe and the internet probes ran
on independent timers, so the two medians came from different packets at
different moments. What was left was mostly Wi-Fi noise, and whenever the
router's median landed above the internet's the point was withheld: the
missing dots on a bad evening's chart.

## Why pairing works `[R]`

Captures of one echo to the router and one to the anchor back to back,
five times a second, on three machines on home Wi-Fi:

- **Within a pair the two round trips move together**: correlation 0.95 to
  0.98. When the router took 77 ms, the internet took 77.3. The Wi-Fi's
  delay is shared by both packets of a pair, so their difference removes it.
- **Only within a burst.** Re-pairing the same captures at send offsets of
  200 ms or more collapses the correlation to about 0.1 or below. Pairing
  the existing independent streams by nearest send time would be
  worthless, so the pair is its own instrument with one scheduler.

Five-second windows on a desktop on a bad Wi-Fi (router p95 229 ms):

| rule | windows withheld | far leg |
|---|---|---|
| subtraction, as the agent ran it | 12 of 32 | 0–158 ms, sd 38 |
| median of per-pair differences | none | 2.7–6.1 ms, sd 0.8 |

Two machines on two Wi-Fi links to the same line agreed within 0.4 ms once
paired (4.5 and 4.1 ms), where the subtraction had them 44 ms apart. That
agreement is the cross-check that pairing measures the line and not the
Wi-Fi.

## The rule

The instrument is `probe::pair` (`core/src/probe/pair.rs`), started by
`probe::spawn_pair`. Each tick it sends one echo to the router and one to
the pool's first ICMP instrument, the order alternating by tick, and waits
on both at once so each reply is timed when it arrives. What a tick writes:

- **both answered**: `internet − router`, which may be slightly negative;
- **the router answered, the internet did not**: a loss on the far leg;
- **the router did not answer**: nothing for the far leg. That pair says
  nothing about the line past the router. It goes to a second series for
  the near leg's loss (`wifi-loss.md`);
- **a send this machine refused**: nothing, reported the way every probe
  reports a refusal;
- **an answer read too late to time** (Windows only, below): nothing.

No new destination: the router and the anchor are already probed
(`EGRESS.md`). The pair seats nowhere and scores nothing itself; it derives
the far leg and nothing else.

The statistics, in `model/src/score.rs`:

- `score::paired_leg` for the live window, at least 10 pairs
  (`PAIRED_MIN_WINDOW`), about 60 in thirty seconds at the default cadence;
- `score::paired_point_ms` for each five-second point, the median of at
  least 5 (`PAIRED_MIN_POINT`);
- `count` is the pairs whose router answered, `loss` the share of those
  whose internet did not;
- **too few pairs is unknown**, never a fall back to subtraction, which is
  exactly the figure this replaces;
- **inversion is judged on the statistic**: a median difference more than
  1 ms below zero (`WAN_INVERSION_TOLERANCE_MS`) is a router answering pings
  slower than it forwards traffic, and the latency figures are withheld
  while loss stands. One negative pair decides nothing;
- each percentile is floored at zero and at the one before it.

On the wire the minute row carries the paired leg as `wan`
(`spec/protocol-v1.md`), present whenever the probe ran in the minute, even
with every figure `null`. A sink scores with it instead of subtracting, and
subtracts only for rows without it. The panel's longer ranges and a
tunnel's baseline read the row's own leg (`MinuteRow::far_leg`,
`core/src/minute.rs`), and `recent.json`'s points take the pairs' median
(`model/src/recent.rs`).

## Where it does not run

The far leg is subtracted exactly as before, by machine and said once in
the log, on:

- a Linux without unprivileged ICMP (`ping_group_range`);
- a pool with no ICMP instrument;
- an IPv6 anchor;
- a router reached through a VPN (`vpn.md`).

Rows from those agents carry no `wan`. The ISP-edge split (`edge − router`,
`internet − edge`) is still subtracted.

## Windows

The same bookkeeping (`Book`) has a second loop. Every echo is its own
`IcmpSendEcho2` request with its own event and reply buffer, needing no
privilege, raw socket or listening socket. One `WaitForMultipleObjects`
over every request in flight times each answer on our clock from its own
send.

- **The system's round trip is a witness, not the figure.** It is whole
  milliseconds, too coarse for a 3 ms leg. But an answer our clock read
  more than 20 ms after the system's figure (`LATE_READ_MS`) waited for
  this thread, and the difference would be our delay rather than the
  network's, so that pair writes nothing (`Book::discard`). Unix has no
  such witness and relies on the stall rule alone.
- **The system's own timeout ends inside the pair's grace**, so a buffer is
  never reused while the system could still write to it. A request still
  held a second past the grace is let go with a new buffer and event
  rather than holding its slot forever.

## A week of minutes `[R]`

Every minute that carried `wan` over a week, on six machines, beside the
subtraction recomputed from the same rows:

- On the two Macs whose Wi-Fi showed the fault, the far leg spread 1.4 to
  1.6 ms (p10 to p90) paired against 22 to 27 ms subtracted, and was
  withheld in 2 to 3 minutes against 192 to 223.
- The paired leg read 1.3 to 2 ms lower on every machine. A router's
  replies on Wi-Fi lean slow, and the pairs take the Wi-Fi out of each
  difference before the median.
- One laptop withheld more paired than subtracted: most of those minutes
  came from one session on a phone hotspot, with full pairs and no loss. A
  phone answers pings to itself more slowly than it forwards traffic, so
  its pairs invert and the minute is rightly unknown.

The paired leg's own p95 stays above its median: a pair in which the Wi-Fi
delayed one packet more than the other still happens, and the tail says
so rather than hiding it.

## Tests

The book (a pair, a silent internet, a silent router, an ICMP error, a
duplicate, a stall, a late read), the rules on the statistic and the point,
a replay of a bad-Wi-Fi capture (`core/tests/paired_leg.rs`: no gap, every
point 1.5 to 8 ms), the loop with and without the probe
(`agent/src/daemon/tests/paired.rs`) and the whole instrument against
loopback.
