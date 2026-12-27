# The local read interface

A program on this computer that shows HopSense's measurements, a status
bar, a desktop widget or a script, reads four commands of the agent
instead of the agent's own files: `stream` for the reading now and the
last half hour as they change, and `query`, `events` and `tests` for the
history. Each prints versioned JSON whose contract is
[`spec/local-v1.md`](../spec/local-v1.md). Decided 2026-12-24 as the
transport Omarchy's Nexthop plugin moves onto, and built 2026-12-25.
A fifth, `modules --json`, lists the measurement modules and the
person's choice for each, read the same way; the writes beside it
(`modules on|off`, `defaults nexthop`, `told nexthop`) are the person's
switch ([modules](modules.md)).

Tiers: `[V]` primary source · `[R]` our own measurement or code · `[I]`
inference · `[D]` decision.

## Why not the files `[R]`

`live.json`, `recent.json` and `history.db` are the agent's working files.
The panel ships with the agent and changes with it, and `live.json`
gains and reshapes fields as the agent learns (`recent.json` still says
`total` for the internet leg, the reference's name). A program that ships
on its own schedule, a plugin reviewed by a marketplace for one, cannot
follow those changes.
So the agent maps its files into documents that keep their keys:

- **One contract, versioned.** Every document carries `"v": 1`. Within
  version 1 keys are only added. A key removed or renamed, a unit or a
  meaning changed, is version 2, served beside version 1 for at least six
  releases and three months (`--v N` selects; exit `3` when not served).
- **Pinned by fixtures.** `spec/conformance/local-v1/` holds a document of
  each kind, built from the agent's own types in a test, and `fields.txt`
  every key path in them. A change that drops a path fails the test, and
  the diff of `fields.txt` shows what a change adds. A second test holds
  the contract to naming every key.
- **HopSense's names.** `internet`, not the reference's `total`; `state`
  as the agent has it; units in the keys (`p50_ms`, `loss_pct`); times in
  unix seconds; `null` for what was not measured, never `0`.
- **Built from what the agent publishes.** Nothing here measures.
  Reliability was the one figure a reader could not get without reading a
  week of history; the agent now copies the pillar it scored into
  `live.json` (`reliability`), as it copies Speed.

## The stream `[R]`

`hopsense-agent stream [live] [recent]` is one process that prints
`<key> <json>` once at start and again each time a document differs from
the last one printed: Nexthop's shape of transport, over HopSense's
files.

- **The agent writes faster only while someone reads.** Without a reader,
  `live.json` is written every 10 s (and at once when the tray's case
  moves) and `recent.json` every minute. The stream keeps a mark per
  key, `reader-live` and `reader-recent`, the time rewritten every 4 s.
  While a mark is under 10 s old, the agent writes that file as it does
  for the open details window: `live.json` every 2 s, `recent.json`
  every 5 s. The marks are separate from the window's `panel-open`, so a
  stream that ends never takes the window's away, and per key, so a bar
  that shows only the reading now does not have the half hour, 45 KB,
  rewritten every five seconds for nobody. A third key, `apps`
  (2026-12-25), reads the programs using the network out of `live.json`
  ([apps](apps.md)): the same readings `live` carries, as their own
  document. Its mark, `reader-apps`, also has the agent read the system's
  table every 3 s instead of every 30, as the window's Apps view does, so
  a bar that streams `live` all day does not.
- **No busy polling.** On Linux the stream sleeps in `poll(2)` on an
  inotify watch of the files' folder (*Where the files are*, below) and
  on its standard output. The
  watch takes renames into the folder and removals: the agent replaces
  its files by renaming, and takes `live.json` away when it stops. Writes
  in place, the marks among them, and the database's log are not
  watched, so they wake nothing. It wakes at least every 4 s to rewrite
  its mark and to notice a reading that went stale. Elsewhere it looks
  at the files' size, time and identity every `--interval` seconds (1 by
  default). A file is read only when one of those changed.
- **Bounded, never through a link.** The files are read through the same
  door the support collector uses (`support::read_state_file`): no
  symbolic link, no FIFO, nothing but a regular file, at most 256 KB for
  `live.json` and 2 MB for `recent.json`. A refused file is a document
  with `absent: "refused"`. The marks are written in place with
  `O_NOFOLLOW`, never into anything but a regular file, and the agent
  reads them through the same door, so a FIFO in a mark's place can no
  longer hold its loop.
