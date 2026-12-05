import { useEffect, useRef, useState } from 'react'
import { SettingsSaveBar } from '@/components/SettingsSaveBar'
import { useSettingsPaneReport, type SettingsPaneReporter } from '@/components/settingsPane'
import { useExportStatus } from '@/hooks/useExportStatus'
import { formatBytes } from '@/lib/format'
import {
  RETENTION_HOURS_MAX,
  RETENTION_HOURS_MIN,
  clampRetentionHours,
  DASHBOARD_DEFAULTS,
  type DashboardDocument,
} from '@/lib/dashboard/schema'
import type { SaveOutcome } from '@/lib/dashboard/client'
import { localErrorCopy, localStatusLine } from '@/lib/export'

const FIELD_CLASS =
  'w-full rounded-md border border-white/10 bg-black/30 px-2.5 py-1.5 text-sm text-zinc-200 outline-none placeholder:text-zinc-600 focus:border-white/25'

const CHECK_CLASS = 'h-3.5 w-3.5 shrink-0 accent-[#76B900]'

interface LoggingSettingsSectionProps {
  /** Only used to re-seed on the closed→open transition (see below). */
  open: boolean
  document: DashboardDocument | null
  readOnly: boolean
  save: (document: DashboardDocument) => Promise<SaveOutcome['status']>
  /** The dialog's close guard reads this pane's pending changes through it. */
  onReport?: SettingsPaneReporter
}

/** The three fields this pane writes, as one value, so "is anything changed?"
 *  is one comparison and the baseline can be stored after a save. */
interface SinkFields {
  eventsFile: boolean
  metricsStore: boolean
  retentionHours: string
}

function fieldsFromDocument(document: DashboardDocument | null): SinkFields {
  return {
    eventsFile: document?.logging?.events_file ?? false,
    metricsStore: document?.logging?.metrics_store ?? false,
    retentionHours: String(document?.logging?.retention_hours ?? DASHBOARD_DEFAULTS.retentionHours),
  }
}

/**
 * The local sinks pane of the Settings dialog (ADR 0007).
 *
 * Two switches and a retention age — deliberately all of it. Byte caps and file
 * paths stay server flags and environment on purpose: a dashboard save is
 * unauthenticated, so a disk limit a caller can choose is not a limit, and the
 * dialog would be offering a control the server must then refuse.
 */
