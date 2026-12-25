import { test, expect, type Page } from '@playwright/test'

// Why the Wi-Fi dropped (2026-12-25, design/wifi-drops.md): a row the
// `kicks` module explained says who ended the association in its sentence,
// and the 802.11 reason waits behind an (i), shown on a click. A row with
// no reason has no (i).
const view = {
  history_range: '30m', history_label: 'last 30 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.95', at: 1000, age_s: 1, tz_offset_s: 0, enrolled: true,
  index: 88, band: 'good', headline: 'Your connection is fine', round_trip_ms: 12, state: 'ok',
  paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.1.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'Wi-Fi', ms: 4, loss: 0, band: 'ok', down: false },
    { label: 'Past router', ms: 8, loss: 0, band: 'ok', down: false },
  ],
  pillars: [], chart: [], chart_from: 0, chart_to: 1800, chart_live: true, chart_legend: ['local', 'past router', ''], now_latency: null,
  events: [
    { ts: 960, kind: 'disassociate', severity: 'warn', leg: 'local', text: 'Disconnected · 12 s · kicked by the access point · 12 s', why: 'Reason 4: inactivity' },
    { ts: 900, kind: 'roam', severity: 'info', leg: 'local', text: 'Roamed to another access point' },
  ],
  dashboard_url: null, notes: [],
}

async function open(page: Page) {
  await page.addInitScript((v) => {
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => null } })
  }, view)
  await page.goto('/')
  await expect(page.getByText(view.headline)).toBeVisible()
}

for (const scheme of ['dark', 'light'] as const) {
  test(`a kick says who in its row and the reason behind the (i) (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await open(page)
    const kick = page.locator('.events [data-event="disassociate"]')
    await expect(kick).toContainText('kicked by the access point')
    await expect(kick).not.toContainText('Reason 4')
    const i = kick.locator('[data-event-why]')
    await expect(i.locator('svg')).toHaveCount(1)
    await expect(i).toHaveAttribute('aria-expanded', 'false')
    await i.click()
    await expect(i).toHaveAttribute('aria-expanded', 'true')
    await expect(kick.locator('[data-event-why-tip]')).toHaveText('Reason 4: inactivity')
    await i.click()
    await expect(kick.locator('[data-event-why-tip]')).toHaveCount(0)
    // A roam with nothing more to say has no (i).
    await expect(page.locator('.events [data-event="roam"] [data-event-why]')).toHaveCount(0)
  })
}
