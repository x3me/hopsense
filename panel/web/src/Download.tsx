import { useEffect, useRef, useState } from 'react'
import { ask } from './bridge'
import { Choice } from './Choice'
import { useFitHeight } from './fit'
import { SavedReport, WINDOWS, type Saved } from './SavedReport'

/**
 * "Download a report" (2026-10-16): the report file for the last hour, 6 or
 * 24, saved to Downloads for the person's provider to open at
 * hopsense.net/report, with the message to send it with. In place of the
 * tray's "Copy report", whose day of plain text that page cannot read; the
 * report itself is too large to paste (an hour is 34 KB gzipped, 45,000
 * characters as text). Reached from the ⋯ menu and from the tray's
 * "Download a report" (`--download`), which opens the window at it
 * (`first`): then the window fits this view alone.
 */
export default function Download({ onClose, first = false }: { onClose: () => void; first?: boolean }) {
  const root = useRef<HTMLDivElement>(null)
  const generation = useRef(0)
  const [hours, setHours] = useState(1)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const [saved, setSaved] = useState<Saved | null>(null)
  useEffect(() => () => { ++generation.current }, [])
  useFitHeight(root, { floor: !first })
  async function download() {
    const id = ++generation.current
    setBusy(true); setError(''); setSaved(null)
    try {
      const s = await ask<Saved>('report_download', { hours })
      if (id === generation.current) setSaved(s)
    } catch (e) {
      if (id === generation.current) setError(String(e))
    } finally {
      if (id === generation.current) setBusy(false)
    }
  }
  async function close() {
    ++generation.current
    await ask('support_mode', { enabled: false }).catch(() => {})
    onClose()
  }
  return <div className="panel support-panel"><div className="scroll"><div className="support-editor" ref={root}>
    <div className="support-title"><h1>Download a report</h1><button type="button" onClick={() => void close()}>Back</button></div>
    <p>A file for your provider: what this computer measured, with the networks it used and their public addresses. Downloading sends nothing.</p>
    <Choice label="How far back?" name="hours" options={WINDOWS} value={hours} onChange={h => { setHours(h); setSaved(null) }} disabled={busy} />
    <button type="button" disabled={busy} onClick={() => void download()}>{busy ? 'Downloading…' : 'Download'}</button>
    {saved ? <SavedReport saved={saved} /> : null}
    {error ? <p role="alert">{error}</p> : null}
  </div></div></div>
}