export function LoggingSettingsSection({
  open,
  document,
  readOnly,
  save,
  onReport,
}: LoggingSettingsSectionProps) {
  const [eventsFile, setEventsFile] = useState(document?.logging?.events_file ?? false)
  const [metricsStore, setMetricsStore] = useState(document?.logging?.metrics_store ?? false)
  const [retentionHours, setRetentionHours] = useState(
    String(document?.logging?.retention_hours ?? DASHBOARD_DEFAULTS.retentionHours),
  )
  const [saveState, setSaveState] = useState<'idle' | 'saving' | 'saved' | 'failed'>('idle')
  // What the fields held the last time they matched the host — the document on
  // open, or what this pane just wrote. See the HEC pane for why this is not
  // read straight off the document.
  const [baseline, setBaseline] = useState<SinkFields>(() => fieldsFromDocument(document))

  // Re-seed only on the closed→open transition, for the reason documented on
  // the HEC pane: this component outlives the popup, so a mount-time seed would
  // show defaults forever.
  const wasOpen = useRef(open)
  useEffect(() => {
    const opened = open && !wasOpen.current
    wasOpen.current = open
    if (!opened) return
    setEventsFile(document?.logging?.events_file ?? false)
    setMetricsStore(document?.logging?.metrics_store ?? false)
    setRetentionHours(String(document?.logging?.retention_hours ?? DASHBOARD_DEFAULTS.retentionHours))
    setSaveState('idle')
    setBaseline(fieldsFromDocument(document))
  }, [open, document])

  // 5 s while the dialog is open, like the HEC pane: this is the screen an
  // operator watches after they switch a sink on.
  const status = useExportStatus(5_000, open)
  const local = status?.local
  const error = localErrorCopy(local?.error ?? null)

  /** What this pane's edits turn the document into — what Save sends, and what
   *  the dialog merges when several panes are dirty at once. */
  const collect = (base: DashboardDocument): DashboardDocument => ({
    ...base,
    logging: {
      events_file: eventsFile,
      metrics_store: metricsStore,
      retention_hours: clampRetentionHours(Number(retentionHours)),
    },
  })

  const changedFields = [
    eventsFile !== baseline.eventsFile && 'event file',
    metricsStore !== baseline.metricsStore && 'metric history',
    retentionHours !== baseline.retentionHours && 'retention',
  ].filter((field): field is string => field !== false)
  const dirty = changedFields.length > 0

  useSettingsPaneReport(
    'logging',
    {
      dirty,
      changes: dirty
        ? [
            `Local logging: ${changedFields.join(', ')} (${eventsFile ? 'events on' : 'events off'}, ${
              metricsStore ? 'history on' : 'history off'
            }, ${retentionHours} h)`,
          ]
        : [],
      patch: collect,
    },
    onReport,
  )

  const handleSave = async () => {
    if (!document) return
    setSaveState('saving')
    const outcome = await save(collect(document))
    setSaveState(outcome === 'saved' ? 'saved' : 'failed')
    if (outcome === 'saved') {
      // The clamped age is what landed on disk, so show and remember that.
      const saved: SinkFields = {
        eventsFile,
        metricsStore,
        retentionHours: String(clampRetentionHours(Number(retentionHours))),
      }
      setRetentionHours(saved.retentionHours)
      setBaseline(saved)
    }
  }

  return (
    <section className="space-y-3">
      <div className="flex items-center justify-between">
        <h2 className="text-sm font-semibold text-zinc-200">Local logging</h2>
        <span className="flex items-center gap-2">
          <span
            className={`inline-block h-2 w-2 rounded-full ${
              local?.store_enabled || local?.events_enabled ? 'bg-green-500' : 'bg-zinc-600'
            }`}
          />
          <span className="text-xs text-zinc-400">{localStatusLine(local)}</span>
        </span>
      </div>
      {error && <p className="text-xs text-yellow-400">{error}</p>}

      <div className="grid gap-3">
        <label className="flex items-start gap-2 text-xs text-zinc-300">
          <input
            type="checkbox"
            className={CHECK_CLASS}
            checked={eventsFile}
            onChange={(e) => {
              setEventsFile(e.target.checked)
              setSaveState('idle')
            }}
          />
          <span>
            Write events to a local file
            <span className="block text-[11px] text-zinc-500">
              Startup, GPU throttle and model-identity events as one JSON object per line in
              <code className="mx-1 rounded bg-black/40 px-1">events.jsonl</code>, rotated and
              gzipped. A record for this machine alone — nothing is sent anywhere.
            </span>
          </span>
        </label>

        <label className="flex items-start gap-2 text-xs text-zinc-300">
          <input
            type="checkbox"
            className={CHECK_CLASS}
            checked={metricsStore}
            onChange={(e) => {
              setMetricsStore(e.target.checked)
              setSaveState('idle')
            }}
          />
          <span>
            Store metric history
            <span className="block text-[11px] text-zinc-500">
              Every sample the dashboard already shows, in a SQLite file the History panel reads
              back. It is history, not a delivery queue: it never buffers anything for Splunk.
            </span>
          </span>
        </label>

        <label className="grid gap-1 text-xs text-zinc-400">
          Keep data for (hours)
          <input
            className={FIELD_CLASS}
            type="number"
            min={RETENTION_HOURS_MIN}
            max={RETENTION_HOURS_MAX}
            value={retentionHours}
            onChange={(e) => {
              setRetentionHours(e.target.value)
              setSaveState('idle')
            }}
            onBlur={() => setRetentionHours(String(clampRetentionHours(Number(retentionHours))))}
          />
          <span className="text-[11px] text-zinc-500">
            {RETENTION_HOURS_MIN}–{RETENTION_HOURS_MAX} hours, for both sinks. Samples are kept at
            the dashboard&apos;s own 1-second cadence, so a day is 86,400 points per series.
          </span>
        </label>
      </div>

      <SettingsSaveBar
        dirty={dirty}
        state={saveState}
        readOnly={readOnly}
        onSave={() => void handleSave()}
      />

      <dl className="grid grid-cols-2 gap-x-4 gap-y-1 text-[11px] text-zinc-500">
        <div className="flex justify-between gap-2">
          <dt>Metric store</dt>
          <dd className="text-zinc-400">
            {formatBytes(local?.store_bytes ?? 0)} of {formatBytes(local?.store_max_bytes ?? 0)}
          </dd>
        </div>
        <div className="flex justify-between gap-2">
          <dt>Samples</dt>
          <dd className="text-zinc-400">{(local?.store_rows ?? 0).toLocaleString()}</dd>
        </div>
        <div className="flex justify-between gap-2">
          <dt>Event file</dt>
          <dd className="text-zinc-400">{formatBytes(local?.events_bytes ?? 0)}</dd>
        </div>
        <div className="flex justify-between gap-2">
          <dt>Disk floor</dt>
          <dd className="text-zinc-400">{formatBytes(local?.store_min_free_bytes ?? 0)} free</dd>
        </div>
      </dl>

      <p className="text-[11px] text-zinc-500">
        The store file holds its high-water mark: SQLite reuses the space a prune frees instead of
        returning it, so the ceiling above is what it may grow to, not space you get back. Sizes and
        paths are server flags (<code>--store-max-bytes</code>,
        <code>--events-file-max-mb</code>) and environment, not settings — a limit a dashboard
        could write is not a limit.
      </p>
    </section>
  )
}
