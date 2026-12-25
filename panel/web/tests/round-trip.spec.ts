import { test, expect, type Page } from '@playwright/test'

// The header's figure is the internet's median round trip, the chart
// heading's "now p50" (decided 2026-10-12). It was the folded Lag (p75 plus
// 1.5 x jitter plus loss), which nothing else on the panel added up to; that
// Lag is behind Response's (i), as what Response was scored from.
const view = {
  history_range: '5m', history_label: 'last 5 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.64', at: 1000, age_s: 1, tz_offset_s: 0, enrolled: true, provider: 'Example ISP',
  index: 88, band: 'good', headline: 'Your connection is fine', round_trip_ms: 8.0, state: 'ok',
  paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'wlan0 · Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.1.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'Wi-Fi', ms: 3.1, loss: 0, band: 'ok', down: false },
    { label: 'Past router', ms: 4.7, loss: 0, band: 'ok', down: false },
  ],
  pillars: [
    {
      name: 'Response', value: 87, band: 'good', absent: null,
      tip: ['Lag 24.6 ms · last minute', '= 9.6 ms round trip (p75)', '+ 15.0 ms for jitter 10.0 ms'],
    },
    { name: 'Reliability', value: 100, band: 'excellent', absent: null },
    { name: 'Speed', value: 94, band: 'excellent', absent: null },
  ],
  chart: [], chart_from: 700, chart_to: 1000, chart_live: true, chart_legend: ['local', 'past router', ''],
  now_latency: { p50: 8.0, p95: 33.0, jitter: 10.0 },
  events: [], dashboard_url: null, notes: [],
}

async function open(page: Page, extra: Record<string, unknown> = {}) {
  await page.addInitScript((v) => {
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => null } })
  }, { ...view, ...extra })
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
}

for (const scheme of ['dark', 'light'] as const) {
  test(`the header shows the chart's round trip, and Response's (i) the Lag it was scored from (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await open(page)
    const trip = page.locator('[data-round-trip]')
    await expect(trip).toContainText('Round trip')
    await expect(trip.locator('.v')).toHaveText('8.0 ms')
    await expect(page.locator('[data-chart-now]')).toContainText('p50 8.0 ms')
    await expect(page.locator('header')).not.toContainText('Lag')

    // Only a pillar with lines has an (i); its lines stay closed until asked.
    await expect(page.locator('[data-pillar-info]')).toHaveCount(1)
    const info = page.locator('[data-pillar-info="Response"]')
    await expect(info).toHaveAttribute('aria-expanded', 'false')
    await expect(page.locator('[data-pillar-tip]')).toHaveCount(0)
    await info.click()
    await expect(info).toHaveAttribute('aria-expanded', 'true')
    const tip = page.locator('[data-pillar-tip] > div')
    await expect(tip).toHaveText(['Lag 24.6 ms · last minute', '= 9.6 ms round trip (p75)', '+ 15.0 ms for jitter 10.0 ms'])
    // Under all three pillars, each line on one row.
    const pillars = (await page.locator('.pillars').boundingBox())!
    const box = (await page.locator('[data-pillar-tip]').boundingBox())!
    expect(box.width).toBeGreaterThan(pillars.width * 0.8)
    for (const line of await tip.all()) {
      const b = (await line.boundingBox())!
      expect(b.height).toBeLessThan(20)
    }
    await page.locator('.pillars').screenshot({ path: `test-results/response-tip-${scheme}.png` })
    await page.locator('header').screenshot({ path: `test-results/round-trip-${scheme}.png` })
    await info.click()
    await expect(page.locator('[data-pillar-tip]')).toHaveCount(0)
  })
}

test('no round trip is a dash, never a figure', async ({ page }) => {
  await open(page, { round_trip_ms: null, now_latency: null })
  await expect(page.locator('[data-round-trip] .v')).toHaveText('—')
})
