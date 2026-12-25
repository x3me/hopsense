# Updates that install themselves

An official signed build installs the newest release its enrolled sink
offers, on its own schedule or when the machine's owner or operator asks.
The sink chooses *which* of our signed releases and *when*, never *what
code*: the agent installs only an archive signed with the release key
compiled into it. The person at the machine can turn this off, and wins.

Decided 2026-09-16. Before that, nothing installed without a click, and
the click did not come: machines nobody updated by hand sat up to seven
releases behind within four days of releases `[R]`. A machine that is
behind is a measurement defect. It lacks the instruments and fixes of the
releases it missed.

## The decisions

1. **Automatic by default for official builds.** When the sink offers a
   newer release, the agent installs it without a click, under these
   conditions (`agent/src/autoupdate.rs`, `decide`, in this order):
   - only a version strictly newer than the one running;
   - a delay of the machine's own, from zero to six hours after the
     release is first seen (`AUTO_DELAY_MAX_S`, derived from the device
     id by `delay_for`), so a bad build does not reach every machine in
     the same minute;
   - never during a content check, because that minute is a
     measurement;
   - only once the machine has been awake without a break for ten
     minutes (`AWAKE_BEFORE_AUTO_S`). A laptop asleep overnight wakes for
     a minute at a time, and a download started in one of those wakes is
     cut when it sleeps again `[R]`, a laptop on a home Wi-Fi;
   - a failed automatic attempt is tried again after an hour, twice
     (`RETRY_SOON_S`, `RETRY_SOON_ATTEMPTS`), then once a day
     (`RETRY_AFTER_S`). Most failures are a download cut short, which
     an hour later simply works.

   The install costs seconds of unwatched time, which is never charged
   to any leg ([unwatched time](unwatched-time.md)).
2. **Pushed by the owner or the operator.** A sink offers *Update now*
   per machine, and a policy per tenant: `auto` (install on the agent's
   own schedule) or `notify` (say an update exists, install nothing). A
   push always means the latest release this sink offers the machine's
   platform. No older version can be named, so no downgrade can be
   asked for. A request is acted on once.
3. **The trust rule.** The agent installs only an archive that:
   - carries a minisign signature by the release key whose public half is
     compiled into this build (`HOPSENSE_UPDATER_PUBLIC_KEY`; the format
     is pinned by `spec/conformance/update-signature.json`);
   - came from the enrolled sink over HTTPS, with no redirects, and only
     from the sink's own assets path;
   - is strictly newer than the running version;
   - on macOS, also carries the same Apple developer team as the running
     app and passes Gatekeeper.

   So a sink, whoever runs it, can only bring the next version of the
   published agent sooner. In an open repository this is the first
   question about an agent that updates itself (*who can put code on my
   machine*), and it holds only because the key is pinned in the build
   `[I]`. Reproducible builds, so anyone can check that a signed release
   is the published source, are a later promise.
4. **The person at the machine can say no, and wins.**
   `hopsense-agent updates off` (and `on`, `status`) turns automatic and
   pushed installs off. The sink is told on every upload, and its *Update
   now* says "updates turned off on this machine" rather than pretending.
5. **A build without the key stays notify-only.** That is every build
   from source: replacing a person's own build with our binary would be a
   surprise nobody asked for.
6. **Platforms.** macOS first, through its signed helper. Linux second:
   the agent installs itself (below). Windows last: its installers are
   not code-signed yet, and a process that downloads and silently runs an
   unsigned executable is what antivirus heuristics exist to stop `[I]`.
   Until they are, a Windows agent reports `notify` and installs nothing.

## The wire

Specified in `spec/protocol-v1.md`; every part is additive.

- **The agent says what it can do.** Every upload's envelope carries
  `can_update`: `unattended` (an official signed build with its updater,
  enrolled over HTTPS, allowed to install), `notify` (it can only say an
  update exists) or `off` (the person turned updates off). `off` is said
  even by a build that could only notify, because it is the person's
  answer (`autoupdate::capability`).
- **The sink says when.** The ingest response may carry `install`:
  `{"mode": "auto" | "now", "requested_at": <unix s, with now>}`. `auto`
  installs the latest on the agent's own schedule; `now` is an owner's or
  operator's request, and `requested_at` makes each request acted on
  once. Absent means notify only, as every sink before this.
  - It is a field of its own, not part of the `agent` notice, because a
    signed macOS agent reads its notice from the signed catalogue and
    drops `agent` from ingest responses. An instruction put there would
    never reach the platform that can obey it.
