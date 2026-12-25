import { test, expect, type Page } from '@playwright/test'

// The measurement modules in Settings and the told-once line (2026-12-25,
// design/modules.md): a row per module this install has, a switch and one
// clause with its consent text behind an (i), changed by asking the agent
// and read again once it answers; and on the main view, once, what the
// Nexthop plugin turned on. These stubs stand in for the Rust side; the
// modules marked built here are a later release's.

const base = {
  history_range: '1h', history_label: 'last hour', bucket_seconds: 120, update_required: false,
  brand: 'HopSense', agent_version: '0.1.95', at: 1000, age_s: 1, tz_offset_s: 19800,
  index: 91, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 21, state: 'ok',
  paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'wlan0 · Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.10.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'LOCAL', ms: 3.1, loss: 0, band: 'ok', down: false },
    { label: 'INTERNET', ms: 18, loss: 0, band: 'ok', down: false },
  ],
  pillars: [], chart: [], chart_from: 0, chart_to: 3600, chart_live: false, chart_legend: ['local', 'past router', ''], now_latency: null, events: [],
  dashboard_url: null, notes: [], enrolled: false, provider: null,
  notices: { outages: true, wifi: true, quality: true },
}

const entry = (name: string, title: string, state: string, by: string | null, cls = 'light') => ({
  name, title, version: state === 'unavailable' ? null : 1, state, why: state === 'unavailable' ? 'not-built' : null,
  by, class: cls, local: true, upload: 'asked', cost: `${title} costs little.`, consent: `${title} reads only what it needs.`,
})

const doc = (over: Record<string, unknown> = {}) => ({
  v: 1,
  modules: [
    entry('apps', 'Apps using the network', 'waiting', null, 'private'),
    entry('sockets', 'Timing as your apps see it', 'unavailable', null, 'private'),
    entry('peak', 'Peak speed test', 'off', null, 'data'),
    entry('kicks', 'Why Wi-Fi dropped', 'on', 'nexthop'),
    entry('capacity', 'Line capacity test', 'unavailable', null, 'data'),
  ],
  defaults: null,
  ...over,
})

type Script = { modules: unknown; answer?: 'ok' | 'refused' | 'never' }

async function open(page: Page, script: Script, settings = true) {
  await page.addInitScript((s: Script) => {
    const asked: unknown[] = []
    let modules = s.modules
    let looks = 0
    Object.assign(window, {
      asked,
      setModules: (m: unknown) => { modules = m },
      __HOPSENSE_PREVIEW__: {
        panel_view: () => (window as unknown as { view: unknown }).view,
        fit_height: () => null,
        dismiss: () => null,
        leave_intent: () => false,
        modules: () => modules,
        set_module: (args: unknown) => {
          asked.push(['set_module', args])
          return 'req-1'
        },
        module_status: (args: unknown) => {
          looks++
          if (s.answer === 'never' || looks < 2) return { state: 'waiting', ok: false, message: '' }
          return s.answer === 'refused'
            ? { state: 'done', ok: false, message: 'peak cannot be turned on: not in this version yet' }
            : { state: 'done', ok: true, message: '' }
        },
        module_withdraw: (args: unknown) => {
          asked.push(['module_withdraw', args])
          return true
        },
        modules_told: () => {
          asked.push(['modules_told'])
          return 'req-2'
        },
      },
    })
  }, script)
  await page.addInitScript((v: unknown) => Object.assign(window, { view: v }), base)
  await page.goto('/')
  if (settings) {
    await page.getByRole('button', { name: 'Settings' }).click()
    await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
  }
}

const asked = (page: Page) => page.evaluate(() => (window as unknown as { asked: unknown[] }).asked)
const setModules = (page: Page, m: unknown) =>
  page.evaluate((m) => (window as unknown as { setModules: (m: unknown) => void }).setModules(m), m)
const section = (page: Page) => page.getByRole('region', { name: 'Measurements' })

