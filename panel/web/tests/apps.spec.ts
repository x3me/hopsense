import { test, expect, type Page } from '@playwright/test'

// The Apps view (2026-12-25, design/apps.md): its button in the header
// only while the agent says `apps` or `sockets` is on; a skeleton until
// the first interval is over; then the programs, busiest first, what no
// program accounts for and the timing line, with where they come from
// behind an (i); Back, Escape, and the view closing once both are off.

const NOW = 1_789_730_000
const view = (apps: Record<string, unknown> | null) => ({
  platform: 'linux', history_range: '30m', history_label: 'last 30 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.96', at: NOW, age_s: 1, tz_offset_s: 19800, provider: null, enrolled: false,
  index: 94, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 12.4, state: 'ok', paused: false, stale: false,
  route: [], hops: [], pillars: [], chart: [], chart_from: NOW - 1800, chart_to: NOW, chart_live: true, chart_legend: ['local', '', ''],
  now_latency: null, events: [], dashboard_url: null, notes: [],
  check: { stage: 'idle', since: null, asked: null, down_mbps: null, up_mbps: null },
  apps,
})

const collecting = {
  collecting: true, rows: [], other: null, since: NOW - 1, timing: null, timing_tip: [], timing_absent: null,
  timing_collecting: true, apps: true,
}

const hist = (n: number, down: number): [number, number, number][] =>
  Array.from({ length: n }, (_, i) => [NOW - (n - i) * 3, down * ((i % 4) + 1), down / 20])

const measured = {
  collecting: false,
  rows: [
    { name: 'firefox', other_user: false, down: '10 Mbps', up: '248 kbps', down_bps: 1_250_000, up_bps: 31_000, conns: 14, rtt: '23 ms', total: '412 MB down · 9.8 MB up', hist: hist(20, 300_000) },
    { name: 'Another user\'s programs', other_user: true, down: '0', up: '0', down_bps: 0, up_bps: 0, conns: 2, rtt: null, total: null, hist: hist(20, 0) },
  ],
  other: { name: 'Other', other_user: false, down: '2.7 Mbps', up: '96 kbps', down_bps: 340_000, up_bps: 12_000, conns: 0, rtt: null, total: null, hist: [] },
  since: NOW - 600,
  timing: '24 ms round trip · 2.9 ms queueing',
  timing_tip: ['Medians over 11 connections', '95th: 182 ms round trip, 31 ms queueing'],
  timing_absent: null,
  timing_collecting: false,
  apps: true,
}

async function open(page: Page, apps: Record<string, unknown> | null) {
  await page.clock.install({ time: new Date(NOW * 1000) })
  await page.addInitScript((v) => {
    const w = window as unknown as { __view: typeof v; __HOPSENSE_PREVIEW__: Record<string, unknown> }
    w.__view = v
    w.__HOPSENSE_PREVIEW__ = {
      panel_view: () => ({ ...w.__view }),
      fit_height: () => null,
      dismiss: () => null,
    }
  }, view(apps))
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
}

const agentSays = (page: Page, apps: Record<string, unknown> | null) =>
  page.evaluate((a) => {
    const w = window as unknown as { __view: { apps: unknown } }
    w.__view = { ...w.__view, apps: a }
  }, apps)

test('no Apps button while both modules are off', async ({ page }) => {
  await open(page, null)
  await expect(page.getByRole('button', { name: 'Settings' })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Apps using the network' })).toHaveCount(0)
})

test('a skeleton until the first interval, then the programs and the timing', async ({ page }) => {
  await open(page, collecting)
  await page.getByRole('button', { name: 'Apps using the network' }).click()
  await expect(page.getByRole('heading', { name: 'Apps' })).toBeVisible()
  await expect(page.getByRole('status', { name: "Reading this computer's connections" })).toBeVisible()
  await expect(page.getByRole('status', { name: "Timing this computer's connections" })).toBeVisible()
  // The window keeps its controls while the figures load.
  await expect(page.getByRole('button', { name: 'Back' })).toBeEnabled()

  await agentSays(page, measured)
  await page.clock.runFor(2100)
  await expect(page.locator('[data-skeleton]')).toHaveCount(0)
  const firefox = page.locator('[data-app="firefox"]')
  await expect(firefox.locator('[data-app-down]')).toHaveText('10 Mbps')
  await expect(firefox.locator('[data-app-up]')).toHaveText('248 kbps')
  await expect(firefox).toContainText('14 connections · 23 ms · 412 MB down · 9.8 MB up')
  await expect(firefox.locator('[data-app-strip] rect')).not.toHaveCount(0)
  await expect(page.locator('[data-app="Another user\'s programs"]')).toBeVisible()
  await expect(page.locator('[data-app-other]')).toContainText('2.7 Mbps')
  await expect(page.locator('[data-apps-timing-line]')).toHaveText('24 ms round trip · 2.9 ms queueing')

  // Where they come from, behind the (i); the timing's parts behind its own.
  await expect(page.locator('[data-apps-tip]')).toHaveCount(0)
  await page.getByRole('button', { name: 'Where these come from' }).click()
  await expect(page.locator('[data-apps-tip]')).toContainText('Totals since 16:33')
  await page.getByRole('button', { name: 'What the timing is made of' }).click()
  await expect(page.locator('[data-apps-timing-tip]')).toContainText('Medians over 11 connections')
  await page.locator('[data-apps-view]').screenshot({ path: 'test-results/apps-view.png' })

  await page.getByRole('button', { name: 'Back' }).click()
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  await expect(page.locator('[data-apps-view]')).toHaveCount(0)
})

test('Escape goes back, and the view closes once both modules are off', async ({ page }) => {
  await open(page, measured)
  await page.getByRole('button', { name: 'Apps using the network' }).click()
  await expect(page.locator('[data-apps-view]')).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(page.locator('[data-apps-view]')).toHaveCount(0)
  await expect(page.getByText('Your connection is fine')).toBeVisible()

  await page.getByRole('button', { name: 'Apps using the network' }).click()
  await expect(page.locator('[data-apps-view]')).toBeVisible()
  await agentSays(page, null)
  await page.clock.runFor(2100)
  await expect(page.locator('[data-apps-view]')).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Apps using the network' })).toHaveCount(0)
})

test('timing alone shows its line and no programs', async ({ page }) => {
  await open(page, { ...measured, apps: false, rows: [], other: null, collecting: false, since: null })
  await page.getByRole('button', { name: 'Apps using the network' }).click()
  await expect(page.locator('[data-apps-timing-line]')).toHaveText('24 ms round trip · 2.9 ms queueing')
  await expect(page.getByText('Using the network')).toHaveCount(0)
})
