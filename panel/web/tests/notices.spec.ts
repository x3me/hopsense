import { test, expect, type Page } from '@playwright/test'

// The notification switches in Settings (2026-10-04): three, shown as the agent
// last said them, changed by asking the agent, with progress until it has
// said the change back and a retry if it never does. These stubs stand in
// for the Rust side.

const on = { outages: true, wifi: true, quality: true }
const base = {
  history_range: '1h', history_label: 'last hour', bucket_seconds: 120, update_required: false,
  brand: 'HopSense', agent_version: '0.1.50', at: 1000, age_s: 1, tz_offset_s: 19800,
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
  dashboard_url: null, notes: [], enrolled: false, provider: null,
  notices: on,
}

type Script = { view: unknown; fail?: boolean }

async function open(page: Page, script: Script) {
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
        set_notices: (args: unknown) => {
          asked.push(args)
          if (s.fail === true) throw new Error('could not write the request')
          return null
        },
      },
    })
  }, script)
  await page.goto('/')
  await page.getByRole('button', { name: 'Settings' }).click()
  await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
}

const asked = (page: Page) => page.evaluate(() => (window as unknown as { asked: unknown[] }).asked)
const setView = (page: Page, v: unknown) =>
  page.evaluate((v) => (window as unknown as { setView: (v: unknown) => void }).setView(v), v)
const section = (page: Page) => page.getByRole('region', { name: 'Notifications' })

for (const scheme of ['dark', 'light'] as const) {
  test.describe(`notification switches (${scheme})`, () => {
    test.beforeEach(async ({ page }) => {
      await page.emulateMedia({ colorScheme: scheme })
    })

    test('three switches, shown as the agent says them', async ({ page }) => {
      await open(page, { view: { ...base, notices: { outages: true, wifi: false, quality: true } } })
      const s = section(page)
      await expect(s.getByRole('switch')).toHaveCount(3)
      await expect(s.getByRole('switch', { name: 'Outages' })).toBeChecked()
      await expect(s.getByRole('switch', { name: 'Wi-Fi problems' })).not.toBeChecked()
      await expect(s.getByRole('switch', { name: 'Internet quality' })).toBeChecked()
      // A label each, nothing to read.
      await expect(s.locator('p')).toHaveCount(0)
      expect(await asked(page)).toEqual([])
    })

    test('a change asks the agent and holds until the agent says it back', async ({ page }) => {
      await open(page, { view: base })
      const wifi = section(page).getByRole('switch', { name: 'Wi-Fi problems' })
      await wifi.click()
      expect(await asked(page)).toEqual([{ outages: true, wifi: false, quality: true }])
      // Progress beside the switches, and they hold still meanwhile.
      await expect(page.getByRole('status', { name: 'Saving' })).toBeVisible()
      await expect(wifi).not.toBeChecked()
      await expect(wifi).toBeDisabled()
      // The agent's live.json says it back.
      await setView(page, { ...base, notices: { outages: true, wifi: false, quality: true } })
      await expect(page.getByRole('status', { name: 'Saving' })).toHaveCount(0)
      await expect(wifi).not.toBeChecked()
      await expect(wifi).toBeEnabled()
      // And on again.
      await wifi.click()
      expect((await asked(page)).at(-1)).toEqual(on)
      await setView(page, base)
      await expect(wifi).toBeChecked()
      await expect(wifi).toBeEnabled()
    })

    test('a change the agent never says back is undone, with a retry', async ({ page }) => {
      await page.clock.install()
      await open(page, { view: base })
      const outages = section(page).getByRole('switch', { name: 'Outages' })
      await outages.click()
      await expect(page.getByRole('status', { name: 'Saving' })).toBeVisible()
      await page.clock.runFor(11_000)
      const alert = page.getByRole('alert')
      await expect(alert).toContainText('Not saved')
      // The switch shows what the agent will do, not what was asked.
      await expect(outages).toBeChecked()
      await alert.getByRole('button', { name: 'Retry' }).click()
      expect(await asked(page)).toEqual([
        { outages: false, wifi: true, quality: true },
        { outages: false, wifi: true, quality: true },
      ])
      await expect(page.getByRole('alert')).toHaveCount(0)
      await setView(page, { ...base, notices: { outages: false, wifi: true, quality: true } })
      // The page reads the view every two seconds, on the installed clock.
      await page.clock.runFor(2_500)
      await expect(outages).not.toBeChecked()
      await expect(page.getByRole('status', { name: 'Saving' })).toHaveCount(0)
    })

    test('a change the agent says back late is no failure', async ({ page }) => {
      await page.clock.install()
      await open(page, { view: base })
      const wifi = section(page).getByRole('switch', { name: 'Wi-Fi problems' })
      await wifi.click()
      await page.clock.runFor(11_000)
      await expect(page.getByRole('alert')).toContainText('Not saved')
      await setView(page, { ...base, notices: { outages: true, wifi: false, quality: true } })
      await page.clock.runFor(2_500)
      await expect(wifi).not.toBeChecked()
      await expect(page.getByRole('alert')).toHaveCount(0)
    })

    test('a request that cannot be written says so at once', async ({ page }) => {
      await open(page, { view: base, fail: true })
      await section(page).getByRole('switch', { name: 'Internet quality' }).click()
      await expect(page.getByRole('alert')).toContainText('Not saved')
      await expect(section(page).getByRole('switch', { name: 'Internet quality' })).toBeChecked()
    })

    test('an agent that is not running cannot be asked', async ({ page }) => {
      await open(page, { view: { ...base, stale: true } })
      for (const name of ['Outages', 'Wi-Fi problems', 'Internet quality']) {
        await expect(section(page).getByRole('switch', { name })).toBeDisabled()
      }
    })

    test('an agent older than the switches is offered none', async ({ page }) => {
      const { notices: _, ...older } = base
      await open(page, { view: older })
      await expect(page.getByText('Notifications')).toHaveCount(0)
      await expect(page.getByRole('switch')).toHaveCount(0)
    })
  })
}
