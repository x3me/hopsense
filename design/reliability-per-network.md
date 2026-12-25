# Reliability: time watched, on the network the machine is on

Reliability is charged against the time the agent actually watched, never
against a fixed day, and only against the network the machine is on now.
Its window is a day of watched minutes on this network, found by walking
back up to seven days. Under an hour watched the figure is withheld, and
the caption says what was seen instead ("no dropouts so far · 12 min").

The rule behind it is wider: **anything that looks back in time counts
only the network the machine is on** (decided 2026-09-24). Responsiveness
(the last minute) and Speed (checks on this network since its last band
change) already did.

Tiers: `[V]` primary source · `[R]` our own repository or measurement ·
`[I]` inference · `[D]` decision.

## Charged against time watched (spec 1.2.0) `[R]`

Ported from the reference implementation (Nexthop 0.2.43) through
`spec/reference-patches/watched-reliability-v1.patch`.

**Why.** Dividing a day's outages by a fixed 24 h counts every hour the
machine did not watch (asleep, stopped, not yet installed) as perfect
uptime. A laptop watched two hours in a day with a real 30-minute outage
scored 97.9; over the time it watched, 75. Most machines that run the
agent are laptops that sleep.

**The rule.**

- **Unwatched stretches** come from the minute rows, which the agent
  writes every minute it runs, outages included (`store::unwatched_of`).
  Rows in `[now − window − 60, now]`, in order, then `now` as a watched
  sentinel. `edge` starts at the window start. A row more than
  `UNWATCHED_GAP_S` (120 s) past `edge` closes a stretch `(edge,
  min(ts, now))`, then `edge = max(edge, ts + 60)`. A row proves only its
  own minute, so a stretch is under-reported by up to a minute at each
  end, never over. The minute flush drifts past 60 s and occasionally
  skips a bucket, which leaves exactly 60 s; twice that is not drift.
- **Events** (outages, disruptions) are clipped to the window and lose
  their overlap with every stretch (`store::outage_stats_of`). One with
  nothing left is neither counted nor charged. Both fractions are shares
  of the watched time.
- **The figure** is divided by the watched seconds and is `None` below
  `RELIABILITY_MIN_WATCHED_S` (3600 s). At that floor a 36 s outage is one
  point.
- **A minute is watched** unless it was under a sign-in page or the router
  probe was refused in it (`minute_watched`). Neither says anything about
  an outage on either side of the router.
- Index weights and bands are unchanged.

Invariants in both runtimes: a fully watched day gives the day's figure,
and less watched time never scores the same outage better.

## Only this network (2026-09-24) `[R]`

**Why.** With one window over every network, a morning of outages at home
set the office's score in the afternoon. The index is 0.92 of its lowest
pillar, so that one figure was enough to carry a network's history onto
another. On a sink, a café's dropouts would count against a home line.

We keep a day-long window, which answers "how has this line been". A
one-minute Reliability was not taken: it would change the closed index,
and over a minute it is mostly loss, which Responsiveness already charges.

**The rule.**

- **The window is 24 hours of time watched on this network**, found by
  walking back through this network's minute rows, at most 7 days
  (`RELIABILITY_LOOKBACK_S`, the agent's retention). A laptop home again
  in the evening has yesterday's home hours at once, and a night asleep no
  longer thins the day. With less than a day of this network in the
  look-back, the window is the whole look-back. `score::reliability_window`
  chooses it.
- **Minutes on other networks are unwatched for this one.** The ported
  functions do the rest unchanged: `unwatched_of` turns every minute not
  on this network into a gap, and `outage_stats_of` drops whatever lay in
  a gap. An outage at the café is not charged to home.
- **"This network" is the newest scored minute's network** (`Store::reliability`,
  `newest_network`). A sink scores each minute against that minute's own
  network.

## The first hour

Below one hour watched, Reliability stays withheld, and the caption counts
what was seen: "no dropouts so far · 12 min", "1 dropout · 12 min",
"3 dropouts · 12 min" (`score::watched_words`, the words in
`spec/watched-words.json`; dropouts are the outages and disruptions
charged). From the hour up, "watched 14 of 24 h" when the time watched
falls short of the window by more than half an hour, and no words when
the window was watched. The index is scored from Responsiveness and Speed
meanwhile (a missing pillar leaves the fold), so it appears within a couple
of minutes on any network.

The reference said "watched 12 of 60 min", which read as a countdown to
nothing on every network a laptop joined.

**Why no figure before an hour.** A disruption is charged its length plus
300 s at half weight, against the time watched. One 3 s blip costs 17
points at 15 minutes watched, 8 at 30 and 4 at an hour. A café whose Wi-Fi
is fine would read 83, and pull the index to 84, from one blip. That is a
result wrong in direction. Counting unwatched time as fine instead is what
spec 1.2.0 removed.

The desktop alerts wait for the same hour (`agent/src/notices.rs`, rule 6):
a machine's first minutes somewhere new are not yet its normal.

## The network's identity `[R]`

The minute row's network is the agent's fingerprint: a salted hash of the
gateway address, the gateway's MAC, the interface and its kind.

- **A VPN does not move it.** The route is the physical line's, so a tunnel
  toggling never resets Reliability ([vpn.md](vpn.md)).
- **A mesh roam does not move it**: the gateway and its MAC stay the same.
- **A dropout does not move it.** With no route the agent keeps the last
  one, so a dropout's minutes stay on the network that dropped.
- **The MAC can flicker.** It is read from the neighbour cache, which
  briefly loses the gateway after a roam or during a dropout. A minute
  hashed then would belong to no network, and an outage in it would go
  uncharged. The agent keeps the last MAC it read for the route it is on
  and uses it when the cache has none (`gateway_mac_seen`).
- **A router swap on the same address** is the same network when the
  public address is unchanged too (since 2026-11-04). Where there is no
  public address to compare we accept the split over the opposite error,
  every wired network being one "network".

## Reading it cheaply (store schema v3, 2026-10-08) `[R]`

The live snapshot asks for Reliability every 2 s. Reading a week of minute
rows' JSON for it took 91 ms on a 9,863-row history (a 40 MB file), about
4.5 % of a core, and read about 20 MB/s. So each minute row carries a
`watched` column, written from the row by `put_minute`, and the index
`minute_watched (watched, ts, network)` holds everything Reliability reads:
the read is a range of one covering index and never touches a row. On the
same history one call takes 2.3 ms, with the same figure before and after.
A history without the column (opened read-only) is judged from its JSON,
with the same result.

## How it stays equal

`score::reliability_window` (Rust) and the sink's Go port choose the
window: the seconds it spans and this network's minute timestamps in it.
`spec/reliability-vectors.json` pins them, with the first-hour captions.
The Rust core writes the vectors and the Go sink verifies them, as for
Speed. The watched-time functions are pinned by the reference's own
vectors (`score.reliability`, `store.unwatched`, `store.outage_stats`).
