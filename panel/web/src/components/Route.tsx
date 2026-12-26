// The path, side by side (2026-09-19):
// the stops in a row with each leg's last three minutes on the line between
// them, the way Nexthop's PathChain draws it. The answer to "is it me or is
// it them", drawn rather than written — the split between the Wi-Fi leg and
// the ISP's leg is the product.
//
// One grid, columns alternating node and leg, and three rows that line up
// across the whole path: the figure at icon height, the sparkline at the
// name's, the leg's label at the detail's.

import { Fragment, useState } from 'react'
import { ArrowDown, ArrowUp, Eye, EyeOff, Globe, Info, Laptop, LockKeyhole, Router, Server, Smartphone, Wifi, WifiHigh, WifiLow, WifiZero, type LucideIcon } from 'lucide-react'

import type { ChartPoint, Hop, LinkView, OwnView, PanelEvent, PublicView, Stop } from '../types'
import { ms } from '../types'
import { hasSignal } from './signal'
import { SignalStrip } from './SignalStrip'
import { Spark } from './Spark'
import { sharedMax, slots, type Slot } from './spark'

// Each stop is a Lucide icon (2026-09-17), the same ones the device page
// draws for the same stops.
const ICONS: Record<string, LucideIcon> = {
  machine: Laptop,
  router: Router,
  // A phone sharing its connection: the stop is the handset, not a router.
  phone: Smartphone,
  // A VPN: the tunnel the probes leave through, drawn as its own stop
  // (drawing B, design/vpn.md).
  vpn: LockKeyhole,
  edge: Server,
  internet: Globe,
}

/** A node's width: three stops leave the legs room; four stops have to share it. */
export const NODE_W = { three: 84, four: 72 }

function Icon({ kind }: { kind: string }) {
  const Glyph = ICONS[kind] ?? Globe
  return <Glyph size={16} strokeWidth={1.8} aria-hidden="true" data-route-icon={kind} />
}

export function Route({
  route,
  hops,
  spark = [],
  live = false,
  note = null,
  noteTip = [],
  noteTone = 'warn',
  link = null,
  bandFlag = null,
  marks = [],
  own = null,
  publicAddr = null,
}: {
  route: Stop[]
  hops: Hop[]
  /** The last three minutes of five-second points (2026-09-18). */
  spark?: ChartPoint[]
  /** The snapshot is fresh: the newest points pulse. */
  live?: boolean
  /** Said directly under the path: while names fail or a sign-in page answers (the warn tone), or while the tunnel is down (the mode colour). */
  note?: string | null
  /** The note's details, behind an (i) beside it: which public DNS servers answer while names fail (2026-11-04). */
  noteTip?: string[]
  noteTone?: 'warn' | 'tunnel'
  /** The Wi-Fi link, under the chain and above any notice (2026-09-19). */
  link?: LinkView | null
  /** Marks the Band fact: on 2.4 GHz for this long, the reason on hover. */
  bandFlag?: { since: string; title: string } | null
  /** The Wi-Fi's own events inside the sparklines' window, for the signal strip. */
  marks?: PanelEvent[]
  /** This computer's own traffic, only while it is busy (2026-10-04). */
  own?: OwnView | null
  /** The address the internet sees, on the internet stop, masked until tapped (2026-12-25). */
  publicAddr?: PublicView | null
}) {
  if (route.length === 0) return null
  // Every leg with a series draws its last three minutes, all on one scale.
  // A series with nothing in it — an agent that writes no such value, or
  // nothing measured yet — is no series: the leg is drawn as unmeasured
  // rather than as an empty line.
  const series: (Slot[] | null)[] = hops.map((h) => {
    if (!h.series || spark.length === 0) return null
    const s = slots(spark, h.series)
    return s.every((p) => p === null) ? null : s
  })
  const max = sharedMax(series.filter((s): s is Slot[] => s !== null))
  const nodeW = route.length >= 4 ? NODE_W.four : NODE_W.three
  // Node, leg, node, leg, node: a leg column only where there is a leg.
  const columns = route
    .map((_, i) => (hops[i] ? `${nodeW}px minmax(0, 1fr)` : `${nodeW}px`))
    .join(' ')
  return (
    <div className="route" data-stops={route.length}>
      <div className="cap">Path</div>
      <div className="chain" style={{ gridTemplateColumns: columns }}>
        {route.map((stop, i) => (
          <Fragment key={stop.kind + i}>
            <Node stop={stop} publicAddr={stop.kind === 'internet' ? publicAddr : null} />
            {hops[i] ? <Leg hop={hops[i]} series={series[i]} max={max} live={live} /> : null}
          </Fragment>
        ))}
      </div>
      {link ? (
        <LinkFacts
          link={link}
          flag={bandFlag ?? null}
          // The strip goes under the Wi-Fi leg, the first hop, when it is the
          // router's and there is a signal history to draw.
          strip={route.length >= 3 && hops[0]?.series === 'local' && hasSignal(spark) ? { spark, marks, live, columns } : null}
        />
      ) : null}
      {own ? <OwnTraffic own={own} /> : null}
      {note ? <PathNote note={note} tone={noteTone} tip={noteTip} /> : null}
    </div>
  )
}

