import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { GpuSettingsSection } from '@/components/GpuSettingsSection'

const INVENTORY = {
  gpus: [
    { index: 0, name: 'NVIDIA RTX PRO 6000', vendor: 'nvidia', enabled: true },
    { index: 1, name: 'AMD Radeon (PCI 0x13c0)', vendor: 'amd', enabled: true },
  ],
  tools: [
    { name: 'nvidia-smi', found: true, version: 'NVIDIA-SMI version 570.172.08' },
    { name: 'amd-smi', found: false, version: null },
    { name: 'xpu-smi', found: false, version: null },
  ],
}

let puts: { url: string; body: string }[]

beforeEach(() => {
  puts = []
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      if (init?.method === 'PUT') {
        puts.push({ url, body: String(init.body) })
        return new Response('{"disabled":[1]}', { status: 200 })
      }
      return new Response(JSON.stringify(INVENTORY), { status: 200 })
    }),
  )
})

afterEach(() => {
  vi.unstubAllGlobals()
})

function renderPane() {
  return render(
    <GpuSettingsSection
      open
      document={null}
      readOnly={false}
      save={vi.fn(async () => 'saved' as const)}
    />,
  )
}

describe('GpuSettingsSection', () => {
  it('lists every GPU and the collector tools with their versions', async () => {
    renderPane()
    await screen.findByText('NVIDIA RTX PRO 6000')
    expect(screen.getByText('AMD Radeon (PCI 0x13c0)')).toBeTruthy()
    expect(screen.getByText('NVIDIA-SMI version 570.172.08')).toBeTruthy()
    // Absent tools say so plainly — a documented fallback, not a fault.
    expect(screen.getAllByText('not installed').length).toBe(2)
  })

  it('a toggle writes the full disabled set immediately, with no Save', async () => {
    renderPane()
    const amdSwitch = await screen.findByRole('switch', { name: /AMD Radeon/ })
    fireEvent.click(amdSwitch)
    await waitFor(() => expect(puts.length).toBe(1))
    expect(puts[0].url).toBe('/api/gpus/config')
    expect(JSON.parse(puts[0].body)).toEqual({ disabled: [1] })
    // The switch answers at once, ahead of the next poll.
    expect((amdSwitch as HTMLButtonElement).getAttribute('aria-checked')).toBe('false')
  })

  it('a failed write puts the switches back to the server truth', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (_url: string, init?: RequestInit) =>
        init?.method === 'PUT'
          ? new Response('no', { status: 500 })
          : new Response(JSON.stringify(INVENTORY), { status: 200 }),
      ),
    )
    renderPane()
    const amdSwitch = await screen.findByRole('switch', { name: /AMD Radeon/ })
    fireEvent.click(amdSwitch)
    await screen.findByText(/could not be written/)
    expect((amdSwitch as HTMLButtonElement).getAttribute('aria-checked')).toBe('true')
  })
})
