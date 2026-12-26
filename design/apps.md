# Apps using the network, and timing as they see it

Two local modules on Linux, read from the same table: `apps` (`apps@1`,
2026-12-25) says which programs on this computer move how much, and
`sockets` (`sockets@1`) the round trip their own connections see. Both
are `private` and `upload: never` ([modules](modules.md)): off on a plain
install, on when the person turns them on or under the Nexthop plugin's
defaults, and nothing from either leaves the computer. The rules are the
reference's `apps.py` (`AppTraffic`, `socket_timing`, `latency_stats`)
`[R]`; the code is `core/src/platform/sockdiag.rs` (the netlink messages),
`core/src/platform/procsock.rs` (the live read and the walk of `/proc`),
`core/src/sockets.rs` (the fold and the timing), `agent/src/modules/apps.rs`
(the loop's half) and the panel's `web/src/Apps.tsx`.

Tiers: `[V]` primary source · `[R]` our own measurement or code · `[I]`
inference · `[D]` decision.

## What is read

- **The table.** The kernel's `NETLINK_SOCK_DIAG` answers a dump of every
  TCP connection, every user's, with its `tcp_info`, to an unprivileged
  process: what `ss -ti` reads `[R]`. The agent asks for the states that
  carry data (established, the handshake's first half, and the endings),
  so no listening socket and no `TIME_WAIT` remnant, and asks for both
  address families in one request (`TCPDIAG_GETSOCK`, the kernel's older
  form, which it answers for both at once). The kernel walks every bucket
  of its connection table for each request, whatever the family and
  however few connections there are, so one request is half the work of
  one a family: on a laptop whose table has 262,144 buckets, about a
  millisecond a walk once the processor is awake, up to several when it
  is not `[R]`. A kernel that refuses the older form is asked a family at
  a time from then on. From each connection it keeps its cookie (unique
  for the boot, and kept when the program has closed the socket and the
  connection is still ending), its inode, its user, and from `tcp_info`
  the bytes the peer acknowledged and the bytes received, the smoothed and
  the lowest round trip, and the bytes sent again. Its addresses are read
  only to tell a loopback connection apart, then dropped with the message.
- **Bounded.** At most 10,000 connections kept, a loopback one never
  (it counts nowhere, so it takes no room): a table with more is cut, and
  a cut table counts no traffic (*Where it goes*), however its rows fall.
  512 datagrams a request, each read whole into 64 KB or refused
  (`MSG_TRUNC`), only the kernel's (the sender's port 0; another is passed
  over), a second's timeout on each receive (a socket that cannot be
  given one is not used) and 2 s for the whole table, or the reading has
  failed. IPv6 refused after it gave rows is a cut table; refused before,
  it is switched off. A message whose length is past what is left of its
  datagram is refused, compared and never summed, so no length wraps. A
  field past the length a kernel answers is no figure, and a round trip
  the kernel never timed (0, or `~0` for the lowest) is no figure, never
  zero.
- **A module the kernel loads.** Where `inet_diag` and `tcp_diag` are
  modules not yet loaded, the first request has the kernel load them: the
  kernel runs `modprobe` itself, as it does for `ss`. The agent starts no
  program.
- **The programs' names** (`apps` only). A connection's inode is what a
  program's descriptor links to (`/proc/<pid>/fd/N` → `socket:[inode]`).
  Only a connection of this user's not named before is looked for, and
  only among this user's processes: `/proc/<pid>` is opened as a folder
  (`O_DIRECTORY|O_NOFOLLOW`), asked whose it is (`fstat` on the open
  folder), its `fd` folder opened under it, each link read
  (`readlinkat`) and never followed, and the name read from `comm` under
  the same folder, at most 64 bytes, cleaned as a Wi-Fi name is
  ([wifi-names](wifi-names.md)) and cut to 15 characters; `comm` is opened
  without waiting (`O_NONBLOCK`) and read only as a regular file, and
  `/proc` is walked only if it is the proc file system (`fstatfs`). The
  processes that owned connections lately are looked at first, and the
  walk stops as soon as every wanted connection is found. It is bounded at
  1.5 s for the whole walk (the reference's deadline for `ss -p`) and
  8,192 of this user's processes; another user's are passed over unread
  and do not count against it, so they cannot use it up. Each process has
  a budget of 20,000 descriptors: one with more is passed over, its
  connections counted with the remainder, and the walk goes on. A walk cut
  short is tried again after 30 s, doubled after each cut in a row up to
  16 minutes, its connections counted meanwhile with the remainder. Every
  other process is
  walked at most once every 15 s: in between a new connection is looked
  for among the processes known lately, which hold nearly all of a
  browser's new connections, and one not found there waits for the next
  whole walk, counted with the remainder until then.
- **No program is started.** All of it runs in the agent's process, on a
  thread of its own parked until the loop asks, so a slow walk never
  holds the loop's probes.

## Who a connection counts for

- **This user's program**, by name; one row a name, its connections added.
  A name is what the program calls itself: any program of this user's can
  call itself `firefox`, and nothing in a name is markup. The panel shows
  a name as plain text, and a reader of the local interface must too.
- **Another user's program**: never looked into. All of them are one row,
  with no name ("Another user's programs").
- **Nobody**: this user's connection whose program was not found (closed
  between the read and the walk, a walk cut short, or `sockets` on alone,
  which asks for no names). It counts with the remainder.