- **The agent reports what happened** as an ordinary event, so it reaches
  the machine's event list as well as its status: kind `agent-update`, on
  no leg, a detail such as `installed 0.1.20 unattended`,
  `installed 0.1.20 by hand`, `failed 0.1.20 by hand: <reason>` or
  `refused 0.1.20: updates are turned off on this machine`, at most 480
  bytes (`MAX_DETAIL_BYTES`, under the event detail's 500). A sink that
  does not know the kind rejects the line, and the agent drops it after
  logging: nothing is retried and nothing breaks.

## Unattended and by hand

Every run of an updater leaves its outcome in `update-result.json` in the
state folder, with a `mode`: `unattended` (the schedule, or an owner's or
operator's *Update now*) or `attended` (a person at the machine). The next
agent to start reads it (`autoupdate::take_result`) and reports it. So the
proof that a machine updated itself is an event that says so, not a
version that changed: an install by hand once came forty-four seconds
after a release was registered, before the agent could have seen the
offer, and without the mode nothing could tell the two apart `[R]`.

**A failure the running agent disproves is an install.** The helper on
macOS stops the agent, swaps the bundle and waits for the new one to come
up. A first launch of a freshly replaced app can be slow: one laptop took
460 s `[R]`. If the helper gives up first, it writes "failed" after the
swap succeeded, so the agent that reads the result is the app the
sentence names. `autoupdate::reconcile` turns such a failure, or any
"failed" that names the version reading it, into `installed <version>`
with a note of how long after the helper gave up it was running (seconds
say the helper's patience ran out, minutes say a person started it). The
helper's recovery copies beside the app (`.hopsense-update-*`, holding
nothing but our own previous bundle) are then removed, never while the
helper's lock is held.

## Updates with no window

Decided 2026-09-24, after a person chose Update in the menu on a laptop
and the helper's window sat for 90 s saying "Installing…", then called a
working install a failure, with a Close button that did nothing `[R]`.

- **The menu's Update opens no window.** It sets a request the loop takes
  once (`Shared::request_update`); the loop starts the same signed helper
  the schedule uses, with `--asked`: no window, the same checks, the
  outcome recorded as by hand (`tray/update.rs`, `launch_asked`;
  `updater/src/macos.rs`, `run_unattended`). The loop is the one place an
  install starts from, so one click starts one install.
- **The menu says what is happening**: "Updating to 0.1.x…" from the
  click until the outcome comes back or the agent stops for the install,
  for at most 20 minutes. The new version then says "Updated to …".
- **A run with no window waits up to 15 minutes** for the new agent
  (`UNATTENDED_PATIENCE_S`, 900 s) before calling anything a failure. The
  window's 90 s wait stays only for the window, which nothing opens now.
- **A second run while one installs exits quietly.** A click and the
  schedule starting in the same seconds is not a failure.
- **Only a failure the agent can see speaks**, as a notification: an
  install the person asked for that failed while the agent kept running.
  The helper posts nothing. The result is corrected first (above), so a
  disproved failure is silent.
- **"Check for updates" checks.** With nothing newer known, a click asks
  the sink now through the loop's own version check (`check_version`),
  one a click and never two at once. A newer version is installed as
  *Update and restart* would; nothing newer says "You're up to date"; no
  answer says so in the words of a failed asked install.
- **From a terminal**, `hopsense-agent update` leaves the same request
  for the running agent on macOS and Linux, for a machine with no tray
  icon or reached over SSH (`agent/src/updateask.rs`). It installs
  nothing itself.

## Linux installs itself

Decision 6's Linux half. There is no helper: the agent swaps its own
binaries and the systemd user unit restarts it (`agent/src/linuxupdate.rs`).

**Who may.** `linuxupdate::installable()` is the half about this build and
this machine; `linuxupdate::capable` adds enrolment over HTTPS. All of
these must hold, or the agent reports `notify`:

- an official build carrying the release public key;
- a published architecture;
- run by systemd (`INVOCATION_ID` set) from a unit whose `ExecStart`
  names this binary: the unit `autostart install` wrote, because that is
  who restarts it;
- its directory is its own and writable. No root is involved, and never
  was.

**Installing.**

1. The manifest comes from `/updates/<brand>/linux/<arch>/latest.json` on
   the enrolled sink, and the archive only from exactly
   `<sink>/updates/assets/<sha256>`, with no redirects (`EGRESS.md`).
2. The minisign signature is checked against the compiled-in key, the
   same format and fixture as macOS.
3. Only `hopsense-agent` and `hopsense-panel` are unpacked, as regular
   files, bounded, into a staging directory beside the running ones.
4. The new agent runs `--version` and must name the promised version.
5. Each file is swapped, keeping `<name>.previous`.
6. `update-result.json` is written, then
   `systemctl --user --no-block restart <slug>-agent.service`.

The next agent reports `installed …` or `failed …`. **The menu uses the
same path**: `tray::update::available()` answers `installable()` on Linux,
and a click calls `linuxupdate::launch` with the mode `attended`, so the
schedule's run reads "installed … unattended" and a click "installed … by
hand". Until 2026-09-21 the menu said only *Update available* and opened a
download page, on a machine that was already updating itself on the
sink's schedule; both platforms now read *Update and restart* from a
person's side.

## An agent with no account

Decided 2026-12-24. Until then an agent asked only its enrolled sink
whether a newer release existed, so one that never connected, or that
left its service, stayed on its first version for good.

**With no sink, the brand's update origin stands in for one, for updates
and for nothing else.** The origin is the brand pack's `updates`
(`brand/hopsense.toml`: `https://hopsense.net`), an https origin serving
the sinks' own update paths. An enrolled agent never asks it: its sink
decides which release and when, as above. A brand pack without `updates`
behaves as every build before it.

- **What it asks.** The same feeds a sink serves: the Linux and macOS
  manifests at `/updates/<brand>/<linux|darwin>/<arch>/latest.json`, and
  the archive only from exactly `<origin>/updates/assets/<sha256>`. The
  trust rule (decision 3) holds word for word, with the origin in the
  sink's place: a minisign signature by the compiled-in release key,
  HTTPS with no redirects and only from the origin's own assets path,
  strictly newer, and on macOS the same Apple team and Gatekeeper. The
  origin, whoever runs it, can only bring the next signed release sooner.
  A manifest taken down answers `204`, and the offer is withdrawn.
- **When.** At start, then every six hours plus this install's own offset
  of up to an hour (`autoupdate::check_offset_for`), and on the menu's
  *Check for updates* or `hopsense-agent update`. The loop's existing
  version check does it; there is no timer of its own.
- **What it does with a newer release.** Decision 1, as an `auto` policy
  (`autoupdate::no_account_directive`): the delay of zero to six hours,
  never during a content check, after ten awake minutes, the same
  retries. The delay and the offset come from a random seed made once and
  kept in the store (`autoupdate::seed`), since there is no device id; the
  seed is never sent, and a leave keeps it.
- **The person can say no.** `hopsense-agent updates off` stops the
  installs and the checks too, since nothing would come of them. A check
  the person asks for from the menu or a terminal still asks, as a click
  still installs on an enrolled machine.
- **Windows stays notify-only** (decision 6). It has no feed of its own
  and reads only the version of the Linux x86_64 manifest, never its
  archive: a release is one version on every platform. The tray says an
  update exists and opens the brand website's `/download` page, held to
  the update origin as a sink's installer is held to the sink.
- **The macOS helper is told the origin** (`--origin`) instead of reading
  the enrolment for it, and holds it to the enrolment it finds: an
  enrolled agent's origin must be its sink, and an enrolment made or left
  mid-run stops the install ("Enrolment changed").
- **Leaving** makes an agent with no account: its next check asks the
  brand's origin.
- **On Omarchy's narrow menu** (420 px), the update row of an agent with no
  account takes the place of *Open dashboard*, which can never open
  anything without an account, so Quit stays on screen while a speed
  check runs.

What a request carries is in `EGRESS.md`'s row for the origin: the brand,
the platform and the architecture in the path, the running version in the
User-Agent, and no identifier. The feed is written by a release step of
its own, after the sinks have the release: archives first, manifests
last, so a manifest never names bytes that are not there yet.

## One catch

A machine obeys `install` only once it runs an agent that knows the
field. Every machine in the field when this shipped needed one more
update by hand, to the first release carrying it; after that it should
never be more than a few hours behind `[I]`.

Evidence tiers: `[V]` a primary source · `[R]` our own repository or
measurements · `[I]` inference.
