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
import { SettingsSaveBar } from '@/components/SettingsSaveBar'
import { useSettingsPaneReport, type SettingsPaneReporter } from '@/components/settingsPane'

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
  /** The dialog's close guard reads this pane's pending changes through it. */
  onReport?: SettingsPaneReporter
}

/** The five fields this pane writes, as one value — so "did the operator change
 *  anything?" is one comparison rather than five, and the baseline the answer
 *  is read against can be stored after a save. */
interface HecFields {
  url: string
  token: string
  index: string
  eventsIndex: string
  metricsMode: HecMetricsMode
}

function fieldsFromDocument(document: DashboardDocument | null): HecFields {
  return {
    url: document?.export?.url ?? '',
    token: document?.export?.token ?? '',
    index: document?.export?.index ?? DASHBOARD_DEFAULTS.hecIndex,
    eventsIndex: document?.export?.events_index ?? DASHBOARD_DEFAULTS.hecEventsIndex,
    metricsMode: document?.export?.metrics_mode ?? DASHBOARD_DEFAULTS.hecMetricsMode,
  }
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
  onReport,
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
  // What the fields held the last time the pane matched the host: what the
  // document said on open, or what this pane just wrote. Compared against the
  // fields for Save's lit/greyed state, so the answer does not wait on the
  // document prop catching up with our own save.
  const [baseline, setBaseline] = useState<HecFields>(() => fieldsFromDocument(document))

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
    setBaseline(fieldsFromDocument(document))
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

  /** What this pane's edits turn the document into — what Save sends, and what
   *  the dialog merges when several panes are dirty at once. */
  const collect = (base: DashboardDocument): DashboardDocument => ({
    ...base,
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

  const changedFields = [
    url !== baseline.url && 'HEC URL',
    token !== baseline.token && 'HEC token',
    metricsMode !== baseline.metricsMode && 'Metric samples format',
    index !== baseline.index && 'Metrics index',
    eventsIndex !== baseline.eventsIndex && 'Events index',
  ].filter((field): field is string => field !== false)
  const dirty = changedFields.length > 0

  useSettingsPaneReport(
    'export',
    {
      dirty,
      changes: dirty ? [`Splunk HEC: ${changedFields.join(', ')}`] : [],
      patch: collect,
    },
    onReport,
  )

  const handleSave = async () => {
    if (!document || urlEmpty) return
    setSaveState('saving')
    const outcome = await save(collect(document))
    setSaveState(outcome === 'saved' ? 'saved' : 'failed')
    if (outcome === 'saved') {
      // Show what was written, and make it the baseline: otherwise the trimmed
      // URL on disk would leave Save lit forever over the spaces in the field.
      const saved: HecFields = {
        url: url.trim(),
        token,
        index: index.trim() || DASHBOARD_DEFAULTS.hecIndex,
        eventsIndex: eventsIndex.trim() || DASHBOARD_DEFAULTS.hecEventsIndex,
        metricsMode,
      }
      setUrl(saved.url)
      setIndex(saved.index)
      setEventsIndex(saved.eventsIndex)
      setBaseline(saved)
    }
  }

  const handleDisable = async () => {
    if (!document) return
    setSaveState('saving')
    // Presence of the section is what enables the export; removing it —
    // including the token — is how the operator switches it off. Only the
    // `export` section goes: sending a bare {version, pages} would drop the
    // engines section too, and the server reads an absent section as "revoke
    // those keys" — turning off Splunk would delete every engine API key.
    const outcome = await save({ ...document, export: undefined })
    setSaveState(outcome === 'saved' ? 'saved' : 'failed')
    if (outcome === 'saved') {
      const cleared = fieldsFromDocument({ ...document, export: undefined })
      setUrl(cleared.url)
      setToken(cleared.token)
      setIndex(cleared.index)
      setEventsIndex(cleared.eventsIndex)
      setMetricsMode(cleared.metricsMode)
      setBaseline(cleared)
    }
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
            onChange={(e) => {
              setUrl(e.target.value)
              setSaveState('idle')
            }}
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
            onChange={(e) => {
              setToken(e.target.value)
              setSaveState('idle')
            }}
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
            onChange={(e) => {
              setMetricsMode(e.target.value as HecMetricsMode)
              setSaveState('idle')
            }}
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
              onChange={(e) => {
                setIndex(e.target.value)
                setSaveState('idle')
              }}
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
              onChange={(e) => {
                setEventsIndex(e.target.value)
                setSaveState('idle')
              }}
              spellCheck={false}
            />
          </label>
        </div>
      </div>

      <SettingsSaveBar
        dirty={dirty}
        state={saveState}
        readOnly={readOnly}
        blocked={urlEmpty ? 'A HEC URL is required.' : undefined}
        onSave={() => void handleSave()}
      >
        <Button variant="outline" size="sm" onClick={handleTest} disabled={testing}>
          {testing ? 'Testing…' : 'Test connection'}
        </Button>
        {configured && (
          <Button variant="outline" size="sm" onClick={handleDisable} disabled={readOnly}>
            Disable export
          </Button>
        )}
      </SettingsSaveBar>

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
