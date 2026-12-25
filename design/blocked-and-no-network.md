# Probes this machine refuses, and no network

A probe the operating system refuses to send is not a lost probe. It
records no sample, is charged to nobody, and is said as what it is:
*blocked on this machine*, with the system's own words and the usual cause
on that platform. Everything refused at once in an unreachable's words is
not a permission at all but a machine with no network, and while the Wi-Fi
stays associated those refusals are the router's outage.

Tiers: `[V]` primary source · `[R]` our own code, tests or measurements ·
`[I]` inference.

## 1. What a refusal is

- A send the kernel refuses never reached the wire, so it proves nothing
  about the network. `ProbeControl` (`core/src/probe/mod.rs`) counts
  refusals per probe; after `BLOCKED_AFTER_REFUSALS` (2) in a row the probe
  is *blocked*, and the first sent probe clears it.
- For TCP the refusals are the errors that never left the machine:
  unreachable, network down, no source address, permission denied, and
  "no route to host" only when it came back faster than any round trip
  (`REFUSED_FAST_MS`, 20 ms; `core/src/probe/tcp.rs`). A timeout, a reset or
  a refused port is a loss. See [unwatched-time.md](unwatched-time.md),
  section 1.
- A refused send records no sample, so the leg reads `count` 0 and `loss`
  null. The index's weights and bands are untouched.

`[R]` The case that set it: a laptop stopped recording router readings two
minutes after an update, while its internet leg kept answering. The leg
past the router is derived from the router's reading, so both segments of
its path read "No recent readings", which looks like a quiet network. A
`doctor` run from a terminal got every reply from the router, because on
macOS a process started from a terminal carries the terminal's Local
Network permission, not the app's. The agent knew the probe was refused;
nothing told the sink or the person.

## 2. On the wire

The minute row's optional `blocked` list (`spec/protocol-v1.md`):

```json
"blocked": [{"leg": "local", "instrument": "local",
             "reason": "No route to host (os error 65)", "since": 1789300000}]
```

- One entry per probe blocked as the minute closes, at most 16, absent when
  nothing is refused. No address: the panel keeps the target locally.
- `reason` is the system's words for the last refused send, one line,
  control characters replaced, cut at a character boundary to at most 160
  bytes (`wire::blocked_reason`). `since` is when the run of refusals began.
- An **observed** instrument (one that reads no leg) never goes on the
  wire's list; `live.json` still names it for whoever diagnoses. A sink
  passes over an internet or edge entry when that leg answered in the same
  minute: one instrument refusing among answering ones leaves the leg
  measured. `[R]` A lookup instrument stuck on a resolver the network had no
  route to once made a page say the leg past the router was blocked while
  it read 4 ms.

## 3. Withhold what is not true

A minute whose router probe was refused withholds its index and
Reliability, because no outage on either side of the router could be
judged. It is not a watched minute for Reliability either: time nobody
could watch is never charged ([unwatched-time.md](unwatched-time.md)).
Responsiveness and Speed stand, because they measured.

- The same rule holds in the agent's index (`Daemon::router_blocked`,
  whoever refuses), the panel's pillar, the store's watched minutes
  (`core/src/store.rs`) and a sink's scorer.
- The reason is said: "withheld: this machine refused the probe to its
  router, so no outage here could be judged".
- A refused router leaves the router leg unknown, and an unknown router leg
  never vouches for the internet side, so nothing past it is charged
  either.

## 4. Saying it, and asking at the right moment

Stopping the app until it has the permission was considered and rejected:
the explanation only exists because the minutes keep arriving, and the
internet figures are still right. So it refuses to pretend instead.

- **Tray:** the icon is grey, the line reads "Router blocked on this
  machine", and the menu's first line names the cause: "Needs permission to
  see your router" on a Mac, "A firewall on this computer blocks the
  router" elsewhere.
