# The local read interface, version 1

What a program on this computer reads to show HopSense's measurements:
a desktop widget, a status bar, a script. Five commands of
`hopsense-agent`, each printing JSON on standard output. They read the
agent's own files, which change shape between releases; the documents
here do not, within a version. Built from what the agent already
measures and publishes: nothing here measures anything.

The design note is `design/local-interface.md`. Every document below is
in `conformance/local-v1/`, and `conformance/local-v1/fields.txt` lists
every key path; the agent's tests hold the code to both.

## Versions

- Every document carries `v`, the contract's version: `1`.
- Within version 1 a document only gains: a new key in an object, a new
  value of a field documented as open (`kind`, `state`), a new key on
  `stream`. Nothing is removed or renamed, no unit changes, no meaning
  changes. A reader ignores keys it does not know.
- Anything else is version 2. An agent that serves version 2 goes on
  serving version 1 beside it for at least **six releases and at least
  three months**, whichever is longer, and says which it serves: every
  command takes `--v N`, and an agent that does not serve `N` exits `3`
  with a sentence on standard error. A reader that passes `--v 1` today
  keeps working through that window.
- An agent with no `stream` command (0.1.94 and earlier) is too old for
  this contract: it exits `2` with its usage.

## Common rules

- Times are unix seconds: `t`, `ts`, `*_ts`, `since`, `at` and the like.
  Round trips are milliseconds (`*_ms`), loss and shares percent of what
  was sent (`*_pct`, 0 to 100), rates Mbit/s (`*_mbps`) unless the key
  says otherwise (`*_bytes_per_s`, `*_packets_per_s`), frequencies MHz.
- A figure that was not measured is `null`, never `0`. Every key listed
  here is present in every document of its kind, `null` when it has no
  value, so a reader never needs to test for a key that version 1 names.
- Strings copied from the agent's files (`verdict`, `detail`, `reason`,
  …) are one line of at most 300 characters.
- Exit codes: `0` printed; `1` the history could not be read; `2` an
  argument it cannot take (a window too long, a limit out of range);
  `3` a contract version it does not serve.
- Nothing is sent anywhere. `query`, `events`, `tests` and `modules
  --json` write nothing;
  `stream` writes its marks (below) and nothing else. None of them
  creates the state folder.

## `stream [live] [recent] [--interval S]`

One long-lived process. It prints one line per document,
`<key> <json>\n`, once for every key at start and again each time that
document differs from the last one printed, until its reader closes the
pipe or it is told to stop (SIGINT, SIGTERM, SIGHUP). Both keys when
neither is named; `live` lines before `recent` lines in one look.

- While it runs it keeps a mark per key beside the agent's files (in
  memory on Linux, the state folder elsewhere: `design/local-interface.md`),
  `reader-live` and `reader-recent`, and the agent writes `live.json`
  every 2 s and `recent.json` every 5 s instead of every 10 s and every
  minute. Ask only for what is on screen: `recent` costs the agent a
  45 KB write every five seconds, to the disk on macOS and Windows.
- The marks are removed when the stream ends. A stream killed outright
  leaves them; the agent ignores a mark older than 10 s.
- On Linux the stream sleeps until the agent renames a file into the
  folder, and notices a closed pipe at once. Elsewhere it looks every
  `--interval` seconds (default 1, from 0.25 to 60); on Windows a closed
  pipe is noticed at the next line printed.

### `live`

The reading the tray and the details window show now.

- `v`: `1`.
- `t`: when the agent composed the reading; `null` with no reading.
- `running`: the reading is at most 20 s old, so an agent is measuring.
  A stopped agent's last reading is printed again with `running` false.
- `absent`: why there is no reading: `missing` (no agent, or one that
  stopped and took its file away) or `refused` (the file is a link, not
  a regular file, longer than 256 KB, or not JSON); `null` with one.
  With `absent` set every other field is `null`, `false`, `0` or empty.
- `agent_version`: the agent that wrote the reading.
- `state`: `ok`, `paused`, `no-route`, `captive`, `local-down`,
  `wan-down` or `tunnel-down`. Open: a reader shows an unknown value as
  the `verdict`.
