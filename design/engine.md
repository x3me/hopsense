# Nexthop's engine

The Nexthop plugin for Omarchy shows its measurements in its own panel
and bar widget. Its measurements are this agent's, built as an engine of
its own: `brand/nexthop-engine.toml`, published as
`nexthop-engine-<version>-linux-<arch>`, run by the plugin as a child of
its shell, headless, and shown nowhere else. A Nexthop user installs one
thing, the plugin, and never a second desktop product beside it.
Decided 2026-12-28.

Tiers: `[V]` primary source · `[R]` our own measurement or code · `[I]`
inference · `[D]` decision.

## The pack `[D]`

- **`name = "Nexthop"`.** Every word the engine says with a name in it
  says Nexthop (below).
- **`slug = "nexthop-engine"`**, so the state folder is
  `~/.local/state/nexthop-engine` and the live files are in
  `$XDG_RUNTIME_DIR/nexthop-engine` (`statedir.rs`). Never `nexthop`: the
  plugin's earlier engine keeps its history in `~/.local/state/nexthop`,
  in a schema of its own, and this agent opening a `history.db` there
  would add its own tables and columns to it, then fail on what it found
  `[R]`. That history stays where it is, untouched.
- **`updates = ""`, no `home_services`, no `default_sink`, no
  `website`.** The engine never asks for a release: the plugin pins a
  version and its digest and installs it on a press. No Connect is
  offered and no link is shown, since there is no window of ours to
  offer them in.
- **Unenrolled by default, not local only.** An engine uploads nothing
  until it is enrolled, and nothing in it or its plugin enrols it; but
  the command line still can (`nexthop-engine enrol`), and an enrolled
  engine uploads its signed minutes to that service like any agent. A
  HopSense the plugin shows instead keeps its own enrolment and uploads
  if it is enrolled.
- **`engine = true`** (below), and **`yield_to`**: HopSense.

`build.rs` holds every pack to three rules: an engine is built for Linux
only, an engine has no update origin, and only an engine gives way. A
test holds every pack in `brand/` to the same rules.

## What `engine = true` does `[R]`

- **`run` is headless**, with `--headless` or without: no tray icon and
  no menu, whose words would be HopSense's.
