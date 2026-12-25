# Measured through a VPN

When the probes' routes leave through a tunnel, the minute describes the
tunnel and never the ISP's line. The agent detects a tunnel per
destination from the route's structure, keeps probing the physical
router, labels the minute `vpn`, and no sentence, figure or attribution
names the ISP for it. The index and its pillars are unchanged: a VPN that
adds 150 ms is scored for the 150 ms. Decided 2026-09-13; the router
pinned to its link 2026-10-11; a minute partly through a tunnel
2026-11-15.

The shared words and the tunnel's colour rule are `spec/vpn.json`, written
by hand like `spec/verdict.json` and drift-tested by every surface. The
code is `core/src/vpn.rs` and `platform::egress`.

## Why `[R]`

With a full tunnel the internet leg's round trips include the path to the
VPN server, the speed check's throughput is the tunnel's, and the public
address is the VPN's exit. A laptop on a home Wi-Fi with a system VPN up
read 4.4 ms to its router and 207 ms past it, and the panel said "Beyond
your ISP is slow": wrong in direction, which this project refuses to
publish. A sink naming the exit address's network as the provider made the
same mistake.

## Detection: structural, per destination

- **A destination is through a tunnel** when its route leaves by a
  tunnel-typed interface that is not the physical default route's
  (`vpn::through_tunnel`). Each internet and edge instrument's vetted
  address, the speed check's host and the router are read, once a second,
  off the loop. A split tunnel is labelled for what it carries.
- **The link type decides; names only label.** Linux reads
  `/sys/class/net/<if>/type` (`ARPHRD_NONE` 65534 for WireGuard and tun,
  `ARPHRD_PPP` 512, `ARPHRD_TUNNEL` 768); macOS `ifi_type` and
  `IFF_POINTOPOINT` from `NET_RT_IFLIST2` (utun and ipsec are `IFT_OTHER`
  point-to-point, ppp is `IFT_PPP`); Windows `GetIfEntry2`'s type
  (`IF_TYPE_PPP` 23, `IF_TYPE_PROP_VIRTUAL` 53, `IF_TYPE_TUNNEL` 131). Name
  patterns give the label (`wireguard`, `tailscale`, `tun`, `ppp`,
  `tunnel`) and stand in only where no type was read.
- **A per-destination route is required.** On one Mac the internet left by
  `ppp0` while the router was on `en0`, and the one `utun` present carried
  nothing to the internet. "Any utun is a VPN" would have been wrong twice.
- **Routes**: Linux `RTM_GETROUTE` over rtnetlink, policy rules included;
  macOS `RTM_GET` on a `PF_ROUTE` socket; Windows `GetBestRoute2`. No
  subprocess.
- **A change must hold across two readings.** It rebuilds the probes,
  withdraws the internet side's open events under their old wording,
  forgets the public address and brings the speed check forward.
- A tunnel interface that carries no probe route is not a VPN. A VPN that
  does not change the route (a per-app VPN, a relay that is not a tunnel
  interface) is not detected here.

## Which link is the line

The physical router comes from the main routing table, never from an
instrument's route, so a tunnel neither removes the router probe nor turns
the VPN peer into "the router". One function, `vpn::line_route`, fed by
each platform's main table (policy tables are never read), decided
2026-09-14:

1. The lowest-metric default with a gateway on a link that is not a tunnel
   (PPP counts as a tunnel type) is the line.
2. Otherwise let D be the lowest-metric default of any kind. If a host
   route (/32) with a gateway, not cloned by the kernel, leaves by a link
   other than D's, the lowest-metric such route's link and gateway are the
   line, and D is a VPN: a VPN that replaced the default must still reach
   its own server outside the tunnel.
3. Otherwise D's own link is the line, with its gateway if it has one.

A subnet route, a link-scope route and a /32 without a gateway never
qualify. So a PC dialling PPPoE itself, or an IPv6-only network whose
464XLAT gives IPv4 its default through a tun device, is the line, and a
PPTP or L2TP VPN over PPPoE is still told apart.

## Attribution and scoring

- **A minute through a VPN is never on-net and never charged to the ISP**;
  no tray, panel or page sentence names the ISP for it, as for a phone
  hotspot.
- **An outage through a tunnel counts against Reliability**, never against
  the ISP. The state is `tunnel-down`, one of `score::OUTAGE_STATES`, and
  the leg is `tunnel`, so no stored row calls it `wan`.
- **Speed's normal is keyed by (network, vpn)** (`Store::tests_on`,
  `score::BASELINE_DAYS`): a VPN's normal is not the line's.
- **Speed checks through a tunnel run** and are labelled "via VPN". A
  hotspot's pause is about the person's data, which a VPN does not cost; a
  VPN over a hotspot keeps the hotspot's pause.
- **An ISP edge reached through the tunnel** is withheld from the minute.

## The tunnel leg's colour

