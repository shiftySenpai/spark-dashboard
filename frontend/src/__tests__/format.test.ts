import { describe, it, expect } from 'vitest'
import {
  coverageNote,
  formatAge,
  formatBytes,
  formatCompactTokens,
  formatContextLength,
  formatExactTokens,
  formatAcceptanceLength,
  formatEndpoint,
  engineDescription,
  engineDisplayName,
  engineIconPath,
  engineModelLabel,
  formatLoadedModelSize,
  formatUnloadTime,
  metricGroupName,
  metricGroupsPhrase,
  metricsRefusedMessage,
  modelMetadataWarning,
  NOT_REPORTED,
  notReportedByAnyMessage,
  notReportedMessage,
  shortGpuName,
  apiKeySourceLabel,
  whole,
  roundWhole,
} from '../lib/format'
import { HF_QWEN, TINYLLAMA, ollamaEngine } from '../test/ollama'
import { METRIC_GROUPS, type EngineType, type ModelInfo } from '../types/metrics'

const GIB = 1_073_741_824
const MIB = 1_048_576

describe('whole', () => {
  it('is whole from 1 up and keeps one decimal below 1', () => {
    expect(whole(120.4)).toBe('120')
    expect(whole(120.6)).toBe('121')
    expect(whole(1)).toBe('1')
    expect(whole(0.4)).toBe('0.4')
    expect(whole(0)).toBe('0.0')
    // The chart's copy of the same rule, as a number.
    expect(roundWhole(120.6)).toBe(121)
    expect(roundWhole(0.4)).toBe(0.4)
  })
})

describe('formatBytes', () => {
  it('uses binary GiB under the "GB" label', () => {
    expect(formatBytes(2 * GIB)).toBe('2 GB')
  })

  it('uses binary MiB under the "MB" label', () => {
    expect(formatBytes(5 * MIB)).toBe('5 MB')
  })

  it('falls back to KB below 1 MiB', () => {
    expect(formatBytes(2048)).toBe('2 KB')
  })
})

describe('formatCompactTokens', () => {
  it('renders -- for null, negative, or non-finite', () => {
    expect(formatCompactTokens(null)).toBe('--')
    expect(formatCompactTokens(-5)).toBe('--')
    expect(formatCompactTokens(Number.NaN)).toBe('--')
  })

  it('shows raw integers below 1000', () => {
    expect(formatCompactTokens(0)).toBe('0')
    expect(formatCompactTokens(999)).toBe('999')
    expect(formatCompactTokens(999.6)).toBe('1000')
  })

  it('abbreviates with K/M/B/T, whole at every step', () => {
    expect(formatCompactTokens(1000)).toBe('1K')
    expect(formatCompactTokens(1234)).toBe('1K')
    expect(formatCompactTokens(4321)).toBe('4K')
    expect(formatCompactTokens(1_000_000)).toBe('1M')
    expect(formatCompactTokens(1_250_000_000)).toBe('1B')
    expect(formatCompactTokens(3.4e12)).toBe('3T')
  })
})

describe('formatExactTokens', () => {
  it('renders -- for null, negative, or non-finite', () => {
    expect(formatExactTokens(null)).toBe('--')
    expect(formatExactTokens(-5)).toBe('--')
    expect(formatExactTokens(Number.NaN)).toBe('--')
  })

  it('shows the full figure with thousands separators', () => {
    expect(formatExactTokens(0)).toBe('0')
    expect(formatExactTokens(999)).toBe('999')
    expect(formatExactTokens(1_000_000)).toBe('1,000,000')
    expect(formatExactTokens(156_042_324)).toBe('156,042,324')
    expect(formatExactTokens(1_234_567.8)).toBe('1,234,568')
  })
})

describe('formatAcceptanceLength', () => {
  it('renders -- for null, negative, or non-finite', () => {
    expect(formatAcceptanceLength(null)).toBe('--')
    expect(formatAcceptanceLength(-1)).toBe('--')
    expect(formatAcceptanceLength(Number.NaN)).toBe('--')
    expect(formatAcceptanceLength(Number.POSITIVE_INFINITY)).toBe('--')
  })

  it('formats accepted-tokens-per-draft whole, one decimal under 1', () => {
    expect(formatAcceptanceLength(3)).toBe('3')
    expect(formatAcceptanceLength(3.4167)).toBe('3')
    expect(formatAcceptanceLength(0.75)).toBe('0.8')
    expect(formatAcceptanceLength(0)).toBe('0.0')
  })
})

