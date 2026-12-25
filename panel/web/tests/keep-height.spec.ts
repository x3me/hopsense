import { test, expect } from '@playwright/test'

// Opening Settings must not shrink the window (2026-09-24). On Omarchy focus
// follows the pointer: a window that shrinks out from under it loses focus,
// and the panel closes on focus loss, so the gear closed the window it had
// just asked for. A sub-view never asks for less than the window's height
// when it opened; it may still grow.
const view = {
  history_range: '1h', history_label: 'last hour', bucket_seconds: 120, update_required: false,
  brand: 'HopSense', agent_version: '0.1.34', at: 1000, age_s: 1, tz_offset_s: 0,
  index: 94, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 23, state: 'ok',
  paused: false, stale: false, enrolled: true,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.1.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'LOCAL', ms: 4.2, loss: 0, band: 'ok', down: false },
    { label: 'PAST ROUTER', ms: 5.3, loss: 0, band: 'ok', down: false },
  ],
  pillars: [], chart: [], chart_from: 0, chart_to: 3600, chart_live: false, chart_legend: ['local', 'past router', ''], now_latency: null, events: [],
  dashboard_url: 'https://sink.example/d/x', notes: [],
}

test('opening Settings never asks for a shorter window', async ({ page }) => {
  await page.setViewportSize({ width: 520, height: 760 })
  await page.addInitScript((v) => {
    const fits: number[] = []
    Object.assign(window, {
      fits,
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        fit_height: (a: { height: number }) => { fits.push(a.height); return null },
        dismiss: () => null,
        request_check: () => Date.now() / 1000,
        open_dashboard: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  await page.evaluate(() => { (window as unknown as { fits: number[] }).fits.length = 0 })
  await page.getByRole('button', { name: 'Settings' }).click()
  await expect.poll(() => page.evaluate(() => (window as unknown as { fits: number[] }).fits.length)).toBeGreaterThan(0)
  const fits = await page.evaluate(() => (window as unknown as { fits: number[] }).fits)
  expect(Math.min(...fits), `${fits}`).toBeGreaterThanOrEqual(760)
})
