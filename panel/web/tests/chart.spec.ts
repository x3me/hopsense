import { test, expect } from '@playwright/test'

// The latency chart (2026-09-15): a stacked bar a point since 2026-09-25,
// local at the bottom and past the router on top, each segment its own
// leg's length; five-second points on the live ranges, packet loss as
// ticks, gaps as no bar, a point through a VPN in the tunnel's colour by its
// own flag, and the scale as text above the drawing, never ink inside it.

const NOW = 20_000
const point = (i: number) => {
  const t = NOW - 300 + i * 5
  if (i >= 20 && i < 25) return { t, local: null, total: null, wan: null, loss: null }
  if (i === 50) return { t, local: 2.1, total: null, wan: null, loss: 1 }
  const total = 9 + (i % 7) + (i === 33 ? 30 : 0)
  return { t, local: 2.1, total, wan: total - 2.1, loss: i === 40 ? 0.02 : 0, ...(i >= 55 ? { vpn: true } : {}) }
}
const chart = Array.from({ length: 60 }, (_, i) => point(i))

const view = (range: '30m' | '1h') => ({
  history_range: range, history_label: range === '30m' ? 'last 30 minutes' : 'last hour', bucket_seconds: range === '30m' ? 5 : 60,
  update_required: false, brand: 'HopSense', agent_version: '0.1.19', at: NOW, age_s: 1, tz_offset_s: 19800,
  index: 91, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 10.7, state: 'ok', paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'wlo1 · Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.10.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'Wi-Fi', ms: 2.2, loss: 0, band: 'ok', down: false },
    { label: 'Past router', ms: 5.2, loss: 0, band: 'ok', down: false },
  ],
  pillars: [], events: [], dashboard_url: null, notes: [],
  chart, chart_from: NOW - 300, chart_to: NOW, chart_live: range === '30m',
  chart_legend: ['local', 'past router', 'tunnel'],
  now_latency: range === '30m' ? { p50: 9.2, p95: 15, jitter: 2.4 } : null,
})

async function open(page: import('@playwright/test').Page, range: '30m' | '1h') {
  await page.addInitScript((v) => {
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => {} } })
  }, view(range))
  await page.goto('/')
  await expect(page.locator('.chart svg')).toBeVisible()
}