- **It writes no login item, autostart unit, desktop entry, icon or bar
  pin.** `autostart install` (with `--server` too), `open`, `uninstall`
  and `skill install` are refused, exit 2, in its own name ("Nexthop's
  engine starts only when Nexthop starts it…"). The start-time mends of
  a unit and a desktop entry, and the skill's refresh, are not run.
- **Bound to its program** with `run --with-parent` (below).
- **The tray icon is not offered** (`settings::TRAY_ICON_HERE`), so
  `live.json`'s `settings.tray_icon` is null and `settings set
  tray_icon` is refused, as on macOS and Windows.
- **It never updates itself.** With no update origin an agent with no
  account asks nobody ([updates](updates.md)); an enrolled one could
  only notify, since the Linux self-install needs the systemd unit that
  `autostart install` writes, and an engine writes none.

Everything else is the agent as it is: the same probes, scoring, store,
local interface (`spec/local-v1.md`, [local interface](local-interface.md)),
modules and desktop notifications, the last under Nexthop's name. The
build carries the tray feature for NetworkManager and the notifications,
not for a tray.

## One agent measures a computer `[D]`

Two agents on one computer measure one line twice, and their speed
checks and peak tests meet on it, each reading the other's traffic as the
line's. So the engine gives way to this user's HopSense agent
(`yielding.rs`):

- **What "runs" means**: HopSense holds `agent.lock` in its own default
  state folder, the lock every agent takes so that one agent runs per
  folder. A recent `live.json`, a binary on the `PATH` or a pid in a file
  all outlive an agent; a lock does not.
- **Asked by trying it**: a shared `flock`, tried without waiting and let
  go at once, the one question about a lock the kernel answers whole.
  - A running HopSense, which holds its lock for writing, never notices:
    the try fails at once. Only a HopSense *starting* in the microseconds
    the try holds the lock is turned away ("already running", exit 3),
    and its systemd unit starts it again 5 s later. At one try a minute
    and one before each heavy start, that is about one start in tens of
    millions.
  - The pid in the lock file is for the record only: an agent that has
    taken its lock and not yet written its pid, or failed to, is held.
  - A `flock` meets only another `flock`, so a POSIX byte-range lock on
    the same file is never read as HopSense's.
  - The kernel's table of locks (`/proc/locks`) was read instead, so as
    never to take the lock, until the review of 2026-12-28. It is read a
    page at a time (4 KB reads here), so a longer table is no snapshot:
    with another program taking and letting go of 200 locks, it missed a
    held lock in 13 of 2000 reads `[R]`, a false "free" that a loop test
    also caught under the full suite. The try is never wrong that way.
- **Nothing of HopSense's is created, changed or followed.** Its lock is
  opened for reading only, never created and never through a link; a
  folder that is not there stays not there.
- **At start**, after the engine has taken its own lock, so "another
  engine runs" (3) is always said first and the two answers never mix.
- **While running**, once a minute, on a thread of its own: when HopSense
  has started, the engine stops its loop as a signal does, within a
  minute and a half-second tick. A watch whose thread cannot start
  stops the loop before it runs (exit 1): an engine never measures
  unwatched.
- **Just before heavy work**, again: a speed check, a peak test's part
  (the upload too) and a capacity run ask first, so none starts beside a
  HopSense the minute's watch has not seen yet. A press that finds it
  says "Stopped: Nexthop was closing."
- **It says why.** One log line, an exit status of its own, and a record
  the plugin reads. A start that goes ahead removes the record.
- **HopSense is unchanged.** It does not know the engine exists.

The plugin never starts the engine beside a running HopSense either; the
yield is what keeps the promise when HopSense starts later. It narrows
the overlap, and does not close it: HopSense starting during a check
the engine has already begun measures beside it until the check ends or
the next minute's watch stops the engine. Zero overlap would need both
agents to ask, and HopSense does not ask about the engine; that would be
a change to HopSense of its own.

## Bound to its program `[R]`

`run --with-parent`, which the plugin passes, binds the engine to the
process that started it (`parent.rs`). When the shell dies abruptly, as a
crash or a kill does, nothing asks the engine to stop, and an orphan
would go on measuring: it would hold its lock against the next shell's
engine, and measure beside it once its folder was removed.

- **At start**, before the lock and before anything is written but one
  log line, the parent must be the one named: the plugin passes the
  shell's own pid, `--parent-pid <pid>` (which needs `--with-parent`).
  A shell that died before the engine first looked leaves it adopted by
  init or by a subreaper such as the user's service manager, whose pid
  is above 1, stays put and opens a good pidfd: taken for the parent, it
  would keep an orphan measuring. So `getppid` must be the named pid
  before the pidfd is opened and again after it; otherwise the engine
  ends with 5, having taken no lock and measured nothing. The same rule
  holds where no pidfd can be had. Without `--parent-pid` (an older
  plugin) `getppid` is taken as the parent, and one that is init ends
  the start with 2.
- **While running**, a thread waits on a pidfd of that parent
  (`pidfd_open`, Linux 5.3), waking only when it ends, whoever adopts the
  engine then: init, or a subreaper such as the user's service manager.
  The loop stops as a signal stops it, and the engine ends cleanly,
  letting go of its lock, so the next shell's engine, an updated build
  or not, starts at once with nothing to clean up. Where a pidfd cannot
  be had, `getppid` is asked every 2 s instead.
- **The process, not its thread.** `PR_SET_PDEATHSIG` signals when the
  thread that started the child ends, which a shell starting the engine
  from a worker thread would turn into a stop for no reason; the pidfd
  is of the process.
- **Started directly.** A wrapper that does not `exec` the engine is its
  parent, and outlives the shell: the plugin's launcher `exec`s.
- **A watch that cannot start** stops the loop before it runs (exit 1),
  as the yield's does.

### Exit statuses

| Status | Meaning | The plugin |
|---|---|---|
| 0 | stopped as asked (a signal), or its parent ended | — |
| 1 | could not start the measurement loop, or a watch | restarts, with backoff |
| 2 | a setup error, a refused command, or no parent left (no `--parent-pid`) | — |
| 3 | another engine holds this folder's lock | waits, then starts again |
| 4 | gave way to HopSense (`EXIT_YIELDED`) | does not restart; offers HopSense |
| 5 | the parent named by `--parent-pid` is not its parent (`EXIT_PARENT_GONE`) | never retried by that shell, which is gone; logged once |

An engine turned away by another engine's lock says so once for each
holder, as a warning (`lock-busy` in its state folder notes the pid it
told of; a start removes it): its program retrying through a shell
reload's overlap is expected, and an error line for each retry was not
an error.

### `yielded.json`

In the engine's state folder, mode 0600, written whole (`atomic.rs`):

```json
{"v": 1, "to": "HopSense", "slug": "hopsense", "pid": 4242,
 "at": 1767000000, "when": "start"}
```

`to` and `slug` name the agent it gave way to, `pid` is the one its lock
names (null when it names none), `at` is in Unix seconds, and `when` is
`start` (it did not start) or `running` (it stopped). Additive keys
only, as for the local interface.

### What it costs `[R]`

The yield: one wakeup a minute on a 128 KB stack, one check before each
speed check, peak part and capacity run, and each check 8 µs with
HopSense running and 5 µs with no HopSense lock file (57 µs while it
read `/proc/locks`), on a 2024
laptop in a release build (`yielding::tests::cost_of_one_check`). The
parent
watch: a 64 KB stack blocked in `poll`, no wakeup until the parent ends.
No thread and no check at all in
a build whose pack names nobody to give way to, which is HopSense's.

## Words `[R]`

What the plugin shows comes from the local interface, the tests' and
peak's words, `report --text`, the desktop notifications, the command's
errors and its log. Each names the agent by its brand, and a command by
the name it was started by (`config::command_name`, `nexthop-engine`
once the plugin has renamed it):

- the notifications' application name, `--version`, the text report's
  first line, the busy lock's message: the brand's name, as before;
- a press stopped as the agent closed: "Stopped: Nexthop was closing.";
- a history that cannot be read: "This computer's Nexthop history cannot
  be read.";
- the peak test's hint;
- the `--help` of every command, rewritten as the command line is built
  (`main.rs`, `rebrand`): the brand where it says HopSense, the command
  where it says `hopsense-agent`; HopSense's own build is not touched;
- an unenrolled start's log line hints at `enrol` only for a brand with a
  service to connect to (home services or a default sink), and is
  information, not a warning, for one without;
- the tray icon's refusal names no brand.

Still HopSense's, and reached by no call the plugin makes:

- the report file (`report` without `--text`), read at HopSense's report
  page: its words are `spec/report-words.json`'s;
- `mcp`'s tool descriptions; the skill that goes with them is refused;
- the licences' own words: the notices are HopSense's, of which the
  engine is a build;
- strings of the macOS and Windows builds, which an engine is not.

## Delivery `[D]`

- **The release builds it**, on each Linux runner after the HopSense
  tarball: the same commit, `--features tray-linux`, the brand pack, the
  same glibc bound and no GUI toolkit linked. It is tested there against
  the HopSense agent just built (`agent/packaging/linux/test-engine.sh`),
  as CI does on every push.
- **A bare binary**: `nexthop-engine-<v>-linux-x86_64` and
  `-linux-arm64`, with `SHA256SUMS` lines and a minisign signature by the
  release key (`.sig`), which the engine checks itself (`verify-update`).
  No archive: nothing in the engine installs an update.
- **The licences inside it.** The notices go with every copy (its
  licence's last section), and the plugin downloads the binary alone, so
  an engine carries `LICENSE-MIT`, `LICENSE-APACHE` and
  `THIRD-PARTY-LICENSES.txt` in itself, compressed at build time, and
  `nexthop-engine licenses` prints them, the notices last and whole. It
  costs the engine 80 KB (the text is 870 KB) and HopSense's build
  nothing: only an engine includes them. The release also publishes
  `nexthop-engine-<v>-THIRD-PARTY-LICENSES.txt` beside the binaries, for
  a reader who wants the file.
- **Served by digest**, `https://hopsense.net/updates/assets/<sha256>`,
  named by no manifest. The plugin pins a version and each architecture's
  digest, downloads only on a press, checks the digest before anything
  runs, and keeps the version it had when a download fails.

### From source

The same build from the public repository, at the commit of a release's
export, by its full commit hash (a tag can be moved; a commit cannot):

```sh
HOPSENSE_BRAND=nexthop-engine cargo install --locked \
  --git https://github.com/x3me/hopsense --rev <full commit hash> \
  --features tray-linux --root <a private folder> hopsense-agent
```

Cargo names the binary `hopsense-agent`; renamed `nexthop-engine`, it is
the published engine without the release key, so `verify-update` has
nothing to check against.

## Stopped without being asked `[R]`

A shell reload ends the plugin's processes: Quickshell's `Process`
destructor kills the engine rather than asking it to stop. The engine
keeps nothing that a kill can leave half done:

- **The history** is SQLite in WAL mode with `synchronous=NORMAL`
  (`store.rs`): a committed transaction is in the log before the call
  returns, so a killed process loses none; only a power cut can lose the
  last ones. The next start replays the log.
- **The live files** (`live.json`, `recent.json`, the readers' marks)
  and every state file are written whole under a temporary name and
  renamed (`atomic.rs`), so a reader never sees half a file. A kill in
  the microseconds of a write leaves one `<name>.<nonce>.tmp` in the
  runtime folder, which is in memory and gone at logout.
- **The lock** goes with the process: the kernel lets go of it, so the
  next start takes it at once.
- **What is lost** is the goodbye: no departure is announced, so the next
  start finds a gap it did not see the end of and treats it as unwatched
  time ([unwatched time](unwatched-time.md)), charged to nothing. A peak
  test in flight keeps only the parts already stored.

`test-engine.sh` kills a running engine and checks that the next start
takes the lock, reads the history and writes a whole live file.

## Tests `[R]`

- `yielding.rs`: a held lock is held and a free one is not, with no pid
  in it or a stale one; asking creates no folder and follows no link;
  never its own lock; a byte-range lock is not the agent's; a held lock
  stays held through another thread churning 200 locks; the try leaves
  nothing held; the record as the plugin reads it; a running engine
  stops when HopSense starts; the gate before heavy work; a watch that
  cannot start stops the loop.
- The loop (`daemon/tests`): no speed check, peak press, peak upload or
  capacity run starts beside HopSense, and the check starts as before
  with nobody to give way to.
- `tests/parent_pid.rs`, as the binary under a subreaper: a stand-in
  shell starts the engine and dies before the engine looks; adopted, the
  engine ends with 5, with no lock, no history and one log line. A pid
  named that is not the parent: 5. `--parent-pid` alone: refused.
- `parent.rs`: a named parent binds only when it is the parent; a living
  parent binds, a gone one does not; the loop
  stops when the watched process ends, also when it ended before the
  watch began, and not before; a watch that cannot start stops the
  loop.
- `config.rs`: the pack (its slug never `nexthop`, its folder, no
  origin, no Connect, HopSense to give way to), every pack's rules, the
  refusals in the brand's name.
- `test-engine.sh`, on the built engine in a fresh home holding the
  earlier engine's folders: its own folder, headless without the flag,
  exit 3 for a second engine said once as a warning over three retries,
  exit 4 and the record while running and at start, a start again once
  HopSense stopped, a kill and the start after it, its shell killed and
  the engine ending by itself, then the next shell's new build starting
  alone, a shell gone before the engine looked and the engine ending
  before its lock, the refused commands
  with no desktop file anywhere, no HopSense word in its output, log or
  help, the licences it prints, and the earlier folders byte for byte.