- **It ends with its reader.** A closed pipe ends it at once on Linux (the
  poll sees the reader gone), within one interval on macOS (whose poll
  reports a gone reader only when asked for POLLOUT, so the stream sleeps
  and then asks without waiting), and at the next line written elsewhere. SIGINT, SIGTERM and SIGHUP end it too. Either way it takes
  its marks away first. A stream killed outright leaves marks that go
  stale within 10 s.
- **It makes nothing.** With no folder for the files it prints `absent:
  "missing"` and writes no mark, so no folder appears for an agent that
  never ran.

## The history `[R]`

`query`, `events` and `tests` open `history.db` with
`Store::open_read_only` beside the running agent: never writable, never
migrated, never a lock the agent waits on (`hopsense-agent mcp` reads it
the same way). They are the assistant tools' own folds with machine
output: an hour's figures come from the same `bucket_figures` the `mcp`
history uses, and an event's network from the same `event_network`. So a
script and an assistant cannot be given different figures for the same
minutes.

- A row is a minute's own, or an hour on this computer's clock. A minute
  with no row was not measured, and none is filled in.
- Networks are numbered as the history numbered them, the same `n` in
  every document and in the assistant's answers, with the fingerprint so
  a reader can match `live`'s `route.fingerprint`.
- Bounded: at most a day by the minute, 370 days by the hour (seven for
  events and checks), 1,000 events, 200 checks; every string one line of
  at most 300 characters.

## Hours kept for a year `[R]`

The minutes are kept seven days, as before. Since 2026-12-25 each hour
is also folded into one row once it is over and kept 370 days (schema
v6, `hours`; `Store::fold_hours`), as Nexthop keeps a year of hourly
rows. One fold makes every row (`hopsense_core::hours::row`): the
document's hours, the assistant's `history` (whose `bucket_figures`
takes its figures), the kept hours and the details window's week. So a
kept hour is the row its minutes gave, and reads the same once they are
gone; a test holds a document equal before and after the fold.

- **Folded once, after the minute that ends the hour.** The loop asks
  after every minute it writes; until an hour has ended that is a number
  compared in memory. The hour's minutes are then read once, about
  11 ms for sixty rows on this laptop, the fold itself 9 µs. A minute
  that arrives for an hour already folded stays a minute.
- **On the computer's clock.** An hour starts where `query` starts it,
  `tz_offset_s` east of UTC (half past the hour in India). A move to
  another offset starts the next hour where the last ended, so no minute
  is in two rows; that hour says how many minutes it has.
- **A history without hours** is folded from its minutes six hours a
  call: a week took 0.55 s in 29 calls, the longest 68 ms, where one call
  for the week stalled the loop 1.8 s. An absence of days costs nothing:
  the fold resumes at the next minute there is.
- **The network keeps its number** while an hour names it: the number
  goes with the last minute, check or hour on it. A network only kept
  hours name is listed with its first and last hour.
- **What it costs.** On this laptop's history (10,134 minutes, 40 MB of
  minute rows) a week of hours is 169 rows, 64 KB of row text in 80 KB of
  pages: 380 bytes a row, about 4 MB for a year.
- **The window's week** draws a bar an hour from these rows, the hour
  still going folded from its minutes by the same function: a refresh
  of the week reads in 1.5 ms what the day's 1,439 minutes read in
  17 ms (release build, the same history). Its events are a line a day
  on the computer's clock: the day's weightiest event in its own words
  (the most severe, then the longest, then the newest) and how many more
  there were. An hour's loss is ticked on the chart from 0.5 %, the Wi-Fi
  leg's amber ([wifi-loss](wifi-loss.md)): nearly every hour loses a
  probe somewhere.
- **The index an hour** is the median of the hour's minutes' indices
  since 2026-12-26 (*The index by the minute*, below), folded with the
  hour's other figures; an hour folded before then keeps none.

## The index by the minute `[D]` `[R]`

Decided 2026-12-26 for 0.1.97: Nexthop's Events tab drew a 24-hour
ribbon of the index and its history a week of hours, and `query` had no
index to give it.

