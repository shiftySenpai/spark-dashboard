import { Button } from '@/components/ui/button'
import { SAVE_LIT, SAVE_MUTED } from '@/components/settingsPane'


interface SettingsSaveBarProps {
  dirty: boolean
  state: 'idle' | 'saving' | 'saved' | 'failed'
  readOnly: boolean
  onSave: () => void
  /** A pane whose Save is not plain Save — LAN discovery's first click arms the
   *  scanner rather than writing. */
  label?: string
  /** Set when the pane is dirty but cannot be written yet (an empty required
   *  field): Save stays inert and says why, rather than failing on click. */
  blocked?: string
  /** Anything else the pane wants beside Save — the HEC pane's Disable. */
  children?: React.ReactNode
}

/**
 * The Save row every pane ends with, and the confirmation that it worked.
 *
 * A save rewrites the whole host document, so the button is inert while the pane
 * holds no change, and the copy beside it says why — "greyed out" is never a
 * mystery.
 */
export function SettingsSaveBar({
  dirty,
  state,
  readOnly,
  onSave,
  label,
  blocked,
  children,
}: SettingsSaveBarProps) {
  // "Saved" is the write's own confirmation: it shows the moment the save lands
  // and the panes drop it when the operator edits again (each field's onChange
  // resets `state`), rather than waiting on a poll to decide when it stops
  // being true.
  const confirmed = state === 'saved'
  return (
    <div className="flex flex-wrap items-center gap-2">
      <Button
        size="sm"
        onClick={onSave}
        disabled={!dirty || blocked !== undefined || state === 'saving' || readOnly}
        className={dirty && blocked === undefined ? SAVE_LIT : SAVE_MUTED}
      >
        {label ?? (state === 'saving' ? 'Saving…' : 'Save')}
      </Button>
      {confirmed && (
        <span role="status" className="text-xs text-green-400">
          Saved
        </span>
      )}
      {state === 'failed' && (
        <span role="status" className="text-xs text-red-400">
          Save failed
        </span>
      )}
      {state !== 'failed' && !confirmed && (
        <span
          className={
            blocked !== undefined ? 'text-[11px] text-yellow-400' : 'text-[11px] text-zinc-600'
          }
        >
          {readOnly
            ? 'This instance is read-only'
            : blocked ?? (!dirty && 'Nothing to save')}
        </span>
      )}
      {children}
    </div>
  )
}
