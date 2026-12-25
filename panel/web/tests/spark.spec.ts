import { test, expect, type Page } from '@playwright/test'

// The path, side by side (2026-09-19):
// the stops in a row, each leg's last three minutes on the line between
// them with the figure above and the leg's name below, three rows that
// line up across the whole path. The sparklines keep Nexthop's rules
// (pathspark.js): one shared scale, a gap breaks the line, an outage is one
// bar along the bottom, and the newest reading carries a dot and, while
// live, a pulsing ring, never outside the box. A leg nobody is measuring
// now is dotted and keeps its figure; the hop past a VPN is dotted in the
// mode colour with no figure at all.

const NOW = 1_789_730_000
type Point = {
  t: number
  local: number | null
  total: number | null
  wan: number | null
  loss: number | null
  vpn?: boolean
  isp?: number | null
  beyond?: number | null
  local_loss?: number | null
  total_loss?: number | null
  sig?: number | null
}
const points: Point[] = Array.from({ length: 36 }, (_, i) => {
  const t = NOW - (35 - i) * 5
  if (i === 10) return { t, local: null, total: null, wan: null, loss: null } // a gap
  if (i >= 20 && i <= 22) return { t, local: 2.1, total: null, wan: null, loss: 1 } // past the router: down
  const local = 2 + (i % 5) * 0.3 + (i === 30 ? 40 : 0)
  const wan = 5 + (i % 7) * 0.4
  return { t, local, total: local + wan, wan, loss: 0 }
})

const machine = { kind: 'machine', name: 'This machine', detail: 'wlo1 · Wi-Fi', known: true }
const router = { kind: 'router', name: 'Router', detail: '192.168.10.1', known: true }
const internet = { kind: 'internet', name: 'Internet', detail: '', known: true }
const wifi = { label: 'Wi-Fi', ms: 2.1, loss: 0, band: 'ok', down: false, series: 'local' }

const view = (over: Record<string, unknown> = {}) => ({
  platform: 'linux', history_range: '30m', history_label: 'last 30 minutes', bucket_seconds: 5, update_required: false,
  brand: 'HopSense', agent_version: '0.1.22', at: NOW, age_s: 1, tz_offset_s: 19800, provider: 'Example ISP', enrolled: true,
  index: 96, band: 'excellent', headline: 'Your connection is fine', round_trip_ms: 9.1, state: 'ok', paused: false, stale: false,
  route: [machine, router, internet],
  hops: [wifi, { label: 'Past router', ms: 4.9, loss: 0, band: 'ok', down: false, series: 'wan' }],
  pillars: [
    { name: 'Responsiveness', value: 96, band: 'ok', absent: null },
    { name: 'Reliability', value: 100, band: 'ok', absent: null },
    { name: 'Speed', value: 90, band: 'ok', absent: null },
  ],
  chart: points, chart_from: NOW - 1800, chart_to: NOW, chart_live: true, chart_legend: ['local', 'past router', ''],
  now_latency: { p50: 7.0, p95: 9.9, jitter: 1.2 }, events: [], dashboard_url: 'https://sink.example/d/x', notes: [],
  spark: points,
  ...over,
})

// The four-stop shapes: an ISP edge, and a VPN (drawing B).
const edged = points.map((p) => (p.total === null ? p : { ...p, isp: 1.5, beyond: (p.wan ?? 0) - 1.5 }))
const edgeView = (over: Record<string, unknown> = {}) =>
  view({
    route: [machine, router, { kind: 'edge', name: 'ISP edge', detail: '', known: true }, internet],
    hops: [
      wifi,
      { label: 'ISP', ms: 1.5, loss: 0, band: 'ok', down: false, series: 'isp' },
      { label: 'WAN', ms: 3.4, loss: 0, band: 'ok', down: false, series: 'beyond' },
    ],
    spark: edged,
    ...over,
  })
const tunnelled = points.map((p) => ({ ...p, vpn: true }))
const vpnView = (over: Record<string, unknown> = {}) =>
  view({
    headline: 'Past router is slow · via VPN',
    route: [machine, router, { kind: 'vpn', name: 'VPN', detail: 'partly · 3 of 5 probes', known: true }, internet],
    hops: [
      { ...wifi, label: 'LOCAL' },
      { label: 'TUNNEL', ms: 207, loss: 0, band: 'vpn', down: false, series: 'tunnel' },
      { label: 'EXIT', ms: null, loss: null, band: 'exit', down: false, series: null },
    ],
    spark: tunnelled,
    ...over,
  })

async function open(page: Page, v: object) {
  await page.addInitScript((v) => {
    Object.assign(window, {
      __HOPSENSE_PREVIEW__: {
        panel_view: () => v,
        // As the preview does: the page as tall as the window would be.
        fit_height: (a?: { height?: number }) => {
          const h = Number(a?.height ?? 0)
          if (h > 0) document.documentElement.style.setProperty('--panel-h', `${h}px`)
          return null
        },
        dismiss: () => null,
      },
    })
  }, v)
  await page.goto('/')
  await expect(page.getByText('This machine')).toBeVisible()
}

const centre = async (page: Page, selector: string) => {
  const b = await page.locator(selector).first().boundingBox()
  if (!b) throw new Error(`${selector} not laid out`)
  return b.y + b.height / 2
}

/** The three rows line up across nodes and legs: figure with icon, sparkline with name, label with detail. */
async function rowsLineUp(page: Page) {
  expect(Math.abs((await centre(page, '.route .stop .ic')) - (await centre(page, '.route .hop .fig')))).toBeLessThan(1)
  expect(Math.abs((await centre(page, '.route .stop .nm')) - (await centre(page, '.route .hop .spark, .route .hop .dotted')))).toBeLessThan(1)
  expect(Math.abs((await centre(page, '.route .stop .sub')) - (await centre(page, '.route .hop .lg')))).toBeLessThan(1)
}

