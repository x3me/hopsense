import { test, expect, type Page } from '@playwright/test'

// A screen too short for the panel (2026-09-24, a Windows laptop at 150 %): the
// window was capped above the taskbar and the panel scrolled, hiding the
// chart's foot and its legend. The window reports the height it got; the
// chart gives up the difference, then the gaps, and nothing scrolls. On a
// screen with room nothing changes.
const NOW = 1_790_000_000
const points = Array.from({ length: 60 }, (_, i) => ({ t: NOW - 3600 + i * 60, local: 3 + (i % 4), total: 9 + (i % 7), wan: 6 + (i % 5), loss: null }))
const view = {
  platform: 'windows', history_range: '1h', history_label: 'last hour', bucket_seconds: 60, update_required: false,
  brand: 'HopSense', agent_version: '0.1.35', at: NOW, age_s: 1, tz_offset_s: 0, enrolled: true,
  index: 88, band: 'good', headline: 'Your connection is fine', round_trip_ms: 11, state: 'ok', paused: false, stale: false,
  route: [
    { kind: 'machine', name: 'This machine', detail: 'Wi-Fi', known: true },
    { kind: 'router', name: 'Router', detail: '192.168.1.1', known: true },
    { kind: 'internet', name: 'Internet', detail: '', known: true },
  ],
  hops: [
    { label: 'Wi-Fi', ms: 3.2, loss: 0, band: 'ok', down: false, series: 'local' },
    { label: 'Past router', ms: 6.1, loss: 0, band: 'ok', down: false, series: 'wan' },
  ],
  link: { band: '5 GHz', channel: 149, width_mhz: 80, rssi_dbm: -53, signal: 'good', tx_rate_mbps: 721, generation: 'Wi-Fi 6' },
  pillars: [
    { name: 'Responsiveness', value: 96, band: 'ok', absent: null },
    { name: 'Reliability', value: 100, band: 'ok', absent: null },
    { name: 'Speed', value: 80, band: 'ok', absent: null, period: '3 checks · 40 min ago' },
  ],
  chart: points, chart_from: NOW - 3600, chart_to: NOW, chart_live: false, chart_legend: ['local', 'past router', ''],
  now_latency: { p50: 9, p95: 14, jitter: 1 }, events: [{ ts: NOW - 900, kind: 'associate', text: 'Connected' }],
  dashboard_url: 'https://sink.example/d/x', notes: [], spark: points,
}

async function open(page: Page, cap: number, asked?: number[]) {
  await page.setViewportSize({ width: 520, height: cap })
  if (asked) {
    await page.exposeFunction('__asked', (h: number) => { asked.push(h) })
  }
  await page.addInitScript(({ v, cap, track }) => {
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        // The window gives no more than the screen has room for.
        fit_height: (a: { height: number }) => {
          if (track) void (window as unknown as { __asked: (h: number) => Promise<void> }).__asked(a.height)
          return Math.min(a.height, cap)
        },
        dismiss: () => null,
        request_check: () => Date.now() / 1000,
        open_dashboard: () => null,
      },
    })
  }, { v: view, cap, track: asked !== undefined })
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
}

// The panel is 567 px at full size since the actions moved behind ⋯
// (2026-09-25; it was 652); the chart's floor and the tight gaps bring it
// to 493, so a screen with 520 px of room shows all of it.
test('on a short screen the chart gives way and nothing scrolls', async ({ page }) => {
  const asked: number[] = []
  await open(page, 520, asked)
  const scroll = page.locator('.scroll')
  await expect
    .poll(() => scroll.evaluate((el) => el.scrollHeight - el.clientHeight))
    .toBeLessThanOrEqual(1)
  const chartH = await page.locator('.chart svg').first().evaluate((el) => el.getBoundingClientRect().height)
  expect(chartH).toBeLessThan(84)
  await expect(page.locator('.legend')).toBeInViewport()
  await page.waitForTimeout(500)
  const settled = asked.length
  expect(settled).toBeGreaterThanOrEqual(2)
  expect(settled).toBeLessThanOrEqual(6)
  await page.waitForTimeout(400)
  expect(asked.length).toBe(settled)
  await page.screenshot({ path: 'test-results/short-screen.png' })
})

