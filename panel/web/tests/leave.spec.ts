import { test, expect, type Page } from '@playwright/test'

// "Leave this service" (2026-09-14): an action in Settings, behind the
// header's gear, for an enrolled computer, an inline confirmation saying what stops and what stays, progress
// while the agent is asked, and the agent's own answer. The page only ever
// asks the Rust side; these stubs stand in for it.

const base = {
  history_range: '1h', history_label: 'last hour', bucket_seconds: 120, update_required: false,
  brand: 'HopSense', agent_version: '0.1.17', at: 1000, age_s: 1, tz_offset_s: 19800,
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
  dashboard_url: 'https://sink.example/d/0123', notes: [],
}
const enrolled = { ...base, enrolled: true, provider: 'Example ISP' }
const unenrolled = { ...base, enrolled: false, provider: null, dashboard_url: null }

const leftMessage = [
  'Left Example ISP.',
  'Example ISP confirmed it has stopped receiving measurements from this computer.',
  'Local history stays on this computer; nothing from before is sent to any service.',
  'To enrol again you need a new enrolment link or code.',
].join('\n')

type Script = { view: unknown; intent?: boolean; statuses: unknown[]; cancel?: boolean }

async function open(page: Page, script: Script) {
  await page.addInitScript((s: Script) => {
    const calls: string[] = []
    let n = 0
    let view = s.view
    Object.assign(window, {
      leaveCalls: calls,
      setView: (v: unknown) => { view = v },
      __HOPSENSE_PREVIEW__: {
        panel_view: () => view,
        fit_height: () => null,
        dismiss: () => { calls.push('dismiss') },
        leave_intent: () => s.intent === true,
        leave_request: () => { calls.push('request'); return 'req-1' },
        leave_status: (args: { id: string }) => {
          calls.push(`status:${args.id}`)
          return s.statuses[Math.min(n++, s.statuses.length - 1)]
        },
        leave_cancel: () => { calls.push('cancel'); return s.cancel === true },
      },
    })
  }, script)
  await page.goto('/')
}

const calls = (page: Page) => page.evaluate(() => (window as unknown as { leaveCalls: string[] }).leaveCalls)

async function openSettings(page: Page) {
  await page.getByRole('button', { name: 'Settings' }).click()
  await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
}

for (const scheme of ['dark', 'light'] as const) {
  test.describe(`leaving (${scheme})`, () => {
    test.beforeEach(async ({ page }) => {
      await page.emulateMedia({ colorScheme: scheme })
    })

    test('the action lives in Settings, asks first, and cancelling changes nothing', async ({ page }) => {
      await open(page, { view: enrolled, statuses: [] })
      // Not on the window itself: behind the gear (2026-09-14).
      await expect(page.getByText('Your connection is fine')).toBeVisible()
      await expect(page.getByRole('button', { name: 'Leave this service' })).toHaveCount(0)
      await openSettings(page)
      const action = page.getByRole('button', { name: 'Leave this service' })
      await expect(action).toBeVisible()
      await expect(page.getByText('This computer sends its measurements to Example ISP.')).toBeVisible()

      await action.click()
      const confirm = page.getByRole('group', { name: 'Leave Example ISP?' })
      await expect(confirm).toBeVisible()
      await expect(confirm).toContainText('Example ISP will stop receiving measurements from this computer.')
      await expect(confirm).toContainText('Local history stays on this computer.')
      await expect(confirm).toContainText('To enrol again you will need a new enrolment link or code.')
      // The confirming button is marked out from Cancel in this appearance.
      const leave = confirm.getByRole('button', { name: 'Leave', exact: true })
      const cancel = confirm.getByRole('button', { name: 'Cancel' })
      const colour = (l: typeof leave) => l.evaluate((e) => getComputedStyle(e).color)
      expect(await colour(leave)).not.toBe(await colour(cancel))
      
      await cancel.click()
      await expect(confirm).toHaveCount(0)
      await expect(action).toBeVisible()
      // Escape backs out of the confirmation and does not close the window.
      await action.click()
      await page.keyboard.press('Escape')
      await expect(page.getByRole('group', { name: 'Leave Example ISP?' })).toHaveCount(0)
      // A second Escape goes back to the window, still without closing it.
      await page.keyboard.press('Escape')
      await expect(page.getByText('Your connection is fine')).toBeVisible()
      expect(await calls(page)).toEqual([])
    })

    test('confirming asks the agent, shows progress, then its answer', async ({ page }) => {
      await open(page, {
        view: enrolled,
        statuses: [
          { state: 'waiting', outcome: null },
          { state: 'leaving', outcome: null },
          { state: 'done', outcome: { id: 'req-1', at: 1, state: 'left', answer: 'confirmed', message: leftMessage } },
        ],
      })
      await openSettings(page)
      await page.getByRole('button', { name: 'Leave this service' }).click()
      await page.getByRole('button', { name: 'Leave', exact: true }).click()
      await expect(page.getByRole('status')).toContainText('Leaving')
      // Going back while the agent is asked would lose its answer.
      await expect(page.getByRole('button', { name: 'Back' })).toBeDisabled()
      await expect(page.getByRole('status')).toContainText('telling the service')
      // The snapshot says unenrolled once the agent has left; the answer stays.
      await page.evaluate((v) => (window as unknown as { setView: (v: unknown) => void }).setView(v), unenrolled)
      const done = page.getByRole('status')
      await expect(done).toContainText('Left Example ISP.')
      await expect(done).toContainText('Local history stays on this computer')
      await expect(done).toContainText('new enrolment link or code')
      expect(await calls(page)).toEqual(['request', 'status:req-1', 'status:req-1', 'status:req-1'])
    })

    test('an unenrolled computer is offered nothing to leave', async ({ page }) => {
      await open(page, { view: unenrolled, statuses: [] })
      await expect(page.getByText('Your connection is fine')).toBeVisible()
      await openSettings(page)
      await expect(page.getByText('This computer is not enrolled with a service')).toBeVisible()
      await expect(page.getByRole('button', { name: 'Leave this service' })).toHaveCount(0)
    })

    test('opened by the tray at the confirmation, it still asks', async ({ page }) => {
      await open(page, { view: enrolled, intent: true, statuses: [] })
      await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
      await expect(page.getByRole('group', { name: 'Leave Example ISP?' })).toBeVisible()
      expect(await calls(page)).toEqual([])
    })

    test('a request nobody takes is withdrawn and says nothing changed', async ({ page }) => {
      await page.clock.install()
      await open(page, { view: enrolled, statuses: [{ state: 'waiting', outcome: null }], cancel: true })
      await openSettings(page)
      await page.getByRole('button', { name: 'Leave this service' }).click()
      await page.getByRole('button', { name: 'Leave', exact: true }).click()
      await expect(page.getByRole('status')).toContainText('asking the agent')
      await page.clock.runFor(32_000)
      const alert = page.getByRole('alert')
      await expect(alert).toContainText('nothing was changed')
      expect((await calls(page)).at(-1)).toBe('cancel')
      await alert.getByRole('button', { name: 'Back' }).click()
      await expect(page.getByRole('button', { name: 'Leave this service' })).toBeVisible()
    })

    test('an agent that is not running cannot be asked', async ({ page }) => {
      await open(page, { view: { ...enrolled, stale: true }, statuses: [] })
      await openSettings(page)
      await expect(page.getByRole('button', { name: 'Leave this service' })).toBeDisabled()
    })
  })
}
