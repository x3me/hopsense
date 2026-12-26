import { test, expect, type Page } from '@playwright/test'

// The header (2026-10-08): the second line says where this computer is
// connected, in the sink's words while it vouches for this network and the
// agent's own otherwise; what it is enrolled with sits quietly beside the
// brand. The provider's bare name used to lead the second line, and a
// laptop on a phone hotspot read it as the network it was on.
const view = {
  history_range: '30m', history_label: 'last 30 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.59', at: 1000, age_s: 1, tz_offset_s: 0, enrolled: true, provider: 'Example ISP',
  index: 100, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 6.6, state: 'ok',
  paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'wlan0 · Wi-Fi', known: true },
    { kind: 'phone', name: 'Phone hotspot', detail: '', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'Wi-Fi', ms: 1.4, loss: 0, band: 'ok', down: false },
    { label: 'Past phone', ms: 30, loss: 0, band: 'ok', down: false },
  ],
  pillars: [], chart: [], chart_from: 0, chart_to: 1800, chart_live: true, chart_legend: ['local', 'past router', ''], now_latency: null,
  events: [], dashboard_url: null, notes: [],
}

async function open(page: Page, extra: Record<string, unknown>) {
  await page.addInitScript((v) => {
    Object.assign(window, { __HOPSENSE_PREVIEW__: { panel_view: () => v, fit_height: () => null, dismiss: () => null } })
  }, { ...view, ...extra })
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
}

for (const scheme of ['dark', 'light'] as const) {
  test(`on a hotspot: the line says the hotspot and its carrier, the enrolment sits beside the brand (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await open(page, { network: 'On a phone hotspot · Airtel mobile', network_kind: 'tether', enrolment: 'Enrolled with Example ISP' })
    await expect(page.locator('[data-network]')).toHaveText('On a phone hotspot · Airtel mobile · measured just now')
    await expect(page.locator('[data-network]')).not.toContainText('Example ISP')
    // The enrolment is the panel's last row, not beside the brand.
    await expect(page.locator('.foot [data-enrolment]')).toHaveText('Enrolled with Example ISP')
    await expect(page.locator('.brandline [data-enrolment]')).toHaveCount(0)
    // The kind of link as an icon, the path's own phone for a hotspot.
    await expect(page.locator('[data-network] svg[data-link-icon="tether"]')).toHaveCount(1)
    // Where it is connected is what the panel is opened for: larger, bolder
    // and in a stronger ink than the enrolment, which recedes (2026-10-08).
    const style = (sel: string) =>
      page.locator(sel).evaluate((e) => {
        const c = getComputedStyle(e)
        return { size: parseFloat(c.fontSize), weight: Number(c.fontWeight), color: c.color }
      })
    const name = await style('[data-network-name]')
    const enrolment = await style('[data-enrolment]')
    expect(name.size).toBeGreaterThan(enrolment.size)
    expect(name.weight).toBeGreaterThan(enrolment.weight)
    expect(name.color).not.toBe(enrolment.color)
    await page.locator('header').screenshot({ path: `test-results/header-${scheme}.png` })
    await page.locator('.foot').screenshot({ path: `test-results/foot-${scheme}.png` })
  })
}

test('not enrolled, on Wi-Fi', async ({ page }) => {
  await open(page, { enrolled: false, provider: null, network: 'On Wi-Fi', network_kind: 'wifi', enrolment: 'Not enrolled' })
  await expect(page.locator('[data-network]')).toHaveText('On Wi-Fi · measured just now')
  await expect(page.locator('[data-network] svg[data-link-icon="wifi"]')).toHaveCount(1)
  await expect(page.locator('[data-enrolment]')).toHaveText('Not enrolled')
})

test('a stale snapshot says so after where it was', async ({ page }) => {
  await open(page, { stale: true, network: 'On Wi-Fi', enrolment: 'Your home' })
  await expect(page.locator('[data-network]')).toHaveText('On Wi-Fi · not updating')
  await expect(page.locator('[data-enrolment]')).toHaveText('Your home')
})

test('a link the agent cannot name says only how fresh the figures are', async ({ page }) => {
  await open(page, { network: null, network_kind: null, enrolment: 'Enrolled with Example ISP' })
  await expect(page.locator('[data-network]')).toHaveText('measured just now')
  await expect(page.locator('[data-network] svg')).toHaveCount(0)
})

test('a view from before the fields keeps the line it had', async ({ page }) => {
  await open(page, {})
  await expect(page.locator('[data-network]')).toHaveText('Example ISP · measured just now')
  await expect(page.locator('[data-enrolment]')).toHaveCount(0)
})

test('a long enrolment is cut in the last row, with no sideways scroll', async ({ page }) => {
  await open(page, { network: 'On Wi-Fi', enrolment: 'Enrolled with ' + 'A very long provider name '.repeat(4) })
  await expect(page.getByRole('button', { name: 'Settings' })).toBeVisible()
  const foot = await page.locator('.foot').boundingBox()
  const row = await page.locator('.foot [data-enrolment]').boundingBox()
  expect(row!.x + row!.width).toBeGreaterThan(0)
  expect(foot!.x + foot!.width).toBeLessThanOrEqual((await page.evaluate(() => window.innerWidth)) + 1)
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true)
})

// The Wi-Fi's names (2026-12-25, design/wifi-names.md): the network's and
// the access point's in the line, where they come from behind its (i), and
// a name too long for the line cut there rather than pushing the panel wide.
test('on Wi-Fi the line names the network and the access point, the (i) says where from', async ({ page }) => {
  const tip = ['Name an access point with a line “bssid,ap_name” in /home/a/.local/state/hopsense/access-points.csv.', 'Names stay on this computer.']
  await open(page, { network: 'On Wi-Fi · Home-5G · Upstairs hallway', network_kind: 'wifi', network_tip: tip, enrolment: 'Not enrolled' })
  await expect(page.locator('[data-network-name]')).toHaveText('On Wi-Fi · Home-5G · Upstairs hallway')
  await expect(page.locator('[data-network-tip]')).toHaveCount(0)
  // A press on the (i) opens the tip and never starts a drag of the window.
  await page.locator('[data-network-info]').click()
  await expect(page.locator('[data-network-tip]')).toHaveText(tip.join(''))
  await expect(page.locator('[data-network-info]')).toHaveAttribute('aria-expanded', 'true')
  await page.locator('[data-network-info]').click()
  await expect(page.locator('[data-network-tip]')).toHaveCount(0)
  await page.locator('header').screenshot({ path: 'test-results/header-wifi-names.png' })
})

test('a name too long for the line is cut, the (i) and the freshness kept', async ({ page }) => {
  await open(page, { network: 'On Wi-Fi · ' + 'W'.repeat(32) + ' · ' + 'A'.repeat(64), network_kind: 'wifi', network_tip: ['Names stay on this computer.'], enrolment: 'Not enrolled' })
  await expect(page.locator('[data-network-info]')).toBeVisible()
  await expect(page.locator('[data-network] .fresh')).toBeVisible()
  const info = await page.locator('[data-network-info]').boundingBox()
  expect(info!.x + info!.width).toBeLessThanOrEqual(await page.evaluate(() => window.innerWidth))
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(true)
})

test('off Wi-Fi there is no (i)', async ({ page }) => {
  await open(page, { network: 'On a wired network', network_kind: 'wired', network_tip: [], enrolment: 'Not enrolled' })
  await expect(page.locator('[data-network-info]')).toHaveCount(0)
})
