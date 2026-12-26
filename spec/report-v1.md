# Report files, version 1

A report file is what a person saves from the app to show someone else what
their connection did: an ISP's support desk, most of all, reading it on a
public page that opens the file in the browser and sends it nowhere. It is
written by the agent (or the panel, through the same core code), gzipped,
and never uploaded by the app. It is independent of the measurement protocol
and of `support-v1.md`, whose report it may carry inside it.

Decided with the product owner (2026-09-28): unsigned; read in the browser
only; the last hour by default, 6 and 24 hours offered; the public address
in it, so the reader can tell which ISP each network was; the words written
for the ISP's support agent first, with one line for the customer.

## The file

- Name: `hopsense-report-YYYY-MM-DD-HHMM.json.gz`, local time of the export.
  A reader also accepts the same JSON uncompressed (`.json`).
- At most 8 MiB compressed and 32 MiB uncompressed; a reader refuses more
  before parsing. A day of minutes is about 3.3 MB uncompressed.
- UTF-8 JSON, one object. Numbers are JSON numbers; times are integer Unix
  seconds; durations are integer seconds; latencies are milliseconds.
- Unknown fields are ignored by readers of the same `v`; a reader refuses a
  `v` it does not know.

## The object

```json
{
  "type": "hopsense-report",
  "v": 1,
  "id": "rp_0123456789abcdef0123456789abcdef",
  "exported_at": 1790600000,
  "tz_offset_s": 19800,
  "window": { "from": 1790596400, "to": 1790600000, "hours": 1 },
  "agent": { "version": "0.1.46", "protocol": 1, "spec": "1.3.4", "brand": "HopSense" },
  "platform": { "os": "macos", "os_version": "26.6.2", "arch": "aarch64" },
  "enrolment": null,
  "support": null,
  "summary": { … },
  "now": { … },
  "networks": [ … ],
  "minutes": [ … ],
  "events": [ … ],
  "tests": [ … ],
  "recent": null
}
```

- `id`: `rp_` and 32 lowercase hex digits, random, for referring to the file
  in a conversation. Not a device identity.
- `tz_offset_s`: the machine's offset east of UTC at export. A reader shows
  every time in this offset, labelled, whatever its own zone.
- `window`: `hours` is 1, 6 or 24, and `to - from` is `hours * 3600`.
  `to` is the export minute's start.
- `agent.spec` is the behaviour spec version the agent scored with.
- `platform.os` is `macos`, `windows` or `linux`.
- `enrolment`: `null`, or `{ "provider": "<display name>" }` when the device
  is enrolled with an ISP or a home. Never a device ID, key, token or link.
- `support`: `null`, or a `support/v1` report object exactly as
  `support-v1.md` defines it (category, description, diagnostic events),
  when the file was saved from "Report a problem".
- `summary`, `now`, `networks`: below.
- `minutes`: the stored minute rows whose `ts` is in `[from, to)`, oldest
  first, each exactly as `protocol-v1.md` defines a minute row, with one
  field removed: `network.gateway`, the LAN's own address. `network.public`
  stays (the address the internet saw, its country and Cloudflare's
  datacentre).
- `events`: the events that overlap the window, oldest first:
  `{ "ts", "ended_ts" (null while open), "kind", "severity", "leg", "detail" }`
  as the agent stores them.
- `tests`: the speed checks in the window, oldest first, each the stored
  `protocol-v1.md` test record.
- `recent`: `null`, or `{ "bucket_s": 5, "points": [ … ] }`: the five-second
  points of `recent.json` that fall inside the window (at most the last half
  hour), as `core::recent::RecentPoint` serialises them.

Excluded, as in `support-v1.md`: keys and the device's identity, logs, the
LAN gateway's address, the Wi-Fi network's name, the person's names for
access points and their addresses (read for this computer's own surfaces
only, `design/wifi-names.md`: an event's names are not part of the stored
event this file carries), and anything the agent does not collect.

## `networks`

One entry per network fingerprint seen in `minutes`, most minutes first:

```json
{
  "id": "n1",
  "fingerprint": "a3c4a782b0596708",
  "kind": "private",
  "link": "wifi",
  "minutes": 58,
  "first": 1790596440,
  "last": 1790599940,
  "public": { "ip": "203.0.113.45", "country": "IN", "colo": "BOM", "seen_at": 1790598300 }
}
```

- `id`: `n1`, `n2`, … in this order; `summary.network` names one.
- `kind`: the minute rows' `network.kind`; `link`: their `link.kind` (the
  most common in the network's minutes).
- `public`: the newest `network.public` among this network's minutes in the
  window, or if none, in the 24 hours before it; `seen_at` is that minute's
  `ts`. `null` when the agent never read one on this network. A reader names
  the ISP from `public.ip`; the agent does not.

## `now`

The app's own reading at export, as its panel showed it:

```json
{
  "state": "ok",
  "headline": "Your Wi-Fi is the problem",
  "index": 78,
  "band": "okay",
  "pillars": [ { "name": "Responsiveness", "value": 77, "band": "okay" } ],
  "link": { "kind": "wifi", "rssi_dbm": -63, "band_mhz": 5745, "tx_rate_mbps": 576 }
}
```

