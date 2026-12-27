// The panel window.
//
// It asks the Rust side for a view every couple of seconds and draws it.
// There is no other source: no fetch, no websocket, no sink. If a field is
// null it is drawn as a dash — see `types.ts`, which is why every optional
// number is typed `| null` rather than defaulted.

import { ArrowDownUp, Ellipsis, EthernetPort, Info, LoaderCircle, LockKeyhole, Settings as SettingsIcon, Smartphone, Wifi, WifiOff, X, type LucideIcon } from 'lucide-react'
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { MouseEvent as ReactMouseEvent } from 'react'
import { ask } from './bridge'
import { startsDrag } from './drag'
import Support from './Support'
import Download from './Download'
import Settings from './Settings'
import Apps from './Apps'
import ToldLine from './ToldLine'

import { Route } from './components/Route'
import { CHART_H, CHART_MIN_H, LatencyChart } from './components/Latency'
import type { PanelView, TimeRange } from './types'
import { bandOfWord, checkButton, checkProgress, clock, dayLabel, ms, num, peakButton, thinHistory } from './types'

const REFRESH_MS = 2000
const RANGES: Array<[TimeRange, string]> = [['5m', '5 min'], ['30m', '30 min'], ['1h', '1 hour'], ['24h', '24 hours'], ['7d', '7 days']]
const RANGE_KEY = 'hopsense.panel.history-range'
function savedRange(): TimeRange | null {
  try {
    const saved = localStorage.getItem(RANGE_KEY)
    if (RANGES.some(([id]) => id === saved)) return saved as TimeRange
    // The one-minute range is gone (2026-09-15); its nearest is five.
    if (saved === '1m') return '5m'
  } catch { /* A restricted webview still has a working selector. */ }
  return null
}

/** The most a window's frame is taken to keep on the first allowance pass. */
const ALLOWANCE_MAX_PX = 64
/** Maximum overflow follow-up asks for a single content-height change (2026-12-06). */
const MAX_OVERFLOW_CORRECTIONS = 3
/** How long the window must hold still before its height is read. */
const SETTLE_MS = 150
/** How long a resize is waited for before the window is taken as given. */
const GIVE_UP_MS = 1500

/**
 * The page's height once the window has taken the size it was granted.
 *
 * A compositor applies a resize when it gets to it, and on Hyprland that
 * can be after the next frame, while the page still has the height the
 * window opened at (2026-09-28, a Windows laptop: read one frame after asking, the
 * whole resize looked like height the window kept; the panel asked for it
 * on top, for good, and grew past the bottom of the screen with a band of
 * empty ground under its contents). So the window has to change and then
 * hold still for a moment; one that has not changed by the limit is taken
 * to have given all of it, which asks for nothing more.
 */
function settledHeight(before: number, granted: number): Promise<number> {
  return new Promise((resolve) => {
    if (Math.abs(granted - before) < 1) {
      requestAnimationFrame(() => resolve(window.innerHeight))
      return
    }
    let quiet: number | undefined
    const done = (height: number) => {
      window.removeEventListener('resize', onResize)
      window.clearTimeout(limit)
      window.clearTimeout(quiet)
      resolve(height)
    }
    const onResize = () => {
      window.clearTimeout(quiet)
      quiet = window.setTimeout(() => done(window.innerHeight), SETTLE_MS)
    }
    const limit = window.setTimeout(() => done(window.innerHeight !== before ? window.innerHeight : granted), GIVE_UP_MS)
    window.addEventListener('resize', onResize)
    // A platform that resized before it answered: already changed, so it
    // only has to hold still from here.
    if (window.innerHeight !== before) onResize()
  })
}

// One event: its time and sentence, and for a Wi-Fi drop the `kicks`
// module explained, the 802.11 reason behind an (i) (2026-12-25,
// design/wifi-drops.md): the row says who ended it, the code is a tap away.
// On the week a row is a day's (2026-12-25): its day in place of a time.
function EventRow({ e, tzOffsetS, now }: { e: PanelView['events'][number]; tzOffsetS: number; now: number }) {
  const [open, setOpen] = useState(false)
  const day = e.day_events !== undefined && e.day_events !== null
  return (
    <div className="e" data-event={e.kind} data-event-day={day ? '' : undefined}>
      <span className="t">{day ? dayLabel(e.ts, tzOffsetS, now) : clock(e.ts, tzOffsetS)}</span>
      <span>
        {e.text}
        {e.why ? (
          <>
            {' '}
            <button
              type="button"
              className="i"
              aria-label="Why"
              aria-expanded={open}
              onClick={() => setOpen((o) => !o)}
              data-event-why=""
            >
              <Info size={12} strokeWidth={2} aria-hidden="true" />
            </button>
            {open ? (
              <span className="event-why" data-event-why-tip="">
                {e.why}
              </span>
            ) : null}
          </>
        ) : null}
      </span>
    </div>
  )
}

