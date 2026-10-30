import { describe, it, expect } from 'vitest'
import { supportsCapability } from './engineCapabilities'

describe('supportsCapability', () => {
  it('vLLM supports every KPI group', () => {
    for (const cap of ['kvCache', 'goodput', 'queueTime', 'latencyPercentiles'] as const) {
      expect(supportsCapability('Vllm', cap)).toBe(true)
    }
  })

  it('llama.cpp hides the groups it genuinely cannot produce', () => {
    // No latency histograms, no KV-usage gauge, no queue-time metric.
    expect(supportsCapability('LlamaCpp', 'kvCache')).toBe(false)
    expect(supportsCapability('LlamaCpp', 'goodput')).toBe(false)
    expect(supportsCapability('LlamaCpp', 'queueTime')).toBe(false)
    expect(supportsCapability('LlamaCpp', 'latencyPercentiles')).toBe(false)
  })

  it('Strata hides the same structural groups as llama.cpp', () => {
    // No KV-usage gauge, no histograms, no queue-time measurement.
    expect(supportsCapability('Strata', 'kvCache')).toBe(false)
    expect(supportsCapability('Strata', 'goodput')).toBe(false)
    expect(supportsCapability('Strata', 'queueTime')).toBe(false)
    expect(supportsCapability('Strata', 'latencyPercentiles')).toBe(false)
  })

  it('Infernix gates no group — histograms and a measured KV cache are both there', () => {
    // TTFT / duration / queue histograms give percentiles and goodput; the KV
    // page pair gives a real usage percentage. Its one gap (no inter-token or
    // per-output-token histogram) is not a gated group.
    for (const cap of ['kvCache', 'goodput', 'queueTime', 'latencyPercentiles'] as const) {
      expect(supportsCapability('Infernix', cap)).toBe(true)
    }
  })

  it('Basalt hides the groups its front has no source for', () => {
    // Same gaps as the Strata front it forked: no KV-usage gauge, no
    // histograms, no measured queue wait.
    expect(supportsCapability('Basalt', 'kvCache')).toBe(false)
    expect(supportsCapability('Basalt', 'goodput')).toBe(false)
    expect(supportsCapability('Basalt', 'queueTime')).toBe(false)
    expect(supportsCapability('Basalt', 'latencyPercentiles')).toBe(false)
    // Everything else the table can gate — throughput, concurrency, counters and
    // speculative decoding — is not gated at all, and Basalt's request FIFO
    // carries the drafts and prefix-cache reuse those tiles read.
  })

  it('null (aggregate / unknown type) assumes full support', () => {
    // An all-models view is the union of its members, and a type this build
    // does not know must never blank a panel it might fill.
    for (const cap of ['kvCache', 'goodput', 'queueTime', 'latencyPercentiles'] as const) {
      expect(supportsCapability(null, cap)).toBe(true)
    }
  })
})