/** Nothing outside the box: every mark of every sparkline, the ring included. */
async function marksInside(page: Page) {
  const sparks = page.getByTestId('spark')
  for (let i = 0; i < (await sparks.count()); i++) {
    const box = await sparks.nth(i).boundingBox()
    if (!box) throw new Error('not laid out')
    for (const el of await sparks.nth(i).locator('path, rect, circle').all()) {
      const b = await el.boundingBox()
      if (!b) continue
      expect(b.x).toBeGreaterThanOrEqual(box.x - 0.5)
      expect(b.y).toBeGreaterThanOrEqual(box.y - 0.5)
      expect(b.x + b.width).toBeLessThanOrEqual(box.x + box.width + 0.5)
      expect(b.y + b.height).toBeLessThanOrEqual(box.y + box.height + 0.5)
    }
  }
}

async function nodeWidths(page: Page, want: number) {
  for (const stop of await page.locator('.route .stop').all()) {
    const b = await stop.boundingBox()
    expect(Math.round(b?.width ?? 0)).toBe(want)
  }
}

test('three stops side by side, each leg its last three minutes with the newest point pulsing', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'no-preference' })
  await open(page, view())
  await expect(page.locator('.route .stop .nm')).toHaveText(['This machine', 'Router', 'Internet'])
  await expect(page.locator('.route .hop .lg')).toHaveText(['Wi-Fi', 'Past router'])
  await expect(page.locator('.route .hop .ms')).toHaveText(['2.1 ms', '4.9 ms'])
  const sparks = page.getByTestId('spark')
  await expect(sparks).toHaveCount(2)
  await expect(page.locator('.route .bar, .route .rail, .route .dotted')).toHaveCount(0)
  // Wi-Fi: broken once by the gap, and the 42 ms point at slot 30 drawn in
  // its own colour, so the second run is green, amber, green: four strokes
  // (each point keeps its own band, 2026-09-23). Past the router: broken by
  // the gap and the outage, which is one bar, not three ticks.
  await expect(sparks.nth(0).locator('[data-spark-line]')).toHaveCount(4)
  await expect(
    sparks.nth(0).locator('[data-spark-line]').evaluateAll((els) => els.map((e) => e.getAttribute('class'))),
  ).resolves.toEqual(['ok', 'ok', 'warn', 'ok'])
  await expect(sparks.nth(1).locator('[data-spark-down]')).toHaveCount(1)
  await expect(sparks.nth(1).locator('[data-spark-line]')).toHaveCount(3)
  for (const i of [0, 1]) {
    const ring = sparks.nth(i).locator('[data-spark-ring]')
    await expect(ring).toHaveCount(1)
    expect(await ring.evaluate((e) => getComputedStyle(e).animationName)).toBe('spark-ring')
  }
  await nodeWidths(page, 84)
  await rowsLineUp(page)
  await marksInside(page)
  await page.locator('.route').screenshot({ path: 'test-results/route-plain.png' })
  await page.locator('.panel').screenshot({ path: 'test-results/panel-plain-light.png' })
  await page.emulateMedia({ colorScheme: 'dark' })
  await page.locator('.panel').screenshot({ path: 'test-results/panel-plain-dark.png' })
})

// The sparkline is taller than the row it sits on (38 px since 2026-09-25),
// so its box reaches into the figure's row and the label's. Nothing drawn
// in it may: an outage bar sat on the label's capitals (2026-10-14, "the
// red line ... is bumping into the label wifi and past router").
test('no line or outage bar runs into a leg\'s figure or its label', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' })
  // An outage in the past, and one still on: the newest slot down carries its ring on the bar.
  const outages = (ps: Point[], at: number[]) => ps.map((p, i) => (at.includes(i) ? { ...p, local: null, total: null, wan: null, isp: null, beyond: null, loss: 1 } : p))
  // The VPN's legs are the narrowest, and there a live outage's ring, at its
  // widest and faintest, reaches the corner of TUNNEL's line box above the
  // capitals; clearing it would take a 34 px row. Its bars and lines are held.
  const views = [[8, 9], [33, 34, 35]].flatMap((at) => [
    { v: view({ spark: outages(points, at) }), ring: true },
    { v: edgeView({ spark: outages(edged, at) }), ring: true },
    { v: vpnView({ spark: outages(tunnelled, at) }), ring: false },
  ])
  for (const { v, ring } of views) {
    await open(page, v)
    const hops = page.locator('.route .hop')
    for (let i = 0; i < (await hops.count()); i++) {
      const hop = hops.nth(i)
      // The hop past a VPN has no figure at all.
      const words = await Promise.all((await hop.locator('.ms, .lg').all()).map((w) => w.boundingBox()))
      const marks = `[data-spark-down], [data-spark-line], [data-spark-area]${ring ? ', [data-spark-ring]' : ''}`
      for (const el of await hop.locator(marks).all()) {
        const b = await el.boundingBox()
        if (!b) continue
        for (const w of words) {
          if (!w) continue
          const apart = b.x + b.width <= w.x + 0.5 || w.x + w.width <= b.x + 0.5 || b.y + b.height <= w.y + 0.5 || w.y + w.height <= b.y + 0.5
          expect(apart, `${await hop.getAttribute('data-leg')}: ${JSON.stringify(b)} against ${JSON.stringify(w)}`).toBe(true)
        }
      }
    }
    await expect(page.locator('[data-spark-down]')).not.toHaveCount(0)
  }
  await page.locator('.route').screenshot({ path: 'test-results/route-outage-clear.png' })
})

