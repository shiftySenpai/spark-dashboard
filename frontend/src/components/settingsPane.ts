import { useEffect, useRef } from 'react'
import type { SaveOutcome } from '@/lib/dashboard/client'
import type { DashboardDocument } from '@/lib/dashboard/schema'

/** One tab of the Settings dialog. The id is how a pane names itself to the
 *  dialog that hosts it. */
export type SettingsPaneId = 'engines' | 'discovery' | 'export' | 'logging' | 'gpus'

/**
 * What a pane tells the dialog about itself.
 *
 * A pane writes its own Save with the `save` prop it was given. The dialog
 * needs the same facts for one thing it can only do itself: "Save and close",
 * where several dirty panes have to land in a single write. Two panes saving
 * one after the other would each send back the `document` prop they were
 * rendered with, and the second would revoke whatever the first wrote — so
 * document panes describe their edits as a `patch` and the dialog merges them.
 *
 * A pane that writes somewhere other than the document (LAN discovery has its
 * own route) supplies `save` instead.
 */
export interface SettingsPaneReport {
  /** Whether this pane holds an edit that has not been written. Drives the Save
   *  button's lit/greyed state and the tab's unsaved marker. */
  dirty: boolean
  /** One short line per pending change, for the close guard's list. */
  changes: string[]
  patch?: (document: DashboardDocument) => DashboardDocument
  save?: () => Promise<SaveOutcome['status']>
}

export type SettingsPaneReporter = (pane: SettingsPaneId, report: SettingsPaneReport) => void

/**
 * Hand this pane's report to the dialog.
 *
 * It runs on every render on purpose: a report is cheap, the dialog ignores one
 * whose values it already has, and any dep list short of the whole pane state
 * would leave the dialog holding a stale `patch` closure that writes yesterday's
 * field values.
 */
export function useSettingsPaneReport(
  pane: SettingsPaneId,
  report: SettingsPaneReport,
  onReport: SettingsPaneReporter | undefined,
): void {
  const latest = useRef({ report, onReport })
  // Both effects run on every render, in this order: the first refreshes what
  // the second will hand up. Assigning the ref during render instead would be a
  // render-phase mutation React has no use for.
  useEffect(() => {
    latest.current = { report, onReport }
  })
  useEffect(() => {
    latest.current.onReport?.(pane, latest.current.report)
  })
}

/**
 * The two states of a pane's Save button, kept here so the dialog's "Save and
 * close" and a pane's own Save cannot drift apart: muted green while the pane
 * holds nothing the host does not already have, lit while it does.
 */
export const SAVE_MUTED =
  'border-green-400/20 bg-green-400/[0.06] text-green-400/40 shadow-none disabled:opacity-100'
export const SAVE_LIT =
  'bg-[#76B900] text-black shadow-[0_0_14px_rgba(118,185,0,0.35)] hover:bg-[#8ad000]'
