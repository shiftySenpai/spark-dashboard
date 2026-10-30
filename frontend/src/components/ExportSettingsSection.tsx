import { useEffect, useRef, useState } from 'react'
import { useExportStatus } from '@/hooks/useExportStatus'
import {
  lastErrorCopy,
  statusLight,
  statusLineCopy,
  testExportConnection,
  testOutcomeCopy,
  type TestResult,
} from '@/lib/export'
import {
  DASHBOARD_DEFAULTS,
  HEC_TOKEN_MASK_PREFIX,
  type DashboardDocument,
  type HecMetricsMode,
} from '@/lib/dashboard/schema'
import type { SaveOutcome } from '@/lib/dashboard/client'
import { Button } from '@/components/ui/button'

const LIGHT_CLASS = {
  green: 'bg-green-500',
  red: 'bg-red-500',
  gray: 'bg-zinc-600',
} as const

const FIELD_CLASS =
  'w-full rounded-md border border-white/10 bg-black/30 px-2.5 py-1.5 text-sm text-zinc-200 outline-none placeholder:text-zinc-600 focus:border-white/25'

interface ExportSettingsSectionProps {
  /** Only used to re-seed on the closed→open transition (see below). */
  open: boolean
  /** The loaded configuration document; null until the first read resolves. */
  document: DashboardDocument | null
  /** Storage that cannot be written at all (the instance banner already says so). */
  readOnly: boolean
  save: (document: DashboardDocument) => Promise<SaveOutcome['status']>
}

/**
 * The Splunk HEC export pane of the Settings dialog (`SettingsDialog.tsx`).
 * SLO settings deliberately stay where they are (per engine/model,
 * browser-local); this is the host-scoped surface (ADR 0001).
 */
