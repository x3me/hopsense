---
name: diagnosing-with-hopsense
description: Use when someone asks about their internet connection, Wi-Fi, speed or a speed test, dropouts, outages, a frozen video call or their internet provider, and HopSense's tools (status, history, events, speed_checks, report, run_speed_check) are available.
---

# Diagnosing a connection with HopSense

HopSense measures this computer's connection in legs: this computer to its
router, past the router, the whole trip. Answer from its tools, one network at
a time, with figures copied as the tools give them. A stretch nobody measured
is unknown, never "fine".

## Where to start

| The question | Read |
|---|---|
| How is it now; why is the score low | `status`: its `speed` says which checks the figure came from |
| Did it drop; what happened | `events`, then `report` for 1, 6 or 24 hours |
| At a time ("around 11:30") | `history` with `bucket` 1m from 15 minutes before to 15 after, and `events` for the same window |
| Over days; Wi-Fi or provider | `history` for the span, `events`, and the answer shape below |
| A fresh speed test | Speed checks, below |

## Answer per network

A laptop moves between networks; only the person's home line says anything
about their provider. Name every network by its id and kind ("n7, a router
over Wi-Fi"). Call one "home" only after reading a 7-day `history`: the home
line is the "a router" network with the most minutes there, unless the person
names another. The network this computer is on now is not "home" by being
current.

Answer "this week" and "Wi-Fi or provider" in this shape:

1. **The home line**, so found: its problems by leg.
2. **Other networks**: one line each, by kind and id ("a phone's hotspot, n4").
3. **What was not measured**: `away` stretches and coverage gaps.

Each event names its `network`: count and quote events per network, and an
event without one under none. A phone's hotspot, a VPN, a sign-in page and an
`away` stretch are never the provider's doing. On a hotspot, the router leg
is the phone's link, not the home Wi-Fi.

## Whose fault

- Router leg bad: the Wi-Fi or the home network.
- Router leg clean and past-router bad: "past your router", the provider or
  beyond. Say "your provider" only when the `isp_*` figures are present.

## Speed checks

The agent checks about once an hour by itself, never over this computer's own
traffic. Each check moves tens of megabytes and fills the line, and the speed
service limits checks per address. So:

- Run `run_speed_check` once, when the person asks for a fresh measurement.
- Never schedule, loop or repeat checks ("every 10 minutes" included): run one
  now, and say the hourly checks will appear in `speed_checks`.
- The Speed figure is the lower middle of this network's newest checks
  (`speed.rule` in `status`): never call it stale.

## Quoting

- Take each figure from the row of the minute you name. Copy channel arrows,
  signal values and durations from the event's own text.
- Count events by listing them, not by eye.
- Times are this computer's clock; give the offset when writing for someone
  else.

## Writing to the provider

Times with the offset, how long each lasted, the evidence ("the router
answered throughout"), what to check (line, ONT, session), and placeholders
for the account number and the full public address: the tools give only its
first two parts.
