# HopSense probe

Open-source internet-quality probe: splits the Wi-Fi leg from the ISP leg, hop by
hop, on Windows, macOS and Linux, with an SDK for mobile apps. This directory is
the whole of the public repository; it must build and make sense on its own.

The measurement model began as a port of the Linux reference implementation,
[Nexthop](https://github.com/x3me/omarchy-nexthop) (`nexthopd` 0.2.26): the
two-leg split, the instrument bench, outage arbitration on the probe stream,
RFC 3550 jitter, the Lag fold and the anchor tables. That release, with the
corrections in `spec/reference-patches/` (some taken from later releases,
some our own), generates the behaviour spec and golden vectors in `spec/`:
the origin of the model rather than a target, and what holds this Rust core
and the server-side scorer to the same verdicts.

## Layout

- `core/` — `hopsense-core`, the Rust crate: probing (`probe/`), the rolling
  window and statistics (`series`, `merged`), the bench (`bench`), outage
  watches and arbiters (`leg`), absences and the dying gasp (`away`),
  scoring (`score`, `load`), the minute row
  (`minute`), the network fingerprint (`fingerprint`), local history and the
  upload queue (`store`, SQLite), device identity (`identity`, Ed25519) and
  the wire protocol (`wire`), plus the platform layer (`platform/`).
- `agent/` — `hopsense-agent`, the desktop daemon: `run` (with a tray icon
  on every platform, `--headless` without), `enrol`, `status`, `live`,
  `doctor`, `report`, `mcp`, `autostart`, `brand` and the rest under
  "Running the agent"; `installer/` holds the Inno Setup script and the
  privacy text; `brand/` the build-time brand packs.
- `panel/` — `hopsense-panel`, the details window, its own workspace: the
  whole model at a glance, read from this machine's own state, shipped
  beside the agent.
- `updater/` — `hopsense-updater`, the macOS helper that fetches a signed
  update from the enrolled sink and installs it, its own workspace, shipped
  in every Mac bundle.
- `skills/` — the skill that goes with `mcp`, for AI assistants, compiled
  into the agent and installed by `hopsense-agent skill install`.
- `model/` — `hopsense-model`, the scoring model core re-exports: the
  statistics, the bench, the leg arbiters, the index and its pillars, the
  per-application verdicts. Pure (no clock, file, socket or thread), so it
  also builds for WebAssembly.
- `wasm/` — that model compiled to WebAssembly behind one JSON entry point
  (`wasm/README.md`), its own workspace.
- `spec/` — `behavior-spec.json` (every tuning number, generated from the
  reference), `vectors/` (golden vectors), `protocol-v1.md` (agent ↔ sink).
- `EGRESS.md` — every destination the agent can contact, held to the
  sources by `core/tests/egress.rs`.
- `responder/`, `sdk/` — later phases; neither exists yet.

## Build and test

```
cargo build
cargo test          # unit tests, spec constants, and every golden vector
cargo clippy --all-targets
```

The details window (`panel/`), the macOS update helper (`updater/`) and
the WebAssembly model (`wasm/`) are Cargo workspaces of their own: build and
test each with `--manifest-path <dir>/Cargo.toml`, or from its directory.

The WebAssembly build runs the same vectors through its JSON entry point, in
Node with no dependencies, from this directory:

```
rustup target add wasm32-unknown-unknown   # once
tools/build-wasm.sh                        # writes wasm/dist/hopsense_model.wasm
node wasm/tests/vectors.mjs
```

Windows builds cross-compile with the `x86_64-pc-windows-gnu` target (rustup +
mingw-w64) or natively with MSVC; the Windows-only modules are `probe/icmp_windows.rs`,
`platform/win.rs` and the DPAPI half of `identity.rs`. The macOS-only module is
`platform/macos.rs`, built and tested on a Mac.

The tools under `tools/` are development tooling, never shipped:

- `gen-vectors.py` and `check-vectors.py` write and prove `spec/` against
  the Python reference implementation, from a checkout of it in
  `reference/nexthop` (`spec/README.md`, "Regenerating", says which commit
  and patches);
- `gen-third-party.py` writes `THIRD-PARTY-LICENSES.txt`, and with
  `--check` fails when the lock files and that file disagree (run
  `npm ci --omit=dev` in `panel/web` first);
- `build-wasm.sh` and `gen-check-vectors.sh` build the WebAssembly model
  and regenerate the web check's vectors;
- `windows-check.ps1` is the diagnostic run on a real Windows machine
  (`agent/TESTING-WINDOWS.md`).

## CI

`.github/workflows/ci.yml` runs on every push to `main` and every pull
request, on GitHub-hosted runners with no secrets: formatting, clippy and
the tests of every workspace on Linux (x86_64 and arm64), Windows (cross
and native) and macOS; the details window's browser tests and a check that
its committed bundle is what its sources build; the third-party notices;
the WebAssembly model against the vectors; the Windows installer and the
macOS bundle, both unsigned; and the golden vectors against the reference
implementation, regenerated and diffed. Releases are built and signed
outside this repository, from the same source.

## Building on macOS (developer build)

```
xcode-select --install                      # once: the command-line tools
curl https://sh.rustup.rs -sSf | sh         # once: rustup
cargo build --release                       # in probe/
./target/release/hopsense-agent enrol --code XXXX-XXXX --sink http://<sink-ip>:8080
./target/release/hopsense-agent run         # from Terminal, in the foreground
```

Run it from Terminal: Terminal-launched tools are exempt from macOS Local
Network privacy, a LaunchAgent is not. The app bundle's own LaunchAgent
(see "Running the agent") is subject to it, and its menu offers **Allow
router access…** when the router probe is refused. The dependency stack is
the same on every platform (bundled SQLite, rustls with the platform
verifier), so nothing beyond the command-line tools and rustup is needed.
The macOS compile gate is a real Mac (CI runs it on a self-hosted runner);
a cross `cargo check` from Linux stops at the C build scripts of those
dependencies and is not a gate. State lives in
`~/Library/Application Support/HopSense`, the log in
`~/Library/Logs/HopSense/agent.log`. A plain `http://` sink is accepted only
on this machine or the local network (loopback, RFC 1918, link-local, IPv6
ULA) and is logged as unencrypted.

## One line, Linux and macOS

```
curl -fsSL https://hopsense.net/install.sh | sh
```

Every service serves `agent/packaging/web-install.sh` at `/install.sh` with
its own address written in, and a setup page gives the same line with its
code (`… | sh -s -- XXXX-XXXX`). It downloads from that service, checks the
SHA-256 and the release signature (on Linux using an installed agent,
`minisign`, or a capable `openssl`, refusing to install if none can verify
it; on macOS also pinning the Apple Developer ID team and notarization),
recommends connecting the computer and
asks for its setup link (yes by default; no leaves it measuring on its own),
offers WebKitGTK on Linux, and never needs root. Run it again to update a
computer that is not connected; a connected one updates itself.
`hopsense-agent uninstall` takes it off again: it asks first, leaves the
service and keeps the history unless told otherwise.

## Installing on Linux

Linux is a supported platform. The release publishes
`hopsense-<version>-linux-x86_64.tar.gz` with the agent (tray included),
the details window (`hopsense-panel`), `install.sh`, both licence texts
and the notices of the third-party software inside:

```
tar xzf hopsense-<version>-linux-x86_64.tar.gz
cd hopsense-<version>-linux-x86_64
./install.sh                                  # no root; ~/.local/bin, a systemd user unit, a launcher entry
~/.local/bin/hopsense-agent enrol --link <the setup link from your dashboard>
```

`install.sh` copies both binaries and runs `hopsense-agent autostart
install`, which writes `~/.config/systemd/user/hopsense-agent.service`
(bound to the graphical session, restart on failure), the desktop entry
that opens the panel, and the icon set under `~/.local/share/icons`, then
enables and starts the unit. `autostart remove` takes all of it out
(`uninstall` does that and deletes the program too);
`autostart status` says whether the unit is enabled and running. When
there is no user manager in the session, `install` writes the files, says
so and exits 0, because the files are what the next graphical login needs.
`XDG_CONFIG_HOME` and `XDG_DATA_HOME` are honoured.

The panel is a WebKitGTK 4.1 window; the agent needs nothing from the
desktop. `install.sh` names the package for Arch, Debian/Ubuntu and Fedora
when it is missing. The bare `hopsense-agent-<version>-linux-x86_64` asset
is the same agent for headless installs.

## Running the agent

```
hopsense-agent run                      # measure; tray icon on Windows, macOS and Linux (--headless to skip it)
hopsense-agent enrol --link https://sink.example/e/XXXX-XXXX
hopsense-agent enrol --code XXXX-XXXX --sink https://sink.example
hopsense-agent status                   # identity, enrolment, queue depth, update notice
hopsense-agent live                     # the current snapshot, JSON (the agent's own file)
hopsense-agent stream [live] [recent]   # for a program: `<key> <json>` lines on change (spec/local-v1.md)
hopsense-agent query --window 24h [--resolution minute|hour]  # the history's rows, JSON
hopsense-agent events --window 24h      # the events of a window, JSON
hopsense-agent tests --limit 24         # the newest speed checks, JSON
hopsense-agent doctor                   # what this machine can measure, JSON
hopsense-agent mcp                      # answer an AI assistant over stdio, read-only
hopsense-agent skill install|remove|status
hopsense-agent report [--hours 1|6|24]  # save a report file of the last hour; nothing is sent
hopsense-agent enrolled                 # exits 0 when enrolled, 3 when not
hopsense-agent unenrol                  # leave the service (also `leave`); local history stays
hopsense-agent update                   # update now: asks the running agent (macOS, Linux)
hopsense-agent updates on|off|status    # whether signed updates install without asking
hopsense-agent open                     # the details window, starting the agent first (Linux, Windows)
hopsense-agent uninstall                # leave, stop, and take the program off
hopsense-agent autostart install|remove|status
hopsense-agent brand [--iss]            # the compiled-in brand pack
```

`support collect`, `preview` and `send` are under "Reporting a problem".

`stream`, `query`, `events` and `tests` are the local read interface, a
versioned contract for a program on this computer that shows the
measurements (a status bar, a widget, a script): `spec/local-v1.md`, with
every document in `spec/conformance/local-v1/` and the reasons in
`design/local-interface.md`. `live` prints the agent's own file, which
changes between releases; these do not, within a version. While a
`stream` runs the agent writes its reading every two seconds and the half
hour every five, as it does while the details window is open.

`mcp` is a Model Context Protocol server on its own standard input and
output, so an AI assistant on this computer can be asked about the
connection: its tools are `status`, `history`, `events`, `speed_checks` and
`report`, read from this machine's history and live reading, and
`run_speed_check`, which asks the running agent for a speed check the way
the panel's button does. It opens no socket and contacts nothing, and it
writes nothing but that request; what it answers, the assistant passes to
wherever its model runs. For Claude Code:
`claude mcp add -s user hopsense -- hopsense-agent mcp` (on macOS the program
is `/Applications/HopSense.app/Contents/MacOS/hopsense-agent`, on Linux
`~/.local/bin/hopsense-agent`); every other assistant's line is at
https://hopsense.net/ai-agents.

The code can also be entered without a terminal: while the agent is
unenrolled its menu carries **Enter link or code**. On macOS that is a
dialog, which takes the code or the whole enrolment link, offers whatever
is on the clipboard already, asks for the server when a code comes without
one, and enrols on the spot — the running loop picks the new identity up
and starts uploading without a restart. Windows and Linux have no such
dialog (Win32 has no stock input box), so there it opens the details
window's **Connect**, and the agent enrols the same way; the Windows
installer's own page also takes the link or the code, or "Not now".
Without the details window, `enrol` above is the way.

A code is eight characters from an alphabet with no two characters that
can be misread for each other, shown as two groups of four. Hyphens and
spaces are ignored and case does not matter, so `H7K2-9QWD`, `h7k2 9qwd`
and the whole link all mean the same thing.

On Linux the tray is a cargo feature, `tray-linux`, and the published
binary is built with it. It speaks StatusNotifierItem over D-Bus directly
(through `ksni`), so it needs **no system libraries at all**: no GTK, no
`libappindicator`, nothing to install. The feature exists so a headless
build can leave the D-Bus stack out (`cargo build --release` without it);
with no session bus or no host listening, the tray build logs one line and
stays headless, and it keeps running. It sets `ItemIsMenu`, so a primary
press opens the same menu the other platforms show, and it carries the
same tooltip Windows does.

To check it by hand in a bar that hosts StatusNotifierItems: run
`hopsense-agent run`, press the icon once (the menu opens), press again
(it closes), and confirm the properties the host reads:

```
NAME=$(busctl --user list | grep -oE 'org.kde.StatusNotifierItem-[0-9]+-[0-9]+' | head -1)
busctl --user get-property "$NAME" /StatusNotifierItem org.kde.StatusNotifierItem ItemIsMenu
# b true
```

The tray shows a dot in the state colour (ok, degraded, outage, no data),
a tooltip with the state line and the current lag, and a menu: Open
dashboard, Pause 1 h / Resume, Update available (opens the download page
in the browser) or, where the build installs its own updates, Update and
restart (see "macOS and Linux updates"), an About line, Quit. Autostart
is a Task Scheduler logon task on Windows (no administrator rights; the
72-hour limit, AC-only and stop-on-battery defaults are cleared, restart
on failure), a LaunchAgent on macOS
(Background Task Management may ask the user to allow it in Login Items),
and a systemd user unit on Linux (see "Installing on Linux").

Every `content_check.interval_min` (default 60) the agent measures speed:
it downloads over four streams and uploads zeros in three rounds of two
parallel uploads, reporting the rounds' median. Each stream is sized from
the best this network has shown (the higher of its newest check and its
30-day 90th percentile) to run about 1.5 s, between 0.5 MB and a cap (8 MB a
download stream, 2 MB an upload), so a check moves 2–32 MB down and 3–12 MB
up, the caps on the first check on a network. On a server-mode install
(`autostart install --server`) the caps are 100 MB a download stream, as
requests of at most 8 MB on one kept-alive connection, and 125 MB an
upload: at most 400 MB down and 750 MB up a check. It records the
probes' latency during the run, and skips the check on metered or tethered
links, during an outage, and while a Wi-Fi association is still settling
(at most ten minutes of waiting). On Wi-Fi the minute row carries RSSI,
band, width, link rates and PHY where the platform gives them without a
location permission (Windows: the realtime connection-quality opcode,
falling back to the classic percentage signal; Linux: `iw`; macOS:
CoreWLAN, which gives no receive rate); reassociations and sustained rate
drops become events.

## When the machine goes away

A machine that stops reporting owes the sink a reason: without one, an
overnight sleep, a crashed agent and a real outage all arrive as the same
thing — nothing. The agent persists a heartbeat as it runs, so when it comes
back (or starts again) it can say exactly how long it was gone, and it sends
that as an `away` event. Where the platform gives it a moment's warning
before sleep or shutdown (macOS `IORegisterForSystemPower`, Windows
`PowerRegisterSuspendResumeNotification`, and a stop signal everywhere) it
also records *why*, hard-bounded so that nobody's laptop takes visibly longer
to close. Losing that costs the reason and never the interval.

The other half is arbitration. On resume the world reappears all at once, and
a laptop whose radio takes ten seconds to reassociate must not be reported as
an outage on its provider's network; no connection event may open for a
minute after a return, and none may be dated inside that window. An `away`
labels a gap and never fills one: a minute inside it is still an unmeasured
minute, and nothing is scored, interpolated or coloured because of it.

## Brand packs and the installer

`agent/brand/hopsense.toml` is the default pack, compiled in by
`build.rs`; `HOPSENSE_BRAND=<name>` picks another `agent/brand/<name>.toml`,
or `HOPSENSE_BRAND_FILE=<path>` a private pack (which may carry a default
sink), which is how a white-label build is made. HopSense is the one name
everywhere since 2026-09-25; the tests use a made-up second brand, Acme. `agent/installer/hopsense.iss` builds a per-user Windows installer
(`PrivilegesRequired=lowest`, into `%LOCALAPPDATA%\Programs\<Brand>`) with a
privacy page and an enrolment page that takes the link or the code; CI
uploads `HopSense-Setup-<ver>.exe`. **Unsigned
in this phase**: SmartScreen warns, the certificate is a lead-time item.
`agent/TESTING-WINDOWS.md` lists what only a real Windows machine can verify.

State lives under `$XDG_STATE_HOME/hopsense` (Linux), `%LOCALAPPDATA%\HopSense`
(Windows), `~/Library/Application Support/HopSense` (macOS): the identity
(private key, 0600 or DPAPI-wrapped), `history.db`,
`departure.json` when the agent has been told the machine is about to go, and
`agent.log` (5 MB × 3; on macOS under `~/Library/Logs/HopSense`). While it runs
the agent also writes `live.json` and `recent.json` (the last half hour in
five-second points, for the panel's chart), with the marks its readers leave
to have them written more often: on Linux in memory, in
`$XDG_RUNTIME_DIR/hopsense` (else `/run/user/<uid>/hopsense`), when that
folder is this user's alone; in the state folder on Windows and macOS, under
a `--state-dir` of one's own, or when the runtime folder cannot be trusted
(`hopsense_core::statedir::live_dir`, `design/local-interface.md`).

Local history is kept for seven days. Before enrolment the upload queue keeps
three days of lines (4,320 minute rows plus events), oldest dropped; after
enrolment queued lines survive up to seven days offline. A minute in which no
leg produced a sample is not a row: the first row comes after a full minute of
measurement. A sink URL of plain `http://` is accepted for local development
only and logged as unencrypted at enrol and at start.

## What it measures, and what it never does

- ICMP to the default gateway (the Wi-Fi leg), a pool of ICMP and TCP-handshake
  instruments on the internet (the two best are scored), and optionally ICMP
  to an address inside the ISP's network that the sink hands down at
  enrolment. Two probes a second per seated instrument.
- Every probe is tagged with whether the link was busy, so latency under load
  is separated from idle latency without generating traffic.
- Minute rows carry per-leg percentiles, jitter, loss, the load tag, the
  link kind, and a salted fingerprint of the network — never the SSID, the
  BSSID, addresses, hostnames, or anything about the user's traffic.
- The agent never binds a listening socket, installs only updates signed by
  the release key compiled into it, and talks to exactly one sink, over
  HTTPS, with signed requests. Every destination it can contact is in
  `EGRESS.md` (the gateway, the instruments in its probe config, the speed
  check's host, the sink and the DNS servers among them), and
  `core/tests/egress.rs` holds the sources to that list. Nothing else.

## Honesty rules (kept from the reference, they cost real bugs to learn)

A figure is `None` rather than invented. A result wrong in direction is
withheld, never clamped to the flattering side. A leg that stops answering
while something beyond it still does is *quiet*, not down. The all-lost
scoring sentinel is never shown as a measurement.

## Licence

Licensed under either of

- the Apache License, Version 2.0 (`LICENSE-APACHE`), or
- the MIT License (`LICENSE-MIT`),

at your option. Contributions are taken under the same two licences: see
`CONTRIBUTING.md`. How the project is run, and how a pull request lands, is
`GOVERNANCE.md`.

The software HopSense is built from is listed in
`THIRD-PARTY-LICENSES.txt`, each package with its licence and the texts it
carries. The file travels with every copy: in the Linux tarball, in the
Mac bundle's `Contents/Resources` and in the Windows install folder. It is
generated (`tools/gen-third-party.py`), never edited.

### macOS and Linux updates

Signed macOS bundles include a separate updater, and the Linux agent
installs its own update; either takes the release only from the enrolled
HTTPS sink, and only one signed by the release key compiled into the build
(a build from source has none and keeps the notice). The tray's **Update
and restart** (on macOS, the updater's **Install and restart**) downloads
the signed archive and replaces the program, then resumes the same agent
and state directory. An update the sink asks for (an owner's or operator's
*Update now*, or an automatic policy, after a delay of this machine's own)
installs without asking unless `hopsense-agent updates off` says
otherwise. Windows keeps the update notice and the browser download. The
panel stays offline.

## Decision records

The rules that need more than a comment are written up in `design/`
(index: `design/README.md`): each note states the rule, its reasons and its
numbers, and code cites the note. Notes and comments tag how a claim is
known: `[V]` verified against a primary source, `[R]` measured on our own
machines, `[I]` inferred, and a decision by its date. Where no note covers a
subject, the comment carries its own reason.

## Reporting a problem

Open the app’s details, choose **Report a problem**, describe what happened and
select the last 1, 6 or 24 hours. Prepare locally and inspect the exact report.
Save a JSON copy to Downloads, or explicitly agree to send it to your assigned
sink. If the app cannot start, the same collector is available from the CLI:

```sh
hopsense-agent support collect --description "The app stopped during a call" --output report.json
hopsense-agent support preview --file report.json
hopsense-agent support send --file report.json --consent
```

Collection does not require enrollment or initialize agent state. Reports
contain selected diagnostic categories and available status, never raw log text,
keys, network names or memory dumps. Your description is included as written;
do not put passwords or enrollment codes in it. An optional minimal Rust panic
record does not cover every kind of crash. The sink retains a sent report for
seven days; your dashboard can delete it sooner. An unenrolled device or an
older sink can still save a report to attach through your home dashboard.
