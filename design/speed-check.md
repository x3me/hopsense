# The speed check

The content check measures the line's speed each way, about once an hour.
Each stream is sized to carry bytes for about 1.5 s at the best speed
this network has shown, within per-stream caps that bound the data an
hour costs. The upload figure is the median of three rounds of two
parallel uploads, each timed on its data only. A check that fails is kept,
with the reason named. A scheduled check never runs over this machine's
own traffic or in a wake the machine sleeps through, and Speed counts
only checks that describe the link as it is now.

The code is `core/src/content.rs` (the check), the scheduler in
`agent/src/daemon.rs`, and `score::speed_from_history` in
`model/src/score.rs` (which checks Speed counts, pinned with the sink's
copy by `spec/speed-vectors.json`). The destination and what it is sent
are in `EGRESS.md`.

## How a check is sized

- **Four download streams in parallel, then the upload** (`STREAMS`,
  `UP_RUNS`, `UP_STREAMS`).
- **Each stream aims for 1.5 s carrying bytes** (`CONTENT_TARGET_S`),
  served per tenant as `content_check.sustain_target_s`, 0 to 10. At
  1.5 s a ramp of about 50 ms is about 3 % of what is timed. The
  reference implementation's 0.5 s measured both lower and noisier on
  two lines, because most of it was TCP's ramp `[R]`. Zero leaves every
  stream at its cap: the most data a check sends, never the least.
- **Sized from the network's own best**: the higher of its newest check
  and its 30-day 90th percentile (`content::sizing_hint`), for one network
  through one tunnel, so a laptop moving between networks never sizes one
  from another. Sizing from the newest alone fed itself: a slow reading
  made the next check smaller, and a smaller check on a fast line read
  low again (72 Mbps at the check's size against 106 Mbps for 4 × 25 MB,
  back to back on one home line `[R]`).
- **Bounded** (`content_stream_bytes`): never below `CONTENT_STREAM_FLOOR`
  (0.5 MB), never above `CONTENT_DOWN_STREAM_CAP` (8 MB) a download stream
  or `CONTENT_UP_STREAM_CAP` (2 MB) an upload. The first check on a
  network has nothing to size against and sends the caps. So a check
  moves 2 to 32 MB down and 3 to 12 MB up, and a slow line asks for the
  least.
- **Why the download cap is 8 MB.** The endpoint holds a quota per
  source address and refuses the largest request first (`EGRESS.md`);
  machines behind carrier-grade NAT share an address, so a large request
  could be refused for reasons that have nothing to do with the line.
  Four 8 MB streams hold the full 1.5 s up to about 170 Mbps; above that
  the window shortens rather than risk the refusal. The cost is the
  window, not the request size: a 1.5 s window at 340 Mbps is about
  64 MB however it is split.
- **Why sizing is by time.** A fixed 12 MB finished inside TCP's ramp on a
  fast line, about one second, and read about 80 Mbps on a line where a
  192 MB transfer read about 170 `[R]`. On a 10 Mbps line the same 12 MB
  held the link for nine seconds every hour. Sized by time, a 10 Mbps
  line moves 2 MB instead of 12. This is the reference's own shape
  (spec 1.3.0, `reference-patches/sustained-download-v1.patch`).
- **The upload's short window is kept on purpose.** Two 2 MB uploads read
  about 74 Mbps where 25 MB read about 115 on one line `[R]`. Speed weighs
  download 3 to 1 and the upload anchors saturate above 50 Mbps, so the
  correction is worth about one point of Speed, for four times the bytes
  in the direction a home line has least of. A slow uplink still asks for
  less than 2 MB.
- **No rarer, longer pass.** Speed is the median of the last three
  checks on the network, so one long pass among hourly ones is the
  largest of the three whenever it is there and never the median. It
  would change the stored history and never the score `[I]`.
- **A changed line behind the same router** (a failover, a re-provisioned
  link) changes nothing the network fingerprint sees. The same
  fingerprint with a different public address books a check 90 s later,
  as joining a network does (`line_changed`). The baseline is not reset
  on it, because a carrier-grade NAT can change the address with the
  line unchanged.

### A server's caps

Decided 2026-12-11. A server-mode install (`autostart install --server`)
has neither a person's line to spare nor an address shared behind a NAT,
and on 1–2 Gbit/s lines the person's caps read the cap, not the line: four
8 MB streams are 0.13 s at 2 Gbit/s `[R]`. There, and only there
(`Sizes::for_install(server_mode)`):

- **100 MB a download stream** (`SERVER_DOWN_STREAM_CAP`), holding 1.5 s
  up to 2.13 Gbit/s. No request grows: a stream is carried as requests of
  at most 8 MB (`CONTENT_DOWN_REQUEST_CAP`, split evenly by
  `split_requests`) on one kept-alive connection, the next asked before
  the last is read, two at a time (`download_kept`). The stream is timed
  from its connection's start to its last body byte. When the 30 s
  transfer timeout ends with a request in flight, the stream is its
  completed requests, timed to the last of them.
