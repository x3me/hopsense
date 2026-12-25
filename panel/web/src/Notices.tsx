// The notification switches in Settings (2026-10-04): three, all on unless turned
// off. The agent owns them; the page asks it (`set_notices`, a request
// file) and shows what the agent says back in `live.json`, with progress
// beside the switches until it has, and a retry if it never does.

import { LoaderCircle } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { ask } from './bridge'
import type { NoticeSwitches } from './types'

/** How long the agent has to say the change back before the page gives up. */
export const CONFIRM_MS = 10_000

const SWITCHES: { key: keyof NoticeSwitches; label: string }[] = [
  { key: 'outages', label: 'Outages' },
  { key: 'wifi', label: 'Wi-Fi problems' },
  { key: 'quality', label: 'Internet quality' },
]

const same = (a: NoticeSwitches, b: NoticeSwitches) =>
  a.outages === b.outages && a.wifi === b.wifi && a.quality === b.quality

export default function Notices({ notices, stale }: { notices: NoticeSwitches; stale: boolean }) {
  // What was asked for and not yet said back; then what to retry.
  const [pending, setPending] = useState<NoticeSwitches | null>(null)
  const [failed, setFailed] = useState<NoticeSwitches | null>(null)
  const timer = useRef<number | undefined>(undefined)

  useEffect(() => {
    if (pending !== null && same(pending, notices)) {
      window.clearTimeout(timer.current)
      setPending(null)
    }
    // The agent took it after all, only late: nothing failed.
    if (failed !== null && same(failed, notices)) setFailed(null)
  }, [pending, failed, notices])
  useEffect(() => () => window.clearTimeout(timer.current), [])

  const send = (wanted: NoticeSwitches) => {
    setFailed(null)
    setPending(wanted)
    window.clearTimeout(timer.current)
    const giveUp = () => {
      setPending(null)
      setFailed(wanted)
    }
    timer.current = window.setTimeout(giveUp, CONFIRM_MS)
    ask('set_notices', { ...wanted }).catch(() => {
      window.clearTimeout(timer.current)
      giveUp()
    })
  }

  const shown = pending ?? notices
  return (
    <section className="settings-section" aria-labelledby="settings-notices">
      <div className="settings-label-row">
        <div className="settings-label" id="settings-notices">
          Notifications
        </div>
        {pending !== null ? (
          <span role="status" aria-label="Saving" className="settings-saving">
            <LoaderCircle className="spin" size={11} strokeWidth={2} aria-hidden="true" />
          </span>
        ) : null}
      </div>
      <div className="settings-switches">
        {SWITCHES.map(({ key, label }) => (
          <label key={key} className="settings-switch">
            <input
              type="checkbox"
              role="switch"
              checked={shown[key]}
              disabled={stale || pending !== null}
              onChange={(e) => send({ ...shown, [key]: e.target.checked })}
            />
            <span>{label}</span>
          </label>
        ))}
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
