# The web check, and one look for every surface

The web check is a page on the HopSense website that tests the connection
a browser is on and answers it the way the app does. It measures with the
agent's methods where a browser allows, scores with the agent's own Rust
model compiled to WebAssembly, and says things in the spec's words. What
only the app can see (the router, the Wi-Fi) is drawn as such. Every
surface, the check included, takes its colours, type and radii from one
file, `spec/look.json`. Decided 2026-10-02.

Tiers: `[V]` primary source · `[R]` our own repository or measurement ·
`[I]` inference · `[D]` decision.

## Decisions `[D]`

1. **One look.** One values file holds the colours, type and radii every
   surface reads: the panel, the tray, the website and the check, and the
   dashboards (*One look*, below).
2. **The same mechanisms.** The check measures with the agent's methods
   where a browser allows, scores with the agent's own code, and words its
   answers from the spec's files.
3. **What a person expects of a web test.** It runs for about half a minute
   and ends in a download and upload figure, latency, jitter, latency under
   load and a score. It does not wait an hour for Reliability or ten
   minutes for a verdict: it has its own evidence rules for one session
   (*Scoring*, below), written into the spec beside the agent's.
4. **The dashboards join the look**, on the same roles.

## What a browser can measure `[R, I]`

| The agent | In a browser |
|---|---|
| Internet leg: ICMP, TCP to the latency pool, QUIC, an HTTP trace, 2 Hz | HTTPS round trips to the same destinations (DNS over HTTPS on 1.1.1.1, 1.0.0.1 and dns.google, the trace on one.one.one.one), listed in `spec/check.json` |
| Router leg, ISP-edge leg, Wi-Fi signal, interface counters, VPN by route | none: a page cannot reach the router or read the interface. This is the app's reason to exist |
| The content check and the spec's `peak` kind | the `peak` kind, on speed.cloudflare.com |
| Loaded latency and bufferbloat (at least 10 samples a half) | the round-trip sampler keeps running during the transfers, on its own hosts |
| The network named from the public address | the address the speed endpoint reports back, named with an address-to-AS table |

The check contacts only the agent's own destinations (`EGRESS.md`).
Nothing it measures is sent to HopSense.

**A round trip in a browser is a new instrument** `[I]`. A fetch on a warm
connection times something a SYN handshake does not: a retransmission
inside the connection reads as delay, not loss, and the browser's own
scheduling adds noise. It was run beside the agent on one laptop before it
was trusted. That run found the page timing every round trip with its own
clock rather than the browser's resource timing entry, which the browser
files only once the body is read. The sampler now reads each body before
judging the probe, and counts how many it had to time itself (zero on real
traffic since) `[R]`.

**A timer is not a measurement** (see
[unwatched-time.md](unwatched-time.md)):

- each probe is stamped with the slot it was due in, and one whose slot
  fired late by more than `slot_slip_max_s` (0.25 s) is discarded, not
  timed;
- a hidden or frozen tab is a seam: samples on either side are not
  compared, and the time between is not watched;
- a probe unanswered after `interval × 2.5 + 1 s` is lost;
- a probe the browser refused (a `TypeError` with no response) is a
  refusal, never loss ([blocked-and-no-network.md](blocked-and-no-network.md));
- an idle answer later than its target's idle median plus 0.9 s
  (`retransmit_margin_s`, the agent's TCP margin) is lost, as the agent
  counts a retransmitted handshake. Before a target has ten idle answers
  such an answer is unclassified, neither latency nor loss, as the agent
  records an unknown handshake;
- a loaded answer is lost only past the lost-after bound, because a
  ten-second peak test can build seconds of queue on a bloated line, and
  counting those as losses would understate the worst lines' bufferbloat.

## Methods

**The round-trip sampler.** Two probes a second (`interval_s` 0.5),
rotating over the four targets in the agent's pool order. Stats are the
spec's `series.stats` per target and `merged_stats` over the targets, both
computed by the model, never in TypeScript. The first ten seconds
(`idle_window_s`) before the speed test are the idle window.

**The speed test** is the spec's `peak` kind (`PEAK_STREAMS` 4,
`PEAK_TARGET_S` 10), with the agent's figures:

