// The Wi-Fi signal under the Wi-Fi leg (signal.ts has the rules). Drawn at
// its real pixel width, measured, on the sparkline's own x positions; the
// newest bar pulses in CSS only while the data is live, and holds still for
// reduced motion.

import { useLayoutEffect, useRef, useState } from 'react'

import type { ChartPoint, PanelEvent } from '../types'
import { STRIP_H, stripGeometry, summary } from './signal'

export function SignalStrip({ spark, marks, live }: { spark: ChartPoint[]; marks: PanelEvent[]; live: boolean }) {
  const box = useRef<HTMLSpanElement>(null)
  const [w, setW] = useState(0)
  useLayoutEffect(() => {
    const el = box.current
    if (!el) return
    const measure = () => setW(el.getBoundingClientRect().width)
    measure()
    const ro = new ResizeObserver(measure)
    ro.observe(el)
    return () => ro.disconnect()
  }, [])
  const g = stripGeometry(spark, marks, w)
  const label = summary(spark, marks)
  return (
    <span className="sigstrip" ref={box} data-testid="signal-strip">
      {w > 0 ? (
        <svg width={w} height={STRIP_H} role="img" aria-label={label}>
          <title>{label}</title>
          {g.rail ? <line className="rail" x1={g.rail.x1} x2={g.rail.x2} y1={g.rail.y} y2={g.rail.y} /> : null}
          {g.bars.map((b, i) => (
            <rect
              key={i}
              className={`${b.zone}${b.newest && live ? ' now' : ''}`}
              x={b.x}
              y={b.y}
              width={b.w}
              height={b.h}
              rx={Math.min(0.8, b.w / 3)}
              data-signal-bar={b.dbm}
            />
          ))}
          {g.marks.map((m, i) => {
            // A target wider than the rule, kept inside the box.
            const hx = Math.max(0, m.x - 3)
            return (
              <g key={`m${i}`} className="mark" data-signal-mark={m.kind}>
                <title>{m.text}</title>
                <rect className="hit" x={hx} y={0} width={Math.min(w, m.x + 3) - hx} height={STRIP_H} />
                <line x1={m.x} x2={m.x} y1={0} y2={STRIP_H} />
              </g>
            )
          })}
        </svg>
      ) : null}
    </span>
  )
}
