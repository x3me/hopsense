// "Leave this service": an action in Settings (behind the header's gear), an inline
// confirmation that says what stops and what stays, and the agent's own
// answer once it has left.
//
// The page never leaves anything. It asks the Rust side to write a request
// for the agent (`leave_request`), then follows that request
// (`leave_status`) until the agent has answered, and withdraws it
// (`leave_cancel`) if nothing took it in time. No network here either:
// the agent is the one that tells the service.

import { useEffect, useRef, useState } from 'react'
import { ask } from './bridge'
import type { LeaveOutcome, LeaveStatus } from './types'

// How often the page looks, how long it waits for the agent to take the
// request before withdrawing it, and when it says it is still waiting.
export const POLL_MS = 1000
export const PICKUP_MS = 30_000
export const SLOW_MS = 30_000

type Phase =
  | { kind: 'closed' }
  | { kind: 'confirm' }
  | { kind: 'asking'; id: string | null; taken: boolean; slow: boolean }
  | { kind: 'done'; outcome: LeaveOutcome }
  | { kind: 'withdrawn' }
  | { kind: 'error'; message: string }

export default function Leave({
  enrolled,
  provider,
  stale,
  intent,
  onBusyChange,
}: {
  enrolled: boolean
  provider: string | null
  stale: boolean
  intent: boolean
  /** Told while the agent is being asked, so the view around it can hold. */
  onBusyChange?: (busy: boolean) => void
}) {
  const [phase, setPhase] = useState<Phase>({ kind: 'closed' })
  useEffect(() => {
    onBusyChange?.(phase.kind === 'asking')
  }, [phase.kind, onBusyChange])
  // Kept by the service's name as it was when the person confirmed: the
  // snapshot forgets the provider the moment the agent has left it.
  const [service, setService] = useState(provider ?? 'this service')
  const opened = useRef(false)
  const since = useRef(0)

  useEffect(() => {
    if (phase.kind === 'closed' || phase.kind === 'confirm') setService(provider ?? 'this service')
  }, [provider, phase.kind])

  // Opened by the tray at the confirmation: once, and only for a computer
  // that has something to leave.
  useEffect(() => {
    if (intent && enrolled && !opened.current) {
      opened.current = true
      setPhase({ kind: 'confirm' })
    }
  }, [intent, enrolled])

  // Escape backs out of the confirmation instead of closing the window.
  useEffect(() => {
    if (phase.kind !== 'confirm') return
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.stopImmediatePropagation()
      setPhase({ kind: 'closed' })
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [phase.kind])

  // Follow the request until the agent answers.
  const id = phase.kind === 'asking' ? phase.id : null
  useEffect(() => {
    if (id === null) return
    let stopped = false
    let timer = 0
    const look = async () => {
      try {
        const s = await ask<LeaveStatus>('leave_status', { id })
        if (stopped) return
        if (s.state === 'done' && s.outcome) {
          setPhase({ kind: 'done', outcome: s.outcome })
          return
        }
        const waited = Date.now() - since.current
        if (s.state === 'waiting' && waited > PICKUP_MS) {
          const withdrawn = await ask<boolean>('leave_cancel', { id })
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
        if (!stopped) setPhase({ kind: 'error', message: String(e) })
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

  const confirm = () => {
    since.current = Date.now()
    setPhase({ kind: 'asking', id: null, taken: false, slow: false })
    ask<string>('leave_request')
      .then((requestId) => setPhase((p) => (p.kind === 'asking' ? { ...p, id: requestId } : p)))
      .catch((e) => setPhase({ kind: 'error', message: String(e) }))
  }

  if (phase.kind === 'closed') {
    if (!enrolled) return null
    return (
      <div className="leave">
        <button
          type="button"
          className="leave-action"
          disabled={stale}
          title={stale ? 'The agent is not running, so it cannot be asked to leave' : undefined}
          onClick={() => setPhase({ kind: 'confirm' })}
        >
          Leave this service
        </button>
      </div>
    )
  }

  if (phase.kind === 'confirm') {
    return (
      <div className="leave leave-confirm" role="group" aria-labelledby="leave-title">
        <div className="leave-title" id="leave-title">
          Leave {service}?
        </div>
        <ul>
          <li>{service} will stop receiving measurements from this computer.</li>
          <li>Local history stays on this computer.</li>
          <li>To enrol again you will need a new enrolment link or code.</li>
        </ul>
        <div className="leave-buttons">
          <button type="button" className="leave-confirm-button" onClick={confirm}>
            Leave
          </button>
          <button type="button" autoFocus onClick={() => setPhase({ kind: 'closed' })}>
            Cancel
          </button>
        </div>
      </div>
    )
  }

  if (phase.kind === 'asking') {
    return (
      <div className="leave" aria-busy="true">
        <p role="status">
          {phase.taken ? `Leaving ${service}: telling the service…` : 'Leaving: asking the agent…'}
          {phase.slow ? ' Still waiting for the agent.' : ''}
        </p>
      </div>
    )
  }

  if (phase.kind === 'done') {
    const left = phase.outcome.state === 'left'
    const lines = phase.outcome.message.split('\n').filter((l) => l.trim() !== '')
    return (
      <div className={`leave leave-outcome ${left ? 'left' : 'not-left'}`} role={left ? 'status' : 'alert'}>
        {lines.map((l) => (
          <p key={l}>{l}</p>
        ))}
      </div>
    )
  }

  if (phase.kind === 'withdrawn') {
    return (
      <div className="leave leave-outcome not-left" role="alert">
        <p>The agent did not take the request, so nothing was changed. Is it running?</p>
        <button type="button" onClick={() => setPhase({ kind: 'closed' })}>
          Back
        </button>
      </div>
    )
  }

  return (
    <div className="leave leave-outcome not-left" role="alert">
      <p>Could not ask the agent to leave: {phase.message}</p>
      <button type="button" onClick={() => setPhase({ kind: 'confirm' })}>
        Try again
      </button>
    </div>
  )
}