export default function App() {
  // Measured, not guessed: `.panel` and `.scroll` both fill the window, so
  // their `scrollHeight` is the window's own height and asking them how
  // tall the contents are is a loop. These two are auto-height.
  const content = useRef<HTMLDivElement | null>(null)
  const scrollBox = useRef<HTMLDivElement | null>(null)
  const [view, setView] = useState<PanelView | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [range, setRange] = useState<TimeRange>(() => savedRange() ?? '30m')
  // Nobody has chosen a range yet: the first view decides. Under five
  // minutes of measurement, the half hour is an empty chart with a sliver
  // at its right edge, so a fresh install opens on the five minutes that
  // move (2026-09-19). Chosen once, never saved: the person's own choice
  // is what the store remembers.
  const undecided = useRef(savedRange() === null)
  const request = useRef(0)
  const [asked, setAsked] = useState<number | null>(null)
  // The peak test pressed and not yet answered: its id and when.
  const [peakAsked, setPeakAsked] = useState<{ id: string; at: number } | null>(null)
  const [supportOpen, setSupportOpen] = useState(false)
  const [downloadOpen, setDownloadOpen] = useState(false)
  const [settingsOpen, setSettingsOpen] = useState(false)
  // The Apps view (2026-12-25, design/apps.md), while `apps` or `sockets`
  // is on: a view of its own, as Settings is.
  const [appsOpen, setAppsOpen] = useState(false)
  // The actions live behind ⋯ beside Settings (2026-09-25): the row of
  // three under the chart cost the height a short Windows screen did not
  // have, and the panel scrolled even after it shrank its chart.
  const [moreOpen, setMoreOpen] = useState(false)
  // Which pillar's (i) is open: Response's, with the Lag it was scored
  // from and what that adds up (2026-10-12).
  const [pillarTip, setPillarTip] = useState<string | null>(null)
  // Opened by the tray at the leave confirmation (`--leave`): asked once.
  const [leaveIntent, setLeaveIntent] = useState(false)
  useEffect(() => {
    ask<boolean>('leave_intent')
      .then((v) => setLeaveIntent(v === true))
      .catch(() => {})
  }, [])
  // Opened at Connect (`--connect`), or its row clicked (2026-10-24).
  const [connectIntent, setConnectIntent] = useState(false)
  useEffect(() => {
    ask<boolean>('connect_intent')
      .then((v) => setConnectIntent(v === true))
      .catch(() => {})
  }, [])
  const openSupport = () => { void ask('support_mode', { enabled: true }).then(() => setSupportOpen(true)).catch(e => setError(String(e))) }
  // Held open as the report form is (`support_mode`): the message it gives
  // is pasted into another window, which the pointer moves to.
  const openDownload = () => { void ask('support_mode', { enabled: true }).then(() => setDownloadOpen(true)).catch(e => setError(String(e))) }
  // Opened by the tray's "Download a report" (`--download`): asked once,
  // and before anything is drawn. Drawn first, the panel asked for its own
  // height, and the view then kept the taller window: 588 px for 220 px of
  // contents, which Hyprland grew about its middle into the bar
  // (2026-10-17). The window opened at the view fits the view (`first`).
  const [opening, setOpening] = useState(true)
  const [downloadFirst, setDownloadFirst] = useState(false)
  useEffect(() => {
    const atDownload = () => ask('support_mode', { enabled: true })
      .then(() => { setDownloadFirst(true); setDownloadOpen(true) })
      .catch(e => setError(String(e)))
    ask<boolean>('download_intent')
      .then((v) => (v === true ? atDownload() : undefined))
      .catch(() => {})
      .finally(() => setOpening(false))
  }, [])

  // The platform's look (2026-09-15): the macOS popover's type, colours and
  // transparent ground where the window has the system material behind it.
  useEffect(() => {
    if (view?.platform) document.documentElement.dataset.platform = view.platform
  }, [view?.platform])

  const refresh = useCallback(() => {
    const id = ++request.current
    // With the Apps view open, the agent is asked to read the programs
    // every 3 s rather than every 30 (`reader-apps`).
    ask<PanelView>('panel_view', { range, apps: appsOpen })
      .then((v) => {
        if (id !== request.current) return
        setView(v)
        setError(null)
      })
      .catch((e) => { if (id === request.current) setError(String(e)) })
  }, [range, appsOpen])

  // Pause the 2 s refresh timer on non-live forms that read no live data
  // (`Support`, `Download`). Settings stays subscribed because notification
  // switches and Connect/Leave watch `view.notices` / `view.enrolled` for the
  // agent's reply.
  const pollLive = !supportOpen && !downloadOpen
  useEffect(() => {
    if (!pollLive) return
    refresh()
    const t = window.setInterval(refresh, REFRESH_MS)
    return () => { window.clearInterval(t); ++request.current }
  }, [pollLive, refresh])

  useEffect(() => {
    if (view === null || !undecided.current) return
    undecided.current = false
    if (thinHistory(view)) setRange('5m')
  }, [view])

  // The window is as tall as its contents: three stops or four, notes or
  // none. Measured after every paint, sent once when it changes.
  const lastHeight = useRef(0)
  // Which request is the newest: only its settled height may decide the
  // allowance. An older one still waiting when the contents shrank would
  // read the window's later, smaller height and take the difference for
  // frame (2026-09-28).
  const askSeq = useRef(0)
  // What the platform keeps from the height it is given, found by asking
  // and then looking (2026-09-25): on a Windows laptop the panel scrolled on a
  // 27-inch monitor, so the window came out shorter than asked with room
  // to spare. Added to every request once measured; never more than once.
  const allowance = useRef<number | null>(null)
  // A screen too short for the panel (2026-09-24, a ROG laptop at 150 %:
  // the window was capped above the taskbar and the panel scrolled, hiding
  // the chart's foot and its legend). The window says what height it got;
  // what it could not give comes out of the chart first, down to its
  // floor, and then out of the gaps between sections. Everything stays in
  // view; nothing changes on a screen with room.
  const [chartH, setChartH] = useState(CHART_H)
  const [tight, setTight] = useState(false)
  const chartHRef = useRef(CHART_H)
  const tightRef = useRef(false)
  const absorb = (short: number): boolean => {
    const next = Math.max(CHART_MIN_H, chartHRef.current - short)
    if (next < chartHRef.current) {
      chartHRef.current = next
      setChartH(next)
      return true
    }
    if (!tightRef.current) {
      tightRef.current = true
      setTight(true)
      return true
    }
    return false
  }
  const showingLive = !opening && !supportOpen && !downloadOpen && !settingsOpen && !appsOpen && error === null && view !== null
  useLayoutEffect(() => {
    if (!showingLive) return
    const inner = content.current
    if (inner === null) return
    const overflowPx = (): number => {
      const sc = scrollBox.current
      if (sc === null) return 0
      return Math.max(0, sc.scrollHeight - sc.clientHeight)
    }
    const reportSettled = (overflow: number, corrections: number) => {
      void ask('panel_fit_settled', {
        innerHeight: window.innerHeight,
        overflow: Math.max(0, Math.ceil(overflow)),
        corrections,
      }).catch(() => {})
    }
    const requestHeight = (
      contentH: number,
      asked: number,
      correction: number,
      prevOverflow: number | null,
    ) => {
      const before = window.innerHeight
      const mine = ++askSeq.current
      ask<number | null>('fit_height', { height: asked })
        .then((got) => {
          if (askSeq.current !== mine) return
          // Preview / test stubs without a real window return null: nothing
          // to compare against or retry.
          if (typeof got !== 'number') return
          // The screen's own limit: what it could not give comes out of
          // the chart, then the gaps.
          if (got + 1 < asked) {
            if (!absorb(Math.ceil(asked - got))) {
              void settledHeight(before, got).then(() => {
                if (askSeq.current !== mine) return
                if (content.current === null || scrollBox.current === null) return
                reportSettled(overflowPx(), correction)
              })
            }
            return
          }
          // Given all of it: wait until the window has taken the size, then
          // verify against the real `.scroll` overflow (2026-12-06).
          void settledHeight(before, got).then((have) => {
            if (askSeq.current !== mine) return
            if (content.current === null || scrollBox.current === null) return
            const overflow = overflowPx()
            const madeProgress = prevOverflow === null || overflow < prevOverflow
            const kept = Math.max(0, Math.ceil(got - have))
            // Keep the first-pass frame allowance for small shortfalls (<= 64 px)
            // so the exact delta is carried on top without sub-pixel drift.
            if (allowance.current === null) {
              if (kept > 1 && kept <= ALLOWANCE_MAX_PX) {
                allowance.current = kept
                if (correction < MAX_OVERFLOW_CORRECTIONS) {
                  requestHeight(contentH, contentH + kept, correction + 1, overflow > 0 ? overflow : kept)
                  return
                }
                reportSettled(overflow, correction)
                return
              }
              allowance.current = 0
            }
            // Refresh the remembered overhead once a correction actually
            // reduced overflow (prevents scrollbar wrap/unwrap oscillation on
            // later content changes when a platform keeps > 64 px) or when a
            // previously remembered overhead is no longer kept.
            if (correction > 0 && madeProgress && overflow <= 1) {
              allowance.current = kept
            } else if (correction === 0 && overflow <= 1 && kept + 1 < allowance.current) {
              allowance.current = kept
            }
            if (overflow > 1 && correction < MAX_OVERFLOW_CORRECTIONS && madeProgress) {
              requestHeight(contentH, asked + Math.ceil(overflow), correction + 1, overflow)
              return
            }
            reportSettled(overflow, correction)
          })
        })
        .catch(() => {})
    }
    const measure = () => {
      // Hidden (Settings or the support form in its place) it measures
      // nothing, and a window asked to be two pixels tall collapses under
      // the pointer, which on a focus-follows-mouse desktop closes the panel
      // (2026-09-24). A view that is not showing asks for no size at all.
      if (inner.getBoundingClientRect().height === 0) {
        // Forgotten, so the height is asked for again on the way back.
        lastHeight.current = 0
        ++askSeq.current
        return
      }
      const h = Math.ceil(
        inner.getBoundingClientRect().height + 2, // the panel's own border, top and bottom
      )
      // Every change, however small: a window two pixels short scrolls, and
      // the scrollbar narrows the text until a line wraps (Windows,
      // 2026-09-14). The height is a whole number, so this cannot chatter.
      if (h > 0 && h !== lastHeight.current) {
        lastHeight.current = h
        const extra = allowance.current ?? 0
        requestHeight(h, h + extra, 0, null)
      }
    }
    // A ResizeObserver rather than a measurement after the paint: the
    // contents settle at their own pace — the chart's SVG lays out, the
    // monospace face resolves, a headline that wraps to two lines wraps —
    // and a window sized from the first frame draws its buttons over the
    // last event. This fires whenever the answer actually changes.
    const observer = new ResizeObserver(measure)
    observer.observe(inner)
    measure()
    return () => {
      observer.disconnect()
      lastHeight.current = 0
      ++askSeq.current
    }
    // Re-attached only when the live panel mounts/unmounts (not on every 2 s
    // `view` refresh): ResizeObserver fires automatically whenever content
    // changes height while mounted.
  }, [showingLive])

  // Escape dismisses. A popover that will not go away is worse than no
  // popover, and blur is handled on the Rust side. With the ⋯ menu open,
  // Escape closes the menu only.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !supportOpen && !downloadOpen && !settingsOpen && !appsOpen && !moreOpen) ask('dismiss').catch(() => {})
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [supportOpen, downloadOpen, settingsOpen, appsOpen, moreOpen])

  // Both modules turned off while the view is open: back to the window.
  const appsShown = view?.apps != null
  useEffect(() => {
    if (appsOpen && view !== null && !appsShown) setAppsOpen(false)
  }, [appsOpen, appsShown, view])

  // The tray opened the window at the leave confirmation (`--leave`): that
  // lives in Settings now, so open there.
  useEffect(() => {
    if (leaveIntent && view?.enrolled === true) setSettingsOpen(true)
  }, [leaveIntent, view?.enrolled])
  // And at Connect, for a computer that has nothing to connect yet.
  useEffect(() => {
    if (connectIntent && view?.enrolled === false) setSettingsOpen(true)
  }, [connectIntent, view?.enrolled])

  if (opening) return <div className="panel" />
  if (supportOpen) return <Support onClose={() => setSupportOpen(false)} />
  if (downloadOpen) return <Download first={downloadFirst} onClose={() => { setDownloadOpen(false); setDownloadFirst(false) }} />
  if (settingsOpen && view !== null) {
    return (
      <Settings
        onClose={() => {
          setSettingsOpen(false)
          setConnectIntent(false)
        }}
        brand={view.brand}
        version={view.agent_version}
        now={view.at ?? null}
        enrolled={view.enrolled === true}
        provider={view.provider ?? null}
        stale={view.stale}
        intent={leaveIntent}
        connectIntent={connectIntent}
        notices={view.notices ?? null}
        trayDisplay={view.tray_display ?? null}
        speed={view.settings ?? null}
      />
    )
  }

  if (appsOpen && view?.apps) {
    return <Apps apps={view.apps} tzOffsetS={view.tz_offset_s} onClose={() => setAppsOpen(false)} />
  }

  // The way out that is always on screen (2026-09-14): a panel dragged away
  // from the tray is no longer beside the thing that opened it, and "click
  // elsewhere" or Escape are not something a person finds by looking.
  const closeButton = (
    <button
      type="button"
      className="close"
      aria-label="Close"
      title="Close (Esc)"
      data-close=""
      onClick={() => ask('dismiss').catch(() => {})}
    >
      <X size={15} strokeWidth={2} aria-hidden="true" />
    </button>
  )

  const onHeaderPress = (e: ReactMouseEvent) => {
    if (!startsDrag(e.nativeEvent)) return
    // No text cursor, no focus change: the press belongs to the drag.
    e.preventDefault()
    ask('start_drag').catch(() => {})
  }

  if (error !== null) {
    return (
      <div className="panel">
        {closeButton}
        <div className="headline">The panel could not read this machine's state: {error}</div>
        <button type="button" onClick={openSupport}>Report a problem</button>
      </div>
    )
  }
  if (view === null) return <div className="panel" />

  const band = bandOfWord(view.band)
  const openTip = view.pillars.find((p) => p.name === pillarTip)?.tip
  return (
    <div className={tight ? 'panel tight' : 'panel'}>
      <div className="scroll" ref={scrollBox}>
        <div className="inner" ref={content}>
        {/* The window has no title bar: this is what it is moved by. */}
        <header className="drag-region" data-drag-region="" onMouseDown={onHeaderPress}>
        <div className="top">
        <div className="who">
          {/* The brand, then where this computer is connected. What it is
              enrolled with is the panel's last row (2026-10-08): the
              provider's bare name once led the second line, and a laptop on
              a phone hotspot read it as its network. */}
          <div className="brandline">
            <b>{view.brand}</b>
          </div>
          <WhereLine view={view} />
        </div>
        <div className="tools">
        {view.apps ? (
          <button
            type="button"
            className="apps-open"
            aria-label="Apps using the network"
            title="Apps using the network"
            data-apps-open=""
            onClick={() => setAppsOpen(true)}
          >
            <ArrowDownUp size={14} strokeWidth={1.8} aria-hidden="true" />
          </button>
        ) : null}
        <button
          type="button"
          className="more-open"
          aria-label="More"
          title="More"
          aria-haspopup="menu"
          aria-expanded={moreOpen}
          data-more=""
          onClick={() => setMoreOpen((o) => !o)}
        >
          <Ellipsis size={14} strokeWidth={1.8} aria-hidden="true" />
        </button>
        <button
          type="button"
          className="settings-open"
          aria-label="Settings"
          title="Settings"
          data-settings=""
          onClick={() => setSettingsOpen(true)}
        >
          <SettingsIcon size={14} strokeWidth={1.8} aria-hidden="true" />
        </button>
        {closeButton}
        </div>
        </div>
        <div className="head">
          <Gauge index={view.stale ? null : view.index} band={band} />
          <div className="score-text">
            <div className={`idx ${band}`}>{num(view.index)}</div>
            <div className="band">
              {view.band ?? 'no score'} · live score
              {view.stale ? <span className="stale-tag"> · stale</span> : null}
            </div>
            {/* Why the index is withheld, when the panel knows: the same
                line a pillar's reason takes (a sign-in page, 2026-09-19). */}
            {view.index_absent ? <div className="why" data-index-absent="">{view.index_absent}</div> : null}
          </div>
          {/* The internet's median round trip, the chart heading's "now
              p50" (decided 2026-10-12). It was the folded Lag, which nothing
              else on the panel added up to; that is behind Response's (i). */}
          <div className="trip" title="The internet leg over the last 30 seconds" data-round-trip="">
            <div className="band">Round trip</div>
            <div className="v">{ms(view.round_trip_ms)}</div>
          </div>
        </div>
        <div className="headline">{view.headline}</div>
        </header>
        <ToldLine onTurnOff={() => setSettingsOpen(true)} />

        <CheckStatus view={view} asked={asked} onAsked={setAsked} />
        <PeakStatus view={view} pressed={peakAsked} onPressed={setPeakAsked} />

        <Route route={view.route} hops={view.hops} spark={view.spark} live={!view.stale} note={view.path_note ?? null} noteTip={view.path_note_tip ?? []} noteTone={view.state === 'tunnel-down' ? 'tunnel' : 'warn'} link={view.link ?? null} bandFlag={view.band_flag ?? null} marks={view.spark_marks ?? []} own={view.own ?? null} publicAddr={view.public ?? null} />

        {view.pillars.length > 0 ? (
          <div className="pillars">
            {view.pillars.map((p) => (
              <div className="pillar" key={p.name}>
                <div className="k">
                  {p.name}
                  {p.tip?.length ? (
                    <button
                      type="button"
                      className="i"
                      aria-label={`What ${p.name} was scored from`}
                      aria-expanded={pillarTip === p.name}
                      onClick={() => setPillarTip((o) => (o === p.name ? null : p.name))}
                      data-pillar-info={p.name}
                    >
                      <Info size={11} strokeWidth={2} aria-hidden="true" />
                    </button>
                  ) : null}
                </div>
                <div className={`v ${p.band}`}>{num(p.value)}</div>
                <div className="period">{p.period ?? (p.name === 'Reliability' ? '24 h' : p.name === 'Speed' ? 'Last check' : 'now')}</div>
                {p.absent !== null ? <div className="why">{p.absent}</div> : null}
              </div>
            ))}
            {/* The open (i)'s lines, under all three so they need no wrapping. */}
            {openTip?.length ? (
              <div className="pillar-tip" data-pillar-tip="">
                {openTip.map((l) => (
                  <div key={l}>{l}</div>
                ))}
              </div>
            ) : null}
          </div>
        ) : null}

        <div className="history-heading">
          <span>History</span>
          <div className="range-control" role="group" aria-label="History range">
            {RANGES.map(([id, label]) => (
              <button key={id} type="button" aria-pressed={range === id} onClick={() => {
                setRange(id)
                try { localStorage.setItem(RANGE_KEY, id) } catch { /* Selection still works in memory. */ }
              }}>{label}</button>
            ))}
          </div>
        </div>
        <div aria-busy={view.history_range !== range} className={view.history_range !== range ? 'history-pending' : ''}>
        {/* A view from an older panel build (the preview's saved fixtures)
            has no chart fields: an empty chart, not a broken window. */}
        <LatencyChart
          points={view.chart ?? []}
          from={view.chart_from ?? (view.at ?? 0) - 3600}
          to={view.chart_to ?? view.at ?? 0}
          live={view.chart_live ?? false}
          label={view.history_label ?? 'last hour'}
          legend={view.chart_legend ?? ['local', 'past router', '']}
          now={view.now_latency ?? null}
          tzOffsetS={view.tz_offset_s}
          bucketSeconds={view.bucket_seconds ?? 60}
          height={chartH}
        />

        <div className="events">
          {/* An empty list says nothing (2026-09-24): no event is not news. */}
          {view.events.length === 0 ? null : (
            view.events.map((e) => (
              <EventRow key={`${e.ts}-${e.kind}`} e={e} tzOffsetS={view.tz_offset_s} now={view.at ?? e.ts} />
            ))
          )}
        </div>

        </div>
        {view.notes.length > 0 ? (
          <div className="notes">
            {view.notes.map((n) => (
              <div className="n" key={n}>
                {n}
              </div>
            ))}
          </div>
        ) : null}
        {/* What this computer is enrolled with, the quietest fact on the
            panel and its last row (decided
            2026-10-08). */}
        {view.enrolment ? (
          <div className="foot" data-enrolment-row="">
            <span data-enrolment="">{view.enrolment}</span>
            {/* The way in for a computer installed without a link
                (2026-10-24): Settings, at Connect. */}
            {view.enrolled === false && !view.stale ? (
              <button
                type="button"
                className="foot-connect"
                onClick={() => {
                  setConnectIntent(true)
                  setSettingsOpen(true)
                }}
              >
                Connect
              </button>
            ) : null}
          </div>
        ) : null}
        </div>
      </div>

      {moreOpen ? (
        <MoreMenu
          view={view}
          asked={asked}
          onAsked={setAsked}
          peakAsked={peakAsked}
          onPeakAsked={setPeakAsked}
          onSupport={openSupport}
          onDownload={openDownload}
          onClose={() => setMoreOpen(false)}
        />
      ) : null}
    </div>
  )
}