// A Wi-Fi at 2.8 ms that lost 3.9 % of its packets was green (2026-10-14,
// design/wifi-loss.md). The agent colours the near leg by its loss
// too and says why on hover; the other legs keep their own colour and no hover.
test('the near leg wears its loss and says why on hover', async ({ page }) => {
  const title = '3.9% of packets lost in the last 10 minutes'
  await open(page, view({ hops: [{ ...wifi, ms: 2.8, band: 'bad', title }, { label: 'Past router', ms: 4.9, loss: 0, band: 'ok', down: false, series: 'wan' }] }))
  const figures = page.locator('.route .hop .ms')
  await expect(figures.nth(0)).toHaveClass(/\bbad\b/)
  await expect(figures.nth(0)).toHaveAttribute('title', title)
  await expect(figures.nth(1)).toHaveClass(/\bok\b/)
  await expect(figures.nth(1)).not.toHaveAttribute('title')
  await expect(page.locator('[data-leg-loss]')).toHaveCount(1)
})

test('without motion the ring holds still', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' })
  await open(page, view())
  const ring = page.getByTestId('spark').first().locator('[data-spark-ring]')
  expect(await ring.evaluate((e) => getComputedStyle(e).animationName)).toBe('none')
})

test('a stale snapshot draws no line and no pulse: each leg dotted, its figure kept', async ({ page }) => {
  await open(page, view({ stale: true, spark: [] }))
  await expect(page.locator('[data-spark-ring]')).toHaveCount(0)
  await expect(page.locator('[data-spark-line]')).toHaveCount(0)
  await expect(page.locator('[data-route-dotted="none"]')).toHaveCount(2)
  await expect(page.locator('.route .hop .ms')).toHaveText(['2.1 ms', '4.9 ms'])
  await rowsLineUp(page)
  await page.locator('.route').screenshot({ path: 'test-results/route-stale.png' })
})

// Nothing sent on a leg in the last three minutes — 36 gaps — is the same
// dotted line as no series at all, with the figure kept: an empty
// sparkline would leave the connector blank, and a blank connector reads
// as a broken path.
test('a leg with nothing sent for three minutes is dotted, not blank', async ({ page }) => {
  const silent = points.map((p) => ({ ...p, local: null, total: null, wan: null, loss: null }))
  await open(page, view({ spark: silent, hops: [{ ...wifi, ms: null, band: 'none' }, { label: 'Past router', ms: null, loss: null, band: 'none', down: false, series: 'wan' }] }))
  await expect(page.getByTestId('spark')).toHaveCount(0)
  await expect(page.locator('[data-route-dotted="none"]')).toHaveCount(2)
  await expect(page.locator('.route .hop .ms')).toHaveText(['—', '—'])
  await rowsLineUp(page)
})

// A router this machine refuses to probe (macOS without Local Network
// permission) sends nothing while the internet answers. Since 2026-09-19
// the point says which leg sent (its own loss, absent where it sent
// nothing): the Wi-Fi leg is a leg nobody measures, dotted, and nothing is
// drawn as the router's outage. The leg past the router cannot be split
// without a router figure, so it is dotted too.
const unmeasured = [{ ...wifi, ms: null, band: 'none' }, { label: 'Past router', ms: null, loss: null, band: 'none', down: false, series: 'wan' }]
test('a refused router is a leg nobody measures, never an outage', async ({ page }) => {
  const refused = points.map((p, i) => ({ t: p.t, local: null, wan: null, total: 9 + (i % 7) * 0.3, loss: 0, local_loss: null, total_loss: 0 }))
  await open(page, view({ spark: refused, hops: unmeasured }))
  await expect(page.locator('[data-spark-down]')).toHaveCount(0)
  await expect(page.getByTestId('spark')).toHaveCount(0)
  await expect(page.locator('[data-route-dotted="none"]')).toHaveCount(2)
  await expect(page.locator('.route .hop .ms')).toHaveText(['—', '—'])
  await rowsLineUp(page)
})

// The same points from an agent older than 2026-09-19 carry only the
// pooled loss, which cannot tell a silent router from a lost one: for
// them the pooled rule stands, and it draws the router down.
test("an older agent's points keep the pooled rule", async ({ page }) => {
  const pooled = points.map((p, i) => ({ t: p.t, local: null, wan: null, total: 9 + (i % 7) * 0.3, loss: 0 }))
  await open(page, view({ spark: pooled, hops: unmeasured }))
  const sparks = page.getByTestId('spark')
  await expect(sparks).toHaveCount(1)
  await expect(sparks.first().locator('[data-spark-down]')).toHaveCount(1)
  await expect(page.locator('[data-route-dotted="none"]')).toHaveCount(1)
})

