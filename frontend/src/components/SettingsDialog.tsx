import { useCallback, useRef, useState } from 'react'
import { Tabs } from '@base-ui/react/tabs'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Button } from '@/components/ui/button'
import { DiscoverySettingsSection } from '@/components/DiscoverySettingsSection'
import { EnginesSettingsSection } from '@/components/EnginesSettingsSection'
import { ExportSettingsSection } from '@/components/ExportSettingsSection'
import { GpuSettingsSection } from '@/components/GpuSettingsSection'
import { LoggingSettingsSection } from '@/components/LoggingSettingsSection'
import { useGpuInventory } from '@/hooks/useGpuInventory'
import {
  SAVE_LIT,
  type SettingsPaneId,
  type SettingsPaneReport,
} from '@/components/settingsPane'
import { useDiscovery } from '@/hooks/useDiscovery'
import { useExportStatus } from '@/hooks/useExportStatus'
import { useLatestSnapshot } from '@/hooks/useMetricsStore'
import type { DashboardDocument } from '@/lib/dashboard/schema'
import type { SaveOutcome } from '@/lib/dashboard/client'

/** One width for the whole dialog, on purpose: a fixed constant is what keeps
 *  the four panes the same shape, and switching tabs no longer resizes the
 *  popup under the operator. */
const DIALOG_WIDTH = 'w-full max-w-[54rem]'

/** How a section is doing right now, which is what the tab strip is for: an
 *  operator who came in to fix one thing should be able to see which one is
 *  broken. */
type SectionTone = 'on' | 'off' | 'warn' | 'error' | 'unknown'
const TONE_CLASS: Record<SectionTone, string> = {
  on: 'bg-green-400',
  off: 'bg-zinc-600',
  warn: 'bg-yellow-400',
  error: 'bg-red-400',
  unknown: 'bg-zinc-700',
}
/** A 6px state dot. `aria-hidden` on purpose: the same fact is spelled out in
 *  the status line under the strip, so a screen reader gets the words, not a
 *  colour. */
function StatusDot({ tone }: { tone: SectionTone }) {
  return <span aria-hidden="true" className={`h-1.5 w-1.5 shrink-0 rounded-full ${TONE_CLASS[tone]}`} />
}

/** What an unsaved pane looks like in the strip: the tab is amber and says so
 *  in words, because a dot alone is a colour nobody has to explain. */
function UnsavedMark() {
  return (
    <span className="rounded-sm bg-yellow-400/15 px-1 text-[10px] font-medium text-yellow-400">
      unsaved
    </span>
  )
}

