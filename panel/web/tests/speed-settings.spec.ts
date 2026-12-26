import { test, expect, type Page } from '@playwright/test'

// The speed check's settings and the address on the internet stop
// (2026-12-25). Settings: the plan, how often, and checks on a hotspot,
// each changed by asking the agent with every setting in one request,
// with progress until it says them back and a retry if it never does;
// no section from an agent older than them. The address: masked to its
// first two parts until tapped. These stubs stand in for the Rust side.

const settings = {
  plan_down_mbps: null,
  plan_up_mbps: null,
  check_interval_min: null,
  check_every_min: 60,
  metered_checks: false,
  check_max_bytes: 44_000_000,
}

const base = {
  history_range: '1h', history_label: 'last hour', bucket_seconds: 60, update_required: false,
  brand: 'HopSense', agent_version: '0.1.96', at: 1000, age_s: 1, tz_offset_s: 0,
  index: 91, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 21, state: 'ok',
  paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'wlan0 · Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.1.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'Wi-Fi', ms: 1.4, loss: 0, band: 'ok', down: false },
    { label: 'Past router', ms: 20, loss: 0, band: 'ok', down: false },
  ],
  pillars: [], chart: [], chart_from: 0, chart_to: 3600, chart_live: false, chart_legend: ['local', 'past router', ''], now_latency: null, events: [],
  dashboard_url: null, notes: [], enrolled: false, provider: null,
  settings,
}

type Script = { view: unknown; fail?: boolean }

async function open(page: Page, script: Script, toSettings = true) {
  await page.addInitScript((s: Script) => {
    const asked: unknown[] = []
    let view = s.view
    Object.assign(window, {
      asked,
      setView: (v: unknown) => { view = v },
      __HOPSENSE_PREVIEW__: {
        panel_view: () => view,
        fit_height: () => null,
        dismiss: () => null,
        leave_intent: () => false,
        set_settings: (args: unknown) => {
          asked.push(args)
          if (s.fail === true) throw new Error('could not write the request')
          return null
        },
      },
    })
  }, script)
  await page.goto('/')
  if (!toSettings) {
    await expect(page.getByText('Your connection is fine')).toBeVisible()
    return
  }
  await page.getByRole('button', { name: 'Settings' }).click()
  await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
}

const asked = (page: Page) => page.evaluate(() => (window as unknown as { asked: unknown[] }).asked)
const setView = (page: Page, v: unknown) =>
  page.evaluate((v) => (window as unknown as { setView: (v: unknown) => void }).setView(v), v)
const section = (page: Page) => page.getByRole('region', { name: 'Speed check' })
const hotspot = (page: Page) => section(page).getByRole('switch', { name: 'Checks on a hotspot' })

test('checks on a hotspot, with their cost, turned on and said back', async ({ page }) => {
  await open(page, { view: base })
  await expect(section(page).getByText('Up to 44 MB a check')).toBeVisible()
  await expect(hotspot(page)).not.toBeChecked()
  await hotspot(page).click()
  expect(await asked(page)).toEqual([
    { settings: { plan_down_mbps: null, plan_up_mbps: null, check_interval_min: null, metered_checks: true } },
  ])
  await expect(page.getByRole('status', { name: 'Saving' })).toBeVisible()
  await expect(hotspot(page)).toBeDisabled()
  await setView(page, { ...base, settings: { ...settings, metered_checks: true } })
  await expect(page.getByRole('status', { name: 'Saving' })).toHaveCount(0)
  await expect(hotspot(page)).toBeChecked()
  await expect(hotspot(page)).toBeEnabled()
  await section(page).screenshot({ path: 'test-results/speed-settings.png' })
})

test('the plan is saved whole, and a figure the agent would refuse is not sent', async ({ page }) => {
  await open(page, { view: base })
  const down = section(page).getByLabel('Plan download, Mbps')
  await down.fill('abc')
  await expect(down).toHaveAttribute('aria-invalid', 'true')
  await down.press('Enter')
  expect(await asked(page)).toEqual([])
  await down.fill('300')
  await section(page).getByLabel('Plan upload, Mbps').fill('50')
  await section(page).getByLabel('Plan upload, Mbps').press('Enter')
  await expect.poll(() => asked(page)).toEqual([
    { settings: { plan_down_mbps: 300, plan_up_mbps: 50, check_interval_min: null, metered_checks: false } },
  ])
  await setView(page, { ...base, settings: { ...settings, plan_down_mbps: 300, plan_up_mbps: 50 } })
  await expect(page.getByRole('status', { name: 'Saving' })).toHaveCount(0)
  await expect(down).toHaveValue('300')
})

test('how often: the usual schedule or rarer, and a change never said back is offered again', async ({ page }) => {
  await page.clock.install()
  await open(page, { view: base })
  const group = section(page).getByRole('radiogroup', { name: 'How often' })
  await expect(group.getByRole('radio', { name: 'Usual' })).toBeChecked()
  await group.getByRole('radio', { name: '6 h' }).click()
  expect(await asked(page)).toEqual([
    { settings: { plan_down_mbps: null, plan_up_mbps: null, check_interval_min: 360, metered_checks: false } },
  ])
  await page.clock.runFor(11_000)
  const alert = page.getByRole('alert')
  await expect(alert).toContainText('Not saved')
  await expect(group.getByRole('radio', { name: 'Usual' })).toBeChecked()
  await alert.getByRole('button', { name: 'Retry' }).click()
  expect((await asked(page)).length).toBe(2)
})

test('no section from an agent older than the settings, and none to change while no agent runs', async ({ page }) => {
  const { settings: _, ...older } = base
  await open(page, { view: older })
  await expect(page.getByText('Speed check')).toHaveCount(0)
  await page.goto('about:blank')
  await open(page, { view: { ...base, stale: true } })
  await expect(hotspot(page)).toBeDisabled()
})

test('the address on the internet stop is masked until tapped', async ({ page }) => {
  await open(
    page,
    { view: { ...base, public: { address: '203.0.113.45', masked: '203.0.\u2026', country: 'BG', vpn: false } } },
    false,
  )
  const stop = page.locator('[data-stop="internet"]')
  await expect(stop).toContainText('203.0.\u2026')
  await expect(stop).not.toContainText('203.0.113.45')
  await stop.getByRole('button', { name: 'Your address on the internet. Show it' }).click()
  await expect(stop).toContainText('203.0.113.45')
  await page.locator('.route').screenshot({ path: 'test-results/public-address.png' })
  await stop.getByRole('button', { name: /Hide it/ }).click()
  await expect(stop).not.toContainText('203.0.113.45')
})