for (const scheme of ['dark', 'light'] as const) {
  test(`the chart draws bars, gaps, loss, down and the tunnel, with its scale above it (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await open(page, '30m')
    const svg = page.locator('.chart svg')
    await expect(page.locator('.chart .cap')).toHaveText('Latency · last 30 minutes')
    // The 44 ms spike, times 1.08, is the top of the scale.
    await expect(page.locator('[data-chart-scale]')).toHaveText('48 ms')
    await expect(svg.locator('text')).toHaveCount(0)
    const label = await page.locator('[data-chart-scale]').boundingBox()
    const drawing = await svg.boundingBox()
    expect(label && drawing && label.y + label.height <= drawing.y + 0.5).toBe(true)
    // A bar for every point but the five-point gap; the point nothing past
    // the router answered is local alone.
    await expect(svg.locator('[data-chart-bar]')).toHaveCount(55)
    await expect(svg.locator('[data-chart-seg="past"]')).toHaveCount(49)
    await expect(svg.locator('[data-chart-seg="tunnel"]')).toHaveCount(5)
    await expect(svg.locator('[data-chart-seg="local"]')).toHaveCount(55)
    await expect(svg.locator('[data-chart-loss]')).toHaveCount(1)
    await expect(svg.locator('[data-chart-down]')).toHaveCount(1)
    await expect(page.locator('[data-chart-now]')).toHaveText('now p50 9.2 ms · p95 15.0 ms · jitter 2.4 ms')
    await expect(page.locator('.chart .legend')).toContainText('past router')
    await expect(page.locator('.chart .legend')).toContainText('tunnel')
    await expect(page.locator('.chart .legend')).toContainText('packet loss')
    await expect(page.locator('.legend')).toHaveAttribute('title', /^A point every 5 seconds/)
    if (process.env.CHART_SHOT) await page.locator('.chart').first().screenshot({ path: `${process.env.CHART_SHOT}-${scheme}.png` })
  })
}

test('hovering names the point: its time, both legs, and its loss', async ({ page }) => {
  await open(page, '30m')
  const box = (await page.locator('.chart svg').boundingBox())!
  const at = (i: number) => box.x + ((i * 5 + 2.5) / 300) * box.width
  await page.mouse.move(at(40), box.y + box.height / 2)
  const readout = page.locator('[data-chart-readout]')
  // 19,900 s plus the device's +05:30 offset: 11:01:40 on its clock.
  await expect(readout).toHaveText('11:01:40 · past router 11.9 ms · local 2.1 ms · loss 2%')
  await page.mouse.move(at(22), box.y + box.height / 2)
  await expect(readout).toHaveText('11:00:10 · no measurement')
  await page.mouse.move(at(50), box.y + box.height / 2)
  await expect(readout).toContainText('past router nothing answered')
  await page.mouse.move(at(57), box.y + box.height / 2)
  await expect(readout).toContainText('tunnel ')
  await page.mouse.move(box.x + box.width + 40, box.y - 40)
  await expect(readout).toHaveCount(0)
})

test('minute history says so and carries no "now" figures in its heading', async ({ page }) => {
  await open(page, '1h')
  await expect(page.locator('.chart .cap')).toHaveText('Latency · last hour')
  await expect(page.locator('[data-chart-now]')).toHaveCount(0)
  await expect(page.locator('.legend')).toHaveAttribute('title', /^A point per recorded minute/)
})

// A fresh install (2026-09-19): nobody has chosen a range, and the half hour
// holds under five minutes of measurement, so the window opens on the five
// minutes that move rather than an empty chart with a sliver at its edge.
// A choice already made is kept whatever the chart holds.
test('with no range chosen and little measured, the window opens on five minutes', async ({ page }) => {
  const thin = view('30m')
  thin.chart = thin.chart.slice(-20) // 20 buckets of 5 s: 100 s measured
  await page.addInitScript((v) => {
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => {} } })
  }, thin)
  await page.goto('/')
  await expect(page.getByRole('button', { name: '5 min' })).toHaveAttribute('aria-pressed', 'true')
  expect(await page.evaluate(() => localStorage.getItem('hopsense.panel.history-range'))).toBeNull()
})

test('a range the person chose is kept even when little was measured', async ({ page }) => {
  const thin = view('30m')
  thin.chart = thin.chart.slice(-20)
  await page.addInitScript((v) => {
    localStorage.setItem('hopsense.panel.history-range', '30m')
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => {} } })
  }, thin)
  await page.goto('/')
  await expect(page.getByRole('button', { name: '30 min' })).toHaveAttribute('aria-pressed', 'true')
})

// 2026-09-25: the chart drew the local leg and the leg past the router
// as if they moved together when they did not. The blue was the whole round
// trip from zero; a local spike lifted it with the grey. Now the local
// segment is the tall one and the segment past the router stays its own
// 28.7 ms.
test('a local spike is a tall grey segment under a short blue one, not both legs rising', async ({ page }) => {
  const spike = Array.from({ length: 60 }, (_, i) => {
    const t = NOW - 300 + i * 5
    const local = i === 40 ? 152 : 3
    const wan = i === 40 ? 28.7 : 6
    return { t, local, total: local + wan, wan, loss: 0 }
  })
  await page.addInitScript((v) => {
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => null } })
  }, { ...view('30m'), chart: spike })
  await page.goto('/')
  const bar = page.locator('.chart svg [data-chart-bar]').nth(40)
  const local = await bar.locator('[data-chart-seg="local"]').boundingBox()
  const past = await bar.locator('[data-chart-seg="past"]').boundingBox()
  const quiet = await page.locator('.chart svg [data-chart-bar]').nth(10).locator('[data-chart-seg="past"]').boundingBox()
  if (!local || !past || !quiet) throw new Error('not laid out')
  // The local segment is about five times the one past the router, as the
  // figures are, and sits under it.
  expect(local.height / past.height).toBeGreaterThan(4)
  expect(past.y + past.height).toBeLessThanOrEqual(local.y + 0.5)
  // The newest bar grows in while the chart is live.
  await expect(page.locator('.chart svg [data-chart-bar]').last()).toHaveClass(/bar-new/)
  expect(quiet.height).toBeLessThan(past.height)
})

// On a Mac the panel's greys are translucent, and the local bars took one:
// the grid showed through them (2026-09-25). A bar is solid on every theme,
// so the grid behind it stays behind it.
for (const scheme of ['dark', 'light'] as const) {
  test(`the bars are solid on macOS, so the grid stays behind them (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.addInitScript((v) => {
      Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => {} } })
    }, { ...view('30m'), platform: 'macos' })
    await page.goto('/')
    await expect(page.locator('html')).toHaveAttribute('data-platform', 'macos')
    for (const seg of ['local', 'past']) {
      const fill = await page.locator(`[data-chart-seg="${seg}"]`).first().evaluate((el) => getComputedStyle(el).fill)
      expect(fill, `${seg}: ${fill}`).toMatch(/^rgb\(/)
    }
    // Grid first, bars after: SVG paints in document order.
    const order = await page.locator('.chart svg').evaluate((svg) => {
      const kids = [...svg.children]
      const lastGrid = kids.map((k) => k.tagName).lastIndexOf('line', kids.findIndex((k) => k.hasAttribute('data-chart-bar')))
      return { lastGrid, firstBar: kids.findIndex((k) => k.hasAttribute('data-chart-bar')) }
    })
    expect(order.lastGrid).toBeGreaterThanOrEqual(0)
    expect(order.lastGrid).toBeLessThan(order.firstBar)
  })
}