const SECTIONS: { id: SettingsPaneId; label: string; hint: string }[] = [
  { id: 'engines', label: 'Engines', hint: 'Monitor engines, and hold a key for the ones that need one' },
  // Its own tab rather than a block inside Engines: discovery is the one
  // setting that sends traffic to machines the operator did not type one at a
  // time, so it gets its own warning, its own status, and its own switch.
  { id: 'discovery', label: 'LAN discovery', hint: 'Look for engines on networks you name' },
  { id: 'export', label: 'Splunk HEC', hint: 'Send metrics and GPU events to Splunk HEC' },
  // Third tab, not a checkbox inside the HEC one: a local sink is not a
  // kind of export, and the pane answers a different question ("what does this
  // machine keep for itself") with a different status (ADR 0007).
  { id: 'logging', label: 'Local logging', hint: 'Keep events and metric history on this host' },
  // The machine's own surface: which cards to read at all. Its own tab
  // because a hidden GPU is invisible everywhere else — the pane that lets
  // you hide one must also show it.
  { id: 'gpus', label: 'GPUs', hint: 'Choose which GPUs this dashboard reads, and see the collector tools this host has' },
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

const CLEAN: Record<SettingsPaneId, boolean> = {
  engines: false,
  discovery: false,
  export: false,
  logging: false,
  gpus: false,
}

function sameLines(a: string[] | undefined, b: string[]): boolean {
  return a !== undefined && a.length === b.length && a.every((line, i) => line === b[i])
}

/**
 * The gear icon's dialog: every host-scoped setting, one tab at a time.
 *
 * Tabs across the top rather than a rail beside the pane: the rail made the
 * popup tall and narrow, and the Save button at the bottom of a long pane
 * scrolled out of reach. One width constant (`DIALOG_WIDTH`) keeps every pane
 * the same shape, and the popup itself no longer scrolls — its body does — so
 * the header and the X stay put.
 *
 * Every pane stays mounted (`keepMounted`) and hidden while inactive, which is
 * what makes the close guard possible: a pane that unmounted on tab switch
 * would drop its drafts, and "you have unsaved changes" could not name them.
 * The panes' status polls therefore run while the dialog is open even when
 * their tab is hidden — the same polls the strip's dots are reading.
 *
 * Each pane ends in its own Save (greyed green until that pane holds a change),
 * and the dialog owns one more write: "Save and close", which merges every
 * dirty pane into a single document, because saving them one after the other
 * would have each send the document it was rendered with and the last would
 * revoke the earlier ones. SLO settings deliberately stay out (per engine/model,
 * browser-local); this is the host-scoped surface (ADR 0001).
 */
export function SettingsDialog({
  open,
  onOpenChange,
  document,
  readOnly,
  save,
}: SettingsDialogProps) {
  const [section, setSection] = useState<SettingsPaneId>('engines')
  // What every pane said about itself on its last render. The latest object is
  // kept in a ref (its `patch`/`save` closures have to be current when a write
  // happens), and only the values the strip and the guard render are state.
  const reports = useRef<Partial<Record<SettingsPaneId, SettingsPaneReport>>>({})
  const [dirtyPanes, setDirtyPanes] = useState<Record<SettingsPaneId, boolean>>(CLEAN)
  const [changes, setChanges] = useState<Partial<Record<SettingsPaneId, string[]>>>({})
  const [guard, setGuard] = useState(false)
  const [guardFailed, setGuardFailed] = useState(false)

  const report = useCallback((pane: SettingsPaneId, next: SettingsPaneReport) => {
    reports.current[pane] = next
    setDirtyPanes((prev) => (prev[pane] === next.dirty ? prev : { ...prev, [pane]: next.dirty }))
    setChanges((prev) => (sameLines(prev[pane], next.changes) ? prev : { ...prev, [pane]: next.changes }))
  }, [])

  // A fresh open needs no reset: the panes unmount with the popup, re-seed on
  // the way back in, and report themselves again before anything is clickable.
  // The guard is only ever meaningful while the dialog is up, so that is the one
  // condition it reads.

  const snapshot = useLatestSnapshot()
  // 5 s while open, which is the cadence ADR 0001 gives the dialog. The HEC pane
  // polls for its own detail; this is the strip's one-line answer to "is Splunk
  // getting it", and a second poll while a dialog is open is cheaper than
  // threading a status prop through every pane that already owns its polling.
  const exportStatus = useExportStatus(5000, open)
  // Same reasoning as the HEC line above: a second local poll while a dialog is
  // open is cheaper than threading a status prop into a pane that owns its own.
  const discoveryState = useDiscovery(5000, open)
  const gpuInventory = useGpuInventory(5000, open)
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
  // proposals waiting for a decision, and the dot is the strip's way of saying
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
  const gpuStatus: { tone: SectionTone; detail: string } = !gpuInventory
    ? { tone: 'unknown', detail: 'checking…' }
    : gpuInventory.gpus.length === 0
      ? { tone: 'off', detail: 'no GPUs detected' }
      : {
          tone: 'on',
          detail: `${gpuInventory.gpus.filter((gpu) => gpu.enabled).length}/${gpuInventory.gpus.length} GPUs monitored`,
        }
  const STATUSES: Record<SettingsPaneId, { tone: SectionTone; detail: string }> = {
    engines: engineStatus,
    discovery: discoveryStatus,
    export: hecStatus,
    logging: loggingStatus,
    gpus: gpuStatus,
  }

  const dirtySections = SECTIONS.filter((entry) => dirtyPanes[entry.id])

  /** The one way this dialog closes. X, Escape and an outside click all arrive
   *  here through `onOpenChange`, so a forgotten Save cannot slip past by the
   *  operator choosing a different way out. */
  const requestClose = useCallback(() => {
    if (dirtySections.length === 0) {
      onOpenChange(false)
      return
    }
    setGuardFailed(false)
    setGuard(true)
  }, [dirtySections.length, onOpenChange])

  /** One write for every dirty pane. Document panes merge into one document —
   *  two saves would each send the document they were rendered with, so the
   *  second would revoke the first. LAN discovery writes its own route. */
  const saveAllAndClose = async () => {
    if (!document) return
    setGuardFailed(false)
    let next: DashboardDocument = document
    let patched = false
    for (const entry of SECTIONS) {
      const pane = reports.current[entry.id]
      if (pane?.dirty && pane.patch) {
        next = pane.patch(next)
        patched = true
      }
    }
    let failed = false
    if (patched && (await save(next)) !== 'saved') failed = true
    for (const entry of SECTIONS) {
      const pane = reports.current[entry.id]
      if (pane?.dirty && pane.save && (await pane.save()) !== 'saved') failed = true
    }
    if (failed) {
      setGuardFailed(true)
      return
    }
    setGuard(false)
    onOpenChange(false)
  }

  const panes: Record<SettingsPaneId, React.ReactElement> = {
    engines: (
      <EnginesSettingsSection open={open} document={document} readOnly={readOnly} save={save} onReport={report} />
    ),
    discovery: (
      <DiscoverySettingsSection open={open} document={document} readOnly={readOnly} save={save} onReport={report} />
    ),
    export: (
      <ExportSettingsSection open={open} document={document} readOnly={readOnly} save={save} onReport={report} />
    ),
    logging: (
      <LoggingSettingsSection open={open} document={document} readOnly={readOnly} save={save} onReport={report} />
    ),
    gpus: (
      <GpuSettingsSection open={open} document={document} readOnly={readOnly} save={save} onReport={report} />
    ),
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (next) onOpenChange(true)
        else requestClose()
      }}
    >
      <DialogContent className={DIALOG_WIDTH}>
        <DialogHeader>
          <DialogTitle>Settings</DialogTitle>
          <DialogDescription>Global settings for this dashboard instance.</DialogDescription>
        </DialogHeader>
        <Tabs.Root
          value={section}
          onValueChange={(value) => setSection(value as SettingsPaneId)}
          className="min-w-0"
        >
          <Tabs.List
            aria-label="Settings sections"
            className="flex flex-wrap gap-1 border-b border-white/[0.06] pb-2"
          >
            {SECTIONS.map((entry) => (
              <Tabs.Tab
                key={entry.id}
                value={entry.id}
                title={entry.hint}
                className={
                  // The active tab carries the same underline the rail used to
                  // give the active row, in the house green.
                  'flex items-center gap-2 rounded-md px-2.5 py-1.5 text-sm outline-none transition-colors focus-visible:ring-1 focus-visible:ring-white/30 aria-[selected=true]:bg-white/[0.07] aria-[selected=true]:text-zinc-100 aria-[selected=true]:shadow-[inset_0_-2px_0_0_#76B900] text-zinc-400 hover:bg-white/[0.04] hover:text-zinc-200'
                }
              >
                <StatusDot tone={STATUSES[entry.id].tone} />
                {entry.label}
                {dirtyPanes[entry.id] && <UnsavedMark />}
              </Tabs.Tab>
            ))}
          </Tabs.List>
          <p className="mt-2 text-[11px] text-zinc-500" role="status">
            {STATUSES[section].detail}
          </p>
          {SECTIONS.map((entry) => (
            // `keepMounted` is load-bearing: it is what keeps a pane's drafts
            // alive across a tab switch, and so what lets the close guard name
            // the changes an operator is about to lose.
            <Tabs.Panel key={entry.id} value={entry.id} keepMounted className="pt-3">
              {panes[entry.id]}
            </Tabs.Panel>
          ))}
        </Tabs.Root>

        {open && guard && (
          // Inside the popup rather than a second Dialog: one focus trap, and the
          // operator is answering about the thing they can still see behind it.
          <div
            role="alertdialog"
            aria-labelledby="settings-guard-title"
            className="absolute inset-0 z-30 flex flex-col gap-3 rounded-lg bg-[#101013] p-6"
          >
            <h3 id="settings-guard-title" className="text-sm font-semibold text-zinc-100">
              Discard changes and close?
            </h3>
            <p className="text-xs text-zinc-400">
              {dirtySections.length === 1
                ? 'This tab still holds a change that has not been written to this host.'
                : 'These tabs still hold changes that have not been written to this host.'}
            </p>
            <ul className="min-h-0 flex-1 space-y-2 overflow-y-auto text-xs">
              {dirtySections.map((entry) => (
                <li key={entry.id} className="space-y-0.5">
                  <span className="text-zinc-300">{entry.label}</span>
                  <ul className="list-disc space-y-0.5 pl-4 text-zinc-400">
                    {(changes[entry.id] ?? []).map((line) => (
                      <li key={line}>{line}</li>
                    ))}
                  </ul>
                </li>
              ))}
            </ul>
            {guardFailed && (
              <p className="text-xs text-red-400">
                Not everything saved — the tabs marked unsaved still hold their changes.
              </p>
            )}
            <div className="flex flex-wrap items-center justify-end gap-2">
              <Button variant="outline" size="sm" onClick={() => onOpenChange(false)}>
                Discard changes and close
              </Button>
              {!readOnly && (
                <Button size="sm" className={SAVE_LIT} onClick={() => void saveAllAndClose()}>
                  Save and close
                </Button>
              )}
            </div>
          </div>
        )}
      </DialogContent>
    </Dialog>
  )
}
