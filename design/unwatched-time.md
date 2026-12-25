# Unwatched time is never charged

Time the agent was not watching (a sleep, a frozen loop, a clock set, a
pause, a probe rebuild) is never charged as an outage, and an event open
when sight was lost is ended at the last moment the agent was watching,
with its end said as unknown. Every such seam goes through one path,
`Daemon::lose_sight`, and seams are found on a clock that keeps counting
through suspend.

Tiers: `[V]` primary source · `[R]` our own code, tests or measurements ·
`[I]` inference.

## Why `[R]`

The reference implementation once charged a laptop's overnight suspend,
17 hours, as two outages: Reliability 10 and an index of 17 on a healthy
line. Its fix ("do not charge time nobody watched", reference 0.2.43) is
mirrored here. Reading this agent for the same class found it present in
part. The agent recognised a seam only on the wall clock, and only once a
gap was long enough to be an absence (30 s unannounced, 5 s announced), so:

- a run of losses pending when the loop stopped was completed after it and
  dated before it;
- an outage open across a 5–30 s freeze was closed at the first reply, one
  row spanning time nobody watched;
- pausing with the router down closed the outage at resume, an hour later;
- a probe rebuild kept the watches and open rows of probes that no longer
  existed;
- a wall clock set forward read as time away, and one set back left the
  heartbeat in the future, blind to the next absence.

## 1. An unknown router leg does not vouch for the internet

The internet side is judged only when the router's own leg answered, or is
a quiet gateway (`watch_outages`, `judge_internet` in `agent/src/daemon.rs`).
An **unknown** router leg (no gateway probe, its sends refused, its stream
stale) stands the internet side down. **A departure from the reference**,
which folded unknown into ok. The case that proves it: a Mac with Local
Network access denied has no router leg, so a router reboot there would
open "router answers, nothing past it does" about a router nobody asked,
and charge it to the ISP.

The cost, accepted 2026-09-13: a machine whose router leg is permanently
unknown records no internet outages at all. That is the honest direction;
a real ISP outage there goes unrecorded until something can attribute it.

TCP connect errors that never reached the wire are refusals, as for ICMP
and QUIC (`never_reached_the_wire`, `core/src/probe/tcp.rs`): unreachable,
network down, no source address, permission denied, and "no route to host"
only when faster than any round trip (`REFUSED_FAST_MS`, 20 ms). A name that
does not resolve is a refusal too. A handshake measured past the connect
timeout plus 500 ms (a frozen thread) is recorded as neither. See
[blocked-and-no-network.md](blocked-and-no-network.md).

A lost route reads `no-route`, not the old route's `wan-down`.

## 2. The route is followed on the tick it changes

`[R, reference]` Every wake on a different network than the one slept on
logged up to 61 s of "router unreachable", because the route was re-read
only at the minute flush and the gateway probe kept pinging the old
router. The loop now compares the latest route every tick; the platform's
route read runs off the loop so the loop never waits for it. No route at
all is not a different network and rebuilds nothing.

## 3. One seam path, on a clock that counts through suspend

`core::awake::awake_now()` (`core/src/awake.rs`) is monotonic and includes
suspend:

| Platform | Clock | Source |
|---|---|---|
| Linux | `CLOCK_BOOTTIME` | "also includes any time that the system is suspended", `clock_gettime(2)` `[V]` |
| macOS | `CLOCK_MONOTONIC` | on Darwin it continues to increment while asleep, unlike `CLOCK_UPTIME_RAW`; Libc's `clock_gettime.3` `[V]` |
| Windows | `GetTickCount64` | milliseconds since the system was started, sleep included; 10–16 ms resolution `[V]` |

`core::seam::SeamWatch` (`core/src/seam.rs`) compares each pass with the
last on both clocks. More than `UNWATCHED_AFTER_S` (= `LEG_STALE_S`, 6 s,
the reference's value) on the awake clock is a **gap**. The two clocks
disagreeing by more than `CLOCK_STEP_S` (2 s) is a **step**.

`Daemon::lose_sight` is the one path for every seam: an awake-clock gap or
a wall step, a heartbeat gap that armed the wake window without being an
absence, a return from away, a pause, a probe rebuild and a new probe
config. It:

- ends any open row at the last watched moment, its end said as unknown;
- sends no recovery notice and drops pending alarms;
- calls `LegWatch::lost_sight` (`model/src/leg.rs`), the reference's gate:
  samples stamped before the resume are ignored; a reply clears the gate;
  a loss before the settle (`RESUME_SETTLE_S`, 30 s, the reference's figure
  from twenty wakes, Wi-Fi back after 3–26 s, median 5) is ignored; a loss
  after it counts from the later of its run's start and the settle's end;
- on a gap or a step, clears the probe series, phase series and byte
  counters, as a return does. On a step the loop's wall-clock timers are
  carried across, so a clock set back an hour does not stop the minute
  rows for an hour.

A leg's watch **not sampled** for longer than `UNWATCHED_AFTER_S` (router
leg unknown; the internet side standing down) loses sight on its own: its
row ends where it was last sampled and its run is forgotten. A pass skipped
for less carries the run. This also stops a run on the internet side begun
before a router outage from being dated back across it.