describe('formatEndpoint', () => {
  it('keeps the host and port an operator configured', () => {
    expect(formatEndpoint('http://localhost:8000')).toBe('localhost:8000')
    expect(formatEndpoint('https://gpu-node-2.internal:8443/v1')).toBe('gpu-node-2.internal:8443')
  })

  it('keeps a default port that the URL leaves implicit', () => {
    // Two engines can differ only by scheme, so dropping the host would be
    // worse than showing no port.
    expect(formatEndpoint('http://localhost')).toBe('localhost')
  })

  it('falls back to the endpoint as stored when it is not a URL', () => {
    // The operator has to be able to match the label against their config,
    // whatever shape the endpoint came in.
    expect(formatEndpoint('localhost:8000')).toBe('localhost:8000')
    expect(formatEndpoint('')).toBe('')
  })
})

describe('formatAge', () => {
  it('reads in the coarsest unit that still says when', () => {
    expect(formatAge(59_000, 60_000)).toBe('1s')
    expect(formatAge(0, 59_000)).toBe('59s')
    expect(formatAge(0, 60_000)).toBe('1m')
    expect(formatAge(0, 59 * 60_000)).toBe('59m')
    expect(formatAge(0, 60 * 60_000)).toBe('1h')
  })

  it('rounds down, so nothing reads as older than it is', () => {
    expect(formatAge(0, 1999)).toBe('1s')
  })

  it('does not go negative on an event stamped past the newest sample', () => {
    // Snapshots coalesce, so an event can carry a timestamp the reference
    // reading has not caught up to yet.
    expect(formatAge(5000, 1000)).toBe('0s')
  })
})

describe('engineDescription', () => {
  it('names the provider and the instance', () => {
    // Both halves are needed: a host can run several engines of one provider,
    // which is exactly when a panel has to say which one it shows.
    expect(engineDescription({ engine_type: 'Vllm', endpoint: 'http://localhost:8001' })).toBe(
      'vLLM localhost:8001',
    )
  })
})

describe('engineDisplayName and engineIconPath', () => {
  it('names each engine type and points at its own icon', () => {
    expect(engineDisplayName('Vllm')).toBe('vLLM')
    expect(engineIconPath('Vllm')).toBe('/icons/vllm.svg')
    expect(engineDisplayName('Sglang')).toBe('SGLang')
    expect(engineIconPath('Sglang')).toBe('/icons/sglang.svg')
    expect(engineDisplayName('LlamaCpp')).toBe('llama.cpp')
    expect(engineIconPath('LlamaCpp')).toBe('/icons/llamacpp.svg')
  })

  it('names an Ollama engine and points at its own icon', () => {
    expect(engineDisplayName('Ollama')).toBe('Ollama')
    expect(engineIconPath('Ollama')).toBe('/icons/ollama.svg')
    expect(engineDescription({ engine_type: 'Ollama', endpoint: 'http://localhost:11434' })).toBe(
      'Ollama localhost:11434',
    )
  })

  it('names the extra engines this fork detects, each with its own icon', () => {
    expect(engineDisplayName('Strata')).toBe('Strata')
    expect(engineIconPath('Strata')).toBe('/icons/strata.svg')
    expect(engineDisplayName('Infernix')).toBe('Infernix')
    expect(engineIconPath('Infernix')).toBe('/icons/infernix.svg')
    // Basalt is a fork of Strata and a separate EngineType, so it needs both.
    expect(engineDisplayName('Basalt')).toBe('Basalt')
    expect(engineIconPath('Basalt')).toBe('/icons/basalt.svg')
  })

  it('gives every engine a name and a mark of its own', () => {
    // The whole point of the chip is telling engines apart at a glance — an
    // icon or label two engines share makes the panel lie. This record is also
    // the compile-time tripwire: a new EngineType has to be added here.
    const all: Record<EngineType, true> = {
      Vllm: true,
      Sglang: true,
      Ollama: true,
      LlamaCpp: true,
      Strata: true,
      Infernix: true,
      Basalt: true,
    }
    const types = Object.keys(all) as EngineType[]
    const names = types.map(engineDisplayName)
    const icons = types.map(engineIconPath)
    expect(new Set(names).size).toBe(types.length)
    expect(new Set(icons).size).toBe(types.length)
    expect(names.every((n) => n.trim().length > 0)).toBe(true)
    expect(icons.every((i) => i.startsWith('/icons/') && i.endsWith('.svg'))).toBe(true)
  })
})