// The week (2026-12-25): a bar an hour from the hours the agent keeps, its
// readout naming the day, a loss tick only from the Wi-Fi leg's amber
// (0.5 %) since nearly every hour loses a probe somewhere, and the events a
// line a day with the day where the time was.
test('the week draws an hour a bar, names the day, and lists a line a day', async ({ page }) => {
  const WEEK = 7 * 86_400
  const hours = Array.from({ length: 168 }, (_, i) => {
    const t = NOW - WEEK + i * 3600
    if (i >= 30 && i < 40) return null // asleep: no hour, a gap
    return { t, local: 3, total: 18, wan: 15, loss: i === 100 ? 0.012 : 0.0004 }
  }).filter((p) => p !== null)
  const week = {
    ...view('1h'),
    history_range: '7d', history_label: 'last 7 days', bucket_seconds: 3600,
    chart: hours, chart_from: NOW - WEEK, chart_to: NOW, chart_live: false,
    events: [
      { ts: NOW - 600, kind: 'disruption', severity: 'warn', leg: 'wan', text: 'The internet went quiet 5 s', day_events: 1 },
      { ts: NOW - 86_400, kind: 'outage', severity: 'major', leg: 'local', text: 'The router was unreachable 2 min · 13 more', day_events: 14 },
      { ts: NOW - 3 * 86_400, kind: 'rate-drop', severity: 'info', leg: '', text: 'Tx rate dropped to 258 Mbps', day_events: 1 },
    ],
  }
  await page.addInitScript((v) => {
    localStorage.setItem('hopsense.panel.history-range', '7d')
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => {} } })
  }, week)
  await page.goto('/')
  await expect(page.getByRole('button', { name: '7 days' })).toHaveAttribute('aria-pressed', 'true')
  await expect(page.locator('.chart .cap')).toHaveText('Latency · last 7 days')
  const svg = page.locator('.chart svg')
  await expect(svg.locator('[data-chart-bar]')).toHaveCount(158)
  await expect(svg.locator('[data-chart-loss]')).toHaveCount(1)
  await expect(page.locator('.legend')).toHaveAttribute('title', /^A point per hour/)
  const box = (await svg.boundingBox())!
  await page.mouse.move(box.x + ((100 * 3600 + 1800) / WEEK) * box.width, box.y + box.height / 2)
  // 20,000 s - 7 d + 100 h, +05:30: Monday 29 December 1969, 15:03 there.
  await expect(page.locator('[data-chart-readout]')).toHaveText('Mon 29 15:03 · past router 15.0 ms · local 3.0 ms · loss 1%')
  const rows = page.locator('.events [data-event-day]')
  await expect(rows).toHaveCount(3)
  await expect(rows.nth(0).locator('.t')).toHaveText('Today')
  await expect(rows.nth(1).locator('.t')).toHaveText('Yesterday')
  await expect(rows.nth(1)).toContainText('The router was unreachable 2 min · 13 more')
  await expect(rows.nth(2).locator('.t')).toHaveText('Mon 29')
  // Five ranges on one row.
  const first = await page.getByRole('button', { name: '5 min' }).boundingBox()
  const last = await page.getByRole('button', { name: '7 days' }).boundingBox()
  expect(first && last && Math.abs(first.y - last.y) < 1).toBe(true)
  // The day fits its column: the sentence starts after it.
  const t = await rows.nth(1).locator('.t').evaluate((el) => el.scrollWidth <= el.clientWidth)
  expect(t).toBe(true)
  if (process.env.CHART_SHOT) await page.locator('.panel').first().screenshot({ path: `${process.env.CHART_SHOT}-week.png` })
})
