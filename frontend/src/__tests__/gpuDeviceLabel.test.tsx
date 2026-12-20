import { render } from '@testing-library/react'
import { describe, expect, it } from 'vitest'

import { GpuDeviceLabel } from '@/components/grid/panels/engineIdentity'

describe('GpuDeviceLabel', () => {
  it('wears the vendor mark and paints the name in the brand colour', () => {
    const { container, getByText } = render(
      <GpuDeviceLabel
        gpu={{ name: 'AMD Radeon RX 9070', vendor: 'amd' }}
        text="Radeon RX 9070"
      />,
    )
    const img = container.querySelector('img')
    expect(img?.getAttribute('src')).toBe('/icons/providers/amd.svg')
    const label = getByText('Radeon RX 9070')
    expect(label.getAttribute('style')).toContain('color')
    expect(label.closest('span')?.getAttribute('style')).toMatch(/rgb\(237,\s*28,\s*36\)|#ED1C24/i)
  })

  it('renders plain for an unknown vendor — no borrowed badge', () => {
    const { container } = render(
      <GpuDeviceLabel gpu={{ name: 'Mystery board', vendor: null }} text="Mystery" className="text-zinc-600" />,
    )
    expect(container.querySelector('img')).toBeNull()
    const label = container.querySelector('span')
    expect(label?.getAttribute('style')).toBeNull()
    expect(label?.className).toContain('text-zinc-600')
  })
})
