import { afterEach, describe, expect, it, vi } from 'vitest'
import { fetchDiscovery, requestScan, saveDiscoveryConfig } from '@/lib/discovery'

afterEach(() => {
  vi.unstubAllGlobals()
})

function reply(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  })
}

describe('the discovery client', () => {
  it('treats an unreadable status as no news rather than an error state', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('nope', { status: 500 })))
    expect(await fetchDiscovery()).toBeNull()

    vi.stubGlobal('fetch', vi.fn(async () => Promise.reject(new Error('offline'))))
    expect(await fetchDiscovery()).toBeNull()
  })

  it('reports a refused target list as invalid, with the server’s reasons', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        reply({ errors: [{ target: '10.0.0.0/8', error: 'too wide' }] }, 400),
      ),
    )

    const outcome = await saveDiscoveryConfig(true, ['10.0.0.0/8'])
    expect(outcome.status).toBe('invalid')
    expect(outcome.errors).toEqual([{ target: '10.0.0.0/8', error: 'too wide' }])
  })

  it('says when the server declined to scan', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => reply({ started: false, reason: 'discovery is off' })))
    expect(await requestScan()).toBe(false)

    vi.stubGlobal('fetch', vi.fn(async () => reply({ started: true })))
    expect(await requestScan()).toBe(true)
  })

  it('sends the switch and the targets it was given', async () => {
    const fetchMock = vi.fn(async () => reply({ enabled: true, targets: ['llm.internal'] }))
    vi.stubGlobal('fetch', fetchMock)

    await saveDiscoveryConfig(true, ['llm.internal'])

    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/api/discovery/config')
    expect(init.method).toBe('PUT')
    expect(JSON.parse(String(init.body))).toEqual({ enabled: true, targets: ['llm.internal'] })
  })
})
