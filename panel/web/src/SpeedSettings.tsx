// The speed check's settings (2026-12-25, design/speed-check.md): the
// plan a person pays for, shown against the last check behind Speed's
// (i) and never scored; how often the check runs, only ever less often
// than the service's schedule; and whether it runs on a phone's hotspot,
// with what one check can cost. The agent owns them: the page asks
// (`set_settings`, one request file with every setting), shows progress
// beside the section until the agent says them back in `live.json`, and
// offers a retry if it never does, as the notification switches do.

import { Info, LoaderCircle } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import { ask } from './bridge'
import { Choice } from './Choice'
import { CONFIRM_MS } from './Notices'
import { bytesText, type SettingsView } from './types'

type Asked = Pick<SettingsView, 'plan_down_mbps' | 'plan_up_mbps' | 'check_interval_min' | 'metered_checks'>

const asked = (s: SettingsView): Asked => ({
  plan_down_mbps: s.plan_down_mbps,
  plan_up_mbps: s.plan_up_mbps,
  check_interval_min: s.check_interval_min,
  metered_checks: s.metered_checks,
})

const same = (a: Asked, b: Asked) =>
  a.plan_down_mbps === b.plan_down_mbps &&
  a.plan_up_mbps === b.plan_up_mbps &&
  a.check_interval_min === b.check_interval_min &&
  a.metered_checks === b.metered_checks

/** The choices of interval: the service's schedule, then rarer ones. */
const EVERY: [number, string][] = [
  [0, 'Usual'],
  [180, '3 h'],
  [360, '6 h'],
  [1440, 'Daily'],
]

/** What a typed plan is, or null for an empty field; undefined when it is not a figure the agent takes. */
function plan(text: string): number | null | undefined {
  const t = text.trim()
  if (t === '') return null
  const v = Number(t)
  return Number.isFinite(v) && v >= 0.1 && v <= 100_000 ? v : undefined
}

const shownPlan = (v: number | null) => (v === null ? '' : String(v))

export default function SpeedSettings({ settings, stale }: { settings: SettingsView; stale: boolean }) {
  const [pending, setPending] = useState<Asked | null>(null)
  const [failed, setFailed] = useState<Asked | null>(null)
  const [tip, setTip] = useState<'plan' | 'metered' | null>(null)
  const [down, setDown] = useState(shownPlan(settings.plan_down_mbps))
  const [up, setUp] = useState(shownPlan(settings.plan_up_mbps))
  const timer = useRef<number | undefined>(undefined)
  const said = asked(settings)

  useEffect(() => {
    if (pending !== null && same(pending, said)) {
      window.clearTimeout(timer.current)
      setPending(null)
    }
    if (failed !== null && same(failed, said)) setFailed(null)
  }, [pending, failed, said])
  useEffect(() => () => window.clearTimeout(timer.current), [])
  // The fields follow the agent's word while nobody is typing a new one.
  useEffect(() => {
    if (pending === null) {
      setDown(shownPlan(settings.plan_down_mbps))
      setUp(shownPlan(settings.plan_up_mbps))
    }
  }, [settings.plan_down_mbps, settings.plan_up_mbps, pending])

  const send = (wanted: Asked) => {
    if (same(wanted, said)) return
    setFailed(null)
    setPending(wanted)
    window.clearTimeout(timer.current)
    const giveUp = () => {
      setPending(null)
      setFailed(wanted)
    }
    timer.current = window.setTimeout(giveUp, CONFIRM_MS)
    ask('set_settings', { settings: wanted }).catch(() => {
      window.clearTimeout(timer.current)
      giveUp()
    })
  }

  const shown = pending ?? said
  const busy = stale || pending !== null
  const downPlan = plan(down)
  const upPlan = plan(up)
  const planWrong = downPlan === undefined || upPlan === undefined
  const savePlan = () => {
    if (planWrong || pending !== null) return
    send({ ...shown, plan_down_mbps: downPlan, plan_up_mbps: upPlan })
  }
  // A custom interval (a terminal's `settings set`) is shown as itself.
  const custom = shown.check_interval_min
  const options: [number, string][] =
    custom !== null && !EVERY.some(([m]) => m === custom) ? [...EVERY.slice(0, 3), [custom, `${Math.round(custom / 6) / 10} h`]] : EVERY

  return (
    <section className="settings-section" aria-labelledby="settings-speed" data-speed-settings="">
      <div className="settings-label-row">
        <div className="settings-label" id="settings-speed">
          Speed check
        </div>
        {pending !== null ? (
          <span role="status" aria-label="Saving" className="settings-saving">
            <LoaderCircle className="spin" size={11} strokeWidth={2} aria-hidden="true" />
          </span>
        ) : null}
      </div>
      {/* Saved on Enter or when the focus leaves both fields, so the
          second is not locked while the first is saved. */}
      <form
        className="plan-row"
        onSubmit={(e) => {
          e.preventDefault()
          savePlan()
        }}
        onBlur={(e) => {
          if (!e.currentTarget.contains(e.relatedTarget as Node | null)) savePlan()
        }}
        // Two fields and no button: Enter does not submit by itself.
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault()
            savePlan()
          }
        }}
      >
        <span className="plan-label">Your plan</span>
        <label>
          <span className="sr">Plan download, Mbps</span>
          <input type="text" inputMode="decimal" value={down} placeholder="down" disabled={stale} aria-invalid={downPlan === undefined} onChange={(e) => setDown(e.target.value)} />
        </label>
        <label>
          <span className="sr">Plan upload, Mbps</span>
          <input type="text" inputMode="decimal" value={up} placeholder="up" disabled={stale} aria-invalid={upPlan === undefined} onChange={(e) => setUp(e.target.value)} />
        </label>
        <span className="plan-unit">Mbps</span>
        <button type="button" className="i" aria-label="What the plan is for" aria-expanded={tip === 'plan'} onClick={() => setTip((t) => (t === 'plan' ? null : 'plan'))} data-plan-info="">
          <Info size={11} strokeWidth={2} aria-hidden="true" />
        </button>
      </form>
      {tip === 'plan' ? (
        <div className="module-tip" data-plan-tip="">
          Each check is said against it behind Speed's (i). Speed itself is judged against this line's own normal, never the plan.
        </div>
      ) : null}
      <Choice
        label="How often"
        name="speed-every"
        options={options}
        value={shown.check_interval_min ?? 0}
        disabled={busy}
        onChange={(v) => send({ ...shown, check_interval_min: v === 0 ? null : v })}
      />
      <div className="settings-switches">
        <div className="module-row">
          <div className="module-line">
            <label className="settings-switch">
              <input type="checkbox" role="switch" checked={shown.metered_checks} disabled={busy} onChange={(e) => send({ ...shown, metered_checks: e.target.checked })} />
              <span>Checks on a hotspot</span>
            </label>
            <button type="button" className="i" aria-label="What a check on a hotspot costs" aria-expanded={tip === 'metered'} onClick={() => setTip((t) => (t === 'metered' ? null : 'metered'))} data-metered-info="">
              <Info size={11} strokeWidth={2} aria-hidden="true" />
            </button>
          </div>
          <div className="module-under">Up to {bytesText(settings.check_max_bytes)} a check</div>
          {tip === 'metered' ? (
            <div className="module-tip" data-metered-tip="">
              Off, checks skip a phone's hotspot and any connection the system calls metered. On, they run there too and use its data.
            </div>
          ) : null}
        </div>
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
