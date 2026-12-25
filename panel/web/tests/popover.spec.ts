import { test, expect, type Page } from '@playwright/test'

// The details window as a macOS popover (2026-09-15): on macOS the page
// paints no ground (the window has the system's popover material behind a
// transparent webview), in San Francisco with Apple's colours; elsewhere a
// solid window. The layout is the same everywhere: a header row with the
// provider and freshness, the score as a ring, the path side by side with
// each leg's last three minutes, and the actions as menu rows ending with
// "Report a problem", behind ⋯ since 2026-09-25.

const NOW = 20_000
const chart = Array.from({ length: 360 }, (_, i) => ({ t: NOW - 1800 + i * 5, local: 2.1, total: 10 + (i % 9), wan: 7.9 + (i % 9), loss: i === 200 ? 0.02 : 0 }))
const view = (platform: string) => ({
  platform, history_range: '30m', history_label: 'last 30 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.19', at: NOW, age_s: 1, tz_offset_s: 19800, provider: 'Example ISP', enrolled: true, network: 'On Wi-Fi', enrolment: 'Enrolled with Example ISP',
  index: 94, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 12.4, state: 'ok', paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'wlan0 · Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.10.1', known: true },
    { kind: 'internet', name: 'Internet', detail: 'Airtel · AS24560', known: true },
  ],
  hops: [
    { label: 'Wi-Fi', ms: 2.1, loss: 0, band: 'ok', down: false, series: 'local' },
    { label: 'Past router', ms: 9.7, loss: 0, band: 'ok', down: false, series: 'wan' },
  ],
  pillars: [
    { name: 'Responsiveness', value: 94, band: 'ok', absent: null },
    { name: 'Reliability', value: 100, band: 'ok', absent: null },
    { name: 'Speed', value: 88, band: 'ok', absent: null },
  ],
  chart, spark: chart.slice(-36),
  chart_from: NOW - 1800, chart_to: NOW, chart_live: true, chart_legend: ['local', 'past router', ''],
  now_latency: { p50: 11.8, p95: 16.2, jitter: 2.4 },
  events: [{ ts: NOW - 700, kind: 'band-change', severity: 'ok', leg: 'local', text: 'Moved to 2.4 GHz from 5 GHz' }],
  dashboard_url: 'https://sink.example/d/x', notes: [],
})

async function open(page: Page, platform: string) {
  await page.addInitScript((v) => {
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => null } })
  }, view(platform))
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
}

const style = (page: Page, selector: string, prop: string) =>
  page.locator(selector).first().evaluate((e, p) => getComputedStyle(e).getPropertyValue(p), prop)

test('the layout: who and how fresh, the score as a ring, each leg its line and figure, actions as rows', async ({ page }) => {
  await open(page, 'linux')
  await expect(page.locator('.who .brandline')).toHaveText('HopSense')
  await expect(page.locator('.foot')).toHaveText('Enrolled with Example ISP')
  await expect(page.locator('.who .where')).toHaveText('On Wi-Fi · measured just now')
  await expect(page.locator('.gauge circle')).toHaveCount(2)
  await expect(page.locator('.route .hop [data-testid="spark"]')).toHaveCount(2)
  await expect(page.locator('.route .hop .ms')).toHaveText(['2.1 ms', '9.7 ms'])
  await expect(page.locator('.route .bar')).toHaveCount(0)
  // The actions behind ⋯ beside Settings (2026-09-25), as menu rows.
  await expect(page.locator('.actions')).toHaveCount(0)
  await page.getByRole('button', { name: 'More' }).click()
  await expect(page.locator('.more-menu button')).toHaveText(['Run a speed check', 'Open dashboard', 'Download a report', 'Report a problem'])
})

