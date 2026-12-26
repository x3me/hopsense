# Egress: every destination the agent can contact

The agent is open source so that this list can be checked against the code,
and `core/tests/egress.rs` does exactly that: any hostname, URL or IP literal
in the agent, core or updater sources that is not on this page fails the test. Update this page in
the same commit as a new destination.

| Destination | Protocol | Why | When |
|---|---|---|---|
| The default gateway (whatever address the routing table names) | ICMP echo | The Wi-Fi / local leg | Continuously, two probes a second |
| — the paired probe: the default gateway and the pool's first ICMP instrument, one echo each sent back to back | ICMP echo | The leg past the router, from the difference of each pair (`design/paired-legs.md`); no new destination, the same two addresses as above | Continuously, one pair every probe interval (two a second by default), on macOS, Linux and Windows |
| The instruments in the probe configuration | ICMP echo; TCP handshake to port 443, no payload; QUIC handshake to UDP port 443 (one Initial, `h3` offered, the connection closed on the server's first packet) | The internet leg and, when configured, the ISP-edge leg; a `quic` instrument is observed beside the leg and never folded into it (compared with ICMP and TCP, it stayed observed on 2026-09-17) | Continuously; seated instruments at full cadence, benched ones at a tenth, observed ones at full cadence |
| — default pool before enrolment: `1.1.1.1` (ICMP and TCP/443), `1.0.0.1:443`, `dns.google:443` | as above | The reference implementation's pool: the anchor over two protocols, a Cloudflare edge, and one host outside Cloudflare so a Cloudflare incident cannot silence the pool. The Cloudflare edge was `speed.cloudflare.com:443` until spec 1.3.4 (2026-09-25): that host is the content check's and holds a per-address quota, so nothing but the check reaches it | until a sink hands down a configuration |
| — after enrolment: whatever the sink's `probe_config` names | as above | The ISP chooses its edge address and may replace the pool; the agent refuses a private, loopback, link-local or multicast address under `internet` | from enrolment on |
| — the example QUIC anchors, when an operator configures them: `dns.google` (`8.8.8.8`) and `1.1.1.1`, UDP/443 | QUIC handshake, as above | The two public anchors that answer HTTP/3 on 2026-09-12 (`speed.cloudflare.com` does not); the TLS handshake presents the anchor's own name and is verified against the platform trust store, then dropped | only when the sink's `probe_config` names a `quic` instrument |
| — a far target, when an operator configures one: a host on an ordinary transit network outside the large content networks, run by the sink's operator, asked for `/far` as an `http` instrument (the row below); the first, from 2026-10-18, `eu.hopsense.net`, the operator's own server in Sofia, which answers `204`. From 2026-10-11 to 2026-10-18 it was an ICMP echo to that server's address, `91.239.13.36`, two a second, which an operator's older configuration may still name | HTTPS on a fresh TCP connection, as the `http` row below (an echo for the older configuration) | Whether the internet beyond the large content networks answers when they do, observed and never scored: a connection, because on 2026-10-17 an echo went on answering through an outage that refused connections | only when the sink's `probe_config` names one: one request a minute |
| — a `dns` instrument, when an operator configures one: a fresh random 16-hex-digit label under the configured zone (the example: `dns.hopsense.net`), looked up through the operating system's resolver | DNS via the platform (`getaddrinfo`); the agent itself contacts only the resolver the system is configured with, which walks to the zone's authoritative servers | The name-lookup time, observed and never scored (`design/dns.md`). The label is random per lookup and carries nothing about the device or the user; the answer is never connected to | only when the sink's `probe_config` names a `dns` instrument: one lookup every 5 s |
| — an `http` instrument, when an operator configures one: `GET` of the configured path on the configured host (the example: `https://one.one.one.one/cdn-cgi/trace`), at the address vetted at rebuild | HTTPS on a fresh TCP connection, a full TLS handshake (no session resumption, no keep-alive), `Connection: close`; at most 1 KB of the answer read, the body discarded, no redirects | Time to first byte, split into connect, TLS and server wait, observed and never scored (`design/dns.md`). About 4.7 KB of TLS payload per request `[R]`, so about 7 MB a day | only when the sink's `probe_config` names an `http` instrument: one request a minute |
| — a `dns-common` instrument, when an operator configures one: the resolvers the operating system is configured with (Linux `/etc/resolv.conf`, or `/run/systemd/resolve/resolv.conf` behind the systemd-resolved stub; macOS `/etc/resolv.conf`, else `scutil --dns`; Windows the DNS servers of the interface the default route uses; loopback and link-local resolvers skipped), UDP port 53, asked directly for one of ten public names in rotation: `www.google.com`, `www.youtube.com`, `www.facebook.com`, `www.instagram.com`, `www.whatsapp.com`, `www.wikipedia.org`, `www.microsoft.com`, `www.apple.com`, `www.netflix.com`, `www.cloudflare.com` (`spec/dns-common.json`, the same list on every device, never customised) | One plain DNS `A` query over UDP: recursion desired, a random 16-bit id, no EDNS, nothing about the device or the user in it; the answer read into 512 bytes and never connected to | The lookup time for a name the resolver holds warm — how DNS feels while browsing — observed and never scored (`design/dns.md`); beside the `dns` instrument's cache-miss figure it tells a slow resolver from a slow recursion | only when the sink's `probe_config` names a `dns-common` instrument: one lookup every 10 s, to one resolver at a time (the second if the first yields nothing in a whole sample) |
| — while name lookups fail (an open `dns-failing` interval, which needs a `dns` instrument): the resolvers the operating system is configured with (read as for `dns-common`, at most three) and two public resolvers, `1.1.1.1` and `8.8.8.8`, UDP port 53, each asked once for its own fresh random 16-hex-digit label under the `dns` instrument's zone (the example: `dns.hopsense.net`) | One plain DNS `A` query over UDP: recursion desired, a random 16-bit id, no EDNS, nothing about the device or the user in it; the answer read into 512 bytes, counted only when it is the zone's own documentation-range address, and never connected to; the route to each configured resolver read locally (`platform::egress`), nothing contacted for it | Which DNS server fails (`probe::dns_check`, `design/dns.md` *Which DNS server*, 2026-11-04): this machine's not answering while a public one resolves, one that answers without resolving, or none answering at all, said in the tray and the panel; the public servers are named only behind the panel's (i), and the event's detail carries none of the addresses | only while lookups fail: once when the interval opens and once a minute while it lasts, at most five queries each time |
| `speed.cloudflare.com` (`/__down?bytes=1024`) | HTTPS on a fresh connection, lookup and phases timed | The content check's first request by phase — lookup, connect, TLS, first byte — the same host and path the warm-up already fetches, so nothing new is contacted | Once per content check, before its warm-up |
| The sink (the URL carried by the enrolment code) | HTTPS: `POST /v1/enrol`, `POST /v1/ingest`, `GET /v1/version`, `POST /v1/leave` | Enrolment, signed uploads of minute rows and events, the version notice, and leaving: a signed `{"reason":"left"}` asking the sink to stop this device, sent before the device leaves locally | Enrol once; upload every minute while enrolled; version check with each upload response; leave only when the person confirms it (the CLI's `unenrol`, the tray, the panel), at most twice (one retry after a `429`) within 20 s |
| `speed.cloudflare.com` (`/__down?bytes=N` four times in parallel, `/__up` in three rounds one after another, two in parallel per round, zeros) | HTTPS | The content check. Each stream is sized to carry bytes for about `content_check.sustain_target_s` (1.5 s) at the best speed this network has shown (the higher of its newest check and its 30-day 90th percentile, so one slow reading does not shrink the next check), never below `CONTENT_STREAM_FLOOR` (0.5 MB) and never above its cap: `CONTENT_DOWN_STREAM_CAP` (8 MB) for each of the four download streams, `CONTENT_UP_STREAM_CAP` (2 MB) for each upload. The first check on a network has nothing to size against and sends the caps. So a check moves 2 to 32 MB down and 3 to 12 MB up; a slow line asks for the least. On a server-mode install (`autostart install --server`, 2026-12-11) the caps are 100 MB a download stream (`SERVER_DOWN_STREAM_CAP`), carried as requests of at most 8 MB (`CONTENT_DOWN_REQUEST_CAP`) on one kept-alive connection per stream with the next asked before the last is read, and 125 MB an upload (`SERVER_UP_STREAM_CAP`): at most 400 MB down and 750 MB up a check. The download cap also keeps each request under the endpoint's per-source-address quota, which a CGNAT subscriber meets without doing anything unusual (`design/speed-check.md`); a zero `sustain_target_s` leaves every stream at its cap. The upload figure is the median of the rounds (`design/speed-check.md`). The download is discarded, the upload is zeros; nothing about the user travels either way | Every `content_check.interval_min` from the probe config (default 60, floor 15); once 90 s after a network change; skipped on metered and tethered links, during an outage, and while the Wi-Fi link is settling |
| `speed.cloudflare.com` (`/cdn-cgi/trace`) | HTTPS | The address the internet sees, shown on the device page. One request of a few hundred bytes to a host the content check already uses, so no geolocation service and no second destination learns it | Once per content check, immediately after its timed streams |
| `speed.cloudflare.com` (`/__up` with zeros, `/__down?bytes=N` discarded) | HTTPS, one kept-alive TLS connection per stream, each request with a declared length: an upload at most 125 MB (`CAPACITY_UP_CHUNK`, about a second at a gigabit), a download at most 8 MB (`CAPACITY_DOWN_CHUNK`, the per-address quota) with the next one asked before the last is read (HTTP/1.1 pipelining, two at a time) | The `capacity` module (`core::capacity`): throughput up or down over one connection and over several at once, timed on the data only; every byte on the connections counted, TLS included, against the run's allowance; on Linux the first upload connection's round trip and retransmissions are read from the kernel, nothing is sent for them. The same engine is the peak test (`core::peak`, `peak@1`, 2026-12-25): the line's speed at its peak, one download part and then one upload part on four connections each, about 10 s each, never Speed's | the `capacity` module: server-mode installs only, when the sink switches it on, on its schedule or once for a run the sink asks for now (a one-shot with an expiry, `capacity@3`, never repeated); at most 1000 MB a run and 10 GB a day as the sink sets them (`capacity@2`; 0.1.87, `capacity@1`, at most 100 MB and 1 GB). The peak test: only when a person presses for it (the panel's *Run a peak test*, `hopsense-agent peak`) with the module on, never scheduled; at most 400 MB down and 200 MB up a press, three presses an hour and 1.5 GB a day, compiled in (no sink can widen them); never on a metered link or a phone's hotspot |
| The `trace` module's targets: the pool's Cloudflare anchor (its first seated ICMP instrument, `1.1.1.1` in the served configurations) and its Google target (`dns.google`, at the address it was vetted to), each only when the pool already probes it; and the routers on the way to them, which answer | ICMP echo on the same unprivileged datagram socket the instruments use, with the **time-to-live set from 1 upward, at most 30**, three echoes a hop of 24 bytes each (a 16-byte payload: a random token, a word that keeps every echo's checksum the same, a pattern); a router answers with ICMP *time exceeded*, read from the socket's error queue (`IP_RECVERR`); nothing is sent to a router itself | The path to each target, hop by hop (`core::pathtrace`, `trace@1`): no destination, protocol or port the instruments do not already use, and the routers that answer are the ones every echo to the target crosses anyway. About 2 to 3 KB on the wire per target a trace on a ten-hop path, both ways | the `trace` module: Linux server-mode installs only, when the sink switches it on; every `every_min` minutes (5 to 360; 10 in the runbook), each trace ending at the destination, at a router that cannot forward it, or after eight silent hops |
| The enrolled sink, `GET /updates/<brand>/darwin/<arch>/latest.json` and `GET /updates/assets/<sha256>` | HTTPS, no redirects | Signed macOS updates, checked and installed by the separate updater helper | On the menu's **Check for updates** or **Update and restart**, or when the sink's ingest answer says `install` (the owner's or operator's *Update now*, or an `auto` policy after this machine's own delay) and the person has not turned updates off |
| The enrolled sink, `GET /updates/<brand>/linux/<arch>/latest.json` and `GET /updates/assets/<sha256>` | HTTPS, no redirects, the asset only from the sink's own address | Signed Linux updates, checked and installed by the agent itself: an official build run by its systemd user unit (`design/updates.md`, "Linux installs itself") | On the menu's **Check for updates** or **Update and restart**, or when the sink's ingest answer says `install` (the owner's or operator's *Update now*, or an `auto` policy after this machine's own delay) and the person has not turned updates off |
| The brand's update origin, the brand pack's `updates` (`brand/hopsense.toml`: `https://hopsense.net`): `GET /updates/<brand>/linux/<arch>/latest.json`, `GET /updates/<brand>/darwin/<arch>/latest.json` and `GET /updates/assets/<sha256>` | HTTPS, no redirects, the asset only from the origin's own address; the agent's own client (`HttpFeed`, `Client::update_manifest`), and on macOS the same updater helper, told the origin by the agent | Signed updates for an agent with **no account** (never enrolled, or after leaving), the sinks' own paths with the same checks: a minisign signature by the compiled-in release key, strictly newer, on macOS the same Apple team and Gatekeeper (`design/updates.md`, "An agent with no account", 2026-12-24). Windows installs nothing and reads only the version of the Linux x86_64 manifest, never its archive, to say an update exists and open the brand website's `/download` page. A request carries the brand, the platform and the architecture in its path and the running version in its User-Agent, as every request to a sink does; no identifier, no measurement, nothing else. A manifest is a few hundred bytes; an archive (7 to 11 MB) moves only to be installed | Only with no account, never once enrolled: at start, then every six hours plus this install's own offset of up to an hour (from a random seed kept in the store and never sent), and on the menu's **Check for updates** or `hopsense-agent update`; the archive when a newer release is installed on the agent's own schedule (`auto`: 0 to 6 hours after it is first seen, never during a content check, after ten awake minutes). Nothing at all after `hopsense-agent updates off`, except a check the person asks for; nothing for a brand pack without `updates` |
| The sink, `GET /healthz` | HTTPS | `hopsense-agent doctor` reports whether the sink answers | On demand only |
| The OS resolver, for hostnames above | DNS via the platform | Resolving instrument and sink names; a `dns` instrument's zone is never resolved at rebuild, only its fresh labels, per sample. A `dns-common` instrument does not go through the platform's resolver call at all: it reads which resolvers the system is configured with (the files and calls in its row above; nothing is contacted to find out) and asks them itself | when a probe is (re)built, and per sample for a `dns` instrument |

Nothing else. In particular:

- **Panel measurement views are local.** They read `live.json`,
  `recent.json` and `history.db`; Open dashboard hands the existing URL to the browser. The
  separate support editor collects locally and sends only after explicit
  review and consent through the core client to the assigned sink. No
  webview fetch, external crash vendor or additional destination is added.
  `POST /support/v1/reports` uses signed JSON, no redirects and a 15-second
  deadline. Offline Save never contacts the sink. See `spec/support-v1.md`.
  "Leave this service" in the panel contacts nothing either: it writes a
  request file in the state directory, and the agent sends `POST /v1/leave`.
- No inbound connection is ever accepted: the agent never binds a listening
  socket, on any platform.
- **`hopsense-agent mcp` contacts nothing.** It answers the AI assistant
  that started it over that program's own standard input and output, never
  a socket, and reads `live.json`, `recent.json` and `history.db`. It
  writes one file in the state directory, for one tool: `run_speed_check`
  leaves the panel's own speed-check request (`panel-request.json`) for the
  running agent, whose content check contacts only the destinations above. Its
  answers go only to the program that started it; an assistant then passes
  them to wherever its model runs, which is the person's choice of
  assistant. A public address in them is masked to its first two parts.
- **A sink's probe configuration cannot widen this page.** A `tcp` or `quic`
  instrument on any port but 443 is refused, and no instrument may point at
  an address this machine reaches directly on its own network (a route with
  no next hop through an interface that is not a tunnel, read from the
  routing table at every rebuild, so on every change of network): a private
  edge target is for an ISP's network beyond the router, never for the
  subscriber's neighbours. An internet instrument may not be private at all.
  Security review S12; `wire.rs`, `ProbeConfig::validate` and `vet_on`.
- Windows remains notify/download-only: its tray opens the sink's
  `download_url` in the browser, and with no account the brand website's
  `/download` page when it is on the update origin. Signed macOS bundles
  carry a separate helper that verifies Tauri/minisign and Apple
  signatures, and the Linux agent installs itself after verifying the
  Tauri/minisign signature; both use the enrolled HTTPS sink, and with no
  account the brand's HTTPS update origin (2026-12-24), at the times in
  their rows above. That origin is the one public update feed; an enrolled
  agent never asks it. No polling helper, extra device identity, or
  listening socket is introduced. macOS Gatekeeper may perform its normal
  OS trust checks. See `design/updates.md`.
- The browser is handed a sink-supplied address (the dashboard, a download)
  only when `core/src/weburl.rs` allows it: `https` on the enrolled sink's own
  origin, plain `http` only from a development `http` sink on its own origin,
  and never a local file, another scheme or protocol handler, or an address
  with credentials. The check runs where the sink's answer is stored and
  again at the click, in the tray and in the panel.
- The panel's Settings link to the brand's own website, the brand pack's
  `website` (`brand/hopsense.toml`: hopsense.net), and only to the pages in
  `core/src/weburl.rs`'s `BRAND_PAGES` (its home page, how to connect an AI
  assistant, `/start`, where an account is made, and `/download`, which
  the tray of a build with no account that cannot install opens for an
  update), on a click, in the browser. The Windows installer's "No account? Get one free" opens the same
  `/start` (`BrandStartUrl`, 2026-10-24). The agent and the panel never
  fetch it; a brand pack without a website shows no links (2026-10-08).
- The panel's Connect (2026-10-24) is an enrolment with the sink the pasted
  link or the typed server names, made by the agent (`connect-request.json`)
  exactly as `hopsense-agent enrol`
  makes it; the panel itself sends nothing.
- Connect's "Sign in to connect" (2026-10-24) goes only to one of the brand
  pack's `home_services` (`brand/hopsense.toml`: in.hopsense.net and
  eu.hopsense.net), the one the person picks. The agent asks it
  `POST /v1/pair` with a secret drawn for that sign-in, at most once every
  3 seconds for at most 15 minutes, and stops at once when Cancel is
  pressed; when a home has taken the computer in, it enrols there with the
  home's code as above. The panel opens that service's `/home/pair` page in
  the browser, and nothing else. The page's address carries the secret's
  hash and this computer's own name in its fragment, which a browser never
  sends; the name reaches the service only as the label the home's owner
  confirms on that page.
- No hostname, SSID or BSSID from the user's network is sent anywhere; the
  sink receives a salted fingerprint of the network, the gateway's kind, and
  two labels: the gateway's own address (the subscriber's equipment, which a
  support desk reads out loud) and the address the internet sees, from the
  trace fetch above. Nothing else on the network is named or enumerated.
- The address the internet sees is reported as a label only. The sink already
  learns it the way any HTTPS server does, and that observed address — never
  the client's claim — is what decides on-net tagging and tenant scoping.
- Whether a connection is metered is read from the operating system
  (Windows: `Windows.Networking.Connectivity`'s connection cost; macOS:
  Network.framework's path monitor, expensive or constrained; Linux:
  NetworkManager's metered state, asked over the machine's own system bus;
  every platform: the gateway's address against the phone-tethering
  ranges). Nothing is contacted to find out.
- Whether a probe's route leaves through a VPN tunnel is read from the
  operating system's routing table, per destination, with nothing sent:
  Linux `RTM_GETROUTE` over rtnetlink and `/sys/class/net/<if>/type`; macOS
  `RTM_GET` on a routing socket and the `NET_RT_IFLIST2` sysctl (and, for
  the physical default route under a system VPN, `netstat -rn -f inet`);
  Windows `GetBestRoute2`, `GetIfEntry2` and `GetIpForwardTable2`. The VPN
  server's address is never read by the agent; the panel on macOS shows the
  one `scutil --nwi` names, locally and nowhere else
  (`design/vpn.md`).

Addresses that appear in the sources but are not destinations: the
documentation ranges of RFC 5737 (`192.0.2.0/24`, `198.51.100.0/24`,
`203.0.113.0/24`) and `localhost` in tests and examples; the private ranges of
RFC 1918 and the tethering ranges in `fingerprint.rs`, which classify the
gateway and are never probed beyond it; `0.0.0.0` and `255.255.255.255` in the
LAN-address rule; the XML namespace `schemas.microsoft.com` in the Task
Scheduler task the agent registers and the DTD identifier `www.apple.com` in
the LaunchAgent plist, both identifiers the platform reads as strings and
never fetches; and `io.hopsense.<slug>`, the LaunchAgent's label, written out per brand in
the tests as `io.hopsense.hopsense` and `io.hopsense.acme` (a made-up second brand).

The macOS application bundle adds a few more names that read like hosts and
are not: `HopSense.app` (and `Acme.app`, the tests' made-up second brand) and `previous.app` (directories), `public.app-category.utilities` (an
Apple category identifier), and the icon file names an `.iconset` must use,
`icon_16x16@2x.png` and its siblings, whose `@2x` suffix the scanner reads as
an address. None of them is fetched, resolved or connected to; they are
strings macOS reads from disk.

*Allow router access…* (macOS, 2026-09-18) opens the System Settings pane
`x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork`.
Its scheme and pane identifier read like hosts to the scanner:
`x-apple.systempreferences` and `com.apple.preference.security`. It is a URL
handled on the machine by System Settings; nothing is resolved or connected
to.

The Linux install (`autostart install`, since 2026-09-12) adds systemd and
desktop names of the same kind: `graphical-session.target` and the unit
`<slug>-agent.service` (`hopsense-agent.service`, `acme-agent.service`,
and the bare `agent.service` the scanner reads out of the format string),
the desktop entry `<slug>.desktop` and the icon file `<slug>.png`, written
out per brand in the tests as `acme.desktop` and `acme.png`. A server
install (`autostart install --server`, 2026-12-09) adds `default.target`,
the target its unit is wanted by, and the folders of the links `systemctl
--user enable` makes, `default.target.wants` and
`graphical-session.target.wants`. They are file names under the user's XDG
directories and systemd unit and target names; nothing is resolved or
connected to. Desktop notifications (2026-09-18) go
to `org.freedesktop.Notifications` on the user's own session bus, a D-Bus
service name the scanner reads as a host; nothing leaves the machine. On
Linux (2026-10-08) the tray and the panel hand the dashboard or download
address to the desktop portal's `OpenURI` on the same session bus, or to
`systemd-run --user`, so that the person's browser starts outside the
agent's unit; the browser is what connects to the sink, as it always was,
and the agent and the panel send nothing. On
Windows (2026-10-04) a toast's icon is the file `notification-icon.png` in
the agent's state directory, registered under the user's registry with the
app's ID `io.hopsense.<slug>`; Windows draws it, and nothing leaves the
machine. The self-installer (2026-09-18) keeps
each replaced binary beside the new one as `<name>.previous`, written out in
its tests as `hopsense-agent.previous`: a file name.

Once a minute on Linux (2026-12-15) the agent asks NetworkManager, over the
system bus, whether the link is metered and which access points its last
scans saw. The names it asks by read like hosts to the scanner:
`org.freedesktop.NetworkManager`, its `Device.Wireless` and `AccessPoint`
interfaces (`org.freedesktop.NetworkManager.Device.Wireless`,
`org.freedesktop.NetworkManager.AccessPoint`) and
`org.freedesktop.DBus.Properties`. It asks for no scan, starts nothing, and
nothing leaves the machine.

On Hyprland (2026-10-08) the panel asks the compositor, on its own
control socket in the user's runtime directory, where the pointer and the
displays are and to move the panel's window under the bar the tray icon was
clicked on (`panel/src/hyprland.rs`). Local IPC to the session's
compositor; nothing leaves the machine.

The panel's Settings show the app's mark (2026-10-08), the image
`mark.png` bundled into the panel's own page: a file name, never fetched.

The model's JSON entry point (`model/src/json.rs`, 2026-10-02), the one the
WebAssembly build exports, names each function as its golden-vector file
does, and some of those names read like hosts to the scanner:
`series.stats`, `bench.penalty`, `score.responsiveness`,
`score.reliability`, `score.speed`, `score.index`, `score.band`,
`score.pressure`, `daemon.bufferbloat`, the web check's `check.plan`,
`check.failure` and `check.session`, and the entry point's own
`spec.version`; its tests also ask for `score.nope`, a function that does
not exist. They are keys in a table of functions; nothing is resolved or
connected to. The hosts the web check's page contacts (`spec/check.json`)
are the agent's own, declared above: the pool's `1.1.1.1`, `1.0.0.1` and
`dns.google`, the `http` instrument's `one.one.one.one`, and the content
check's `speed.cloudflare.com`. The model itself contacts nothing.

The capacity module's daily allowance (`agent/src/modules/budget.rs`,
2026-12-09) is kept in the history's `meta` table under the key
`modules.capacity.budget`, and the one-shots it has run
(`agent/src/modules/runner.rs`, 2026-12-25) under
`modules.capacity.once`, which read like hosts to the scanner: rows'
names in a local database, never resolved or connected to.
