import { test, expect, type Page } from '@playwright/test'

// The panel moves by its header (2026-09-14): the score, the round trip and the
// headline. A press there asks for `start_drag`; a press on a button, the
// range control or anything else in the window does not, because a drag
// that starts on a control swallows the click.
const view = {
  history_range: '1h', history_label: 'last hour', bucket_seconds: 120, update_required: false,
  brand: 'HopSense', agent_version: '0.1.15', at: 1000, age_s: 1, tz_offset_s: 0,
  index: 94, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 23, state: 'ok',
  paused: false, stale: false,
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

async function open(page: Page) {
  await page.addInitScript((v) => {
    const calls: string[] = []
    Object.assign(window, {
      dragCalls: calls,
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        fit_height: () => null,
        dismiss: () => { calls.push('dismiss'); return null },
        start_drag: () => { calls.push('start_drag'); return null },
        request_check: () => Date.now() / 1000,
        open_dashboard: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
}

const drags = (page: Page) =>
  page.evaluate(() => (window as unknown as { dragCalls: string[] }).dragCalls.filter((c) => c === 'start_drag').length)
const dismissals = (page: Page) =>
  page.evaluate(() => (window as unknown as { dragCalls: string[] }).dragCalls.filter((c) => c === 'dismiss').length)

test('the header carries the drag region and the controls do not', async ({ page }) => {
  await open(page)
  const header = page.locator('[data-drag-region]')
  await expect(header).toHaveCount(1)
  await expect(header).toContainText('94')
  await expect(header).toContainText('Your connection is fine')
  // Nothing clickable lives inside it but the close button (which never
  // starts a drag, see below), and no other control is a drag region.
  await expect(header.locator('button:not([data-close]):not([data-settings]):not([data-more]), a, input, select, textarea')).toHaveCount(0)
  await expect(header.locator('button[data-close]')).toHaveCount(1)
  await expect(header.locator('button[data-settings]')).toHaveCount(1)
  await expect(header.locator('button[data-more]')).toHaveCount(1)
  // The ⋯ menu's rows lay over the panel, outside the drag region.
  await page.getByRole('button', { name: 'More' }).click()
  for (const name of ['1 hour', 'Report a problem', 'Download a report', 'Run a speed check', 'Open dashboard']) {
    const control = page.getByRole(name === '1 hour' ? 'button' : 'menuitem', { name })
    await expect(control).toBeVisible()
    expect(await control.evaluate((el) => el.closest('[data-drag-region]') === null)).toBe(true)
  }
})

test('a press on the header starts a drag and a press on a control does not', async ({ page }) => {
  await open(page)
  // The score, the round trip and the headline: each part of the header.
  for (const target of [page.locator('.head .idx'), page.locator('.head .trip'), page.locator('.headline')]) {
    const before = await drags(page)
    const box = await target.boundingBox()
    if (box === null) throw new Error('not laid out')
    await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2)
    await page.mouse.down()
    await page.mouse.up()
    expect(await drags(page)).toBe(before + 1)
  }
  const pressed = await drags(page)
  // The range control, the actions and the body of the window.
  await page.getByRole('button', { name: '1 hour' }).click()
  await page.getByRole('button', { name: 'More' }).click()
  await page.getByRole('menuitem', { name: 'Open dashboard' }).click()
  await page.getByRole('button', { name: 'More' }).click()
  await page.getByRole('menuitem', { name: 'Run a speed check' }).click()
  await page.locator('.route').click()
  expect(await drags(page)).toBe(pressed)
  // The clicks still did what they do.
  await expect(page.getByTestId('check-status')).toContainText('Starting a check…')
  // A secondary button on the header is not a drag either.
  await page.locator('.headline').click({ button: 'right' })
  expect(await drags(page)).toBe(pressed)
})

// A panel dragged away from the tray still has a visible way out
// (2026-09-14): the close button in the header's corner closes it, and a
// press on it never starts a drag.
for (const scheme of ['dark', 'light'] as const) {
  test(`the close button closes the panel and moves nothing, ${scheme}`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await open(page)
    const close = page.getByRole('button', { name: 'Close' })
    await expect(close).toBeVisible()
    await expect(close).toHaveAttribute('title', 'Close (Esc)')
    // It sits in the corner and does not cover the round-trip figure.
    const box = (await close.boundingBox())!
    const trip = (await page.locator('.head .trip').boundingBox())!
    expect(box.x >= trip.x + trip.width - 1 || box.y + box.height <= trip.y + 1).toBe(true)
    await close.click()
    expect(await dismissals(page)).toBe(1)
    expect(await drags(page)).toBe(0)
  })
}