/** The icon for each kind of link: the path's own for a hotspot and a VPN. */
const LINK_ICON: Record<string, LucideIcon> = { wifi: Wifi, wired: EthernetPort, tether: Smartphone, vpn: LockKeyhole, none: WifiOff }

/**
 * The header's second line, and the reason the panel is opened: where this
 * computer is connected, led by an icon for the kind of link and in the
 * strongest ink, then how fresh the figures are, quietly (decided
 * 2026-10-08: where it is connected is what interests people).
 * A view from before `network` existed keeps the line it had.
 */
function WhereLine({ view }: { view: PanelView }) {
  if (view.enrolment === undefined) {
    return <span className="where" data-network="">{whoLine(view)}</span>
  }
  return <WhereRow view={view} />
}

/**
 * The connection line on a current view, with the Wi-Fi's names in it and,
 * on Wi-Fi, an (i) saying where they come from (2026-12-25,
 * design/wifi-names.md).
 */
function WhereRow({ view }: { view: PanelView }) {
  const [open, setOpen] = useState(false)
  const Icon = view.network_kind ? LINK_ICON[view.network_kind] : undefined
  const age = view.age_s ?? null
  const fresh = view.stale ? 'not updating' : age === null ? null : age < 5 ? 'measured just now' : `measured ${Math.round(age)} s ago`
  const tip = view.network_tip ?? []
  return (
    <>
      <div className="where" data-network="">
        {Icon ? <Icon size={13} strokeWidth={2} aria-hidden="true" data-link-icon={view.network_kind ?? ''} /> : null}
        {view.network ? <span className="name" data-network-name="">{view.network}</span> : null}
        {tip.length ? (
          <button
            type="button"
            className="i"
            aria-label="Where the names come from"
            aria-expanded={open}
            onClick={() => setOpen((o) => !o)}
            data-network-info=""
          >
            <Info size={11} strokeWidth={2} aria-hidden="true" />
          </button>
        ) : null}
        {fresh ? <span className="fresh">{view.network ? ` · ${fresh}` : fresh}</span> : null}
      </div>
      {open && tip.length ? (
        <div className="where-tip" data-network-tip="">
          {tip.map((l) => (
            <div key={l}>{l}</div>
          ))}
        </div>
      ) : null}
    </>
  )
}