// The line under the path, and what it keeps behind an (i): while names
// fail, the public DNS servers that answer, which no headline names
// (decided 2026-11-04).
function PathNote({ note, tone, tip }: { note: string; tone: 'warn' | 'tunnel'; tip: string[] }) {
  const [open, setOpen] = useState(false)
  return (
    <>
      <div className={`path-note ${tone}`} role="status" data-path-note={tone}>
        {note}
        {tip.length ? (
          <>
            {' '}
            <button
              type="button"
              className="i"
              aria-label="The details"
              aria-expanded={open}
              onClick={() => setOpen((o) => !o)}
              data-path-note-info=""
            >
              <Info size={12} strokeWidth={2} aria-hidden="true" />
            </button>
          </>
        ) : null}
      </div>
      {open && tip.length ? (
        <div className="path-note-tip" data-path-note-tip="">
          {tip.map((l) => (
            <div key={l}>{l}</div>
          ))}
        </div>
      ) : null}
    </>
  )
}

// This computer's own traffic while it is busy (2026-10-04,
// design/own-traffic.md): one line under This machine, a
// figure beside an arrow for each busy direction, a meter of how much of the
// line that is, "most of your line" at most of it, and the exact figures
// behind the (i). Nothing at all while it is quiet. Decided 2026-10-08:
// the traffic was too easy to miss, and the (i) did nothing on a click:
// it opens the figures now, and its hover still shows them.
function OwnTraffic({ own }: { own: OwnView }) {
  const [open, setOpen] = useState(false)
  const share = typeof own.share === 'number' && Number.isFinite(own.share) ? Math.min(1, Math.max(0, own.share)) : null
  const pct = share === null ? null : Math.round(share * 100)
  return (
    <div className="own-wrap">
      <div className="own" title={own.tip} data-own-traffic={own.most ? 'most' : 'busy'}>
        {own.down ? (
          <span className="dir" data-own-dir="down">
            <ArrowDown size={13} strokeWidth={2.4} aria-hidden="true" />
            {own.down}
          </span>
        ) : null}
        {own.up ? (
          <span className="dir" data-own-dir="up">
            <ArrowUp size={13} strokeWidth={2.4} aria-hidden="true" />
            {own.up}
          </span>
        ) : null}
        {pct !== null ? (
          <span
            className="meter"
            role="meter"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={pct}
            aria-label={`${pct}% of the line`}
            data-own-meter={pct}
          >
            <span className="fill" style={{ width: `${pct}%` }} />
          </span>
        ) : null}
        {own.most ? <span className="most">{own.most}</span> : null}
        <button
          type="button"
          className="i"
          aria-label="The exact figures"
          aria-expanded={open}
          onClick={() => setOpen((o) => !o)}
          data-own-info=""
        >
          <Info size={13} strokeWidth={2} aria-hidden="true" />
        </button>
      </div>
      {open ? (
        <div className="own-tip" data-own-tip="">
          {own.tip.split('\n').map((l) => (
            <div key={l}>{l}</div>
          ))}
        </div>
      ) : null}
    </div>
  )
}

function Node({ stop, publicAddr = null }: { stop: Stop; publicAddr?: PublicView | null }) {
  return (
    <div className={`stop${stop.kind === 'vpn' ? ' vpn' : ''}`} data-stop={stop.kind}>
      <span className="ic">
        <Icon kind={stop.kind} />
      </span>
      <span className="nm" title={stop.name}>
        {stop.name}
      </span>
      {publicAddr ? (
        <Address addr={publicAddr} />
      ) : (
        <span className="sub" title={stop.detail || undefined}>
          {stop.detail}
        </span>
      )}
    </div>
  )
}

// The address the internet sees for this computer, under Internet
// (2026-12-25, Nexthop's rule): its first two parts until a tap shows the
// rest, because screenshots of the window travel. The tap is this view's
// alone and is never kept. Whose address it is, the one clause, is the
// button's hover and its name; there is no room for a second control in
// the stop.
function Address({ addr }: { addr: PublicView }) {
  const [shown, setShown] = useState(false)
  const words = addr.vpn ? 'The VPN exit the internet sees' : 'Your address on the internet'
  const Glyph = shown ? EyeOff : Eye
  return (
    <span className="sub" data-public={shown ? 'shown' : 'masked'}>
      <button
        type="button"
        className="addr"
        aria-label={shown ? `${words}: ${addr.address}. Hide it` : `${words}. Show it`}
        aria-pressed={shown}
        title={[words, shown ? addr.country : null].filter(Boolean).join(' · ')}
        onClick={() => setShown((s) => !s)}
      >
        <span>{shown ? addr.address : addr.masked}</span>
        <Glyph size={10} strokeWidth={2} aria-hidden="true" />
      </button>
    </span>
  )
}

