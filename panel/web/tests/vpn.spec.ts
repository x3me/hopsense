import { test, expect } from '@playwright/test'

// Drawing B (design/vpn.md): this machine -> router -> VPN ->
// internet, LOCAL / TUNNEL / EXIT, the exit hop dotted with no figure, and
// the band line saying the figures are the tunnel's. In both appearances.
const view = {
  history_range: '1h', history_label: 'last hour', bucket_seconds: 120, update_required: false,
  brand: 'HopSense', agent_version: '0.1.15', at: 1000, age_s: 1, tz_offset_s: 19800,
  index: 71, band: 'okay', headline: 'Past router is slow · via VPN', round_trip_ms: 212, state: 'ok',
  paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'en0 · Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.10.1', known: true },
    { kind: 'vpn', name: 'VPN', detail: 'ppp0 · NL', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'LOCAL', ms: 4.4, loss: 0, band: 'ok', down: false },
    { label: 'TUNNEL', ms: 207, loss: 0, band: 'vpn', down: false },
    { label: 'EXIT', ms: null, loss: null, band: 'exit', down: false },
  ],
  pillars: [], chart: [], chart_from: 0, chart_to: 3600, chart_live: false, chart_legend: ['local', '', 'tunnel'], now_latency: null, events: [], dashboard_url: null,
  notes: [],
}

for (const scheme of ['dark', 'light'] as const) {
  test(`a VPN is drawn as its own stop with a dotted exit (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await page.addInitScript((v) => {
      Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => {} } })
    }, view)
    await page.goto('/')
    await expect(page.getByText('Past router is slow · via VPN')).toBeVisible()
    const stops = page.locator('.route .stop .nm')
    await expect(stops).toHaveText(['This machine', 'Router', 'VPN', 'Internet'])
    await expect(page.locator('.route .stop .sub').nth(2)).toHaveText('ppp0 · NL')
    await expect(page.locator('.route .hop .lg')).toHaveText(['LOCAL', 'TUNNEL', 'EXIT'])
    const exit = page.locator('.route .hop').nth(2)
    await expect(exit.locator('.ms')).toHaveCount(0)
    await expect(exit.locator('[data-route-dotted="exit"]')).toHaveCount(1)
    await expect(page.locator('.route .stop.vpn .nm')).toHaveText('VPN')
    await expect(page.locator('.route .hop .lg.vpn')).toHaveText('TUNNEL')
    await expect(page.locator('.route .hop').nth(1).locator('.ms')).toHaveText('207 ms')
    await expect(page.locator('body')).not.toContainText(/\bisp\b/i)
    await expect(page.locator('.legend')).toContainText('tunnel')
    const tunnel = await page.locator('.route .hop').nth(1).locator('.ms').evaluate((e) => getComputedStyle(e).color)
    const ok = await page.locator('.route .hop').nth(0).locator('.ms').evaluate((e) => getComputedStyle(e).color)
    expect(tunnel).not.toBe(ok)
    await page.screenshot({ path: `test-results/vpn-route-${scheme}.png` })
  })
}
