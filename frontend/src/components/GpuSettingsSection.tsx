import { useState } from 'react'

import { useSettingsPaneReport, type SettingsPaneReporter } from '@/components/settingsPane'
import { useGpuInventory } from '@/hooks/useGpuInventory'
import { GpuDeviceLabel } from './grid/panels/engineIdentity'
import { saveGpuSelection } from '@/lib/gpus'
import type { SaveOutcome } from '@/lib/dashboard/client'
import type { DashboardDocument } from '@/lib/dashboard/schema'

interface GpuSettingsSectionProps {
  open: boolean
  document: DashboardDocument | null
  readOnly: boolean
  save: (document: DashboardDocument) => Promise<SaveOutcome['status']>
  onReport?: SettingsPaneReporter
}

/**
 * The GPU switchboard: which cards this dashboard reads, and whether the
 * collector tools this host could use are actually here.
 *
 * Two deliberate departures from the other panes. First, there is no Save
 * button: the selection has its own route (like LAN discovery) and each
 * toggle writes it the moment it flips — the collector applies it on the next
 * tick, so a report of `dirty: false` is the truth, not a shortcut. Second,
 * the list comes from the server's inventory rather than the document: which
 * cards exist is a fact about the machine, and a switched-off card stays in
 * the list (its toggle is the only way back).
 *
 * The tool block below says what this host can collect: an absent `amd-smi`
 * or `xpu-smi` is a documented fallback, not a fault (see the README), so it
 * reads as grey, not red — the NVIDIA line is the one that should never be
 * grey on a machine you expected GPU metrics from.
 */
export function GpuSettingsSection({ open, readOnly, onReport }: GpuSettingsSectionProps) {
  const inventory = useGpuInventory(5000, open)
  // Optimistic overrides while a PUT is in flight, keyed by index; entries
  // drop out once a poll agrees (or the poll after a failed PUT restores
  // the server's truth).
  const [overrides, setOverrides] = useState<Record<number, boolean>>({})
  const [failed, setFailed] = useState(false)

  useSettingsPaneReport('gpus', { dirty: false, changes: [] }, onReport)

  const gpus = inventory?.gpus ?? []
  // An override that the server agreed with is indistinguishable from the
  // polled truth, so stale entries are harmless; a failed write clears them.
  const enabledOf = (gpu: { index: number; enabled: boolean }) => overrides[gpu.index] ?? gpu.enabled

  const flip = async (index: number, on: boolean) => {
    const next = { ...overrides, [index]: on }
    setOverrides(next)
    setFailed(false)
    const disabled = gpus.filter((gpu) => !(next[gpu.index] ?? gpu.enabled)).map((gpu) => gpu.index)
    if (!(await saveGpuSelection(disabled))) {
      setFailed(true)
      setOverrides({})
    }
  }

  return (
    <div className="flex flex-col gap-3">
      {!inventory ? (
        <p className="text-xs text-zinc-500">Asking this host what GPUs it has…</p>
      ) : gpus.length === 0 ? (
        <p className="text-xs text-zinc-500">
          No GPUs detected — no NVML devices, and no AMD or Intel card under /sys/class/drm.
        </p>
      ) : (
        <ul className="flex flex-col gap-1.5">
          {gpus.map((gpu) => {
            const on = enabledOf(gpu)
            const label = gpu.name ?? `GPU ${gpu.index}`
            return (
              <li
                key={gpu.index}
                className="flex items-center gap-3 rounded-md border border-white/[0.06] bg-white/[0.03] px-3 py-2"
              >
                <div className="min-w-0 flex-1">
                  <GpuDeviceLabel
                    gpu={{ name: gpu.name, vendor: gpu.vendor }}
                    text={label}
                    className="block truncate text-xs text-zinc-200"
                  />
                  <p className="text-[10px] text-zinc-500">
                    index {gpu.index} · {on ? 'monitored' : 'hidden from every panel, the history, and the export'}
                  </p>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={on}
                  aria-label={`Monitor ${label}`}
                  disabled={readOnly}
                  onClick={() => void flip(gpu.index, !on)}
                  className={`relative h-4 w-7 shrink-0 rounded-full transition-colors disabled:opacity-40 ${
                    on ? 'bg-[#76B900]' : 'bg-white/15'
                  }`}
                >
                  <span
                    className={`absolute top-0.5 h-3 w-3 rounded-full bg-white transition-all ${
                      on ? 'left-3.5' : 'left-0.5'
                    }`}
                  />
                </button>
              </li>
            )
          })}
        </ul>
      )}

      {failed && (
        <p className="text-xs text-red-400">
          The selection could not be written — the switches show what the server last accepted.
        </p>
      )}

      {inventory && inventory.tools.length > 0 && (
        <div>
          <p className="mb-1 text-[10px] font-medium tracking-wide text-zinc-500 uppercase">
            Collector tools on this host
          </p>
          <ul className="flex flex-col gap-1">
            {inventory.tools.map((tool) => (
              <li key={tool.name} className="flex items-center gap-2 text-xs">
                <span
                  aria-hidden="true"
                  className={`h-1.5 w-1.5 shrink-0 rounded-full ${tool.found ? 'bg-[#76B900]' : 'bg-zinc-600'}`}
                />
                <span className={tool.found ? 'text-zinc-300' : 'text-zinc-600'}>{tool.name}</span>
                <span className="truncate font-mono text-[10px] text-zinc-500">
                  {tool.found ? (tool.version ?? 'installed') : 'not installed'}
                </span>
              </li>
            ))}
          </ul>
          <p className="mt-1 text-[10px] leading-snug text-zinc-600">
            AMD cards report through sysfs with or without <span className="text-zinc-500">amd-smi</span>;
            Intel cards need <span className="text-zinc-500">xpu-smi</span> for any numbers at all.
          </p>
        </div>
      )}
    </div>
  )
}