- `paused`: measuring is paused. `enrolled`: this computer is enrolled
  with a service.
- `index`: 0 to 100, and `band` (`excellent`, `good`, `fair`, `poor`,
  `bad`, open); `null` when withheld.
- `verdict`: the tray's first line. `verdict_long`: the same as a
  sentence.
- `pillars`: `responsiveness`, `reliability` and `speed`, each 0 to 100
  as the index was scored from it, `null` when it could not be (below an
  hour watched on this network, Reliability is `null`).
- `legs`: the path in legs, each over the agent's live window:
  - `local`: this computer to its router, the Wi-Fi or the cable.
  - `wan`: the router to the internet, the provider and beyond.
  - `internet`: this computer to the internet, the whole trip.
  - `edge`: this computer to the provider's edge, where the provider
    measures one; `null` otherwise.
  - `isp`, `beyond`: the router to the edge and the edge on; `null`
    without an edge, through a VPN and on a phone's hotspot, where the
    split says nothing about the provider.
  - each leg: `count` (probes answered or lost; `0` and every figure
    `null` with none), `p50_ms`, `p75_ms`, `p95_ms`, `max_ms`,
    `jitter_ms`, `last_ms`, `loss_pct`.
- `local_loss`: loss on the near leg over the last ten minutes on this
  network, from the paired probe, or `null` with too few minutes:
  `loss_pct`, `band` (`ok`, `warn` from 0.5 %, `bad` from 3 %),
  `minutes`, `router_pct` and `anchor_pct` (the two shares it is the
  smaller of).
- `lag`: Lag, the latency figure the index scores: `now_ms` over the live
  window, `scored_ms` the one Responsiveness was scored from, `icmp_ms`
  over the ICMP probes alone; `best_ms`, `typical_ms`, `worst_ms` this
  network's own range; `inflation`, loaded over idle; `pressure`, what
  the line is doing now: `state` (`clear`, `busy`, `congested`),
  `queue_ms`, `source` (`probes`).
- `instruments`: every instrument of the internet pool: `key`, `kind`
  (`icmp`, `tcp`, open), `target`, `active` (seated: its probes are the
  internet leg), `quarantined`, `count`, `p50_ms`, `p95_ms`,
  `jitter_ms`, `loss_pct`.
- `observed`: instruments measured beside the legs and never scored
  (`quic-*`, `dns`, `dns-common`, `http`), a leg each, by key.
