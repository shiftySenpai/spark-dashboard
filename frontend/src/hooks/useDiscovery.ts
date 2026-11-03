import { useEffect, useState } from 'react'
import { fetchDiscovery, type DiscoveryStatus } from '@/lib/discovery'

/**
 * Polls `GET /api/discovery` every `intervalMs` while `active` is true.
 *
 * Two seconds rather than the dialog's usual five, and it is cheap to do: the
 * route reads shared state in this process and touches nothing on the network.
 * The pane is watching a sweep that takes tens of seconds, and a status that
 * updates slower than the sweep finishes reads as a hung button.
 *
 * The last good read is kept when a poll fails — a momentary hiccup should not
 * blank a list of findings the operator is in the middle of reading.
 */
export function useDiscovery(intervalMs: number, active: boolean): DiscoveryStatus | null {
  const [status, setStatus] = useState<DiscoveryStatus | null>(null)

  useEffect(() => {
    if (!active) return
    let live = true

    const poll = () => {
      void fetchDiscovery().then((next) => {
        if (live && next) setStatus(next)
      })
    }
    poll()
    const timer = setInterval(poll, intervalMs)

    return () => {
      live = false
      clearInterval(timer)
    }
  }, [intervalMs, active])

  return status
}
