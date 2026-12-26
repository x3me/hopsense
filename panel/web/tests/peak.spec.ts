import { test, expect, type Page } from '@playwright/test'

// "Run a peak test" (2026-12-25, design/modules.md): in the ⋯ menu only
// while the agent says the peak test is on; a click leaves a press for the
// agent, and the body follows what the agent says about it, from the wait
// and the part running to its own sentence for the result.

const NOW = 1_789_730_000
const view = (peak: Record<string, unknown> | null) => ({
  platform: 'linux', history_range: '30m', history_label: 'last 30 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.96', at: NOW, age_s: 1, tz_offset_s: 19800, provider: null, enrolled: false,
  index: 94, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 12.4, state: 'ok', paused: false, stale: false,
  route: [], hops: [], pillars: [], chart: [], chart_from: NOW - 1800, chart_to: NOW, chart_live: true, chart_legend: ['local', '', ''],
  now_latency: null, events: [], dashboard_url: null, notes: [],
  check: { stage: 'idle', since: null, asked: null, down_mbps: null, up_mbps: null },
  peak,
})

const idle = { stage: 'idle', phase: null, id: null, message: null }

async function open(page: Page, peak: Record<string, unknown> | null) {
  await page.clock.install({ time: new Date(NOW * 1000) })
  await page.addInitScript((v) => {
    const w = window as unknown as { __view: typeof v; __pressed: number; __HOPSENSE_PREVIEW__: Record<string, unknown> }
    w.__view = v
    w.__pressed = 0
    w.__HOPSENSE_PREVIEW__ = {
      panel_view: () => ({ ...w.__view }),
      request_peak: () => {
        w.__pressed += 1
        return 'press-1'
      },
      fit_height: () => null,
      dismiss: () => null,
    }
  }, view(peak))
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
}

const agentSays = (page: Page, peak: Record<string, unknown>) =>
  page.evaluate((p) => {
    const w = window as unknown as { __view: { peak: unknown } }
    w.__view = { ...w.__view, peak: p }
  }, peak)

test('the menu offers no peak test while it is off', async ({ page }) => {
  await open(page, null)
  await page.getByRole('button', { name: 'More' }).click()
  await expect(page.getByTestId('check-button')).toBeVisible()
  await expect(page.getByTestId('peak-button')).toHaveCount(0)
})

test('a press is followed from the click to the figures', async ({ page }) => {
  await open(page, idle)
  await page.getByRole('button', { name: 'More' }).click()
  const button = page.getByTestId('peak-button')
  await expect(button).toHaveText('Run a peak test')
  await button.click()
  await expect(page.getByTestId('more-menu')).toHaveCount(0)
  expect(await page.evaluate(() => (window as unknown as { __pressed: number }).__pressed)).toBe(1)
  const status = page.getByTestId('peak-status')
  await expect(status).toHaveText('Starting a peak test…')

  await agentSays(page, { stage: 'check', phase: null, id: null, message: null })
  await page.clock.runFor(2100)
  await expect(status).toHaveText('Peak test waits for a speed check…')

  await agentSays(page, { stage: 'running', phase: 'download', id: null, message: null })
  await page.clock.runFor(2100)
  await expect(status).toHaveText('Peak test: downloading…')
  await page.getByRole('button', { name: 'More' }).click()
  await expect(page.getByTestId('peak-button')).toBeDisabled()
  await page.keyboard.press('Escape')

  await agentSays(page, { stage: 'running', phase: 'upload', id: null, message: null })
  await page.clock.runFor(2100)
  await expect(status).toHaveText('Peak test: uploading…')
  await status.screenshot({ path: 'test-results/peak-upload.png' })

  await agentSays(page, { stage: 'ok', phase: null, id: 'press-1', message: 'Peak: 244 Mbit/s down · 38.2 up' })
  await page.clock.runFor(2100)
  await expect(status).toHaveText('Peak: 244 Mbit/s down · 38.2 up')
  await status.screenshot({ path: 'test-results/peak-result.png' })
})

test('a press past a cap says which cap and when it lifts', async ({ page }) => {
  await open(page, idle)
  await page.getByRole('button', { name: 'More' }).click()
  await page.getByTestId('peak-button').click()
  await agentSays(page, {
    stage: 'cap',
    phase: null,
    id: 'press-1',
    message: 'Three peak tests an hour at most: the next can run at 11:00.',
  })
  await page.clock.runFor(2100)
  await expect(page.getByTestId('peak-status')).toHaveText('Three peak tests an hour at most: the next can run at 11:00.')
})

test('a press nobody answers says so', async ({ page }) => {
  await open(page, idle)
  await page.getByRole('button', { name: 'More' }).click()
  await page.getByTestId('peak-button').click()
  await page.clock.runFor(22_000)
  await expect(page.getByTestId('peak-status')).toHaveText('The agent did not answer. Is it running?')
})
