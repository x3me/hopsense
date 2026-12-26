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
