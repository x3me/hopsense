import { test, expect, type Page } from '@playwright/test'

// Repeated two-second refreshes must not tear down and recreate
// ResizeObserver while the live view stays mounted, and non-live forms
// (Download, Support) must pause panel_view polling until the user returns to
// the live view (2026-12-13).
const NOW = 1_790_000_000
const points = Array.from({ length: 60 }, (_, i) => ({
  t: NOW - 3600 + i * 60,
  local: 3 + (i % 4),
  total: 9 + (i % 7),
  wan: 6 + (i % 5),
  loss: null,
}))
const baseView = {
  platform: 'linux', history_range: '1h', history_label: 'last hour', bucket_seconds: 60, update_required: false,
  brand: 'HopSense', agent_version: '0.1.92', at: NOW, age_s: 1, tz_offset_s: 0, enrolled: true,
  index: 91, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 11, state: 'ok', paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.1.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'Wi-Fi', ms: 3.2, loss: 0, band: 'ok', down: false, series: 'local' },
    { label: 'Past router', ms: 6.1, loss: 0, band: 'ok', down: false, series: 'wan' },
  ],
  pillars: [
    { name: 'Responsiveness', value: 96, band: 'ok', absent: null },
    { name: 'Reliability', value: 100, band: 'ok', absent: null },
    { name: 'Speed', value: 88, band: 'ok', absent: null },
  ],
  chart: points, chart_from: NOW - 3600, chart_to: NOW, chart_live: false, chart_legend: ['local', 'past router', ''],
  now_latency: { p50: 9, p95: 14, jitter: 1 }, events: [],
  dashboard_url: 'https://sink.example/d/x', notes: [], spark: points,
}

async function openTracked(page: Page) {
  await page.clock.install()
  await page.addInitScript((v) => {
    const w = window as unknown as {
      __panelViewCalls: number
      __roConstructs: number
      __roDisconnects: number
      __HOPSENSE_PREVIEW__: Record<string, unknown>
    }
    w.__panelViewCalls = 0
    w.__roConstructs = 0
    w.__roDisconnects = 0
    const OrigRO = window.ResizeObserver
    class TrackedRO extends OrigRO {
      constructor(cb: ResizeObserverCallback) {
        super(cb)
        w.__roConstructs += 1
      }
      disconnect() {
        w.__roDisconnects += 1
        super.disconnect()
      }
    }
    window.ResizeObserver = TrackedRO as unknown as typeof ResizeObserver
    w.__HOPSENSE_PREVIEW__ = {
      panel_view: () => {
        w.__panelViewCalls += 1
        return { ...v, age_s: w.__panelViewCalls }
      },
      fit_height: () => null,
      dismiss: () => null,
      support_mode: () => null,
      support_prepare: () => ({ summary: 'ok', detail: 'ok' }),
      download_intent: () => false,
      leave_intent: () => false,
      connect_intent: () => false,
    }
  }, baseView)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
}

test('repeated 2 s refreshes keep the live ResizeObserver attached without tearing it down', async ({ page }) => {
  await openTracked(page)
  const before = await page.evaluate(() => {
    const w = window as unknown as { __panelViewCalls: number; __roConstructs: number; __roDisconnects: number }
    return { calls: w.__panelViewCalls, constructs: w.__roConstructs, disconnects: w.__roDisconnects }
  })
  // Run three 2 s refresh ticks on the installed clock.
  await page.clock.runFor(6_500)
  const after = await page.evaluate(() => {
    const w = window as unknown as { __panelViewCalls: number; __roConstructs: number; __roDisconnects: number }
    return { calls: w.__panelViewCalls, constructs: w.__roConstructs, disconnects: w.__roDisconnects }
  })
  expect(after.calls).toBeGreaterThanOrEqual(before.calls + 3)
  expect(after.constructs).toBe(before.constructs)
  expect(after.disconnects).toBe(before.disconnects)
})

test('opening Download or Support pauses panel_view polling and returning resumes it', async ({ page }) => {
  await openTracked(page)
  const calls = () => page.evaluate(() => (window as unknown as { __panelViewCalls: number }).__panelViewCalls)

  // Open Download a report from the More menu.
  await page.getByRole('button', { name: 'More' }).click()
  await page.getByRole('menuitem', { name: 'Download a report' }).click()
  await expect(page.getByRole('heading', { name: 'Download a report' })).toBeVisible()
  const atDownload = await calls()
  await page.clock.runFor(6_500)
  expect(await calls()).toBe(atDownload)

  // Return to live view: polling resumes immediately.
  await page.getByRole('button', { name: 'Back', exact: true }).click()
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  const afterDownload = await calls()
  expect(afterDownload).toBeGreaterThan(atDownload)

  // Open Report a problem (Support).
  await page.getByRole('button', { name: 'More' }).click()
  await page.getByRole('menuitem', { name: 'Report a problem' }).click()
  await expect(page.getByRole('heading', { name: 'Report a problem' })).toBeVisible()
  const atSupport = await calls()
  await page.clock.runFor(6_500)
  expect(await calls()).toBe(atSupport)

  // Return to live view: polling resumes immediately.
  await page.getByRole('button', { name: 'Back', exact: true }).click()
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  expect(await calls()).toBeGreaterThan(atSupport)
})
