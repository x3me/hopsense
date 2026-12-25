// "Connect" (2026-10-24): an unenrolled computer connects from Settings.
// One field for the link or code; a second for the server, shown only once
// what was typed is a bare code, because a link carries its server.
//
// The page never enrols. It asks the Rust side to write a request for the
// agent (`connect_request`), follows it (`connect_status`) until the agent
// answers, and withdraws it (`connect_cancel`) if nothing took it in time.
// The form holds the window open (`connect_mode`): the link is usually
// copied from another window.
//
// Signing in (2026-10-24): where
// the brand has home services, the form leads with "Sign in to connect".
// The agent answers with the page to finish on, which the Rust side opens
// in the browser (`connect_open`), and the form waits there until a home
// takes the computer in or the person cancels (`connect_stop`).

import { Link2, LogIn } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { ask } from './bridge'
import { Choice } from './Choice'
import type { ConnectOutcome, ConnectStatus, HomeService } from './types'

// How often the page looks, how long it waits for the agent to take the
// request before withdrawing it, and when it says it is still waiting.
export const POLL_MS = 1000
export const PICKUP_MS = 30_000
export const SLOW_MS = 30_000

type Phase =
  | { kind: 'closed' }
  | { kind: 'form'; problem: string | null }
  | { kind: 'asking'; id: string | null; taken: boolean; slow: boolean }
  | { kind: 'signing-in'; id: string; message: string; problem: string | null }
  | { kind: 'done'; outcome: ConnectOutcome }
  | { kind: 'withdrawn' }

/**
 * The service suggested for this computer's time zone: the first whose
 * zones name it (an IANA name, or a prefix ending in `/`), else the first.
 */
export function suggested(services: HomeService[], zone: string): string {
  const hit = services.find((s) => (s.zones ?? []).some((z) => (z.endsWith('/') ? zone.startsWith(z) : zone === z)))
  return (hit ?? services[0])?.url ?? ''
}

function timeZone(): string {
  try {
    return Intl.DateTimeFormat().resolvedOptions().timeZone ?? ''
  } catch {
    return ''
  }
}

/** A link carries its server; anything else typed is a code that needs one. */
export function needsServer(entry: string): boolean {
  const e = entry.trim()
  return e !== '' && !e.includes('://') && !e.includes('/e/')
}

