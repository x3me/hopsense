// Settings: what a person changes about this computer's HopSense, out of
// the way of the measurements (2026-09-14). "Leave this service" sat under
// the events on the main window, the most visible thing after the buttons,
// and leaving is something done once, deliberately. It lives here, behind
// the gear in the header, the way Nexthop keeps its own settings.

import { Bot, Gauge, Globe, HardDrive } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import mark from './assets/mark.png'
import { ask } from './bridge'
import Connect from './Connect'
import BarIcon from './BarIcon'
import Leave from './Leave'
import Modules from './Modules'
import Notices from './Notices'
import SpeedSettings from './SpeedSettings'
import { useFitHeight } from './fit'
import { bytesText, spanText, type AboutView, type NoticeSwitches, type SettingsView } from './types'

export default function Settings({
  onClose,
  brand,
  version,
  now,
  enrolled,
  provider,
  stale,
  intent,
  connectIntent,
  notices,
  trayDisplay,
  speed,
}: {
  onClose: () => void
  brand: string
  version: string
  /** The snapshot's time, for how far back the history reaches; null without one. */
  now: number | null
  enrolled: boolean
  provider: string | null
  stale: boolean
  intent: boolean
  /** Opened at Connect: the tray's "Enter link or code", or the panel's own row. */
  connectIntent: boolean
  /** None from an agent older than the switches, which would not act on them. */
  notices: NoticeSwitches | null
  /** Digits or the gauge on a Linux bar; none where the tray has no digits. */
  trayDisplay: 'digits' | 'icon' | null
  /** The person's own settings; none from an agent older than them (2026-12-25). */
  speed: SettingsView | null
}) {
  const root = useRef<HTMLDivElement>(null)
  // While the agent is being asked to leave, going back would stop following
  // the request and lose its answer.
  const [busy, setBusy] = useState(false)
  // Read once, when Settings opens (2026-10-08): what HopSense keeps here
  // and the brand's words. Null until it answers; an error leaves the
  // sections that need it out rather than showing a guess.
  const [about, setAbout] = useState<AboutView | null>(null)
  useEffect(() => {
    let live = true
    ask<AboutView>('about')
      .then((a) => live && setAbout(a))
      .catch(() => {})
    return () => {
      live = false
    }
  }, [])

  useFitHeight(root)

  // Escape goes back to the window rather than closing it. The leave
  // confirmation takes Escape first (capture) to back out of itself.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !busy) onClose()
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [busy, onClose])

  return (
    <div className="panel settings-panel">
      <div className="scroll">
        <div className="settings" ref={root}>
          <div className="settings-title">
            <h1>Settings</h1>
            <button type="button" onClick={onClose} disabled={busy}>
              Back
            </button>
          </div>
          {notices !== null ? <Notices notices={notices} stale={stale} /> : null}
          {trayDisplay !== null ? (
            <BarIcon display={trayDisplay} icon={speed?.tray_icon_offered === true ? (speed.tray_icon ?? 'default') : null} stale={stale} />
          ) : null}
          {speed !== null ? <SpeedSettings settings={speed} stale={stale} /> : null}
          <Modules stale={stale} />
          <section className="settings-section" aria-labelledby="settings-service">
            <div className="settings-label" id="settings-service">
              Service
            </div>
            <p className="settings-note">
              {enrolled
                ? `This computer sends its measurements to ${provider ?? 'a service'}.`
                : 'This computer is not enrolled with a service; its measurements stay on it.'}
            </p>
            <Leave enrolled={enrolled} provider={provider} stale={stale} intent={intent} onBusyChange={setBusy} />
            <Connect enrolled={enrolled} stale={stale} intent={connectIntent} site={Boolean(about?.site)} services={about?.home_services ?? []} onBusyChange={setBusy} />
          </section>
          {about?.footprint ? (
            <section className="settings-section" aria-labelledby="settings-here" data-footprint="">
              <div className="settings-label" id="settings-here">
                On this computer
              </div>
              <dl className="footprint">
                <dt>
                  <HardDrive size={13} aria-hidden="true" />
                  History
                </dt>
                <dd data-footprint-history="">
                  {[
                    about.footprint.history_from !== null && now !== null ? spanText(about.footprint.history_from, now) : null,
                    bytesText(about.footprint.history_bytes),
                  ]
                    .filter((part) => part !== null)
                    .join(' · ')}
                </dd>
                <dt>
                  <Gauge size={13} aria-hidden="true" />
                  Speed checks
                </dt>
                <dd data-footprint-checks="">
                  {about.footprint.checks_week === 0
                    ? 'none this week'
                    : `${about.footprint.checks_week} this week · ${bytesText(about.footprint.check_bytes_week)}`}
                </dd>
              </dl>
            </section>
          ) : null}
          <section className="settings-section about" aria-label={`About ${brand}`} data-about="">
            <img className="mark" src={mark} alt="" width={36} height={36} />
            <div className="about-text">
              <div className="about-name">
                <b>{brand}</b>
                {version ? <span className="about-version">{version}</span> : null}
              </div>
              {about?.tagline ? <div className="about-tagline">{about.tagline}</div> : null}
              {about?.site ? (
                <div className="about-links">
                  <button type="button" className="link" onClick={() => ask('open_site', { page: '/' }).catch(() => {})} data-site="/">
                    <Globe size={12} aria-hidden="true" />
                    {about.site}
                  </button>
                  <button
                    type="button"
                    className="link"
                    onClick={() => ask('open_site', { page: '/ai-agents' }).catch(() => {})}
                    data-site="/ai-agents"
                  >
                    <Bot size={12} aria-hidden="true" />
                    Use with an AI assistant
                  </button>
                </div>
              ) : null}
            </div>
          </section>
        </div>
      </div>
    </div>
  )
}