function Leg({
  hop,
  series,
  max,
  live,
}: {
  hop: Hop
  series: Slot[] | null
  max: number
  live: boolean
}) {
  const band = hop.down ? 'bad' : hop.band
  // The hop past a VPN is not measured apart from the tunnel: a dotted line
  // in the mode colour, its label, and no figure at all — not even a dash.
  const exit = band === 'exit'
  return (
    <div className={`hop${hop.down ? ' down' : ''}`} data-leg={hop.label}>
      <span className="fig">
        {hop.down ? (
          <span className="down">down</span>
        ) : exit ? null : (
          // Coloured by its loss as well as its delay (design/wifi-loss.md):
          // the hover says which.
          <span className={`ms ${band}`} title={hop.title ?? undefined} data-leg-loss={hop.title ? '' : undefined}>
            {ms(hop.ms)}
          </span>
        )}
      </span>
      {series ? (
        <Spark
          series={series}
          max={max}
          live={live}
          band={hop.series === 'tunnel' ? hop.band : undefined}
          label={`${hop.label}, the last three minutes`}
        />
      ) : (
        // No line to draw: nobody is measuring this leg now (a stale
        // snapshot, an older agent), or nobody ever measures it apart from
        // the tunnel. Dotted, in the leg's own colour, and never a figure's
        // worth of height.
        <span className={`dotted ${exit ? 'exit' : 'none'}`} data-route-dotted={exit ? 'exit' : 'none'} aria-hidden="true" />
      )}
      <span className={`lg${hop.band === 'vpn' ? ' vpn' : ''}`}>{hop.label}</span>
    </div>
  )
}

// The Wi-Fi link as a row of facts under the chain (2026-09-19): the
// signal first, in its zone's colour with the glyph that matches it, then
// the band with channel and width, the rate, and the generation. Each fact
// only when the radio reported it; the row only on Wi-Fi.
//
// With a signal history (2026-09-28) the
// row takes the path's own columns: the signal under This machine, its
// last three minutes on the same line under the Wi-Fi leg's sparkline, the
// rest under the stops beyond. The channel width moves into the Band
// fact's hover, which is what keeps it one line.
const SIGNAL_ICON: Record<string, LucideIcon> = { good: Wifi, fair: WifiHigh, weak: WifiLow }
const SIGNAL_CLASS: Record<string, string> = { good: 'ok', fair: 'warn', weak: 'bad' }

type Strip = { spark: ChartPoint[]; marks: PanelEvent[]; live: boolean; columns: string }

function LinkFacts({ link, flag, strip }: { link: LinkView; flag: { since: string; title: string } | null; strip: Strip | null }) {
  const zone = link.signal ?? null
  const SignalIcon = (zone && SIGNAL_ICON[zone]) || WifiZero
  const channel = [link.band, link.channel != null ? `ch ${link.channel}` : null].filter(Boolean).join(' · ')
  const band = [channel || null, link.width_mhz != null ? `${link.width_mhz} MHz` : null].filter(Boolean).join(' · ')
  const dbm = link.rssi_dbm != null ? `${Math.round(link.rssi_dbm)} dBm`.replace('-', '−') : '—'
  const signal = (
    <div className={`fact signal ${zone ? SIGNAL_CLASS[zone] : 'none'}`} data-link-signal={zone ?? 'none'}>
      <span className="k">{zone ? `Signal · ${zone}` : 'Signal'}</span>
      <span className="v">
        <SignalIcon size={13} strokeWidth={2.2} aria-hidden="true" />
        {dbm}
      </span>
    </div>
  )
  // On 2.4 GHz with the rate fallen since: the fact itself turns amber and
  // says for how long, the reason on hover. It replaced a paragraph under
  // the chart (2026-09-24).
  const bandFact = (shown: string, title: string | undefined) => (
    <div className={flag ? 'fact warn' : 'fact'} title={title} data-band-flag={flag ? '' : undefined}>
      <span className="k">{flag ? `Band \u00b7 ${flag.since}` : 'Band'}</span>
      <span className="v">{shown}</span>
    </div>
  )
  const rest = (
    <>
      {link.tx_rate_mbps != null ? (
        <div className="fact">
          <span className="k">Rate</span>
          <span className="v">{link.tx_rate_mbps} Mbps</span>
        </div>
      ) : null}
      {link.generation ? (
        <div className="fact">
          <span className="k">Standard</span>
          <span className="v">{link.generation}</span>
        </div>
      ) : null}
    </>
  )
  if (strip) {
    const title = [flag?.title, band !== channel ? band : null].filter(Boolean).join('\n') || undefined
    return (
      <div className="link on-path" style={{ gridTemplateColumns: strip.columns }} data-path-link={zone ?? 'none'}>
        {signal}
        <div className="strip-cell">
          <SignalStrip spark={strip.spark} marks={strip.marks} live={strip.live} />
        </div>
        <div className="rest">
          {channel ? bandFact(channel, title) : null}
          {rest}
        </div>
      </div>
    )
  }
  return (
    <div className="link" data-path-link={zone ?? 'none'}>
      {signal}
      {band ? bandFact(band, flag?.title) : null}
      {rest}
    </div>
  )
}
