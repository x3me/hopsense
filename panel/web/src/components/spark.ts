// The path's sparklines (2026-09-18), ported from Nexthop's `pathspark.js`,
// whose rules they keep:
// - 36 slots of five seconds, three minutes: the latency chart already draws
//   the half hour, and this is what changes while someone watches;
// - one zero-based scale shared by every leg, at least 50 ms tall, so a
//   wobble on a 2 ms Wi-Fi leg is not drawn larger than a slower internet
//   leg (a fast leg is a flat line near the floor, which is honest);
// - three outcomes per slot, kept apart: measured, down (probes went out and
//   nothing answered) and a gap (nothing to say);
// - the line breaks at every gap, and a run of down slots is ONE bar along
//   the bottom, its length the outage's;
// - the newest slot carries a dot and, while the data is live, a ring. A
//   down reading is a reading, so it pulses in red; a gap claims nothing.
//
// One rule is our own. Nexthop colours a whole unbroken run by its newest
// point, so a slow point already in the past turned green when a fast one
// arrived after it, and a run split by a new gap repainted itself. Here each
// point keeps its own colour and the line changes colour halfway between two
// points of different bands (2026-09-23, asked on a live panel: "every dot
// in the past cannot change").
//
// Geometry only, no DOM, so a test can check that nothing lands outside the
// box (Nexthop shipped the ring half outside its canvas once).

import type { ChartPoint, SparkSeries } from '../types'

export const SLOTS = 36
export const SCALE_FLOOR_MS = 50
export const DOT_R = 2
export const RING_R = 4.5
export const RING_STROKE = 1.2
/** The ring's outer edge sets every margin: a mark may land at either end or on the down bar. */
export const PAD = RING_R + RING_STROKE / 2 + 0.4
/** Clearance between the lowest line and the down bar, so zero is not read as an outage. */
export const DOWN_GAP = 2

export type Slot = { v: number } | { down: true } | null

/**
 * One leg's last `n` slots, newest last. A bucket where the leg sent
 * nothing is a gap. A bucket where it sent and got no reply has a loss
 * figure and no value: down. Past the router, a withheld subtraction is
 * unknown, never down. `tunnel` keeps only the points measured through a
 * VPN (or only those not), judged by each point's own flag.
 *
 * Which leg sent is the leg's own loss (`local_loss`, `total_loss`, since
 * 2026-09-19, as Nexthop 0.2.59 writes them): an agent that writes them
 * writes both on every point, null where that leg sent nothing — a router
 * probe this machine refuses while the internet answers. An older point has
 * neither key, only the pooled `loss`, which cannot tell a silent router
 * from a lost one; for it the pooled rule stands.
 *
 * Either side of an ISP edge (HopSense's own; Nexthop has no edge): the
 * outage bar goes on `beyond`, the hop the live path marks down, and
 * `isp` is never down, because the point does not say whether the edge
 * answered, only what it answered.
 */
export function slots(points: ChartPoint[], series: SparkSeries, n = SLOTS): Slot[] {
  const out: Slot[] = []
  const from = Math.max(0, points.length - n)
  const tunnel = series === 'tunnel'
  const some = (x: number | null | undefined) => x !== null && x !== undefined
  for (let i = from; i < points.length; i++) {
    const p = points[i]
    if (!p) {
      out.push(null)
      continue
    }
    const perLeg = p.local_loss !== undefined || p.total_loss !== undefined
    const sent = (own: number | null | undefined) => (perLeg ? some(own) : some(p.loss))
    if (series === 'local') {
      if (!sent(p.local_loss)) out.push(null)
      else out.push(some(p.local) ? { v: p.local } : { down: true })
      continue
    }
    if (!!p.vpn !== tunnel) {
      out.push(null)
      continue
    }
    if (series === 'isp') {
      // A value only where the edge and the router both answered.
      out.push(some(p.isp) ? { v: p.isp } : null)
      continue
    }
    if (!sent(p.total_loss)) {
      out.push(null)
      continue
    }
    if (!some(p.total)) {
      out.push({ down: true })
      continue
    }
    const v = series === 'beyond' ? p.beyond : p.wan
    out.push(some(v) ? { v } : null)
  }
  while (out.length < n) out.unshift(null)
  return out
}

/** The tallest measured value across every leg, never below the floor. */
export function sharedMax(series: Slot[][], floor = SCALE_FLOOR_MS): number {
  let m = floor
  for (const s of series) for (const p of s) if (p && 'v' in p && p.v > m) m = p.v
  return m
}

