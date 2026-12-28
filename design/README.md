# Design notes

Why the agent measures, scores and says what it does, on the subjects the
code cites most. Each note states the rule, its reasons and the numbers
behind it. The code and the spec point here as `design/<note>.md`; a rule
that has no note is stated where it is used.

Evidence tiers, as in the code: `[V]` verified against a primary source ·
`[R]` our own measurements or code · `[I]` inference · `[D]` a decision,
with its date.

## Measuring the path

- [`paired-legs.md`](paired-legs.md): the leg past the router from pairs.
  One echo to the router and one to the anchor sent back to back, the far
  leg taken from their per-pair differences, so the delay the Wi-Fi adds
  to both cancels; subtraction only where the paired probe cannot run.
- [`wifi-loss.md`](wifi-loss.md): loss on the Wi-Fi leg. The smaller of
  the pairs' router-lost and anchor-lost shares over the last ten minutes
  on this network, amber from 0.5 % and red from 3 %, said beside the
  index and never in it.
- [`vpn.md`](vpn.md): measured through a VPN. Tunnels detected per
  destination, the physical router always probed, a minute through a
  tunnel never charged to the ISP, the tunnel coloured against its own
  baseline.
- [`dns.md`](dns.md): name lookups. The `dns`, `dns-common` and `http`
  instruments (observed, never scored), which DNS server each minute
  asked, `dns-failing` when names fail while the legs answer, and whose
  DNS server is down.
- [`speed-check.md`](speed-check.md): the content check. Streams sized to
  about 1.5 s within per-stream caps, the upload a median of rounds timed
  on the data, a failed check kept with a named reason, and when a
  scheduled check may run.

## What is not the line's fault

- [`blocked-and-no-network.md`](blocked-and-no-network.md): a probe this
  machine refuses is never loss; everything refused as unreachable is no
  network, and with the Wi-Fi still associated it is the router's outage.
- [`sign-in-pages.md`](sign-in-pages.md): a network is a sign-in page
  when something answers the probes and two trace fetches in a row cannot
  prove the real internet did; the index and Reliability are withheld
  meanwhile.
- [`own-traffic.md`](own-traffic.md): this computer's own traffic. The
  twelve-second count, its share of the line, what each surface says
  while it is busy, and the alerts it holds.
- [`unwatched-time.md`](unwatched-time.md): time the agent did not watch
  is never charged. Every seam goes through one path on a clock that
  counts through suspend, and an open event ends at the last watched
  moment.
- [`reliability-per-network.md`](reliability-per-network.md): Reliability
  is charged against the time watched, and only on the network the machine
  is on.

## The agent and its surfaces

- [`updates.md`](updates.md): official signed builds install the sink's
  newest release on their own schedule or when asked. The sink chooses
  which signed release and when, never what code; the person at the
  machine can turn it off.
- [`local-interface.md`](local-interface.md): the local read interface
  (`stream`, `query`, `events`, `tests`, `spec/local-v1.md`). A program
  on this computer reads versioned documents instead of the agent's own
  files; a stream's mark has the agent write the file it reads faster,
  and only that file, only while it runs.
- [`modules.md`](modules.md): measurement modules and the person's
  switch. Each module's manifest (local, class, upload, consent text),
  the rule of who wins (the person's off everywhere), the stricter gate
  on uploads, `modules_said`, the command line, the panel's rows and the
  Nexthop plugin's defaults, told once; and the peak test, run only when
  pressed, within caps compiled in, never Speed, with the round trip
  under load each way from the agent's own probes, only the seconds a
  part held the line.
- [`apps.md`](apps.md): apps using the network and timing as they see it
  (`apps`, `sockets`, Linux). The kernel's table of TCP connections read
  in process, programs named from `/proc` within a deadline, rates and
  totals by program and the remainder no program accounts for, the
  reference's guards on socket timing, and nothing of it leaving the
  computer.
- [`wifi-drops.md`](wifi-drops.md): why the Wi-Fi dropped (`kicks`). The
  kernel's deauthentication and disassociation notices on Linux, who sent
  them and the 802.11 reason code, Nexthop's rule of kick, roam and drop,
  the cause on the `roam` and `disassociate` events, and never an address.
- [`bar-icon.md`](bar-icon.md): the index on a Linux bar. Its digits
  in whole pixels at every size a bar draws, in the theme's colours by
  Nexthop's rule (good in the bar's text, the amber only where it reads
  at 3:1, bad in the bar's alert colour), the mark where there is no
  index, and the person's switch back to the arc.
- [`wifi-names.md`](wifi-names.md): the Wi-Fi's names on this computer
  only. The network's name where the platform gives it without a
  permission, the person's names for access points from
  `access-points.csv`, both cleaned, on the panel, in the local interface
  and beside the Wi-Fi events, and never uploaded, reported or stored with
  an address.
- [`engine.md`](engine.md): Nexthop's engine. The agent built with a
  brand pack of its own for the Omarchy plugin to run: headless, no
  login item, tray or window, its own state folder, never the earlier
  engine's; it gives way to a running HopSense agent, asked through the
  kernel's lock table, with an exit status and a record of its own; a
  bare binary served by digest.
- [`web-check.md`](web-check.md): the agent's model built as WebAssembly
  and run in a browser, one session's evidence rules, and one look for
  every surface (`spec/look.json`).
