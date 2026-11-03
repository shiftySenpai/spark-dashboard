import { useState } from 'react'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { DiscoverySettingsSection } from '@/components/DiscoverySettingsSection'
import { EnginesSettingsSection } from '@/components/EnginesSettingsSection'
import { ExportSettingsSection } from '@/components/ExportSettingsSection'
import { LoggingSettingsSection } from '@/components/LoggingSettingsSection'
import { useDiscovery } from '@/hooks/useDiscovery'
import { useExportStatus } from '@/hooks/useExportStatus'
import { useLatestSnapshot } from '@/hooks/useMetricsStore'
import type { DashboardDocument } from '@/lib/dashboard/schema'
import type { SaveOutcome } from '@/lib/dashboard/client'

type SettingsSection = 'engines' | 'discovery' | 'export' | 'logging'

/** How a section is doing right now, which is what the nav is for: an operator
 *  who came in to fix one thing should be able to see which one is broken. */
type SectionTone = 'on' | 'off' | 'warn' | 'error' | 'unknown'

const TONE_CLASS: Record<SectionTone, string> = {
  on: 'bg-green-400',
  off: 'bg-zinc-600',
  warn: 'bg-yellow-400',
  error: 'bg-red-400',
  unknown: 'bg-zinc-700',
}

/** A 6px state dot. `aria-hidden` on purpose: the same fact is spelled out in
 *  the line under the label, so a screen reader gets the words, not a colour. */
function StatusDot({ tone }: { tone: SectionTone }) {
  return <span aria-hidden="true" className={`h-1.5 w-1.5 shrink-0 rounded-full ${TONE_CLASS[tone]}`} />
}

const SECTIONS: { id: SettingsSection; label: string; hint: string }[] = [
  { id: 'engines', label: 'Engines', hint: 'Monitor engines, and hold a key for the ones that need one' },
  // Its own section rather than a block inside Engines: discovery is the one
  // setting that sends traffic to machines the operator did not type one at a
  // time, so it gets its own warning, its own status, and its own switch.
  { id: 'discovery', label: 'LAN discovery', hint: 'Look for engines on networks you name' },
  { id: 'export', label: 'Splunk HEC', hint: 'Send metrics and GPU events to Splunk HEC' },
  // Third section, not a checkbox inside the HEC one: a local sink is not a
  // kind of export, and the pane answers a different question ("what does this
  // machine keep for itself") with a different status (ADR 0007).
  { id: 'logging', label: 'Local logging', hint: 'Keep events and metric history on this host' },
]

interface SettingsDialogProps {
  open: boolean
  onOpenChange: (open: boolean) => void
  /** The loaded configuration document; null until the first read resolves. */
  document: DashboardDocument | null
  /** Storage that cannot be written at all (the instance banner already says so). */
  readOnly: boolean
  save: (document: DashboardDocument) => Promise<SaveOutcome['status']>
}

/**
 * The gear icon's dialog: every host-scoped setting, one section at a time.
 *
 * Two panes rather than one scroll, because each section owns its own Save/Test
 * buttons and its own idea of what is saved — stacked forms would leave an
 * operator guessing which Save wrote which half. SLO settings deliberately stay
 * out (per engine/model, browser-local); this is the host-scoped surface
 * (ADR 0001).
 * Sections keep their state while the dialog is closed (only the popup
 * unmounts), which is why each one re-seeds itself on the open transition.
 */
