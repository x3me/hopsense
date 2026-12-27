# HopSense agent ↔ sink protocol, version 1

Status: v1, 2026-09-08. Every agent and every sink implements this document;
`protocol_version` is carried in every body so a sink can serve older agents
after an upgrade. Changes that break a v1 agent go to `/v2/`; additive fields
are allowed within v1 and must be ignored by readers that do not know them.

## Principles

1. **The agent only ever opens outbound HTTPS connections.** It never binds a
   listening socket: a Windows standard user who is shown the firewall prompt
   gets a permanent block rule whatever they click, and a probe that cannot be
   reached is also a probe that cannot be attacked. Anything the sink wants to
   tell the agent rides on the response to a request the agent made.
2. **A probe reports to exactly one sink**, whose URL it learned from the
   enrolment code. There is no relay and no discovery.
3. **Identity is a keypair on the device**, minted at first start, never a
   bearer token or a password. Every request after enrolment is signed. The
   sink can revoke a device; the device can only stop.
4. **Idempotent uploads.** A minute row is keyed by `(device_id, ts)` and an
   event by `(device_id, kind, ts)`; re-sending is harmless, so the offline
   queue can be replayed without bookkeeping and replay attacks buy nothing.
5. **The wire is readable.** JSON over HTTPS, gzip for the batch body. Anyone
   can read what leaves their machine with a proxy and the source.

## Transport

- HTTPS, TLS 1.2 or later, HTTP/1.1. The agent validates the sink's
  certificate against the platform trust store; no pinning in v1.
- `User-Agent: hopsense-agent/<version> (<os>; <arch>)`.
- Bodies are UTF-8 JSON. The ingest body is newline-delimited JSON
  (`application/x-ndjson`) compressed with gzip (`Content-Encoding: gzip`).
- Time is Unix seconds, integer unless stated. The agent's clock is what it
  is; the sink records `received_at` beside every row and rejects requests
  whose `X-Timestamp` is more than 300 s from its own clock.

## Signing

Every request except the very first enrolment is signed with the device's
Ed25519 private key; enrolment is signed with the key being enrolled, which
proves possession. Three headers:

```
X-Device-Id: <device_id>           (absent on /v1/enrol)
X-Timestamp: <unix seconds>
X-Signature: ed25519:<base64 of the 64-byte signature>
```

The signed message is the UTF-8 bytes of

```
hopsense-v1\n
<METHOD>\n
<PATH including query string>\n
<X-Timestamp>\n
<lowercase hex SHA-256 of the request body exactly as sent, i.e. after gzip>
```

with `\n` a single line feed and no trailing newline. A request with a
missing, malformed or wrong signature is answered `401 {"error":
"signature_invalid"}` and the agent must not retry it unchanged.

Public keys travel as `ed25519:<base64 of the 32 raw bytes>`.

## `POST /v1/enrol`

Body:

```json
{
  "protocol_version": 1,
  "code": "H7K2-9QWD",
  "public_key": "ed25519:…",
  "platform": {"os": "windows", "os_version": "10.0.26100", "arch": "x86_64"},
  "agent_version": "0.1.0",
  "spec_version": "1.0.0"
}
```

The code is single-use, bound to a tenant and a `subscriber_ref` the ISP
minted, and expires ten minutes after it was issued. Codes are 8 characters
from `ACDEFHJKLMNPQRTUWXY23456789` shown as two groups of four; the agent
strips hyphens and spaces and upper-cases before sending. The alphabet
holds no two characters that can be misread for each other (2026-09-09):
0/O and 1/I were already out, and S, Z, B, G and V went too, so a
misreading is a malformed code the agent can name rather than a different
well-formed code the sink can only call unknown.

Response `200`:

```json
{
  "protocol_version": 1,
  "device_id": "d_01J9…",
  "tenant": {"name": "Example ISP", "badge": "Enrolled with Example ISP"},
  "dashboard_url": "https://sink.example/d/8f3c…",
  "probe_config": { … see below … },
  "upload": {"interval_s": 60, "max_lines": 2000, "max_body_bytes": 1048576},
  "spec_version": "1.0.0"
}
```

`device_id` is opaque, sink-assigned, stable for the life of the enrolment.
`dashboard_url` carries an unguessable per-device token; the tray's "Open
dashboard" opens it in the browser. It lives until the sink replaces it (see
"A replaced dashboard link" under `POST /v1/ingest`). `upload` must sit
inside the agent's own bounds, whatever the sink would like (security review S13): `interval_s`
10–3600, `max_lines` 1–10000, `max_body_bytes` 65536 (one longest line and
its newline) to 8388608. An answer outside them is malformed, as one with an
invalid `probe_config` is, and nothing of it is stored; limits already on
disk outside them are not used, and the agent keeps the last good ones or
the defaults. A sink configured past them refuses to start. Errors: `400 invalid_request`,
`404 code_invalid` (unknown, expired or already used — deliberately one
answer), `409 key_enrolled` (this public key already has a device; the agent
should keep its existing `device_id`).

Since 2026-12-09 a retried enrolment adopts its own device: a code already
used, sent again by the machine it enrolled (the device that code created
holds the public key this request is signed with, so the caller holds that
key), is answered `409 key_enrolled` with that device's `device_id`, as for
any key already enrolled, and the agent keeps it. A machine whose answer
was lost after the sink had enrolled it (a sink fault after the code was
burned, a dropped connection) therefore enrols on its own code rather than
being told from then on that the code is invalid. The same used code with
any other key is still `404 code_invalid`, and a retry is not counted as a
wrong code.

## The enrolment link

What a person receives is `https://<sink>/e/<CODE>`, the code in its
grouped form, e.g. `https://sink.example/e/H7K2-9QWD`. It carries the sink
URL, so an on-premise tenant's subscribers never type an address:

- `GET /e/<CODE>` renders a page (no JavaScript) that shows the code large
  and the install steps for the platform the browser reports. It does not
  use or burn the code; only `POST /v1/enrol` does. A code of the wrong
  shape is a plain `404` page.
- The agent accepts either the link or the bare code. The link yields both
  the sink URL and the code; a bare code is accepted only when the build's
  brand pack carries a default sink URL.
- `sinkctl mint-code` prints both forms; the CSV from `mint-codes` carries
  the link beside the code.

## Probe configuration

Delivered at enrolment and again on any ingest response when the sink's copy
is newer than the `probe_config_version` the agent reported. The agent applies
it at the next probe rebuild and persists it. Nothing in the agent hard-codes
a tenant's targets.

A sink serves each agent only the instrument kinds that agent version parses,
under the tenant's one version number. An agent from 0.1.19 therefore reports
`probe_config_version` 0 while the configuration it keeps was served to a
different agent version (after an upgrade), and applies the configuration the
sink then sends even when its version equals the one it keeps, once, rebuilding
only when the content differs. A sink needs no change for this: 0 is below
every stored version.

```json
{
  "version": 3,
  "probe_interval_ms": 500,
  "gateway": {"icmp": true},
  "edge": [
    {"key": "icmp-edge", "kind": "icmp", "target": "203.0.113.10"}
  ],
  "internet": [
    {"key": "icmp-anchor", "kind": "icmp", "target": "1.1.1.1"},
    {"key": "tcp-anchor",  "kind": "tcp",  "target": "1.1.1.1", "port": 443},
    {"key": "tcp-cf",      "kind": "tcp",  "target": "1.0.0.1", "port": 443},
    {"key": "tcp-google",  "kind": "tcp",  "target": "dns.google", "port": 443}
  ],
  "content_check": {"enabled": true, "interval_min": 60, "engine": "cloudflare"},
  "upload_interval_s": 60
}
```

- `gateway`: the local leg, always ICMP to the default gateway found from the
  routing table. Cannot be disabled; the sink may only set `probe_interval_ms`
  (200–2000).
- `edge`: the ISP-edge leg, zero or more instruments inside the ISP's own
  network. Empty means the leg is not measured and every derived figure that
  needs it is withheld, never substituted.
- `internet`: the instrument pool for the internet leg. The first two start
  seated; the bench (`spec/behavior-spec.json`, section `bench`) re-ranks
  them. Kinds are `icmp`, `tcp` (a handshake to `port`, no payload),
  since 2026-09-12 `quic` (one QUIC handshake to `port`), since
  2026-09-13 `dns` and `http`, and since 2026-09-20 `dns-common` (all
  three below). The QUIC
  handshake presents `sni`, or the target when `sni` is absent, and its
  reading is the round trip to the server's first packet. An instrument with `"observed": true` runs at full cadence
  beside the pool, never takes a seat, and reports into the minute's
  `observed` map instead of the internet leg; a `quic` instrument must be
  observed (compared with ICMP and TCP, it stayed observed on
  2026-09-17), and an edge instrument can never be. At least two internet
  instruments must be able to take a seat. The probe-rate cap counts a
  `quic` instrument at one handshake a second, like `tcp`. A sink serves
  each kind only to agents that can parse it: `quic` to agents from
  0.1.13, under the tenant's unchanged `version`, so an older agent
  acknowledges what it was served and is not sent it again on every
  upload. An agent from 0.1.13 skips an entry whose `kind` it does not
  know, with a log line, and keeps the rest; agents before it fail the
  whole response on one, which is why the sink withholds it.
- Since 2026-09-13 two more kinds, both observed only
  (`design/dns.md`), both served to agents from 0.1.15:
  `dns`, whose `target` is a zone (a hostname of at least two labels, no
  `port`, `sni` or `path`); each sample looks up a fresh random 16-hex-digit
  label under it through the system resolver, one every 5 s, and its reading
  is the lookup's duration; an answer outside the documentation ranges
  (192.0.2.0/24, 2001:db8::/32) the zone's wildcard is published with, a
  failure or no answer in 4 s is a loss. And `http`, whose `target` is the
  host name its certificate is for and `path` the request path (required,
  starting with `/`, at most 256 characters, no whitespace or control
  characters); each sample is one `GET` on a fresh TCP connection and a
  full TLS handshake (no keep-alive, no session resumption) to the address
  vetted at rebuild, one a minute, and its reading is the time from the
  connect's start to the first response byte; a connect, TLS or response
  failure, no response in time, or a status outside 200–299 is a loss.
  The probe-rate cap counts `dns` at 0.2 a second and `http` at 1/60.
  A `dns` target is never resolved at rebuild and has no address to vet.
- Since 2026-09-20 a third observed-only kind, served to agents from
  0.1.26 (`design/dns.md`): `dns-common`, which
  takes no `target`, `port`, `sni` or `path` — only `key`, `kind` and
  `observed: true` — because its targets are the resolvers the operating
  system is configured with, read on the device (Linux `/etc/resolv.conf`,
  or the upstreams behind the systemd-resolved stub; macOS
  `/etc/resolv.conf`, else `scutil --dns`; Windows the DNS servers of the
  interface the default route uses), loopback and link-local ones skipped.
  Each sample is one plain UDP `A` query, recursion desired, a random id,
  no EDNS, sent directly to the first configured resolver on port 53 (the
  second, if the first yields nothing in a whole sample and a second
  exists, for at most an hour on the agent's suspend-inclusive clock
  before the first is asked again, since 2026-12-10), for one of the ten
  public names in `spec/dns-common.json`, the
  same list for every device, in rotation, one every 10 s; its reading is
  the query's round trip, so a name the resolver holds warm times the
  resolver rather than its recursion, which is what `dns` times. A loss:
  no datagram in 2 s, an id or question that does not match, an `RCODE`
  other than 0, no answer record, or no resolver configured at all, which
  a page reads as no resolver reached and never as a fast answer. No retry
  of our own. The agent sends nothing about the device in the query, and
  reports into `observed` by key with the same statistic as `dns`. The
  probe-rate cap counts it at 0.1 a second.
- `dns_server` (optional, additive, since 2026-12-10,
  `design/dns.md`): what the minute row may say of the
  DNS server the `dns` and `dns-common` instruments asked. `"whose"`: whose
  server it was and whether it changed within the minute; `"address"`:
  those and the server's address. A sink serves `address` to an ISP
  tenant's machines and `whose` to a hosted home's, whatever its stored
  configuration says, and never stores one there (a sink refuses one).
  Absent, the agent says nothing of the server: a sink from before this
  refuses a word in `observed` as `schema`. An agent reads a word it does
  not know, or a value that is not a word, as absent and keeps the rest of
  the configuration, and a configuration that differs from its own only in
  `version`, `modules` and `dns_server` is taken without rebuilding a
  probe.
