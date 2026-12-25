# A sign-in page is not the internet

A probe reply proves a packet came back, not what sent it. HopSense calls a
network a sign-in page (a captive portal) when something answers its
probes **and** two fetches in a row of the trace page cannot prove the real
internet answered. While it is, the tray, the panel and the device page say
"Sign-in required", and the index and Reliability are withheld.

The rule is a port of the reference implementation's `CaptiveWatch` and
`trace_verdict`, with one departure: the reference keeps its index under a
portal, and HopSense withholds it. Decided 2026-09-19.

Tiers: `[V]` primary source · `[R]` our own code, tests or measurements ·
`[I]` inference.

## The case `[R]`

A laptop on an aircraft's Wi-Fi, not signed in, for 42 minute rows:

| | |
|---|---|
| Router pings | 110–116 sent a minute, 100 % lost |
| Internet leg | p50 10–12 ms, p95 65–93 ms, loss ≤ 3 % |
| Index | 76–94, state `ok`, "Your connection is fine" |

Ten milliseconds to the internet from an aircraft is not the internet: a
satellite or air-to-ground link is 100–700 ms. The aircraft's gateway
answered the pings itself and its proxy completed our TCP handshakes. The
lookup instrument said nothing, by design: lookups arm on a network only
after they have answered there once, and on a portal they never do.

## The check: one fetch, four verdicts

`core/src/reach.rs`: one fetch of `trace::TRACE_URL` through the content
check's own transfer (its 5 s budget and 4 KiB cap), to a host the content
check already contacts, so no second destination learns the address.
`trace_verdict(body, unresolved)` is pure:

- `Open`: the body parses as a trace with an address. The only positive
  claim.
- `Intercepted`: something else came back.
- `Silent`: nothing came back (a transport error).
- `Unresolved`: the name did not resolve.

Honest limit, the reference's: `Intercepted` needs a portal serving a 200
over a certificate valid for the host, which is rare, so most portals read
`Silent`. The decision counts both against `Open`; only the label differs.

The same fetch is where the public address comes from (`proof`).

## The decision

`agent/src/captive.rs`, `CaptiveWatch`, pure but for the fetch:

- **Both halves.** Something is answering the probes (an instrument heard
  the internet in the last 6 s) and the check is not `Open`. Probes
  answering with no check is the state that read as healthy. A failed check
  with nothing answering is an outage, which the leg arbiters already
  handle; calling it captive would put a sign-in prompt in front of a
  person whose line is down, so nothing answering drops the suspicion.
- **Not explained by names** (`explained_by_names`). `Unresolved` on a
  network where names have resolved, or while a lookup failure is open, is
  DNS, not a portal. `Silent` while a lookup failure is open is DNS too.
  `Intercepted` is never explained. `Unresolved` on a network where names
  never answered *is* captive: a portal that blocks DNS does so from the
  moment you join.
- **Two strikes** (`CONFIRM_AFTER` = 2) confirm, because one failed fetch is
  a failed fetch. An `Open` answer clears them.
- **Cadence.** A check on every new network and whenever the internet comes
  back (`request()`, which bumps a generation so an answer to a question no
  longer asked is dropped); every `CHECK_EVERY_S` (30 s) while the last
  answer was not proof; every `RECHECK_OPEN_S` (1 h) once it was. A check
  unanswered after `INFLIGHT_MAX_S` (20 s) reads as silence.
- **Never awaited.** The fetch runs off the loop through a ticket; `tick`
  starts a check when one is due and collects it on a later tick.

## What it changes

- **State.** The live state is `captive`, above `local-down`, `wan-down`
  and `dns-failing`, because it explains them: on a portal the gateway
  often refuses pings and something answers for the anchor, so "router
  unreachable" and "internet fine" are artefacts of one interception.
- **Index withheld** in `score_now`, and Reliability with it, as while the
  router probe is refused ([blocked-and-no-network.md](blocked-and-no-network.md),
  section 3). The store leaves these minutes out of the watched ones
  (`core/src/store.rs`), and a sink's scorer does the same with the
  reason `captive.withheld`.
- **Event.** An interval `captive` (severity `warn`, on no leg, like
  `dns-failing`) opens at the first confirmed tick and closes when the
  verdict opens, the network changes, or sight is lost (the seam rule,
  [unwatched-time.md](unwatched-time.md)).
- **Wire.** The minute row carries `captive: true` when the state was
  captive at its flush, absent otherwise (`core/src/minute.rs`,
  `spec/protocol-v1.md`); `live.json` carries `reach { verdict, captive,
  checked_ts }`.
- **Words** (`spec/verdict.json` 1.6.0, the `captive` block): the tray's
  line "Sign-in required", the tooltip "Sign-in required since {since}:
  this network answers for the internet", the amber ring-and-dot mark the
  lookup state uses (a gate, not a fault). The panel's headline is the
  tray's line, its note comes before the lookups note, the index shows as
  withheld with the reason, and the path marks nothing, because nothing on
  it is wrong.

## Why withhold, where the reference keeps the index `[I]`

A result wrong in direction is not a result. A sign-in gateway's 10 ms
averaged into a fleet's figures would score whoever runs the network on
a page that is not their line. The minutes stay stored and drawn; only
the score is withheld, with its reason.

## Tests

- The decision table, the reference's cases: both halves needed; two
  strikes; `Open` clears; `Unresolved` explained where names answered and
  captive where they never did; `Silent` explained by an open lookup
  failure; `Intercepted` never explained; nothing answering drops the
  suspicion; a stale generation's answer is dropped.
- `trace_verdict`: a trace body, a portal page, an empty body, unresolved.
- The loop: a gateway refusing pings with a proxy answering for the anchor
  reads `captive` after two checks, withholds the index, opens the event
  and marks the minute; an `Open` answer closes it; a network change
  resets; a real outage never reads captive.
- The tray, the panel and a sink say the spec's words; the conformance
  fixtures carry the minute field and the event kind.