1. A first request of 1 kB names the network and times the connection.
2. An estimate pass: one 8 MB stream (the content check's down cap).
3. Download: four streams, each sized to hold the estimate for 10 s
   (rate × 10 s ÷ 4), at least the content check's 500 kB floor, at most
   1 000 MB for the run. The figure is all bytes over first start to last
   end, never a sum of per-stream rates. Every stream that crossed counts,
   and a dead one does not void the figure.
4. Upload: the agent's method ([speed-check.md](speed-check.md)), three
   rounds of two parallel uploads, the median round, each sized from a
   2 MB estimate to hold a third of 10 s, at least 500 kB a stream, at most
   400 MB for the run.
5. Failures are named in `spec/check-failures.json`'s words
   (`down:http-429`, `up:timeout`); a `TypeError` without a response is
   `other`.

`check.peak_sizes` sizes the streams. Mbps is bytes × 8 ÷ seconds ÷ 10⁶,
rounded half to even to one decimal by the model.

## Scoring: one session's evidence

`model/src/check.rs`'s `check.session` turns one session into the agent's
figures, index, per-app verdicts and sentences, with the functions the
agent and the sink already score with. What differs is the evidence, not
the arithmetic:

- **Responsiveness**: `lag_ms` over the session's internet-leg stats, all
  samples, through `responsiveness`.
- **Speed**: the peak run through the absolute curves, scored on its own.
  The app scores Speed from two or more checks in three hours.
- **Reliability**: not scored. What the check watched is said in the app's
  first-hour words ("no dropouts so far · 1 min", `score::watched_words`;
  see [reliability-per-network.md](reliability-per-network.md)). Watched
  time is what the samples cover, never the page's clock: "no dropouts"
  over time nothing measured would reassure without a measurement. Under a
  minute rounds up to "1 min".
- **The index**: `score::index` with Reliability withheld, the one
  function every scorer calls.
- **Per-app verdicts**: the same profiles and anchors (`spec/apps.json`),
  with bases taken from samples instead of minutes: quiet is the samples
  outside the transfers, busy the samples during them, any all of them. A
  basis needs 10 samples (`coverage.min_basis_samples`,
  `MIN_LOAD_SPLIT_SAMPLES`), the rule the ten-minute floor was carried
  over from, in its original unit.
- **Dropouts** are counted as the app counts them: a run of losses across
  every target, once felt (two or more lost over at least 1.5 s,
  `leg::felt`).
- **No router reading, by design.** The path is measured end to end, so
  `verdict.json` has a `check` block, and the tray's `case_of` is not used.

The headline's cases, as `case`, in the order they outrank each other:
`unreachable` (ten probes made, none answered, no transfer crossed),
`blocked` (none answered, but a transfer crossed), `measuring` (under ten
answers), `healthy` (index 80 or more), `speed_low` or `speed_low_upload`
(Speed strictly the lowest pillar; the upload named when its curve scores
lower, so a 200/2 line is not told its speed is low at 200 Mbps), and
`degraded`. No index is published while the case is `measuring`,
`unreachable` or `blocked`: a score from speed alone would mislead. A page
reads `case`, never the headline's words. Every headline is one short
clause; the one explanation that stays (`blocked`'s) comes from
`verdict.json`'s `check.details` and sits behind an (i).

Input the rules cannot read (a round trip below zero, a stream that ended
before it started, a negative watched time) answers `{"error"}`, never a
figure invented in the flattering direction.

## The model in a browser

- `model/` (`hopsense-model`) is the agent's statistics, scores, per-app
  verdicts and leg rules, re-exported by `core` under their old paths.
  Its only dependencies are `serde` and `serde_json`, so it builds for
  `wasm32-unknown-unknown`.
- **One JSON entry point**, `json::call(function, input)`, answers every
  model function by its vector file's name. Core's vector tests and the
  WebAssembly build both go through it, because two decoders of one format
  drift. A missing or mistyped key is an `{"error"}`, never a quiet `None`
  and never a panic; fuzz targets hold it to that. No entry point exists
  without a vector file.
- **The check's four functions**: `check.plan` (`spec/check.json` and the
  spec version), `check.peak_sizes`, `check.failure` and `check.session`,
  pinned by `spec/check-vectors/`.
- **The speed figures' arithmetic** lives in `model/src/figures.rs`, which
  the agent's content check and the web check both call, with the failure
  words and how a figure is said.
- **The ABI is three functions** (`wasm/src/lib.rs`), with no binding
  generator: `alloc(len)`, `call(name_ptr, name_len, in_ptr, in_len)`,
  which returns `(out_ptr << 32) | out_len`, and `dealloc(ptr, len)`.
  Every buffer is a boxed slice, so its length alone says how to free it
  (a `Vec`'s capacity is not promised to equal its length). The release
  profile aborts on panic, so a panic is a trap, never an unwind across
  the boundary.
- **The module is built for size with symbols stripped**: `opt-level = "z"`
  stripped measured 369,167 bytes raw and 144,662 gzipped, against 453,095
  and 156,711 as first built `[R]`.
- `wasm/tests/vectors.mjs` runs every stateless vector in `spec/vectors/`
  and every case in `spec/check-vectors/` through the WebAssembly build.

## One look

`spec/look.json` maps roles to dark and light values: the ground, surfaces,
lines, text steps, the verdict colours (good, worth a look, bad,
unmeasured), the leg colours (past the router, a VPN), two font stacks and
the radii. Roles, not hues: `ok` is the verdict's good, not "green".

- **The panel's values are canonical.** The panel changes only with an
  agent release; the website and the dashboards redeploy at once. The four
  roles the app lacked were added: `surface` and `surface-2`, `ok-strong`
  and `warn-strong`. The fonts and the card radius are the website's,
  because the panel has no single sans role.
- **Generated, never copied.** A generator (`gen-look.mjs`) checks the file
  (every colour a six-digit hex in both themes, an error that names the
  role) and writes `spec/look.css`: `--hs-<role>` custom properties,
  `--hs-font-sans`, `--hs-font-mono` and `--hs-radius-<name>`, in a dark
  `:root`, a `prefers-color-scheme: light` block and a
  `[data-theme='light']` override. CI regenerates it and fails on a diff.
- **Each surface aliases, never copies.** The panel's stylesheet imports
  `look.css` and maps its own long-standing names onto `--hs-*`; its
  screenshots were byte-identical after the move. The tray's icon reads its
  colours at compile time, so the mark never does file I/O, and a drift
  test holds them to `look.json`. The website and the check carry a copy
  held by a drift test.
- **The same elements, drawn the app's way** on every surface: the score
  gauge (the tray icon's shape), the path (this machine, router, ISP,
  internet, the legs coloured by verdict), pillar rows, the facts row and
  the per-app verdict rows.

**The figures behind the colours** `[R]`, as WCAG 2 contrast:

- `ok` as words on white is 4.18:1, under the 4.5:1 of WCAG AA, so words
  use `ok-strong` (`#327446`, 5.64:1).
- Light `warn` was a brown that read badly in a large fill. It became an
  amber-orange, darkened about 3 % to `#d37406` so the tray's 16 px mark
  keeps WCAG 1.4.11's 3:1 on a light menu bar (3.10:1 there, 3.35:1 on
  white; the first pick was 2.95:1).
- Amber words need 4.5:1, so `warn-strong` (`#b45309`, 5.02:1 on white) is
  their role in light, and `warn` itself in dark.
- `ink-3`, the faintest words that must pass, is at least 4.94:1 on every
  ground in both themes.
- Category colours on charts stay at least 0.03 in OKLab from every verdict
  and leg role, so a series never reads as a verdict.

## Not in this phase

Loss over UDP; a check with a leg to an ISP's own server; a report file
from a check; name-lookup timing through our wildcard zone.