- **125 MB an upload** (`SERVER_UP_STREAM_CAP`): a round's two uploads
  hold 1.5 s up to 1.33 Gbit/s. Each is still one payload-timed request.
- At the caps a check moves at most 400 MB down and 750 MB up. Sized by
  time on a 2.1/1.3 Gbit/s line that is about 1.1 GB a check. The three
  upload rounds are kept.
- Everything else is unchanged, and a person's computer asks byte for
  byte what it asked before
  (`a_persons_computer_asks_exactly_what_it_always_asked`).

## The upload: a median of rounds, timed on the data

- **Rounds.** Each round is `UP_STREAMS` (2) uploads of up to 2 MB,
  started together on their own connections and timed over the window
  they jointly occupied (`upload_round`, `aggregate_mbps`). A round has a
  rate only when every upload in it crossed. Rounds run one after
  another, `UP_RUNS` (3) of them; the figure is their median
  (`upload_median`). It stops at the first round without a rate, and
  with fewer than `UP_MIN_RUNS` (3) rounds the figure is unknown, never
  zero and never one sample dressed as a median.
- **Why a median.** At 200 Mbps a 2 MB upload is about 80 ms of data. On
  a Wi-Fi uplink an occasional loss is recovered by a tail-loss probe or
  a 200 ms minimum retransmit timeout, and one such pause is most of the
  timed window. A single upload read a third, or a fiftieth, of the line;
  four of ten uploads stalled on one laptop `[R]`. The upload is a
  quarter of Speed, so a stall pulled Speed down for the wrong reason.
- **Why two in parallel.** Measured back to back on one laptop, five sets
  of five rounds each `[R]`: one 2 MB upload a round read a mean of 101 Mbps,
  two 1 MB uploads 89, two 2 MB uploads 164. Splitting the same bytes
  halves each window and reads no better.
- **Why three rounds** (five until 2026-09-25): 8 MB and four requests
  less a check. A median of three survives one stalled round where five
  survived two: at a 20 % chance of a stall a round, a check's figure is
  pulled down about 10 % of the time instead of 6 % `[I]`. Speed's own
  median over recent checks absorbs most of it.
- **Timed on the data only.** Each upload goes through the agent's own
  client (the system resolver, rustls with the platform verifier and no
  resumption, HTTP/1.1 `POST` with a declared length, every read and
  write bounded by the 30 s deadline) and is split into setup (call to
  handshake done) and payload (handshake done to the response's status
  line). A round's window runs from the first payload's start to the last
  answer, so a slow handshake costs the figure nothing. Setup was
  12–23 ms an upload, 6–7 % of the figure at about 100 Mbps and more on a
  faster line `[R]`. A status outside `2xx` or an answer that is not HTTP
  is a failure.

## A check that fails

Decided 2026-09-25. A check with no download figure used to be dropped,
with one log line, and the transport turned every error into its text, so
a refusal by the quota could not be told from a timeout or a roam.

- **The reason is named from the error, never its text**
  (`content::Failure`): an answer outside `2xx` keeps its status, then
  `timeout`, `lookup`, `connect`, `reset`, `empty`, `other`. The record
  carries the first, the download's before the upload's: `down:http-429`,
  `up:timeout`.
- **A failed check is kept**: stored and uploaded as a test record with
  `ok` false, no download figure and its `failure` (optional and
  additive in `spec/protocol-v1.md`). Every reader takes `ok` records
  only, so nothing reads it as a measurement. A measured check can carry
  a `failure` too (a dead stream, a refused upload round).
- **A blank Speed says why**, in `spec/check-failures.json`'s words
  (version 1.0.0, read by `failure_words`), when the newest check on this
  network failed within the three hours Speed counts: "last check refused
  by the test server: too many checks from this address".
- **Speed with no check is withheld, never zero.** The index is then built
  from Responsiveness and Reliability; it can rise when Speed was the
  weakest pillar, never fall. A refused check never makes a line look
  worse.
- **One dead stream of four still measures**, as in the reference: a
  refusal comes at the request, before any bytes, so the other three
  have the line to themselves (`one_dead_stream_of_four_still_measures`).

## When a scheduled check runs

Decided 2026-09-23, after a laptop asleep on 2.4 GHz overnight woke for
under a minute at a time, ran its overdue checks on the radio the sleeping
machine kept (17, 42, 21 and 15 Mbps on a line of about 196), and scored
"poor" in the morning `[R]`. The rules, each held by a daemon or scorer
test:

1. **Never over this machine's own traffic.** It waits until the machine
   has carried nothing above the busy floor (a tenth of the line's
   measured speed, with a fixed minimum: `load::busy_floor_bps`) for
   `CONTENT_QUIET_S` (30 s). After `CONTENT_BUSY_DEFER_MAX_S` (30 min) it
   skips that check. A check under someone's download reads their
   download as a slow line, a result wrong in direction
   ([own traffic](own-traffic.md)).
