import { useEffect, useState } from 'react'
import { fetchGpuInventory, type GpuInventory } from '@/lib/gpus'

/**
 * Polls `GET /api/gpus` every `intervalMs` while `active` is true — the same
 * shape as `useDiscovery`. The last good read survives a failed poll: a
 * hiccup should not blank a list of GPUs an operator is toggling.
 */
export function useGpuInventory(intervalMs: number, active: boolean): GpuInventory | null {
  const [inventory, setInventory] = useState<GpuInventory | null>(null)

  useEffect(() => {
    if (!active) return
    let live = true

    const poll = () => {
      void fetchGpuInventory().then((next) => {
        if (live && next) setInventory(next)
      })
    }
    poll()
    const timer = setInterval(poll, intervalMs)

    return () => {
      live = false
      clearInterval(timer)
    }
  }, [intervalMs, active])

  return inventory
}
