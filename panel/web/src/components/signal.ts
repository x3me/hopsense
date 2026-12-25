// The Wi-Fi signal under the Wi-Fi leg (2026-09-28): the same 36 five-second slots as the
// path's sparklines, one bar a slot, drawn on the sparkline's own x
// positions, so each bar sits under the latency point from the same five
// seconds. Its rules:
// - the height is the reading on a fixed scale, −90 dBm at the floor and
//   −30 at the top, the same on every machine, so a 2 dB wobble at a desk
//   is never drawn as a cliff;
// - the colour is the reading's zone, the device page's and the Signal
//   fact's: good at or above −67 dBm, fair at or above −75, weak below;
//   each bar keeps its own;
// - a slot with no reading is empty over a faint rail, never a weak bar;
// - a roam, a drop, a band or a channel change is a dashed rule where it
//   happened, with the event's own words on hover;
// - the newest bar pulses while the view is live, as the legs' ring does.
//
// Geometry only, no DOM, as in spark.ts, so a test can check that nothing
// lands outside the box.

import type { ChartPoint, PanelEvent } from '../types'
import { PAD, SLOTS } from './spark'

export const DBM_FLOOR = -90
export const DBM_CEIL = -30
export const BUCKET_S = 5
export const STRIP_H = 14
/** Below this pitch the bars touch: a gap between them would be under a pixel. */
const GAPPED_PITCH = 2.4

export type Zone = 'ok' | 'warn' | 'bad'

/** The Signal fact's zones: good, fair, weak. */
export function zoneOf(dbm: number): Zone {
  return dbm >= -67 ? 'ok' : dbm >= -75 ? 'warn' : 'bad'
}

/** Where a reading sits on the fixed scale, 0 at −90 dBm and 1 at −30. */
export function frac(dbm: number): number {
  return Math.min(1, Math.max(0, (dbm - DBM_FLOOR) / (DBM_CEIL - DBM_FLOOR)))
}

/** The last `n` points' readings, newest last; a point without one is a gap. */
export function sigSlots(points: ChartPoint[], n = SLOTS): (number | null)[] {
  const out = points.slice(-n).map((p) => (p && typeof p.sig === 'number' ? p.sig : null))
  while (out.length < n) out.unshift(null)
  return out
}

/** Whether there is anything to draw: a reading somewhere in the window. */
export function hasSignal(points: ChartPoint[], n = SLOTS): boolean {
  return sigSlots(points, n).some((v) => v !== null)
}

export interface StripGeometry {
  bars: { x: number; y: number; w: number; h: number; zone: Zone; dbm: number; newest: boolean }[]
  marks: { x: number; kind: string; text: string }[]
  rail: { x1: number; x2: number; y: number } | null
}

export function stripGeometry(points: ChartPoint[], events: PanelEvent[], w: number, h = STRIP_H, n = SLOTS): StripGeometry {
  const out: StripGeometry = { bars: [], marks: [], rail: null }
  if (w <= 0 || h <= 0) return out
  const sig = sigSlots(points, n)
  // The sparkline's own positions (spark.ts `geometry`): point i at
  // PAD + i * step across the same width.
  const left = PAD
  const right = w - PAD
  const step = n > 1 ? (right - left) / (n - 1) : 0
  const barW = step >= GAPPED_PITCH ? Math.min(3, step * 0.66) : Math.max(0.5, step)
  out.rail = { x1: left - barW / 2, x2: right + barW / 2, y: h - 0.25 }
  sig.forEach((v, i) => {
    if (v === null) return
    const bh = Math.max(2, frac(v) * h)
    out.bars.push({ x: left + i * step - barW / 2, y: h - bh, w: barW, h: bh, zone: zoneOf(v), dbm: v, newest: i === n - 1 })
  })
  const window = points.slice(-n)
  if (window.length > 0) {
    // Slot i is the bucket from t0 + 5 i, drawn at its middle; an event is
    // placed by its own time between them.
    const t0 = window[window.length - 1].t - (n - 1) * BUCKET_S
    for (const e of events) {
      const at = (e.ts - t0 - BUCKET_S / 2) / BUCKET_S
      if (at < -0.5 || at > n - 0.5) continue
      out.marks.push({ x: Math.min(right + barW / 2, Math.max(left - barW / 2, left + at * step)), kind: e.kind, text: e.text })
    }
  }
  return out
}

function dbmText(dbm: number): string {
  return `${Math.round(dbm)}`.replace('-', '−')
}

/** The strip in words, for its label and hover. */
export function summary(points: ChartPoint[], events: PanelEvent[], n = SLOTS): string {
  const sig = sigSlots(points, n)
  const vals = sig.filter((v): v is number => v !== null)
  if (vals.length === 0) return 'Wi-Fi signal, the last three minutes: no reading'
  const lo = Math.min(...vals)
  const hi = Math.max(...vals)
  const now = sig[sig.length - 1]
  const parts = [
    `Wi-Fi signal, the last three minutes: ${lo === hi ? dbmText(lo) : `${dbmText(lo)} to ${dbmText(hi)}`} dBm`,
    now !== null ? `now ${dbmText(now)} dBm` : 'no reading now',
    ...events.map((e) => e.text),
  ]
  return parts.join(' · ')
}
