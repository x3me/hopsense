// One leg's sparkline (spark.ts has the rules). Drawn at its real pixel
// width, measured, so the dot and the ring stay round; the ring pulses in
// CSS only while the data is live, and holds still for reduced motion.

import { useLayoutEffect, useRef, useState } from 'react'

import { DOT_R, RING_R, RING_STROKE, geometry, type Slot } from './spark'

/**
 * Tall enough that a jump shows (2026-09-25): at 18 px the plot between the
 * ring's margins was 5 px, and a leg going from 3 ms to 43 ms moved its
 * line 4 px ("the Y axis doesn't show so big jump"). At 38 px it is 25 px,
 * and 43 ms on the 50 ms floor fills most of it.
 */
export const SPARK_HEIGHT = 38

export function Spark({
  series,
  max,
  live,
  band,
  label,
}: {
  series: Slot[]
  max: number
  /** The newest point is fresh: the ring pulses. */
  live: boolean
  /** A band that overrides the value bands (the tunnel, against its own level). */
  band?: string
  label: string
}) {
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
  const g = geometry(series, w, SPARK_HEIGHT, max)
  const cls = (b: string) => band ?? b
  const last = g.last
  return (
    <span className="spark" ref={box} data-testid="spark">
      {w > 0 ? (
        <svg width={w} height={SPARK_HEIGHT} role="img" aria-label={label}>
          {g.down.map((r, i) => (
            <rect key={`d${i}`} className="bad" x={r.x} y={r.y} width={r.w} height={r.h} rx={1} data-spark-down />
          ))}
          {g.lines.map((l, i) =>
            l.area ? <path key={`a${i}`} className={`area ${cls(l.band)}`} d={l.area} data-spark-area /> : null,
          )}
          {g.lines.map((l, i) =>
            l.dot ? (
              <rect key={`p${i}`} className={cls(l.band)} x={l.dot.x - 0.75} y={l.dot.y - 0.75} width={1.5} height={1.5} />
            ) : (
              <path key={`l${i}`} className={cls(l.band)} d={l.d} data-spark-line />
            ),
          )}
          {last ? (
            <g className={last.down ? 'bad' : cls(last.band)} data-spark-last={last.down ? 'down' : 'measured'}>
              {live ? (
                <circle className="ring" cx={last.x} cy={last.y} r={RING_R} strokeWidth={RING_STROKE} data-spark-ring />
              ) : null}
              <circle className="dot" cx={last.x} cy={last.y} r={DOT_R} />
            </g>
          ) : null}
        </svg>
      ) : null}
    </span>
  )
}
