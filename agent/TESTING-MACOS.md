# Ten minutes on the Mac

What CI cannot prove: the Rust compiles on a Mac runner, but the CoreWLAN
reads, the LaunchAgent and the menu-bar item only run on a real desktop.
Replace `<laptop-ip>` with the dev sink's address (`tools/dev-sink.sh up`
prints it and an enrolment code).

## Installing the DMG on a Mac that downloaded it

A release is signed with the Developer ID and notarized, so its disk image
opens as any downloaded app's does: drag the app to Applications and open it
there. Opened from the disk image instead, it offers to move itself to
Applications.

The disk image CI keeps from every push (the `hopsense-agent-macos-arm64`
artifact, from the "app bundle and DMG (unsigned)" step) is only ad-hoc
signed, and macOS refuses it once downloaded: the browser sets the
quarantine attribute on the DMG, and everything copied out of it inherits
the flag. The ad-hoc signature keeps the refusal at the recoverable
"unidentified developer" wording instead of the dead-end "HopSense.app is
damaged and can't be opened. You should move it to the Trash" (met exactly
that on a fresh Mac, 2026-09-09, on a build with no signature at all).

For that disk image, drag the app to Applications, then paste these three
lines. Substitute the brand and version you downloaded:

```
xattr -dr com.apple.quarantine ~/Downloads/HopSense-0.1.0.dmg
xattr -dr com.apple.quarantine /Applications/HopSense.app
open /Applications/HopSense.app
```

The first line is the one people miss: the flag lands on the DMG first, so
clearing it only on the installed app leaves the copy still quarantined on
the next install. Right-click > Open works too, on the app alone. Building
locally with `cargo build --release` avoids all of this, because nothing that
was never downloaded is quarantined.

## The ten minutes

1. **Build** (once: `xcode-select --install`, then rustup):
   ```
   cd probe && cargo build --release
   ```
   Nothing else is needed: the CoreWLAN bindings are a crate
   (`objc2-core-wlan`), not a shim, and the dependency stack is the same as
   on every other platform.
2. **Doctor first**, over SSH or in Terminal:
   ```
   ./target/release/hopsense-agent doctor
   ```
   Expect `route.kind` = `wifi`, `gateway_mac_known` true, `icmp.mechanism`
   = `icmp datagram socket`, and a `wifi` object with `source` =
   `corewlan`: `rssi_dbm` around −40…−80, `freq_mhz` a real centre
   frequency (5745 for channel 149), `width_mhz` 20/40/80/160, `phy` one of
   a/b/g/n/ac/ax/be, `tx_mbps` the negotiated rate. `noise_dbm` should be
   about −90…−100; RSSI minus noise is the SNR. `rx_mbps` is always absent:
   CoreWLAN has no receive rate. **No Location prompt may appear** at any
   point, and no SSID or BSSID may show up anywhere in the output.
3. **Run for two minutes** and check the link on the wire:
   ```
   ./target/release/hopsense-agent enrol --link http://<laptop-ip>:8080/e/XXXX-XXXX
   ./target/release/hopsense-agent run --headless        # Ctrl-C stops it
   ./target/release/hopsense-agent live | python3 -m json.tool | head -40
   ```
   The `link` block should carry the same fields as `doctor`, and the sink's
   device page should show them for the minute rows. `status` shows
   `last_minute_ts`, `queue_len` 0 and no upload error.
   Run it from **Terminal** (or SSH): Terminal-launched tools are exempt
   from macOS Local Network privacy, a LaunchAgent is not, so the gateway
   leg is measured there without a prompt.
4. **Reassociation**: with the agent running, move the Mac between two
   bands (join the 2.4 GHz SSID of the same router), or walk to another
   access point. Within a minute `hopsense-agent live` (and the sink's
   events) should show a `band-change` event reading `Moved to 2.4 GHz from
   5 GHz`, or for the walk a `roam` reading `Roamed to another access
   point`, with the channel it landed on when that changed and what the
   signal did (`· −50 → −72 dBm`). `reassociate` was retired on 2026-09-09
   and no agent sends it any more, so do not wait for one. A change of
   channel on the same access point shows `channel-change`, and a gap long
   enough to lose the link shows `disassociate` closed by `associate`. There
   is no BSSID in any of those details: macOS gives none without Location,
   which the agent never asks for, so it counts CoreWLAN's announcements of
   a change instead, one a roam and two or more a short disconnection.