- Targets are IP literals where the operator can give one; hostnames are
  allowed and resolved by the agent at probe rebuild.
- The agent rejects a config that names a private, loopback, link-local or
  multicast address under `internet` (the bench must not be pointed at the
  LAN) and keeps the previous config.

### The `modules` section

`modules` (optional, additive, since 2026-12-09) switches
measurement modules on for one machine: measurements beyond the always-on
probes, built into the agent and off unless a sink serves a section for
them. They never touch the index, its pillars, Speed or the per-app
verdicts. The section is absent when no module is on, and never sent empty.
One key per module: `capacity`, since 2026-12-13 `trace`, and since
2026-12-25 `kicks` and `peak`:

```json
"modules": {
  "capacity": {"enabled": true, "every_min": 60, "window": "02:00-06:00",
               "direction": ["up", "down"], "streams": [1, 4], "seconds": 10,
               "run_mb": 100, "daily_mb": 1000, "targets": ["cloudflare"]},
  "trace":    {"enabled": true, "every_min": 10, "targets": ["cloudflare", "google"]},
  "kicks":    {"enabled": true},
  "peak":     {"enabled": true}
}
```

- `peak` (`peak@1`, 2026-12-25, `design/modules.md`) is the peak test: the
  line's speed at its peak, a download part and then an upload part on
  four connections, about 10 s each, with the `capacity` engine to
  `speed.cloudflare.com`. It runs only when the person at the machine
  presses for it, with the test on by their own choice, and never on a
  schedule; its caps are compiled into the agent (at most 400 MB down and
  200 MB up a press, three presses an hour and 1.5 GB a day) and no
  section widens them. The section is the sink asking for the results: with
  `enabled` true, and the person having turned the test on themselves, each
  part is sent as a `module` record of kind `peak` (*Module* below). It
  has no other field; `enabled` is required.

- `kicks` (`kicks@1`, 2026-12-25, `design/wifi-drops.md`) is who ended a
  Wi-Fi association and the 802.11 reason code, read on Linux from the
  kernel's notices to this computer. It runs on every Linux install by
  its own default, unless the person turned it off, and keeps the cause
  on the computer. The section is the sink asking for it: with `enabled`
  true the `roam` and `disassociate` events carry their `cause` (*Event*
  below), on a person's computer too, since it reads nothing private and
  moves nothing. It has no other field; `enabled` is required.

- `trace` (`trace@1`) follows the path to each of `targets` hop by hop,
  every `every_min` minutes: ICMP echoes with a rising time-to-live (1 to
  30, three a hop, a second's wait a hop at most) to the address the
  pool already probes the target at, `cloudflare` the pool's first seated
  ICMP instrument on Cloudflare's network (the anchor) and `google` its
  first instrument on Google's; a target the pool does not probe is not
  traced. A trace ends at the destination's reply, at a router that
  answers *unreachable*, or after eight unanswered hops in a row. A trace
  is kept, and sent as a `module` record, only when its path differs from
  the last one kept for that target on the same network to the same
  address, or six hours after it, or when it is the first; any other is
  dropped. A path that differs is traced again 30 seconds later and kept
  only if that trace differs too, so one odd trace is never a change.
  All three fields are required: `every_min` 5 to 360,
  `targets` one or both of `cloudflare` and `google`, each once. Like
  `capacity`, a section with `enabled` false is held to the same bounds,
  and a section outside them makes the agent refuse the whole
  configuration. It runs on Linux server-mode installs only.

- `capacity` runs timed TCP transfers to a named target. A run is every
  `direction` in the order given, each at every `streams` count in the
  order given (`[1, 4]`: one connection, then four at once), each such
  part at most `seconds` long; one run every `every_min` minutes, only
  inside `window` when one is given (`"HH:MM-HH:MM"` in the device's
  local time, which may wrap midnight; absent: any time of day; a device
  with no local time to read it by runs none). `run_mb` bounds the whole run: it is split
  equally across the parts (or what is left of the day, if less), a
  part's share equally across its connections, and a part ends at
  `seconds` or when its share is sent, whichever comes first; `daily_mb`
  bounds the bytes the module moves in a day, counted on the wire in both
  directions and reset at the device's local midnight. Each part's share is
  charged before the part starts and settled to the bytes it moved when it
  ends, so a restart in the middle of a part cannot spend past the day's
  bound. A share is a bound on the wire (since 2026-12-10): every byte on
  the part's connections counts, TLS handshake and framing and HTTP heads
  included, a request is made only while the most it could bring still
  fits, and a download cut off is charged what it could still bring, so a
  part never settles above its share and a day never ends past `daily_mb`.
- Every field but `window` is required. The agent's bounds, which a sink
  cannot widen: `every_min` at least 15; `seconds` 2 to 30; `streams` one
  or two different counts, each 1 to 8; `run_mb` 1 to 1000; `daily_mb` 1
  to 10000 (`capacity@2`; agents that run only `capacity@1`, to 0.1.87,
  hold `run_mb` to 100 and `daily_mb` to 1000, and a sink serves them the
  section clamped to those); `targets` not empty and only `cloudflare`; `direction` not empty,
  each of `up` and `down` at most once and nothing else; a `window` of two
  times `HH:MM` (hours 00–23, minutes 00–59) joined by `-`, which does not
  start where it ends. A section with `enabled` false is held to the same
  bounds. Integers are the agent's widths (a negative or a fraction does
  not parse).
- `once` (optional, `capacity@3`, since 2026-12-25) is one run now, which
  an operator asked for (*Run a test now*), beside the schedule:
  `"once": {"id": "7f3a9c2e5b1d4068", "until": 1767001800}`. `id` is a
  short token, 1 to 32 of `A-Z`, `a-z`, `0-9`, `_` and `-`; `until` is
  Unix seconds, which a sink sets no more than an hour after its own clock
  (half an hour, when it closes a request no run has met). Both are
  required, and a `once` of any other shape makes the agent refuse the
  whole configuration; one past its time is a valid section. The agent
  runs one capacity run for it as soon as the guards below allow, at any
  hour (the `window` holds only the schedule), only while its own clock is
  before `until` and no more than an hour before it, and never again under
  the same `id`, whether or not it reaches its sink in between: it keeps
  the ids it has run or given up, the sixteen latest by `until`, in its
  store, and runs one only once its id is kept. A guard that skips a
  scheduled run for its interval (a metered link, the day's allowance
  spent or not readable, an allowance or an id that cannot be written)
  gives the one-shot up for good. Past `until` it is ignored, whether or
  not the sink was reached since. Its run counts as the schedule's last,
  so the next scheduled run is `every_min` after it; the schedule is
  otherwise unchanged, and the one-shot is never a schedule. Each part of
  its run carries the `id` (*Module* below, `once`). A sink never stores
  a `once`, and serves one only to an agent that names `capacity@3`.
- Targets are names compiled into the agent and declared in `EGRESS.md`,
  never an address or a URL a sink hands down: `cloudflare` is the content
  check's host (`__up` and `__down`), on kept-alive connections.
- A module key the agent does not know is ignored, so an agent one release
  behind its sink still takes the rest. A section of a module it knows
  that breaks any rule above makes the agent refuse the **whole**
  configuration and keep the previous one, as an out-of-bounds instrument
  does; a sink therefore validates a section with exactly these bounds
  before it stores one, and refuses a module or field it does not know.
- Where it runs is the machine's own decision, never the sink's: the agent
  runs `capacity` only in server mode (a Linux install started by its
  server unit, `autostart install --server`), and a section served to any
  other install is inert. The person at the machine may turn a module off
  (`hopsense-agent modules off <name>`, 2026-12-25), and their off wins
  over the section, server mode included; the envelope's `modules_said`
  says so. A run waits while the machine carries its own
  traffic, while the content check runs or is about to, during an outage,
  through a VPN, on a metered link or a phone's hotspot, and until the
  machine has been awake and running for a while. A run stops when an
  outage opens, a tunnel comes up, the network changes or goes, the
  machine sleeps, measuring is paused or the module is switched off (by
  the sink or the person), and
  the parts it cut short say why (`module` records, under
  `POST /v1/ingest`). The minutes a run spans are
  tagged `check`, as the content check's are. An agent that is revoked or
  refused as too old runs none.
- The sink resolves each machine's section from settings per tenant, per
  cohort and per device, a module at a time with the most specific taken
  whole (never merged field by field), and drops a module the tenant is
  not allowed. A household tenant is served no `modules`. A sink
  serves a module only in answer to an upload whose envelope names it at
  a version the sink serves (`modules`), at the newest version both name:
  `capacity@3` as resolved, `capacity@2` without a `once`, `capacity@1`
  without it and with `run_mb` and `daily_mb` lowered to that version's
  bounds where the section is wider, so an agent that runs only `@1` keeps
  running and never refuses the configuration. At enrolment, which has no
  envelope, only to an agent whose `agent_version` is at least the module
  version's first (`capacity@1`: 0.1.87, `capacity@2`: 0.1.88, `trace@1`:
  0.1.92, `kicks@1`: 0.1.95, `peak@1` and `capacity@3`: 0.1.96). The
  tenant's `version` rises only
  when some machine's resolved section changes, and an agent handed a
  configuration that differs from its own only in `version` and `modules`
  stores it and reconfigures its modules without rebuilding its probes
  (a rebuild is a gap in the watch). The tenant's stored configuration
  never carries `modules`: a sink refuses one there.

## `POST /v1/ingest`

Gzip-compressed NDJSON. The first line is the envelope; every following line
is one record. At most `upload.max_lines` lines and `upload.max_body_bytes`
compressed bytes per request; the agent sends oldest first and sends again
until its queue is empty.

Envelope:

```json
{"type": "envelope", "protocol_version": 1, "device_id": "d_01J9…",
 "agent_version": "0.1.0", "spec_version": "1.0.0",
 "probe_config_version": 3, "sent_at": 1757300123,
 "can_update": "unattended"}
```

`can_update` (additive, 2026-09-16) says what this agent can do with an
install instruction: `unattended` (an official signed build that can install
without a window: the macOS updater helper, or on Linux the agent itself when
its systemd user unit runs it), `notify` (it can only say an update exists), or
`off` (the person at the machine turned updates off, which wins over any
instruction). Agents before it send nothing; a sink reads absence as `notify`.

`dashboard_token_hash` (additive, 2026-10-01) is sent only while the sink
asks for a new dashboard link; see "A replaced dashboard link" below.

`modules` (additive, 2026-12-09) names the measurement modules this agent
runs, each as `<name>@<version>`: `"modules": ["capacity@1",
"capacity@2", "trace@1"]` (0.1.87 sent `["capacity@1"]`, 0.1.88 to
0.1.91 the two `capacity` versions). An agent names every
version it runs, so a sink that knows only an older one still serves it.
A sink serves a machine only the modules its envelope names (*The `modules`
section* above). Since 2026-12-25 an agent names every version this
install could run if asked, whatever the person at it chose (that is
`modules_said`): on a person's computer, the modules a person could
consent to. `capacity` and `trace` run in server mode only; `kicks@1`
(2026-12-25) is named by every Linux install, and `peak@1` (2026-12-25)
by every install, first in the list (`["peak@1", "kicks@1", "capacity@1",
"capacity@2", "capacity@3", "trace@1"]` on a Linux server, `capacity@3`
since 2026-12-25), so a person's Linux computer
sends `["peak@1", "kicks@1"]` and a Mac or Windows computer `["peak@1"]`.
The sink keeps it for nothing else.

`modules_said` (additive, 2026-12-25) is, for each module the sink's
configuration serves this machine, the person's answer, by module name:
`"modules_said": {"capacity": "off", "trace": "on"}`. `on`: it runs and
its results come. `off`: the person at the machine turned it off, which
wins over the sink's section, server mode included, as `can_update: off`
wins over *Update now*. `waiting`: it waits for the person's yes, either
because it is a module that moves data or reads other programs' activity
on a person's computer, or because it runs there on another program's
default and sends nothing until the person agrees. Nothing is said about
a module the sink did not serve, and it is absent when the sink serves
none and from agents before it. A sink keeps the newest answer per
machine and shows `off` and `waiting` to an operator beside the module;
an absent `modules_said` clears it.