// Either side of an ISP edge (HopSense's own; Nexthop has no edge): four
// stops, both legs past the router with a line each on the shared scale,
// and the outage on the leg past the edge, the one the path marks down.
test('an ISP edge is four stops, the ISP and the leg past it a line each', async ({ page }) => {
  await open(page, edgeView())
  await expect(page.locator('.route .stop .nm')).toHaveText(['This machine', 'Router', 'ISP edge', 'Internet'])
  const sparks = page.getByTestId('spark')
  await expect(sparks).toHaveCount(3)
  await expect(page.locator('.route .dotted')).toHaveCount(0)
  await expect(sparks.nth(1).locator('[data-spark-down]')).toHaveCount(0)
  await expect(sparks.nth(2).locator('[data-spark-down]')).toHaveCount(1)
  await nodeWidths(page, 72)
  await rowsLineUp(page)
  await marksInside(page)
  await page.locator('.route').screenshot({ path: 'test-results/route-edge.png' })
  await page.locator('.panel').screenshot({ path: 'test-results/panel-edge.png' })
  // An agent that writes no edge values: those legs are unmeasured, not
  // an empty line. (Without the outage, which an older agent still
  // records past the router and which would be drawn on the leg past
  // the edge as the one thing known about it.)
  await open(page, edgeView({ spark: points.filter((p) => p.loss !== 1) }))
  await expect(page.getByTestId('spark')).toHaveCount(1)
  await expect(page.locator('[data-route-dotted="none"]')).toHaveCount(2)
  await expect(page.locator('.route .hop .ms')).toHaveText(['2.1 ms', '1.5 ms', '3.4 ms'])
})

// Drawing B: this machine → router → VPN → internet. The tunnel's leg in
// the mode colour, the VPN's stop tinted, and the hop past it dotted with
// no figure at all, because nothing measures it apart from the tunnel.
test('a VPN is its own stop, the tunnel a line in the mode colour, the exit dotted with no figure', async ({ page }) => {
  await open(page, vpnView())
  await expect(page.locator('.route .stop .nm')).toHaveText(['This machine', 'Router', 'VPN', 'Internet'])
  await expect(page.locator('.route .hop .lg')).toHaveText(['LOCAL', 'TUNNEL', 'EXIT'])
  await expect(page.getByTestId('spark')).toHaveCount(2)
  const exit = page.locator('.route .hop').nth(2)
  await expect(exit.locator('.ms')).toHaveCount(0)
  await expect(exit.locator('[data-route-dotted="exit"]')).toHaveCount(1)
  const mode = await page.locator('.route .stop.vpn .nm').evaluate((e) => getComputedStyle(e).color)
  const tunnelFigure = await page.locator('.route .hop').nth(1).locator('.ms').evaluate((e) => getComputedStyle(e).color)
  const okFigure = await page.locator('.route .hop').nth(0).locator('.ms').evaluate((e) => getComputedStyle(e).color)
  expect(tunnelFigure).toBe(mode)
  expect(okFigure).not.toBe(mode)
  await expect(page.locator('.route .hop .lg.vpn')).toHaveText('TUNNEL')
  await expect(page.getByTestId('spark').nth(1).locator('[data-spark-line]').first()).toHaveClass('vpn')
  // A partial scope's detail fits its 72 px node, elided rather than overflowing.
  const detail = page.locator('.route .stop.vpn .sub')
  await expect(detail).toHaveText('partly · 3 of 5 probes')
  expect((await detail.boundingBox())?.width ?? 999).toBeLessThanOrEqual(72)
  expect(await detail.evaluate((e) => getComputedStyle(e).textOverflow)).toBe('ellipsis')
  await nodeWidths(page, 72)
  await rowsLineUp(page)
  await marksInside(page)
  await page.locator('.route').screenshot({ path: 'test-results/route-vpn.png' })
  await page.locator('.panel').screenshot({ path: 'test-results/panel-vpn.png' })
})

test('a tunnel that is down says so in place of its figure, the outage on its line', async ({ page }) => {
  const last = tunnelled.map((p, i) => (i >= 30 ? { ...p, total: null, wan: null, loss: 1 } : p))
  await open(
    page,
    vpnView({
      state: 'tunnel-down',
      headline: 'The VPN is not answering',
      path_note: 'Down 3 min. The router answers; the VPN tunnel does not. Charged to this connection, not to your ISP.',
      hops: [
        { ...wifi, label: 'LOCAL' },
        { label: 'TUNNEL', ms: 207, loss: 1, band: 'vpn', down: true, series: 'tunnel' },
        { label: 'EXIT', ms: null, loss: null, band: 'exit', down: false, series: null },
      ],
      spark: last,
    }),
  )
  const tunnel = page.locator('.route .hop').nth(1)
  await expect(tunnel.locator('.down')).toHaveText('down')
  await expect(tunnel.locator('.ms')).toHaveCount(0)
  const spark = page.getByTestId('spark').nth(1)
  // The earlier blip and the outage now: two bars, the second ending at the newest slot.
  await expect(spark.locator('[data-spark-down]')).toHaveCount(2)
  await expect(spark.locator('[data-spark-last="down"]')).toHaveCount(1)
  await expect(page.locator('.route .stop.vpn')).toHaveCount(1)
  await expect(page.locator('[data-route-dotted="exit"]')).toHaveCount(1)
  // Whose outage it is, directly under the path, in the tunnel's own colour.
  const note = page.locator('.route .path-note')
  await expect(note).toHaveText(/^Down 3 min\. The router answers; the VPN tunnel does not\./)
  await expect(note).toHaveAttribute('data-path-note', 'tunnel')
  const chain = await page.locator('.route .chain').boundingBox()
  const n = await note.boundingBox()
  if (!chain || !n) throw new Error('not laid out')
  expect(n.y).toBeGreaterThanOrEqual(chain.y + chain.height - 1)
  const noteColour = await note.evaluate((e) => getComputedStyle(e).color)
  const vpnStop = await page.locator('.route .stop.vpn .nm').evaluate((e) => getComputedStyle(e).color)
  expect(noteColour).toBe(vpnStop)
  await rowsLineUp(page)
  await marksInside(page)
  await page.locator('.route').screenshot({ path: 'test-results/route-tunnel-down.png' })
  await page.locator('.panel').screenshot({ path: 'test-results/panel-tunnel-down.png' })
})