- **Never**: a loopback connection. It never reaches the network, so it
  is no program's network traffic, and its round trip is the computer
  talking to itself. The reference counted both; this is a departure
  `[D, 2026-12-25]`.

## The rates and totals (`apps`)

The reference's rules, keyed by cookie where it keyed by addresses and
process:

- A program's rate is the sum of its connections' differences since the
  last reading, over the interval. The first reading is a baseline: each
  connection's counters hold its whole life, which is not an interval's
  traffic. A connection born since the last reading counts its whole life;
  one that closed between readings takes its last difference with it,
  which no method without capture can count.
- Totals are kept since the module turned on, in the agent's memory and
  its reading of now (below). Every program with a connection in the
  interval is kept; once more than 128 are known, the quietest of those
  with none in the interval are forgotten, toward 128. A computer whose
  programs all hold connections at once keeps them all; what is published
  stays the eight busiest. Every program known gets a point each interval,
  a quiet one zeros, kept for the last minute (at most twenty).
- `top` is the eight busiest, then quiet ones by their totals. A program's
  round trip and queueing are the medians over its connections that pass
  the guards below; none passing is no figure.
- **The remainder** (`other`) is what the route's interface counted over
  the same interval less every row's bytes, read beside the table: UDP,
  QUIC among it (much of a browser's traffic), connections nobody was
  found for, and the protocols' own overhead. Never below zero; no figure
  when the interface's counters went back. A connection on another
  interface counts in its row and not in the interface's figure.
- An interval over 90 s counts nothing, and a pause, a sleep or a step of
  the clock makes the next reading a baseline (`Daemon::lose_sight`).

## The timing (`sockets`)

Each connection is its own control: its lowest round trip is the path's
floor (distance, switching, serialisation), so the smoothed round trip
less the lowest is queueing with distance divided out, and a connection to
another continent compares with one next door. The reference's guards,
ported whole `[R]`:

- at least 4 KB carried (a floor from a connection that was never quiet is
  biased high, which understates queueing);
- both figures above zero and under 10 s (past it, a broken measurement);
- the lowest not above the smoothed by more than 0.05 ms (a stale field);
- at least three qualifying connections, else the figures are `null`.

A connection the kernel has not timed is not counted as refused: absent
evidence is not bad evidence. Medians and the 95th by nearest rank, as the
reference takes them. The figure does not feed the model's `pressure`,
which takes a socket queueing figure and is passed none: feeding it is a
scoring change with vectors of its own.

## When it is read

Every 3 s while someone looks at the programs (the details window's Apps
view, or a `stream apps`: the mark `reader-apps`), every 30 s otherwise,
for the totals; nothing while paused, and no reader at all while both
modules are off. The window's main view and a `stream live` are not
looking at the programs: a bar that streams `live` all day has the table
read every 30 s. The rule is
asked every 10 s from the cached choices, and at once after a switch.
`live.json` carries `modules.apps` and `modules.sockets` while each is on
(`spec/local-v1.md`), so any reader of `live` gets the same readings; a
`stream apps` gets them as their own document and only adds the faster
reads. The file is local, never in the history, and where it is follows
the agent's other live files ([local-interface](local-interface.md),
*Where the files are*): on Linux, in the runtime folder in memory, so the
readings cost no disk writes; with a state folder of one's own, or a
runtime folder that is missing or fails its checks, in the state folder,
on a disk.

## Where it goes