Minute row (`"type": "minute"`), one per wall-clock minute the agent was
running, `ts` floored to the minute. Statistics are the behaviour spec's
`series.stats` over the samples of that minute (nearest-rank percentiles,
RFC 3550 IPDV jitter, loss as a fraction); `null` means not measured, never
zero.

```json
{"type": "minute", "ts": 1757300100,
 "local":    {"count": 120, "loss": 0.0,  "p50": 2.1, "p75": 2.4, "p95": 3.9, "max": 6.0, "jitter": 0.3, "last": 2.2},
 "edge":     {"count": 120, "loss": 0.0,  "p50": 5.8, "p75": 6.1, "p95": 8.0, "max": 11.2, "jitter": 0.5, "last": 5.9},
 "internet": {"count": 180, "loss": 0.0056, "p50": 9.7, "p75": 10.4, "p95": 14.9, "max": 31.0, "jitter": 0.9, "last": 9.8},
 "instruments": ["icmp-anchor", "tcp-anchor"],
 "observed": {"quic-google": {"count": 60, "loss": 0.0, "p50": 9.9, "p75": 10.6, "p95": 15.1, "max": 22.0, "jitter": 0.8, "last": 9.7}},
 "lag_icmp": 12.4,
 "lag_idle": 11.9, "lag_loaded": 48.2,
 "drain_ms": 1400.0, "drain_settled": true, "drain_source": "icmp-anchor",
 "rx_bps": 184000.0, "tx_bps": 22000.0, "rx_pps": 152.0, "tx_pps": 31.0,
 "traffic": {"span_s": 59.5, "rx_bytes": 11340000, "tx_bytes": 1250000,
             "rx_packets": 9100, "tx_packets": 1900,
             "rx_mean_bps": 190588.2, "tx_mean_bps": 21008.4,
             "rx_peak_bps": 1420000.0, "tx_peak_bps": 88000.0,
             "rx_mean_pps": 152.9, "tx_mean_pps": 31.9,
             "rx_peak_pps": 1180.0, "tx_peak_pps": 140.0},
 "load": "mixed",
 "link": {"kind": "wifi", "rssi_dbm": -57, "noise_dbm": -95, "band_mhz": 5180,
          "width_mhz": 80, "tx_rate_mbps": 866, "rx_rate_mbps": 866, "phy": "ax"},
 "network": {"fingerprint": "3f9a1c0e7b2d4a61", "kind": "private",
             "gateway": "192.168.1.1",
             "public": {"ip": "203.0.113.9", "country": "IN", "colo": "BOM"}},
 "metered": false}
```

- `local`, `edge`, `internet` are raw per-leg statistics; the sink derives the
  ISP share and the beyond-edge share itself with the spec's `wan_from` rules.
  `edge` is `null` when the config has no edge instrument. `internet` is the
  merged statistic over the seated instruments (`merged_stats`), and
  `instruments` names them so the basis is auditable per minute.
- `wan` (optional, since 2026-09-26, `design/paired-legs.md`) is
  the leg past the router from the paired probe: each tick one echo to the
  router and one to the internet anchor sent back to back, the statistic
  taken over their per-pair differences (internet minus router), so the
  delay a Wi-Fi adds to both packets of a pair cancels. `count` is the pairs
  whose router answered and `loss` the share of those whose internet did
  not; a pair whose router did not answer is not counted. Its latency
  figures are `null` with fewer than ten pairs, or when the median
  difference is more than 1 ms below zero (a router answering pings slower
  than it forwards). Present whenever the probe ran in the minute, even
  with every figure `null`: the sink then shows the leg as unknown and does
  not subtract `local` from `internet` instead. Absent from an agent without
  the probe (older agents, a platform without it, a pool with no ICMP
  anchor), where the sink subtracts as before. The shape and the checks are
  the other legs'.
- `pairs` (optional, since 2026-10-14, `design/wifi-loss.md`)
  counts the paired probe's pairs over the minute, every one of them,
  including those whose router did not answer (which `wan` leaves out):
  `{"count": 120, "router_lost": 1, "anchor_lost": 2}`, integers. The two
  echoes of a pair cross the link in the same instant, so a packet lost on
  the link is lost to the anchor too, and the smaller of the two losses is
  the link's at most (`score::local_loss`). Absent when the paired probe
  did not run or finished no pair in the minute; a minute without it is no
  reading for the near leg's loss. The sink refuses a `count` under 1 or
  over 100,000, and a loss below 0 or above `count`, as `schema`.
