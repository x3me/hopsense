# The index on a Linux bar

On Linux the tray icon is the index as digits, in the colours the bar
draws everything else in, where it was an arc whose sweep was the index
and whose number was in the tooltip and the menu only. Nexthop's bar
widget showed the number, and its users read the bar at a glance; the
arc asked them to judge a sweep at 15 pixels. Built 2026-12-25.

Tiers: `[V]` primary source · `[R]` our own measurement or code · `[I]`
inference · `[D]` decision.

## What it draws `[R]`

- **A score is its digits** (`icon::render_digits`), `0` to `100`, in the
  band's colour. The digits are a seven-segment face drawn here in whole
  pixels: no font is linked or loaded, and nothing is smoothed, so a
  digit at the bar's own size is crisp rather than a scaled blur. At
  15 px two digits are 6 px wide and 12 tall in 2 px strokes; `100` takes
  1 px strokes. A test draws every index at every size and finds 101
  different pictures at 12 and at 15 px.
- **No score is the mark it always was**: the cross while a leg is down
  (the index is withheld then), two bars while paused, the dashed ring
  with nothing measured yet, the amber ring and dot while names fail or a
  sign-in page answers. The cross reads at a glance at 15 px; a number
  there would be one the model does not have.
- **An update waiting** is the arc's dot in the top right corner, with
  the digits under it.
- **Icon only** keeps the arc, as on macOS and Windows: Nexthop's
  `displayMode` (digits, icon only), a switch in the details window's
  Settings, *Show the score*, on by default. The agent owns it
  (`tray::display`): the panel leaves `panel-tray.json`, the agent keeps
  the choice in the history and says it back in `live.json`'s
  `tray_display`, which only a Linux agent writes, so the switch is
  offered there alone.

## The bar's size `[V]`

Omarchy's bar draws a tray icon at its `icon-size` token, 12 points,
which at the laptop's 1.25 scale is 15 device pixels
(`plugins/bar/widgets/Tray.qml`, `Style.bar.iconSize`). Quickshell takes
the smallest pixmap at least that large and scales it to fit
(`closestPixmap`, `status_notifier/item.cpp`). The agent sent one 32 px
picture, which became 15 px by smoothing. It now sends every size a bar
on Linux is likely to draw at 1× to 2× (12, 15, 16, 18, 20, 22, 24, 32,
44), so Omarchy takes 15 as drawn and a 22-point bar takes 22.

## The theme's colours `[R]`

Nexthop's rule, ported (`BarWidget.qml`, `barstate.js`), read from the
files the shell reads (`Color.qml`): the theme's `shell.toml` and
`colors.toml` in `~/.local/state/omarchy/current/theme`, or in
`~/.config/omarchy/current/theme` for an older Omarchy, and the person's
own `~/.config/omarchy/shell.toml`, whose `[bar]` keys win.

