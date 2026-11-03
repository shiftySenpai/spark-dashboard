import { describe, expect, it, vi } from 'vitest'
import {
  HISTORY_RANGES,
  fetchHistory,
  fetchStoredMetrics,
  bucketLabel,
  historyAggLabel,
  historyScopeLabel,
  historyUnit,
  rangeLabel,
} from './history'

describe('stored metric names', () => {
  it('reads the unit off the name the collector wrote', () => {
    // The store keeps whatever the collector measured, so the axis label has to
    // come from the name — including for a metric this build has never seen.
    expect(historyUnit('gpu.utilization_pct')).toBe('%')
    expect(historyUnit('gpu.temperature_celsius')).toBe('°C')
    expect(historyUnit('gpu.power_watts')).toBe('W')
    expect(historyUnit('gpu.memory_used_bytes')).toBe('B')
    expect(historyUnit('engine.ttft_ms')).toBe('ms')
    expect(historyUnit('engine.kv_cache_percent')).toBe('%')
    // A new adapter field still gets a line, with an unlabelled axis rather
    // than being dropped for want of a name in a table.
    expect(historyUnit('engine.brand_new_counter')).toBe('')
  })

  it('labels a scope the way an operator reads a legend', () => {
    expect(historyScopeLabel('gpu0')).toBe('GPU0')
    expect(historyScopeLabel('')).toBe('host')
    // The endpoint is what history is grouped by, so it is what the legend says.
    expect(historyScopeLabel('http://127.0.0.1:8000')).toContain('8000')
  })
})

describe('the aggregation label', () => {
  it('names the bucket alongside the aggregation', () => {
    // An unlabelled one-minute median across a 24-hour axis is how a power-cap
    // excursion disappears while the chart still looks authoritative.
    expect(historyAggLabel('median', 60)).toBe('median · 1 min')
    expect(historyAggLabel('avg', 3_600)).toBe('avg · 1 hour')
    expect(historyAggLabel('min', 10)).toBe('min · 10 sec')
  })

  it('stays quiet when nothing was bucketed', () => {
    expect(historyAggLabel('max', 0)).toBe('max')
  })

  it('spans the range the panel offers, in readable units', () => {
    expect(HISTORY_RANGES.map((entry) => entry.label)).toEqual([
      '15 min',
      '1 hour',
      '6 hours',
      '24 hours',
    ])
    expect(rangeLabel(86_400)).toBe('24 hours')
    // A hand-edited span the picker does not offer is still shown truthfully.
    expect(rangeLabel(7200)).toBe('7200 s')
    expect(bucketLabel(900)).toBe('15 min')
  })
})

describe('the store client', () => {
  it('asks for one metric over one span in the server\'s parameter names', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({ metric: 'gpu.utilization_pct', bucket_seconds: 60, agg: 'avg', series: [] }),
    })
    vi.stubGlobal('fetch', fetchMock)

    await fetchHistory({ metric: 'gpu.utilization_pct', rangeSeconds: 3_600, agg: 'median' })

    const url = fetchMock.mock.calls[0][0] as string
    expect(url).toContain('/api/history?')
    expect(url).toContain('metric=gpu.utilization_pct')
    expect(url).toContain('range=3600')
    expect(url).toContain('agg=median')
    // Scopes are a comma list, which is how "one line per GPU" is asked for.
    vi.unstubAllGlobals()
  })

  it('reports scopes as a comma list when asked for a subset', async () => {
    const fetchMock = vi.fn().mockResolvedValue({ ok: true, json: async () => ({ series: [] }) })
    vi.stubGlobal('fetch', fetchMock)

    await fetchHistory({
      metric: 'cpu.utilization_pct',
      rangeSeconds: 900,
      agg: 'avg',
      scopes: ['gpu0', 'gpu1'],
      bucketSeconds: 30,
    })

    const url = fetchMock.mock.calls[0][0] as string
    expect(url).toContain('scope=gpu0%2Cgpu1')
    expect(url).toContain('bucket=30')
    vi.unstubAllGlobals()
  })

  it('answers with nothing rather than throwing when the server is unreachable', async () => {
    vi.stubGlobal('fetch', vi.fn().mockRejectedValue(new Error('connection refused')))

    await expect(fetchHistory({ metric: 'gpu.power_watts', rangeSeconds: 900, agg: 'avg' })).resolves.toBeNull()
    await expect(fetchStoredMetrics(true)).resolves.toEqual({ metrics: [], enabled: true })

    vi.unstubAllGlobals()
  })

  it('carries whether the store is on, because an empty list has two causes', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn().mockResolvedValue({ ok: true, json: async () => ({ metrics: [] }) }),
    )

    // Off: the caller says "switch it on in Settings". On and empty: "nothing
    // stored yet". Only one of them is a fault, and the panel cannot tell them
    // apart from the list alone.
    await expect(fetchStoredMetrics(false)).resolves.toEqual({ metrics: [], enabled: false })
    await expect(fetchStoredMetrics(true)).resolves.toEqual({ metrics: [], enabled: true })

    vi.unstubAllGlobals()
  })
})
