# Ten minutes on a real Windows machine

Native Windows CI tests Task Scheduler registration using a disabled, uniquely
named fixture. The desktop checks below verify installation, real tray behavior
and the Wi-Fi adapter beyond those automated tests. Use a normal
(non-administrator) account. Replace `<laptop-ip>` with the dev sink's
address (`tools/dev-sink.sh up` prints it and a code).

## Automated diagnostics on an enrolled computer

From this repository's root, run `tools/windows-check.ps1` in a normal
PowerShell window with `-Exe <agent.exe> -Sink <test-sink> -Code <fresh-code>`.
It creates a fresh diagnostic state directory and a separate test enrollment;
it does not reuse the installed device's key. The code consumes a device slot.
It only inspects the existing startup task, and stops only the headless child
it started. A missing or inaccessible task never triggers install/remove.

The report is saved inside the printed diagnostic directory, including failures.
Share only the report after reviewing it; the rest contains the test identity.
Enrollment links and dashboard tokens are redacted. Remove the disposable
server-side device when finished, then delete its diagnostic directory.

The install/remove, logoff and installer exercises below belong in a disposable
Windows account or VM. They change startup and must not be used as a diagnostic
on somebody's existing installation. `--state-dir` isolates agent data; it does
**not** change the scheduled task's name.

## Desktop lifecycle checks

1. **Doctor first** (PowerShell, in the folder with the exe):
   ```
   .\hopsense-agent.exe doctor
   ```
   Expect: `route.kind` = `wifi` or `ethernet`, `gateway_mac_known` true,
   `icmp.mechanism` = `IcmpSendEcho2`, and on Wi-Fi a `wifi` object with
   `source` = `wlan-realtime` (Windows 11 24H2+) or `wlan-classic` (older)
   and an `rssi_dbm` around −40…−80. A `wifi: null` on Wi-Fi is a finding:
   copy the whole output.
   Windows is the only platform that gives the airtime counters, so this is
   the first time anyone will see them with real numbers: after a minute of
   `run`, the sink's minute rows should carry `retry_pct`, `ack_failure_pct`
   and `fcs_error_pct`. They are windows over the minute, never the
   adapter's totals, and they are **absent** for a minute in which the
   counters reset (an adapter reset, a resume from sleep) rather than zero.
   A retry percentage that only ever climbs is a finding.
2. **Enrol and run headless** for two minutes:
   ```
   .\hopsense-agent.exe enrol --link http://<laptop-ip>:8080/e/XXXX-XXXX
   .\hopsense-agent.exe run --headless
   ```
   (Ctrl-C stops it.) Then `.\hopsense-agent.exe status`: `last_minute_ts`
   set, `queue_len` 0, `last_upload_error` null. On the dev sink, the device
   page shows rows with `local` and `internet` figures and, on Wi-Fi, the
   `link` object with `rssi_dbm`.
