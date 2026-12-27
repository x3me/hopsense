import { test, expect, type Page } from '@playwright/test'

// What the tray icon shows on a Linux bar (2026-12-25): one switch in
// Settings, shown as the agent last said it, changed by asking the agent,
// with progress until it says the change back and a retry if it never
// does; no section where the agent says nothing (macOS, Windows, an older
// agent). These stubs stand in for the Rust side.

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
  hops: [],
  pillars: [], chart: [], chart_from: 0, chart_to: 3600, chart_live: false, chart_legend: ['local', 'past router', ''], now_latency: null, events: [],
  dashboard_url: null, notes: [], enrolled: false, provider: null,
  notices: { outages: true, wifi: true, quality: true },
  tray_display: 'digits',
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
        set_tray_display: (args: unknown) => {
          asked.push(args)
          if (s.fail === true) throw new Error('could not write the request')
          return null
        },
        set_tray_icon: (args: unknown) => {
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
const score = (page: Page) => page.getByRole('region', { name: 'Bar icon' }).getByRole('switch', { name: 'Show the score' })
const icon = (page: Page) => page.getByRole('region', { name: 'Bar icon' }).getByRole('switch', { name: 'Show the icon' })

// An agent that offers the icon's switch (0.1.97, Linux), with no choice made.
const settings = {
  plan_down_mbps: null, plan_up_mbps: null, check_interval_min: null, check_every_min: 60,
  metered_checks: false, check_max_bytes: 44_000_000, tray_icon: null, tray_icon_offered: true,
}
const offered = { ...base, settings }

test('the score on the bar, as the agent says it, turned off and said back', async ({ page }) => {
  await open(page, { view: base })
  await expect(score(page)).toBeChecked()
  await score(page).click()
  expect(await asked(page)).toEqual([{ digits: false }])
  await expect(page.getByRole('status', { name: 'Saving' })).toBeVisible()
  await expect(score(page)).toBeDisabled()
  await setView(page, { ...base, tray_display: 'icon' })
  await expect(page.getByRole('status', { name: 'Saving' })).toHaveCount(0)
  await expect(score(page)).not.toBeChecked()
  await expect(score(page)).toBeEnabled()
})

test('a change the agent never says back is undone, with a retry', async ({ page }) => {
  await page.clock.install()
  await open(page, { view: base })
  await score(page).click()
  await page.clock.runFor(11_000)
  const alert = page.getByRole('alert')
  await expect(alert).toContainText('Not saved')
  await expect(score(page)).toBeChecked()
  await alert.getByRole('button', { name: 'Retry' }).click()
  expect(await asked(page)).toEqual([{ digits: false }, { digits: false }])
})

test('a request that cannot be written says so at once', async ({ page }) => {
  await open(page, { view: base, fail: true })
  await score(page).click()
  await expect(page.getByRole('alert')).toContainText('Not saved')
  await expect(score(page)).toBeChecked()
})

test('no switch where the tray has no digits, and none while no agent runs', async ({ page }) => {
  const { tray_display: _, ...elsewhere } = base
  await open(page, { view: elsewhere })
  await expect(page.getByText('Bar icon')).toHaveCount(0)
  await page.goto('about:blank')
  await open(page, { view: { ...base, stale: true } })
  await expect(score(page)).toBeDisabled()
})

test('the icon taken out of the bar, as asked, said back with the way in', async ({ page }) => {
  await open(page, { view: offered })
  await expect(icon(page)).toBeChecked()
  await icon(page).click()
  expect(await asked(page)).toEqual([{ shown: false }])
  await expect(page.getByRole('status', { name: 'Saving' })).toBeVisible()
  await expect(icon(page)).toBeDisabled()
  await setView(page, { ...offered, settings: { ...settings, tray_icon: 'off' } })
  await expect(page.getByRole('status', { name: 'Saving' })).toHaveCount(0)
  await expect(icon(page)).not.toBeChecked()
  await expect(page.getByText('Open HopSense from the app launcher')).toBeVisible()
  // The score has no icon to be drawn on.
  await expect(score(page)).toBeDisabled()
  await icon(page).click()
  expect(await asked(page)).toEqual([{ shown: false }, { shown: true }])
  await setView(page, { ...offered, settings: { ...settings, tray_icon: 'on' } })
  await expect(icon(page)).toBeChecked()
  await expect(score(page)).toBeEnabled()
})

test("an icon hidden for Nexthop's widget says so, and comes back when asked", async ({ page }) => {
  await open(page, { view: { ...offered, settings: { ...settings, tray_icon: 'nexthop' } } })
  await expect(icon(page)).not.toBeChecked()
  await expect(page.getByText("Nexthop's widget is on the bar")).toBeVisible()
  await icon(page).click()
  expect(await asked(page)).toEqual([{ shown: true }])
})

test('an icon request that cannot be written says so at once, with a retry', async ({ page }) => {
  await open(page, { view: offered, fail: true })
  await icon(page).click()
  const alert = page.getByRole('alert')
  await expect(alert).toContainText('Not saved')
  await expect(icon(page)).toBeChecked()
  await alert.getByRole('button', { name: 'Retry' }).click()
  expect(await asked(page)).toEqual([{ shown: false }, { shown: false }])
})

test('no icon switch from an agent that does not offer one', async ({ page }) => {
  await open(page, { view: { ...base, settings: { ...settings, tray_icon_offered: false } } })
  await expect(score(page)).toBeVisible()
  await expect(icon(page)).toHaveCount(0)
})
