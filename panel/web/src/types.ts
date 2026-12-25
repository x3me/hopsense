// The shape `view::PanelView` serialises to.
//
// Every number that can be absent is `number | null`, deliberately: this
// file is the TypeScript half of the withholding rule, and a field typed
// `number` here would invite a `?? 0` in a component, which is exactly the
// invented figure the panel must never draw.

export type Band = 'ok' | 'warn' | 'bad' | 'none'

/// A hop's band: the three signal words and `none`, and through a VPN
/// `vpn` (the tunnel within its own usual level: the colour of a mode, not
/// a verdict) and `exit` (the hop past the VPN, dotted, never a figure).
export type HopBand = Band | 'vpn' | 'exit'

export interface Stop {
  kind: 'machine' | 'router' | 'phone' | 'edge' | 'vpn' | 'internet'
  name: string
  detail: string
  known: boolean
}

export interface Hop {
  label: string
  ms: number | null
  loss: number | null
  band: HopBand
  down: boolean
  /** Which value of `spark` this leg's sparkline draws; absent for a leg with no series of its own. */
  series?: SparkSeries | null
  /** The near leg's hover while its loss colours it (2026-10-14): why a few milliseconds are amber. */
  title?: string | null
}

/** `wan` is past the router (or a phone), `tunnel` past it through a VPN, `isp` and `beyond` either side of an ISP edge. */
/** The Wi-Fi link as the path shows it (2026-09-19); each field only when the radio reported it. */
export interface LinkView {
  band?: string | null
  channel?: number | null
  width_mhz?: number | null
  rssi_dbm?: number | null
  signal?: 'good' | 'fair' | 'weak' | null
  tx_rate_mbps?: number | null
  generation?: string | null
}

/**
 * This computer's own traffic while it is busy (design/own-traffic.md):
 * a figure for each busy direction, drawn beside an arrow icon, "most of your
 * line" at most of it, and the exact figures for the (i).
 */
export interface OwnView {
  down: string | null
  up: string | null
  most: string | null
  tip: string
  /** The larger share of the line either way, 0 to 1, for the meter; absent without a line and from older views. */
  share?: number | null
}

export type SparkSeries = 'local' | 'wan' | 'tunnel' | 'isp' | 'beyond'

export interface Pillar {
  name: string
  value: number | null
  band: Band
  absent: string | null
  /** What the figure covers when not the default for its name ("watched 14 of 24 h"). */
  period?: string | null
  /** The lines behind the pillar's (i): Response's Lag and what it adds up. Absent when it has none. */
  tip?: string[]
}

/// One point of the latency chart (`hopsense_core::recent::RecentPoint`):
/// a five-second bucket on the live ranges, a recorded minute on the long.
/**
 * Whether a view's chart has less than five minutes of measurement in it
 * (2026-09-19): a fresh install opening on the half-hour range saw a sliver
 * at the right edge of an empty chart. Points with no loss figure sampled
 * nothing; the rest each stand for one bucket.
 */
export function thinHistory(view: { chart?: ChartPoint[]; bucket_seconds?: number }): boolean {
  const measured = (view.chart ?? []).filter((p) => p.loss !== null && p.loss !== undefined).length
  return measured * (view.bucket_seconds ?? 60) < 300
}

export interface ChartPoint {
  t: number
  local: number | null
  total: number | null
  /** The leg past the router; null when withheld (router slower than the path). */
  wan: number | null
  /** Null when nothing was sent (a gap); with a null `total`, nothing answered. */
  loss: number | null
  /** A tunnel carried this point; absent when not. */
  vpn?: boolean
  /** Either side of an ISP edge, in `recent.json` only; absent without an edge instrument. */
  isp?: number | null
  beyond?: number | null
  /**
   * Each leg's own loss over its own sends (2026-09-19): absent when that
   * leg sent nothing, and absent altogether from an older agent's file,
   * which has only the pooled `loss`.
   */
  local_loss?: number | null
  total_loss?: number | null
  /** The Wi-Fi signal, dBm: the bucket's last reading; absent when none (2026-09-28). */
  sig?: number | null
}

/// The internet leg over the agent's live window, for a moving chart's heading.
export interface NowLatency {
  p50: number | null
  p95: number | null
  jitter: number | null
}

