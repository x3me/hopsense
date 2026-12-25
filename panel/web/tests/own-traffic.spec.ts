import { test, expect, type Page } from '@playwright/test'

// This computer's own traffic (design/own-traffic.md): one
// line under This machine, only while it is busy, a figure beside an arrow
// icon for each busy direction, a meter of the line's share, "most of your
// line" at most of it, and the exact figures behind the (i), which opens
// them on a click (2026-10-08). Nothing at all while it is quiet.
const view = {
  history_range: '30m', history_label: 'last 30 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.51', at: 1000, age_s: 1, tz_offset_s: 0, enrolled: true,
  index: 62, band: 'fair', headline: 'Slow because this computer is using most of your line', round_trip_ms: 48, state: 'ok',
  paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.1.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'Wi-Fi', ms: 31, loss: 0, band: 'warn', down: false },
    { label: 'Past router', ms: 17, loss: 0, band: 'ok', down: false },
  ],
  pillars: [], chart: [], chart_from: 0, chart_to: 1800, chart_live: true, chart_legend: ['local', 'past router', ''], now_latency: null,
  events: [], dashboard_url: null, notes: [],
}

const TIP = 'This computer, last 12 s: 164.4 Mbps down (82%) · 0.8 Mbps up (2%)\nSpeed check 12 min ago: 200 Mbps down · 40 Mbps up'

async function open(page: Page, own: unknown) {
  await page.addInitScript((v) => {
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => null } })
  }, { ...view, own })
  await page.goto('/')
  await expect(page.getByText(view.headline)).toBeVisible()
}

test('quiet, the path says nothing about this computer', async ({ page }) => {
  await open(page, null)
  await expect(page.locator('[data-own-traffic]')).toHaveCount(0)
})

test('an older view without the field draws no line', async ({ page }) => {
  await open(page, undefined)
  await expect(page.locator('[data-own-traffic]')).toHaveCount(0)
})

for (const scheme of ['dark', 'light'] as const) {
  test(`using most of the line: the figure beside its arrow, the meter, the words, the figures behind the (i) (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await open(page, { down: '164 Mbps', up: null, most: 'most of your line', tip: TIP, share: 0.82 })
    const line = page.locator('.route [data-own-traffic="most"]')
    await expect(line).toBeVisible()
    await expect(line).toContainText('164 Mbps')
    await expect(line.locator('.most')).toHaveText('most of your line')
    // The arrow is an icon, never a character.
    await expect(line.locator('[data-own-dir="down"] svg')).toHaveCount(1)
    await expect(line.locator('[data-own-dir="up"]')).toHaveCount(0)
    await expect(line).not.toContainText(/[←-⇿]/)
    // The meter shows the share: 82 % of its track.
    const meter = line.locator('[data-own-meter]')
    await expect(meter).toHaveAttribute('aria-valuenow', '82')
    await expect.poll(async () => {
      const track = await meter.boundingBox()
      const fill = await meter.locator('.fill').boundingBox()
      return Math.round((fill!.width / track!.width) * 100)
    }).toBe(82)
    // Visible, not muted (2026-10-08): the figures in the stop names' ink.
    const own = await line.evaluate((e) => getComputedStyle(e).color)
    const name = await page.locator('.route .stop .nm').first().evaluate((e) => getComputedStyle(e).color)
    expect(own).toBe(name)
    // The exact figures: on hover, and behind the (i), which opens and
    // closes them on a click.
    await expect(line).toHaveAttribute('title', TIP)
    const info = line.locator('[data-own-info]')
    await expect(info).toHaveAttribute('aria-expanded', 'false')
    await expect(page.locator('[data-own-tip]')).toHaveCount(0)
    await info.click()
    await expect(info).toHaveAttribute('aria-expanded', 'true')
    const tip = page.locator('[data-own-tip]')
    await expect(tip).toBeVisible()
    await expect(tip).toContainText('This computer, last 12 s: 164.4 Mbps down (82%)')
    await expect(tip).toContainText('Speed check 12 min ago: 200 Mbps down')
    await page.screenshot({ path: `test-results/own-traffic-${scheme}.png` })
    await info.click()
    await expect(page.locator('[data-own-tip]')).toHaveCount(0)
    // Under This machine: below the chain, starting at its left edge.
    const chain = await page.locator('.route .chain').boundingBox()
    const box = await line.boundingBox()
    expect(box!.y).toBeGreaterThanOrEqual(chain!.y + chain!.height - 1)
    expect(Math.abs(box!.x - chain!.x)).toBeLessThan(2)
  })
}

test('most of the line is amber, some of it blue', async ({ page }) => {
  const fill = async (own: unknown) => {
    await open(page, own)
    return page.locator('[data-own-meter] .fill').evaluate((e) => getComputedStyle(e).backgroundColor)
  }
  const most = await fill({ down: '164 Mbps', up: null, most: 'most of your line', tip: TIP, share: 0.82 })
  const some = await fill({ down: '42 Mbps', up: null, most: null, tip: TIP, share: 0.21 })
  expect(most).not.toBe(some)
})

test('without a line to compare with, no meter', async ({ page }) => {
  await open(page, { down: '7.5 Mbps', up: null, most: null, tip: 'This computer, last 12 s: 7.5 Mbps down · 0.2 Mbps up\nNo recent speed check to compare with' })
  await expect(page.locator('.route [data-own-traffic="busy"]')).toBeVisible()
  await expect(page.locator('[data-own-meter]')).toHaveCount(0)
})

test('some of the line, both ways: two figures and no "most"', async ({ page }) => {
  await open(page, { down: '42 Mbps', up: '9.1 Mbps', most: null, tip: 'This computer, last 12 s: 41.6 Mbps down (21%) · 9.1 Mbps up (23%)\nSpeed check 3 min ago: 200 Mbps down · 40 Mbps up' })
  const line = page.locator('.route [data-own-traffic="busy"]')
  await expect(line).toBeVisible()
  await expect(line.locator('[data-own-dir="down"]')).toHaveText('42 Mbps')
  await expect(line.locator('[data-own-dir="up"]')).toHaveText('9.1 Mbps')
  await expect(line.locator('[data-own-dir] svg')).toHaveCount(2)
  await expect(line).not.toContainText('most')
})
