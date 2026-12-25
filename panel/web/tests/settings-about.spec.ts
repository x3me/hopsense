import { test, expect, type Page } from '@playwright/test'

// Settings beyond its switches (2026-10-08): what HopSense keeps on this
// computer, read when Settings opens, and the brand with its version,
// tagline and links to its own site, which open only through the panel's
// `open_site`. These stubs stand in for the Rust side.

const DAY = 86400
const base = {
  history_range: '1h', history_label: 'last hour', bucket_seconds: 120, update_required: false,
  brand: 'HopSense', agent_version: '0.1.59', at: 10 * DAY, age_s: 1, tz_offset_s: 0,
  index: 91, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 21, state: 'ok',
  paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'en0 · Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.10.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'LOCAL', ms: 3.1, loss: 0, band: 'ok', down: false },
    { label: 'INTERNET', ms: 18, loss: 0, band: 'ok', down: false },
  ],
  pillars: [], chart: [], chart_from: 0, chart_to: 3600, chart_live: false, chart_legend: ['local', 'past router', ''], now_latency: null, events: [],
  dashboard_url: null, notes: [], enrolled: true, provider: 'Example ISP', network: 'On Wi-Fi', enrolment: 'Enrolled with Example ISP',
  notices: { outages: true, wifi: true, quality: true },
}

const about = {
  tagline: 'Is it the Wi-Fi or the ISP?',
  site: 'brand.example',
  footprint: { history_bytes: 41_200_000, history_from: 3 * DAY, checks_week: 34, check_bytes_week: 1_230_000_000 },
}

async function open(page: Page, answer: unknown) {
  await page.addInitScript((a: unknown) => {
    const opened: unknown[] = []
    Object.assign(window, {
      opened,
      __HOPSENSE_PREVIEW__: {
        panel_view: () => (window as unknown as { view: unknown }).view,
        fit_height: () => null,
        dismiss: () => null,
        leave_intent: () => false,
        about: () => {
          if (a === null) throw new Error('could not read')
          return a
        },
        open_site: (args: unknown) => {
          opened.push(args)
          return null
        },
      },
    })
  }, answer)
  await page.addInitScript((v) => Object.assign(window, { view: v }), base)
  await page.goto('/')
  await page.getByRole('button', { name: 'Settings' }).click()
  await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
}

for (const scheme of ['dark', 'light'] as const) {
  test(`what HopSense keeps here, and the brand with its links (${scheme})`, async ({ page }) => {
    await page.emulateMedia({ colorScheme: scheme })
    await open(page, about)
    const here = page.getByRole('region', { name: 'On this computer' })
    await expect(here.locator('[data-footprint-history]')).toHaveText('7 days · 41 MB')
    await expect(here.locator('[data-footprint-checks]')).toHaveText('34 this week · 1.2 GB')
    const block = page.locator('[data-about]')
    await expect(block.locator('img.mark')).toBeVisible()
    await expect(block).toContainText('HopSense')
    await expect(block).toContainText('0.1.59')
    await expect(block).toContainText('Is it the Wi-Fi or the ISP?')
    // Icons from the library, never characters.
    await expect(here.locator('dt svg')).toHaveCount(2)
    await expect(block.locator('.about-links svg')).toHaveCount(2)
    await page.locator('.settings').screenshot({ path: `test-results/settings-${scheme}.png` })

    await block.getByRole('button', { name: 'brand.example' }).click()
    await block.getByRole('button', { name: 'Use with an AI assistant' }).click()
    expect(await page.evaluate(() => (window as unknown as { opened: unknown[] }).opened)).toEqual([{ page: '/' }, { page: '/ai-agents' }])
  })
}

test('no speed checks this week, and a history under a day', async ({ page }) => {
  await open(page, { ...about, footprint: { history_bytes: 820_000, history_from: 10 * DAY - 3600, checks_week: 0, check_bytes_week: 0 } })
  await expect(page.locator('[data-footprint-history]')).toHaveText('under a day · 820 KB')
  await expect(page.locator('[data-footprint-checks]')).toHaveText('none this week')
})

test('a build without a website shows no links, and no history no footprint', async ({ page }) => {
  await open(page, { tagline: null, site: null, footprint: null })
  await expect(page.locator('[data-about]')).toContainText('HopSense')
  await expect(page.locator('[data-site]')).toHaveCount(0)
  await expect(page.locator('[data-footprint]')).toHaveCount(0)
})

test('when the panel cannot read it, Settings still opens with the brand', async ({ page }) => {
  await open(page, null)
  await expect(page.locator('[data-about]')).toContainText('HopSense')
  await expect(page.locator('[data-footprint]')).toHaveCount(0)
  await expect(page.getByRole('region', { name: 'Notifications' })).toBeVisible()
})