`index` and a pillar's `value` are `null` when withheld. `headline` is the
tray's sentence (`verdict.json`).

## `summary`

The agent's reading of the window, for the reader to show as it is. It reads
one network, `summary.network` (the one with the most minutes); minutes on
other networks are a caveat, never mixed into the figures.

```json
{
  "network": "n1",
  "fault": "home-wifi",
  "customer": "The problem was your Wi-Fi, between this computer and your router.",
  "headline": "The problem is inside the customer's home: the Wi-Fi between the computer and the router.",
  "evidence": [ "…" ],
  "check": [ "…" ],
  "ask": [ "…" ],
  "caveats": [ "…" ],
  "figures": { … }
}
```

Every sentence comes from `report-words.json`, filled with the figures, in
the order the rules below give. The reader never rewrites them.

### `fault`

One of `none`, `unknown`, `home-wifi`, `home-network`, `router`,
`past-router`, `isp`, `beyond-isp`, `spread`, `phone`, `tunnel`, `machine`.
The first rule that holds, in this order, over the read network's minutes
(`rules` in `report-words.json` holds every threshold):

1. **`unknown`**: fewer measured minutes than `min_measured_minutes`, or
   than `min_measured_share` of the window.
2. **`phone`**: `tether` set on at least `context_share` of the minutes (a
   phone's hotspot: the mobile connection, not a fixed line).
3. **`tunnel`**: `vpn` set on at least `context_share` of the minutes.
4. **`machine`**: the router probe listed in `blocked` on at least
   `context_share` of the minutes (this computer refusing it).
5. **`router`**: outage events on leg `local` totalling at least
   `outage_min_s` inside the window. If Wi-Fi drops (`disassociate`
   events) cover at least half of that time, the fault is `home-wifi`
   instead: the computer lost the Wi-Fi, not the router.
6. **`isp`**, **`beyond-isp`**, **`past-router`**: outage events past the
   router totalling at least `outage_min_s`: on leg `isp` → `isp`; on leg
   `beyond` → `beyond-isp`; on leg `wan` (no ISP-edge split) →
   `past-router`, which is never called the ISP's alone.
7. **The experience**: the window's per-app verdicts (`core::apps`, from
   the same minutes, the same code the device page uses). If any is below
   `good`, the most common `blame` among those below `good` decides:
   `local` → `home-wifi` on Wi-Fi, else `home-network`; `isp` → `isp`;
   `beyond` → `beyond-isp` with an edge split, `past-router` without. A
   tie, or none of them naming a hop, is `spread`.
8. **`none`**: nothing above held.

### `figures`

The numbers behind the sentences, for a reader to draw:

```json
{
  "minutes": { "window": 60, "measured": 58, "read": 58, "other_networks": 0,
               "tether": 0, "vpn": 0, "captive": 0, "blocked": 0 },
  "outages": { "router": { "count": 1, "seconds": 44 }, "wan": { "count": 0, "seconds": 0 },
               "isp": null, "beyond": null },
  "latency": { "local": { "p50": 4.1, "p95": 48.0 }, "wan": { "p50": 12.0, "p95": 25.0 },
               "isp": null, "beyond": null },
  "loss_pct": { "local": 0.2, "internet": 0.5 },
  "wifi": { "minutes": 58, "rssi_p50": -63, "weak": 12, "fair": 20,
            "drops": 1, "roams": 1, "band_24": 0 },
  "apps": [ ],
  "speed": { "checks": 1, "down_mbps": 88.2, "up_mbps": 41.0 }
}
```

- `minutes.measured`: minute rows in the window; `read`: those on the read
  network; `other_networks`: the rest.
- `outages`: events of kind `outage` on that leg, clipped to the window.
  `isp` and `beyond` are `null` without an ISP-edge instrument.
- `latency`: over the read minutes, the median of each leg's per-minute
  `p50` and the mean of its per-minute `p95` (the statistic the per-app
  verdicts are decided by); `wan` is everything past the router, `isp` and
  `beyond` its split when an edge is seated, `null` otherwise.
- `loss_pct`: the mean per-minute loss of the router leg and of the
  internet leg, in percent.
- `wifi`: `null` off Wi-Fi. `weak`: minutes below −75 dBm; `fair`: from −75
  to −67; the zones of the device page and the panel. `drops`: disassociate
  events; `roams`: roam events; `band_24`: minutes on 2.4 GHz.
- `apps`: the window's `core::apps` verdicts, as they serialise.
- `speed`: the passed content checks in the window on the read network,
  outside any VPN tunnel, with the lower median of each direction; `null`
  when none did (checks through a VPN are left out, matching `apps`).

## For a reader

- Parse the text as data: never render a string as markup.
- Show the times in `tz_offset_s`, and say which offset that is.
- Say, near the top, that the file is unsigned: written by the named app
  version at `exported_at`, not verified.
- Show `summary.customer` for the customer, and the rest for the support
  agent, in the order given.