Many VPNs add 100 to 200 ms, so the router leg's fixed 15/50 ms bands
would paint every tunnel red all the time, and a red that never changes
says nothing. The tunnel is judged against itself (`vpn::tunnel_band`):

- **Baseline**: the median of the tunnel leg's per-minute p50 over the last
  24 hours of watched minutes through the same tunnel (same interface, and
  the same exit when known). **Spread**: p90 minus p50 of those minutes.
  At least 30 minutes (`TUNNEL_BASELINE_MIN_MINUTES`); below that, the mode
  colour and no judgement.
- **Excess** is the current figure minus the baseline: amber at 10 ms plus
  2·spread, red at 30 ms plus 2·spread (`TUNNEL_AMBER_EXCESS_MS`,
  `TUNNEL_RED_EXCESS_MS`, `TUNNEL_SPREAD_FACTOR` 2).
- Why not a multiple: replayed on 9,630 recorded minutes with a synthetic
  tunnel, a 1.5× or 2× multiple caught 1 of 30 real +30 ms minutes once
  150 ms of distance was added, while excess plus spread caught 30 of 30 at
  both distances, with 0.58 % amber and 0.30 % red `[R]`. The factor is to
  be argued again on real tunnel minutes.

Colour only: Responsiveness still scores the latency the tunnel adds.

## Drawing and words

The path is drawn as a node: this machine, router, **VPN**, internet, the
hop past the VPN dotted because nothing measures it apart. Legs LOCAL,
TUNNEL, EXIT. A split tunnel's node reads "partly · 2 of 5 probes". The
band line gains "· via VPN"; a tunnel outage reads "VPN down · router OK"
in the mode colour, not a verdict's. Without an ISP-edge instrument the leg
past the router is "Past router" everywhere, never "your ISP".

## Events and the wire

- **Intervals** `vpn` (leg `tunnel`) and `tether` (leg `local`) open when
  first seen, a run that starts in them included, and close when they end.
  An interval open when the machine went away closes at the last watched
  moment (`unwatched-time.md`). The detail never names the VPN or its
  server.
- **The minute row's `vpn`** (`spec/protocol-v1.md`): `iface`, `type`,
  `scope` (`full` or `partial`), `via` (the instrument keys through it),
  `probed` (how many had their route read, the "of m"), `since`. It never
  carries the VPN server's address.

## A tunnel that routes the LAN: the router pinned (2026-10-11)

A laptop on a home Wi-Fi had a subnet route for its own LAN advertised by
another machine on a tailnet, read before the main table, so the router's
address went into the tunnel while the internet left directly through that
router. The old rule (the router's address in a tunnel: no router probe)
left no Wi-Fi leg, no far leg, and a tray saying "Wi-Fi · router silent"
about a router never asked. Through the tunnel the router read 11.5 ms;
pinned to the Wi-Fi interface, 2.3 ms.

- **The router's echo is pinned to the physical interface only while the
  internet goes direct**: every scored internet instrument whose route was
  read leaves by that interface through that router, none through a
  tunnel, and at least one route was read (`vpn::router_reached_directly`).
  The internet's own packets then prove the link is open. The pin applies
  to the single probe and the pair's router half (`probe::Pin`).
- **Every case with the internet in a tunnel is unchanged** (exit node,
  full, split, kill switch): going around a tunnel the person asked for is
  not ours, and a firewall dropping the pinned echo would read as Wi-Fi
  loss, wrong in direction.
- **Per platform**: Linux `SO_BINDTODEVICE`, unprivileged since 5.7, and
  only where replies can come back: under strict reverse-path filtering
  (`rp_filter` 1) the reply is dropped, so the pin is refused
  (`icmp_unix::replies_reach`). macOS `IP_BOUND_IF`. Windows refuses a pin:
  `IcmpSendEcho2` has no interface.
- **A router not asked is "not measured"**, never silent (`verdict.json`
  1.18.0: `wifi_unprobed`, `wired_unprobed`, `degraded_unprobed`,
  `route.unprobed_notice`, fed by `live.json`'s `tray.router_unprobed`).

## A minute partly through a tunnel (2026-11-15)

The row's `vpn` was read once, at the flush, so a tunnel up for under a
minute, or the minute a tunnel went in, carried no `vpn` and was scored
under the ISP's name. Now a row carries `vpn` when a tunnel carried its
probes at any moment of its window (`Daemon::minute_vpn`): the tunnel open
at the flush, or else the one whose interval closed inside the row's
minute, in the shape it had when it closed. A seam (a gap, a wake, a clock
step) forgets it. Stored rows are not rewritten.

## Open

- A row measured wholly before a tunnel and uploaded through it soon after
  is classed by the sink from the upload's address, the tunnel's exit.
- Windows: whether a source-addressed echo passes over a tunnel's route for
  the LAN. Until checked, a Windows machine in that case says "router not
  measured".
- A policy-only IPsec VPN with no tunnel interface is not detected.
