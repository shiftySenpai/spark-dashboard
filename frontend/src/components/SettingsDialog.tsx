import { useState } from 'react'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { EnginesSettingsSection } from '@/components/EnginesSettingsSection'
import { ExportSettingsSection } from '@/components/ExportSettingsSection'
import type { DashboardDocument } from '@/lib/dashboard/schema'
import type { SaveOutcome } from '@/lib/dashboard/client'

type SettingsSection = 'engines' | 'export'

const SECTIONS: { id: SettingsSection; label: string; hint: string }[] = [
  { id: 'engines', label: 'Engines', hint: 'API keys for engines that require one' },
  { id: 'export', label: 'Splunk HEC', hint: 'Send metrics and GPU events to Splunk HEC' },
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
 *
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

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="w-full max-w-2xl">
        <DialogHeader>
          <DialogTitle>Settings</DialogTitle>
          <DialogDescription>Global settings for this dashboard instance.</DialogDescription>
        </DialogHeader>

        <div className="flex gap-5">
          <nav aria-label="Settings sections" className="w-28 shrink-0 space-y-0.5">
            {SECTIONS.map((entry) => {
              const active = entry.id === section
              return (
                <button
                  key={entry.id}
                  type="button"
                  aria-current={active || undefined}
                  title={entry.hint}
                  onClick={() => setSection(entry.id)}
                  className={
                    active
                      ? 'block w-full rounded-md bg-white/[0.07] px-2.5 py-1.5 text-left text-sm text-zinc-100'
                      : 'block w-full rounded-md px-2.5 py-1.5 text-left text-sm text-zinc-400 hover:bg-white/[0.04] hover:text-zinc-200'
                  }
                >
                  {entry.label}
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
            ) : (
              <ExportSettingsSection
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
