// The Apps view (2026-12-25, design/apps.md): the programs using the
// network, busiest first, each with its rates, its last minute as a strip
// and its totals, then what no program accounts for, and the round trip
// this computer's own connections see. A view of its own, like Settings,
// reached from the header while `apps` or `sockets` is on. Its words come
// from the panel's Rust side; where they come from is behind the (i).
//
// It reads the same view the main window does, every two seconds: the
// agent reads the system's table every three while the window is open.
// Until the first interval is over the rows are a skeleton.

import { ArrowDown, ArrowUp, Info } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import Skeleton from './components/Skeleton'
import { useFitHeight } from './fit'
import { clock, type AppView, type AppsView } from './types'

/** The strip's slots: the reference's twenty readings, a minute at 3 s. */
const SLOTS = 20

/** The last minute as stacked bars, download under upload, scaled to the row's own busiest moment. */
function Strip({ hist }: { hist: AppView['hist'] }) {
  const w = 120
  const h = 14
  const slot = w / SLOTS
  const peak = Math.max(1024, ...hist.map((p) => p[1] + p[2]))
  const shown = hist.slice(-SLOTS)
  const start = SLOTS - shown.length
  return (
    <svg className="app-strip" width={w} height={h} viewBox={`0 0 ${w} ${h}`} aria-hidden="true" data-app-strip="">
      <line x1={0} y1={h - 0.5} x2={w} y2={h - 0.5} stroke="var(--line)" />
      {shown.map((p, i) => {
        const x = (start + i) * slot + 0.5
        const down = Math.min(h, (h * p[1]) / peak)
        const up = Math.min(h - down, (h * p[2]) / peak)
        return (
          <g key={p[0]}>
            {down > 0 ? <rect x={x} y={h - down} width={slot - 1} height={down} fill="var(--sig-beyond)" /> : null}
            {up > 0 ? <rect x={x} y={h - down - up} width={slot - 1} height={up} fill="var(--ink-4)" /> : null}
          </g>
        )
      })}
    </svg>
  )
}

function Rates({ row }: { row: AppView }) {
  return (
    <span className="app-rates">
      <ArrowDown size={11} strokeWidth={2} aria-label="down" />
      <span data-app-down="">{row.down}</span>
      <ArrowUp size={11} strokeWidth={2} aria-label="up" />
      <span data-app-up="">{row.up}</span>
    </span>
  )
}

function Row({ row }: { row: AppView }) {
  const sub = [row.conns > 0 ? `${row.conns} ${row.conns === 1 ? 'connection' : 'connections'}` : null, row.rtt, row.total]
    .filter((p) => p !== null)
    .join(' · ')
  return (
    <div className={row.other_user ? 'app-row theirs' : 'app-row'} data-app={row.name}>
      <div className="app-line">
        <span className="app-name">{row.name}</span>
        <Rates row={row} />
      </div>
      <div className="app-line app-sub">
        <Strip hist={row.hist} />
        <span>{sub}</span>
      </div>
    </div>
  )
}

export default function Apps({ apps, tzOffsetS, onClose }: { apps: AppsView; tzOffsetS: number; onClose: () => void }) {
  const root = useRef<HTMLDivElement>(null)
  const [tip, setTip] = useState(false)
  const [timingTip, setTimingTip] = useState(false)
  useFitHeight(root)
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [onClose])

  return (
    <div className="panel settings-panel" data-apps-view="">
      <div className="scroll">
        <div className="settings apps" ref={root}>
          <div className="settings-title">
            <h1>Apps</h1>
            <button type="button" onClick={onClose}>
              Back
            </button>
          </div>
          {apps.apps ? (
            <section className="settings-section" aria-labelledby="apps-using" aria-busy={apps.collecting}>
              <div className="settings-label-row">
                <div className="settings-label" id="apps-using">
                  Using the network
                </div>
                <button
                  type="button"
                  className="i"
                  aria-label="Where these come from"
                  aria-expanded={tip}
                  onClick={() => setTip((t) => !t)}
                  data-apps-info=""
                >
                  <Info size={11} strokeWidth={2} aria-hidden="true" />
                </button>
              </div>
              {tip ? (
                <div className="module-tip apps-tip" data-apps-tip="">
                  <div>Each TCP connection's own counters, read on this computer.</div>
                  <div>Other: QUIC and other UDP, programs not found, overhead.</div>
                  {apps.since !== null ? <div>Totals since {clock(apps.since, tzOffsetS)}.</div> : null}
                </div>
              ) : null}
              {apps.collecting ? (
                <Skeleton rows={4} label="Reading this computer's connections" />
              ) : (
                <div className="app-rows">
                  {apps.rows.length === 0 ? <div className="app-none">No program is using the network</div> : null}
                  {apps.rows.map((r) => (
                    <Row key={`${r.other_user}-${r.name}`} row={r} />
                  ))}
                  {apps.other ? (
                    <div className="app-row other" data-app-other="">
                      <div className="app-line">
                        <span className="app-name">{apps.other.name}</span>
                        <Rates row={apps.other} />
                      </div>
                    </div>
                  ) : null}
                </div>
              )}
            </section>
          ) : null}
          {apps.timing !== null || apps.timing_absent !== null || apps.timing_collecting ? (
            <section className="settings-section" aria-labelledby="apps-timing" data-apps-timing="">
              <div className="settings-label" id="apps-timing">
                As your apps see it
              </div>
              {apps.timing_collecting ? (
                <Skeleton rows={1} label="Timing this computer's connections" />
              ) : (
                <div className="module-line">
                  <span data-apps-timing-line="">{apps.timing ?? apps.timing_absent}</span>
                  {apps.timing_tip.length ? (
                    <button
                      type="button"
                      className="i"
                      aria-label="What the timing is made of"
                      aria-expanded={timingTip}
                      onClick={() => setTimingTip((t) => !t)}
                      data-apps-timing-info=""
                    >
                      <Info size={11} strokeWidth={2} aria-hidden="true" />
                    </button>
                  ) : null}
                </div>
              )}
              {timingTip ? (
                <div className="module-tip apps-tip" data-apps-timing-tip="">
                  {apps.timing_tip.map((l) => (
                    <div key={l}>{l}</div>
                  ))}
                </div>
              ) : null}
            </section>
          ) : null}
        </div>
      </div>
    </div>
  )
}