Nowhere off the computer. Neither module has a section on the wire, so a
sink is not told of either (the envelope's `modules` names only modules
that may upload), cannot switch them, and receives nothing from them. No
record, no minute row, no report file, no support report and no line of
the agent's log carries a program's name or a socket figure. Daemon tests
hold that over the lines sent and those left waiting in the queue, the
history and its database log, the half hour, the report file, the support
report and the agent's own log file and standard error, each looked at
only once it is shown to hold what it should (the minutes sent and
queued, the report's minutes, the module's own log lines); and they find
the readings in `live.json` in whichever folder it is. `EGRESS.md` is
unchanged: neither module sends anything anywhere.

**A reading that is not whole counts nothing.** A table the kernel would
not give, or one cut short at 10,000 connections, says nothing about
which connections continued: a continuing connection missing from it,
counted as born at the next reading, would add its whole life again.
Such a reading shows no rate and no timing, and the next whole reading is
a baseline; an empty table read whole is a fact, and a connection in the
next is counted as new.

## What it cannot see

UDP has no per-connection byte counts in the table, so QUIC is only in
the remainder. Connections in another network namespace (a container's)
are not in this namespace's table; what they move through this computer's
interface lands in the remainder. A connection that opens and closes
between two readings is never seen, and at 30 s that is most short ones.

## Not planned elsewhere

macOS has no public per-process byte counters (`nettop`'s source is a
private framework), and on Windows the per-connection counters need an
administrator to switch on collection; only one's own connections give
timing on either. Neither module is offered there `[I]`.

## What it costs

Measured on a Linux laptop on Wi-Fi (16 cores, a connection table of
262,144 buckets, a browser and a few chat programs open) `[R]`: release
builds of one binary, side by side on state folders of their own, one with
both modules on and one with both off, 300 s a phase after 30 s, CPU and
context switches read from `/proc` over every thread, and the module's own
thread on its own.

| | the module's thread | both on less both off | resident |
|---|---|---|---|
| nobody looking (a read every 30 s) | 0.033 % of a core | 0.11 % (within the noise) | +0.2 MB |
| a bar streaming `live` | 0.020 % | 0.02 % | within 1 MB either way |
| the Apps view (`stream apps`, every 3 s) | 0.13 % | 0.15 % | within 1 MB either way |
| the view, 1,000 connections, 20 replaced a second | 0.39 % | 0.43 % | the same |
| the view, 200 programs of 4 connections each | 0.26 % | 0.31 % | +1.3 MB |
| the same, one program replaced every 10 s | 0.33 % | 0.34 % | +1.4 MB |

The last two rows are many programs rather than many connections of one:
200 processes of their own name, each holding four connections that carry
a little every second, all of them active and so all kept (above 128,
nothing is idle to forget).

- **A reading is the kernel's time.** The thread spent no measurable user
  time; a reading in the view is about 3.5 ms of system time, nearly all
  of it the kernel walking its table's buckets for the dump: 1 to 3 ms
  for 40 connections, 4 to 6 ms for 1,000 or for 800 of 200 programs.
  Asked a family at a time it had been twice that, about 6 ms a reading.
  For comparison, the reference's `ss -tinpH` took 24 ms of CPU a read on
  the same laptop, 21 of them in the kernel, every 3 s whatever was on
  screen.
- **Naming is paid once.** The first walk named 30 connections in 23 ms
  (500 to 600 processes, 5,000 descriptors, every user's process opened and
  passed over); with 200 programs, 800 connections in 42 ms (805
  processes, 6,768 descriptors). Later readings walk nothing while no
  connection is new. With 40 new connections a reading in a process
  holding 1,000 descriptors, naming them took 4.6 ms; with a program
  replaced every 10 s, the recent processes are looked at first, about
  0.8 ms a reading, and a whole walk at most every 15 s, 35 to 38 ms.
- **Wakeups.** The thread wakes once a reading, about 1.2 context switches
  each: 0.04 a second while nobody looks, 0.4 a second in the view. The
  two agents differed by 0.6 to 1.3 switches a second in every phase, of
  about 25 each. In an earlier run the difference was two a second, and
  it was the D-Bus client's pool of blocking threads, which keeps each
  idle thread waking every 500 ms and had grown to two threads in one
  agent and one in the other; started four at a time, the agents with
  both modules off had two and those with them on had one. Since
  2026-12-26 an idle pool thread leaves after 500 ms: `hopsense-core`
  holds `blocking` below 1.7.0, and `core/tests/dbus_pool.rs` fails while
  a pool thread stays.
- **`live.json`** grows from 3.4 KB to 5.6 KB while nobody looks and to
  9.4 KB in the view (eight rows with a minute's points each), 10.0 KB
  with 200 programs, since only eight are written, in memory on
  Linux unless the live files are in the state folder (above).
