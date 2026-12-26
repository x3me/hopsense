// Latency over the selected range, drawn as it moves (2026-09-15).
//
// The strip before this was a column per minute: on the five-minute range
// five columns that changed once a minute, a chart that looked asleep while
// the agent probed twice a second. This is Nexthop's picture instead: the
// leg past the router as a line over the router's own band, five-second
// points on the short ranges (the agent's `recent.json`), a point per
// recorded minute on the hour and the day and per hour on the week,
// packet loss as ticks on the floor.
//
// The rules the columns kept still hold. A stretch with nothing measured is
// a break in the line, never a line drawn through it and never a zero. A
// point through a VPN is drawn in the tunnel's colour by its own flag, so a
// VPN switched on now relabels nothing before it. A leg the model withheld
// (the router slower than the internet behind it) is read out as a dash.

import { useEffect, useRef, useState } from 'react'
import type { PointerEvent as ReactPointerEvent } from 'react'
import type { ChartPoint, NowLatency } from '../types'
import { ms } from '../types'

/** The chart's height when the window has room for it. */
export const CHART_H = 84
/** The least it gives up to a short screen (2026-09-24). */
export const CHART_MIN_H = 44
const TOP = 3
const FLOOR_MS = 10 // the smallest full-height scale, so a quiet line stays low
/**
 * The least loss an hour's bar is ticked for: the Wi-Fi leg's amber, 0.5 %
 * (design/wifi-loss.md). A minute is ticked for any loss; nearly every hour
 * loses a probe somewhere, and a tick on every bar says nothing.
 */
const HOUR_TICK_LOSS = 0.005

type Props = {
  points: ChartPoint[]
  from: number
  to: number
  live: boolean
  label: string
  legend: string[]
  now: NowLatency | null
  tzOffsetS: number
  bucketSeconds: number
  /** Pixels; less than `CHART_H` only on a screen too short for the panel. */
  height?: number
}