test('a leg nobody is measuring now is dotted and keeps its figure, a dash where there is none', async ({ page }) => {
  const v = view('linux')
  v.hops = [{ label: 'LOCAL', ms: 4.4, loss: 0, band: 'ok', down: false, series: null }, { label: 'TUNNEL', ms: null as unknown as number, loss: 0, band: 'none', down: false, series: null }]
  v.spark = []
  await page.addInitScript((x) => {
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => x, fit_height: () => null, dismiss: () => null } })
  }, v)
  await page.goto('/')
  await expect(page.locator('.route .hop [data-route-dotted="none"]')).toHaveCount(2)
  await expect(page.locator('.route .hop [data-testid="spark"]')).toHaveCount(0)
  await expect(page.locator('.route .hop .ms')).toHaveText(['4.4 ms', '—'])
})

for (const scheme of ['dark', 'light'] as const) {
  test(`on macOS the page paints no ground and speaks San Francisco (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await open(page, 'macos')
    await expect(page.locator('html')).toHaveAttribute('data-platform', 'macos')
    expect(await style(page, 'body', 'background-color')).toBe('rgba(0, 0, 0, 0)')
    expect(await style(page, '.panel', 'background-color')).toBe('rgba(0, 0, 0, 0)')
    expect(await style(page, '.panel', 'border-top-left-radius')).toBe('12px')
    expect(await style(page, 'body', 'font-family')).toContain('-apple-system')
    // Captions in sentence case, not the terminal look's capitals.
    expect(await style(page, '.pillar .k', 'text-transform')).toBe('none')
    if (process.env.POPOVER_SHOT) {
      // A wallpaper under the transparent page stands in for the material.
      await page.addStyleTag({ content: `html { background: ${scheme === 'dark' ? 'radial-gradient(circle at 20% 10%, #3b2a6b, transparent 60%), radial-gradient(circle at 90% 60%, #0f5f74, transparent 60%), #1c1c24' : 'radial-gradient(circle at 20% 10%, #c5dbff, transparent 60%), radial-gradient(circle at 90% 60%, #ffe0c2, transparent 60%), #eceef3'} !important }` })
      await page.screenshot({ path: `${process.env.POPOVER_SHOT}-${scheme}.png`, fullPage: true })
    }
  })
}

// The ground is transparent on macOS, so whatever is laid over the panel or
// drawn on an accent paints itself (2026-10-25: the ⋯ menu was see-through
// on a Mac and its rows read over the score and the path under it).
const alpha = (rgb: string) => {
  const parts = rgb.match(/[\d.]+/g)?.map(Number) ?? []
  return parts.length === 4 ? parts[3] : parts.length === 3 ? 1 : 0
}

for (const scheme of ['dark', 'light'] as const) {
  test(`on macOS the ⋯ menu, an on switch and Leave's confirm are painted, never the ground (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.addInitScript((v) => {
      Object.assign(window, {
        __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => null, leave_intent: () => false, connect_intent: () => false },
      })
    }, { ...view('macos'), notices: { outages: true, wifi: false, quality: true } })
    await page.goto('/')
    await expect(page.getByText('Your connection is fine')).toBeVisible()

    await page.getByRole('button', { name: 'More' }).click()
    const menu = page.getByTestId('more-menu')
    await expect(menu).toBeVisible()
    expect(alpha(await menu.evaluate((e) => getComputedStyle(e).backgroundColor))).toBeGreaterThanOrEqual(0.95)
    await page.keyboard.press('Escape')
    await expect(menu).toHaveCount(0)

    await page.getByRole('button', { name: 'Settings' }).click()
    const on = page.locator('.settings-switch input:checked').first()
    await expect(on).toBeVisible()
    expect(alpha(await on.evaluate((e) => getComputedStyle(e, '::after').backgroundColor))).toBe(1)

    await page.getByRole('button', { name: 'Leave this service' }).click()
    const leave = page.getByRole('group', { name: 'Leave Example ISP?' }).getByRole('button', { name: 'Leave', exact: true })
    await leave.hover()
    expect(alpha(await leave.evaluate((e) => getComputedStyle(e).color))).toBe(1)
  })
}

test('elsewhere the window stays solid in its own face', async ({ page }) => {
  await open(page, 'linux')
  expect(await style(page, 'body', 'background-color')).not.toBe('rgba(0, 0, 0, 0)')
  expect(await style(page, 'body', 'font-family')).not.toContain('-apple-system')
})
