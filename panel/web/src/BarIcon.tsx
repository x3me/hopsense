// The tray icon on a Linux bar: whether it is there at all (2026-12-26),
// and what it shows, the index as digits or the gauge alone (2026-12-25,
// Nexthop's display mode). The agent owns both; the page asks it
// (`set_tray_icon`, `set_tray_display`, request files) and shows what the
// agent says back in `live.json`, with progress beside the switch until it
// has, and a retry if it never does, as the notification switches do. Only
// an agent whose tray draws digits says the display, so the section is
// there on Linux alone; the icon's own switch only where the agent offers
// it (an agent before 0.1.97 does not).

import { LoaderCircle } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { ask } from './bridge'
import { CONFIRM_MS } from './Notices'
import type { TrayIconChoice } from './types'

type Display = 'digits' | 'icon'

/** One switch's request to the agent: progress until it says the value back, then a retry if it never does. */
function useAsked<T>(said: T, command: string, args: (wanted: T) => Record<string, unknown>) {
  const [pending, setPending] = useState<T | null>(null)
  const [failed, setFailed] = useState<T | null>(null)
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => {
    if (pending !== null && pending === said) {
      window.clearTimeout(timer.current)
      setPending(null)
    }
    if (failed !== null && failed === said) setFailed(null)
  }, [pending, failed, said])
  useEffect(() => () => window.clearTimeout(timer.current), [])

  const send = (wanted: T) => {
    setFailed(null)
    setPending(wanted)
    window.clearTimeout(timer.current)
    const giveUp = () => {
      setPending(null)
      setFailed(wanted)
    }
    timer.current = window.setTimeout(giveUp, CONFIRM_MS)
    ask(command, args(wanted)).catch(() => {
      window.clearTimeout(timer.current)
      giveUp()
    })
  }
  return { pending, failed, send, shown: pending ?? said }
}

export default function BarIcon({ display, icon, stale }: { display: Display; icon: TrayIconChoice | null; stale: boolean }) {
  const score = useAsked<Display>(display, 'set_tray_display', (d) => ({ digits: d === 'digits' }))
  const inBar = icon !== 'off' && icon !== 'nexthop'
  const there = useAsked<boolean>(inBar, 'set_tray_icon', (shown) => ({ shown }))
  const busy = score.pending !== null || there.pending !== null
  const failed = there.failed !== null ? () => there.send(there.failed as boolean) : score.failed !== null ? () => score.send(score.failed as Display) : null

  return (
    <section className="settings-section" aria-labelledby="settings-bar-icon" data-bar-icon="">
      <div className="settings-label-row">
        <div className="settings-label" id="settings-bar-icon">
          Bar icon
        </div>
        {busy ? (
          <span role="status" aria-label="Saving" className="settings-saving">
            <LoaderCircle className="spin" size={11} strokeWidth={2} aria-hidden="true" />
          </span>
        ) : null}
      </div>
      <div className="settings-switches">
        {icon !== null ? (
          <div className="module-row">
            <label className="settings-switch">
              <input
                type="checkbox"
                role="switch"
                checked={there.shown}
                disabled={stale || there.pending !== null}
                onChange={(e) => there.send(e.target.checked)}
              />
              <span>Show the icon</span>
            </label>
            {!there.shown ? (
              <div className="module-under" data-icon-out="">
                {icon === 'nexthop' && there.pending === null ? "Nexthop's widget is on the bar" : 'Open HopSense from the app launcher'}
              </div>
            ) : null}
          </div>
        ) : null}
        <label className="settings-switch">
          <input
            type="checkbox"
            role="switch"
            checked={score.shown === 'digits'}
            disabled={stale || score.pending !== null || !there.shown}
            onChange={(e) => score.send(e.target.checked ? 'digits' : 'icon')}
          />
          <span>Show the score</span>
        </label>
      </div>
      {failed !== null ? (
        <div role="alert" className="settings-failed">
          Not saved
          <button type="button" onClick={failed}>
            Retry
          </button>
        </div>
      ) : null}
    </section>
  )
}