describe('engineModelLabel', () => {
  const served = (name: string): ModelInfo => ({
    name,
    parameter_size: null,
    quantization: null,
    precision: null,
    tensor_type: null,
    model_type: null,
    pipeline_tag: null,
  })

  it('names a single-model engine by its model, without the organization prefix', () => {
    expect(engineModelLabel({ model: served('Qwen/Qwen3-8B') })).toBe('Qwen3-8B')
    expect(engineModelLabel({ model: served('Qwen/Qwen3-8B'), loaded_models: null })).toBe(
      'Qwen3-8B',
    )
  })

  it('leaves the absence of a single-model engine’s model to the caller', () => {
    // Each place words it differently — the identity row omits it, the Engine
    // panel tells a refused name apart from none — so there is no one answer.
    expect(engineModelLabel({ model: null })).toBeNull()
    expect(engineModelLabel({ model: served('') })).toBeNull()
  })

  it('says an Ollama engine with nothing loaded has no model loaded', () => {
    expect(engineModelLabel(ollamaEngine([]))).toBe('No model loaded')
  })

  it('names an Ollama engine holding one model by that model', () => {
    expect(engineModelLabel(ollamaEngine([TINYLLAMA]))).toBe('tinyllama:latest')
    // The same treatment as a single-model engine's name: the organization
    // goes, the tag stays.
    expect(engineModelLabel(ollamaEngine([HF_QWEN]))).toBe('Qwen3-8B-GGUF:Q4_K_M')
  })

  it('names an Ollama engine holding several by the first and how many more', () => {
    expect(engineModelLabel(ollamaEngine([HF_QWEN, TINYLLAMA]))).toBe(
      'Qwen3-8B-GGUF:Q4_K_M +1 more',
    )
    expect(
      engineModelLabel(
        ollamaEngine([HF_QWEN, TINYLLAMA, { ...TINYLLAMA, name: 'tinyllama:q8' }]),
      ),
    ).toBe('Qwen3-8B-GGUF:Q4_K_M +2 more')
  })

  it('goes by the list, not by a model the snapshot also carries', () => {
    // The backend sends `model: null` beside a list; the list is the only truth.
    expect(engineModelLabel({ model: served('Qwen/Qwen3-8B'), loaded_models: [] })).toBe(
      'No model loaded',
    )
  })
})

describe('formatLoadedModelSize', () => {
  it('reads a model wholly in GPU memory as its size alone', () => {
    // The captured tinyllama: 800454656 bytes, all of it in VRAM.
    expect(formatLoadedModelSize(TINYLLAMA)).toBe('763 MB')
  })

  it('adds the VRAM share of a model partly offloaded to the CPU', () => {
    expect(formatLoadedModelSize(HF_QWEN)).toBe('6 GB (4 GB VRAM)')
  })
})

describe('formatContextLength', () => {
  it('names a window in binary thousands of tokens', () => {
    // The captured tinyllama's window.
    expect(formatContextLength(TINYLLAMA.context_length)).toBe('2K ctx')
    expect(formatContextLength(131072)).toBe('128K ctx')
    expect(formatContextLength(40960)).toBe('40K ctx')
  })

  it('rounds a window that is not a whole number of K', () => {
    expect(formatContextLength(32000)).toBe('31K ctx')
  })

  it('counts a window under 1024 in tokens, and omits an unknown or empty one', () => {
    expect(formatContextLength(512)).toBe('512 ctx')
    expect(formatContextLength(null)).toBeNull()
    expect(formatContextLength(0)).toBeNull()
  })
})

describe('formatUnloadTime', () => {
  it('reads the unload time as the viewer\'s local clock time', () => {
    // The captured tinyllama's expiry; the expectation is derived from the same
    // instant so it holds in any time zone and locale.
    const clock = new Date('2026-10-16T10:54:20.322299928+02:00').toLocaleTimeString([], {
      hour: '2-digit',
      minute: '2-digit',
    })
    expect(formatUnloadTime(TINYLLAMA.expires_at)).toBe(`Unloads at ${clock}`)
  })

  it('gives nothing for an absent or unreadable time', () => {
    expect(formatUnloadTime(null)).toBeNull()
    expect(formatUnloadTime('not a time')).toBeNull()
  })
})

describe('modelMetadataWarning', () => {
  it('warns only on the auth rejection, which the operator can fix dashboard-side', () => {
    expect(modelMetadataWarning('AuthRequired')).toBe(
      'Engine requires authentication — set its API key in Settings to read the model name.',
    )
  })

  it('stays silent for every non-auth reason', () => {
    // A merely unreachable /v1/models is already told by the engine status,
    // and a key would not help — warning here would send an operator fixing
    // the wrong thing. Absent covers older backends without the field.
    expect(modelMetadataWarning('Unavailable')).toBeNull()
    expect(modelMetadataWarning(null)).toBeNull()
    expect(modelMetadataWarning(undefined)).toBeNull()
  })
})