2. **Never in a wake the machine sleeps through.** After a hole in
   watching it waits until the machine has been awake for
   `CONTENT_AWAKE_BEFORE_S` (120 s). An agent just started is not held
   back: a boot, a login or an update is a machine somebody is using.
3. **A Wi-Fi band change gets a new check**, 90 s after it settles, at
   most once per `CONTENT_INTERVAL_MIN_FLOOR` (15 min), because a laptop
   at the edge of its 5 GHz range can change band every few minutes.
4. **Speed counts only checks that describe the link as it is now**: none
   older than `SPEED_FRESH_S` (3 h); with none left, Speed is withheld,
   not carried. One check is shown and cannot score; two can. The line's
   normal is still its whole thirty days.
5. **A person's own check is never held back** by rules 1 to 3.
6. **A low check is checked again ten minutes later, once** (2026-10-07).
   A scheduled check under `DEGRADATION_THRESHOLD_RATIO` (60 %) of its
   network's normal brings the next check forward to `CONTENT_CONFIRM_S`
   (600 s). One scheduled check in five read under 60 % of its own
   network's normal, and Speed on two checks was low two to three times
   as often as on three `[R]`. The first check on a network, and one the
   person ran, confirm nothing.
7. **On Linux the first check after a move or a wake waits ten
   minutes**: `CONTENT_AFTER_NETWORK_CHANGE_S` and
   `CONTENT_AWAKE_BEFORE_S` are 600 s there, against 90 s and 120 s
   elsewhere. Only Linux read low in its first minutes (0.48 of its
   normal in its first five minutes awake, on one laptop `[R]`); the
   cause is not pinned down, and the wait is from that evidence.
8. **The way back is checked too** (2026-10-09). A normal check while
   Speed still rests on low ones (`held_low`) brings the next check
   forward the same way, through the same one-confirmation state, so
   neither rule chains.
9. **No check without a route** (2026-11-11). A check does not start
   without a default route, or while the router and every internet probe
   are refused as unreachable (`nowhere_to_check`); it stays due
   ([blocked probes and no network](blocked-and-no-network.md)).
10. **A check counts while the link is on its band** (2026-11-15). The
    record carries `band_mhz`, kept only if the band held for the whole
    check. A passed check inside three hours counts when it names a band
    and the link is on that band now, whatever happened between; a check
    with no band counts only if it is newer than the latest band change
    (`score::speed_check_counts`, and the sink's copy). A mesh moving
    a laptop to 2.4 GHz and back within two minutes had left Speed
    withheld for 4.1 hours in a week `[R]`.

The schedule is every `content_check.interval_min` (default 60, floor 15),
once 90 s after a network change, and never on metered or tethered links
unless the person turns metered checks on (*A person's settings*, below).
Each record says how the machine stood when it started: `quiet_s`,
`awake_s` (both whole seconds, capped at 3600) and `asked` (the person ran
it), so a regression of rules 1 and 2 shows in real data.

## A person's settings

Decided 2026-12-25, as the settings Nexthop's users have
(`planDownMbps`/`planUpMbps`, `contentSpeedIntervalMin`, `meteredCare`),
each a rule of this agent's own. Kept in the history's `meta`
(`local_settings`), set by `hopsense-agent settings set` or the details
window's Settings, and said back in `live.json`'s `settings`
([the local read interface](local-interface.md)).

- **The plan is display only** (`plan_down_mbps`, `plan_up_mbps`). The
  window says the last check against it behind Speed's (i), "75% of your
  400 Mbps plan". Nothing scores from it: Speed is judged against this
  line's own normal, as the model has it, and a figure a person typed is
  not a measurement.
- **The interval only makes checks rarer** (`check_interval_min`, 15 to
  1440 minutes). Checks run every `max(the service's interval, the
  person's)`: a person can save data, never spend more of it than the
  schedule allows. The rules above that bring a check forward (a network
  change, a band change, a low reading checked again, a changed public
  address) are unchanged, because they keep Speed describing the link as
  it is now.
- **Metered checks are off by default** (`metered_checks`), as in every
  release before: a check skips a phone's hotspot and a link the system
  calls metered (`fingerprint::metered_on`). On, it runs there too, and
  the platform is not asked; Settings says what one check can move
  (`check_max_bytes`, 44 MB on a person's computer: four 8 MB downloads and
  three rounds of two 2 MB uploads). A slot skipped as metered before the
  switch is not made up at once; the next one runs. Only the speed check
  follows the switch: the modules keep their own rules.

**A limit.** The agent sees only this machine's traffic. Another device
streaming on the same network can still lower a check, and nothing on
this computer can see it `[I]`.

Evidence tiers: `[V]` a primary source · `[R]` our own repository or
measurements · `[I]` inference.