// On a phone hotspot the middle stop is the phone, its detail empty (the
// phone's address is a constant), and nothing on the path says ISP: the
// phone's mobile connection is not the line's.
test('a phone hotspot is a phone stop with one leg past it, and no ISP anywhere', async ({ page }) => {
  await open(
    page,
    view({
      route: [machine, { kind: 'phone', name: 'Phone hotspot', detail: '', known: true }, internet],
      hops: [wifi, { label: 'Past phone', ms: 4.9, loss: 0, band: 'ok', down: false, series: 'wan' }],
    }),
  )
  await expect(page.locator('.route .stop .nm')).toHaveText(['This machine', 'Phone hotspot', 'Internet'])
  await expect(page.locator('[data-route-icon="phone"]')).toHaveCount(1)
  await expect(page.locator('.route .hop .lg')).toHaveText(['Wi-Fi', 'Past phone'])
  await expect(page.locator('.route')).not.toContainText(/\bISP\b/i)
  await expect(page.getByTestId('spark')).toHaveCount(2)
  await nodeWidths(page, 84)
  await rowsLineUp(page)
  await page.locator('.route').screenshot({ path: 'test-results/route-tether.png' })
  await page.locator('.panel').screenshot({ path: 'test-results/panel-tether.png' })
})

// Name lookups failing (design/dns.md): every leg
// answers and is drawn answering; the path marks nothing. The words are
// the headline's and, since 2026-09-19, a line directly under the path in
// the warn tone: a note at the bottom sat 330 px below a healthy path.
test('while name lookups fail the path marks nothing and says why beneath it', async ({ page }) => {
  await open(
    page,
    view({
      index: 95,
      headline: "Name lookups failing since 19:15: most websites won't open",
      path_note:
        "Name lookups have been failing for 3 min. The router and the internet still answer, so most websites won't open until names resolve again.",
    }),
  )
  const note = page.locator('.route .path-note')
  await expect(note).toHaveText(/^Name lookups have been failing for 3 min\./)
  // Under the path's chain and above the pillars, in the warn tone.
  const chain = await page.locator('.route .chain').boundingBox()
  const n = await note.boundingBox()
  const pillars = await page.locator('.pillars').boundingBox()
  if (!chain || !n || !pillars) throw new Error('not laid out')
  expect(n.y).toBeGreaterThanOrEqual(chain.y + chain.height - 1)
  expect(n.y + n.height).toBeLessThanOrEqual(pillars.y + 1)
  const warn = await note.evaluate((e) => getComputedStyle(e).color)
  const ok = await page.locator('.route .hop .ms.ok').first().evaluate((e) => getComputedStyle(e).color)
  expect(warn).not.toBe(ok)
  await expect(page.locator('.route .down')).toHaveCount(0)
  await expect(page.locator('.route .hop .ms')).toHaveText(['2.1 ms', '4.9 ms'])
  await expect(page.locator('.route .hop .ms.ok')).toHaveCount(2)
  await expect(page.getByText('Name lookups failing since 19:15')).toBeVisible()
  await expect(page.locator('[data-path-note-info]')).toHaveCount(0)
  await page.locator('.panel').screenshot({ path: 'test-results/panel-dns.png' })
})

// Which DNS server fails (2026-11-04): the headline and the note name the
// machine's own server, and the public servers that answer sit behind the
// note's (i), shown on a click and never before.
test('while names fail the note names whose DNS server, and its (i) the public ones', async ({ page }) => {
  await open(
    page,
    view({
      index: 95,
      headline: "Your VPN's DNS server isn't answering: most websites won't open",
      path_note:
        "Your VPN's DNS server (10.10.8.1) hasn't answered for 3 min. The router and the internet still answer, so most websites won't open until it does.",
      path_note_tip: ['Public DNS answers from this computer: 1.1.1.1, 8.8.8.8.', '10.10.8.1 is reached through the VPN (utun4).'],
    }),
  )
  const note = page.locator('.route .path-note')
  await expect(note).toHaveText(/^Your VPN's DNS server \(10\.10\.8\.1\) hasn't answered for 3 min\./)
  await expect(page.getByText('1.1.1.1')).toHaveCount(0)
  const info = note.getByRole('button', { name: 'The details' })
  await expect(info).toHaveAttribute('aria-expanded', 'false')
  await info.click()
  await expect(info).toHaveAttribute('aria-expanded', 'true')
  await expect(page.locator('[data-path-note-tip] div')).toHaveText([
    'Public DNS answers from this computer: 1.1.1.1, 8.8.8.8.',
    '10.10.8.1 is reached through the VPN (utun4).',
  ])
  // Under the note and above the pillars.
  const n = await note.boundingBox()
  const tip = await page.locator('[data-path-note-tip]').boundingBox()
  const pillars = await page.locator('.pillars').boundingBox()
  if (!n || !tip || !pillars) throw new Error('not laid out')
  expect(tip.y).toBeGreaterThanOrEqual(n.y + n.height - 1)
  expect(tip.y + tip.height).toBeLessThanOrEqual(pillars.y + 1)
  await page.locator('.panel').screenshot({ path: 'test-results/panel-dns-cause.png' })
  await info.click()
  await expect(page.locator('[data-path-note-tip]')).toHaveCount(0)
})

