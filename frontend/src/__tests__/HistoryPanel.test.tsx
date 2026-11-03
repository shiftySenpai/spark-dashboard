import { afterEach, beforeEach, expect, it, vi } from 'vitest'
import { render, screen, waitFor } from '@testing-library/react'
import { HistoryPanel } from '@/components/grid/panels/HistoryPanel'
import type { DashboardPanel } from '@/lib/dashboard/schema'

/** The panel needs only its id: the history choices are browser-local, so the
 *  document carries nothing this component reads (ADR 0007). */
const panel = {
  id: 'history-1',
  type: 'history',
  geometry: { x: 0, y: 0, w: 6, h: 4 },
  binding: { kind: 'follow' },
  window: '5m',
} satisfies DashboardPanel

const localStatus = {
  store_enabled: true,
  events_enabled: false,
  store_rows: 86_400,
  store_bytes: 1_073_741_824,
  events_bytes: 0,
  retention_hours: 24,
  store_max_bytes: 2_147_483_648,
  store_min_free_bytes: 5_368_709_120,
  error: null,
}

/** Route the three endpoints the panel reads. `store_enabled: false` and an
 *  empty metric list are the two reasons a history panel has no chart, and the
 *  copy differs, so both are steerable per test. */
function serve({
  storeEnabled = true,
  metrics = [{ metric: 'gpu.utilization_pct', series: 2 }],
  reply = {
    metric: 'gpu.utilization_pct',
    bucket_seconds: 60,
    agg: 'avg',
    series: [
      { scope: 'gpu0', points: [{ t: 1_723_800_000, v: 12 }] },
      { scope: 'gpu1', points: [{ t: 1_723_800_000, v: 34 }] },
    ],
  },
}: {
  storeEnabled?: boolean
  metrics?: { metric: string; series: number }[]
  reply?: unknown | null
} = {}) {
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: string) => {
      const body = input.includes('/api/export-status')
        ? { state: 'disabled', reachable: false, local: { ...localStatus, store_enabled: storeEnabled } }
        : input.includes('/api/history/metrics')
          ? { metrics }
          : reply
      return new Response(JSON.stringify(body), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      })
    }),
  )
}

beforeEach(() => {
  window.localStorage.clear()
})

afterEach(() => {
  vi.unstubAllGlobals()
})

it('names the switch rather than drawing an empty chart while the store is off', async () => {
  serve({ storeEnabled: false })
  render(<HistoryPanel panel={panel} />)

  expect(await screen.findByText(/Turn on the metric store in Settings/)).toBeInTheDocument()
})

it('says nothing is stored yet when the store is on and empty', async () => {
  serve({ metrics: [] })
  render(<HistoryPanel panel={panel} />)

  expect(await screen.findByText(/Nothing stored yet/)).toBeInTheDocument()
})

it('labels the bucket it drew and one line per stored scope', async () => {
  serve()
  render(<HistoryPanel panel={panel} />)

  // Both halves of the label: an unlabelled one-minute average on a 24-hour
  // axis is how a power-cap excursion disappears from an authoritative chart.
  expect(await screen.findByText('avg · 1 min')).toBeInTheDocument()
  await waitFor(() => expect(screen.getAllByText('GPU0').length).toBeGreaterThan(0))
  expect(screen.getAllByText('GPU1').length).toBeGreaterThan(0)
})

it('says which metric has no samples, and keeps reporting the store size', async () => {
  serve({ reply: { metric: 'gpu.utilization_pct', bucket_seconds: 0, agg: 'avg', series: [] } })
  render(<HistoryPanel panel={panel} />)

  await waitFor(() =>
    expect(document.body).toHaveTextContent('No gpu.utilization_pct samples in the last 1 hour'),
  )
  expect(document.body).toHaveTextContent('86400 samples · kept 24 h')
})