- **On a Mac** the menu offers *Allow router access…*, which reopens the app
  through LaunchServices (`/usr/bin/open`) once this process has exited, or
  opens System Settings › Privacy & Security › Local Network. macOS lists an
  app there only after it has asked, so the first step is to open the app
  and click Allow, the list second. The updater relaunches an app a person
  opened the same way, because a child process of the updater is not a
  launch macOS puts its question on `[I]`. The one-line installer leaves
  the Mac's question to the app, not the terminal.
- **Panel:** its notes lead with what this costs, the fix and the system's
  words. An internet probe refused on a Mac is a firewall's doing, never
  the permission, which covers the local network only.
- **Desktop:** said once, after the block has held fifteen minutes of
  watched time, remembered per network (`agent/src/blocked_notice.rs`).
- **`doctor`:** `running_blocked` reads the running agent's refusals from
  its `live.json` (a bounded read of a regular file), and `diagnosis` is set
  when the agent's router probe is refused while doctor's own check was
  answered, so a terminal run cannot look healthy beside a refused agent.

## 5. The internet blocked

Every seated internet instrument refused while the router answers is this
computer blocking the internet, as a firewall that filters by app does
(`Daemon::internet_blocked`, `Case::InternetBlocked`; `spec/verdict.json`
1.21.0: "The internet is not measured: this computer blocks the probes to
it"). The leg has no samples, so there is no Response, and an index from
Speed and Reliability alone would say "fine" about a line nothing
measured: it is withheld. The words are kept for refusals that are this
machine's (`internet_refusal`): a permission's words, or the router
answering a probe sent since the refusal began.

## No network

A router reboot behind a mesh access point showed the rule above had no
case for everything refused at once `[R]`. The laptops' Wi-Fi stayed
associated, the router stopped answering, and a few seconds later macOS
refused every send: "No route to host" to the router and the ICMP anchor,
"Network is unreachable" to every TCP and QUIC instrument `[I]`: macOS
checked its address with the router after a roam, found it gone, and
withdrew the route. Three machines on that network were each told to grant
a permission they had, and one panel then said "Your connection is fine"
with nothing measured.

A permission cannot do that. macOS's Local Network permission covers the
local network only, and an app firewall refuses with "Permission denied" or
"Operation not permitted", never "unreachable". Decided 2026-09-28:

1. **No network is said as such** (`Daemon::no_network`,
   `probe::refused_for_permission`). The router and every instrument that
   reads a leg refused at once, none for a permission, is no way out. No
   permission notice, no *Allow router access*, no reopening:
   `router_refusal` is empty. The state is `no-route` and the words are
   "No network: this computer can't reach the router or the internet"
   (`spec/verdict.json` 1.11.0, `Case::NoNetwork`). The router refused alone
   is still the permission case. A firewall refusing everything in a
   permission's words is still this machine.
2. **Nothing known is never "fine".** The headline with no index
   (`unknown`) says "Measuring your connection". A result nobody measured is
   not a reassurance.
3. **The router down behind an access point is its outage**
   (`Daemon::follow_no_network`). While nothing gets out and the Wi-Fi is
   still associated, every probe records a refused send as a lost one
   (`ProbeControl::count_refusals_as_lost`). The router leg reads down, the
   outage opens, stays watched and closes on the router's first reply, as
   for a router that stops answering on the wire. Those minutes carry lost
   samples and no `blocked` entry, so they are watched and charged to the
   home network's leg, never the ISP's. With the Wi-Fi gone, or off Wi-Fi,
   a refusal stays a gap and nothing is charged.
4. **A sink says it too.** A minute whose `blocked` list names the router
   and the internet, none for a permission, is "No network on this
   machine" on every segment, with no advice to change anything.

## What it does not change

- The router refused alone, the Local Network case, is unchanged: the leg
  is unknown, never lost, and nothing past a router nobody asked is charged
  ([unwatched-time.md](unwatched-time.md), section 1).
- Off Wi-Fi the rule stays conservative. A wired machine whose router
  reboots behind a switch is charged no outage, because a pulled cable
  reads the same. Since 2026-11-15 the stretch is said as a `no-route`
  interval (below).
- With no route left but a tunnel's, the path names the tunnel as the
  machine's interface. That is the route the kernel gave, and it stays.

## Amended: a network goes away one probe at a time (2026-09-28)

`[R]` A laptop on a phone hotspot that dropped and came back several times
after a wake: the router probe was refused at once, and the internet
instruments reached their own refusals over the next 14 s, each when it
next tried. For those seconds "every probe refused at once" was false and
the panel said a firewall blocked the router.

1. **Something past the router answering is the evidence**
   (`Daemon::router_refusal`, `Series::replied_after`). A router refusal in
   an unreachable's words is this machine's only when an internet or edge
   instrument has had a reply to a probe sent after the refusal began, as
   macOS's denial leaves the internet answering. Nothing past the router
   answering is a network that went away: no permission notice, no
   firewall advice, no notification. A refusal in a permission's words
   (EACCES, EPERM, WSAEACCES) is this machine's whatever answered.
2. **Nothing is scored while the router probe is refused, whoever refuses
   it** (`router_blocked`). Without it, a score from the half minute before
   the drop would have stood.
3. **A sink decides by the minute**: the router refused as unreachable with
   no internet or edge reply in the newest minute is "No network on this
   machine".

## Amended: no route scores nothing (2026-11-08)

`[R]` A laptop roamed, its router's outage opened, and macOS dropped the
default route with the Wi-Fi associated; the router's echoes still left and
went unanswered. The state was `no-route` beside an index of 94: with
Response empty, 0.92 × Speed 94 + 0.08 × Reliability 100. A result wrong in
direction. Now `Daemon::score_now` treats `no-route` as nothing measured,
whatever the window holds, on every surface. And with the route gone, the
Wi-Fi associated and the router's outage open, the state is `local-down`
("Your router is unreachable"), not "No network". Pinned by
`no_route_with_the_wifi_associated_publishes_no_index`.

## Amended: observed instruments take no part (2026-11-11)

`no_network()` asked for every instrument refused, and two kinds never
report a refusal: a fresh-name lookup (`dns`) and a request on a fresh
connection (`http`) record a failure as a loss. Every enrolled machine runs
both, so item 3 above had never run outside the tests `[R]`. The state now
counts only the instruments that read a leg, as the wire's `blocked` list
does. Each no-network loop test runs twice, on the bare pool and on the
instrument set a sink serves.

Not settled: the "did anything past the router answer" checks still count
an observed instrument's reply, and a VPN kill switch that refuses
everything as unreachable with the Wi-Fi up would be stored as the router's
outage; its words have not been seen on a real machine.

## Amended: a cable pulled leaves an event (2026-11-15)

Off Wi-Fi a lost network left nothing to say why the history was empty.
Now a `no-route` interval event (`Daemon::watch_no_route`, on no leg,
charged to nothing):

- **Opened off Wi-Fi only**, when the default route this run was following
  stays gone for `leg::OUTAGE_AFTER_S` (4 s), dated from the tick it was
  seen gone, never inside the wake window. On Wi-Fi the `disassociate` link
  event says it, and a router down with the Wi-Fi up stays the router's
  outage. A run that starts with no route opens nothing.
- **Closed on the first tick with a route.** At a seam it is closed at the
  last watched moment, with its end said as unknown.
- **Words:** "No network · this computer had no connection to a router".
  An older sink refuses the kind; the agent drops it and acknowledges the
  rest of the batch.
- On Linux a link held up with the carrier gone can lose the router's
  echoes for 4 s before the route goes: then the router's outage is
  withdrawn at its last sample and the `no-route` row follows it, two rows
  for one cable covering different seconds.