/**
 * The header's second line for a view from before `network` existed: whom
 * it reports to, and how fresh the figures are.
 */
function whoLine(view: PanelView): string {
  const older = view.enrolment === undefined
  const where = view.network ?? (older ? (view.enrolled === false ? 'Local only' : view.provider ?? 'Not enrolled') : null)
  const age = view.age_s ?? null
  const fresh = view.stale ? 'not updating' : age === null ? null : age < 5 ? 'measured just now' : `measured ${Math.round(age)} s ago`
  return [where, fresh].filter((part) => part !== null).join(' · ')
}

/** The live score as a ring, the tray mark's own shape: an arc for the index, a track without one. */
function Gauge({ index, band }: { index: number | null; band: string }) {
  const r = 19
  const circ = 2 * Math.PI * r
  const sweep = index === null ? 0 : Math.max(0, Math.min(100, index)) / 100
  return (
    <svg className={`gauge ${band}`} width="46" height="46" viewBox="0 0 46 46" aria-hidden="true">
      <circle cx="23" cy="23" r={r} fill="none" stroke="var(--track)" strokeWidth="5" />
      {sweep > 0 ? (
        <circle cx="23" cy="23" r={r} fill="none" stroke="currentColor" strokeWidth="5" strokeLinecap="round"
          strokeDasharray={`${(sweep * circ).toFixed(1)} ${circ.toFixed(1)}`} transform="rotate(-90 23 23)" />
      ) : null}
    </svg>
  )
}