export function LatencyChart({ points, from, to, live, label, legend, now, tzOffsetS, bucketSeconds, height = CHART_H }: Props) {
  const H = height
  const BASE = H - 1
  const box = useRef<HTMLDivElement | null>(null)
  const [width, setWidth] = useState(340)
  const [hover, setHover] = useState<number | null>(null)
  useEffect(() => {
    const el = box.current
    if (el === null || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(([entry]) => setWidth(Math.max(120, Math.round(entry.contentRect.width))))
    observer.observe(el)
    return () => observer.disconnect()
  }, [])

  const span = Math.max(1, to - from)
  const peak = Math.max(FLOOR_MS, ...points.map((p) => Math.max(p.total ?? 0, (p.local ?? 0) + (p.wan ?? 0), p.local ?? 0))) * 1.08
  const x = (t: number) => ((t - from) / span) * (width - 1)
  const y = (v: number) => BASE - ((BASE - TOP) * Math.max(0, v)) / peak
  const colW = Math.max(1, (bucketSeconds / span) * (width - 1))

  // A stacked bar a point (2026-09-25): local at the bottom, past the router
  // on top, each segment as long as its own leg, the bar the whole trip.
  // The areas before drew the whole round trip in blue from zero under a
  // legend saying "past router", so a local spike to 152 ms lifted the blue
  // with the grey and the chart said both legs had moved while the tooltip
  // said past router 28.7 ms. A bar says which leg moved by its colour.
  const barW = Math.max(1, colW - (colW > 3 ? 1 : 0))
  const bars = points.map((p) => legBar(p))

  const pick = (e: ReactPointerEvent<SVGSVGElement>) => {
    const rect = e.currentTarget.getBoundingClientRect()
    const t = from + ((e.clientX - rect.left) / Math.max(1, rect.width)) * span
    let best = -1
    let bestD = Infinity
    points.forEach((p, i) => {
      const d = Math.abs(p.t + bucketSeconds / 2 - t)
      if (d < bestD) { bestD = d; best = i }
    })
    setHover(best >= 0 && bestD <= bucketSeconds * 1.5 ? best : null)
  }
  const shown = hover !== null ? points[hover] : undefined
  const hourly = bucketSeconds >= 3600
  const ticked = (loss: number | null) => loss !== null && loss > (hourly ? HOUR_TICK_LOSS - 1e-9 : 0)

  return (
    <div className="chart">
      <div className="cap">Latency · {label}</div>
      {/* The scale is text above the drawing, never ink inside it: a line
          painted over the corner made "8 ms" unreadable (2026-09-14). The
          live figures share its row, so the heading never wraps. */}
      <div className="chart-head">
        <div className="chart-scale" data-chart-scale>
          {Math.round(peak)} ms
        </div>
        {now ? (
          <div className="chart-now" title="The internet leg over the last 30 seconds" data-chart-now>
            now p50 {ms(now.p50)} · p95 {ms(now.p95)} · jitter {now.jitter === null ? '—' : `${now.jitter.toFixed(1)} ms`}
          </div>
        ) : null}
      </div>
      <div className="chart-box" ref={box}>
        <svg
          width={width}
          height={H}
          viewBox={`0 0 ${width} ${H}`}
          role="img"
          aria-label={`Latency past the router and to the router over the ${label}`}
          onPointerMove={pick}
          onPointerLeave={() => setHover(null)}
          data-chart-live={live ? 'true' : 'false'}
        >
          {[0.25, 0.5, 0.75].map((f) => (
            <line key={f} x1="0" x2={width} y1={Math.round(BASE - (BASE - TOP) * f) + 0.5} y2={Math.round(BASE - (BASE - TOP) * f) + 0.5} stroke="var(--track)" strokeWidth="1" />
          ))}
          <line x1="0" x2={width} y1={BASE + 0.5} y2={BASE + 0.5} stroke="var(--rail)" strokeWidth="1" />
          {points.map((p, i) =>
            p.total === null && p.loss !== null && p.loss > 0 ? (
              // Probes went out and nothing past the router came back: down.
              <rect key={`d${i}`} x={x(p.t)} y={TOP} width={colW} height={BASE - TOP} fill="var(--sig-bad)" opacity="0.18" data-chart-down />
            ) : null,
          )}
          {bars.map((b, i) => {
            if (b === null) return null
            const bx = x(points[i].t)
            const top = b.local + b.past
            const gap = b.local > 0 && b.past > 0 ? 1 : 0
            return (
              <g
                key={`b${points[i].t}`}
                data-chart-bar=""
                className={live && i === points.length - 1 ? 'bar-new' : undefined}
              >
                {b.local > 0 ? (
                  <rect x={bx} y={y(b.local)} width={barW} height={Math.max(1, BASE - y(b.local))} fill="var(--bar-local, var(--ink-4))" data-chart-seg="local" />
                ) : null}
                {b.past > 0 ? (
                  <rect
                    x={bx}
                    y={y(top)}
                    width={barW}
                    height={Math.max(1, y(b.local) - y(top) - gap)}
                    fill={b.tunnel ? 'var(--sig-vpn)' : 'var(--sig-beyond)'}
                    data-chart-seg={b.tunnel ? 'tunnel' : 'past'}
                  />
                ) : null}
              </g>
            )
          })}
          {points.map((p, i) =>
            p.total !== null && ticked(p.loss) ? (
              <rect key={`x${i}`} x={x(p.t) - 1} y={BASE - 8} width={2} height={8} fill="var(--sig-bad)" data-chart-loss />
            ) : null,
          )}
          {shown ? <line x1={x(shown.t) + 0.5} x2={x(shown.t) + 0.5} y1="0" y2={BASE} stroke="var(--ink-3)" strokeWidth="1" opacity="0.6" /> : null}
        </svg>
        {shown ? (
          <div
            className={`chart-readout${x(shown.t) > width / 2 ? ' left' : ''}`}
            role="status"
            data-chart-readout
          >
            {readout(shown, live, tzOffsetS, hourly)}
          </div>
        ) : null}
      </div>
      {/* What a point and a gap are, on hover rather than as a paragraph
          under every chart (2026-09-24, "still a ton of text"). */}
      <div
        className="legend"
        title={`${live ? 'A point every 5 seconds.' : hourly ? 'A point per hour, the median of its minutes.' : 'A point per recorded minute.'} A gap is no measurement, or on the past-router line a moment the router answered more slowly than the internet behind it.`}
      >
        <span><i style={{ background: 'var(--bar-local, var(--ink-4))' }} />{legend[0] ?? 'local'}</span>
        {legend[1] ? <span><i style={{ background: 'var(--sig-beyond)' }} />{legend[1]}</span> : null}
        {legend[2] ? <span><i style={{ background: 'var(--sig-vpn)' }} />{legend[2]}</span> : null}
        <span><i className="tick" style={{ background: 'var(--sig-bad)' }} />packet loss</span>
      </div>
    </div>
  )
}

/**
 * One point's bar: the local segment and the segment past the router (or
 * through the tunnel), in milliseconds. Null for a point with nothing to
 * draw. A router that answered slower than the internet behind it cannot be
 * split, so its bar is local alone and the readout says why; with no router
 * figure the whole trip is the one segment.
 */
function legBar(p: ChartPoint): { local: number; past: number; tunnel: boolean } | null {
  const local = p.local ?? null
  if (p.total === null || p.total === undefined) {
    return local === null ? null : { local, past: 0, tunnel: false }
  }
  if (local === null) return { local: 0, past: p.total, tunnel: !!p.vpn }
  return { local, past: p.wan ?? 0, tunnel: !!p.vpn }
}

function readout(p: ChartPoint, live: boolean, tzOffsetS: number, hourly = false): string {
  const d = new Date((p.t + tzOffsetS) * 1000)
  const two = (n: number) => String(n).padStart(2, '0')
  const day = hourly ? `${['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'][d.getUTCDay()]} ${d.getUTCDate()} ` : ''
  const at = `${day}${two(d.getUTCHours())}:${two(d.getUTCMinutes())}${live ? `:${two(d.getUTCSeconds())}` : ''}`
  if (p.total === null && p.local === null) return p.loss !== null && p.loss > 0 ? `${at} · nothing answered` : `${at} · no measurement`
  const parts = [at]
  if (p.total !== null && p.wan === null && p.local !== null) {
    // Both legs answered and the subtraction was withheld: the router
    // replied more slowly than the internet behind it, so this point
    // cannot be split. That is a fact about the router, not a gap in the
    // measurement (2026-09-22).
    parts.push('past router not separable: the router answered slower')
  } else if (p.total !== null) parts.push(`${p.vpn ? 'tunnel' : 'past router'} ${ms(p.wan)}`)
  else parts.push('past router nothing answered')
  parts.push(`local ${ms(p.local)}`)
  if (p.loss !== null && p.loss > 0) parts.push(`loss ${Math.round(p.loss * 100)}%`)
  return parts.join(' · ')
}
