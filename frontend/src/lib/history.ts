/**
 * Talking to the local metric store — the read side of ADR 0007.
 *
 * The store is the operator's opt-in history, so every function here has a
 * boring answer for "it is switched off": an empty list, never an exception.
 * A panel that cannot tell the difference between *no data* and *no store*
 * draws an empty chart, and an operator reads an empty chart as "nothing
 * happened", which is the lie this module is responsible for preventing.
 */

import { formatEndpoint } from './format'

/** The four aggregations the store can summarise a bucket with. */
export type HistoryAgg = 'min' | 'max' | 'avg' | 'median'

export const HISTORY_AGGS: readonly HistoryAgg[] = ['avg', 'min', 'max', 'median']

/** Copy for the picker. `median` is spelled out because it is the one choice
 *  an operator has to trust rather than check. */
export const HISTORY_AGG_LABELS: Record<HistoryAgg, string> = {
  avg: 'avg',
  min: 'min',
  max: 'max',
  median: 'median',
}

/** How far back a history panel may ask for, in seconds. */
export const HISTORY_RANGES: readonly { seconds: number; label: string }[] = [
  { seconds: 900, label: '15 min' },
  { seconds: 3_600, label: '1 hour' },
  { seconds: 21_600, label: '6 hours' },
  { seconds: 86_400, label: '24 hours' },
]

export const HISTORY_DEFAULT_RANGE_SECONDS = 3_600

/** One metric's stored name and how many series stand behind it — one per GPU
 *  or per engine endpoint. */
export interface StoredMetric {
  metric: string
  series: number
}

/** A bucket's start (epoch ms) and the aggregated value. */
export interface HistoryPoint {
  t: number
  v: number
}

/** One stored series, bucketed. `scope` is `gpu0` or an engine endpoint. */
export interface HistorySeries {
  scope: string
  points: HistoryPoint[]
}

/** What `GET /api/history` answers. */
export interface HistoryReply {
  metric: string
  /** The bucket the server actually drew with — 0 means it drew nothing. */
  bucket_seconds: number
  agg: string
  series: HistorySeries[]
}

/** What the store holds, for the panel's picker. A brand-new store answers
 *  with an empty list, which is the panel's cue to explain itself. */
export interface StoredMetrics {
  metrics: StoredMetric[]
  /** Whether the metrics store is switched on at all, from `/api/export-status`
   *  rather than guessed from an empty list. */
  enabled: boolean
}

const HISTORY_URL = '/api/history'
const METRICS_URL = '/api/history/metrics'

export interface HistoryQuery {
  metric: string
  rangeSeconds: number
  agg: HistoryAgg
  /** Bucket size in seconds; omit and the server picks one that reads well. */
  bucketSeconds?: number
  /** Restrict to these scopes (one GPU, one engine). Empty means all of them. */
  scopes?: string[]
}

/** Ask for one metric over one range. `null` means the request failed. */
export async function fetchHistory(query: HistoryQuery): Promise<HistoryReply | null> {
  const params = new URLSearchParams({
    metric: query.metric,
    range: String(query.rangeSeconds),
    agg: query.agg,
  })
  if (query.bucketSeconds) params.set('bucket', String(query.bucketSeconds))
  if (query.scopes && query.scopes.length > 0) params.set('scope', query.scopes.join(','))

  try {
    const response = await fetch(`${HISTORY_URL}?${params.toString()}`)
    if (!response.ok) return null
    return (await response.json()) as HistoryReply
  } catch {
    return null
  }
}

/**
 * The metric list, paired with whether the store is on.
 *
 * `enabled` comes from the same `local` status block the settings dialog shows,
 * because "the list is empty" has two causes — nothing stored yet, and the sink
 * switched off — and only one of them needs a trip to Settings.
 */
export async function fetchStoredMetrics(localEnabled: boolean): Promise<StoredMetrics> {
  try {
    const response = await fetch(METRICS_URL)
    if (!response.ok) return { metrics: [], enabled: localEnabled }
    const body = (await response.json()) as { metrics?: StoredMetric[] }
    return { metrics: body.metrics ?? [], enabled: localEnabled }
  } catch {
    return { metrics: [], enabled: localEnabled }
  }
}

/**
 * The unit a stored metric's values are in, read off its name.
 *
 * The store keeps whatever the collector measured, and the name carries the
 * unit as a suffix (`_pct`, `_bytes`, `_celsius`, …), which is how the panel
 * labels an axis for a metric this build has never seen — a new adapter field
 * becomes a stored series without a change here.
 */
export function historyUnit(metric: string): string {
  if (metric.endsWith('_pct') || metric.endsWith('_percent') || metric.endsWith('_rate')) return '%'
  if (metric.endsWith('_bytes')) return 'B'
  if (metric.endsWith('_celsius')) return '°C'
  if (metric.endsWith('_watts')) return 'W'
  if (metric.endsWith('_mhz')) return 'MHz'
  if (metric.endsWith('_ms')) return 'ms'
  if (metric.endsWith('_per_sec')) return '/s'
  return ''
}

/**
 * A scope as an operator reads it: `gpu0` is a card, anything else is the
 * endpoint that was polled — which is the identity history is grouped by. The
 * store's vocabulary is the collector's, so an unknown scope is still worth
 * showing rather than dropping, and its own string is the honest label.
 */
export function historyScopeLabel(scope: string): string {
  if (/^gpu\d+$/.test(scope)) return scope.toUpperCase()
  if (scope === '') return 'host'
  return formatEndpoint(scope)
}

/**
 * The label a bucket's aggregation deserves.
 *
 * A one-minute median across a 24-hour axis is how a power-cap excursion
 * disappears from a chart while looking authoritative, so the panel prints both
 * halves — `median · 1 min` — rather than letting an operator guess which span
 * they are reading.
 */
export function historyAggLabel(agg: HistoryAgg, bucketSeconds: number): string {
  if (bucketSeconds <= 0) return HISTORY_AGG_LABELS[agg]
  return `${HISTORY_AGG_LABELS[agg]} · ${bucketLabel(bucketSeconds)}`
}

/** Bucket span as an operator reads it on an axis. */
export function bucketLabel(seconds: number): string {
  if (seconds < 60) return `${seconds} sec`
  if (seconds < 3_600) return `${Math.round(seconds / 60)} min`
  return `${Math.round(seconds / 3_600)} hour${seconds >= 7_200 ? 's' : ''}`
}

/** The range label for a number of seconds, or the number itself if a hand
 *  edited document asked for something the picker does not offer. */
export function rangeLabel(seconds: number): string {
  return HISTORY_RANGES.find((entry) => entry.seconds === seconds)?.label ?? `${seconds} s`
}
