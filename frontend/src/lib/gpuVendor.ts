import type { GpuMetrics } from '@/types/metrics'

export type GpuVendor = 'nvidia' | 'amd' | 'intel'

/** The mark and colour a GPU's name wears on the dashboard. */
export interface GpuVendorMeta {
  vendor: GpuVendor
  icon: string
  color: string
}

/**
 * The three vendors' published brand colours — NVIDIA's GeForce green, AMD's
 * red, and Intel's rebrand light azure (its corporate deep blue is too dark
 * to read on the #151519 cards). The marks are the same vendor SVGs the model
 * badges use, under the same rule: a vendor with no shipped mark shows no
 * badge rather than a wrong one.
 */
const VENDOR_META: Record<GpuVendor, GpuVendorMeta> = {
  nvidia: { vendor: 'nvidia', icon: '/icons/providers/nvidia.svg', color: '#76B900' },
  amd: { vendor: 'amd', icon: '/icons/providers/amd.svg', color: '#ED1C24' },
  intel: { vendor: 'intel', icon: '/icons/providers/intel.svg', color: '#00C7F2' },
}

/**
 * Colour-and-mark metadata for one GPU. The collector's `vendor` field (from
 * the PCI ID) is authoritative; the name fallback keeps snapshots written
 * before the field existed — and the name is one the collector guarantees a
 * vendor prefix on. Unknown vendors render plain, never misbadged.
 *
 * Only ever call this with a GPU: name prefixes like "AMD " also open CPU
 * model names, and those belong to the CPU, not a GPU tile.
 */
export function gpuVendorMeta(
  gpu: Pick<GpuMetrics, 'name' | 'vendor'> | null | undefined,
): GpuVendorMeta | null {
  if (!gpu) return null
  const declared = gpu.vendor?.toLowerCase()
  if (declared === 'nvidia' || declared === 'amd' || declared === 'intel') {
    return VENDOR_META[declared]
  }
  const name = (gpu.name ?? '').toLowerCase()
  if (/^(nvidia|geforce|tesla|quadro)/.test(name)) return VENDOR_META.nvidia
  if (name.startsWith('amd') || name.includes('radeon')) return VENDOR_META.amd
  if (name.startsWith('intel')) return VENDOR_META.intel
  return null
}