- **Good is the bar's text colour**, as the clock beside it is.
- **Worth a look is the amber** (`look.json`'s `warn`), never the
  theme's `yellow`, which a monochrome theme maps to a blue. Where it
  reads under 3:1 against the bar (Nexthop measured 1.8 to 2.0 on
  Omarchy's five light bars and 6.2 or more on the seventeen dark ones)
  and on a transparent bar, whose ground is the wallpaper, it is the
  bar's text colour and the digits carry the state.
- **Bad is the bar's alert colour** (`[bar] active`), else the theme's
  red.
- **Anywhere else** (another desktop, no theme files) the colours are
  `look.json`'s dark ones, as before.
- **Read as the support collector reads**: never through a link, a
  regular file only, at most 64 KB. The files' size, time and identity
  are looked at every five seconds (five `lstat`s), and read again only
  when one moved, so a theme switch reaches the bar within seconds.

## What it costs `[R]`

Measured 2026-12-25 on this laptop, release build. The icon is drawn
again only when the mark or the look changes, as before (the tray is
told only what changed). A redraw of every size is 0.09 ms as digits
and 1.1 ms as gauges, where the one 32 px gauge was 0.14 ms, and sends
21 KB where it sent 4 KB.

## Hiding the icon `[D]` `[R]`

Decided 2026-12-26 for 0.1.97, for Omarchy's Nexthop plugin, whose bar
widget reads this agent (`hopsense-agent stream live`): two surfaces in
one bar for one measurement is one too many.

- **A setting of the person's, Linux only** (`tray_icon` in
  `agent/src/settings.rs`; `hopsense-agent settings set tray_icon
  on|off`, *Show the icon* in the details window's *Bar icon*, said back
  in `live.json` and local-v1's `live.settings`). In the bar unless
  turned off. macOS and Windows have no such key and refuse it in words:
  there the icon is the way in, and nothing else opens HopSense on its
  own. Linux has two more: `hopsense-agent open` and HopSense in the app
  launcher (its desktop entry runs `open`, which starts a stopped agent
  first), so a person turning the icon off is told those, once, where
  they turned it off.
- **At once, measuring either way.** The loop says in its snapshot
  whether the icon is wanted (`Snapshot::tray_hidden`); the tray's
  refresher takes the item out of the bar (`Handle::shutdown`: ksni
  closes its D-Bus connection and its thread ends) and drops the rebind
  check's own connection with it, or registers again, with the same
  ladder as at start-up. Out of the bar the refresher sleeps on a bell
  the loop rings only when the wanted state moves or the loop ends, at
  most a minute between looks, and every second only while a panel it
  opened is still open, to reap it. A `settings set` from a terminal is
  seen within `SETTINGS_LOOK_EVERY_S` (2 s), the panel's request the next
  tick, and the item leaves the watcher's list within about two seconds
  (measured below). An agent that starts with the icon off never shows
  it: the tray reads the choice from the store before the loop's first
  publication.
- **No reset.** `tray_icon` takes `on` or `off`, never `default`: once a
  person has chosen, the choice stays theirs, as a module's does
  ([modules](modules.md)).
- **Off the bus, not passive.** The specification's `Passive` status
  would hide the item on Omarchy's bar (`bucket` skips passive items)
  `[V]`, but it keeps the connection and the refresher's tick, and other
  hosts show passive items in an overflow. Leaving the bus hides it on
  every host and leaves nothing running for it.

### In Nexthop's name

`modules defaults nexthop`, which the plugin runs on its first run on an
agent, also turns the icon off in its name (`IconChoice::Nexthop`), on a
Linux desktop and only where nobody chose, as it turns its modules on.
Run again it changes nothing; a person who turns the icon on has chosen
and the defaults never come back over it.

- **Why it is safe.** The plugin's widget is the bar's surface then: it
  shows the same index, opens the same history, and its user installed
  it to have exactly that on the bar. The person is not left without a
  way in: the widget is one, the launcher entry and `hopsense-agent
  open` are two more.
- **And if the widget goes.** Off in Nexthop's name is off only while a
  reader streams `live`, which the widget does all the time it is on the
  bar (its `reader-live` mark, rewritten every 4 s), and for five minutes
  after the last read (`NEXTHOP_READER_GONE_S`). A bar's restart, which
  Omarchy makes on every theme change, takes seconds, and a login starts
  the widget within them, so the icon never flashes back for those; a
  plugin removed or switched off leaves no computer measuring with
  nothing on screen for longer than the five minutes. The widget coming
  back takes the icon away again. Off by the person is off whatever reads.
- **The Omarchy pin stays as it is** (`omarchy.rs`). The pin is the
  item's `Id` in the tray widget's `pinned` list, and the widget walks the
  items on the bus and asks each whether it is pinned
  (`plugins/bar/widgets/Tray.qml`, `bucket` and `classifyItem`) `[V]`: an
  id with no item is never drawn and costs nothing, and when the icon
  comes back it is pinned where it was.
  Unpinning at a hide and pinning at a show would write the shell's
  settings twice a toggle, and the rule since 2026-10-18 is to pin once,
  at a first install, and never again over an unpin.

### What it costs `[R]`

Measured 2026-12-26 on this laptop (Omarchy, Wi-Fi), release builds of
the agent before and after the change, each on a state folder of its own
and on a private session bus with a stand-in watcher and host that reads
the icon and tooltip whenever the item says they changed, as a bar does,
so nothing reached the real bar; 150 s a phase after 40 s, read from
`/proc` (CPU time, context switches over every thread), two rounds
alternated, and the same binary headless for the floor.

| | CPU, % of a core | switches/s | threads | sockets | session-bus connections | resident |
|---|---|---|---|---|---|---|
| before, icon in the bar | 0.30, 0.37 | 32.0, 27.8 | 20 | 9 | 2 | 15.7 MB |
| after, icon in the bar | 0.29, 0.35 | 30.4, 26.5 | 20 | 9-10 | 2 | 15.6-15.7 MB |
| after, turned off while running | 0.33, 0.35 | 23.8, 23.9 | 17 | 7 | 0 | 15.7-15.8 MB |
| after, started with it off | 0.34 | 23.2 | 17 | 7 | 0 | 13.2 MB |
| after, headless | 0.31 | 24.9 | 15 | 7 | 0 | 13.1 MB |

- **Nothing in the bar costs less than an icon there**: no item, no ksni
  thread, no connection to the session bus at all (2 before, its own and
  the rebind check's), three fewer threads and two or three fewer
  sockets, and 3 to 7 fewer wakeups a second, the refresher's tick and
  the host's reads among them; an agent started with it off is a headless
  one but for two sleeping threads, in memory too. One turned off while
  running keeps the 2.6 MB its tray had touched, which the allocator does
  not hand back. CPU is the probes' and did not move beyond the noise
  between rounds (0.29 to 0.37 %).
- **At once.** The item left the watcher's list 0.1, 2.0 and 2.1 s after
  `settings set tray_icon off` returned, and was back 1.9 s after `on`:
  the terminal's write is seen at the loop's next look, every 2 s.
- **Before and after with the icon shown** are the same within the
  rounds' spread: the change costs an icon in the bar nothing.

## With no account `[I]`

An agent with no account shows its score and colours as an enrolled one
does (decided 2026-12-25). Until then it drew the idle ring for any
agent not enrolled, a rule from before the details window and the local
interface, when nothing on the computer read its history. Now the tray,
the details window and `hopsense-agent stream` all read it, so a score
measured is a score shown. An enrolled agent stays grey until its first
upload, so a connection that never reached its service does not look
healthy.

## Open `[I]`

- **The bar's own widget.** A widget in Omarchy's bar could print the
  number in the bar's own font and show how long an outage has lasted,
  as Nexthop's does; the icon cannot. That is a plugin, not the agent.