/**
 * "Run a speed check" (2026-09-18; "Run a check" until 2026-10-16): it
 * follows what the agent says about the check (asked, waiting and why,
 * running and for how long, the result), not the click. Until then the
 * button wrote a request nothing read, and then said "Asked at 18:13" for
 * ever.
 */
/** The check's words: the agent's own account, or the click not yet answered. */
function checkState(view: PanelView, asked: number | null) {
  const answered = asked !== null && view.check?.asked === asked
  const now = Date.now() / 1000
  return { answered, ...checkButton(view.check, answered ? null : asked, now), progress: checkProgress(view.check) }
}

/**
 * A check under way, in the panel's body: what it is doing and its strip.
 * The button that starts it lives in the ⋯ menu, which closes on the
 * click, so the progress has to be said where the eye already is. Nothing
 * is drawn when no check runs.
 */
function CheckStatus({
  view,
  asked,
  onAsked,
}: {
  view: PanelView
  asked: number | null
  onAsked: (t: number | null) => void
}) {
  const { answered, text, busy, progress } = checkState(view, asked)
  // The click is answered once the agent names it; from then on the
  // agent's own account is the whole story.
  useEffect(() => {
    if (answered) onAsked(null)
  }, [answered, onAsked])
  if (!busy && !progress) return null
  return (
    <div className="check-status" data-testid="check-status">
      <div className="check-line">
        {busy ? <LoaderCircle aria-hidden="true" className="spin" size={12} strokeWidth={2.2} /> : null}
        <span aria-live="polite">{text}</span>
      </div>
      {progress ? (
        <div className="check-progress" data-testid="check-progress" aria-hidden="true">
          <span className={`seg ${progress.down}`} data-seg="down" />
          <span className={`seg ${progress.up}`} data-seg="up" />
        </div>
      ) : null}
    </div>
  )
}