export interface PanelEvent {
  ts: number
  kind: string
  severity: string
  leg: string
  text: string
  /** The 802.11 reason behind a Wi-Fi drop the `kicks` module explained, for the row's (i); absent otherwise. */
  why?: string
}

export type TimeRange = '5m' | '30m' | '1h' | '24h'

export interface PanelView {
  /** `macos`, `linux` or `windows`; absent from older fixtures. */
  platform?: string
  history_range: TimeRange
  history_label: string
  bucket_seconds: number
  update_required: boolean
  brand: string
  agent_version: string
  at: number | null
  age_s: number | null
  tz_offset_s: number
  index: number | null
  band: string | null
  /** Why the index is withheld, when the panel knows (a sign-in page answering for the internet); absent from older views. */
  index_absent?: string | null
  headline: string
  /** The internet's median round trip over the last 30 s, the chart heading's "now p50" (2026-10-12; it was the folded Lag). */
  round_trip_ms: number | null
  state: string
  paused: boolean
  stale: boolean
  route: Stop[]
  hops: Hop[]
  pillars: Pillar[]
  /** Absent from views written by panels before 0.1.19 (the preview's fixtures). */
  chart?: ChartPoint[]
  chart_from?: number
  chart_to?: number
  chart_live?: boolean
  /** `local`, then `past router` and `tunnel` when drawn; empty = not drawn. */
  chart_legend?: string[]
  now_latency?: NowLatency | null
  /** The path's sparklines: the last three minutes of five-second points; absent from older views. */
  spark?: ChartPoint[]
  /** The Wi-Fi's own events inside the sparklines' window, oldest first (2026-09-28). */
  spark_marks?: PanelEvent[]
  events: PanelEvent[]
  dashboard_url: string | null
  /** Whether the agent's snapshot says this computer is enrolled; absent from older fixtures. */
  enrolled?: boolean
  /** The provider's name, for the leave confirmation. */
  provider?: string | null
  /**
   * Where this computer is connected, the header's second line (2026-10-08):
   * the sink's words ("On a phone hotspot · Airtel mobile") or the agent's
   * own ("On Wi-Fi"); null when nothing is known, absent from older views.
   */
  network?: string | null
  /** The kind of that link, for its icon: wifi, wired, tether, vpn or none; null when unknown, absent from older views. */
  network_kind?: 'wifi' | 'wired' | 'tether' | 'vpn' | 'none' | null
  /** What this computer is enrolled with, quiet beside the brand ("Enrolled with Example ISP", "Not enrolled"); absent from older views. */
  enrolment?: string | null
  notes: string[]
  /** A line under the path, only while names fail or a sign-in page answers for the internet; absent from older views. */
  path_note?: string | null
  /** The lines behind the note's (i): which public DNS servers answer, while names fail (2026-11-04). */
  path_note_tip?: string[]
  /** The Wi-Fi link under the path; absent on a wire or from older views. */
  link?: LinkView | null
  /** The Band fact's mark while on 2.4 GHz with the rate fallen since (2026-09-24). */
  band_flag?: { since: string; title: string } | null
  /** This computer's own traffic, only while it is busy; absent from older views. */
  own?: OwnView | null
  /** The "Run a speed check" button's state; absent from views before 2026-09-18. */
  check?: CheckView
  /** The agent's notification switches; absent from an agent older than them (2026-10-04). */
  notices?: NoticeSwitches | null
}

/** Which desktop notifications the agent shows. */
export interface NoticeSwitches {
  outages: boolean
  wifi: boolean
  quality: boolean
}

/** What the agent says about the content check, for the button. */
export interface CheckView {
  /** idle | running | starting | settling | outage | no-network | paused | ok | failed | discarded | metered | disabled */
  stage: string
  since: number | null
  /** The request this answers: the time the click wrote. */
  asked: number | null
  down_mbps: number | null
  up_mbps: number | null
  /** What latency did either side of that check: at rest, then under it. */
  ping_idle_ms: number | null
  ping_loaded_ms: number | null
  /** While running: starting | download | upload | finishing; absent from an older agent. */
  phase?: string | null
}

/** Seconds after a click with no answer from the agent before the button says so. */
export const CHECK_NO_ANSWER_S = 20

