// Told once (2026-12-25, design/modules.md): what the Nexthop plugin's
// defaults turned on, said in one line on the main view until the person
// dismisses it, here or in the plugin's own panel, whichever they open
// first. Turn off opens Settings, where each module has its switch; its (i)
// gives each module's consent text. Read when the view opens, never on its
// refresh.

import { Info, X } from 'lucide-react'
import { useEffect, useState } from 'react'
import { ask } from './bridge'
import type { ModulesDoc } from './types'

export default function ToldLine({ onTurnOff }: { onTurnOff: () => void }) {
  const [doc, setDoc] = useState<ModulesDoc | null>(null)
  const [open, setOpen] = useState(false)
  const [gone, setGone] = useState(false)
  useEffect(() => {
    let live = true
    ask<ModulesDoc>('modules')
      .then((d) => live && setDoc(d))
      .catch(() => {})
    return () => {
      live = false
    }
  }, [])

  const line = doc?.defaults && !doc.defaults.told ? doc.defaults.line : null
  if (line === null || line === undefined || gone || doc === null) return null
  const on = doc.modules.filter((m) => m.state === 'on' && m.by === 'nexthop')
  return (
    <div className="told" role="status" data-told="">
      <div className="told-line">
        <span>{line}</span>
        <button
          type="button"
          className="i"
          aria-label="What they read and cost"
          aria-expanded={open}
          onClick={() => setOpen((o) => !o)}
          data-told-info=""
        >
          <Info size={11} strokeWidth={2} aria-hidden="true" />
        </button>
        <button type="button" className="told-off" onClick={onTurnOff}>
          Turn off
        </button>
        <button
          type="button"
          className="told-close"
          aria-label="Dismiss"
          onClick={() => {
            setGone(true)
            ask('modules_told').catch(() => {})
          }}
        >
          <X size={12} strokeWidth={2} aria-hidden="true" />
        </button>
      </div>
      {open ? (
        <div className="told-tip" data-told-tip="">
          {on.map((m) => (
            <div key={m.name}>
              <b>{m.title}</b>: {m.consent}
            </div>
          ))}
        </div>
      ) : null}
    </div>
  )
}