3. **Tray**: `.\hopsense-agent.exe run` (no console window should appear).
   An arc gauge in the tray, coloured by the band. Enrolled, with the panel
   installed and WebView2 present, the menu is these thirteen rows, and
   every line but the round trip is held to 23 characters (Windows draws
   the menu as wide as its widest row, so that one keeps its loss):

   ```
   Score 94 · excellent
   Your connection is fine
   ───
   Wi-Fi 4.3 ms
   Past router 7.7 ms
   Round trip 12.0 ms · loss 0.0%
   ▁▁▂▁▁▁▂▃▂▁▁▁▁▁▂▁▁▁▁▁
   ───
   Show details
   Download a report
   Open dashboard
   Pause 1 h
   Leave this service
   HopSense 0.1.0
   Quit
   ```

   A probe config with an ISP-edge instrument adds a hop (`Wi-Fi`, `ISP`,
   `Internet`), and on a wire the first hop reads `Router`. Unenrolled, the
   first two rows read `Score — waiting` and `Not enrolled`, `Enter link or
   code` comes first among the commands (it opens the panel's Connect), and
   there is no Leave. The log's `N menu entries` should match what you see.

   The long forms (the whole sentence, the path with node names, the hour's
   caption, the speed with its age, the tenant) are in the hover tooltip.
   Check Open dashboard (the browser opens the device page), Pause 1 h (the
   gauge turns into the two paused bars, `status` shows `running` true,
   `live` shows `"paused": true`), Resume, Download a report (the panel
   opens at it; Download saves the last hour's file to Downloads and gives
   the message to send with it) and Quit (the process ends and `live.json`
   goes).

   Two things to watch that were bugs on this platform and have never been
   seen working here:
   - **Start the agent unenrolled, then enrol while it runs.** Within a
     minute "Open dashboard" must become clickable without a restart. It
     stayed greyed for the life of the process until 2026-09-09, because
     the menu refresh set labels and never applied the enabled flag.
   - **The log must show the item with a rectangle**:
     `tray: item created; id ..., mark 16px, title "", 13 menu entries,
     rect 16x16 at (...)`, then `tray: at 10s; ... rect ...`. A zero or
     absent rectangle at ten seconds means the icon is not really there,
     which is how the macOS build was invisible for two rounds. Windows
     ignores the title, so an empty one is expected here.
4. **Console attachment**: from the same PowerShell, `.\hopsense-agent.exe
   status` must print in the window (the exe is a GUI-subsystem binary that
   attaches to its parent console). If it prints nothing, that is a finding
   (`AttachConsole` did not take): the output is still in `agent.log`.
5. **Autostart**:
   ```
   .\hopsense-agent.exe autostart install
   .\hopsense-agent.exe autostart status
   ```
   Then Task Scheduler → Task Scheduler Library → `<Brand> Agent`:
   Conditions tab has "Start only if on AC power" and "Stop if switches to
   battery" unticked; Settings tab has "Stop the task if it runs longer
   than" unticked and "If the task fails, restart every 1 minute" ticked.
   Log off and on: the tray icon returns by itself within a minute.
   `autostart remove` deletes the task.
6. **Installer** (from the CI artifact `HopSense-Setup-<ver>.exe`): SmartScreen shows "Windows protected your PC" → More info →
   Run anyway (unsigned, expected). No UAC prompt at any point. The privacy
   page shows; the enrol page accepts the link. After finishing: the tray
   icon appears, `%LOCALAPPDATA%\Programs\<Brand>\hopsense-agent.exe` and
   `%LOCALAPPDATA%\<Brand>\history.db` exist. Uninstall from Settings → Apps:
   asks whether to delete the history; the scheduled task is gone.
   Paste `https://x.example/e/H7K2-9QWD" --state-dir C:\` into the enrol
   field: the page must refuse it (a quote is outside the allowed set) and
   never reach the agent. A code with an `O` must also be refused; spaces
   between the two groups are accepted.
   Also exercise the recovery paths:
   - Upgrade with the previous agent running and an open details window.
     Choose automatic close. Files must update without a manual process kill;
     the key, device ID and history must remain unchanged. New builds stop
     measurement before joining; older builds use Restart Manager's fallback.
   - Cancel at the automatic-close page. The previously enabled startup task
     must be enabled again; an already running agent must continue.
   - On a fresh account, enter an expired or used code. Setup must show a
     recovery page with editable fields. Paste a fresh link and choose Retry:
     enrollment and startup must complete without rerunning the installer.
   - Disconnect the enrollment server, then reconnect and retry. The message
     must distinguish an unreachable server from a refused code.
   - Refuse startup in Task Scheduler, or block the installed agent. Setup
     must not report success. Restore access and retry; a successful enrollment
     must not consume another code. A start request alone is insufficient:
     setup waits up to a minute for fresh live status and a held daemon lock.
   - Choose Finish later on a failure. The final page must say setup is
     incomplete and retain the installed files, identity and history.
     Silent setup exits 101 for enrollment failure or 102 for startup failure.
7. **State dir ACL**: `icacls %LOCALAPPDATA%\<Brand>` shows only your user
   with `(OI)(CI)F` and no inherited entries.
8. **One agent per state directory**: with one running, start a second
   `.\hopsense-agent.exe run --headless`. It must exit 3 and the log must
   name the process and the way out, not just the file:
   `HopSense is already running (pid 1234) and holds ...\agent.lock; stop
   it from the HopSense tray icon (Quit), or with 'taskkill /PID 1234'.`
9. **Content check**: about 90 s after `run` starts, `live` shows
   `content.last_down_mbps`; the dev sink's page lists a test row. On a
   phone hotspot (172.20.10.x or 192.168.43.x gateway) it must not run.
10. **The two address labels** (added 2026-09-09): after that first content
    check, the minute rows carry `network.gateway` (your own LAN gateway,
    e.g. `192.168.1.1`) and `network.public` (`ip`, `country`, `colo` from
    the trace path on the content check's own host). Before any content
    check there must be **no** `public` field at all rather than an empty
    one. Switch networks (tether to a phone) and the public address must
    disappear on the new network until its own check runs.
11. **A report with no sink**: `.\hopsense-agent.exe report --text --hours 24`
    prints the plain-text day summary from local history alone, and
    `.\hopsense-agent.exe report` saves the last hour as
    `hopsense-report-YYYY-MM-DD-HHMM.json.gz` in Downloads and prints its
    path (`probe/spec/report-v1.md`). Both must work with the network off;
    the text must never mention `history.db`, and the file must carry no
    `gateway` (it does carry the public address).

Report findings as the `doctor` output plus the relevant `agent.log` lines;
never the `history.db` (it holds the device key's neighbour, `identity`).
