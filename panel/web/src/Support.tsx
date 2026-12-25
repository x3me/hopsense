import { useEffect, useRef, useState } from 'react'
import { ask } from './bridge'
import { Choice } from './Choice'
import { useFitHeight } from './fit'
import { SavedReport, WINDOWS, type Saved } from './SavedReport'

type Preview = { report: { id: string; agent?: { events: unknown[]; files: { name: string; status: string }[]; panic?: unknown } }; destination: string | null; bytes: number }

const CATEGORIES: [string, string][] = [['connection', 'Connection problem'], ['installation', 'Installation or enrollment'], ['app', 'App stopped or crashed'], ['dashboard', 'Dashboard problem'], ['other', 'Something else']]

export default function Support({ onClose }: { onClose: () => void }) {
  const root = useRef<HTMLDivElement>(null)
  const generation = useRef(0)
  const [description, setDescription] = useState('')
  const [category, setCategory] = useState('connection')
  const [hours, setHours] = useState(1)
  const [preview, setPreview] = useState<Preview | null>(null)
  const [busy, setBusy] = useState('')
  const [error, setError] = useState('')
  const [saved, setSaved] = useState<Saved | null>(null)
  const [receipt, setReceipt] = useState<{ id: string; expires_at: string } | null>(null)
  const [consent, setConsent] = useState(false)
  useEffect(() => () => { ++generation.current }, [])
  useFitHeight(root)
  async function action(kind: string, run: () => Promise<void>) {
    const id = ++generation.current
    setBusy(kind); setError('')
    try { await run() } catch (e) { if (id === generation.current) setError(String(e)) }
    finally { if (id === generation.current) setBusy('') }
  }
  async function close() {
    ++generation.current
    await ask('support_mode', { enabled: false })
    onClose()
  }
  return <div className="panel support-panel"><div className="scroll"><div className="support-editor" ref={root}>
    <div className="support-title"><h1>Report a problem</h1><button type="button" disabled={busy === 'Sending'} onClick={() => void close()}>Back</button></div>
    {receipt ? <div role="status"><h2>Report received</h2><p>Reference: <strong>{receipt.id}</strong></p><p>Available to your provider’s support team until {new Date(receipt.expires_at).toLocaleDateString()}.</p></div> : <>
    {!preview ? <form onSubmit={e => { e.preventDefault(); void action('Preparing', async () => {
      const id = generation.current
      const p = await ask<Preview>('support_prepare', { description, category, hours })
      if (id === generation.current) setPreview(p)
    }) }}>
      <p>Prepare a local report to review. Nothing is sent until you choose Send report.</p>
      <Choice label="What went wrong?" name="category" options={CATEGORIES} value={category} onChange={setCategory} disabled={!!busy} pairs />
      <Choice label="When?" name="hours" options={WINDOWS} value={hours} onChange={setHours} disabled={!!busy} />
      <label>Describe the problem<textarea minLength={5} maxLength={4000} required rows={4} value={description} onChange={e => setDescription(e.target.value)} disabled={!!busy} placeholder="What happened, when, and what were you expecting?" /></label>
      <p>Do not include passwords or enrollment codes in your description.</p>
      <button type="submit" disabled={!!busy}>{busy ? 'Preparing report…' : 'Prepare report'}</button>
    </form> : <>
      <h2>Review your report</h2>
      <p>{Math.ceil(preview.bytes / 1024)} KiB · {preview.report.agent?.events.length ?? 0} diagnostic event summaries</p>
      <p>Send report sends this report: your description, app version and OS family, available status and diagnostic event categories. It excludes raw log messages, keys, network names, addresses, browsing history and memory dumps.</p>
      <p>Download report saves a file with this report and, for the chosen window, the connection’s measurements, the networks used with their public addresses, and HopSense’s reading of them. Your provider can open it at hopsense.net/report. Downloading sends nothing.</p>
      <ul>{preview.report.agent?.files.map(f => <li key={f.name}>{f.name}: {f.status}</li>)}</ul>
      {preview.report.agent?.panic ? <p>A minimal Rust panic record is included. This is not a native crash dump.</p> : <p>No Rust panic record is attached. This does not rule out a crash.</p>}
      <details><summary>View exact report</summary><pre>{JSON.stringify(preview.report, null, 2)}</pre></details>
      <button type="button" disabled={!!busy} onClick={() => { setPreview(null); setConsent(false); setSaved(null) }}>Edit description</button>
      {preview.destination ? <><p>Destination: {preview.destination}. Reports expire after seven days. You can delete a sent report from your dashboard.</p><label className="support-consent"><input type="checkbox" checked={consent} onChange={e => setConsent(e.target.checked)} disabled={!!busy} />I reviewed this report and agree to send it to my provider’s support team.</label></> : <p>This device has no assigned sink. Save the report and attach it in your home dashboard.</p>}
      <div className="support-buttons"><button type="button" disabled={!!busy || !consent || !preview.destination} onClick={() => void action('Sending', async () => setReceipt(await ask('support_send', { id: preview.report.id, consent })))}>Send report</button>
      <button type="button" disabled={!!busy || !!saved} onClick={() => void action('Downloading', async () => setSaved(await ask<Saved>('support_save', { id: preview.report.id })))}>Download report</button></div>
      {saved ? <SavedReport saved={saved} /> : null}
    </>}
    </>}
    {busy ? <p role="status">{busy} report…{busy === 'Sending' ? ' This may take up to 15 seconds.' : ''}</p> : null}
    {error ? <p role="alert">{error}</p> : null}
  </div></div></div>
}