// A sign-in page answering for the internet (design/sign-in-pages.md):
// the legs draw what was measured, which is the page's, and the path marks
// nothing; the notice takes the lookup line's place under the path, and the
// index and Reliability read withheld with the spec's reason, on the index
// where a pillar's reason goes.
test('while a sign-in page answers the path marks nothing, says so beneath it, and the index says why it is withheld', async ({ page }) => {
  const reason = 'withheld: a sign-in page answered our probes, not the internet'
  await open(
    page,
    view({
      state: 'captive',
      index: null,
      band: null,
      index_absent: reason,
      headline: 'Sign-in required since 19:15: this network answers for the internet',
      path_note:
        "This network wants you to sign in. Something here has been answering for the internet for 3 min, so these figures are the sign-in page's, not your connection's; they will count again once you are signed in.",
      pillars: [
        { name: 'Responsiveness', value: 96, band: 'ok', absent: null },
        { name: 'Reliability', value: null, band: 'none', absent: reason },
        { name: 'Speed', value: 90, band: 'ok', absent: null },
      ],
      events: [{ ts: NOW - 190, kind: 'captive', severity: 'warn', leg: '', text: 'A sign-in page answered for the internet' }],
    }),
  )
  const note = page.locator('.route .path-note')
  await expect(note).toHaveText(/^This network wants you to sign in\. Something here has been answering for the internet for 3 min/)
  // Under the path's chain and above the pillars, in the warn tone.
  const chain = await page.locator('.route .chain').boundingBox()
  const n = await note.boundingBox()
  const pillars = await page.locator('.pillars').boundingBox()
  if (!chain || !n || !pillars) throw new Error('not laid out')
  expect(n.y).toBeGreaterThanOrEqual(chain.y + chain.height - 1)
  expect(n.y + n.height).toBeLessThanOrEqual(pillars.y + 1)
  const warn = await note.evaluate((e) => getComputedStyle(e).color)
  const ok = await page.locator('.route .hop .ms.ok').first().evaluate((e) => getComputedStyle(e).color)
  expect(warn).not.toBe(ok)
  await expect(page.locator('.route .down')).toHaveCount(0)
  await expect(page.locator('.route .hop .ms')).toHaveText(['2.1 ms', '4.9 ms'])
  await expect(page.locator('.route .hop .ms.ok')).toHaveCount(2)
  // Withheld, and why: the same words on the index and on Reliability.
  await expect(page.locator('.head .idx')).toHaveText('—')
  const indexWhy = page.locator('.head .why')
  await expect(indexWhy).toBeVisible()
  await expect(indexWhy).toHaveText(reason)
  const reliability = page.locator('.pillar').filter({ hasText: 'Reliability' })
  await expect(reliability.locator('.v')).toHaveText('—')
  await expect(reliability.locator('.why')).toHaveText(reason)
  await expect(page.getByText('Sign-in required since 19:15')).toBeVisible()
  await page.locator('.panel').screenshot({ path: 'test-results/panel-captive.png' })
})

// The Wi-Fi link under the chain (2026-09-19): a row of facts, the signal in
// its zone's colour with the matching glyph, above any notice; nothing on a
// wire.
const wifiLink = { band: '5 GHz', channel: 36, width_mhz: 80, rssi_dbm: -54, signal: 'good', tx_rate_mbps: 866, generation: 'Wi-Fi 5' }

test('on Wi-Fi the path carries the link as a row of facts, the signal in its colour', async ({ page }) => {
  await open(page, view({ link: wifiLink }))
  const facts = page.locator('.route .link .fact')
  await expect(facts).toHaveCount(4)
  await expect(facts.nth(0).locator('.k')).toHaveText('Signal · good')
  await expect(facts.nth(0).locator('.v')).toHaveText('−54 dBm')
  await expect(facts.nth(0).locator('svg')).toHaveCount(1)
  await expect(facts.nth(1).locator('.v')).toHaveText('5 GHz · ch 36 · 80 MHz')
  await expect(facts.nth(2).locator('.v')).toHaveText('866 Mbps')
  await expect(facts.nth(3).locator('.v')).toHaveText('Wi-Fi 5')
  // The signal wears the same green as a good leg's figure.
  const signal = await facts.nth(0).locator('.v').evaluate((e) => getComputedStyle(e).color)
  const okLeg = await page.locator('.route .hop .ms.ok').first().evaluate((e) => getComputedStyle(e).color)
  expect(signal).toBe(okLeg)
  const chain = await page.locator('.route .chain').boundingBox()
  const row = await page.locator('.route .link').boundingBox()
  if (!chain || !row) throw new Error('not laid out')
  expect(row.y).toBeGreaterThanOrEqual(chain.y + chain.height - 1)
  await page.locator('.route').screenshot({ path: 'test-results/route-wifi.png' })
})

test('a weak signal wears red, and a link with only a signal reading shows one fact', async ({ page }) => {
  await open(page, view({ link: { rssi_dbm: -80, signal: 'weak' } }))
  const facts = page.locator('.route .link .fact')
  await expect(facts).toHaveCount(1)
  await expect(facts.nth(0).locator('.k')).toHaveText('Signal · weak')
  const signal = await facts.nth(0).locator('.v').evaluate((e) => getComputedStyle(e).color)
  const okLeg = await page.locator('.route .hop .ms.ok').first().evaluate((e) => getComputedStyle(e).color)
  expect(signal).not.toBe(okLeg)
  await expect(page.locator('.route .link[data-path-link="weak"]')).toHaveCount(1)
})

test('on a wire the path has no link row', async ({ page }) => {
  await open(page, view())
  await expect(page.locator('.route .link')).toHaveCount(0)
})

