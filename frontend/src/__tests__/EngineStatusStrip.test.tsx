import { beforeEach, describe, expect, it, vi } from 'vitest'
import { render, screen } from '@testing-library/react'
import { EngineStatusStrip } from '@/components/EngineStatusStrip'
import type { MetricsSnapshot } from '@/types/metrics'

// The strip is a read-only view of the live snapshot; mounting the real store
// would need a provider and a socket to say one thing about an engine.
const snapshot = vi.hoisted(() => ({ current: null as MetricsSnapshot | null }))
vi.mock('@/hooks/useMetricsStore', () => ({
  useLatestSnapshot: () => snapshot.current,
}))

function engine(endpoint: string, overrides: Record<string, unknown> = {}) {
  return {
    engine_type: 'Vllm',
    endpoint,
    status: { type: 'Running' },
    model: null,
    metrics: { requests_running: 1 },
    recent_requests: [],
    deployment_mode: 'Native',
    ...overrides,
  }
}

beforeEach(() => {
  snapshot.current = null
})

describe('the header’s engine chips', () => {
  it('says nothing about the host while every engine is on one machine', () => {
    snapshot.current = {
      engines: [engine('http://127.0.0.1:8000'), engine('http://127.0.0.1:8080')],
    } as unknown as MetricsSnapshot
    const { container } = render(<EngineStatusStrip />)

    expect(screen.getAllByText('vLLM')).toHaveLength(2)
    expect(container.textContent).not.toContain('127.0.0.1')
  })

  it('names the machine once a second host appears', () => {
    // Two `vLLM` chips with no host read as one fact twice. The operator cannot
    // tell a second engine from a second machine, which is the difference
    // between "one box is busy" and "the whole fleet is busy".
    snapshot.current = {
      engines: [engine('http://127.0.0.1:8000'), engine('http://192.168.1.202:8080')],
    } as unknown as MetricsSnapshot
    render(<EngineStatusStrip />)

    expect(screen.getByText('127.0.0.1')).toBeInTheDocument()
    expect(screen.getByText('192.168.1.202')).toBeInTheDocument()
  })

  it('keeps the status word in the tooltip, in the same words the pane uses', () => {
    snapshot.current = {
      engines: [engine('http://127.0.0.1:8000', { status: { type: 'Stopped' }, metrics: null })],
    } as unknown as MetricsSnapshot
    render(<EngineStatusStrip />)

    expect(screen.getByTitle('vLLM — stopped (http://127.0.0.1:8000)')).toBeInTheDocument()
  })

  it('shows the error the backend reported rather than a bare status', () => {
    snapshot.current = {
      engines: [
        engine('http://127.0.0.1:8000', { status: { type: 'Error', message: 'port closed' } }),
      ],
    } as unknown as MetricsSnapshot
    render(<EngineStatusStrip />)

    expect(screen.getByTitle('vLLM — port closed')).toBeInTheDocument()
  })

  it('names both engines when two types answer one endpoint', () => {
    // One `:8080` server can be claimed by two rows — an adopted Infernix and
    // a row left behind by a Basalt that once held the port. Keyed by URL
    // alone, the second chip collided with the first and one silently went
    // missing from a list the operator reads as "what is on this host".
    snapshot.current = {
      engines: [
        engine('http://localhost:8080', { engine_type: 'Infernix' }),
        engine('http://localhost:8080', { engine_type: 'Basalt' }),
      ],
    } as unknown as MetricsSnapshot
    render(<EngineStatusStrip />)

    expect(screen.getByTitle('Infernix — serving (http://localhost:8080)')).toBeInTheDocument()
    expect(screen.getByTitle('Basalt — serving (http://localhost:8080)')).toBeInTheDocument()
  })

  it('disappears when there is no engine to name', () => {
    const { container } = render(<EngineStatusStrip />)
    expect(container).toBeEmptyDOMElement()
  })
})