test('on a screen with room nothing changes', async ({ page }) => {
  await open(page, 1000)
  const chartH = await page.locator('.chart svg').first().evaluate((el) => el.getBoundingClientRect().height)
  expect(chartH).toBe(84)
  await expect(page.locator('.panel.tight')).toHaveCount(0)
})

// A Windows laptop on a 27-inch monitor (2026-09-25): the panel scrolled with
// room to spare, so the window gave the page less than it granted. Here the
// platform keeps 30 px of every height it is given: the panel sees it,
// asks once more with the 30 on top, and nothing scrolls.
test('a window that keeps some of the height it grants is asked for the difference, once', async ({ page }) => {
  const asked: number[] = []
  await page.setViewportSize({ width: 520, height: 1000 })
  await page.exposeFunction('__granted', async (h: number) => {
    asked.push(h)
    await page.setViewportSize({ width: 520, height: h - 30 })
  })
  await page.addInitScript((v) => {
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        fit_height: async (a: { height: number }) => {
          await (window as unknown as { __granted: (h: number) => Promise<void> }).__granted(a.height)
          return a.height
        },
        dismiss: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  await expect.poll(() => asked.length).toBeGreaterThanOrEqual(2)
  await page.waitForTimeout(500)
  // The contents' own height, then the same height with the 30 on top. The
  // contents may settle a few pixels once the window has its size, so the
  // 30 is on the newest height, not necessarily the first.
  expect(asked[asked.length - 1] - asked[asked.length - 2]).toBe(30)
  // And it settles: found once, no chatter on every change after it.
  const settled = asked.length
  await page.waitForTimeout(500)
  expect(asked.length).toBe(settled)
  expect(settled).toBeLessThanOrEqual(4)
  const scroll = page.locator('.scroll')
  await expect
    .poll(() => scroll.evaluate((el) => el.scrollHeight - el.clientHeight))
    .toBeLessThanOrEqual(1)
  await expect(page.locator('.legend')).toBeInViewport()
})

// A laptop on Hyprland (2026-09-28): the compositor applied the height a
// moment after answering, the panel read the page one frame later, took the
// whole resize for height the window kept and asked for it on top, for
// good: the window grew past the bottom of the screen with empty ground
// under the panel. Here the platform gives exactly what it grants, 300 ms
// late, and the panel never asks for more than its contents.
test('a window that takes its height late is not asked for more', async ({ page }) => {
  const asked: number[] = []
  await page.setViewportSize({ width: 520, height: 520 })
  await page.exposeFunction('__lateGrant', (h: number) => {
    asked.push(h)
    setTimeout(() => void page.setViewportSize({ width: 520, height: h }), 300)
  })
  await page.addInitScript((v) => {
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        fit_height: async (a: { height: number }) => {
          await (window as unknown as { __lateGrant: (h: number) => Promise<void> }).__lateGrant(a.height)
          return a.height
        },
        dismiss: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  await expect.poll(() => asked.length).toBeGreaterThanOrEqual(1)
  await page.waitForTimeout(2500)
  const first = asked[0]
  expect(first).toBeGreaterThan(520)
  expect(Math.max(...asked)).toBeLessThanOrEqual(first + 1)
  // The window and its contents agree: nothing scrolls, nothing left over.
  expect(await page.evaluate(() => window.innerHeight)).toBe(asked[asked.length - 1])
  await noGroundLeft(page)
  const scroll = page.locator('.scroll')
  await expect
    .poll(() => scroll.evaluate((el) => el.scrollHeight - el.clientHeight))
    .toBeLessThanOrEqual(1)
})

// The window is as tall as the contents and their border, and no taller.
async function noGroundLeft(page: Page) {
  const spare = await page.evaluate(() => {
    const inner = document.querySelector('.inner')
    if (!inner) throw new Error('no contents')
    return window.innerHeight - Math.ceil(inner.getBoundingClientRect().height + 2)
  })
  expect(spare).toBeLessThanOrEqual(1)
}

// A platform that keeps more than the old 64 px cap (120 px, e.g. scaled
// Windows frame/lag, 2026-12-06): the closed-loop overflow check sees the
// real scroll overflow after settling and asks for asked + overflow until
// nothing scrolls.
test('a window that keeps 120 px of every height grows until nothing scrolls', async ({ page }) => {
  const asked: number[] = []
  await page.setViewportSize({ width: 520, height: 1000 })
  await page.exposeFunction('__keeps120', async (h: number) => {
    asked.push(h)
    await page.setViewportSize({ width: 520, height: Math.max(200, h - 120) })
  })
  await page.addInitScript((v) => {
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        fit_height: async (a: { height: number }) => {
          await (window as unknown as { __keeps120: (h: number) => Promise<void> }).__keeps120(a.height)
          return a.height
        },
        dismiss: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  const scroll = page.locator('.scroll')
  await expect
    .poll(() => scroll.evaluate((el) => el.scrollHeight - el.clientHeight))
    .toBeLessThanOrEqual(1)
  await page.waitForTimeout(500)
  const settled = asked.length
  expect(settled).toBeGreaterThanOrEqual(2)
  expect(settled).toBeLessThanOrEqual(4)
  expect(asked[settled - 1] - asked[settled - 2]).toBeGreaterThanOrEqual(119)
  expect(asked[settled - 1] - asked[settled - 2]).toBeLessThanOrEqual(120)
  await noGroundLeft(page)
  await expect(page.locator('.legend')).toBeInViewport()
  await page.waitForTimeout(400)
  expect(asked.length).toBe(settled)
})

// Even when every correction makes slight progress, at most 3 follow-up asks
// are sent for one content height so a sluggish platform cannot loop forever.
test('at most three overflow corrections are sent per content height', async ({ page }) => {
  const asked: number[] = []
  let given = 360
  await page.setViewportSize({ width: 520, height: given })
  await page.exposeFunction('__inchUp', async (h: number) => {
    asked.push(h)
    if (asked.length > 1) given += 10
    await page.setViewportSize({ width: 520, height: given })
  })
  await page.addInitScript((v) => {
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        fit_height: async (a: { height: number }) => {
          await (window as unknown as { __inchUp: (h: number) => Promise<void> }).__inchUp(a.height)
          return a.height
        },
        dismiss: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  await expect.poll(() => asked.length, { timeout: 6000 }).toBeGreaterThanOrEqual(4)
  await page.waitForTimeout(1200)
  // Initial content height (plus at most one initial layout settle) and 3 corrections.
  expect(asked.length).toBeLessThanOrEqual(5)
  const settled = asked.length
  await page.waitForTimeout(600)
  expect(asked.length).toBe(settled)
})

// If the window refuses to grow despite claiming it granted the height, the
// overflow stays unchanged and the loop stops instead of chasing forever.
test('a window whose overflow never shrinks stops correcting', async ({ page }) => {
  const asked: number[] = []
  await page.setViewportSize({ width: 520, height: 360 })
  await page.exposeFunction('__stuck', async (h: number) => {
    asked.push(h)
    await page.setViewportSize({ width: 520, height: 360 })
  })
  await page.addInitScript((v) => {
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        fit_height: async (a: { height: number }) => {
          await (window as unknown as { __stuck: (h: number) => Promise<void> }).__stuck(a.height)
          return a.height
        },
        dismiss: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  await expect.poll(() => asked[asked.length - 1], { timeout: 5000 }).toBeGreaterThan(asked[0] + 100)
  await page.waitForTimeout(2200)
  const settled = asked.length
  expect(settled).toBeLessThanOrEqual(3)
})

// A new event row arriving after the panel has already settled (including on
// a platform that keeps 120 px of every height) grows the window again with
// nothing left to scroll.
test('a content change after settling grows the window again', async ({ page }) => {
  const asked: number[] = []
  let showExtra = false
  await page.setViewportSize({ width: 520, height: 1000 })
  await page.exposeFunction('__keeps120Grow', async (h: number) => {
    asked.push(h)
    await page.setViewportSize({ width: 520, height: Math.max(200, h - 120) })
  })
  await page.exposeFunction('__shouldShowExtra', () => showExtra)
  await page.addInitScript((v) => {
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: async () => {
          const extra = await (window as unknown as { __shouldShowExtra: () => Promise<boolean> }).__shouldShowExtra()
          if (!extra) return v
          return {
            ...v,
            events: [
              { ts: v.at - 60, kind: 'disruption', text: 'Wi-Fi dropped for 3 s' },
              { ts: v.at - 300, kind: 'disruption', text: 'Internet paused for 2 s' },
              ...v.events,
            ],
          }
        },
        fit_height: async (a: { height: number }) => {
          await (window as unknown as { __keeps120Grow: (h: number) => Promise<void> }).__keeps120Grow(a.height)
          return a.height
        },
        dismiss: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  const scroll = page.locator('.scroll')
  await expect
    .poll(() => scroll.evaluate((el) => el.scrollHeight - el.clientHeight))
    .toBeLessThanOrEqual(1)
  const heightBefore = asked[asked.length - 1]
  showExtra = true
  await expect(page.getByText('Wi-Fi dropped for 3 s')).toBeVisible({ timeout: 5000 })
  await expect
    .poll(() => asked[asked.length - 1])
    .toBeGreaterThan(heightBefore + 20)
  await expect
    .poll(() => scroll.evaluate((el) => el.scrollHeight - el.clientHeight))
    .toBeLessThanOrEqual(1)
  await expect(page.getByText('Wi-Fi dropped for 3 s')).toBeInViewport()
  await noGroundLeft(page)
})

// Two requests in flight (2026-09-28): the contents shrank before the window
// took the first height. Only the newest request may decide what a frame
// keeps: the older one, read against the window's final, smaller height,
// would take the difference for frame and ask for it on top.
test('an older request still waiting never decides what the frame keeps', async ({ page }) => {
  const asked: number[] = []
  await page.setViewportSize({ width: 520, height: 520 })
  await page.exposeFunction('__applyLate', (h: number) => {
    asked.push(h)
    setTimeout(() => void page.setViewportSize({ width: 520, height: h }), 100)
  })
  await page.addInitScript((v) => {
    document.addEventListener('DOMContentLoaded', () => {
      const style = document.createElement('style')
      style.id = 'grow'
      style.textContent = ".inner::after { content: ''; display: block; height: 20px; }"
      document.head.appendChild(style)
    })
    let calls = 0
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        fit_height: async (a: { height: number }) => {
          // The contents give up 20 px just after the first request, before
          // the window has taken it.
          if (++calls === 1) setTimeout(() => document.getElementById('grow')?.remove(), 50)
          await (window as unknown as { __applyLate: (h: number) => Promise<void> }).__applyLate(a.height)
          return a.height
        },
        dismiss: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  await expect.poll(() => asked.length).toBeGreaterThanOrEqual(2)
  await page.waitForTimeout(2500)
  // The first request carried the 20 px the contents then gave up; the
  // window ends at the newest request, with no ground under the contents.
  expect(asked[0]).toBeGreaterThan(asked[asked.length - 1] + 10)
  expect(await page.evaluate(() => window.innerHeight)).toBe(asked[asked.length - 1])
  await noGroundLeft(page)
})

// R3b (2026-12-06): once the sizing loop settles, the page hands innerHeight,
// overflow, and the number of corrections made to Rust for `panel-fit.json`.
test('the page reports settled innerHeight, overflow and corrections', async ({ page }) => {
  type Settled = { innerHeight: number; overflow: number; corrections: number }
  const reports: Settled[] = []
  await page.setViewportSize({ width: 520, height: 1000 })
  await page.exposeFunction('__keeps120Report', async (h: number) => {
    await page.setViewportSize({ width: 520, height: Math.max(200, h - 120) })
  })
  await page.exposeFunction('__settled', (s: Settled) => {
    reports.push(s)
  })
  await page.addInitScript((v) => {
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        fit_height: async (a: { height: number }) => {
          await (window as unknown as { __keeps120Report: (h: number) => Promise<void> }).__keeps120Report(a.height)
          return a.height
        },
        panel_fit_settled: async (a: Settled) => {
          await (window as unknown as { __settled: (s: Settled) => Promise<void> }).__settled(a)
        },
        dismiss: () => null,
      },
    })
  }, view)
  await page.goto('/')
  await expect(page.getByText('Your connection is fine')).toBeVisible()
  await expect.poll(() => reports.length, { timeout: 4000 }).toBeGreaterThanOrEqual(1)
  const last = reports[reports.length - 1]
  expect(last.innerHeight).toBe(await page.evaluate(() => window.innerHeight))
  expect(last.overflow).toBeLessThanOrEqual(1)
  expect(last.corrections).toBe(1)
})