// Each point keeps its own colour (2026-09-23). Nexthop colours a whole run
// by its newest point, so two slow points in the past were painted green the
// moment fast ones followed them, and a panel read on a live laptop showed an
// orange stretch turn green a few seconds later.
test('a slow point in the past keeps its own colour when fast ones follow it', async ({ page }) => {
  const shape: Point[] = Array.from({ length: 36 }, (_, i) => {
    const t = NOW - (35 - i) * 5
    const wan = i === 10 || i === 11 ? 30 : 6
    return { t, local: 2, total: 2 + wan, wan, loss: 0, local_loss: 0, total_loss: 0 }
  })
  await open(page, view({ spark: shape, chart: shape }))
  const bands = await page
    .locator('.route .hop')
    .nth(1)
    .locator('[data-spark-line]')
    .evaluateAll((els) => els.map((e) => e.getAttribute('class')))
  expect(bands).toEqual(['ok', 'warn', 'ok'])
  await marksInside(page)
})

// Each pillar says the window it covers (scoring-review 20/21, 2026-09-23):
// Responsiveness is the latest minute, which the index is built from, and
// Reliability the day. "Live" read as the last seconds.
test('each pillar says the window it covers', async ({ page }) => {
  await open(page, view())
  await expect(page.locator('.pillar').filter({ hasText: 'Responsiveness' }).locator('.period')).toHaveText('now')
  await expect(page.locator('.pillar').filter({ hasText: 'Reliability' }).locator('.period')).toHaveText('24 h')
})

// Fewer words (decided 2026-09-24): on 2.4 GHz with
// the rate fallen since, the Band fact itself turns amber and says for how
// long, the reason on hover; no paragraph under the chart, and an empty
// events list says nothing.
test('the band move is a mark on the Band fact, and an empty list says nothing', async ({ page }) => {
  await open(page, view({ link: { ...wifiLink, band: '2.4 GHz', channel: 6, width_mhz: 20 }, band_flag: { since: '23 h', title: 'Slower, more crowded band; the link rate fell 8 times since. Speed is measured on it.' }, events: [], notes: [] }))
  const band = page.locator('[data-band-flag]')
  await expect(band).toHaveCount(1)
  await expect(band.locator('.k')).toHaveText('Band · 23 h')
  await expect(band).toHaveAttribute('title', /Slower, more crowded band/)
  await expect(page.locator('.events .empty')).toHaveCount(0)
  await expect(page.locator('.chart-note')).toHaveCount(0)
  await page.locator('.panel').screenshot({ path: 'test-results/panel-fewer-words.png' })
})

// 2026-09-25: the round trip went from 3–4 ms to 43 and the sparkline
// barely moved. At 18 px the plot was 5 px and the 42 ms point moved
// the line 4 px; the sparkline is now 38 px with the area under the line
// filled, so the same point rises most of the way up.
test('a jump from a few ms to forty rises most of the sparkline, with the area under it filled', async ({ page }) => {
  await open(page, view())
  const wifi = page.getByTestId('spark').nth(0)
  const svg = wifi.locator('svg')
  expect(await svg.getAttribute('height')).toBe('38')
  // One area per stroke, in the stroke's own band.
  await expect(wifi.locator('[data-spark-area]')).toHaveCount(4)
  await expect(
    wifi.locator('[data-spark-area]').evaluateAll((els) => els.map((e) => e.getAttribute('class'))),
  ).resolves.toEqual(['area ok', 'area ok', 'area warn', 'area ok'])
  // The line spans most of the sparkline: from the floor near 2 ms to the
  // 42 ms point on the 50 ms scale (it was 4 px of an 18 px box).
  const box = await svg.boundingBox()
  if (!box) throw new Error('not laid out')
  let top = Infinity
  let bottom = -Infinity
  for (const el of await wifi.locator('[data-spark-line]').all()) {
    const b = await el.boundingBox()
    if (!b) continue
    top = Math.min(top, b.y)
    bottom = Math.max(bottom, b.y + b.height)
  }
  expect(bottom - top).toBeGreaterThan(box.height * 0.45)
  await marksInside(page)
})

// The Wi-Fi signal under the Wi-Fi leg (2026-09-28), from a MacBook Air's
// morning: strong, an 8 s gap, a roam to a farther mesh node, weak. One bar a
// reading on the sparkline's own positions, the zones' colours on a fixed
// scale, the roam marked where it happened, and the facts row still one line.
const roamed: Point[] = points.map((p, i) => ({ ...p, sig: i < 22 ? -42 : i < 24 ? null : i % 3 === 0 ? -76 : -73 }))
const roamMark = {
  ts: NOW - (35 - 24) * 5 - 1,
  kind: 'roam',
  severity: 'info',
  leg: 'local',
  text: 'Roamed to another access point · 8 s gap · channel 149 → 36 · −42 → −73 dBm',
}
const fairLink = { ...wifiLink, rssi_dbm: -73, signal: 'fair' }

async function oneLine(page: Page) {
  const tops = await page.locator('.route .link .fact').evaluateAll((els) => els.map((e) => Math.round(e.getBoundingClientRect().top)))
  expect(new Set(tops).size, `facts on ${JSON.stringify(tops)}`).toBe(1)
}

async function stripInside(page: Page) {
  const box = await page.getByTestId('signal-strip').boundingBox()
  if (!box) throw new Error('no strip')
  for (const el of await page.getByTestId('signal-strip').locator('rect, line').all()) {
    const b = await el.boundingBox()
    if (!b) continue
    expect(b.x).toBeGreaterThanOrEqual(box.x - 0.5)
    expect(b.x + b.width).toBeLessThanOrEqual(box.x + box.width + 0.5)
    expect(b.y).toBeGreaterThanOrEqual(box.y - 0.5)
    expect(b.y + b.height).toBeLessThanOrEqual(box.y + box.height + 0.5)
  }
}

