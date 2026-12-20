/**
 * The GPU monitor selection — the client of `GET/PUT /api/gpus*`.
 *
 * The server (`src/gpus.rs`) owns the facts: every detected card (enabled or
 * not), and whether `nvidia-smi`, `amd-smi` and `xpu-smi` can be run here.
 * What lives here is the operator's side: which cards this dashboard reads,
 * applied live by the collector — no restart, and no draft: a flipped toggle
 * is already saved, which is why the pane never reports itself dirty.
 */

export interface GpuInventoryGpu {
  index: number
  name: string | null
  vendor: string | null
  enabled: boolean
}

export interface GpuToolStatus {
  name: string
  found: boolean
  version: string | null
}

export interface GpuInventory {
  gpus: GpuInventoryGpu[]
  tools: GpuToolStatus[]
}

const STATUS_URL = '/api/gpus'
const CONFIG_URL = '/api/gpus/config'

export async function fetchGpuInventory(): Promise<GpuInventory | null> {
  try {
    const response = await fetch(STATUS_URL)
    if (!response.ok) return null
    return (await response.json()) as GpuInventory
  } catch {
    return null
  }
}

/** Replace the disabled-index set. True on a 2xx; the pane reverts its
 *  optimistic row on anything else. */
export async function saveGpuSelection(disabled: number[]): Promise<boolean> {
  try {
    const response = await fetch(CONFIG_URL, {
      method: 'PUT',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ disabled }),
    })
    return response.ok
  } catch {
    return false
  }
}
