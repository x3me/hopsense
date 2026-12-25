import { test, expect, type Page } from '@playwright/test'

// "Download a report" (2026-10-16). The tray's "Copy report" put a day of
// plain text on the clipboard that hopsense.net/report cannot read, and the
// report itself is too large to paste. The ⋯ menu and the tray now save the
// file, and the panel gives the message to send with it: the file's name,
// its hour on the file's own clock, HopSense's headline, and where to read
// it, for the person to attach the file and send it to their ISP's
// support.

const NOW = 1_789_730_000
const view = () => ({
  platform: 'linux', history_range: '30m', history_label: 'last 30 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.68', at: NOW, age_s: 1, tz_offset_s: 19800, provider: 'Example ISP', enrolled: true,
  index: 94, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 12.4, state: 'ok', paused: false, stale: false,
  route: [], hops: [], pillars: [], chart: [], chart_from: NOW - 1800, chart_to: NOW, chart_live: true, chart_legend: ['local', '', ''],
  now_latency: null, events: [], dashboard_url: null, notes: [],
  check: { stage: 'idle', since: null, asked: null, down_mbps: null, up_mbps: null },
})

const NAME = 'hopsense-report-2026-09-18-1643.json.gz'
const saved = (from: number, to: number) => ({
  path: `/home/me/Downloads/${NAME}`, name: NAME, from, to, tz_offset_s: 19800,
  headline: "The problem is past the customer's router: the router answered but nothing beyond it did, 2 times, 3 min in total (16:02, 16:31).",
  read_at: 'https://hopsense.net/report',
})

// The window opened as the tray opens it, or not, its intent answered after
// `intentMs`; `report_download` answers with `answer`, or refuses with it
// when it is a string. Every height the page asks for is kept, and whether
// the panel's own view was ever drawn.
async function open(page: Page, { intent = false, intentMs = 0, answer = saved(1_789_726_380, 1_789_729_980) as unknown } = {}) {
  await page.addInitScript(([v, intent, intentMs, answer]) => {
    const w = window as unknown as { __HOPSENSE_PREVIEW__: Record<string, unknown>; calls: unknown[]; fits: number[]; drewPanel: boolean }
    w.calls = []
    w.fits = []
    w.drewPanel = false
    new MutationObserver(() => { if (document.querySelector('.inner') !== null) w.drewPanel = true })
      .observe(document, { childList: true, subtree: true })
    w.__HOPSENSE_PREVIEW__ = {
      panel_view: () => ({ ...(v as object) }),
      fit_height: (a: { height: number }) => { w.fits.push(a.height); return null },
      dismiss: () => null,
      download_intent: () => new Promise((resolve) => setTimeout(() => resolve(intent), intentMs as number)),
      support_mode: (a: { enabled: boolean }) => { w.calls.push(['mode', a.enabled]); return null },
      report_download: (a: { hours: number }) => {
        w.calls.push(['download', a.hours])
        return typeof answer === 'string' ? Promise.reject(answer) : answer
      },
    }
  }, [view(), intent, intentMs, answer] as const)
  await page.goto('/')
}

const calls = (page: Page) => page.evaluate(() => (window as unknown as { calls: unknown[] }).calls)
const fits = (page: Page) => page.evaluate(() => (window as unknown as { fits: number[] }).fits)

const MESSAGE = [
  'Hello,',
  `I have attached a HopSense report on my internet connection (${NAME}). It covers 15:43 to 16:43 on 18 September, measured from my computer through the router and out to the internet.`,
  "HopSense's summary: The problem is past the customer's router: the router answered but nothing beyond it did, 2 times, 3 min in total (16:02, 16:31).",
  'To read it, open https://hopsense.net/report and choose the file. It opens in your browser; nothing is uploaded.',
].join('\n\n')

test.use({ permissions: ['clipboard-read', 'clipboard-write'] })