test('the signal sits under the Wi-Fi leg, one bar a reading on the sparkline\'s own points', async ({ page }) => {
  await open(page, view({ link: fairLink, spark: roamed, spark_marks: [roamMark] }))
  const strip = page.getByTestId('signal-strip')
  await expect(strip).toHaveCount(1)
  const bars = strip.locator('rect[data-signal-bar]')
  await expect(bars).toHaveCount(34)
  // Each bar in its reading's zone; nothing where there was no reading.
  expect(await bars.first().getAttribute('class')).toBe('ok')
  expect(await bars.nth(22).getAttribute('class')).toBe('bad')
  expect(await bars.last().getAttribute('data-signal-bar')).toBe('-73')
  expect(await bars.last().getAttribute('class')).toContain('warn')
  // Under the Wi-Fi leg's sparkline, at its width, and the newest bar under
  // the newest point.
  const wifiSpark = page.getByTestId('spark').nth(0)
  const sb = await strip.locator('svg').boundingBox()
  const wb = await wifiSpark.locator('svg').boundingBox()
  if (!sb || !wb) throw new Error('not laid out')
  expect(Math.abs(sb.x - wb.x)).toBeLessThanOrEqual(0.5)
  expect(Math.abs(sb.width - wb.width)).toBeLessThanOrEqual(0.5)
  const lastBar = await bars.last().boundingBox()
  const lastDot = await wifiSpark.locator('circle.dot').boundingBox()
  if (!lastBar || !lastDot) throw new Error('not laid out')
  expect(Math.abs(lastBar.x + lastBar.width / 2 - (lastDot.x + lastDot.width / 2))).toBeLessThanOrEqual(0.5)
  // The roam, where it happened, in the event's own words.
  const mark = strip.locator('[data-signal-mark="roam"]')
  await expect(mark).toHaveCount(1)
  await expect(mark.locator('title')).toHaveText(/Roamed to another access point/)
  const markBox = await mark.locator('line').boundingBox()
  const beforeRoam = await bars.nth(21).boundingBox()
  const afterRoam = await bars.nth(22).boundingBox()
  if (!markBox || !beforeRoam || !afterRoam) throw new Error('not laid out')
  expect(markBox.x).toBeGreaterThan(beforeRoam.x + beforeRoam.width)
  expect(markBox.x).toBeLessThan(afterRoam.x)
  // The facts: on one line, the channel width in the Band fact's hover.
  await oneLine(page)
  const band = page.locator('.route .link .fact').nth(1)
  await expect(band.locator('.v')).toHaveText('5 GHz · ch 36')
  await expect(band).toHaveAttribute('title', /80 MHz/)
  await expect(page.locator('.route .link.on-path[data-path-link="fair"]')).toHaveCount(1)
  await stripInside(page)
  await page.locator('.route').screenshot({ path: 'test-results/route-signal.png' })
})

test('the bars stand on a fixed scale, the same on every machine', async ({ page }) => {
  await open(page, view({ link: fairLink, spark: roamed }))
  const bars = page.getByTestId('signal-strip').locator('rect[data-signal-bar]')
  const strong = await bars.first().boundingBox()
  const weak = await bars.nth(22).boundingBox()
  if (!strong || !weak) throw new Error('not laid out')
  // −42 dBm is 0.8 of the way from −90 to −30, −76 is 0.23: 11.2 px and 3.3.
  expect(strong.height).toBeCloseTo(11.2, 0)
  expect(weak.height).toBeCloseTo(3.27, 0)
})

test('with four stops the strip keeps to the Wi-Fi leg and the facts to one line', async ({ page }) => {
  const edgedRoam = edged.map((p, i) => ({ ...p, sig: roamed[i].sig }))
  await open(page, edgeView({ link: fairLink, spark: edgedRoam, spark_marks: [roamMark] }))
  const sb = await page.getByTestId('signal-strip').locator('svg').boundingBox()
  const wb = await page.getByTestId('spark').nth(0).locator('svg').boundingBox()
  if (!sb || !wb) throw new Error('not laid out')
  expect(Math.abs(sb.x - wb.x)).toBeLessThanOrEqual(0.5)
  expect(Math.abs(sb.width - wb.width)).toBeLessThanOrEqual(0.5)
  await oneLine(page)
  await stripInside(page)
  await page.locator('.route').screenshot({ path: 'test-results/route-signal-edge.png' })
})

test('without a signal history the row is as it was', async ({ page }) => {
  await open(page, view({ link: wifiLink }))
  await expect(page.getByTestId('signal-strip')).toHaveCount(0)
  await expect(page.locator('.route .link.on-path')).toHaveCount(0)
  await expect(page.locator('.route .link .fact').nth(1).locator('.v')).toHaveText('5 GHz · ch 36 · 80 MHz')
})

test('the newest bar pulses only while live, and holds still for reduced motion', async ({ page }) => {
  await open(page, view({ link: fairLink, spark: roamed }))
  const newest = page.getByTestId('signal-strip').locator('rect[data-signal-bar]').last()
  await expect(newest).toHaveClass(/now/)
  expect(await newest.evaluate((e) => getComputedStyle(e).animationName)).toBe('sig-now')
  await page.emulateMedia({ reducedMotion: 'reduce' })
  expect(await newest.evaluate((e) => getComputedStyle(e).animationName)).toBe('none')
})

test('a stale snapshot draws no pulse', async ({ page }) => {
  await open(page, view({ link: fairLink, spark: roamed, stale: true }))
  await expect(page.getByTestId('signal-strip').locator('rect.now')).toHaveCount(0)
})
