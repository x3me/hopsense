import { test, expect, type Page } from '@playwright/test'

// "Connect" (2026-10-24): an unenrolled computer connects from Settings,
// reached from the panel's last row or the tray's "Enter link or code".
// One field for the link or code, the server only after a bare code, the
// agent's own answer. The page only ever asks the Rust side; these stubs
// stand in for it.

const base = {
  history_range: '1h', history_label: 'last hour', bucket_seconds: 120, update_required: false,
  brand: 'HopSense', agent_version: '0.1.71', at: 1000, age_s: 1, tz_offset_s: 19800,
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
  notes: [],
}
const unenrolled = { ...base, enrolled: false, provider: null, dashboard_url: null, enrolment: 'Not enrolled' }
const enrolled = { ...base, enrolled: true, provider: 'Example ISP', dashboard_url: 'https://sink.example/d/0123', enrolment: 'Enrolled with Example ISP' }

type Service = { region: string; url: string; zones?: string[] }
type Script = { view: unknown; intent?: boolean; statuses: unknown[]; cancel?: boolean; site?: boolean; services?: Service[]; openFails?: boolean }

async function open(page: Page, script: Script) {
  await page.addInitScript((s: Script) => {
    const calls: unknown[] = []
    let n = 0
    let view = s.view
    Object.assign(window, {
      connectCalls: calls,
      setView: (v: unknown) => { view = v },
      __HOPSENSE_PREVIEW__: {
        panel_view: () => view,
        fit_height: () => null,
        dismiss: () => { calls.push('dismiss') },
        about: () => ({ site: s.site === true ? 'hopsense.example' : null, tagline: 'Is it the Wi-Fi or the ISP?', footprint: null, home_services: s.services ?? [] }),
        open_site: (args: unknown) => { calls.push({ open_site: args }) },
        leave_intent: () => false,
        connect_intent: () => s.intent === true,
        connect_mode: (args: { open: boolean }) => { calls.push(`mode:${args.open}`) },
        connect_request: (args: unknown) => { calls.push({ request: args }); return 'req-1' },
        connect_status: (args: { id: string }) => {
          calls.push(`status:${args.id}`)
          return s.statuses[Math.min(n++, s.statuses.length - 1)]
        },
        connect_cancel: () => { calls.push('cancel'); return s.cancel === true },
        connect_sign_in: (args: unknown) => { calls.push({ sign_in: args }); return 'req-2' },
        connect_open: (args: unknown) => {
          calls.push({ open: args })
          if (s.openFails === true) throw new Error('the launcher failed (NotFound)')
        },
        connect_stop: (args: unknown) => { calls.push({ stop: args }) },
      },
    })
  }, script)
  await page.goto('/')
}

const calls = (page: Page) => page.evaluate(() => (window as unknown as { connectCalls: unknown[] }).connectCalls)
const requests = async (page: Page) => (await calls(page)).filter((c) => typeof c === 'object' && c !== null && 'request' in c)

