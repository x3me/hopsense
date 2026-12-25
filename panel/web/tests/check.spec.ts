import { test, expect, type Page } from '@playwright/test'

// "Run a speed check" (2026-09-18; "Run a check" until 2026-10-16). The
// button wrote a request the agent never read and then said "Asked at
// 18:13" for ever. It now follows what the agent says: starting, waiting
// and why, running and for how long, and the result, with a spinner while
// something is happening.

const NOW = 1_789_730_000
const view = () => ({
  platform: 'linux', history_range: '30m', history_label: 'last 30 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.22', at: NOW, age_s: 1, tz_offset_s: 19800, provider: 'Example ISP', enrolled: true,
  index: 94, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 12.4, state: 'ok', paused: false, stale: false,
  route: [], hops: [], pillars: [], chart: [], chart_from: NOW - 1800, chart_to: NOW, chart_live: true, chart_legend: ['local', '', ''],
  now_latency: null, events: [], dashboard_url: null, notes: [],
  check: { stage: 'idle', since: null, asked: null, down_mbps: null, up_mbps: null },
})

async function open(page: Page) {
  await page.clock.install({ time: new Date(NOW * 1000) })
  await page.addInitScript((v) => {
    const w = window as unknown as { __view: typeof v; __HOPSENSE_PREVIEW__: Record<string, unknown> }
    w.__view = v
    w.__HOPSENSE_PREVIEW__ = {
      // A fresh object each refresh, as the real bridge hands over.
      panel_view: () => ({ ...w.__view }),
      request_check: () => Date.now() / 1000,
      fit_height: () => null,
      dismiss: () => null,
    }
  }, view())
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
}

const agentSays = (page: Page, check: Record<string, unknown>) =>
  page.evaluate((c) => {
    const w = window as unknown as { __view: { check: unknown } }
    w.__view = { ...w.__view, check: c }
  }, check)

const menu = async (page: Page) => {
  await page.getByRole('button', { name: 'More' }).click()
  return page.getByTestId('check-button')
}

// The part under way, named, and a strip that moves (2026-09-23): download
// then upload, the segment under way sweeping, one done full. Said in the
// body since the actions moved behind ⋯ (2026-09-25); nothing is drawn
// when no check runs.
test('a running check names its phase and draws its progress', async ({ page }) => {
  await open(page)
  const status = page.getByTestId('check-status')
  await expect(status).toHaveCount(0)
  const t = await page.evaluate(() => Date.now() / 1000)
  await agentSays(page, { stage: 'running', since: t - 6, asked: null, phase: 'download' })
  await page.clock.runFor(2100)
  await expect(status.locator('.check-line')).toHaveText(/^Downloading… [6-9] s$/)
  const strip = page.getByTestId('check-progress')
  await expect(strip.locator('[data-seg="down"]')).toHaveClass(/\bnow\b/)
  await expect(strip.locator('[data-seg="up"]')).toHaveClass(/\btodo\b/)
  await status.screenshot({ path: 'test-results/check-download.png' })
  await agentSays(page, { stage: 'running', since: t - 6, asked: null, phase: 'upload' })
  await page.clock.runFor(2100)
  await expect(status.locator('.check-line')).toHaveText(/^Uploading… \d+ s$/)
  await expect(strip.locator('[data-seg="down"]')).toHaveClass(/\bdone\b/)
  await expect(strip.locator('[data-seg="up"]')).toHaveClass(/\bnow\b/)
  await status.screenshot({ path: 'test-results/check-upload.png' })
  await agentSays(page, { stage: 'ok', since: t + 14, asked: null, down_mbps: 185, up_mbps: 92.4 })
  await page.clock.runFor(2100)
  await expect(page.getByTestId('check-status')).toHaveCount(0)
})