/** The reference's leg colours: 15 ms and 50 ms. */
export function legBand(ms: number): 'ok' | 'warn' | 'bad' {
  return ms <= 15 ? 'ok' : ms <= 50 ? 'warn' : 'bad'
}

export interface Geometry {
  /**
   * Each stretch of one colour: an SVG path and its band. A run between gaps
   * is cut halfway between two points whose bands differ, so every point is
   * drawn in its own band; a lone point is a dot.
   */
  lines: { d: string; band: 'ok' | 'warn' | 'bad'; dot?: { x: number; y: number }; area?: string }[]
  /** Each outage: one bar along the bottom. */
  down: { x: number; y: number; w: number; h: number }[]
  /** The newest slot's mark, or none when the newest slot is a gap. */
  last: { x: number; y: number; down: boolean; band: 'ok' | 'warn' | 'bad' } | null
}

export function geometry(series: Slot[], w: number, h: number, max: number): Geometry {
  const out: Geometry = { lines: [], down: [], last: null }
  if (series.length === 0 || w <= 0 || h <= 0) return out
  const downY = h - PAD
  const plotTop = PAD
  const plotH = Math.max(1, downY - DOWN_GAP - plotTop)
  const left = PAD
  const right = w - PAD
  const step = series.length > 1 ? (right - left) / (series.length - 1) : 0
  const yOf = (v: number) => plotTop + plotH - (Math.min(Math.max(v, 0), max) / max) * plotH
  // The area under a stretch reaches down to zero on the shared scale
  // (2026-09-25): a jump from 3 ms to 43 ms reads as a mass, not a hairline.
  const base = plotTop + plotH
  const areaOf = (pts: { x: number; y: number }[]) =>
    `M${pts[0].x.toFixed(2)} ${base.toFixed(2)} ` +
    pts.map((p) => `L${p.x.toFixed(2)} ${p.y.toFixed(2)}`).join(' ') +
    ` L${pts[pts.length - 1].x.toFixed(2)} ${base.toFixed(2)} Z`
  let run: { x: number; y: number; v: number }[] = []
  const pathOf = (pts: { x: number; y: number }[]) =>
    pts.map((p, i) => `${i === 0 ? 'M' : 'L'}${p.x.toFixed(2)} ${p.y.toFixed(2)}`).join(' ')
  const flushLine = () => {
    if (run.length === 1) {
      out.lines.push({ d: '', band: legBand(run[0].v), dot: { x: run[0].x, y: run[0].y } })
    } else if (run.length > 1) {
      let band = legBand(run[0].v)
      let seg: { x: number; y: number }[] = [{ x: run[0].x, y: run[0].y }]
      for (let i = 1; i < run.length; i++) {
        const here = legBand(run[i].v)
        if (here === band) {
          seg.push({ x: run[i].x, y: run[i].y })
          continue
        }
        // The colour changes halfway: each side of the cut is its own point's.
        const mid = { x: (run[i - 1].x + run[i].x) / 2, y: (run[i - 1].y + run[i].y) / 2 }
        seg.push(mid)
        out.lines.push({ d: pathOf(seg), band, area: areaOf(seg) })
        seg = [mid, { x: run[i].x, y: run[i].y }]
        band = here
      }
      out.lines.push({ d: pathOf(seg), band, area: areaOf(seg) })
    }
    run = []
  }
  let downRun: { x0: number; x1: number } | null = null
  const flushDown = () => {
    if (!downRun) return
    out.down.push({ x: downRun.x0 - 1, y: downY - 1.5, w: Math.max(2, downRun.x1 - downRun.x0 + 2), h: 3 })
    downRun = null
  }
  series.forEach((p, i) => {
    const x = left + i * step
    if (!p) {
      flushLine()
      flushDown()
      return
    }
    if ('down' in p) {
      flushLine()
      if (downRun) downRun.x1 = x
      else downRun = { x0: x, x1: x }
      return
    }
    flushDown()
    run.push({ x, y: yOf(p.v), v: p.v })
  })
  flushLine()
  flushDown()
  const lastSlot = series[series.length - 1]
  if (lastSlot) {
    const x = left + (series.length - 1) * step
    out.last =
      'down' in lastSlot
        ? { x, y: downY, down: true, band: 'bad' }
        : { x, y: yOf(lastSlot.v), down: false, band: legBand(lastSlot.v) }
  }
  return out
}
