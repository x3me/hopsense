// The measurement modules in Settings (2026-12-25, design/modules.md): one
// row per module this install has, a switch and one clause, and behind its
// (i) what it reads and keeps, what it costs and where its results go. The
// agent keeps the choice: the page asks (`set_module`, a request file),
// shows progress beside the switches until the agent answers, reads the
// modules again, and offers a retry when it never does.

import { Info, LoaderCircle } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { ask } from './bridge'
import type { ModuleAsk, ModuleEntry, ModulesDoc } from './types'

/** How long the agent has to answer before the page takes the request back. */
export const ANSWER_MS = 10_000
const LOOK_MS = 400

type Asked = { name: string; on: boolean }

/** The clause under a module's name, when there is one. */
function under(m: ModuleEntry): string | null {
  if (m.state === 'waiting') return 'Your provider asks for this'
  if (m.state === 'on' && m.by === 'nexthop') return 'On with Nexthop'
  return null
}

export default function Modules({ stale }: { stale: boolean }) {
  const [doc, setDoc] = useState<ModulesDoc | null>(null)
  const [pending, setPending] = useState<Asked | null>(null)
  const [failed, setFailed] = useState<(Asked & { message: string }) | null>(null)
  const [tip, setTip] = useState<string | null>(null)
  const live = useRef(true)
  useEffect(() => {
    live.current = true
    return () => {
      live.current = false
    }
  }, [])

  const read = useCallback(
    () =>
      ask<ModulesDoc>('modules')
        .then((d) => {
          if (live.current) setDoc(d)
        })
        .catch(() => {}),
    [],
  )
  useEffect(() => {
    void read()
  }, [read])

  const send = async (wanted: Asked) => {
    setFailed(null)
    setPending(wanted)
    const fail = (message: string) => {
      if (!live.current) return
      setPending(null)
      setFailed({ ...wanted, message })
    }
    let id: string
    try {
      id = await ask<string>('set_module', { ...wanted })
    } catch (e) {
      fail(String(e))
      return
    }
    const until = Date.now() + ANSWER_MS
    while (live.current && Date.now() < until) {
      await new Promise((r) => window.setTimeout(r, LOOK_MS))
      const s = await ask<ModuleAsk>('module_status', { id }).catch(() => null)
      if (s?.state !== 'done') continue
      if (!s.ok) {
        fail(s.message)
        return
      }
      await read()
      if (live.current) setPending(null)
      return
    }
    // Nobody took it: take it back, so it is not acted on later.
    await ask('module_withdraw', { id }).catch(() => {})
    fail('Not saved')
  }

  const rows = doc?.modules.filter((m) => m.state !== 'unavailable') ?? []
  if (rows.length === 0) return null
  return (
    <section className="settings-section" aria-labelledby="settings-modules" data-modules="">
      <div className="settings-label-row">
        <div className="settings-label" id="settings-modules">
          Measurements
        </div>
        {pending !== null ? (
          <span role="status" aria-label="Saving" className="settings-saving">
            <LoaderCircle className="spin" size={11} strokeWidth={2} aria-hidden="true" />
          </span>
        ) : null}
      </div>
      <div className="settings-switches">
        {rows.map((m) => {
          const checked = pending?.name === m.name ? pending.on : m.state === 'on'
          const said = under(m)
          return (
            <div key={m.name} className="module-row" data-module={m.name}>
              <div className="module-line">
                <label className="settings-switch">
                  <input
                    type="checkbox"
                    role="switch"
                    checked={checked}
                    disabled={stale || pending !== null}
                    onChange={(e) => void send({ name: m.name, on: e.target.checked })}
                  />
                  <span>{m.title}</span>
                </label>
                <button
                  type="button"
                  className="i"
                  aria-label={`What ${m.title} reads and costs`}
                  aria-expanded={tip === m.name}
                  onClick={() => setTip((t) => (t === m.name ? null : m.name))}
                  data-module-info={m.name}
                >
                  <Info size={11} strokeWidth={2} aria-hidden="true" />
                </button>
              </div>
              {said !== null ? <div className="module-under">{said}</div> : null}
              {tip === m.name ? (
                <div className="module-tip" data-module-tip={m.name}>
                  {m.consent}
                </div>
              ) : null}
            </div>
          )
        })}
      </div>
      {failed !== null ? (
        <div role="alert" className="settings-failed">
          {failed.message || 'Not saved'}
          <button type="button" onClick={() => void send(failed)}>
            Retry
          </button>
        </div>
      ) : null}
    </section>
  )
}