export default function Connect({
  enrolled,
  stale,
  intent,
  site,
  services,
  onBusyChange,
}: {
  /** Connected already: nothing to offer, but an answer being followed stays. */
  enrolled: boolean
  stale: boolean
  /** Opened by the tray at the form (`--connect`). */
  intent: boolean
  /** The brand has a website, where an account is made (`/start`). */
  site: boolean
  /** The brand's home services, where a person can sign in instead. */
  services: HomeService[]
  onBusyChange?: (busy: boolean) => void
}) {
  const [phase, setPhase] = useState<Phase>(intent && !enrolled ? { kind: 'form', problem: null } : { kind: 'closed' })
  const [entry, setEntry] = useState('')
  const [server, setServer] = useState('')
  const [service, setService] = useState('')
  const since = useRef(0)
  // The page is opened once by itself; "Open the page again" after that.
  const opened = useRef<string | null>(null)
  const chosen = services.some((s) => s.url === service) ? service : suggested(services, timeZone())

  useEffect(() => {
    onBusyChange?.(phase.kind === 'asking')
  }, [phase.kind, onBusyChange])

  // Held open while the form is up or a request is out; let go after.
  const holding = phase.kind === 'form' || phase.kind === 'asking' || phase.kind === 'signing-in'
  useEffect(() => {
    ask('connect_mode', { open: holding }).catch(() => {})
  }, [holding])
  useEffect(() => () => void ask('connect_mode', { open: false }).catch(() => {}), [])

  // Escape backs out of the form instead of closing the window.
  useEffect(() => {
    if (phase.kind !== 'form') return
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.stopImmediatePropagation()
      setPhase({ kind: 'closed' })
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [phase.kind])

  // Follow the request until the agent answers. A sign-in keeps its id from
  // asking to signing-in and back to connecting, so this runs once for it.
  const id = phase.kind === 'asking' || phase.kind === 'signing-in' ? phase.id : null
  useEffect(() => {
    if (id === null) return
    let stopped = false
    let timer = 0
    const look = async () => {
      try {
        const s = await ask<ConnectStatus>('connect_status', { id })
        if (stopped) return
        if (s.state === 'done' && s.outcome) {
          const outcome = s.outcome
          setPhase(
            outcome.state === 'connected'
              ? { kind: 'done', outcome }
              : outcome.state === 'cancelled'
                ? { kind: 'closed' }
                : { kind: 'form', problem: outcome.message },
          )
          return
        }
        if (s.state === 'signing-in' && s.outcome) {
          const message = s.outcome.message
          setPhase((p) => (p.kind === 'signing-in' ? p : { kind: 'signing-in', id, message, problem: null }))
          if (opened.current !== id) {
            opened.current = id
            void openPage(id)
          }
        } else if (s.state === 'connecting') {
          // A home took the computer in; the agent is enrolling.
          setPhase((p) => (p.kind === 'signing-in' ? { kind: 'asking', id, taken: true, slow: false } : p))
        }
        const waited = Date.now() - since.current
        if (s.state === 'waiting' && waited > PICKUP_MS) {
          const withdrawn = await ask<boolean>('connect_cancel', { id })
          if (stopped) return
          if (withdrawn) {
            setPhase({ kind: 'withdrawn' })
            return
          }
        }
        const slow = waited > SLOW_MS
        setPhase((p) => {
          if (p.kind !== 'asking') return p
          const taken = p.taken || s.state !== 'waiting'
          return taken === p.taken && slow === p.slow ? p : { ...p, taken, slow }
        })
      } catch (e) {
        if (!stopped) setPhase({ kind: 'form', problem: String(e) })
        return
      }
      if (!stopped) timer = window.setTimeout(look, POLL_MS)
    }
    timer = window.setTimeout(look, POLL_MS)
    return () => {
      stopped = true
      window.clearTimeout(timer)
    }
  }, [id])

  const openPage = async (requestId: string) => {
    try {
      await ask('connect_open', { id: requestId })
    } catch (e) {
      setPhase((p) => (p.kind === 'signing-in' && p.id === requestId ? { ...p, problem: String(e) } : p))
    }
  }

  const signIn = () => {
    if (!chosen) return
    since.current = Date.now()
    setPhase({ kind: 'asking', id: null, taken: false, slow: false })
    ask<string>('connect_sign_in', { service: chosen })
      .then((requestId) => setPhase((p) => (p.kind === 'asking' ? { ...p, id: requestId } : p)))
      .catch((e) => setPhase({ kind: 'form', problem: String(e) }))
  }

  const stop = (requestId: string) => {
    // The agent reads it within a few seconds and stops asking; a sign-in
    // started again replaces this one anyway.
    ask('connect_stop', { id: requestId }).catch(() => {})
    setPhase({ kind: 'closed' })
  }

  const withServer = needsServer(entry)
  const submit = () => {
    if (entry.trim() === '') return
    since.current = Date.now()
    setPhase({ kind: 'asking', id: null, taken: false, slow: false })
    ask<string>('connect_request', { entry, server: withServer ? server : '' })
      .then((requestId) => setPhase((p) => (p.kind === 'asking' ? { ...p, id: requestId } : p)))
      .catch((e) => setPhase({ kind: 'form', problem: String(e) }))
  }

  // Signing in makes an account too, so the website's offer is only for a
  // brand with nowhere to sign in.
  const signUp = site && services.length === 0 ? (
    <button type="button" className="link connect-signup" onClick={() => ask('open_site', { page: '/start' }).catch(() => {})} data-site="/start">
      No account? Get one free
    </button>
  ) : null

  // The snapshot may say enrolled before the answer is read: keep following.
  if (enrolled && (phase.kind === 'closed' || phase.kind === 'form')) return null

  if (phase.kind === 'closed') {
    return (
      <div className="connect">
        <div className="connect-row">
          <button
            type="button"
            className="connect-action"
            disabled={stale}
            title={stale ? 'The agent is not running, so it cannot be asked to connect' : undefined}
            onClick={() => setPhase({ kind: 'form', problem: null })}
          >
            <Link2 size={13} aria-hidden="true" />
            Connect
          </button>
          {signUp}
        </div>
      </div>
    )
  }

  if (phase.kind === 'form') {
    return (
      <form
        className="connect connect-form"
        aria-label="Connect to a service"
        onSubmit={(e) => {
          e.preventDefault()
          submit()
        }}
      >
        {services.length > 0 ? (
          <div className="connect-sign-in">
            {services.length > 1 ? (
              <Choice
                label="Region"
                name="connect-region"
                options={services.map((s): [string, string] => [s.url, s.region])}
                value={chosen}
                onChange={setService}
                disabled={stale}
                pairs={services.length % 2 === 0}
              />
            ) : null}
            <div className="connect-buttons">
              <button type="button" className="connect-go" disabled={stale} onClick={signIn}>
                <LogIn size={13} aria-hidden="true" />
                Sign in to connect
              </button>
            </div>
            <p className="connect-or">Or paste a link or code:</p>
          </div>
        ) : null}
        <label>
          Link or code
          <input
            type="text"
            value={entry}
            autoFocus
            spellCheck={false}
            autoComplete="off"
            placeholder="The whole link, or XXXX-XXXX"
            onChange={(e) => setEntry(e.target.value)}
          />
        </label>
        {withServer ? (
          <label>
            Server (it came with the code)
            <input type="text" value={server} spellCheck={false} autoComplete="off" onChange={(e) => setServer(e.target.value)} />
          </label>
        ) : null}
        {phase.problem !== null ? (
          <p className="connect-problem" role="alert">
            {phase.problem}
          </p>
        ) : null}
        <div className="connect-buttons">
          <button type="submit" className={services.length > 0 ? undefined : 'connect-go'} disabled={entry.trim() === '' || (withServer && server.trim() === '') || stale}>
            Connect
          </button>
          <button type="button" onClick={() => setPhase({ kind: 'closed' })}>
            Cancel
          </button>
        </div>
        {signUp}
      </form>
    )
  }

  if (phase.kind === 'asking') {
    return (
      <div className="connect" aria-busy="true">
        <p role="status">
          {phase.taken ? 'Connecting: asking the server…' : 'Connecting: asking the agent…'}
          {phase.slow ? ' Still waiting for the agent.' : ''}
        </p>
      </div>
    )
  }

  if (phase.kind === 'signing-in') {
    const requestId = phase.id
    return (
      <div className="connect connect-signing-in">
        <p role="status">{phase.message}</p>
        {phase.problem !== null ? (
          <p className="connect-problem" role="alert">
            {phase.problem}
          </p>
        ) : null}
        <div className="connect-buttons">
          <button type="button" onClick={() => void openPage(requestId)}>
            Open the page again
          </button>
          <button type="button" onClick={() => stop(requestId)}>
            Cancel
          </button>
        </div>
      </div>
    )
  }

  if (phase.kind === 'done') {
    return (
      <div className="connect connect-done" role="status">
        <p>{phase.outcome.message}</p>
      </div>
    )
  }

  return (
    <div className="connect" role="alert">
      <p className="connect-problem">The agent did not take the request, so nothing was changed. Is it running?</p>
      <button type="button" onClick={() => setPhase({ kind: 'form', problem: null })}>
        Back
      </button>
    </div>
  )
}
