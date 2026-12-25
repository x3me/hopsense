import { Check, Copy } from 'lucide-react'
import { useLayoutEffect, useRef, useState } from 'react'

/** The windows a report file covers (spec/report-v1.md): the last hour by default. */
export const WINDOWS: [number, string][] = [[1, 'Last hour'], [6, 'Last 6 hours'], [24, 'Last 24 hours']]

/** A report file just saved, as the panel's `Saved` says it (support.rs). */
export interface Saved {
  path: string
  name: string
  from: number
  to: number
  tz_offset_s: number
  headline: string
  /** The page that reads the file, from the Rust side: the window names no address. */
  read_at: string
}

const MONTHS = ['January', 'February', 'March', 'April', 'May', 'June', 'July', 'August', 'September', 'October', 'November', 'December']

/** A time on the file's own clock, as hopsense.net/report shows it: its offset, not this window's. */
function clock(t: number, tz: number) {
  const d = new Date((t + tz) * 1000)
  const two = (n: number) => String(n).padStart(2, '0')
  return { time: `${two(d.getUTCHours())}:${two(d.getUTCMinutes())}`, day: `${d.getUTCDate()} ${MONTHS[d.getUTCMonth()]}` }
}

/**
 * The message a person sends to their provider with the file (decided
 * 2026-10-16: a short explanation and the link to HopSense's Read a Report
 * page, sent with the file to the ISP's support). A file arriving alone
 * says nothing about what it is or how to open it; this names it, its
 * hour and what HopSense found, in the file's own words, and where to
 * read it.
 */
export function reportMessage(s: Saved): string {
  const from = clock(s.from, s.tz_offset_s)
  const to = clock(s.to, s.tz_offset_s)
  const span = from.day === to.day ? `${from.time} to ${to.time} on ${to.day}` : `${from.time} on ${from.day} to ${to.time} on ${to.day}`
  return [
    'Hello,',
    `I have attached a HopSense report on my internet connection (${s.name}). It covers ${span}, measured from my computer through the router and out to the internet.`,
    `HopSense's summary: ${s.headline}`,
    `To read it, open ${s.read_at} and choose the file. It opens in your browser; nothing is uploaded.`,
  ].join('\n\n')
}

/**
 * The clipboard, from a click. The webview's own clipboard first; where a
 * webview does not offer it, the box's text selected and copied, which every
 * one of them still does.
 */
async function copy(text: string, box: HTMLTextAreaElement | null): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text)
    return true
  } catch {
    // Not offered here: the selection below.
  }
  if (box === null) return false
  box.focus()
  box.select()
  try {
    return document.execCommand('copy')
  } catch {
    return false
  }
}

/**
 * Where the file went, and the message to send with it, ready to copy. The
 * view holds the window open (`support_mode`), so on Linux, where the text
 * is the panel's to give until something else is copied, it is still there
 * to paste after the pointer has moved to the mail.
 */
export function SavedReport({ saved }: { saved: Saved }) {
  const box = useRef<HTMLTextAreaElement>(null)
  const [copied, setCopied] = useState<boolean | null>(null)
  const text = reportMessage(saved)
  // The whole message on screen, not a box to scroll: as tall as its text
  // wraps to, and the window grows to it (`useFitHeight`).
  useLayoutEffect(() => {
    const b = box.current
    if (b === null) return
    b.style.height = 'auto'
    b.style.height = `${b.scrollHeight + 2}px`
  }, [text])
  return <div className="saved-report">
    <p role="status">Saved locally: {saved.path}</p>
    <label>Message for your provider<textarea ref={box} readOnly rows={4} value={text} /></label>
    <div className="support-buttons">
      <button type="button" onClick={() => void copy(text, box.current).then(setCopied)}><Copy size={13} strokeWidth={2} aria-hidden="true" />Copy message</button>
      {copied === true ? <span className="copied" role="status"><Check size={13} strokeWidth={2.2} aria-hidden="true" />Copied</span> : null}
    </div>
    {copied === false ? <p role="alert">Select the message and copy it.</p> : null}
  </div>
}
