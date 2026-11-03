import { describe, expect, it } from 'vitest'
import {
  endpointHost,
  endpointIsLoopback,
  endpointPort,
  engineProvenance,
  engineRowState,
  sortHosts,
} from '@/lib/engineEndpoints'
import type { EngineStatus } from '@/types/metrics'

const running: EngineStatus = { type: 'Running' }
const stopped: EngineStatus = { type: 'Stopped' }
const errored: EngineStatus = { type: 'Error', message: 'boom' }

describe('reading an endpoint as a machine', () => {
  it('puts two engines on one machine under one host', () => {
    // The whole reason for grouping: an operator asking "is mcraft up" is not
    // asking about a port, and a pane that lists `:8080` and `:8000` as two
    // separate facts hides that one machine has both.
    expect(endpointHost('http://192.168.1.202:8080')).toBe('192.168.1.202')
    expect(endpointHost('http://192.168.1.202:8000')).toBe(endpointHost('http://192.168.1.202:8080'))
    expect(endpointHost('https://llm.internal')).toBe('llm.internal')
  })

  it('keeps an IPv6 host intact rather than cutting it at a colon', () => {
    expect(endpointHost('http://[fe80::1]:8080')).toBe('fe80::1')
  })

  it('falls back to the raw string on an endpoint that is not a URL', () => {
    // The parser accepts any string here, and a hand-edited document can hold
    // anything. Dropping the row would hide the key or adoption it carries.
    expect(endpointHost('not a url')).toBe('not a url')
  })

  it('names the default port instead of reporting none', () => {
    expect(endpointPort('https://llm.internal')).toBe('443')
    expect(endpointPort('http://llm.internal')).toBe('80')
    expect(endpointPort('http://llm.internal:8080')).toBe('8080')
  })

  it('claims only loopback is this machine', () => {
    // An engine on this box's LAN address is indistinguishable, from a URL, from
    // one on another box — so a hostname is never labelled remote either.
    expect(endpointIsLoopback('http://localhost:8080')).toBe(true)
    expect(endpointIsLoopback('http://127.0.0.1:18500')).toBe(true)
    expect(endpointIsLoopback('http://[::1]:8080')).toBe(true)
    expect(endpointIsLoopback('http://127.0.1.1:8080')).toBe(true)
    expect(endpointIsLoopback('http://192.168.1.202:8080')).toBe(false)
    expect(endpointIsLoopback('http://mcraft.local:8080')).toBe(false)
  })

  it('lists this machine before the named hosts', () => {
    expect(sortHosts(['mcraft.local', 'localhost', 'alpha.internal'])).toEqual([
      'localhost',
      'alpha.internal',
      'mcraft.local',
    ])
  })
})

describe('what a row can honestly say about an endpoint', () => {
  it('mirrors the wire status when there is one', () => {
    expect(engineRowState(running, true)).toBe('running')
    expect(engineRowState(stopped, true)).toBe('stopped')
    expect(engineRowState(errored, false)).toBe('error')
  })

  it('separates an endpoint being watched from one only holding a key', () => {
    // Both are "the dashboard reports nothing". One is a problem to fix and the
    // other is a key parked for an engine that is not running yet.
    expect(engineRowState(null, true)).toBe('no-answer')
    expect(engineRowState(null, false)).toBe('unseen')
  })

  it('says how the dashboard came to know an endpoint', () => {
    expect(engineProvenance(true, false, false)).toBe('detected here')
    expect(engineProvenance(true, false, true)).toBe('detected, key stored')
    expect(engineProvenance(true, true, false)).toBe('detected + monitored')
    expect(engineProvenance(false, true, false)).toBe('monitored')
    expect(engineProvenance(false, false, true)).toBe('key only')
  })
})
