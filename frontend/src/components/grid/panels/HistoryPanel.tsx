import { useEffect, useMemo, useState } from 'react'
import { TimeSeriesChart, type ChartSeries } from '@/components/charts/TimeSeriesChart'
import { PanelNotice } from './PanelNotice'
import { useExportStatus } from '@/hooks/useExportStatus'
import { formatBytes } from '@/lib/format'
import {
  HISTORY_AGGS,
  HISTORY_AGG_LABELS,
  HISTORY_RANGES,
  fetchHistory,
  fetchStoredMetrics,
  historyAggLabel,
  historyScopeLabel,
  historyUnit,
  rangeLabel,
  type HistoryReply,
  type StoredMetrics,
} from '@/lib/history'
import { useHistoryChoices } from '@/lib/historyChoices'
import type { PanelContentProps } from '../panelRegistry'

/** One line per stored scope, so the palette a multi-series chart needs. */
const LINE_COLORS = ['#76B900', '#3b82f6', '#f59e0b', '#a855f7', '#ef4444', '#14b8a6']

const SELECT_CLASS =
  'rounded-md border border-white/10 bg-black/30 px-1.5 py-0.5 text-[11px] text-zinc-300 outline-none focus:border-white/25'

/** How often a history panel re-reads the store. Its span is hours, so a
 *  refresh every half minute is already far behind the sample it will plot. */
const REFRESH_MS = 30_000

/**
 * The stored past: one metric, one span, one line per GPU or engine.
 *
 * This is the only panel that reads the SQLite store instead of the live
 * buffers, and the only one whose span is a control of its own rather than the
 * panel's `window` — the window is how far the in-memory ring reaches, which for
 * a 24-hour chart is the wrong number by three orders of magnitude (ADR 0007).
 *
 * What it shows is decided here and kept in the browser, not in the document:
 * these are one person's reading choices, and the document is this instance's
 * shared configuration with an unauthenticated write path.
 */
export function HistoryPanel({ panel }: PanelContentProps) {
  const status = useExportStatus(10_000, true)
  const storeEnabled = status?.local?.store_enabled ?? false
  const { metric, rangeSeconds, agg, set } = useHistoryChoices(panel.id)

  const [stored, setStored] = useState<StoredMetrics | null>(null)
  const [reply, setReply] = useState<HistoryReply | null>(null)

  // The picker offers what the store actually holds. A panel cannot invent a
  // metric name, and a new adapter field shows up here without a frontend
  // change — that is the point of asking the store rather than a static list.
  useEffect(() => {
    let live = true
    void fetchStoredMetrics(storeEnabled).then((next) => {
      if (live) setStored(next)
    })
    return () => {
      live = false
    }
  }, [storeEnabled])

  const effectiveMetric = useMemo(() => {
    const names = stored?.metrics.map((entry) => entry.metric) ?? []
    if (names.length === 0) return ''
    return names.includes(metric) ? metric : names[0]
  }, [stored, metric])

  useEffect(() => {
    if (!storeEnabled || effectiveMetric === '') {
      // Nothing to ask for. The stale reply stays in state rather than being
      // cleared here: every path that could render it returns a notice first,
      // and clearing it in the effect body would be a render for nothing.
      return
    }
    let live = true
    const load = () =>
      void fetchHistory({ metric: effectiveMetric, rangeSeconds, agg }).then((next) => {
        if (live) setReply(next)
      })
    load()
    const timer = setInterval(load, REFRESH_MS)
    return () => {
      live = false
      clearInterval(timer)
    }
  }, [storeEnabled, effectiveMetric, rangeSeconds, agg])

  // The store is off. This is the common case — upstream logs nothing locally —
  // so the notice names the switch rather than showing an empty chart, which an
  // operator would read as "nothing happened on this host".
  if (!storeEnabled) {
    return (
      <PanelNotice>
        Local storage is off. Turn on the metric store in Settings → Local logging.
      </PanelNotice>
    )
  }

  if (stored === null) return <PanelNotice>Loading history…</PanelNotice>

  if (stored.metrics.length === 0) {
    return <PanelNotice>Nothing stored yet. Samples land here a second after the store is on.</PanelNotice>
  }

  if (effectiveMetric === '') return <PanelNotice>Choose a metric.</PanelNotice>

  const series: ChartSeries[] = (reply?.series ?? []).map((entry, index) => ({
    data: entry.points.map((point) => ({ timestamp: point.t, value: point.v })),
    label: historyScopeLabel(entry.scope),
    color: LINE_COLORS[index % LINE_COLORS.length],
  }))

  return (
    <div className="flex h-full min-h-0 flex-col gap-1">
      <div className="flex flex-wrap items-center gap-1.5">
        <label className="sr-only" htmlFor={`history-metric-${panel.id}`}>
          Metric
        </label>
        <select
          id={`history-metric-${panel.id}`}
          className={SELECT_CLASS}
          value={effectiveMetric}
          onChange={(event) => set({ metric: event.target.value })}
        >
          {stored.metrics.map((entry) => (
            <option key={entry.metric} value={entry.metric}>
              {entry.metric}
              {entry.series > 1 ? ` (${entry.series})` : ''}
            </option>
          ))}
        </select>

        <label className="sr-only" htmlFor={`history-range-${panel.id}`}>
          Span
        </label>
        <select
          id={`history-range-${panel.id}`}
          className={SELECT_CLASS}
          value={rangeSeconds}
          onChange={(event) => set({ rangeSeconds: Number(event.target.value) })}
        >
          {HISTORY_RANGES.map((entry) => (
            <option key={entry.seconds} value={entry.seconds}>
              {entry.label}
            </option>
          ))}
        </select>

        <label className="sr-only" htmlFor={`history-agg-${panel.id}`}>
          Aggregation
        </label>
        <select
          id={`history-agg-${panel.id}`}
          className={SELECT_CLASS}
          value={agg}
          onChange={(event) => set({ agg: event.target.value as typeof agg })}
        >
          {HISTORY_AGGS.map((entry) => (
            <option key={entry} value={entry}>
              {HISTORY_AGG_LABELS[entry]}
            </option>
          ))}
        </select>
      </div>

      {series.length === 0 ? (
        <PanelNotice>
          No {effectiveMetric} samples in the last {rangeLabel(rangeSeconds)}.
        </PanelNotice>
      ) : (
        <div className="min-h-0 flex-1">
          <TimeSeriesChart
            series={series}
            unit={historyUnit(effectiveMetric)}
            // Both halves, always: an unlabelled one-minute average across a
            // 24-hour axis is how a power-cap excursion disappears while the
            // chart still looks authoritative.
            title={historyAggLabel(agg, reply?.bucket_seconds ?? 0)}
            tooltipLabel={effectiveMetric}
          />
        </div>
      )}

      <p className="shrink-0 text-[10px] text-zinc-600">
        {formatBytes(status?.local?.store_bytes ?? 0)} stored ·{' '}
        {status?.local?.store_rows ?? 0} samples · kept {status?.local?.retention_hours ?? 0} h
      </p>
    </div>
  )
}