test('a check the agent runs is followed from the click to the result', async ({ page }) => {
  await open(page)
  let button = await menu(page)
  await expect(button).toHaveText('Run a speed check')
  await button.click()
  // The menu closes on the choice, and the body says what is happening.
  await expect(page.getByTestId('more-menu')).toHaveCount(0)
  const line = page.getByTestId('check-status').locator('.check-line')
  await expect(line).toHaveText('Starting a check…')
  await expect(page.getByTestId('check-status').locator('.spin')).toHaveCount(1)
  button = await menu(page)
  await expect(button).toBeDisabled()
  await page.keyboard.press('Escape')

  const asked = await page.evaluate(() => Date.now() / 1000)
  await agentSays(page, { stage: 'running', since: asked - 12, asked, down_mbps: null, up_mbps: null })
  await page.clock.runFor(2100)
  await expect(line).toHaveText(/^Checking speed… 1[2-5] s$/)
  await page.getByTestId('check-status').screenshot({ path: 'test-results/check-running.png' })

  // An older agent sends no latency figures, and none are invented.
  await agentSays(page, { stage: 'ok', since: asked + 20, asked, down_mbps: 312.4, up_mbps: 98.2 })
  await page.clock.runFor(2100)
  await expect(page.getByTestId('check-status')).toHaveCount(0)
  button = await menu(page)
  await expect(button).toHaveText('Checked: 312 Mbps down · 98.2 up')
  await expect(button).toBeEnabled()
  await expect(button.locator('.spin')).toHaveCount(0)
  await page.keyboard.press('Escape')

  // With them, the line says what latency did while the check ran: a speed
  // alone cannot say whether the connection stayed usable while in use.
  await agentSays(page, {
    stage: 'ok',
    since: asked + 20,
    asked,
    down_mbps: 7.1,
    up_mbps: 22.4,
    ping_idle_ms: 7.4,
    ping_loaded_ms: 219.7,
  })
  await page.clock.runFor(2100)
  button = await menu(page)
  await expect(button).toHaveText('Checked: 7.1 Mbps down · 22.4 up · 7.4 ms idle, 220 ms under load')
})

test('a check that waits says what for, and one that is not run says why', async ({ page }) => {
  await open(page)
  for (const [stage, words, busy] of [
    ['settling', 'Waiting for a quiet moment on the connection…', true],
    ['outage', 'Waiting for the connection to come back…', true],
    ['metered', 'Not run: this connection is metered', false],
    ['paused', 'Not run: measurement is paused', false],
    ['failed', 'The check did not finish. Run it again', false],
  ] as const) {
    await agentSays(page, { stage, since: NOW, asked: NOW, down_mbps: null, up_mbps: null })
    await page.clock.runFor(2100)
    // Waiting is said in the body; a result only in the menu.
    await expect(page.getByTestId('check-status')).toHaveCount(busy ? 1 : 0)
    const button = await menu(page)
    await expect(button).toHaveText(words)
    expect(await button.isDisabled()).toBe(busy)
    await page.keyboard.press('Escape')
  }
})

test('a click the agent never answers says so rather than spinning for ever', async ({ page }) => {
  await open(page)
  const button = await menu(page)
  await button.click()
  await expect(page.getByTestId('check-status').locator('.check-line')).toHaveText('Starting a check…')
  await page.clock.runFor(22_000)
  await expect(page.getByTestId('check-status')).toHaveCount(0)
  const again = await menu(page)
  await expect(again).toHaveText('The agent did not answer. Is it running?')
  await expect(again).toBeEnabled()
})

// The ⋯ menu (2026-09-25): it lays over the panel, so opening it asks for no
// new height, and it closes on Escape and on a press elsewhere.
test('the menu opens without resizing the window and closes on Escape or a press elsewhere', async ({ page }) => {
  await open(page)
  const heights: number[] = []
  let dismissed = 0
  await page.exposeFunction('__fit', (h: number) => heights.push(h))
  await page.exposeFunction('__dismissed', () => dismissed++)
  await page.evaluate(() => {
    const w = window as unknown as { __HOPSENSE_PREVIEW__: Record<string, unknown>; __fit: (h: number) => void; __dismissed: () => void }
    w.__HOPSENSE_PREVIEW__.fit_height = (a: { height: number }) => {
      w.__fit(a.height)
      return null
    }
    w.__HOPSENSE_PREVIEW__.dismiss = () => {
      w.__dismissed()
      return null
    }
  })
  await page.getByRole('button', { name: 'More' }).click()
  await expect(page.getByTestId('more-menu')).toBeVisible()
  await expect(page.getByRole('button', { name: 'More' })).toHaveAttribute('aria-expanded', 'true')
  await page.clock.runFor(500)
  expect(heights).toEqual([])
  await page.keyboard.press('Escape')
  await expect(page.getByTestId('more-menu')).toHaveCount(0)
  // Escape closed the menu, not the panel.
  expect(dismissed).toBe(0)
  await page.getByRole('button', { name: 'More' }).click()
  await page.getByText('Your connection is fine').click()
  await expect(page.getByTestId('more-menu')).toHaveCount(0)
})