for (const scheme of ['dark', 'light'] as const) {
  test.describe(`module switches (${scheme})`, () => {
    test.beforeEach(async ({ page }) => {
      await page.emulateMedia({ colorScheme: scheme })
    })

    test('a row per module this install has, a clause each, the rest behind its (i)', async ({ page }) => {
      await open(page, { modules: doc() })
      const s = section(page)
      await expect(s.getByRole('switch')).toHaveCount(3)
      await expect(s.getByRole('switch', { name: 'Peak speed test' })).not.toBeChecked()
      await expect(s.getByRole('switch', { name: 'Why Wi-Fi dropped' })).toBeChecked()
      await expect(s.locator('[data-module="kicks"]')).toContainText('On with Nexthop')
      await expect(s.getByRole('switch', { name: 'Apps using the network' })).not.toBeChecked()
      await expect(s.locator('[data-module="apps"]')).toContainText('Your provider asks for this')
      // Not in this version, or not on this install: no row.
      await expect(s.getByText('Timing as your apps see it')).toHaveCount(0)
      await expect(s.getByText('Line capacity test')).toHaveCount(0)
      await expect(s.getByText('Peak speed test reads only what it needs.')).toHaveCount(0)
      await s.getByRole('button', { name: 'What Peak speed test reads and costs' }).click()
      await expect(s.locator('[data-module-tip="peak"]')).toHaveText('Peak speed test reads only what it needs.')
      expect(await asked(page)).toEqual([])
    })

    test('a switch asks the agent, holds until it answers, then reads the modules again', async ({ page }) => {
      await open(page, { modules: doc(), answer: 'ok' })
      const peak = section(page).getByRole('switch', { name: 'Peak speed test' })
      await peak.click()
      expect(await asked(page)).toEqual([['set_module', { name: 'peak', on: true }]])
      await expect(page.getByRole('status', { name: 'Saving' })).toBeVisible()
      await expect(peak).toBeChecked()
      await expect(peak).toBeDisabled()
      await setModules(page, doc({ modules: [entry('peak', 'Peak speed test', 'on', 'you', 'data')] }))
      await expect(page.getByRole('status', { name: 'Saving' })).toHaveCount(0)
      await expect(peak).toBeChecked()
      await expect(peak).toBeEnabled()
    })

    test('a refusal says why and the switch shows what the agent keeps', async ({ page }) => {
      await open(page, { modules: doc(), answer: 'refused' })
      const peak = section(page).getByRole('switch', { name: 'Peak speed test' })
      await peak.click()
      await expect(page.getByRole('alert')).toContainText('not in this version')
      await expect(peak).not.toBeChecked()
    })

    test('an agent that never answers: the request is taken back, with a retry', async ({ page }) => {
      await page.clock.install()
      await open(page, { modules: doc(), answer: 'never' })
      await section(page).getByRole('switch', { name: 'Why Wi-Fi dropped' }).click()
      await expect(page.getByRole('status', { name: 'Saving' })).toBeVisible()
      await page.clock.runFor(11_000)
      await expect(page.getByRole('alert')).toContainText('Not saved')
      expect(await asked(page)).toEqual([
        ['set_module', { name: 'kicks', on: false }],
        ['module_withdraw', { id: 'req-1' }],
      ])
      await expect(section(page).getByRole('switch', { name: 'Why Wi-Fi dropped' })).toBeChecked()
      await expect(page.getByRole('alert').getByRole('button', { name: 'Retry' })).toBeVisible()
    })

    test('an install with no module it could run shows no section', async ({ page }) => {
      await open(page, { modules: doc({ modules: [entry('apps', 'Apps using the network', 'unavailable', null)] }) })
      await expect(section(page)).toHaveCount(0)
      await expect(page.getByRole('switch', { name: 'Apps using the network' })).toHaveCount(0)
    })

    test('the told-once line: shown until dismissed, Turn off opens Settings', async ({ page }) => {
      const told = doc({
        defaults: { by: 'nexthop', at: 900, told: false, line: 'Why Wi-Fi drop reasons is on, as in Nexthop.' },
      })
      await open(page, { modules: told }, false)
      const line = page.locator('[data-told]')
      await expect(line).toContainText('as in Nexthop.')
      await line.getByRole('button', { name: 'What they read and cost' }).click()
      await expect(page.locator('[data-told-tip]')).toContainText('Why Wi-Fi dropped: Why Wi-Fi dropped reads only what it needs.')
      await line.getByRole('button', { name: 'Turn off' }).click()
      await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
      await expect(section(page).getByRole('switch', { name: 'Why Wi-Fi dropped' })).toBeVisible()
      await page.getByRole('button', { name: 'Back' }).click()
      await page.locator('[data-told]').getByRole('button', { name: 'Dismiss' }).click()
      await expect(page.locator('[data-told]')).toHaveCount(0)
      expect(await asked(page)).toEqual([['modules_told']])
    })

    test('told, or nothing on in its name: no line', async ({ page }) => {
      await open(page, { modules: doc({ defaults: { by: 'nexthop', at: 900, told: true, line: null } }) }, false)
      await expect(page.getByRole('heading', { name: 'Settings' })).toHaveCount(0)
      await expect(page.locator('[data-told]')).toHaveCount(0)
    })
  })
}