/**
 * The button's words and whether it is busy, from the agent's own account
 * rather than the click. `pressed` is the click the agent has not answered
 * yet, if any.
 */
export function checkButton(
  c: CheckView | undefined,
  pressed: number | null,
  now: number,
): { text: string; busy: boolean } {
  const mbps = (v: number | null) => (v === null ? '—' : v >= 100 ? v.toFixed(0) : v.toFixed(1))
  switch (c?.stage) {
    case 'running': {
      // The part under way, named (2026-09-23): a check is two transfers,
      // and "Checking speed…" alone gave no sense of it moving.
      const secs = `${Math.max(0, Math.round(now - (c.since ?? now)))} s`
      const word =
        c.phase === 'download' ? 'Downloading…' : c.phase === 'upload' ? 'Uploading…' : c.phase === 'finishing' ? 'Finishing…' : 'Checking speed…'
      return { text: `${word} ${secs}`, busy: true }
    }
    case 'starting':
      return { text: 'Starting a check…', busy: true }
    case 'settling':
      return { text: 'Waiting for a quiet moment on the connection…', busy: true }
    case 'outage':
      return { text: 'Waiting for the connection to come back…', busy: true }
    case 'no-network':
      return { text: 'Waiting for a network…', busy: true }
    case 'paused':
      return { text: 'Not run: measurement is paused', busy: false }
    case 'ok': {
      // The speed and what the line's latency did while it was measured.
      // A speed alone cannot say whether the connection stayed usable
      // while it was in use, which is the half people feel.
      const speed = `Checked: ${mbps(c.down_mbps)} Mbps down · ${mbps(c.up_mbps)} up`
      // `== null` on purpose: an older agent's snapshot omits these keys
      // entirely, and an absent figure must not print as a dash.
      const idle = c.ping_idle_ms
      const loaded = c.ping_loaded_ms
      if (idle == null || loaded == null) return { text: speed, busy: false }
      return { text: `${speed} · ${ms(idle)} idle, ${ms(loaded)} under load`, busy: false }
    }
    case 'failed':
      return { text: 'The check did not finish. Run it again', busy: false }
    case 'discarded':
      return { text: 'The network changed during the check. Run it again', busy: false }
    case 'metered':
      return { text: 'Not run: this connection is metered', busy: false }
    case 'disabled':
      return { text: 'Checks are turned off by your provider', busy: false }
  }
  if (pressed !== null) {
    return now - pressed < CHECK_NO_ANSWER_S
      ? { text: 'Starting a check…', busy: true }
      : { text: 'The agent did not answer. Is it running?', busy: false }
  }
  return { text: 'Run a speed check', busy: false }
}

/// `hopsense_core::leave::Outcome`, as the agent wrote it.
export interface LeaveOutcome {
  id: string
  at: number
  state: 'leaving' | 'left' | 'not-enrolled' | 'failed'
  sink?: string | null
  device_id?: string | null
  answer?: 'confirmed' | 'already-stopped' | 'not-recognised' | 'unreached' | null
  set_aside?: string | null
  message: string
}

/// `leave::Status`: where the panel's request stands.
export interface LeaveStatus {
  state: 'waiting' | 'leaving' | 'done'
  outcome: LeaveOutcome | null
}

/// `hopsense_core::connect::Outcome`, as the agent wrote it (2026-10-24).
export interface ConnectOutcome {
  id: string
  at: number
  state: 'connecting' | 'signing-in' | 'connected' | 'failed' | 'cancelled'
  service?: string | null
  message: string
  /** While signing in: the page the person finishes on. */
  open?: string | null
}

/// `connect::Status`: where the panel's request stands.
export interface ConnectStatus {
  state: 'waiting' | 'connecting' | 'signing-in' | 'done'
  outcome: ConnectOutcome | null
}

/// A dash, not a zero. One function, so no component decides for itself.
export function ms(v: number | null): string {
  if (v === null || !Number.isFinite(v)) return '—'
  return v >= 100 ? `${Math.round(v)} ms` : `${v.toFixed(1)} ms`
}

export function num(v: number | null): string {
  if (v === null || !Number.isFinite(v)) return '—'
  return String(Math.round(v))
}

