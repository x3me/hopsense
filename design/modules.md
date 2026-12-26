# Measurement modules, and the person's switch

A module is a measurement beyond the always-on probes, built into the
signed agent and never touching the index, its pillars, Speed or the
per-app verdicts. No module is loaded at run time, and every destination
one reaches is declared in `EGRESS.md` before it ships. Until 2026-12-25
only the sink switched a module on, and only on a server install. Since
then the person at the computer decides too, and their off wins
`[D, 2026-12-25]`.

The code is `core/src/modules.rs` (the manifests, the rule, the choices
and the panel's files), `agent/src/modules/` (the loop's half and the
command line) and `panel/src/modules.rs` with `web/src/Modules.tsx` and
`web/src/ToldLine.tsx`.

## What each module is

Each module has a manifest compiled into the agent (`MANIFESTS`):

- `local`: a person may turn it on with no sink asking.
- `class`: `light` (under 1 MB an hour, reads nothing private), `data`
  (moves real data) or `private` (reads other programs' activity).
- `upload`: `never`, or `asked` (sent only while the sink's section has
  it on, past the gate below).
- the versions this build runs (`capacity@3`), none for a module listed
  ahead of its release. Such a module says "not in this version yet" and
  refuses `on`, while a no said ahead of it is kept.
- where it runs: the operating systems, and whether only on a server
  install.
- its consent text: what it reads and keeps, what it costs, and where its
  results go. Every surface shows this one text. It ends "Nothing leaves
  this computer unless it is connected to a service that asks for it, and
  you agree.", or for a module that never uploads, "Nothing from this
  leaves this computer."

Six are listed, all built. `capacity` and `trace` run on a server install
only. `kicks` (why the Wi-Fi dropped, [wifi-drops](wifi-drops.md)) runs on
every Linux install by its own default. `peak` (the peak test, below) is
built on every platform and is off until someone turns it on. `apps` and
`sockets` (apps using the network and timing as they see it,
[apps](apps.md)) run on Linux and are off until the person or the Nexthop
plugin's defaults turn them on. A module listed ahead of its release
would say "not in this version yet"; none is now.

## Who decides, and who wins

The person's choice for a module is `on`, `off` or none yet. It is kept in
the store's meta as `modules.choice.<name>`, beside `updates_allowed`. A
plugin's default is an `on` in its name (`nexthop`), written only where
there is no choice. `hopsense_core::modules::decide` applies the rule in
this order:

1. **The person's `off` wins** everywhere, a server install included. It
   overrides the sink's section and any default, and nothing but that
   person's own `on` reverses it, as with `updates off`
   ([updates](updates.md)).
2. **The person's `on`** runs a `local` module whatever the sink says. A
   module that is not local still needs the sink's section, because its
   settings come from there.
3. **The plugin's `on`** counts as an `on` in its name, for a local
   module.
4. **The sink's `on` with no choice.** On a server install it is enough.
   On a person's computer a `light` module follows it, while a `data` or
   `private` module waits for the person ("waiting for you").
5. Otherwise the module's own default (`kicks` is on for every install),
   else off.

**Uploads have a stricter gate than running.** A result leaves the
computer only when it is enrolled, the sink's section has the module on,
the module is `upload: asked`, and it is on by the person, by a server's
section, or, for a light module, by the sink's section. Rule 4 is a light
module's consent, since it reads nothing private and moves next to
nothing. An `on` in the plugin's name or by a module's own default never
sends anything, so a sink that asks later still needs the person's yes.

The rule is pinned row by row in `core/src/modules/tests.rs`.

## What the sink is told

- `modules` on the envelope: every version this install could run if
  asked, whatever the person chose. On a person's computer that is the
  modules a person could consent to: `peak@1` everywhere and `kicks@1` on
  Linux, with `capacity` and `trace` for servers only. A module whose
  results never leave the computer (`apps`, `sockets`) has no section a
  sink could serve, so it is not named (`Manifest::advertised`).
- `modules_said`: for each module the sink serves, the person's answer,
  `on`, `off` or `waiting` (`spec/protocol-v1.md`). A sink shows `off` as
  "Turned off on this machine". Nothing is said about a module it did not
  serve: a module on locally is not the sink's business.

## The surfaces

- **The command line.** `hopsense-agent modules` lists each module's
  state, who set it and its cost, and `--json` prints the local-v1
  document (`spec/local-v1.md`, *`modules --json`*), reading only.
  `modules on <name>…` prints the consent text and asks `y/N`; without a
  terminal it needs `--yes`. `modules off <name>…` takes effect at once.
  There is no `reset`.
- **The panel's Settings.** A row for each module this install has: a
  switch, one clause, the consent text behind the (i). A module the sink
  asks for and that waits reads "Your provider asks for this", and one the
  plugin turned on reads "On with Nexthop". The panel writes
  `modules-request.json` (`id`, `name`, `on`), and the agent takes it,
  keeps the choice and answers in `modules-result.json`. A request no
  agent takes within ten seconds is withdrawn. The panel still talks to
  nobody.
- **The Omarchy plugin** runs `hopsense-agent modules on|off <name>
  --yes` and, on its first run on the agent, `modules defaults nexthop`.
  That writes an `on` in its name for each of its four modules this
  install could run that has no choice yet, never over one, and keeps the
  first run's time. Run again, it changes nothing that has a choice, so
  the plugin may run it at every start and pick up a module a later
  release builds. `by: nexthop` sets precedence and is not authority: any
  program running as this user could write it. The safeguard is that it
  never uploads.
- **Told once.** Until `modules told nexthop` runs, the document's
  `defaults` has `told: false` and a `line` ("Apps, socket timing, the
  peak test and Wi-Fi drop reasons are on, as in Nexthop."), built from
  what is on in the plugin's name. A new `on` written by the defaults asks
  for the person to be told again. The plugin's panel and HopSense's main
  view show the line from the same flag, with *Turn off* (to the switches)
  and an (i) with each module's consent text, so a person sees it once on
  whichever they open first.

## The peak test

The line's speed at its peak, measured only when someone presses for it
(`core/src/peak.rs`, `agent/src/modules/peak.rs`, `peak_cli.rs`).

- **On means available, never scheduled.** With the module on, the panel's
  ⋯ menu has *Run a peak test*, `hopsense-agent peak` presses from a
  terminal (and waits to print the figures; `--no-wait` returns at once),
  and a plugin may run that command. Nothing runs until one of them
  presses. Off on a plain install; on under the Nexthop plugin's defaults.
- **What a press is.** One download part, then one upload part, each on
  four connections for about ten seconds, with the capacity module's
  engine (`core::capacity`) to `speed.cloudflare.com`, the speed check's
  host: kept-alive connections, download requests of at most 8 MB, every
  byte on the wire counted. Each part is its own run, so the upload's
  allowance is what the day has left once the download has settled.
- **The caps**, compiled in, which no service widens: at most 400 MB down
  and 200 MB up a press, three presses an hour and 1.5 GB a day, the day
  turning at this computer's midnight. They are kept in the store's meta
  (`peak::Ledger`), so a restart forgets neither the hour nor the day, and
  each part's allowance is charged before it starts, so a process that ends
  mid-part leaves it charged. A part starts only once its charge is
  written: a store that refuses the write runs nothing ("Not run: the
  day's allowance could not be kept."), and the capacity module's daily
  allowance holds the same rule (a part not started records `unkept`). A
  ledger that cannot be read back as one starts its day afresh rather
  than stopping every later day: the one way a day can pass its cap,
  traded for availability. A press past a cap runs nothing and is told
  which cap and when it lifts ("Three peak tests an hour at most: the next
  can run at 14:05.").
- **The speed check's rules.** Never on a metered link or a phone's
  hotspot: refused at once. A press waits for an outage, a sign-in page,
  a pause, a running speed check or module, or a network, saying which,
  at most ten minutes. Through a VPN it runs, and each part names the
  tunnel as a check does. A guard that stops it (the network or the VPN
  changed, the computer slept, measuring paused, the test turned off)
  is named on the part it cut off and on the upload it kept from starting.
  Its minutes are our own traffic (load tag `check`), so they stay out of
  the per-app verdicts and the drain, and no speed check starts under it.
- **The press and its answer.** A press is `peak-request.json` (`id`,
  `at`, `from`) in the state folder, written whole, claimed by renaming,
  read bounded and never through a link, and never honoured two minutes
  after it was written. The answer is `live.json`'s `modules.peak`: whether
  it runs and which part, what a press waits for, the newest press's
  figures, and the last press's `outcome` with its id and the sentence a
  person is told. That object is there only while the module is on, which
  is how the panel knows to offer the button (`spec/local-v1.md`).
- **Never Speed.** Each part is a `module` record of kind `peak`, kept in
  the history's module results and never as a test row, so Speed, a
  line's normal, the index and a report file never read it. The local
  contract's `tests` lists a press as one entry of kind `peak`. It leaves
  the computer only past the upload gate: enrolled, the service's `peak`
  section on, and the test on by the person's own choice; a plugin's on
  keeps it here (`spec/protocol-v1.md`, *Module*).

## A capacity run asked for now

A provider's *Run a test now* reaches a server install as a one-shot
(`capacity@3`, 2026-12-25): beside capacity's schedule, the sink serves
`once`, an id and an `until` (`spec/protocol-v1.md`, *The `modules`
section*). Until then it served a fifteen-minute schedule while a request
was open, and an install that could reach the speed host but not its sink
kept that schedule, bounded only by the day's allowance. A one-shot holds
no matter what the sink does next:

- It runs once, as soon as the module's guards allow, at any hour: the
  schedule's window does not hold it, and every other guard does.
- Only while this computer's clock is before `until`, and within an hour
  of it; past `until` it is ignored, whether or not the sink was reached.
- Never twice. The ids run or given up are kept in the store's meta
  (`modules.capacity.once`, the sixteen latest by `until`), and a run
  starts only once its id is written, as a part starts only once its
  allowance is. A store that cannot be read runs none; a list in it that
  is not one gives that one-shot up and is written afresh.
- A guard that skips a scheduled run for its interval (a metered link, the
  day's allowance spent) gives a one-shot up for good.
- Its run is the schedule's last: the next scheduled run comes `every_min`
  after it, so a press adds one run and never brings another close behind
  it. Each of its parts carries the id (the `module` record's `once`),
  which is how the sink knows the request was met.

The code is `agent/src/modules/runner.rs` (`Onces`) and
`Daemon::maybe_module_run`; the rule is pinned in
`agent/src/daemon/tests/capacity.rs`, a probe cut off from its sink
included, and the sink's half by `spec/conformance/capacity-once.json`.

## What it costs

On an install where the sink serves no module and no local module runs,
the loop asks little: the rule is reached for a server's module only once
a section is on. The peak test is local on every platform, so its rule is
asked once a second from the cached choices, and while it is on the loop
looks for a press, one `stat` a second; a press in flight is a thread of
the capacity engine's for its twenty seconds or so, and none otherwise. On Linux `kicks` is in play on every install,
and its rule is asked every ten seconds from the cached choices, as is
the rule for `apps` and `sockets`; while either is on, the system's table
is read every 3 s while the programs are on screen (the window's Apps
view, a `stream apps`) and every 30 s otherwise ([apps](apps.md), *What
it costs*). Where one is, the choices are cached and read again only after
another process wrote the store (SQLite's `data_version`), looked at no
more than once a second (`modules::switch`). The panel's request file is
looked for once a second, one `stat`. The panel reads the modules when
Settings opens and when the main view opens, never on its two-second
refresh.