- **As it was scored then.** A minute is kept with the index the agent
  gave it as it closed (schema v8, the minute table's `idx`): scored at
  the flush, from the minute's own lag (the one Responsiveness is scored
  from once the minute is written, `scored_internet`), with Reliability
  and Speed as the loop holds them, by the function the tray's index
  comes from (`Daemon::score_with`). So it is the index the loop then
  publishes from that minute, and a test holds the two equal minute by
  minute; nothing is scored again later from stored rows, which would
  give a figure the agent never showed. Nexthop keeps its minute's
  `idx` the same way, scored as the minute is written.
- **Never invented.** A minute the agent withheld the index for (a leg
  down, a sign-in page, the probes refused, paused) is kept with none,
  and so is every minute an older agent wrote: `index` is `null`, never a
  zero, and nothing is filled in afterwards.
- **Beside the row, never in it.** The row's JSON is what uploads, so
  the index is a column of its own and the wire is unchanged; the sink
  scores a minute from its row as it always did.
- **An hour is the median** of its minutes' indices, rounded half to
  even, with `index_minutes`, how many had one, beside `minutes`
  (`hours::index_of`). The median, not the mean Nexthop's rollup takes:
  one bad minute moves an hour of good ones by a point at most, as the
  hour's p50s do, and an hour that was bad for most of its minutes reads
  bad. The minutes withheld are not in it, and `index_minutes` and
  `outage_minutes` say so; a reader that wants to mark an hour with a
  dropout has them. Folded with the rest of the hour, so a kept hour
  reads the same once its minutes are gone.
- **The pillars are left out.** Responsiveness, Reliability and Speed a
  minute would be three more columns (about 6 bytes a minute, under a
  megabyte a year), and no reader has asked for them; Reliability and
  Speed move over hours and days, so their minute values say little that
  `live` does not.

- **What it costs** `[R]`. Measured 2026-12-26 on a copy of this
  laptop's history (10,104 minutes in 41.8 MB of minute pages, 174 hours
  in 66 KB of row text), taken through SQLite's backup and given an index
  in every minute and hour, then vacuumed:
  - **Disk.** The column is one or two bytes a minute, about 3 KB a day,
    and on this history it fitted in the pages' free space: the minute
    pages and the file were the same size to the byte, 41,844,736 and
    42,119,168. An hour's row grows by 30 bytes of text
    (`"index":88,"index_minutes":60`), 66,132 to 71,352 for 174 hours: a
    year of hours is about 266 KB more on the 4 MB before, and again the
    pages did not grow here.
  - **The upgrade.** Opening the history migrates it to v8, adding the
    column without touching a row: 34 ms for this history's open, the
    migration and one setting written.
  - **The loop.** One index scored a minute, at the flush, from what the
    loop already holds: the minute's lag, Reliability and Speed from the
    publication's caches, and the live window's two lists, copied once.
    The agent's CPU did not move beyond the noise between rounds
    (*Hiding the icon*'s table in [bar icon](bar-icon.md): 0.30 and
    0.37 % of a core before, 0.29 and 0.35 % after).
  - **Reading.** `query --window 24h --resolution minute` grew from
    551,698 to 615,877 bytes (three keys a row, about 45 bytes) and took
    44 and 50 ms before, 51 and 56 ms after (median of 15 runs, two
    rounds, release builds); by the hour, 7 days and 370 days, 12 to
    21 ms before and after alike, the rounds' spread larger than any
    difference.

## Settings a reader can show `[R]`

`live.settings` carries, since 2026-12-26, every switch a widget beside
the agent may offer, each set with `hopsense-agent settings set <key>
on|off`, which the running agent sees within two seconds:

- `tray_icon` and `tray_icon_by` ([bar icon](bar-icon.md), *Hiding the
  icon*): Linux only, `null` elsewhere.
- `notify_outages`, `notify_wifi`, `notify_quality`: the desktop
  notifications' three switches, as the details window has had them since
  2026-10-04, kept where they always were; `settings` reads and writes
  them, and the agent reads them again when another process wrote the
  store, as it does the person's own settings.

## What it costs `[R]`

Measured 2026-12-25 on a Linux laptop (Omarchy, Wi-Fi): a release build
running headless on a state folder of its own, not enrolled, 170 s a
phase, read from `/proc` (CPU time, context switches over every thread,
bytes written).

