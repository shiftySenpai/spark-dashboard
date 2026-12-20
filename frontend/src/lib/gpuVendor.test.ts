import { describe, expect, it } from 'vitest'

import { gpuVendorMeta } from './gpuVendor'

describe('gpuVendorMeta', () => {
  it('trusts the declared vendor even when the name says otherwise', () => {
    // A renamed or hand-labelled card still wears its PCI vendor's colours.
    expect(gpuVendorMeta({ name: 'Mystery board', vendor: 'amd' })?.vendor).toBe('amd')
    expect(gpuVendorMeta({ name: null, vendor: 'NVIDIA' })?.vendor).toBe('nvidia')
  })

  it('falls back to the name prefix the collector guarantees', () => {
    expect(gpuVendorMeta({ name: 'NVIDIA RTX PRO 6000', vendor: null })?.vendor).toBe('nvidia')
    expect(gpuVendorMeta({ name: 'AMD Radeon RX 9070', vendor: null })?.vendor).toBe('amd')
    expect(gpuVendorMeta({ name: 'Radeon RX 7600', vendor: null })?.vendor).toBe('amd')
    expect(gpuVendorMeta({ name: 'Intel(R) Arc(TM) A770', vendor: null })?.vendor).toBe('intel')
  })

  it('uses the vendors’ published brand colours', () => {
    expect(gpuVendorMeta({ name: 'NVIDIA GB10', vendor: 'nvidia' })?.color).toBe('#76B900')
    expect(gpuVendorMeta({ name: 'AMD GPU (PCI 0x744C)', vendor: 'amd' })?.color).toBe('#ED1C24')
    expect(gpuVendorMeta({ name: 'Intel GPU (PCI 0x56a0)', vendor: 'intel' })?.color).toBe('#00C7F2')
  })

  it('shows nothing rather than a wrong badge', () => {
    expect(gpuVendorMeta({ name: 'Simulated GPU 3', vendor: null })).toBeNull()
    expect(gpuVendorMeta({ name: null, vendor: undefined })).toBeNull()
    expect(gpuVendorMeta(null)).toBeNull()
  })
})