export function ExportSettingsSection({
  open,
  document,
  readOnly,
  save,
}: ExportSettingsSectionProps) {
  // Form state, seeded from the document on mount — but this component stays
  // mounted for the SPA's lifetime (only the popup unmounts), and it mounts
  // at app boot while `document` is still null, so the mount seed is almost
  // always the defaults. The effect below is the real seed: it re-reads the
  // stored document on every open, so the dialog shows what is actually
  // stored rather than stale first-render state.
  const [url, setUrl] = useState(document?.export?.url ?? '')
  const [token, setToken] = useState(document?.export?.token ?? '')
  const [index, setIndex] = useState<string>(document?.export?.index ?? DASHBOARD_DEFAULTS.hecIndex)
  const [eventsIndex, setEventsIndex] = useState<string>(
    document?.export?.events_index ?? DASHBOARD_DEFAULTS.hecEventsIndex,
  )
  const [metricsMode, setMetricsMode] = useState<HecMetricsMode>(
    document?.export?.metrics_mode ?? DASHBOARD_DEFAULTS.hecMetricsMode,
  )

  const [testing, setTesting] = useState(false)
  const [testResult, setTestResult] = useState<TestResult | null>(null)
  const [saveState, setSaveState] = useState<'idle' | 'saving' | 'saved' | 'failed'>('idle')

  // Re-seed only on the closed→open transition: while the dialog is open,
  // the operator's in-flight edits and this session's save/test results must
  // not be clobbered by a document identity change (our own save does one).
  const wasOpen = useRef(open)
  useEffect(() => {
    const opened = open && !wasOpen.current
    wasOpen.current = open
    if (!opened) return
    setUrl(document?.export?.url ?? '')
    setToken(document?.export?.token ?? '')
    setIndex(document?.export?.index ?? DASHBOARD_DEFAULTS.hecIndex)
    setEventsIndex(document?.export?.events_index ?? DASHBOARD_DEFAULTS.hecEventsIndex)
    setMetricsMode(document?.export?.metrics_mode ?? DASHBOARD_DEFAULTS.hecMetricsMode)
    setTestResult(null)
    setSaveState('idle')
  }, [open, document])

  // Poll only while open (ADR 0001): 5 s in the dialog, 10 s for the header dot.
  const status = useExportStatus(5_000, open)
  const light = statusLight(status)
  // This line reports the *background exporter's* last error, which is
  // always about the saved document's target — never the unsaved form
  // fields. Naming the live `url` here would blame today's typing for
  // yesterday's failure.
  const error = lastErrorCopy(status?.last_error ?? null, document?.export?.url ?? undefined)
  const configured = document?.export !== undefined
  const urlEmpty = url.trim().length === 0
  const maskedToken = token.startsWith(HEC_TOKEN_MASK_PREFIX)

  const handleSave = async () => {
    if (!document || urlEmpty) return
    setSaveState('saving')
    const outcome = await save({
      ...document,
      export: {
        url: url.trim(),
        // Empty means "keep the stored token"; the serializer also reverts a
        // masked value to empty, so a save never re-sends what it cannot see.
        token: maskedToken ? '' : token,
        index: index.trim() || DASHBOARD_DEFAULTS.hecIndex,
        events_index: eventsIndex.trim() || DASHBOARD_DEFAULTS.hecEventsIndex,
        metrics_mode: metricsMode,
      },
    })
    setSaveState(outcome === 'saved' ? 'saved' : 'failed')
  }

  const handleDisable = async () => {
    if (!document) return
    setSaveState('saving')
    // Presence of the section is what enables the export; removing it —
    // including the token — is how the operator switches it off.
    const rest: DashboardDocument = { version: document.version, pages: document.pages }
    const outcome = await save(rest)
    setSaveState(outcome === 'saved' ? 'saved' : 'failed')
  }

  const handleTest = async () => {
    setTesting(true)
    // Test the dialog's current fields, not the last-saved document — an
    // operator must be able to try a URL/token/index before committing it.
    // Which index the sample lands in depends on the mode, so the unsaved mode
    // choice has to travel with both index fields — otherwise Test proves a
    // pair the operator is not about to save.
    const result = await testExportConnection({
      url: url.trim(),
      token,
      index: index.trim(),
      events_index: eventsIndex.trim(),
      metrics_mode: metricsMode,
    })
    setTestResult(result)
    setTesting(false)
  }

  return (
    <section className="space-y-3">
      <div className="flex items-center justify-between">
        <h2 className="text-sm font-semibold text-zinc-200">Export to Splunk</h2>
        <span className="flex items-center gap-2">
          <span className={`inline-block h-2 w-2 rounded-full ${LIGHT_CLASS[light]}`} />
          <span className="text-xs text-zinc-400">{statusLineCopy(status)}</span>
        </span>
      </div>
      {error && <p className="text-xs text-yellow-400">{error}</p>}

      <div className="grid gap-3">
        <label className="grid gap-1 text-xs text-zinc-400">
          HEC URL
          <input
            className={FIELD_CLASS}
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="https://splunk.example.com:8088/services/collector"
            spellCheck={false}
          />
        </label>
        <label className="grid gap-1 text-xs text-zinc-400">
          HEC token
          <input
            className={FIELD_CLASS}
            type="password"
            value={token}
            onChange={(e) => setToken(e.target.value)}
            placeholder={maskedToken ? token : 'paste the HEC token'}
            spellCheck={false}
          />
          {maskedToken && (
            <span className="text-[11px] text-zinc-500">
              A token is stored; leave empty to keep it.
            </span>
          )}
        </label>
        <label className="grid gap-1 text-xs text-zinc-400">
          Metric samples
          <select
            className={FIELD_CLASS}
            value={metricsMode}
            onChange={(e) => setMetricsMode(e.target.value as HecMetricsMode)}
          >
            <option value="metrics">
              Metric events → Metrics index (mstats / Monitoring Console)
            </option>
            <option value="events">
              Plain events → Events index (stats, easy manual and AI search)
            </option>
          </select>
          <span className="text-[11px] text-zinc-500">
            {metricsMode === 'metrics'
              ? 'One multi-metric event per sample: compact, and the format the shipped Splunk dashboard queries with mstats. Searching it needs mstats, not stats.'
              : 'One JSON event per sample with flat fields (gpu0_utilization_pct), searchable with a plain stats command. Costs more index storage than metric events, and the shipped mstats dashboard will not read it.'}
          </span>
        </label>
        <div className="grid grid-cols-2 gap-3">
          <label className="grid gap-1 text-xs text-zinc-400">
            Metrics index
            <input
              className={FIELD_CLASS}
              value={index}
              onChange={(e) => setIndex(e.target.value)}
              spellCheck={false}
            />
            {metricsMode === 'events' && (
              <span className="text-[11px] text-zinc-500">
                Unused while samples are plain events; kept for when you switch back.
              </span>
            )}
          </label>
          <label className="grid gap-1 text-xs text-zinc-400">
            Events index
            <input
              className={FIELD_CLASS}
              value={eventsIndex}
              onChange={(e) => setEventsIndex(e.target.value)}
              spellCheck={false}
            />
          </label>
        </div>
      </div>

      <div className="flex items-center gap-2">
        <Button variant="outline" size="sm" onClick={handleTest} disabled={testing}>
          {testing ? 'Testing…' : 'Test connection'}
        </Button>
        <Button
          size="sm"
          onClick={handleSave}
          disabled={saveState === 'saving' || urlEmpty || readOnly}
        >
          {saveState === 'saved' ? 'Saved' : 'Save'}
        </Button>
        {configured && (
          <Button variant="outline" size="sm" onClick={handleDisable} disabled={readOnly}>
            Disable export
          </Button>
        )}
        {saveState === 'failed' && (
          <span className="text-xs text-red-400">Save failed</span>
        )}
      </div>

      {testResult && (
        <p className="text-xs text-zinc-300">
          {testOutcomeCopy(testResult.outcome, { url: url.trim() || undefined, index: testResult.index })}
        </p>
      )}

      <details className="text-xs text-zinc-500">
        <summary className="cursor-pointer text-zinc-400">Splunk-side prerequisites</summary>
        <ol className="mt-1 list-decimal space-y-0.5 pl-4">
          <li>Splunk ≥ 8.0 (on-prem or Cloud).</li>
          <li>
            Metric events: the metrics index is a metrics-type index. Plain
            events: any ordinary event index will do.
          </li>
          <li>
            A dedicated HEC token whose <code>indexes</code> allowlist includes
            every index named above — the samples go to the metrics index in
            metric mode and to the events index in plain-event mode.
          </li>
        </ol>
      </details>
    </section>
  )
}