| | agent CPU | agent switches/s | agent writes | to disk | the stream |
|---|---|---|---|---|---|
| no reader | 0.37 % of a core | 21.7 | 71 KB/min | 154 KB/min | |
| `stream live` | 0.39 % | 21.8 | 145 KB/min | 356 KB/min | 0.024 %, 0.52 wakeups/s |
| `stream live recent` | 0.39 % | 22.0 | 549 KB/min | 896 KB/min | 0.076 %, 0.97 wakeups/s |

- The agent's CPU and wakeups barely move: it composes its reading every
  two seconds whoever reads it, and a reader only has it written. The
  stream printed a `live` line every 2.0 s and a `recent` line every 5 s.
- **The cost is disk writes.** `live.json` is 3 KB, so a live reader adds
  about 0.1 GB a day written (0.3 GB at the disk, with the file system's
  own writes). `recent.json` is 38 KB, so a reader of the half hour adds
  0.7 GB a day (1.1 GB at the disk): the cost the panel's mark was cut
  to avoid on 2026-10-14. A bar that is always on screen should stream
  `live` alone and ask for `recent` only while its chart is open. On
  Linux the two files have been in memory since the same day, which takes
  that cost away (*Where the files are*).

## Where the files are `[R]`

`live.json`, `recent.json` and the marks that ask for them (`panel-open`,
`reader-live`, `reader-recent`, and since 2026-12-25 `reader-apps`) are
rewritten while someone watches and
rebuilt from the loop's memory at every start: nothing in them needs a
disk. Since 2026-12-25 one rule says where they are,
`hopsense_core::statedir::live_dir`, and every writer and reader asks it
(the agent's publication and its reading of the marks, the details
window, `stream`, `live`, `status`, `doctor`, the `open` launcher, the
support collector, the report file and so the `mcp` tools and *Download a
report*, and `uninstall`). A reader that looked anywhere else would say
"not running" beside a running agent, as the window's own copy of the
state rule once did (2026-10-12).

- **Linux: in memory.** For the brand's default state folder the files
  are in `<runtime>/<slug>` (`/run/user/1000/hopsense`), where
  `<runtime>` is `$XDG_RUNTIME_DIR`, or `/run/user/<uid>` when the
  variable is not set: a `sudo -u`, `su` or cron job is given none,
  though the folder is there while the user is logged in or lingering.
  The runtime folder is taken only when it is absolute, a folder and not
  a link, owned by this user and closed to everyone else (mode 0700, the
  XDG rule), all asked of the opened folder (`O_DIRECTORY|O_NOFOLLOW`,
  then `fstat`); and `<slug>` only when it is not there yet or passes
  the same check. The agent makes `<slug>` with mode 0700 and checks it
  again, and makes it once more if it goes from under a running agent.