- `blocked`: probes this computer refuses to send: `key`, `target`,
  `reason` (the operating system's words), `since`. A refused probe is
  never loss.
- `router_blocked`, `internet_blocked`: the words while this computer
  refuses the probe to its router, or every probe to the internet;
  `null` otherwise. `router_unprobed`: the router is not asked, because
  its address goes into a tunnel.
- `reach`: the last reachability check, or `null` before one: `verdict`,
  `captive` (this network is confirmed to be a sign-in page),
  `checked_ts`.
- `vpn`: `null` unless the scored probes leave through a tunnel:
  `iface`, `type` (`wireguard`, `tailscale`, `tun`, `ppp`, `tunnel`),
  `scope` (`full`, `partial`), `via` (the instrument keys through it, of
  `probed`), `since`, `country` and `exit` of the tunnel's far end once
  known.
- `route`: the default route, or `null`: `iface`, `kind` (`wifi`,
  `ethernet`, open), `gateway`, `network_kind` (`private`, `tether`,
  `public`), `fingerprint` (the network as `query`'s `networks` name it).
- `link`: `kind`, `signal_dbm`, `noise_dbm`, `band_mhz` (the centre
  frequency), `width_mhz`, `tx_rate_mbps`, `rx_rate_mbps`, `standard`,
  `retry_pct`; Wi-Fi fields `null` off Wi-Fi or where the platform gives
  none.
- `rates`: this computer's traffic on the physical interface over the
  agent's last few seconds: `down_bytes_per_s`, `up_bytes_per_s`,
  `down_packets_per_s`, `up_packets_per_s`. `loaded`: the agent counts
  this computer as carrying traffic now.
- `speed`: the speed check.
  - `score`: the Speed pillar; `scored` whether it set the index,
    `samples` how many checks it was taken over, `score_at` when the
    newest of them ran, `baseline_down_mbps` this line's own normal.
  - `last_ts`: the last check on any network, failed ones included;
    `last_down_mbps`, `last_up_mbps`, `last_ping_idle_ms`,
    `last_ping_loaded_ms`; `last_failure` why it had no figure
    (`down:http-429`, `up:timeout`, …), `null` after one that measured.
  - `running`, `running_since`, `phase` (`starting`, `download`,
    `upload`, `finishing`): a check now.
  - `asked`: when someone asked for a check that has not finished, and
    `waiting_for` what it waits for (`starting`, `settling`, `outage`,
    `no-network`, `paused`).
  - `outcome`: what became of the last check asked for: `asked`, `at`,
    `result` (`ok`, `failed`, `discarded`, `metered`, `disabled`,
    `paused`).
- `since`: when a condition began, `null` while it holds not: `outage`
  (a confirmed outage), `lookups_failing` (names fail while the legs
  answer), `part_unreachable` (part of the internet does not answer),
  `captive` (a sign-in page).
- `lookups_cause`: whose DNS server fails while names do, once a check
  has settled it, else `null`: `cause` (`silent`, `refused`, `blocked`),
  `whose` (`router`, `vpn`, `server`), `tunnel`, `at`.
- `update`: `latest`, the newest release the agent's service or feed
  offers; `available`, newer than `agent_version`; `checked_ts`;
  `updated`, "Updated to 0.1.95" for a day after this computer updated
  itself.

### `recent`

The last half hour in five-second points, oldest first.

- `v`, `t` (when the agent wrote them), `absent` (as `live`'s),
  `bucket_s` (5).
- `points`: `t` the bucket's start; `local_ms`, `wan_ms`, `internet_ms`,
  `isp_ms`, `beyond_ms` the mean round trip in the bucket on each leg,
  `null` for a gap; `loss_pct` every probe lost over every probe sent,
  router and internet pooled, `null` when nothing was sent;
  `local_loss_pct`, `internet_loss_pct` each leg's own; `signal_dbm` the
  bucket's last Wi-Fi reading; `vpn` a tunnel carried the internet side
  for some of the bucket. A loss with no `internet_ms` is down; nothing
  sent is a gap. `isp_ms` and `beyond_ms` only where an edge is
  measured.

## `query --window W [--resolution minute|hour]`

The history, one row a minute or an hour, one document. `--window` is a
span (`90m`, `24h`, `7d`, `1h30m`), at most `24h` by the minute and `7d`
by the hour (what the agent keeps); default `1h` by the minute.

- `v`, `from`, `to` (the window, `[from, to)`), `tz_offset_s` (this
  computer's offset east of UTC: hours start on its clock),
  `resolution`, `bucket_s` (60 or 3600).
- `networks`: the networks the rows name: `n` (the history's number for
  it, the same in every document and in `hopsense-agent mcp`'s answers),
  `fingerprint`, `first_ts` and `last_ts` (its first and last minute in
  the history), `current` (the network of the newest minute).
- `rows`, oldest first; a minute with no row was not measured, and no
  row is filled in:
  - `t`: the row's start (the first hour's may be before `from`: it
    holds only the minutes inside the window); `minutes`: minutes
    measured in it.
  - `local`, `wan`, `internet`: `p50_ms` (the median of the minutes'
    p50s), `p95_ms` (the mean of their p95s), `loss_pct` (the mean of
    their losses), `jitter_ms` (the median of theirs; `null` on `wan`).
  - `isp`, `beyond`: the same, `p50_ms` and `p95_ms` only, where an edge
    was measured in the row; `null` otherwise.
  - `own_down_mbps`, `own_up_mbps`: this computer's own traffic over the
    seconds observed.
  - `vpn`: most of its minutes went through a tunnel; `vpn_minutes`,
    `captive_minutes` (under a sign-in page) and `outage_minutes` (an
    outage open as the minute closed) count them.
  - `network`: the `n` most of its minutes were on.

## `events --window W`

The events that overlap the window, oldest first, one document; default
`24h`, at most `7d`. At most 1,000 are listed: the newest.

- `v`, `from`, `to`, `networks` (as `query`'s), `left_out` (older events
  of the window not listed, counted among the newest 5,000).
- `events`: `id` (the history's own: the same event in every document),
  `ts`, `ended_ts` (`null` while open and when its end was not seen),
  `open` (still going, or the agent stopped before it ended),
  `end_unseen` (closed without its end being seen: the machine slept,
  the agent stopped; `detail` says why, and the stored end is no
  measurement), `kind` (`outage`, `disruption`, `dns-failing`,
  `part-unreachable`, `no-route`, `network-change`, `associate`,
  `tether`, `vpn`, `captive`, `rate-drop`, `away`, `agent-update`, …,
  open), `severity`, `leg` (`local`, `wan`, `edge`, `isp`, `beyond`,
  `tunnel`, or empty), `detail` (the agent's words), `cause` (on a
  `roam` or `disassociate` the `kicks` module explained, since
  2026-12-25: `by`, `ap` when the access point ended the association,
  `this-computer` when this computer moved on to another, `link` when it
  gave up a lost link; `reason`, the 802.11 reason code; and
  `reason_text`, its words from `spec/wifi-reasons.json`, absent for a
  code with none; `null` on every other event; never an address),
  `network` (the `n` it happened on, when a minute says).

## `tests [--limit N]`

The newest speed checks, newest first, one document; `--limit` 1 to 200,
default 24, over the seven days the agent keeps.

- `v`, `networks` (as `query`'s).
- `tests`: `ts`, `kind` (`content`, the speed check; open), `engine`,
  `ok`, `down_mbps`, `up_mbps`, `ping_idle_ms` and `ping_loaded_ms` (the
  round trip before the check and while it ran), `jitter_ms`, `bytes`,
  `failure` (why it has no figure, as `live`'s `last_failure`), `asked`
  (a person asked for it), `vpn` (the tunnel it ran through, `wg0` or
  `wg0@AMS`; `null` without one), `band_mhz` (the Wi-Fi frequency it ran
  on), `network`.

## `modules --json`

The measurement modules this agent knows and the person's choice for
each (`design/modules.md`), one document. Reads only. `modules on|off
<name>…`, `modules defaults nexthop` and `modules told nexthop` write the
choices; without `--json` the list is lines for a person.

- `v`.
- `modules`, in the order a surface lists them, every module this build
  knows, built or not:
  - `name` (`apps`, `sockets`, `peak`, `kicks`, `capacity`, `trace`;
    open), `title` (the clause a surface shows), `version` (the newest
    this build runs, `null` when not built).
  - `state`: `on`, `off`, `waiting` (its service asks for it and it waits
    for the person) or `unavailable`; open. `why` says why `unavailable`:
    `not-built` (listed, not in this version), `platform` (not on this
    system), `servers-only` (only on a server install); `null` otherwise.
  - `by`: in whose name it is on, or off by the person: `you`, `nexthop`
    (the plugin's default), `provider` (its service, for a light module),
    `server` (its service, on a server install), `default` (on for every
    install); `null` for an off or a wait nobody chose.
  - `class`: `light` (under 1 MB an hour, reads nothing private), `data`
    (moves real data) or `private` (reads other programs' activity).
    `local`: a person may turn it on with no service asking. `upload`:
    `never`, or `asked` (sent only while the service asks, and the
    person agreed).
  - `cost`: one sentence. `consent`: what it reads and keeps, what it
    costs and where its results go, the text `modules on` shows.
- `defaults`: `null` until `modules defaults nexthop` has run, then `by`
  (`nexthop`), `at` (when it first ran), `told` (the person has seen
  what it turned on, or nothing is on in its name) and `line` (what to
  show once while `told` is false, else `null`).

## Not in version 1

Each a later addition within version 1 (new keys), as the agent comes to
measure or keep it: the Wi-Fi network's and access point's names, per-app
traffic, the peak test, timing as applications see it, hourly rows kept
for a year, the station's counters, the public address, and a per-minute
index.
