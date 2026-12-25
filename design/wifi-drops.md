# Why the Wi-Fi dropped

A change of access point, or a stretch with no Wi-Fi, is only a fact: the
computer was on one radio and then on another, or on none for a while.
Whether this computer moved on, the access point pushed it off, or the
link fell over is three problems with three owners: a laptop that roams,
a router that kicks, a driver or a radio that drops. The `kicks` module
(`kicks@1`, 2026-12-25) says which, on Linux, and puts it on the event the
agent already writes. The code is `core/src/kicks.rs` (the frames, the
rule and the words), `core/src/platform/nl80211.rs` (the parser),
`core/src/platform/linux.rs` (`MlmeListener`), `agent/src/modules/kicks.rs`
(the loop's half) and `agent/src/linkwatch.rs` (the events). The rules are
Nexthop's (`linkevents.py`, `LinkWatch._blame`) `[R]`.

## What is read

The kernel reports every deauthentication and disassociation frame this
computer sends or receives on `nl80211`'s `mlme` multicast group, with the
frame itself: its sender, its receiver and its 802.11 reason code. It
reports the authentication and association that follow too. `iw event`
reads the same group without privilege `[R]`. The agent opens its own
generic-netlink socket, asks the kernel for the `nl80211` family and the
id of its `mlme` group, and joins it:

- a frame of type management and subtype deauthentication or
  disassociation is kept as its sender, its receiver and its reason code;
- a successful authentication or association response, a connection made
  (`CONNECT` with status 0) or a roam the driver did itself (`ROAM`) is
  the next association landing, and goes to the newest frame still
  waiting for one;
- anything else on the group is passed over. A forged frame the kernel
  refused comes as another command (`UNPROT_DEAUTHENTICATE`) and is never
  read.

The frames sit in memory, at most 64 of them. Their addresses are compared
with the access point the link reading holds and then dropped with the
frame: no address is stored, published or sent.

A multicast subscription is a kernel socket, not a listening network
socket. Nothing outside this computer can reach it; it carries only what
the kernel says about this computer's own Wi-Fi.

## Who ended it

When the link watch records a `roam` or closes a `disassociate`, it asks
for the newest frame about the access point it last read, from the time
the link was last seen up, with two seconds' slack:

1. **The access point as the sender is a kick** (`by: ap`).
2. **This computer as the sender, the next authentication within a
   second, and no disconnection confirmed, is a roam it chose**
   (`by: this-computer`). Linux's mac80211 sends that frame from inside
   the call that starts the next authentication, so the delay is
   milliseconds `[R]`.
3. **Anything else this computer sent is a drop** (`by: link`): a lost
   link is followed by a scan first, so its delay is seconds. A confirmed
   disconnection (the gap rule's five empty readings) is never a roam,
   however quick the follow-up.

No frame found is no cause: the event says what it said before. A frame
about another access point, or older than the window, explains nothing.

## What is said

The reason code's words are `spec/wifi-reasons.json`, one entry a code,
each with its meaning in IEEE Std 802.11-2020 (the Reason Code field,
9.4.1.7) and Linux's name for it `[V]`. Three codes mean different things
by who sent them (3, 4, 8: the access point leaving, inactivity, leaving
the network; this computer leaving, losing the beacons, leaving the
network), and the sender's own words win. A code with no words is said by
its number.

- The history keeps Nexthop's sentence on the event and the cause beside
  it (store v5's `cause`): `Kicked by the access point (reason 4:
  inactivity) · rejoined another access point after 3 s · channel 36 →
  149`, or `Disconnected · 12 s · dropped by this computer (reason 4:
  beacon loss)`. A roam this computer chose keeps the roam's own
  sentence. No event kind is added, so every tally of roams and
  disconnections keeps working.
- `events --window` (`spec/local-v1.md`) carries the cause as `cause`
  (`by`, `reason`, `reason_text`).
- The panel's row says who in its sentence, and the reason behind its (i).
- The wire carries the plain sentence always, and `cause` only past the
  upload gate (below). A sink says the words from its own copy of the
  table, never from text the agent sent.

## Who decides

The module is `light` and `local`, and on by its own default on every
Linux install ([modules](modules.md), rule 5). The person's `off` stops it
within ten seconds: the listener's thread ends and its socket closes, and
the frames it held are forgotten. A pause stops it too, at once. The rule
is asked at most every ten seconds, and at once after a choice or a
configuration arrives.

The cause leaves the computer only past the stricter gate: the sink's
section has `kicks` on (`modules.kicks`, `{"enabled": true}`, protocol
`kicks@1`), and the module is on by the person, by a server's section, or
by that section itself on a person's computer, which is a light module's
consent. Its own default and the Nexthop plugin's `on` never send it. A
household service serves no sections, so a household's causes stay on the
computer.

## Where it runs

- **Linux.** As above.
- **Windows** `[I]`: `WlanRegisterNotification`'s disconnection notice
  gives a reason without privilege, but it is Windows's own
  `WLAN_REASON_CODE`, not the 802.11 code. A later step, with its own
  table.
- **macOS** `[I]`: CoreWLAN gives no reason. Not planned.

The manifest lists Linux only, so elsewhere the module is "not on this
system" and the loop asks nothing.

## What it costs

One socket and one thread while it runs, the thread blocked in `poll` on
the socket and on an `eventfd`: it wakes only when the kernel has a
notice, or when the module stops. No timer, so a quiet Wi-Fi costs no
wakeup. Each datagram is read into one 16 KB buffer, at most 16 notices a
datagram. The loop's side is the rule asked every ten seconds (the
person's choices are cached, read again only after another process wrote
the store) and one lookup in the frames for each roam or disconnection.
Off, there is no thread and no socket.

## Measured

On a laptop on a quiet home Wi-Fi (Linux 7.2, Intel CNVi Wi-Fi), 2026-12-25,
the listener alone in a release build over 180 s
(`the_listeners_own_cost_over_a_few_minutes`, run by hand): **0 wakeups
(voluntary and involuntary context switches of its thread), 0 clock
ticks of CPU, 0 notices** `[R]`. The kernel's table showed the socket in
the group (`/proc/net/netlink`, the live test), so the quiet is the
group's, not a missed subscription. Off, there is no thread to measure.
What a busy Wi-Fi costs is one wakeup a notice: a roam is two or three.

## Not yet

- A kick from which the computer came back to the same access point
  within the gap rule's five seconds makes no event, as before: nothing
  changed between two readings. The frames say it happened; saying it
  would be a new event, and a decision.
- Over several links at once (Wi-Fi 7), a frame may carry the access
  point's one address for all of them rather than the link's, and then
  explains nothing.