/// The device's own clock, from its own UTC offset: a panel that shows the
/// viewer's time for a machine in another zone is a support call.
export function clock(ts: number, tzOffsetS: number): string {
  const d = new Date((ts + tzOffsetS) * 1000)
  const hh = String(d.getUTCHours()).padStart(2, '0')
  const mm = String(d.getUTCMinutes()).padStart(2, '0')
  return `${hh}:${mm}`
}

/// The colour for one of the spec's five band words.
///
/// The *thresholds* stay in Rust — `score::BANDS` — and only reach here as
/// a word, so there is one place a number becomes a band and this is not
/// it. Excellent and good read as well, okay and fair as worth a look,
/// poor as bad: the same three-way split the tray mark uses.
export function bandOfWord(word: string | null): Band {
  switch (word) {
    case 'excellent':
    case 'good':
      return 'ok'
    case 'okay':
    case 'fair':
      return 'warn'
    case 'poor':
      return 'bad'
    default:
      return 'none'
  }
}

/**
 * The progress strip under the button while a check runs: two segments,
 * download then upload. The one under way moves, one done is full, one to
 * come is faint. `null` when no check runs, so nothing is drawn.
 */
export function checkProgress(c: CheckView | undefined): { down: 'todo' | 'now' | 'done'; up: 'todo' | 'now' | 'done' } | null {
  if (c?.stage !== 'running') return null
  switch (c.phase) {
    case 'download':
      return { down: 'now', up: 'todo' }
    case 'upload':
      return { down: 'done', up: 'now' }
    case 'finishing':
      return { down: 'done', up: 'done' }
    default:
      return { down: 'todo', up: 'todo' }
  }
}

/** What Settings shows beyond its switches (2026-10-08): the panel's `about` command, read when Settings opens. */
export interface AboutView {
  tagline: string | null
  /** The brand website's host, for its link; null without a website. */
  site: string | null
  footprint: FootprintView | null
  /** Where Connect may sign in (2026-10-24); absent or empty for none. */
  home_services?: HomeService[]
}

/** One of the brand's home services: the region a person picks and its https origin. */
export interface HomeService {
  region: string
  url: string
  /** The time zones it is suggested for: IANA names, or prefixes ending in `/`. */
  zones?: string[]
}

/** What HopSense keeps on this computer, and what its speed checks moved in the last seven days. */
export interface FootprintView {
  history_bytes: number
  history_from: number | null
  checks_week: number
  check_bytes_week: number
}

/** A size the way a person reads it: "820 KB", "41 MB", "1.2 GB" (decimal units, one decimal under ten). */
export function bytesText(n: number): string {
  const units = ['bytes', 'KB', 'MB', 'GB', 'TB']
  let v = Math.max(0, n)
  let i = 0
  while (v >= 1000 && i < units.length - 1) {
    v /= 1000
    i++
  }
  if (i === 0) return `${Math.round(v)} bytes`
  return `${v < 10 ? v.toFixed(1) : Math.round(v)} ${units[i]}`
}

/** How long a history reaches back: "under a day", "1 day", "6 days". */
export function spanText(from: number, now: number): string {
  const days = Math.floor(Math.max(0, now - from) / 86400)
  return days < 1 ? 'under a day' : days === 1 ? '1 day' : `${days} days`
}

/** One measurement module and the person's choice for it (`modules --json`,
    spec/local-v1.md; design/modules.md). */
export interface ModuleEntry {
  name: string
  title: string
  version: number | null
  state: 'on' | 'off' | 'waiting' | 'unavailable'
  why: 'not-built' | 'platform' | 'servers-only' | null
  by: 'you' | 'nexthop' | 'provider' | 'server' | 'default' | null
  class: 'light' | 'data' | 'private'
  local: boolean
  upload: 'never' | 'asked'
  cost: string
  consent: string
}

/** The modules, and what the Nexthop plugin's defaults turned on. */
export interface ModulesDoc {
  v: number
  modules: ModuleEntry[]
  defaults: { by: string; at: number | null; told: boolean; line: string | null } | null
}

/** Where a switch asked of the agent stands. */
export interface ModuleAsk {
  state: 'waiting' | 'done'
  ok: boolean
  message: string
}
