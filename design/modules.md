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
- the versions this build runs (`capacity@2`), none for a module listed
  ahead of its release. Such a module says "not in this version yet" and
  refuses `on`, while a no said ahead of it is kept.
- where it runs: the operating systems, and whether only on a server
  install.
- its consent text: what it reads and keeps, what it costs, and where its
  results go. Every surface shows this one text. It ends "Nothing leaves
  this computer unless it is connected to a service that asks for it, and
  you agree.", or for a module that never uploads, "Nothing from this
  leaves this computer."

Six are listed. `capacity` and `trace` are built and run on a server
install only. `kicks` (why the Wi-Fi dropped, [wifi-drops](wifi-drops.md))
is built and runs on every Linux install by its own default. `apps`,
`sockets` and `peak` are listed ahead of their release.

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
  modules a person could consent to: `kicks@1` on Linux, none on a Mac or
  Windows computer, with `capacity` and `trace` for servers only.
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

## What it costs

On an install where the sink serves no module and no local module runs
(a Mac, a Windows computer), the loop asks nothing: the rule is reached
only once a section is on. On Linux `kicks` is in play on every install,
and its rule is asked every ten seconds from the cached choices. Where one is, the choices are cached and read again only after
another process wrote the store (SQLite's `data_version`), looked at no
more than once a second (`modules::switch`). The panel's request file is
looked for once a second, one `stat`. The panel reads the modules when
Settings opens and when the main view opens, never on its two-second
refresh.