- **Everything else: the state folder, as before.** macOS and Windows
  have no per-user folder in memory (macOS's `$TMPDIR` is on disk, and
  Windows's temporary folder too). A `--state-dir` of one's own keeps its
  files: the runtime name is the brand's, so two agents of one user on
  two state folders would otherwise share one `live.json`. And a runtime
  folder that fails a check is not used by the agent or by any reader.
- **What moves and what stays.** Only these files (five, six with
  `reader-apps`). The history, the
  identity, the request and answer files (`panel-request.json`,
  `connect-request.json`, the update's ask, `tray-anchor.json`, …) and
  `agent.lock` stay in the state folder: each is written rarely or must
  outlive a reboot.
- **The old copies go.** After its first write in the runtime folder the
  agent removes the five from the state folder, so a reader of an older
  release finds no agent rather than a reading that never changes (the
  window, `stream` and the report file already treat a `t` older than
  20 s as not running; `status` only asks whether the file is there).
  The agent
  and the window ship together; a window left open across the update
  says "not running" until it is opened again.
- **A server.** A probe machine's agent is a systemd user unit started at
  boot with linger (`autostart install --server`): the user manager gives
  it `XDG_RUNTIME_DIR=/run/user/<uid>` (seen in this laptop's
  `systemctl --user show-environment`, the folder tmpfs and 0700; and on a
  lingering probe machine on 2026-12-25, whose running agent's environment
  carries `XDG_RUNTIME_DIR=/run/user/1000`, tmpfs, 0700 `[R]`), which logind keeps
  while linger is on, and an SSH session or a `sudo -u` reader finds the
  same folder. A start with neither (no logind) is the state folder for
  writer and readers alike.
- **What it saves.** Measured 2026-12-25 on the same laptop, as above
  (release build, headless, not enrolled, 170 s a phase), with one
  binary on the default state folder of an XDG home of its own: once
  with a private runtime folder on tmpfs, once with that folder open to
  others, which the rule refuses, so the files go to the state folder as
  in every release before. "To disk" is `/proc/<pid>/io`'s
  `write_bytes`; what the agent hands the kernel (`wchar`) is the same
  in both, 71, 145 and 549 KB/min.

  | | state folder: agent to disk | stream's marks to disk | in memory: agent to disk | marks to disk |
  |---|---|---|---|---|
  | no reader | 131 KB/min | | 31 KB/min | |
  | `stream live` | 441 KB/min | 116 KB/min | 41 KB/min | 0 |
  | `stream live recent` | 947 KB/min | 186 KB/min | 37 KB/min | 0 |

  What is left is the history's minute rows and the log, about 45 MB a
  day. A reader of both files had cost 1.6 GB a day of disk writes, the
  stream's own marks (rewritten in place every 4 s) a sixth of it; an
  agent nobody watches drops from 0.19 GB to 0.05 GB a day. CPU did not
  move (0.29 to 0.39 % of a core for the agent in both, the stream
  0.02 % and 0.08 %), nor did the agent's 22 switches a second.
- **What it no longer survives.** A reboot or the last logout empties
  the runtime folder, so the five-second points of the half hour before
  it are gone, as they are from the agent's memory: a report file made
  within the hour after a reboot has that time's minutes from
  `history.db` and no five-second points for it. A stale `live.json`
  left by a crash no longer survives a reboot either.

## Figures the loop already held `[R]`

Added 2026-12-25, each a new key within version 1, each read from what
the loop already computes or reads, so nothing new is measured or asked
of the system:

- **The public address** (`live.public`), from the trace fetch a speed
  check or a sign-in-page check already makes, on the network it was
  fetched on. It is this computer's alone: the wire carries what it
  always carried (the minute row's network label), and the report file is
  unchanged. The window shows it masked to its first two parts until
  tapped, Nexthop's rule, because screenshots travel.
- **Latency under load** (`live.lag.load`): the idle and loaded halves of
  the load window `inflation` is computed from, with the drain after it;
  `added_ms` is withheld when the loaded median is under 95 % of the idle
  one, a result wrong in direction.
- **The Wi-Fi station's counters** (`live.link.station`): frames sent,
  retried and never acknowledged, and beacons lost since association,
  from the station read the minute's retry window already takes (Linux's
  nl80211); `null` on macOS and Windows, which give none.
- **Each point's traffic** (`recent.points[].down_bytes_per_s`,
  `up_bytes_per_s`): the bucket's own mean from the interface counters
  the minute's traffic is accumulated from (the first reading in each
  five-second bucket is kept, 362 at most), never the three-second
  snapshot and never a minute spread over its points; none across a seam.
  Kept out of the report file, whose contract is its own.
- **The person's settings** (`live.settings`): [the speed
  check](speed-check.md)'s *A person's settings*.
- **The stats grid and the bench** were already there with their units
  (`legs.*`, `instruments[]`); the contract now says their windows, the
  last 30 s and the bench's five minutes.
- **What they cost.** Measured 2026-12-25 on a Linux laptop (Wi-Fi),
  release builds of the agent before and after side by side, headless on
  state folders of their own, 300 s after 30 s: 0.30 and 0.28 % of a
  core, 21.9 and 21.8 switches a second, 12.0 and 12.1 MB resident, the
  difference inside the noise. `live.json` grew from 2.9 KB to 3.3 KB
  (the settings 140 bytes, the load 110, the station 120, the address
  50). `recent.json` gains 22 bytes a point with traffic, written `rx`
  and `tx` in the agent's file: about 8 KB on a half hour's 38 KB, so a
  reader of `recent` has about 46 KB rewritten every five seconds, in
  memory on Linux.

## What it does not include yet `[I]`

What Nexthop's panel shows and the agent does not measure or keep, a
later addition within version 1 (new keys): the pillars by the minute.
The index by the minute and the hour arrived on 2026-12-26 (*The index by
the minute*), and per-app traffic and timing as applications see it on
2026-12-25 as `live.modules.apps` and `live.modules.sockets`, on Linux,
while each module is on ([apps](apps.md)).