- `observed` (optional, since 2026-09-12) carries the same `series.stats`
  shape for every observed instrument, by key, over that instrument's own
  samples of the minute. Nothing in it is folded into `internet`, the
  derived legs, the Lag pillar, the drain or the load tag; the sink keeps
  it in the raw row and the device page shows it under technical details
  as observed, not scored. Absent when no instrument is observed. An `http`
  entry (since 2026-09-13) adds `phases`, an object of the same statistic
  for `connect`, `tls` and `wait` (request written to first response byte)
  over the minute's completed requests; the entry's own fields are the
  total, connect start to first byte, with its losses. The sink refuses
  an `observed` object over 8 KiB serialised, with more than 16
  instruments, more than 16 entries per instrument or per phase, more
  than 8 phases per instrument, or any key longer than 64 bytes, as
  `schema` (2026-12-05).
  A `dns` or `dns-common` entry (since 2026-12-10,
  `design/dns.md`) says, beside its figures, whom the
  minute's samples asked, when the configuration's `dns_server` lets it:
  `whose` is `router` (the router's own address), `vpn` (reached through a
  tunnel that is not the physical default route), `public` (a public
  resolver by its operator's published address: Cloudflare's, Google's,
  Quad9's) or `server` (any other); `changed` is `true` when the
  minute's samples went to more than one server or the configured list
  changed within the minute, and absent otherwise; `resolver`, only under
  `dns_server` `address`, is the server's address, an IP literal with no
  port or zone. For `dns-common` it is the server the samples were sent
  to, the last one when it changed; for `dns` it is the system's first
  configured server, which the system resolver asks first: the agent
  cannot see which server answered a lookup through the system, and the
  field never says so. Each is display only: the sink drops a `whose`
  outside those four, a `changed` that is not a boolean and a `resolver`
  that is not an address, and keeps the minute; a hosted home's sink
  drops every `resolver`.

  ```json
  "observed": {"dns-common": {"count": 6, "loss": 0.0, "p50": 0.3, "p75": 0.4, "p95": 0.6, "max": 0.7, "jitter": 0.1, "last": 0.3,
                              "whose": "server", "changed": true, "resolver": "198.51.100.53"}}
  ```
- `lag_icmp` is the Lag the ICMP anchor alone would give (audit column, as
  in the reference implementation); `lag_idle` / `lag_loaded` split the
  internet leg by the load tag; `load` is `idle`, `loaded` or `mixed`, or
  `check` (since 2026-10-14) for a minute in which the agent's own speed
  check ran: its traffic was the agent's, so the per-app verdicts count it
  as neither quiet nor busy (`probe/spec/apps.json` 1.3.0). An older sink
  refuses `check` as `schema`, so a sink is upgraded before its agents.
- `drain_ms`, `drain_settled` (optional since 2026-09-09) describe the
  five-minute bufferbloat window. **Spec 1.1.0 (2026-09-11)** corrects the
  timing method and adds `drain_source` and `drain_unresolved`:
  - A settled reading is an **upper bound**, from the last busy sample to
    the first reply within `DRAIN_TOLERANCE` of the instrument's idle p50,
    after at least one elevated post-load reply. Show **within**, not an
    exact duration. Select the **minimum upper bound** across instruments.
  - With no observed recovery, an unsettled reading is a **lower bound**
    from the first idle sample to the last elevated reply. Lost probes do
    not extend it. Show **over**, not a recovery. Select the strongest
    lower bound only when no instrument observed recovery.
  - If an instrument's first usable post-load reply is already at baseline,
    report `drain_unresolved: true`, name its `drain_source`, and omit both
    numeric fields. Recovery occurred between observations; no duration was
    resolved. This withholds the combined duration even if another, coarser
    instrument produces a number. The first unresolved instrument in seated
    order supplies the source; no numerical ranking is claimed in this case.
  - `drain_source` must name an entry in `instruments` and must accompany a
    numeric bound or `drain_unresolved: true`. False is not a valid explicit
    value for `drain_unresolved`. An unresolved reading cannot carry a number.
  - `drain_ms` and `drain_settled` still travel together or not at all. Times
    round outward (upper up, lower down) to whole milliseconds and are capped
    at `DRAIN_MAX_S` (30 s) after the last busy sample. A half-pair, invalid source, conflicting
    unresolved reading, or out-of-bounds duration is rejected as `schema`.
  - Older numeric pairs **without a source remain accepted and stored**.
    They used the old maximum/cadence method, cannot be corrected from the
    minute aggregates, and are displayed as an older unverified reading with
    the duration withheld. No history is rewritten or raw samples invented.
  - No burst, no idle baseline, no usable post-load replies, an ongoing load,
    or a recovery outside the cap leaves the fields absent. Absence alone
    does not establish which of these occurred.
- `rx_bps`, `tx_bps` are **bytes per second over an approximately three-second
  sliding counter window, captured once per minute**. They are snapshots,
  not minute averages, totals, or evidence that the rest of a minute was
  idle or busy. The interface's application and probe traffic are included.
  Charts draw independent marks. When reducing the number of points, retain
  an actual snapshot with its original timestamp; never substitute a mean
  over unobserved time. The load tag comes from the probes' own per-sample
  flags, not from selecting minutes on these fields.
- `link` is the Wi-Fi state where the platform gives it without a location
  permission; `{"kind": "ethernet"}` or `{"kind": "other"}` otherwise. The
  network name (SSID) and the BSSID are never sent. Every field of the
  object is optional and absent when the platform does not offer it:
  `noise_dbm` (added 2026-09-09) is the noise floor in dBm, which macOS
  gives through CoreWLAN and the others do not — with `rssi_dbm` it is the
  SNR, the macOS substitute for the Wi-Fi retry counters that platform has
  no API for; `rx_rate_mbps` is absent on macOS for the same reason.
- `retry_pct`, `ack_failure_pct`, `fcs_error_pct` (optional, added
  2026-09-09) are airtime health over the minute, in percent of the frames
  the radio transmitted in it: retransmissions, frames the access point
  never acknowledged, and frames that arrived with a bad checksum. Windows
  gives the counters (ungated, no administrator); Linux and macOS do not
  send them yet. They are windows, never the adapter's cumulative totals,
  and all three are **absent** for a minute in which the counters reset
  (an adapter reset or a resume from sleep) or the radio transmitted no
  frame, rather than being reported as zero. A value above 100 is not
  expected but is not impossible in principle, because these count retries
  per frame; the agent clamps to 100 as a guard against a wrapped counter.
  Since 2026-09-24 Linux sends `retry_pct` and `ack_failure_pct` too, from
  the kernel's station counters (what `iw station dump` prints). There `retry_pct` counts per attempt (mac80211), so a
  busy channel reads above 100; the sink accepts up to 1000 and the agent
  sends nothing above that. `ack_failure_pct` is frames given up on after
  their retries. A driver that does not keep a retry counter (still zero
  after 100,000 frames: Intel's iwlwifi) sends no `retry_pct` rather than
  0. `fcs_error_pct` stays Windows only.
- `ap_load_pct`, `ap_stations`, `co_channel_aps` and `co_channel_best_pct`
  (optional, added 2026-09-24) are the air
  around the Wi-Fi link, read once a minute where the platform gives it
  without a permission prompt (Linux only). `ap_load_pct` is the access
  point's own report of how busy its channel is (802.11 BSS Load, 0–100)
  and `ap_stations` its client count, both absent when it does not
  advertise one. `co_channel_aps` is the number of other access points heard
  on our frequency, not counting our own access point's other networks, and
  `co_channel_best_pct` the strongest of them on NetworkManager's 0–100
  scale, both from its cached list; the agent never scans. **Observed, not
  shown:** a week of them sets the thresholds of a "busy channel" mark, and
  until then the sink stores them and derives nothing.
- `network` is `null` when the agent could not determine the gateway (no
  default route); it never sends an empty fingerprint or a made-up kind.
- `network.fingerprint` identifies the network the sample was taken on
  without describing it: the first 16 hex characters of
  SHA-256(device_salt ‖ gateway IP ‖ gateway MAC ‖ interface id ‖ interface
  type), with a random per-device salt, so fingerprints are stable per
  device and meaningless across devices. `kind` is `private` (RFC 1918 or
  similar gateway), `tether` (a phone-hotspot gateway range) or `public`.
- `network.gateway` (optional, added 2026-09-09) is the subscriber's own LAN
  gateway as the routing table gave it, for example `192.168.1.1`. It is a
  label: the device page shows it and a support desk reads it out loud. The
  fingerprint stays the identity everywhere, and nothing is keyed on the
  address. It is the subscriber's own equipment, so it carries no
  third-party information; it is absent when there is no default route,
  which is also when `network` itself is `null`.
- `network.public` (optional, added 2026-09-09) is what the internet saw of
  the device at the last content check: `ip` (required inside the object),
  `country` and `colo`, all as the trace path on the content check's own
  host answered them. The agent fetches it on the content-check schedule,
  after the timed streams, so it adds one small request to a host already
  contacted and no geolocation service learns the address. Discipline, from
  the reference implementation: an address the standard library accepts,
  a two-letter uppercase country that is not Cloudflare's `XX` for
  "unknown", a short uppercase colo, everything else in the body discarded
  unread, and the whole object dropped when the address is missing or
  malformed. `colo` is the datacentre that answered, which is provenance,
  never a location for the user. A sink keeps this address, and the one
  each upload came from, whole for an ISP's own devices and only to its
  network block (the IPv4 /24, the IPv6 /48) for a hosted home's, deciding
  whose network the minute was on from the whole address first
  (2026-10-05).
  The field is **absent** rather than stale-by-invention: a fetch that
  answered nothing leaves the previous address standing for the same
  network (the reference's rule that the route is what invalidates it), and
  a different `fingerprint` drops it immediately.
  **The sink must never derive anything from it.** On-net tagging and
  tenant scoping use the source address the sink observed on the upload,
  server-side, because a client-claimed address must not be able to move a
  device into a tenant's view. It is display only.
- `metered` is `true` when data on this connection costs something right
  now, as far as the device can tell: the platform marked it metered
  (Windows' connection cost, NetworkManager's metered state, macOS's
  expensive or constrained path), **or** `network.kind` is `tether`. The
  second half was added 2026-09-13: before it the field carried the
  platform's answer alone, so a macOS or Linux phone hotspot sent `false`
  beside `kind: "tether"`. A row with `metered: true` and a non-tether kind
  is a metered connection that is not a phone the gateway range recognises
  (an Android hotspot on a randomised subnet whose DHCP lease said so, a
  modem, a Wi-Fi network the user marked); the sink must not read it as a
  phone. `false` is "no platform said so and the gateway is not a phone",
  not a proof the connection is free.
- `traffic` (optional object, added 2026-09-12) is **the whole minute**, and
  the only traffic field a line may be drawn through. `span_s` is the
  seconds between the agent's first and last counter reading of the
  minute, never assumed to be sixty; `rx_bytes`, `tx_bytes`, `rx_packets`,
  `tx_packets` are the totals between those two readings (the sink rejects
  a minute with `schema` when `rx_bytes` or `tx_bytes` exceeds 2^42 bytes —
  4 TiB/min, ~586 Gbit/s — or when `rx_packets` or `tx_packets` exceeds
  2^36 packets, so signed 64-bit hourly sums cannot wrap or overflow);
  `rx_mean_bps`,
  `tx_mean_bps`, `rx_mean_pps`, `tx_mean_pps` are those totals over
  `span_s` (bytes and packets per second, like `rx_bps`); `rx_peak_bps`,
  `tx_peak_bps`, `rx_peak_pps`, `tx_peak_pps` (each optional) are the
  busiest three-second window inside the minute with a reading at both
  ends, and are absent when no window had one (a stall in the loop).
  The object is absent when the agent observed less than thirty seconds of
  the minute on one monotone run of the counters: a counter that stepped
  backwards (the interface bounced, a reset, a wrap) restarts the run at
  that reading, a change of interface or a return from an absence clears
  it, and a mean over less than half a minute is not the minute's. It is
  never the `rx_bps` snapshot promoted. Selecting minutes on `rx_mean_bps`
  is legitimate; selecting on `rx_bps` remains not.
- `rx_pps`, `tx_pps` (optional, added 2026-09-09) are packets a second over
  the same sliding window as `rx_bps`/`tx_bps`, from the same interface
  counters, and they follow the same rule: a counter that goes backwards
  (an interface that bounced, a resume from sleep) resets the window and
  publishes nothing until it refills, rather than a spike from the
  difference. An idle link reports zero, because a link can genuinely
  carry no packets. Every packet the interface counted is included,
  unicast and not: Linux's `rx_packets`/`tx_packets` and macOS's
  `ifi_ipackets`/`ifi_opackets` count both, so Windows adds
  `InNUcastPkts`/`OutNUcastPkts` to its unicast counters to mean the same.
  Both fields are absent where the platform offers no counters.
- `tz_offset_s` (optional, since 2026-09-09): the device's UTC offset at
  flush time in seconds east of UTC, daylight time applied (19800 for IST),
  so a page can show the device's own clock. Absent when the platform could
  not say; a sink that does not know the field ignores it.
- `vpn` (optional object, added 2026-09-13) says the scored probes' routes
  leave through a tunnel, so the minute describes the tunnel and never the
  ISP's line (`design/vpn.md`):

  ```json
  "vpn": {"iface": "wg0", "type": "wireguard", "scope": "full",
          "via": ["icmp-anchor", "tcp-anchor"], "probed": 2, "since": 1789300000}
  ```

  `iface` is the tunnel interface (at most 64 bytes). `type` is `wireguard`,
  `tailscale`, `tun`, `ppp` or `tunnel` (the link type says tunnel and the
  name is not one the agent recognises). `scope` is `full` when every scored
  internet instrument whose route was read goes through the tunnel and
  `partial` when some do (a split tunnel). `via` is the instrument keys whose
  route uses it (at most 32). `probed` is how many scored internet
  instruments had their route read (at least `via`'s length, at most 32): a
  split tunnel is drawn "partly · n of m probes" from `via` and `probed`,
  and a page cannot count benched instruments itself, so the agent says.
  `since` is the start of the open `vpn` interval
  event. Detection is structural, per destination: a route through a
  different interface than the physical default route, on an interface whose
  link type is a tunnel; names only label the type. A tunnel interface that
  carries no probe route is not a VPN and sends no object. The object never
  carries the VPN server's address. A sink must never attribute such a minute
  to the ISP: it is never on-net, and its outages are the tunnel's. Absent
  when no scored probe route uses a tunnel.
- `blocked` (optional list, added 2026-09-18) names the probes this
  machine's own operating system refused to send as the minute closed
  (`design/blocked-and-no-network.md`):

  ```json
  "blocked": [{"leg": "local", "instrument": "local",
               "reason": "No route to host (os error 65)", "since": 1789300000}]
  ```

  A send the kernel refuses never reaches the wire, so nothing was asked and
  nothing is lost: the probe's leg reads no samples (`count` 0, `loss` null)
  and says why here. The `leg` of a blocked probe is `local`, `edge` or
  `internet`. `instrument` is the probe's key (`local` for the router
  probe; at most 32 bytes). The refusal's `reason` holds the operating
  system's own words for the last refused send, control characters replaced
  and cut to at most 160 bytes. `since` is when the run of refusals began,
  not after the minute's end. At most 16 entries; absent when nothing is
  refused. Since 2026-09-28 (agent 0.1.45) a probe is not listed while its
  refusals are counted as lost probes: the router and every internet
  instrument refused as unreachable while the Wi-Fi stays associated, as
  when a mesh node keeps it up while the router behind it reboots. Those
  minutes are the router's outage and carry lost samples, never a refusal
  (`design/blocked-and-no-network.md`). A list naming the router and the
  internet, none for a permission, is a machine with no network (no Wi-Fi
  associated), not one refusing. It never carries an address. A sink shows
  it where the leg would have had its figure: on a Mac, a router probe
  refused while the internet answers is what Local Network privacy or a
  per-app firewall rule looks like, and it is the machine's doing, never
  the network's.
- `captive` (optional boolean, added 2026-09-19) is `true` when, as the
  minute closed, this network was answering the probes while a fetch of the
  trace page could not prove the real internet answered: a sign-in page
  standing in for the internet (`design/sign-in-pages.md`, the
  minute's `captive` event). Absent otherwise. A sink withholds the index
  and Reliability for such a minute and charges no outage to it: the
  figures are the sign-in page's, not the line's.
- `outage` (optional, 2026-09-23): the leg of a confirmed outage still open
  as the minute closed, `local`, `wan` or `tunnel`, as the event legs. Absent
  otherwise. A sink withholds the index for such a minute exactly as it does
  one inside an `outage` event. It exists because that event is uploaded
  only once it has an end (below), so without it the minutes of a running
  outage were scored as a working line until the outage closed. It carries
  no interval, so it needs no reaper: a device that never returns leaves
  nothing open behind it. An unknown leg is ignored.
- Which ISP the sample crossed is decided by the sink from the source address
  of the upload, never claimed by the agent.

Event (`"type": "event"`), uploaded once closed (or once per minute while
open, with `ended_ts: null`, for outages longer than a minute):

```json
{"type": "event", "kind": "outage", "leg": "wan", "ts": 1757300161,
 "ended_ts": 1757300228, "severity": "critical",
 "detail": "router answers, nothing past it does"}
```

Kinds and semantics are the spec's. On the legs `local`, `edge`, `wan` or `tunnel`:

| Kind | Severity | Means | Detail |
|---|---|---|---|
| `outage` | critical | Nothing beyond this leg answers | `router unreachable` / `router answers, nothing past it does` / on `tunnel`: `VPN tunnel silent; the router answered` |
| `disruption` | warn | A run of losses that recovered on its own | `brief interruption, recovered on its own` / on `tunnel`: `Brief interruption through the VPN, recovered on its own` |
| `gateway-quiet` | warn | The gateway stopped answering while traffic still crosses it | as the reference words it |
| `icmp-quiet` | warn | The scored instruments went quiet while another kept answering | as the reference words it |
| `info` | ok | Anything else worth a line | free text |

On `local` only, from the Wi-Fi link the agent already polls (nothing extra
is read from the platform, and the network name is never in a detail):

| Kind | Severity | Means | Detail |
|---|---|---|---|
| `associate` | ok | The link came up, or came back after a gap | `Connected · 5 GHz · 866 Mbps` (whichever parts the platform gave) |
| `disassociate` | warn | The link was gone for the gap window; closed when it returns, so it carries a duration. On macOS also (2026-10-05) when the system announced the access point gone and back between two readings, too briefly for the gap window: opened at the last reading with the link and closed at the first after it | `Disconnected · 12 s`, with ` · −48 → −50 dBm` when the signal was read on both sides of the gap |
| `roam` | ok | Same band, different access point: a BSSID change, read on Linux and on Windows's older Wi-Fi path (before 11 24H2), held in memory and never sent; or on macOS exactly one announcement from the system that the BSSID changed between two readings (the address itself is never read; two or more are a `disassociate`). Windows 11 24H2 and later reads no BSSID, so a roam there shows only as a band or channel change or a gap (2026-10-05) | `Roamed to another access point`, then ` · N s gap` only when a gap was actually seen, ` · channel 149 → 161` when the channel also changed, ` · −43 → −53 dBm` when the signal was read either side |
| `network-change` | ok | The network underneath the agent changed: a different gateway, gateway MAC, interface or interface kind. **Not** the SSID, which is never sent and never in the fingerprint (location-gated on macOS and on Windows 11 24H2 and later; read where it is not only for this computer's own surfaces, `design/wifi-names.md`), so this says *that* the network changed and never which one. A roam between access points of one network keeps the same fingerprint and stays a `roam`. A new gateway MAC alone is said only once it has stayed ten seconds and the public address shows another line, so a mesh node answering for the router is neither this event nor a new fingerprint (2026-11-04). The first network of a run is not an event, and losing the route is a `disassociate` rather than a change | `Moved from the cable to Wi-Fi` or `Moved from Wi-Fi to the cable` when the interface kind changed between the two, otherwise `Joined a different network`; then ` · tethered` when the new network is a phone's hotspot (2026-10-01; before it, ` · private` too, which a sink reads as saying nothing). A sink may say the move for an older agent's `Joined a different network` from the link kind of the minute before the event and of the event's own minute |
| `band-change` | ok | The frequency crossed a band boundary. macOS reports this without a BSSID, and it explains most "it got slow when I walked to the kitchen" complaints | `Moved to 2.4 GHz from 5 GHz` |
| `channel-change` | ok | Same band, different channel | `Changed channel · 149 to 36` |
| `rate-drop` | warn | The transmit rate stayed low under traffic; closed on recovery | `Tx rate dropped to 50 Mbps` |

A `roam` or a `disassociate` may carry `cause` (additive, 2026-12-25,
the `kicks` module, `design/wifi-drops.md`): who ended the association
and why, from the deauthentication or disassociation frame the kernel
reported on Linux. It is sent only while the sink's `modules` section has
`kicks` on and the person at the machine has not turned it off; otherwise
the agent keeps it and sends the event without it. The `detail` is the
same plain sentence either way: the cause is never in the words.

```json
{"type": "event", "kind": "disassociate", "leg": "local", "ts": 1757317602,
 "ended_ts": 1757317614, "severity": "warn",
 "detail": "Disconnected · 12 s · −61 → −70 dBm",
 "cause": {"by": "link", "reason": 4, "reason_text": "beacon loss"}}
```

- `by`: `ap` (the access point sent the frame: a kick), `this-computer`
  (this computer sent it with the next authentication under way within a
  second: a roam it chose; only on a `roam`) or `link` (this computer sent
  it after losing the link: a drop). Required.
- `reason`: the frame's 802.11 reason code, 0 to 65535. Required.
- `reason_text`: the code's words for that sender from
  `spec/wifi-reasons.json`, at most 80 bytes; absent for a code with none.
  A sink says the words from its own copy of that table, never from this
  field.
- Never an address: the frame's sender and receiver are compared with the
  access point's and dropped. A `cause` on any other kind is refused
  (`schema`), as is one with an unknown `by`.

Leg `tunnel` (added 2026-09-13) is the internet side while the minute
carries `vpn`: the router answered and nothing through the tunnel did. It is
the same arbitration as `wan`, and Reliability charges it the same way, but
it is never the ISP's: a sink must not word it as upstream of the router or
count it against the ISP. The agent never sends `wan` for an event judged
through a tunnel; a change of tunnel closes or withdraws the internet side's
open events, so no event spans both.

Interval events (added 2026-09-13): opened when the agent first sees the
condition, a run that starts on it included, closed when it ends, and closed
at the last moment the agent was watching when the machine went away or the
agent paused (a new interval opens when watching resumes and the condition
holds). A previous run's open interval is closed where that run was last
alive, with the detail's unwatched-end suffix.

| Kind | Severity | Means | Detail |
|---|---|---|---|
| `vpn` | info | On leg `tunnel`: the scored probes' routes leave through a tunnel (the minute's `vpn` object); a change between full and split closes one interval and opens the next | `Measured through a VPN (wg0)` / `Partly measured through a VPN (wg0)` |
| `tether` | info | On leg `local`: the network is a phone hotspot (`network.kind` is `tether`). Only the gateway range decides: a metered answer alone never opens one | `Measured through a hotspot (iPhone)` |
| `dns-failing` | warn | On **no leg** (added 2026-09-14): the `dns` instrument's fresh names stopped resolving through the machine's resolver while neither leg was in a confirmed outage — three failed lookups in a row spanning ten seconds, on a network where lookups had answered earlier in the run. Opened at the first failed lookup, closed at the first answered one. Observed, like the instrument: charged to no leg, pillar or index. The record carries no `leg`; a sink refuses one | `Name lookups failed while the router and the internet answered`; from verdict.json 1.20.0 (2026-11-04), when the agent's check of which DNS server failed (`probe::dns_check`) settled it, that sentence followed by one of seven closings and no address: `: the VPN's DNS server did not answer, and public DNS did`, the router's or this computer's likewise, `: the VPN's DNS server refused lookups, and public DNS answered`, the router's or this computer's likewise, or `: no DNS server answered, public DNS neither` (`lookups.causes.event`). A sink shows one of them as its own words and any other detail as the plain sentence |
| `captive` | warn | On **no leg** (added 2026-09-19, `design/sign-in-pages.md`): something answered the probes while two consecutive fetches of the trace page could not prove the real internet did, and names alone do not explain it — a sign-in page standing in for the internet. Opened at the confirming check, closed when a check proves the internet, the network changes, or watching stops. A sink withholds the index and Reliability for the minutes it spans (the minute's `captive` flag) and charges no outage to them. The record carries no `leg`; a sink refuses one | `A sign-in page answered for the internet` |
| `no-route` | warn | On **no leg** (added 2026-11-15): the default route was gone on a link that is not Wi-Fi (a cable pulled, a dock or a switch unplugged), so every probe was refused and nothing was measured. Opened once the route has been gone four seconds (the outage watch's `OUTAGE_AFTER_S`), dated from the tick it went and never from inside the wake window; closed on the tick a route is back, on whichever network. Not opened on Wi-Fi, where the link's `disassociate`, or the router's outage while the link stays associated, already says it, nor by a run that never saw a route and so knows no link. It explains a stretch with no minute rows: charged to no leg, pillar or index, and never counted as an outage. The record carries no `leg`; a sink refuses one. An older sink rejects the kind (`kind`) and the agent drops the line, as it drops every rejected line | `No network · this computer had no connection to a router`; closed where watching stopped, followed by the unwatched-end suffix ` · the agent stopped measuring while this was open, so when it ended is not known` |
| `part-unreachable` | warn | On **no leg** (added 2026-11-15): every destination of one network the agent already asks stopped answering while another network answered — all of Cloudflare's or all of Google's for a minute, each asked at least three times in it, while the other's answered; or the upload and the far target together, both of the service's operator, failing twice in a row while a scored destination answered (an upload fails only by a timeout, a refused or a reset connection; any HTTP answer is the service answering). Never the far target or the upload alone. A destination counts only once it has answered on this network since the agent joined it, and a name that did not resolve was not asked. Not opened while an outage, no network, a sign-in page, this computer refusing the internet's probes or failing name lookups holds, and closed when one begins; not opened inside the wake window. Dated from the minute that made it a failure, closed when that part answers again, when the rest goes silent too, or where watching stopped. No request is added: the agent compares figures it already holds. Charged to no leg, pillar or index, and never counted as an outage. The record carries no `leg`; a sink refuses one. Which part failed is not sent. An older sink rejects the kind (`kind`) and the agent drops the line, as it drops every rejected line | `Part of the internet did not answer — some destinations could not be reached while others answered`; closed where watching stopped, followed by the unwatched-end suffix ` · the agent stopped measuring while this was open, so when it ended is not known` |
| `agent-update` | warn | On **no leg** (added 2026-09-16, `design/updates.md`): what an install did, reported by the agent that ran it or the one that followed it. `detail` is `installed <version>` (severity `ok`), `failed <version>: <reason>` (`warn`) or `refused <version>: updates are turned off on this machine` (`info`), at most 480 bytes; `ts` = `ended_ts`. The record carries no `leg`; a sink refuses one | `Updated to 0.1.20` / `Update to 0.1.20 failed: …` |

A roam and a band change that coincide emit the band change alone, being
the more informative of the two. A roam that changed channel emits the roam
with the channel transition inside it, not a second `channel-change` record.
`reassociate` was emitted before 2026-09-09 and is retired: sinks should
keep reading it for stored history but no agent sends it any more.

The transition clauses (added 2026-09-09, from the reference's
`daemon.py`) are **present only when both of their ends were read**: an
arrow with one end names a change nobody observed. A platform that gave a
frequency once and not the next time, a frequency outside the channel
table, or a link with no signal level, each yield no clause rather than
half of one. A channel clause needs the two channels to differ, as the
reference requires; a signal clause does not, because a roam that moved the
radio and changed nothing is itself the fact. Neither clause ever names an
access point: the network name and the BSSID are never sent, so a sink
cannot print them and must not compose a sentence that implies it could.

On no leg at all (added 2026-09-09). A machine that stops reporting owes
the sink a reason: without one, an overnight sleep, a crashed agent and a
real outage arrive as the same thing — nothing — and a household reads as
not reporting when someone simply shut their laptop.

| Kind | Severity | Means | Detail |
|---|---|---|---|
| `away` | ok | This agent took no measurements between `ts` and `ended_ts`, and knows it | `the machine was going to sleep` / `the machine was shutting down` / `the agent was being stopped` / `the agent was not running` |

- The record carries **no `leg`**: an away is about the machine, and naming
  a leg for it would say something about the network that nothing measured.
  The field is absent rather than empty.
- `reason` is `sleep`, `shutdown`, `agent-stop` or `unknown` — a departure
  the platform announced, or the absence of one. It is optional, carried
  only by `away`, and never guessed: a machine that came back with nothing
  written down says `unknown`, which is a fact about our knowledge and not
  about the machine.
- The pair is deliberately unequal in weight. The **return** is the
  reliable half: the network is back by definition, so the record always
  gets out, and it carries the *interval* — from the last moment the agent
  recorded being alive (a heartbeat it persists as it runs, so it survives
  a power cut) to the moment it noticed it was alive again. The **dying
  gasp** is the belt to its braces: before sleep or shutdown the platform
  gives the agent a short window, and it spends it on the *reason*, best
  effort and hard-bounded. Losing the gasp costs the reason and never the
  interval.
- Both halves are one row: the gasp sends `away` at `ts` with
  `ended_ts: null`, and the return re-sends the same `(kind, ts)` with the
  end filled in, which the sink's idempotent upsert closes rather than
  duplicating. A machine that never comes back leaves the open row
  standing, which is the truthful shape: it is still away.
- **A departure the machine did not act on is withdrawn** (2026-09-12).
  The platform can announce a sleep that another client then holds off, or
  a shutdown that is cancelled; the gasp has already opened the row. If the
  agent is still measuring 45 s after the announcement, it re-sends the
  same `(kind, ts)` with **`ended_ts` equal to `ts`** and a detail that
  says so (`the machine announced sleep and did not sleep`, likewise for a
  shutdown and an agent stop), keeping the announced `reason`. A
  zero-length away is not an absence: the sink removes the open row rather
  than keep it, and shows nothing. A later gap on that machine is a new
  absence from the last heartbeat, never keyed on the withdrawn gasp.
- **This is a label on a gap and never a substitute for one.** The sink
  must not score, interpolate or otherwise fill a minute inside an away
  interval; there is no minute row for that time and there will not be one.
  A minute that *does* have a row was measured, and an overlapping away
  interval never overrides it.
- Severity is `ok`. A machine being away is not a fault and must not
  colour like one — that is the whole point of sending it.

Test (`"type": "test"`), one per content check. `kind` is `content` (the
scheduled check) or `peak` (a manual saturating test, which a sink's Speed
reads; no agent produces one, and the agent's peak test of 2026-12-25 is a
module record instead, so that it never reaches Speed):

```json
{"type": "test", "kind": "content", "ts": 1757301000, "engine": "cloudflare",
 "down_mbps": 212.4, "up_mbps": 38.1, "ping_idle": 9.6, "ping_loaded": 41.0,
 "jitter": 1.2, "bytes": 14000000, "ok": true,
 "network": {"fingerprint": "3f9a1c0e7b2d4a61"},
 "dns_ms": 18.4, "connect_ms": 9.1, "tls_ms": 24.0, "wait_ms": 38.5, "ttfb_ms": 71.6}
```

`dns_ms`, `connect_ms`, `tls_ms`, `wait_ms` and `ttfb_ms` (optional, since
2026-09-13) time the check's first request, a small `GET` on a fresh
connection made before anything else the check does: the system resolver's
lookup of the host, then the TCP connect, the TLS handshake, the wait from
the request written to the first response byte, and `ttfb_ms` from the
connect's start to that byte (the lookup not included). Each is absent when
not measured. A connect at or past the internet leg's idle median plus
900 ms is a SYN retransmit, not a measurement: `connect_ms` and every figure
containing it are then absent, and `dns_ms` stands.

`vpn` (optional string, since 2026-09-13) is the tunnel the check ran
through, as its identity: the interface, and `@` and the exit the trace
through it answered from once known (`wg0`, `wg0@AMS`), at most 128 bytes.
A check through a tunnel runs (it costs no one's data, unlike a phone
hotspot's, which stays paused) and describes the tunnel: Speed's own-network
baseline is keyed by (network, `vpn`), so a tunnel's checks never become the
home line's history or the reverse. Absent when the check's host was not
reached through a tunnel.

`quiet_s`, `awake_s` (optional integers, since 2026-09-23) and `asked`
(optional boolean, since 2026-09-23) say how the machine stood when the
check started, so the rules on when a scheduled check may run can be
checked against real machines (`design/speed-check.md`).
`quiet_s` is the whole seconds this machine had carried nothing above its
busy floor, absent when the platform gives no interface counters. `awake_s`
is the whole seconds it had been watched without a break, since it last came
back from sleep or since the agent started. Each is 0 to 3600, and 3600 means
an hour or more; the sink rejects a figure outside that range as `schema`.
`asked` is `true` when the person asked for the check, which neither rule
holds back, and is absent otherwise. An older agent sends none of the three,
which says nothing about when its checks ran.

`failure` (optional string, since 2026-09-25) is why the check, or one
direction of it, has no figure or lost a stream: `down:` or `up:`, then
`http-` and the status the endpoint answered (`http-429` is its quota, held
per source address), or `timeout`, `lookup`, `connect`, `reset`, `empty` or
`other`; the first failure in the check, the download's before the
upload's. A check whose download produced no figure is now sent with `ok`
false, no figures and its `failure`, where an older agent dropped it; a
check with `ok` true may carry one too (a stream or an upload round that
failed while the figure stood). The sink rejects any other shape as
`schema`, and nothing reads a check with `ok` false as a measurement.
Absent when every stream crossed, and from an older agent. What a person
reads for it is `probe/spec/check-failures.json`
(`design/speed-check.md`).

`band_mhz` (optional integer, since 2026-11-15) is the Wi-Fi centre
frequency in MHz the link was on while the check ran, with the meaning the
minute's `link.band_mhz` has. Speed counts a passed check while the link is
on the same band (2.4, 5 or 6 GHz) again, whatever happened in between; a
check without one counts only from the newest `band-change` on, as before
(`score::speed_check_counts`, pinned by `speed-vectors.json`). Absent off
Wi-Fi, where the platform gives none, when the band moved while the check
ran, and from an older agent. The sink rejects a figure outside 0 to 100000
as `schema`; an older sink ignores the field.

Module (`"type": "module"`, since 2026-12-09), one per part of a measurement
module's run (*The `modules` section* above). `kind` is `capacity`,
since 2026-12-13 `trace`, or since 2026-12-25 `peak` (below).

```json
{"type": "module", "kind": "capacity", "ts": 1757316060, "ok": true,
 "target": "cloudflare",
 "network": {"fingerprint": "3f9a1c0e7b2d4a61", "kind": "private"},
 "direction": "up", "streams": 1, "seconds": 10.0, "mbps": 71.4,
 "bytes": 89000000, "retrans_pct": 0.14, "rtt_ms": 4.8}
{"type": "module", "kind": "capacity", "ts": 1757316080, "ok": false,
 "target": "cloudflare",
 "network": {"fingerprint": "3f9a1c0e7b2d4a61", "kind": "private"},
 "direction": "up", "streams": 4, "bytes": 0, "failure": "up:http-429"}
```

A record type of its own, so module results reach neither the `test`
records nor anything scored from them. `ts` is the part's start, at least a
second after the part before it in the same run, so each part is a record
of its own; one sent again is a duplicate. `target` is the named
destination (at most 64 printable bytes), and `network` the minute row's
`network` object for the network the run started on. For `capacity`:
`direction` (`up` or `down`) and `streams` (1 to 8) on every part; `bytes`,
the bytes of the transfers that completed, on every part, a failed one
too, and on several connections (since 2026-12-10) what each connection's
transfer in flight had delivered when the part's time was up; on a part
that completed, `seconds`, the window those bytes crossed in
(from the transfers' release to the last completion, on several
connections to the last of those counts, at most 60), and
`mbps`, the bytes over it in megabits a second; and `rtt_ms` and
`retrans_pct`, the first connection's round trip and the share of its
bytes sent again, from the kernel's TCP statistics at its last answered
upload (its own count of bytes resent where it keeps one, Linux 4.19 and
later, else segments resent counted at the segment size): on Linux
uploads only, absent everywhere else. `ooo_pct` (since 2026-12-11) is a
download's counterpart, whose resends are the server's and invisible to
the receiver: the share of the data segments the first connection received
that arrived out of order, percent, from the kernel's counters when the
part's time was up or at its last answer (`tcpi_rcv_ooopack` over
`tcpi_data_segs_in`, over the connection's life, which is the part's own:
each part opens its connections). It is a signal to compare sites and
hours by, never a loss rate: one segment lost makes every segment behind
it arrive out of order until the resend fills the gap, and reordering
without loss counts too. On Linux 5.4 and later downloads only, absent
everywhere else, and never above 100. Every figure is finite and not
negative, and absent when not measured. The sink refuses an `ooo_pct`
past 100 as `schema`; an older sink stores the line whole and reads
none of it.

`ok` means no `failure`, and nothing else. A part that failed or was
stopped has `ok` false, no rate, window or kernel figure, and a `failure`:
the direction, `:`, then one word of at most 32 characters from `a-z`,
`0-9` and `-`. The word is what went wrong, in the speed check's words
(`http-429` or another status, `timeout`, `lookup`, `connect`, `reset`,
`empty`, `other`), or the guard that stopped the run (`network-changed`,
`no-network`, `vpn`, `outage`, `asleep`, `paused`, `off`, `revoked`,
`too-old`, `stopping`, and from 2026-12-10 `budget`: a day's allowance
lowered during a run, with no room left for the next part, and from
2026-12-25 `unkept`: the part's allowance could not be written, so it
was not started). A guard that
stops a run between two parts (since 2026-12-10) is named on the part it
kept from starting: `ok` false, `bytes` 0, its own direction and
`streams`. The sink refuses `ok` true with a `failure`, and a
`failure` of any other shape, as `schema`, and a module it does not know
as `kind`.

`once` (since 2026-12-25, `capacity@3`) is on every part of a `capacity`
run that a one-shot started, the one-shot's `id` (*The `modules`
section*), a part a guard cut short or kept from starting included, and
absent on a scheduled run. A sink takes a part carrying it as the test
request with that id met. It refuses a `once` of another shape, or on a
`peak` or `trace` record, as `schema`; an older sink stores the line
whole.

A `peak` record (2026-12-25) is one part of a peak test a person pressed
for, a `capacity` part in every field, with `streams` 4 and `target`
`cloudflare`, and two of its own, each optional: `vpn`, the tunnel the
part ran through as a test's `vpn` names it (`wg0`, `wg0@AMS`), and
`band_mhz`, the Wi-Fi frequency it ran on as a test's. A press is a
`down` part and then an `up` part a second or more later; an `up` part
the press never started names why (`up:off`, `up:daily-cap`,
`up:unkept`, a guard).

```json
{"type": "module", "kind": "peak", "ts": 1757317700, "ok": true,
 "target": "cloudflare",
 "network": {"fingerprint": "3f9a1c0e7b2d4a61", "kind": "private"},
 "direction": "down", "streams": 4, "seconds": 10.0, "mbps": 243.6,
 "bytes": 304500000, "ooo_pct": 0.08, "vpn": "wg0@AMS", "band_mhz": 5180}
```

It is never a `test` record: a `test` of kind `peak` reads into a sink's
Speed (*Test* above), and the peak test feeds no pillar and no index. The
sink refuses `vpn` or `band_mhz` on any other module, an empty `vpn` or
one past 128 bytes, and a `band_mhz` past 100000, as `schema`.

`lag` (since 2026-12-26, optional) is on a `peak` part from 0.1.97: the
round trips the agent's own probes took in the 30 seconds before the
press (`idle_s`) and in the seconds this part held the line (`loaded_s`,
each reading of the interface's counters carrying at least three
quarters of the part's settled rate), no new destination and no byte more. Every key is
written, `null` where there is no figure. `withheld` says why the loaded
side has none, `null` when it has one: `failed`, `short` (data for under
five seconds), `idle-busy` and `idle-missing` (the idle side withheld
too), `few-seconds` (the line held for under five seconds); open. Each
leg, `local` (the router), `wan` (past the router, the paired probe's)
and `internet` (the pool's instruments), carries `idle_n` and `loaded_n`,
the answered probes on each side, `idle_lost` and `loaded_lost` (since
2026-12-27), the probes sent in those seconds that their probe charged as
lost (on `wan` a pair whose router answered and whose anchor did not; a
send this computer refused, or a probe still in flight when the part was
kept, is neither), `idle_p50_ms` and `loaded_p50_ms` from ten answered
ones, `idle_p95_ms` and `loaded_p95_ms` from twenty, and `rise_ms`, the
loaded median less the idle one, below zero where it came out lower, as
measured. A loss withholds no figure. No grade.

```json
{"type": "module", "kind": "peak", "ts": 1757318200, "ok": true,
 "target": "cloudflare",
 "network": {"fingerprint": "3f9a1c0e7b2d4a61", "kind": "private"},
 "direction": "down", "streams": 4, "seconds": 10.0, "mbps": 243.6,
 "bytes": 304500000, "band_mhz": 5180,
 "lag": {"idle_s": 30.0, "loaded_s": 9.0, "withheld": null,
         "local": {"idle_n": 60, "idle_lost": 0, "idle_p50_ms": 2.1,
                   "idle_p95_ms": 4.0, "loaded_n": 18, "loaded_lost": 0,
                   "loaded_p50_ms": 2.6, "loaded_p95_ms": null,
                   "rise_ms": 0.5},
         "wan": {"idle_n": 58, "idle_lost": 0, "idle_p50_ms": 6.9,
                 "idle_p95_ms": 9.8, "loaded_n": 17, "loaded_lost": 1,
                 "loaded_p50_ms": 35.2, "loaded_p95_ms": null,
                 "rise_ms": 28.3},
         "internet": {"idle_n": 89, "idle_lost": 1, "idle_p50_ms": 9.6,
                      "idle_p95_ms": 14.2, "loaded_n": 26, "loaded_lost": 4,
                      "loaded_p50_ms": 38.4, "loaded_p95_ms": 61.0,
                      "rise_ms": 28.8}}}
```

The sink refuses `lag` on any other module, a count (answered or lost)
past 100000 or below zero, a figure past 60000 ms, below zero (a rise may be, to −60000), or
not a number, a `withheld` that is not a lower-case word, an `idle_s` or
`loaded_s` past 300 or below zero, and a figure beside a `withheld`
loaded side, as `schema`; an older sink stores the line whole.

A `trace` record is one kept trace to one target:

```json
{"type": "module", "kind": "trace", "ts": 1757316900, "ok": true,
 "target": "cloudflare",
 "network": {"fingerprint": "3f9a1c0e7b2d4a61", "kind": "private"},
 "dest": "1.1.1.1", "reached": true,
 "hops": [{"ttl": 1, "addr": "198.51.100.1", "ms": 0.6},
          {"ttl": 2, "addr": "198.51.100.49", "ms": 3.8, "others": ["198.51.100.50"]},
          {"ttl": 3, "addr": "203.0.113.24", "ms": 5.7},
          {"ttl": 4},
          {"ttl": 5, "addr": "1.1.1.1", "ms": 6.0}],
 "changed": true, "changed_ttl": 3, "changed_from": "198.51.100.24"}
{"type": "module", "kind": "trace", "ts": 1757317500, "ok": false,
 "target": "cloudflare",
 "network": {"fingerprint": "3f9a1c0e7b2d4a61", "kind": "private"},
 "dest": "1.1.1.1", "failure": "refused"}
```

`ts` is the trace's start, at least a second after the last record of the
same run (traces to two targets are two records). `dest` is the IPv4
address traced. On a trace that ran (`ok` true): `reached`, whether the
destination answered; and `hops`, every hop tried from time-to-live 1 in
order (at most 30, `ttl` each one more than the last), none after the last
one answered when the destination was not reached. A hop's `addr` is the
address that answered most of its echoes, `ms` the median round trip of
that address's answers, and `others` any other address that answered one
of them (a path split across links); a hop nobody answered has `ttl`
alone. `changed` says whether the path differs from the last one kept for
the target on the same network to the same address: a hop both heard from
whose addresses (`addr` and `others`) have none in common, an unanswered
hop on either side being no difference, or the destination answering on
one and not the other. It is absent on a trace with nothing to compare
it with (the first, another network or address, a failure on either
side). `changed_ttl` and `changed_from` are the first such hop and the
kept path's address there, present only with `changed` true (and absent
when only `reached` changed). `changed` false is a path kept again
unchanged six hours on. A trace that failed (`ok` false) has `dest`, no
`hops`, `reached` or `changed`, and `failure`: one word of at most 32
characters from `a-z`, `0-9` and `-` (`refused`: this machine would not
open the socket or send the echo; `unsupported`; `receive`); the same
failure is kept once and again six hours on. A trace a guard cut short is
not kept at all. The sink refuses, as `schema`, a hop list that does not
count up from 1, more than 30 hops, a `hops` or `reached` on a failed
trace or missing from one that ran, an address that is not one, a
round trip below 0 or above 60000, and `changed_ttl` without `changed`
true or beyond the hops.

A household tenant's module lines are all refused with `kind` and none is
stored: it is served no `modules`. A part's `network.public.ip`, when it
carries one, must be an address (else `schema`), and a hosted home's is
cut to its block as a minute's is before anything else is decided
(2026-12-10), so the rule holds once households are served modules. An ISP's sink
stores its devices' module lines whether or not the module is still
allowed or switched on, so parts measured before a switch-off still
arrive. A sink before modules answers `unknown_type`, and is never sent
one, because it serves no `modules`. The machine's page shows its
`capacity` parts, its `peak` tests and its `trace` paths on a Tests tab, and the operator's fleet page compares the
probes' parts by site.

Response `200`:

```json
{"protocol_version": 1, "accepted": 61, "duplicates": 0,
 "rejected": [{"line": 12, "error": "schema"}],
 "probe_config": null,
 "agent": {"latest": "0.1.2", "download_url": "https://…", "sha256": "…"}}
```

`probe_config` is non-null only when newer than the envelope's
`probe_config_version`. `agent` is the same object `/v1/version` returns and
may be null.

`sink_url` (additive, 2026-09-25) is the
origin the sink answers at as its own, from its configured public URL, and
absent when it has none. An agent enrolled at another of the sink's names
moves there by itself: its next batch goes to `sink_url` instead, and only
if that batch is accepted there by a sink naming the same `sink_url` does
the agent store the new address (and the same path on it as its dashboard
link). A batch the new address does not take is sent to the stored address
at once and the move waits an hour; nothing is lost and it is not an upload
failure. A `sink_url` that is not an origin, or that steps down from https,
is ignored, and so is one named by an address still on trial. A sink that
changed its name keeps answering on the old one (`SINK_FORMER_URLS`) and
hands a request made there links on that same name, because an agent opens a
download only from the origin it stores.

`dashboard_link` (additive, 2026-10-01) is `renew` while the sink asks
for a new dashboard link and `registered` when the hash the upload carried
is the device's link; see "A replaced dashboard link" below.

`now_on` (additive, 2026-10-08) is where the machine is connected, in the
words its page leads with, for the agent's own window:

```json
"now_on": {"network": "3f9a1c0e7b2d4a61", "kind": "tether",
           "words": "On a phone hotspot · Airtel mobile"}
```

`network` is the fingerprint of the newest minute the sink holds, and the
words are about that network only: an agent shows them while its own
network fingerprint is the same, and its own plainer words otherwise.
`kind` is `provider`, `tether`, `relay`, `vpn` or `unnamed`. Absent when
the sink has no address table to name networks with, when it holds no
minute from the last three hours, and when the newest minute had no
network. Display only; nothing is decided from it.

`badge` (additive, 2026-10-08) is what the device is enrolled with, in the
service's own words ("Enrolled with Example ISP", a household's "Your
home"). Absent from a sink before it.

`install` (additive, 2026-09-16, `design/updates.md`) is
present when the sink wants the newest release it offers this platform
installed without a click:

```json
"install": {"mode": "now", "requested_at": 1757300000}
```

`mode` is `auto` (install on the agent's own schedule: a delay of its own of
up to six hours after first seeing the release, never during a content check,
a failed attempt not repeated for a day) or `now` (an owner or operator
asked; `requested_at` identifies the request, and the agent acts on each
request once). Any other `mode` is ignored, and absence means notify only.
The instruction chooses *when*, never *what*: the release is the one the
agent's own update check finds, verified against the key compiled into the
agent, strictly newer than the running version, downloaded from the enrolled
sink. It is a field of its own rather than part of `agent` because a signed
macOS agent reads its notice from the signed catalogue and ignores `agent`.

The agent reports every attempt as an event line, `kind` `agent-update`,
`ts` = `ended_ts`, no `leg`, with `detail` (at most 480 bytes) one of `installed <version>`
(severity `ok`), `failed <version>: <reason>` (`warn`) or
`refused <version>: updates are turned off on this machine` (`info`). The agent deletes accepted and duplicate lines from its queue;
rejected lines are dropped after being logged, never retried.

Errors: `401 signature_invalid`; `403 device_revoked` (the agent stops
uploading, keeps measuring locally, and shows the state; it retries once a
day in case the revocation is lifted, and since 2026-10-09 a device the sink
stopped by itself for its silence is accepted again on that retry, see
"A removed device" below); `426 agent_too_old` with
`min_supported` in the body (an agent below the sink's floor: it stops
uploading, keeps measuring locally, shows "update required" and retries once
a day); `410 device_removed` with a `reason` (since 2026-10-09, this device
was removed and the request was signed with its own key: the agent stops
uploading for good; see "A removed device" below); `413 too_large` (the agent halves its
batch, and doubles it again after each accepted batch, never past
`upload.max_lines`); `429` with `Retry-After`; `503` with `Retry-After` during
maintenance. The agent honours a `Retry-After` for at most 5 min, and a sink
that answered `429`, `413`, `too_many_days` or a 5xx with `Retry-After` is
reachable: none of those counts toward "sink unreachable". Any other 5xx:
exponential backoff from 5 s to 5 min with jitter, queue kept on disk for up
to 7 days. No refusal costs a record, with one exception: a record longer than
the per-line limit below can never be accepted, so the agent removes it from
its queue without sending it, logs it and counts it where the device's own
panel shows upload health (2026-09-13).

### A replaced dashboard link

`dashboard_link` (additive, 2026-10-01, after a security review found no
way to end a link short of deleting the device; a link has no expiry and
lives until it is replaced) is how a sink
replaces a device's dashboard link. Replacing it ends the old link at once:
every path under its token answers 404, and nothing stored is deleted. From
then on every answer to this device says `"dashboard_link": "renew"` until
the agent registers a new link. The agent mints the token itself, 16 random
bytes in lowercase hex (32 characters, the length the sink's link paths
take), keeps it, and puts its hash in the next envelope:

```json
"dashboard_token_hash": "f10443c589ba299f39a6427c8691f3d18c152a677b9501af8b929268f19e246d"
```

The hash is SHA-256 over `hopsense-dashboard-v1:` followed by the token, in
lowercase hex, the hash the sink has looked links up by since enrolment;
`probe/spec/conformance/dashboard-link.json` pins it, written by the sink
and verified by the agent. The token itself is never sent, so the sink never
holds a usable link. The sink takes the hash only while it asks, and
answers `"dashboard_link": "registered"` whenever the hash an upload carried
is the device's link, including a retry whose first answer was lost; only
then does the agent make `<origin>/d/<token>` its link, on the origin of the
link it held. A hash that is not 64 hex digits, or that another device
holds, is not taken and the sink goes on asking; the agent then mints
another token. A hash sent while nothing is asked, and that is not the
device's link, changes nothing and is answered with no `dashboard_link`;
the agent drops its token and keeps the link it had. An agent before this
(0.1.47 and older) ignores `renew`: its Open dashboard stays dead until it
updates, and the sink asks for as long as it takes.

## `POST /v1/leave`

Added 2026-09-14. The agent leaves this sink: the person at the machine
chose to stop reporting to the account it was enrolled with, for example to
enrol it with another one. Signed with the device's key exactly like
`/v1/ingest` (the three headers, the message over the method, the path, the
timestamp and the SHA-256 of the body as sent). Body, as
`application/json`, uncompressed, at most 1 KiB:

```json
{"reason": "left"}
```

`reason` is required, and `left` is the only value in v1; fields a sink does
not know are ignored, as everywhere in v1.

Response `200`:

```json
{"left": true}
```

The sink stops the device (it is revoked, exactly as an operator or the
household owner stops one) and records the reason beside the stop. A device
that was already stopped, for any reason, gets the same `200` and takes the
reason, keeping the time it first stopped, so an agent that retries after a
lost answer succeeds. After a leave, `POST /v1/ingest` from that device is
refused with `403 device_revoked` like any revoked device's.

Leaving frees nothing by itself: the device's row, and with it its public
key, stay on the sink until the household owner removes the stopped device
from their dashboard, which deletes it and every row it sent. Until then an
enrolment with the same key answers `409 key_enrolled`; after it, the same
key enrols as a new device, into the same account or another. A removed
device no longer exists; since 2026-10-09 a leave retried after its removal
is told so (see "A removed device" below), where before it was answered
like any unknown device. A leave never starts again a device the sink
stopped for its silence.

Errors: `401 signature_invalid` for a bad signature, an unknown or malformed
`X-Device-Id` or a timestamp outside the skew window (one answer, as on
ingest); `410 device_removed` with a `reason` (since 2026-10-09) when the
device was removed and the leave is signed with its own key, which the agent
takes as having left; `400 invalid_request` for a body that is not JSON, has no `reason`
or names one the sink does not record, a `Content-Type` other than
`application/json`, or any `Content-Encoding`; `413 too_large` past 1 KiB;
`429 rate_limited` with `Retry-After`, limited per address before the device
lookup and per device after the signature, from the same budget as ingest.
None of these changes the device.

## `POST /v1/pair`

Added 2026-10-24. An unconnected computer asks whether a home has taken it
in. The person chose "Sign in to connect", the agent opened the browser at
the service's `/home/pair` page with a pairing id, and the agent asks here
with the secret behind that id until the home's owner adds the computer,
the setup is cancelled, or the agent stops asking (after 15 minutes). Not
signed: the secret is the claim, and a sink ignores signature headers on
this route. Body, as `application/json`, uncompressed, at most 1 KiB:

```json
{"protocol_version": 1, "secret": "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff"}
```

The secret is 32 random bytes as 64 lowercase hex characters, drawn by the
agent for one sign-in and held only in its memory. Its pairing id is the
lowercase hex SHA-256 of `hopsense-pair-v1:` followed by the secret,
pinned by `spec/conformance/pairing.json`. The secret goes only here. The
id goes to the page the agent opens, in its fragment:

    https://<service>/home/pair#p=<id>&n=<name>&os=<os>

`n` is the computer's name, percent-encoded UTF-8, at most 64 characters;
`os` is `windows`, `macos` or `linux`. A browser never sends a fragment to
a server, so the id reaches the service only when a signed-in owner adds
the computer (a sink page, not part of this contract). Until then the sink
holds nothing for it.

Response `200`, one of:

```json
{"state": "waiting"}
{"state": "approved", "code": "H7K2-9QWD", "tenant": {"name": "Asha's flat"}}
{"state": "cancelled"}
```

- `waiting`: no home has added this id. An id nobody has seen gets the
  same answer, since there is nothing stored to tell the two apart.
- `approved`: a home's owner added it. `code` is a fresh enrolment code of
  that home, labelled with the name the owner confirmed and valid for ten
  minutes. The agent enrols with it at once, with `POST /v1/enrol` to the
  same service. Answered once: the pairing is gone after it, and asking
  again says `waiting`.
- `cancelled`: a home's owner added it, then the setup was cancelled on the
  home's page or ran out before the agent asked. Answered once too.

The agent asks at most once every 3 seconds. Errors: `400 invalid_request`
(not JSON, no secret, or a secret that is not 64 lowercase hex characters);
`413 too_large` past 1 KiB; `429 rate_limited` with `Retry-After`, limited
per address from the budget enrolment uses; `404 not_found` on a sink that
keeps no homes. A pairing never counts against the enrolment guard's wrong
codes: a secret has 256 bits and cannot be guessed.

## `GET /v1/version?platform=windows&arch=x86_64`

Unsigned. Response:

```json
{"latest": "0.1.2", "download_url": "https://…/HopSense-Setup-0.1.2.exe",
 "sha256": "…", "notes_url": "https://…", "min_supported": "0.1.0"}
```

Linux, Windows and macOS builds without an updater show "update available"
and open `download_url` on click. Signed macOS bundles use the install flow in
[updates](../design/updates.md): from the tray on a click, and
since 2026-09-16 unattended when an ingest response's `install` says so
(see `POST /v1/ingest`); a person can turn that off, and a build without the
update key never installs anything itself. `agent.min_supported` is
present on every ingest response once a release is published; a sink that
enforces it answers an agent below it with `426 agent_too_old` (see the sink
notes), and the agent then keeps measuring locally and retries once a day,
exactly as it does after a revocation.

Updater-capable macOS agents add `updater=1&brand=<compiled-slug>` to this
request, with `platform=macos` and the same `arch` enumeration. The response
shape is unchanged, but comes from the brand-specific signed-update catalog.
No published update returns `{"latest":"0.0.0"}` (optional empty fields may
also be present), clearing a stale notice. Other platforms and requests
without `updater=1` retain the installer catalog. macOS clients using this
catalog ignore installer-version notices on ingest; the existing HTTP 426
minimum-version enforcement still applies. This is backward-compatible with
older sinks, which ignore the additional query parameters.

The separate helper reads a Tauri dynamic manifest from
`GET /updates/<brand>/darwin/<aarch64|x86_64>/latest.json` on the same sink:
`{"version":"0.1.7","url":"https://…/updates/assets/<sha256>","signature":"<base64 Tauri .sig contents>"}`.
The sink also accepts `arm64` as an alias. HTTP 204 means no published update;
HTTP 200 carries at most 16 KiB. The helper accepts only strictly newer stable
versions, with an archive URL under the enrolled sink's own `/updates/assets/`
path; it never follows redirects. Archives are bounded at 128 MiB compressed,
512 MiB expanded and 4096 ordinary files/directories, and verified before the
agent stops. Signature conformance uses `conformance/update-signature.json`,
checked by Rust and Go. The installer catalog and its DMG/EXE endpoints stay
separate from these signed archives.

The Linux agent installs itself from the same kind of feed (2026-09-18):
`GET /updates/<brand>/linux/<x86_64|arm64>/latest.json`, the same manifest and
signature format, naming the release tarball. The agent accepts only a strictly
newer stable version, and an archive URL that is exactly
`<enrolled sink>/updates/assets/<sha256>`; it never follows redirects. It
verifies the signature against the release key compiled into it before
unpacking. It takes only `hopsense-agent` and `hopsense-panel` out of the
tarball, as regular files at most one directory deep (256 entries, 512 MiB
expanded), and runs the new agent's `--version` before replacing anything.
A build without the key reports `notify` and installs nothing.

## A removed device

Added 2026-10-09. A sink now removes
devices: the household owner's Remove and the sink itself
for a stopped device that has not been in touch for a long time (30 days
without contact stop a device; 90, or the sink's own retention if longer,
delete a stopped one). Contact is any signed request, a refused one
included, so a stopped agent that keeps retrying once a day is never
deleted for silence, and a device the sink stopped for its silence is
accepted again on its next signed request other than a leave, when its
household has a free device slot (an ISP's tenant has no cap).

A removed device leaves a tombstone, kept a year: its id, its public key,
when and why. A request signed by that key for that id, on `POST
/v1/ingest`, `POST /v1/leave` or the signed support routes, is answered

```json
{"error": "device_removed", "reason": "owner"}
```

with `410 device_removed`. The `reason` says why: `silent` (removed by the
sink after a long silence), `owner` (the household owner removed it),
`operator` (an operator removed it) or `left` (its agent
left the account and the stopped device was then removed). A sink may add
reasons within v1: an agent keeps one of 1 to 32 characters of `a-z` and
`-` and reads anything else, or none, as a plain removal. A request whose
signature does not verify against the tombstone's key, and any id without
a tombstone, gets the same 401 as an unknown device: only the machine
itself learns that it existed.

An agent that is told this has nothing left on this sink and no way back
with its old identity: it stops uploading for good, says in its panel and
tray that this computer was removed (in the reason's words) and how to
connect it again, and resets its enrolment as a leave does, so that a new
code is accepted. A leave answered this way has left. An agent older than
0.1.63 has no row for the code and would read any 410 as the protocol
retired, so a sink answers a request whose `User-Agent` names such an agent
(`hopsense-agent/<version> (<os>; <arch>)`) with the 401 it always had.

## Sink-side pages (not part of the agent contract)

`GET /d/<token>` is the per-device dashboard the enrol response linked; the
token is a random 128-bit value stored hashed. `GET /healthz` answers
`200 ok` for the operator's monitoring.

`GET /far` (2026-10-17) answers `204` with nothing read or written, for a
far target: an observed `http` instrument whose configuration names this
sink's host and that path, which an agent asks once a minute on a fresh
connection like any other `http` instrument. It is never limited per
address, since a carrier's NAT puts many machines behind one, and an
answered request is not logged.

`GET /home/pair` (2026-10-24) is where a person adds the computer that
opened it to their home, for `POST /v1/pair`. The page reads the pairing
id from its fragment, keeps it in the browser for 15 minutes while the
person signs in, and removes it from the address. A signed-in owner's
"Add this computer" sends it to `POST /api/home/pair`, the only time the
id leaves the browser. That reserves one of the home's slots the way a
setup link does, listed under *Waiting for setup*, where it can be
cancelled.

The operator console is the other family here: `GET /fleet` and the
`/api/fleet/...` routes behind it, with `/fleet/sign-in` signing operators
in (since 2026-09-29 a named operator with a code sent to their email, and
the shared operator token only on a sink with no operator accounts). Nine error codes belong to those routes and to no agent route.
Two were added on 2026-09-09: `503 not_configured` when the sink has no operator token
or no web bundle, and `401 unauthorized` for an API call under `/api/` without
a valid operator cookie. Three came with operator roles on 2026-12-14:
`403 forbidden` for a request the account's role does not allow, and, from
managing the accounts, `409 operator_exists` for an address that already
has one and `409 last_admin` for a change that would leave no admin who sees
every machine. Three came with asking a probe for a capacity test now
(`POST /api/fleet/device/{id}/test/capacity`, 2026-12-14):
`409 test_unavailable` for a machine that does not run the test,
`409 test_pending` while one asked is still waiting, and
`429 test_limit` after three in 24 hours; and since 2026-12-25
`409 test_turned_off` for a machine whose person turned the capacity test
off (the envelope's `modules_said`). Since 2026-09-14 that cookie names a server-side
session with an absolute and an idle expiry, and every write under
`/api/fleet/` (sign-out included) is refused with a 400, error code
invalid_request as above, unless it carries the sink's own `Origin`,
`X-HopSense-Request: 1` and a JSON content type. **An agent never calls these routes**, so it carries
no row for either code, and the conformance test that pairs codes with client
rows scopes itself to this section by name. A code that can reach an agent
belongs above, in the route it is returned by, not here.

## Versioning rules

- The agent sends `protocol_version`, `agent_version` and `spec_version` on
  every request; the sink logs all three per device.
- A sink that no longer speaks a `protocol_version` answers
  `410 {"error": "protocol_retired", "min_protocol_version": 2}`.
- Fields added within v1 are optional and documented here with the date.

## Sink behaviour notes (v1, recorded 2026-09-08 from the first implementation)

Points the text above left open, settled by the reference sink and binding
for v1 from now on:

- An ingest body without `Content-Encoding` is read as plain NDJSON (useful
  for hand testing); any encoding other than `gzip` or `identity` is `400`.
- Limits: 1 MiB compressed, 8 MiB decompressed (32 MiB until 2026-09-14),
  2000 lines, 64 KiB per line. The agent fills a batch with at most four
  times `upload.max_body_bytes` of lines, so a compliant batch stays under
  the decompressed limit; a batch over any of these limits is `413`.
  The per-line limit holds the line and its newline, so the longest record
  accepted is 65 535 bytes; one longer line makes the whole request `413`
  (pinned by `TestTheLongestAcceptedLineIs65535BytesPlusItsNewline`, and by
  `MAX_LINE_BYTES` in the agent).
  Rate limit per device: 12 requests a minute with a burst of 30, `429` with
  `Retry-After: 5`.
- `GET /v1/version` requires `platform` and `arch`; with no published release
  for that pair it answers `404 {"error": "no_release"}` and the agent stays
  quiet.
- `409 key_enrolled` carries the existing `device_id` in the error body so an
  agent that lost its state file can recover its identity.
- A code of the wrong shape answers `404 code_invalid` like an unknown one.
  An unknown `X-Device-Id`, a bad signature and a timestamp outside the skew
  window all answer `401 signature_invalid`: the sink does not distinguish
  them to a caller. The one exception (2026-10-09) is a removed device's own
  request, signed with the key it enrolled with, which is told `device_removed`
  (see "A removed device").
- `on_net` is unknown (`null`) while a tenant has published no prefixes.
- The sink sends `probe_config` on every ingest response until the envelope
  echoes the version it applied; an agent must echo `probe_config_version`.
- Enumerations: `load` is `idle|loaded|mixed`; event `leg` is
  `local|edge|wan|tunnel`; test `kind` is `content|peak`; module `kind` is
  `capacity|trace|peak` and a capacity or peak part's `direction` `up|down`; minute `vpn.type`
  is `wireguard|tailscale|tun|ppp|tunnel` and `vpn.scope` `full|partial`.
- Enrolment codes are 8 characters from a 27-symbol alphabet (38.0 bits),
  stored hashed; the single use and the ten-minute expiry are the real
  protection, not the hash. `spec/conformance/codes.json` pins the
  alphabet, the length, the grouping and what normalisation accepts, and
  both sides are tested against it: two notions of a valid code is how a
  person is told that a good code is bad.
- Transport-level error codes the sink may return on any route, beside the
  route-specific ones above: `rate_limited` (with `429` and `Retry-After`),
  `internal` (`500`), `not_found` (`404`, unknown route), `database` (`503`
  from `/healthz` when Postgres is unreachable). Clients treat unknown codes
  by status class.
- Per-line rejection reasons in `rejected[].error`: `json` (not a JSON
  object), `schema` (a required field missing or of the wrong type), `ts`
  (timestamp outside the accepted range), `kind` (unknown enumeration
  value), `unknown_type` (a `type` this version does not know),
  `envelope_repeated` (a second envelope line).
- The agent's offline queue is retained by each record's own `ts`, not by
  enqueue time: a device whose clock is badly wrong prunes its own queue.
  The sink rejects rows with `ts` more than a day in the future with `ts`.
- `426 agent_too_old` is returned by `POST /v1/ingest` when the envelope's
  `agent_version` is below the published release's `min_supported` and the
  sink enforces it (`SINK_ENFORCE_MIN_SUPPORTED`, on by default). The error
  body carries the `agent` release object. Nothing from that batch is
  stored; the agent keeps its queue, keeps measuring and retries daily.
- The ingest response carries `scored`: how many of this device's minutes
  the sink scored after storing the batch (the batch's own minutes, plus
  earlier minutes a late outage, disruption, band change or check changed,
  back at most 28 hours). Informational. Since 2026-10-14 a batch the sink
  stored is answered 200 whatever its scoring did: what the scoring did not
  reach, or a record older than those 28 hours made wrong, is withdrawn and
  scored by the sink's hourly sweep, so the agent never resends a batch the
  sink already holds (2026-10-14).
- **Accepted record window** (2026-09-09): a record's `ts` must lie in
  `[now − 8 days, now + 1 day]` by the sink's clock; anything older is
  rejected with reason `ts` (the agent's offline queue holds 7 days, so a
  compliant agent never hits the floor). A batch whose minute rows touch more
  than 10 distinct UTC days is refused whole with `400 too_many_days`; the
  agent keeps the queue and sends smaller batches. Both bound how many day
  partitions one device can make the sink create.
- Under load the sink answers `503 overloaded` with `Retry-After` to any
  request beyond its concurrency cap; the agent treats it as a `503`.
  Since 2026-09-14 ingest also answers `503 overloaded` when the memory it
  sets aside for decoding, storing and rescoring batches is spent, having
  stored nothing of the batch, and `429 rate_limited` to a device that
  already has its concurrent ingests in progress (two by default). Both
  carry a `Retry-After` spread over a few seconds; the agent keeps the
  batch and sends it again after the wait.
- Every unauthenticated route (enrolment, version, the pages) is limited per
  client address with `429 rate_limited`; ingest is limited per address
  before the device lookup and per device after the signature.