`AwayWatch::alive_at` (`core/src/away.rs`) re-anchors the heartbeat on the
new wall clock when the two clocks disagree, so a step forward is not time
away and a step back does not blind the watch. `Series::since` has an
upper bound (`SINCE_FUTURE_S`, 1 s) so samples in the future of a backward
step are not read.

### How the thresholds relate

- **Heartbeat gap ≥ 5 s** (`RESUME_AFTER_S`): arms the 60 s wake window
  (`WAKE_SUPPRESS_S`) and is a seam.
- **Awake gap > 6 s** (`UNWATCHED_AFTER_S`): a seam, including one the wall
  clock hides.
- **≥ 30 s unannounced or ≥ 5 s announced**: an `away` record as well.
- **Settle and window:** for a gap that armed the window, the 30 s settle
  ends inside it, so the window governs. The settle governs the seams with
  no window: a pause, a rebuild, a leg unsampled past 6 s. Both waits are
  kept (decided 2026-09-13); dropping the window would report a line dead
  on waking 30 s sooner.
- **One way:** the wake window refuses to *open* an event and never refuses
  to close one. An event open when the machine went away is withdrawn at
  the last watched moment rather than carried across the hole.

## 4. The router's stream in time order, and freezes

- **Late-charged losses.** An unanswered ping is charged when its grace
  runs out, stamped when it was sent, so it lands behind newer replies, and
  the leg's state reads the last element as the newest. The router's
  samples are sorted before they are read.
- **`ping(8)` fallback.** Its watcher now notices `ping` exiting on its own,
  rather than waiting on it for ever with the gateway leg stale.
- **Round trips inflated by a freeze.** A reply the kernel buffered while
  the probe thread was frozen would be timed at the read. On Unix a pass
  that finds the previous one more than a grace period ago on the awake
  clock (`thread_stalled`) forgets everything outstanding, without a sample,
  before reading. On Windows a reply measured more than 500 ms over the
  system's own round trip takes the system's figure, and the same stall
  rule forgets the requests in flight. Since 2026-11-15 a stall there keeps
  each request's slot held until the system completes it, or retires it a
  second past the grace with a new event and buffer (`probe::echo_ring`),
  because a slot freed early let an old reply land in a new request's
  buffer. With every slot held the tick is skipped: neither a sample nor a
  loss.

## 5. After the router returns: no settle, and "not back yet"

The settle is for the machine's own absence. After a router outage the
person was present and offline throughout, and a 30 s settle would hide an
internet side still reconnecting (a redial after a router reboot), charging
it to neither leg: the flattering direction. Decided 2026-09-18:

- `LegWatch::resume` forgets the run as `lost_sight` does, with a zero-length
  settle, so a run begun while the internet was unwatched is dated from the
  router's return. Used only when the internet side was unsampled because
  the router's outage was confirmed; any other seam keeps its settle.
- The router's row `[t1, t2]` plus the internet's `[t2, t3]` is exactly the
  time without internet.
- An internet outage dated from the router's return with nothing past it
  heard since is worded "internet not back yet after the router returned"
  (`NOT_BACK_DETAIL`, `NOT_BACK_ALARM`). It never says the fault was
  upstream: the router's own WAN side is on that side of the split.

## Open

- `CLOCK_MONOTONIC` through a real suspend on a Mac and `GetTickCount64`
  through sleep and hibernation on Windows are checked against their
  documentation, not yet on hardware. Linux was tested.
- The heartbeat persisted to disk is wall-clock across a restart: a clock
  set while the agent was not running is judged as before.
- Removing the call to `thread_stalled` in the ICMP loops is caught by no
  test; the function is tested, the loops need real sockets.