for (const scheme of ['dark', 'light'] as const) {
  test.describe(`connecting (${scheme})`, () => {
    test.beforeEach(async ({ page }) => {
      await page.emulateMedia({ colorScheme: scheme })
    })

    test('the last row offers Connect, and a link needs no server', async ({ page }) => {
      await open(page, {
        view: unenrolled,
        statuses: [
          { state: 'waiting', outcome: null },
          { state: 'connecting', outcome: null },
          { state: 'done', outcome: { id: 'req-1', at: 1, state: 'connected', service: 'Example ISP', message: 'Connected to Example ISP.' } },
        ],
      })
      const row = page.locator('[data-enrolment-row]')
      await expect(row).toContainText('Not enrolled')
      await row.getByRole('button', { name: 'Connect' }).click()
      await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
      const form = page.getByRole('form', { name: 'Connect to a service' })
      const entry = form.getByLabel('Link or code')
      await expect(entry).toBeFocused()
      await entry.fill('https://sink.example/e/K7QM-4TZX')
      await expect(form.getByLabel(/^Server/)).toHaveCount(0)
      await form.getByRole('button', { name: 'Connect' }).click()
      await expect(page.getByRole('status')).toContainText('Connecting')
      await expect(page.getByRole('button', { name: 'Back' })).toBeDisabled()
      // The snapshot may say enrolled before the answer is read.
      await page.evaluate((v) => (window as unknown as { setView: (v: unknown) => void }).setView(v), enrolled)
      await expect(page.getByRole('status')).toHaveText('Connected to Example ISP.')
      expect(await requests(page)).toEqual([{ request: { entry: 'https://sink.example/e/K7QM-4TZX', server: '' } }])
      // Held open while the form and the request were up, then let go.
      const modes = (await calls(page)).filter((c) => typeof c === 'string' && c.startsWith('mode:'))
      expect(modes[0]).toBe('mode:true')
      expect(modes.at(-1)).toBe('mode:false')
    })

    test('a bare code asks for its server, and a failure keeps the form', async ({ page }) => {
      await open(page, {
        view: unenrolled,
        statuses: [
          { state: 'done', outcome: { id: 'req-1', at: 1, state: 'failed', message: 'The server did not accept that code. A code works once and lasts ten minutes, so it may already have been used or run out: ask for a new one.' } },
        ],
      })
      await page.getByRole('button', { name: 'Settings' }).click()
      await page.getByRole('button', { name: 'Connect', exact: true }).click()
      const form = page.getByRole('form', { name: 'Connect to a service' })
      await form.getByLabel('Link or code').fill('K7QM-4TZX')
      const server = form.getByLabel(/^Server/)
      await expect(server).toBeVisible()
      const go = form.getByRole('button', { name: 'Connect' })
      await expect(go).toBeDisabled()
      await server.fill('in.hopsense.example')
      await go.click()
      const problem = page.getByRole('alert')
      await expect(problem).toContainText('ask for a new one')
      // The form is still there, with what was typed.
      await expect(form.getByLabel('Link or code')).toHaveValue('K7QM-4TZX')
      expect(await requests(page)).toEqual([{ request: { entry: 'K7QM-4TZX', server: 'in.hopsense.example' } }])
    })

    test('Escape backs out of the form without closing the window', async ({ page }) => {
      await open(page, { view: unenrolled, statuses: [] })
      await page.getByRole('button', { name: 'Settings' }).click()
      await page.getByRole('button', { name: 'Connect', exact: true }).click()
      await expect(page.getByRole('form', { name: 'Connect to a service' })).toBeVisible()
      await page.keyboard.press('Escape')
      await expect(page.getByRole('form', { name: 'Connect to a service' })).toHaveCount(0)
      await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
      expect(await requests(page)).toEqual([])
      expect(await calls(page)).not.toContain('dismiss')
    })

    test('opened by the tray at Connect, it starts at the form', async ({ page }) => {
      await open(page, { view: unenrolled, intent: true, statuses: [] })
      await expect(page.getByRole('heading', { name: 'Settings' })).toBeVisible()
      await expect(page.getByRole('form', { name: 'Connect to a service' }).getByLabel('Link or code')).toBeFocused()
    })

    test('the brand website offers an account, on a click', async ({ page }) => {
      await open(page, { view: unenrolled, site: true, statuses: [] })
      await page.getByRole('button', { name: 'Settings' }).click()
      await page.getByRole('button', { name: 'No account? Get one free' }).click()
      expect(await calls(page)).toContainEqual({ open_site: { page: '/start' } })
    })

    test('an enrolled computer is offered nothing to connect', async ({ page }) => {
      await open(page, { view: enrolled, statuses: [] })
      await expect(page.locator('[data-enrolment-row]')).toContainText('Enrolled with Example ISP')
      await expect(page.locator('[data-enrolment-row]').getByRole('button')).toHaveCount(0)
      await page.getByRole('button', { name: 'Settings' }).click()
      await expect(page.getByRole('button', { name: 'Connect', exact: true })).toHaveCount(0)
    })

    test('an agent that is not running cannot be asked', async ({ page }) => {
      await open(page, { view: { ...unenrolled, stale: true }, statuses: [] })
      await expect(page.locator('[data-enrolment-row]').getByRole('button')).toHaveCount(0)
      await page.getByRole('button', { name: 'Settings' }).click()
      await expect(page.getByRole('button', { name: 'Connect', exact: true })).toBeDisabled()
    })

    test('a request nobody takes is withdrawn and says nothing changed', async ({ page }) => {
      await page.clock.install()
      await open(page, { view: unenrolled, statuses: [{ state: 'waiting', outcome: null }], cancel: true })
      await page.getByRole('button', { name: 'Settings' }).click()
      await page.getByRole('button', { name: 'Connect', exact: true }).click()
      const form = page.getByRole('form', { name: 'Connect to a service' })
      await form.getByLabel('Link or code').fill('https://sink.example/e/K7QM-4TZX')
      await form.getByRole('button', { name: 'Connect' }).click()
      await expect(page.getByRole('status')).toContainText('asking the agent')
      await page.clock.runFor(32_000)
      const alert = page.getByRole('alert')
      await expect(alert).toContainText('nothing was changed')
      expect((await calls(page)).filter((c) => c === 'cancel')).toHaveLength(1)
      await alert.getByRole('button', { name: 'Back' }).click()
      await expect(page.getByRole('form', { name: 'Connect to a service' })).toBeVisible()
    })

    // Signing in (2026-10-24): where the brand has home services the form
    // leads with "Sign in to connect", the agent names the page, the panel
    // opens it once, and waits there.
    const services: Service[] = [
      { region: 'India', url: 'https://in.hopsense.example' },
      { region: 'Europe', url: 'https://eu.hopsense.example', zones: ['Europe/', 'Atlantic/Reykjavik'] },
    ]
    const signingIn = { state: 'signing-in', outcome: { id: 'req-2', at: 1, state: 'signing-in', message: 'Finish in your browser: sign in, then add this computer.', open: 'https://in.hopsense.example/home/pair#p=ab' } }

    test('signing in opens the page once, waits, and connects when a home takes the computer in', async ({ page }) => {
      await page.emulateMedia({ colorScheme: scheme })
      await open(page, {
        view: unenrolled,
        services,
        statuses: [
          { state: 'waiting', outcome: null },
          signingIn,
          signingIn,
          signingIn,
          { state: 'connecting', outcome: null },
          { state: 'done', outcome: { id: 'req-2', at: 2, state: 'connected', service: "Asha's flat", message: "Connected to Asha's flat." } },
        ],
      })
      await page.locator('[data-enrolment-row]').getByRole('button', { name: 'Connect' }).click()
      const form = page.getByRole('form', { name: 'Connect to a service' })
      // Signing in makes an account too: no separate offer of one.
      await expect(form.getByRole('button', { name: 'No account? Get one free' })).toHaveCount(0)
      const region = form.getByRole('radiogroup', { name: 'Region' })
      await expect(region.getByRole('radio', { name: 'India' })).toBeChecked()
      await form.getByRole('button', { name: 'Sign in to connect' }).click()
      await expect(page.getByRole('status')).toHaveText('Finish in your browser: sign in, then add this computer.')
      await expect(page.getByRole('button', { name: 'Open the page again' })).toBeVisible()
      await expect(page.getByRole('status')).toHaveText("Connected to Asha's flat.")
      const asked = await calls(page)
      expect(asked.filter((c) => typeof c === 'object' && c !== null && 'sign_in' in c)).toEqual([{ sign_in: { service: 'https://in.hopsense.example' } }])
      expect(asked.filter((c) => typeof c === 'object' && c !== null && 'open' in c)).toEqual([{ open: { id: 'req-2' } }])
      expect(await requests(page)).toEqual([])
      const modes = asked.filter((c) => typeof c === 'string' && c.startsWith('mode:'))
      expect(modes.at(-1)).toBe('mode:false')
    })

    test('the region follows the time zone and can be changed', async ({ browser }) => {
      const context = await browser.newContext({ timezoneId: 'Europe/Sofia', colorScheme: scheme })
      const page = await context.newPage()
      await open(page, { view: unenrolled, services, statuses: [{ state: 'waiting', outcome: null }] })
      await page.getByRole('button', { name: 'Settings' }).click()
      await page.getByRole('button', { name: 'Connect', exact: true }).click()
      const form = page.getByRole('form', { name: 'Connect to a service' })
      await expect(form.getByRole('radio', { name: 'Europe' })).toBeChecked()
      await form.getByRole('radio', { name: 'India' }).check()
      await form.getByRole('button', { name: 'Sign in to connect' }).click()
      expect((await calls(page)).filter((c) => typeof c === 'object' && c !== null && 'sign_in' in c)).toEqual([{ sign_in: { service: 'https://in.hopsense.example' } }])
      await context.close()
    })

    test('a sign-in is cancelled from the panel, and a page that will not open says so', async ({ page }) => {
      await page.emulateMedia({ colorScheme: scheme })
      await open(page, { view: unenrolled, services: services.slice(0, 1), openFails: true, statuses: [signingIn] })
      await page.getByRole('button', { name: 'Settings' }).click()
      await page.getByRole('button', { name: 'Connect', exact: true }).click()
      const form = page.getByRole('form', { name: 'Connect to a service' })
      // One service: nothing to choose.
      await expect(form.getByRole('radiogroup')).toHaveCount(0)
      await form.getByRole('button', { name: 'Sign in to connect' }).click()
      await expect(page.getByRole('alert')).toContainText('the launcher failed')
      await page.getByRole('button', { name: 'Open the page again' }).click()
      await expect.poll(async () => (await calls(page)).filter((c) => typeof c === 'object' && c !== null && 'open' in c).length).toBe(2)
      await page.getByRole('button', { name: 'Cancel' }).click()
      expect(await calls(page)).toContainEqual({ stop: { id: 'req-2' } })
      await expect(page.getByRole('button', { name: 'Connect', exact: true })).toBeVisible()
      await expect(page.getByRole('status')).toHaveCount(0)
    })

    test('a sign-in the agent ends says why and keeps the form', async ({ page }) => {
      await page.emulateMedia({ colorScheme: scheme })
      await open(page, {
        view: unenrolled,
        services,
        statuses: [signingIn, { state: 'done', outcome: { id: 'req-2', at: 3, state: 'failed', message: 'Nobody added this computer in 15 minutes. Try again.' } }],
      })
      await page.getByRole('button', { name: 'Settings' }).click()
      await page.getByRole('button', { name: 'Connect', exact: true }).click()
      await page.getByRole('button', { name: 'Sign in to connect' }).click()
      await expect(page.getByRole('alert')).toHaveText('Nobody added this computer in 15 minutes. Try again.')
      await expect(page.getByRole('button', { name: 'Sign in to connect' })).toBeVisible()
    })

    test('on macOS the sign-in button keeps its words on hover', async ({ page }) => {
      // The ground is transparent there: words in it vanished on the accent.
      await open(page, { view: { ...unenrolled, platform: 'macos' }, services, statuses: [{ state: 'waiting', outcome: null }] })
      await page.locator('[data-enrolment-row]').getByRole('button', { name: 'Connect' }).click()
      const go = page.getByRole('form', { name: 'Connect to a service' }).getByRole('button', { name: 'Sign in to connect' })
      await go.hover()
      expect(await go.evaluate((e) => getComputedStyle(e).color)).not.toMatch(/^rgba\(.*, 0\)$/)
    })
  })
}