/** How long a peak result stays in the body after it came. */
const PEAK_SHOWN_S = 60

/**
 * A peak test pressed for (design/modules.md), in the panel's body: what
 * it waits for or the part running, then the agent's sentence for the
 * result, as the speed check's line does. Nothing is drawn otherwise.
 */
function PeakStatus({
  view,
  pressed,
  onPressed,
}: {
  view: PanelView
  pressed: { id: string; at: number } | null
  onPressed: (p: { id: string; at: number } | null) => void
}) {
  const now = Date.now() / 1000
  const { text, busy } = peakButton(view.peak, pressed, now)
  const answered = pressed !== null && view.peak?.id === pressed.id
  const [shownUntil, setShownUntil] = useState(0)
  useEffect(() => {
    if (answered) {
      setShownUntil(Date.now() / 1000 + PEAK_SHOWN_S)
      onPressed(null)
    }
  }, [answered, onPressed])
  const result = !busy && view.peak?.message != null && now < shownUntil
  const [lagOpen, setLagOpen] = useState(false)
  if (!view.peak || (!busy && !result && pressed === null)) return null
  const lag = result ? view.peak.lag : null
  const lagTip = view.peak.lag_tip ?? []
  return (
    <div className="check-status" data-testid="peak-status">
      <div className="check-line">
        {busy ? <LoaderCircle aria-hidden="true" className="spin" size={12} strokeWidth={2.2} /> : null}
        <span aria-live="polite">{text}</span>
      </div>
      {/* The round trip under load each way, its legs behind the (i) (2026-12-26). */}
      {lag ? (
        <div className="check-line" data-testid="peak-lag">
          <span>{lag}</span>
          {lagTip.length ? (
            <button
              type="button"
              className="i"
              aria-label="Round trips idle and under load"
              aria-expanded={lagOpen}
              onClick={() => setLagOpen((o) => !o)}
              data-peak-lag-info=""
            >
              <Info size={11} strokeWidth={2} aria-hidden="true" />
            </button>
          ) : null}
        </div>
      ) : null}
      {lag && lagOpen ? (
        <div className="peak-lag-tip" data-peak-lag-tip="">
          {lagTip.map((l) => (
            <div key={l}>{l}</div>
          ))}
        </div>
      ) : null}
    </div>
  )
}