describe('apiKeySourceLabel', () => {
  it('names where the token in play came from', () => {
    // A key read off the engine's own launch is the one the operator never
    // typed, so it must not look like a stored setting.
    expect(apiKeySourceLabel('discovered')).toBe('Read from the engine’s own configuration')
    expect(apiKeySourceLabel('document')).toBe('Saved here')
    expect(apiKeySourceLabel('operator')).toBe('From a start-up flag')
  })

  it('says nothing when the engine is polled unauthenticated', () => {
    expect(apiKeySourceLabel(null)).toBeNull()
    expect(apiKeySourceLabel(undefined)).toBeNull()
  })
})

describe('shortGpuName', () => {
  it('strips the vendor prefix for compact column labels', () => {
    expect(shortGpuName('NVIDIA GeForce RTX 3090')).toBe('RTX 3090')
    expect(shortGpuName('NVIDIA RTX PRO 6000 Blackwell Workstation Edition')).toBe(
      'RTX PRO 6000 Blackwell Workstation Edition',
    )
  })

  it('leaves an already-short name untouched', () => {
    expect(shortGpuName('RTX 3090')).toBe('RTX 3090')
  })
})

describe('metricsRefusedMessage', () => {
  it('names the engine and the remedy the model-name warning gives for the same refusal', () => {
    // The metrics endpoint refused the dashboard for want of the engine's key:
    // the same fix as a refused /v1/models — and not a launch flag, so not the
    // metrics-off wording either.
    expect(
      metricsRefusedMessage({ engine_type: 'Sglang', endpoint: 'http://localhost:30000' }),
    ).toBe(
      'SGLang localhost:30000 requires authentication — configure the provider API key to read its metrics.',
    )
  })
})

describe('NOT_REPORTED', () => {
  it('is the copy a tile shows for a figure its engine does not report', () => {
    expect(NOT_REPORTED).toBe('not reported')
  })
})

describe('metricGroupName', () => {
  it('names every group in the glossary’s words', () => {
    expect(METRIC_GROUPS.map(metricGroupName)).toEqual([
      'throughput',
      'batch size',
      'active requests',
      'request total',
      'preemptions',
      'queue time',
      'KV cache',
      'prefix cache',
      'speculative decoding',
      'TTFT mean',
      'TTFT percentiles',
      'E2E mean',
      'E2E percentiles',
      'ITL mean',
      'ITL percentiles',
      'TPOT mean',
      'TPOT percentiles',
    ])
  })
})

describe('metricGroupsPhrase', () => {
  it('collapses the four latency means into one phrase', () => {
    expect(metricGroupsPhrase(['TtftMean', 'E2eMean', 'ItlMean', 'TpotMean'])).toBe('latency means')
  })

  it('collapses the four latency percentiles into one phrase', () => {
    expect(
      metricGroupsPhrase(['TtftPercentiles', 'E2ePercentiles', 'ItlPercentiles', 'TpotPercentiles']),
    ).toBe('latency percentiles')
  })

  it('collapses the two request groups into "requests"', () => {
    expect(metricGroupsPhrase(['ActiveRequests', 'RequestTotal'])).toBe('requests')
  })

  it('names a lone mean, percentiles or request group on its own', () => {
    expect(metricGroupsPhrase(['TtftMean'])).toBe('TTFT mean')
    expect(metricGroupsPhrase(['E2ePercentiles'])).toBe('E2E percentiles')
    expect(metricGroupsPhrase(['ActiveRequests'])).toBe('active requests')
    expect(metricGroupsPhrase(['RequestTotal'])).toBe('request total')
  })

  it('collapses a family once two of its members are listed', () => {
    expect(metricGroupsPhrase(['TtftMean', 'ItlMean'])).toBe('latency means')
    expect(metricGroupsPhrase(['TtftPercentiles', 'TpotPercentiles'])).toBe('latency percentiles')
  })

  it('reads the prefill panel’s groups', () => {
    expect(metricGroupsPhrase(['Throughput', 'TtftMean'])).toBe('throughput or TTFT mean')
  })

  it('reads the decode panel’s groups', () => {
    expect(metricGroupsPhrase(['Throughput', 'TpotMean'])).toBe('throughput or TPOT mean')
  })

  it('reads the latency panel’s groups, in order of first appearance', () => {
    expect(
      metricGroupsPhrase([
        'TtftMean',
        'TtftPercentiles',
        'E2eMean',
        'E2ePercentiles',
        'ItlMean',
        'ItlPercentiles',
        'TpotMean',
        'TpotPercentiles',
        'QueueTime',
      ]),
    ).toBe('latency means, latency percentiles or queue time')
  })

  it('reads the requests panel’s groups', () => {
    expect(metricGroupsPhrase(['ActiveRequests', 'RequestTotal', 'Preemptions'])).toBe(
      'requests or preemptions',
    )
  })

  it('names a group that has no collapsed phrase as itself', () => {
    expect(metricGroupsPhrase(['BatchSize', 'KvCache'])).toBe('batch size or KV cache')
  })
})