test('the menu downloads the chosen window and gives the message to send with it', async ({ page }) => {
  await open(page)
  await page.getByRole('button', { name: 'More' }).click()
  await expect(page.locator('.more-menu button')).toHaveText(['Run a speed check', 'Open dashboard', 'Download a report', 'Report a problem'])
  await page.getByRole('menuitem', { name: 'Download a report' }).click()
  await expect(page.getByRole('heading', { name: 'Download a report' })).toBeVisible()
  // Opened from the panel, it keeps the panel's height (`useFitHeight`):
  // the pointer that chose it is still over the window.
  const height = await page.evaluate(() => window.innerHeight)
  await expect.poll(async () => (await fits(page)).at(-1)).toBe(height)
  await expect(page.getByRole('radio', { name: 'Last hour' })).toBeChecked()
  await page.getByRole('radio', { name: 'Last 6 hours' }).check()
  await page.getByRole('button', { name: 'Download', exact: true }).click()
  await expect(page.getByRole('status')).toHaveText(`Saved locally: /home/me/Downloads/${NAME}`)
  const box = page.getByLabel('Message for your provider')
  // Text to take away, not a field: no resize grip (2026-10-17).
  expect(await box.evaluate((b) => getComputedStyle(b).resize)).toBe('none')
  await expect(box).toHaveValue(MESSAGE)
  // All of it on screen: the box is as tall as its text.
  expect(await box.evaluate((b) => b.scrollHeight <= b.clientHeight + 1)).toBe(true)
  for (const scheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme: scheme })
    await page.screenshot({ path: `test-results/download-saved-${scheme}.png` })
  }
  await page.getByRole('button', { name: 'Copy message' }).click()
  await expect(page.locator('.copied')).toHaveText('Copied')
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(MESSAGE)
  // Held open while it is up, as the report form is, and let go on Back.
  await page.getByRole('button', { name: 'Back', exact: true }).click()
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  expect(await calls(page)).toEqual([['mode', true], ['download', 6], ['mode', false]])
})

test('opened by the tray, the window starts at the download', async ({ page }) => {
  await open(page, { intent: true })
  await expect(page.getByRole('heading', { name: 'Download a report' })).toBeVisible()
  await page.getByRole('button', { name: 'Download', exact: true }).click()
  await expect(page.getByLabel('Message for your provider')).toHaveValue(MESSAGE)
  expect(await calls(page)).toEqual([['mode', true], ['download', 1]])
})

// Opened at the view, the window fits it alone (2026-10-17). The panel was
// drawn first while the tray's intent was on its way, asked for its own
// height, and the view kept the taller window as its floor: 588 px for
// 220 px of contents, which Hyprland grew about its middle into the bar.
test('opened by the tray, the window is as tall as the download view', async ({ page }) => {
  await open(page, { intent: true, intentMs: 150 })
  await expect(page.getByRole('heading', { name: 'Download a report' })).toBeVisible()
  const own = await page.locator('.support-editor').evaluate((n) => n.scrollHeight + 4)
  await expect.poll(async () => (await fits(page)).at(-1)).toBe(own)
  expect(Math.max(...(await fits(page)))).toBeLessThan(await page.evaluate(() => window.innerHeight))
  expect(await page.evaluate(() => (window as unknown as { drewPanel: boolean }).drewPanel)).toBe(false)
})

test('an hour across midnight names both days', async ({ page }) => {
  await open(page, { answer: saved(1_789_668_000, 1_789_671_600) })
  await page.getByRole('button', { name: 'More' }).click()
  await page.getByRole('menuitem', { name: 'Download a report' }).click()
  await page.getByRole('button', { name: 'Download', exact: true }).click()
  await expect(page.getByLabel('Message for your provider')).toHaveValue(/It covers 23:30 on 17 September to 00:30 on 18 September, /)
})

test('a download that fails says why and offers no message', async ({ page }) => {
  await open(page, { answer: 'Your Downloads folder could not be found. Use the report command to choose a file.' })
  await page.getByRole('button', { name: 'More' }).click()
  await page.getByRole('menuitem', { name: 'Download a report' }).click()
  await page.getByRole('button', { name: 'Download', exact: true }).click()
  await expect(page.getByRole('alert')).toContainText('Downloads folder could not be found')
  await expect(page.getByLabel('Message for your provider')).toHaveCount(0)
})

// Where a webview offers no clipboard of its own, the message is selected
// and copied, which every webview still does.
test('without the clipboard API the message is selected and copied', async ({ page }) => {
  await page.addInitScript(() => {
    const w = window as unknown as { copies: string[] }
    w.copies = []
    Object.defineProperty(navigator, 'clipboard', { value: { writeText: () => Promise.reject(new Error('not here')) } })
    document.execCommand = (command: string) => {
      w.copies.push(`${command}:${window.getSelection()?.toString() || (document.activeElement as HTMLTextAreaElement | null)?.value?.slice((document.activeElement as HTMLTextAreaElement).selectionStart, (document.activeElement as HTMLTextAreaElement).selectionEnd)}`)
      return true
    }
  })
  await open(page, { intent: true })
  await page.getByRole('button', { name: 'Download', exact: true }).click()
  await page.getByRole('button', { name: 'Copy message' }).click()
  await expect(page.locator('.copied')).toHaveText('Copied')
  expect(await page.evaluate(() => (window as unknown as { copies: string[] }).copies)).toEqual([`copy:${MESSAGE}`])
})