/**
 * The ⋯ menu beside Settings: run a speed check, open the dashboard,
 * download a report, report a problem. It lays over the panel, so opening it never changes the window's
 * height, and it closes on a choice, on Escape or on a press elsewhere.
 */
function MoreMenu({
  view,
  asked,
  onAsked,
  peakAsked,
  onPeakAsked,
  onSupport,
  onDownload,
  onClose,
}: {
  view: PanelView
  asked: number | null
  onAsked: (t: number | null) => void
  peakAsked: { id: string; at: number } | null
  onPeakAsked: (p: { id: string; at: number } | null) => void
  onSupport: () => void
  onDownload: () => void
  onClose: () => void
}) {
  const menu = useRef<HTMLDivElement | null>(null)
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      // The menu's Escape, not the panel's: the panel closes on Escape.
      if (e.key === 'Escape') {
        e.stopPropagation()
        onClose()
      }
    }
    const onPress = (e: MouseEvent) => {
      const t = e.target instanceof Element ? e.target : null
      if (t !== null && (menu.current?.contains(t) || t.closest('[data-more]'))) return
      onClose()
    }
    document.addEventListener('keydown', onKey)
    document.addEventListener('mousedown', onPress)
    menu.current?.querySelector<HTMLButtonElement>('button:not(:disabled)')?.focus()
    return () => {
      document.removeEventListener('keydown', onKey)
      document.removeEventListener('mousedown', onPress)
    }
  }, [onClose])
  const { text, busy } = checkState(view, asked)
  const { text: peakText, busy: peakBusy } = peakButton(view.peak, peakAsked, Date.now() / 1000)
  return (
    <div className="more-menu" role="menu" ref={menu} data-testid="more-menu">
      <button
        type="button"
        role="menuitem"
        className={busy ? 'busy' : undefined}
        disabled={busy}
        aria-busy={busy}
        data-testid="check-button"
        onClick={() => {
          ask<number>('request_check')
            .then((t) => onAsked(t))
            .catch(() => {})
          onClose()
        }}
      >
        {busy ? <LoaderCircle aria-hidden="true" className="spin" size={12} strokeWidth={2.2} /> : null}
        <span>{text}</span>
      </button>
      {view.peak ? (
        <button
          type="button"
          role="menuitem"
          disabled={peakBusy}
          aria-busy={peakBusy}
          data-testid="peak-button"
          title="Up to 400 MB down and 200 MB up, to speed.cloudflare.com"
          onClick={() => {
            ask<string>('request_peak')
              .then((id) => onPeakAsked({ id, at: Date.now() / 1000 }))
              .catch(() => {})
            onClose()
          }}
        >
          {peakBusy ? <LoaderCircle aria-hidden="true" className="spin" size={12} strokeWidth={2.2} /> : null}
          <span>{peakBusy ? peakText : 'Run a peak test'}</span>
        </button>
      ) : null}
      <button
        type="button"
        role="menuitem"
        disabled={view.dashboard_url === null}
        title={
          view.dashboard_url === null
            ? 'This device is not enrolled with a provider, so there is no dashboard'
            : view.dashboard_url
        }
        onClick={() => {
          if (view.dashboard_url !== null) {
            ask('open_dashboard', { url: view.dashboard_url }).catch(() => {})
          }
          onClose()
        }}
      >
        Open dashboard
      </button>
      <button
        type="button"
        role="menuitem"
        onClick={() => {
          onClose()
          onDownload()
        }}
      >
        Download a report
      </button>
      <button
        className="support-action"
        type="button"
        role="menuitem"
        onClick={() => {
          onClose()
          onSupport()
        }}
      >
        Report a problem
      </button>
    </div>
  )
}