5. **Tray**: `./target/release/hopsense-agent run` puts the ring gauge in the
   menu bar, no Dock icon. **The icon must appear within a second of
   launch. Look at the menu bar, not at the log**: the item is built inside
   the event loop now because a status item created before the loop starts
   is accepted by macOS, reports itself as created, and never appears. We
   believed the log over the menu bar twice (2026-09-09). The log's own
   check is the rectangle, on the `tray: item created` line and on the
   three `tray: at Ns` readings that follow it. A `rect none` or a
   zero-sized one on all of them means the item is not on screen,
   whatever else the lines say.

   **If nothing is in the bar, check for room first.** macOS gives a new
   status item zero width when the bar has none, and says nothing: it is
   the commonest cause and the cheapest to rule out. Quit an app or two
   that own menu-bar items (or widen the window on a notched display) and
   look again. Bartender, Ice and the like also hide items on purpose.
   The log reads the item back from AppKit at creation and again at ten and
   sixty seconds. A healthy launch is three lines, and the first one says
   the bar has not laid the item out yet, which is normal:

   ```
   tray: item created; id 41989-1, mark 44px, title "H", 12 menu entries, rect not laid out yet (normal at creation); visible true, length variable, bar 22pt, button 57x22, image 18x18, title "H", window 57x30 at (624, 1890)
   tray: at 10s; title "43", mark Scored(43), rect 57x30 at (624, 0); visible true, length variable, bar 22pt, button 57x22, image 18x18, title "43", window 57x30 at (624, 1890)
   ```

   Those are real readings from a Mac Studio (2026-09-09). A negative x
   is a display to the left of the primary one, not a fault.

   Read it as: `visible false` means macOS is hiding the item, which is
   what happens after someone holds Command and drags one off the bar. The
   agent asks once for it back, and every reading then ends with `was
   hidden at start, asked to show` so the intervention is not lost.
   `image none` or `title ""` would mean our icon never reached the
   button. A button of `0x0` with an image on it, or a `window none`, at
   ten seconds and still at sixty, is the bar refusing to lay the item out,
   which is the no-room case. Only the later readings are evidence: an
   empty rectangle at creation is normal and the line says so.

   Then check the menu. It leads with `Score 94 · excellent` (a click opens
   the details window), the verdict, the hops, the round trip and the hour;
   below the rule come Show details, Download a report, Open dashboard,
   Pause 1 h / Resume, in the app with its updater Check for updates (Update
   and restart once a newer version is offered), Leave this service, and
   Quit, which carries the version (`Quit (0.1.75)`): there is no About row
   on macOS. An unenrolled agent reads `Score — waiting` over `Not enrolled`,
   draws the dashed ring, and offers `Enter link or code` first among the
   commands, which opens the enrolment dialog. Beside the icon the bar
   carries the index once there is one (`94`), and the brand's initial
   (`H`) until then.
6. **Autostart** (optional, and the one place a prompt is expected):
   ```
   ./target/release/hopsense-agent autostart install
   ./target/release/hopsense-agent autostart status
   ```
   macOS may say "Software from Extreme Labs added items that can run in the
   background". `launchctl bootstrap` reports success even when Background
   Task Management has disabled the item, so trust `autostart status`, not
   the exit code, and allow it in System Settings → General → Login Items.
   Under a LaunchAgent the gateway probe needs Local Network permission:
   while macOS refuses it, the menu's line reads `Needs permission to see
   your router`, `Allow router access…` offers the fix, and `doctor`'s
   `diagnosis` names it (`design/blocked-and-no-network.md`). That is the
   known constraint, not a bug. `autostart remove` undoes it.

Report findings as the `doctor` output plus the relevant lines of
`~/Library/Logs/<Brand>/agent.log`; never `history.db` (it sits beside the
device key).
