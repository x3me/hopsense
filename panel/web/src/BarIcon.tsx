// What the tray icon shows on a Linux bar (2026-12-25): the index as
// digits, or the gauge alone (Nexthop's display mode). The agent owns the
// choice; the page asks it (`set_tray_display`, a request file) and shows
// what the agent says back in `live.json`, with progress beside the switch
// until it has, and a retry if it never does, as the notification
// switches do. Only an agent whose tray draws digits says it, so the
// section is there on Linux alone.

import { LoaderCircle } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { ask } from './bridge'
import { CONFIRM_MS } from './Notices'

type Display = 'digits' | 'icon'

export default function BarIcon({ display, stale }: { display: Display; stale: boolean }) {
  const [pending, setPending] = useState<Display | null>(null)
  const [failed, setFailed] = useState<Display | null>(null)
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => {
    if (pending !== null && pending === display) {
      window.clearTimeout(timer.current)
      setPending(null)
    }
    if (failed !== null && failed === display) setFailed(null)
  }, [pending, failed, display])
  useEffect(() => () => window.clearTimeout(timer.current), [])

  const send = (wanted: Display) => {
    setFailed(null)
    setPending(wanted)
    window.clearTimeout(timer.current)
    const giveUp = () => {
      setPending(null)
      setFailed(wanted)
    }
    timer.current = window.setTimeout(giveUp, CONFIRM_MS)
    ask('set_tray_display', { digits: wanted === 'digits' }).catch(() => {
      window.clearTimeout(timer.current)
      giveUp()
    })
  }

  const shown = pending ?? display
  return (
    <section className="settings-section" aria-labelledby="settings-bar-icon" data-bar-icon="">
      <div className="settings-label-row">
        <div className="settings-label" id="settings-bar-icon">
          Bar icon
        </div>
        {pending !== null ? (
          <span role="status" aria-label="Saving" className="settings-saving">
            <LoaderCircle className="spin" size={11} strokeWidth={2} aria-hidden="true" />
          </span>
        ) : null}
      </div>
      <div className="settings-switches">
        <label className="settings-switch">
          <input
            type="checkbox"
            role="switch"
            checked={shown === 'digits'}
            disabled={stale || pending !== null}
            onChange={(e) => send(e.target.checked ? 'digits' : 'icon')}
          />
          <span>Show the score</span>
        </label>
      </div>
      {failed !== null ? (
        <div role="alert" className="settings-failed">
          Not saved
          <button type="button" onClick={() => send(failed)}>
            Retry
          </button>
        </div>
      ) : null}
    </section>
  )
}