export function SettingsDialog({
  open,
  onOpenChange,
  document,
  readOnly,
  save,
}: SettingsDialogProps) {
  const [section, setSection] = useState<SettingsSection>('engines')
  const snapshot = useLatestSnapshot()
  // 5 s while open, which is the cadence ADR 0001 gives the dialog. The HEC pane
  // polls for its own detail; this is the nav's one-line answer to "is Splunk
  // getting it", and a second poll while a dialog is open is cheaper than
  // threading a status prop through every pane that already owns its polling.
  const exportStatus = useExportStatus(5000, open)
  // Same reasoning as the HEC line above: a second local poll while a dialog is
  // open is cheaper than threading a status prop into a pane that owns its own.
  const discoveryState = useDiscovery(5000, open)

  const engines = snapshot?.engines ?? []
  const running = engines.filter((engine) => engine.status.type === 'Running').length
  // Running with no metrics is the missing key, and it is the failure an
  // operator most often has to walk into this dialog to fix.
  const starved = engines.filter(
    (engine) => engine.status.type === 'Running' && engine.metrics === null,
  ).length
  const monitored =
    document?.engines?.endpoints.filter((entry) => entry.engine_type !== undefined).length ?? 0

  const engineStatus: { tone: SectionTone; detail: string } =
    engines.length === 0
      ? { tone: monitored > 0 ? 'warn' : 'off', detail: monitored > 0 ? `${monitored} monitored, none answering` : 'none detected' }
      : starved > 0
        ? { tone: 'warn', detail: `${running}/${engines.length} running, ${starved} needs a key` }
        : { tone: 'on', detail: `${running}/${engines.length} running` }

  const hecStatus: { tone: SectionTone; detail: string } = !exportStatus
    ? { tone: 'unknown', detail: 'checking…' }
    : exportStatus.state === 'disabled'
      ? { tone: 'off', detail: 'off' }
      : exportStatus.state === 'down'
        ? { tone: 'error', detail: 'unreachable' }
        : exportStatus.state === 'exporting'
          ? { tone: 'on', detail: 'exporting' }
          : { tone: exportStatus.reachable ? 'on' : 'warn', detail: exportStatus.reachable ? 'on' : 'not reachable' }

  // Prefer what the server says the sinks are doing to what the document asked
  // for: a file that could not be opened is exactly the case the document cannot
  // see, and a server older than the block falls back to the request.
  const logging = exportStatus?.local
    ? { events: exportStatus.local.events_enabled, store: exportStatus.local.store_enabled }
    : document?.logging
      ? { events: document.logging.events_file, store: document.logging.metrics_store }
      : null
  const loggingStatus: { tone: SectionTone; detail: string } = !logging
    ? { tone: 'off', detail: 'off' }
    : logging.events && logging.store
      ? { tone: 'on', detail: 'events + metrics' }
      : logging.events
        ? { tone: 'on', detail: 'events only' }
        : logging.store
          ? { tone: 'on', detail: 'metrics only' }
          : { tone: 'off', detail: 'off' }

  // A sweep that found something is a `warn`, not an `on`: those findings are
  // proposals waiting for a decision, and the dot is the nav's way of saying
  // "there is something to look at in here".
  const discoveryStatus: { tone: SectionTone; detail: string } = !discoveryState
    ? { tone: 'unknown', detail: 'checking…' }
    : !discoveryState.enabled
      ? { tone: 'off', detail: 'off' }
      : discoveryState.scanning
        ? { tone: 'unknown', detail: 'scanning…' }
        : discoveryState.findings.length > 0
          ? { tone: 'warn', detail: `${discoveryState.findings.length} to review` }
          : { tone: 'on', detail: 'on, nothing found' }

  const STATUSES: Record<SettingsSection, { tone: SectionTone; detail: string }> = {
    engines: engineStatus,
    discovery: discoveryStatus,
    export: hecStatus,
    logging: loggingStatus,
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="w-full max-w-2xl">
        <DialogHeader>
          <DialogTitle>Settings</DialogTitle>
          <DialogDescription>Global settings for this dashboard instance.</DialogDescription>
        </DialogHeader>

        // A 192px rail beside the pane is right on a desktop and does not fit
        // inside a phone-width dialog, where a fixed rail pushed the pane out of
        // the popup. Below `sm` the sections become two columns of chips instead.
        <div className="flex flex-col gap-4 sm:flex-row sm:gap-5">
          <nav
            aria-label="Settings sections"
            className="grid shrink-0 grid-cols-2 gap-1 sm:w-48 sm:grid-cols-1 sm:gap-0 sm:space-y-1">
            {SECTIONS.map((entry) => {
              const active = entry.id === section
              const status = STATUSES[entry.id]
              return (
                <button
                  key={entry.id}
                  type="button"
                  aria-current={active || undefined}
                  title={entry.hint}
                  onClick={() => setSection(entry.id)}
                  className={
                    active
                      ? 'block w-full rounded-md bg-white/[0.07] px-2.5 py-1.5 text-left'
                      : 'block w-full rounded-md px-2.5 py-1.5 text-left hover:bg-white/[0.04]'
                  }
                >
                  <span
                    className={
                      active
                        ? 'flex items-center gap-2 text-sm text-zinc-100'
                        : 'flex items-center gap-2 text-sm text-zinc-400 hover:text-zinc-200'
                    }
                  >
                    <StatusDot tone={status.tone} />
                    {entry.label}
                  </span>
                  <span className="mt-0.5 block pl-[14px] text-[11px] leading-snug text-zinc-500">
                    {status.detail}
                  </span>
                </button>
              )
            })}
          </nav>

          <div className="min-w-0 flex-1">
            {section === 'engines' ? (
              <EnginesSettingsSection
                open={open}
                document={document}
                readOnly={readOnly}
                save={save}
              />
            ) : section === 'discovery' ? (
              <DiscoverySettingsSection
                open={open}
                document={document}
                readOnly={readOnly}
                save={save}
              />
            ) : section === 'export' ? (
              <ExportSettingsSection
                open={open}
                document={document}
                readOnly={readOnly}
                save={save}
              />
            ) : (
              <LoggingSettingsSection
                open={open}
                document={document}
                readOnly={readOnly}
                save={save}
              />
            )}
          </div>
        </div>
      </DialogContent>
    </Dialog>
  )
}