describe('notReportedMessage', () => {
  const engine = { engine_type: 'Vllm' as const, endpoint: 'http://localhost:8080' }

  it('names the engine by type and endpoint, and the group it does not report', () => {
    expect(notReportedMessage(engine, ['SpeculativeDecoding'])).toBe(
      'vLLM localhost:8080 does not report speculative decoding.',
    )
  })

  it('lists several groups as alternatives the engine reports none of', () => {
    expect(notReportedMessage(engine, ['KvCache', 'PrefixCache'])).toBe(
      'vLLM localhost:8080 does not report KV cache or prefix cache.',
    )
    expect(notReportedMessage(engine, ['Throughput', 'TtftMean'])).toBe(
      'vLLM localhost:8080 does not report throughput or TTFT mean.',
    )
    expect(notReportedMessage(engine, ['ActiveRequests', 'RequestTotal', 'Preemptions'])).toBe(
      'vLLM localhost:8080 does not report requests or preemptions.',
    )
  })
})

describe('notReportedByAnyMessage', () => {
  it('says no running engine reports the panel’s groups', () => {
    expect(notReportedByAnyMessage(['SpeculativeDecoding'])).toBe(
      'No running engine reports speculative decoding.',
    )
    expect(notReportedByAnyMessage(['KvCache', 'PrefixCache'])).toBe(
      'No running engine reports KV cache or prefix cache.',
    )
    expect(notReportedByAnyMessage(['TtftPercentiles', 'E2ePercentiles'])).toBe(
      'No running engine reports latency percentiles.',
    )
    expect(notReportedByAnyMessage(['ActiveRequests', 'RequestTotal', 'Preemptions'])).toBe(
      'No running engine reports requests or preemptions.',
    )
  })
})

describe('coverageNote', () => {
  it('says nothing when every figure covers every running engine', () => {
    expect(
      coverageNote({
        running: 3,
        groups: [
          { group: 'KvCache', included: 3 },
          { group: 'PrefixCache', included: 3 },
        ],
      }),
    ).toBeNull()
  })

  it('says nothing for a panel with no group to cover', () => {
    expect(coverageNote({ running: 3, groups: [] })).toBeNull()
  })

  it('counts the engines once when every figure covers the same ones', () => {
    expect(
      coverageNote({
        running: 3,
        groups: [
          { group: 'KvCache', included: 2 },
          { group: 'PrefixCache', included: 2 },
        ],
      }),
    ).toBe('2 of 3 engines')
  })

  it('counts the engines of a single group', () => {
    expect(coverageNote({ running: 4, groups: [{ group: 'Throughput', included: 1 }] })).toBe(
      '1 of 4 engines',
    )
  })

  it('counts per group when the figures cover different engines', () => {
    expect(
      coverageNote({
        running: 3,
        groups: [
          { group: 'KvCache', included: 2 },
          { group: 'PrefixCache', included: 1 },
        ],
      }),
    ).toBe('KV cache 2 of 3, prefix cache 1 of 3 engines')
  })

  it('names every group, the complete ones too, and starts as a sentence', () => {
    expect(
      coverageNote({
        running: 3,
        groups: [
          { group: 'Throughput', included: 3 },
          { group: 'ActiveRequests', included: 2 },
        ],
      }),
    ).toBe('Throughput 3 of 3, active requests 2 of 3 engines')
  })

  it('names the tile-grain latency groups one by one', () => {
    expect(
      coverageNote({
        running: 2,
        groups: [
          { group: 'TtftMean', included: 2 },
          { group: 'TpotMean', included: 1 },
        ],
      }),
    ).toBe('TTFT mean 2 of 2, TPOT mean 1 of 2 engines')
  })
})
