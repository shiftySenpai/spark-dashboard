import { useCallback, useRef, useSyncExternalStore } from 'react'
import {
  HISTORY_DEFAULT_RANGE_SECONDS,
  type HistoryAgg,
} from '@/lib/history'

/**
 * What a History panel is showing, keyed by panel id.
 *
 * Browser-local like the engine labels and the SLO thresholds, and for the same
 * reason (ADR 0001): these are one person's reading choices, not this
 * instance's configuration. Keeping them out of the document is also what stops
 * a History panel's controls from becoming a write to shared state from a chart
 * — the dashboard's save path is host-scoped and unauthenticated, and an
 * operator dragging a slider should not be publishing that to every tab on the
 * host.
 *
 * The store survives a reload and is shared across tabs; the listeners exist
 * only to tell this tab's components that a choice changed, because `storage`
 * events do not fire in the tab that wrote the value.
 */
export interface HistoryChoices {
  /** The stored metric name, or '' when the panel has not chosen one yet. */
  metric: string
  rangeSeconds: number
  agg: HistoryAgg
}

const PREFIX = 'spark-dashboard:history'

const DEFAULTS: HistoryChoices = {
  metric: '',
  rangeSeconds: HISTORY_DEFAULT_RANGE_SECONDS,
  agg: 'avg',
}

const listeners = new Set<() => void>()

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

function notify(): void {
  for (const listener of listeners) listener()
}

function storageKey(panelId: string): string {
  return `${PREFIX}:${panelId}`
}

function readChoices(panelId: string): HistoryChoices {
  if (typeof window === 'undefined') return DEFAULTS
  let raw: string | null
  try {
    raw = window.localStorage.getItem(storageKey(panelId))
  } catch {
    return DEFAULTS
  }
  if (!raw) return DEFAULTS
  try {
    const parsed = JSON.parse(raw) as Partial<HistoryChoices>
    return {
      // Rebuilt field by field rather than spread over the defaults, so a
      // hand-edited or future-shaped value cannot smuggle anything in.
      metric: typeof parsed.metric === 'string' ? parsed.metric : DEFAULTS.metric,
      rangeSeconds:
        typeof parsed.rangeSeconds === 'number' && parsed.rangeSeconds > 0
          ? parsed.rangeSeconds
          : DEFAULTS.rangeSeconds,
      agg: isAgg(parsed.agg) ? parsed.agg : DEFAULTS.agg,
    }
  } catch {
    return DEFAULTS
  }
}

function isAgg(value: unknown): value is HistoryAgg {
  return value === 'min' || value === 'max' || value === 'avg' || value === 'median'
}

function writeChoices(panelId: string, choices: HistoryChoices): void {
  try {
    window.localStorage.setItem(storageKey(panelId), JSON.stringify(choices))
  } catch {
    // Private mode: the choice still applies to this tab via `notify`.
  }
  notify()
}

export interface HistoryChoicesHandle extends HistoryChoices {
  set: (next: Partial<HistoryChoices>) => void
}

/** Reactive handle for one panel's history choices. */
export function useHistoryChoices(panelId: string): HistoryChoicesHandle {
  const getSnapshot = useCallback(() => readChoices(panelId), [panelId])
  // `getSnapshot` returns a fresh object each call, which would make
  // `useSyncExternalStore` loop; the cached read below keeps identity stable
  // until the stored bytes actually change.
  const raw = useSyncExternalStore(subscribe, useCachedSnapshot(getSnapshot))
  const set = useCallback(
    (next: Partial<HistoryChoices>) => writeChoices(panelId, { ...readChoices(panelId), ...next }),
    [panelId],
  )
  return { ...raw, set }
}

function useCachedSnapshot(read: () => HistoryChoices): () => HistoryChoices {
  const cache = useRef<{ key: string; value: HistoryChoices } | null>(null)
  return useCallback(() => {
    const serialized = JSON.stringify(read())
    if (!cache.current || cache.current.key !== serialized) {
      cache.current = { key: serialized, value: read() }
    }
    return cache.current.value
  }, [read])
}
