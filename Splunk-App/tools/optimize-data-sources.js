#!/usr/bin/env node
/**
 * tools/optimize-data-sources.js
 *
 * Takes the user's canonical dashboard JSON (Splunk-App/dashboards/
 * spark-dashboard.json — outside the app template) — which has 27 independent
 * ds.search sources each
 * re-scanning the metrics index every 5 s — and rewrites ONLY the data layer
 * into the DS3 10.4 base + chain model (type "ds.chain" + options.extend;
 * no inputSet exists in 10.4):
 *
 *   2 base searches (ds.search, refresh 5s):
 *     ds_base_engine: wide mstats of the 17 engine.vllm.* columns,
 *                     span=10s where index=ai-perf earliest=-10m
 *     ds_base_hw:     wide mstats of the 12 hardware columns (gpu0.*, cpu,
 *                     memory, disk, network), same window
 *   16 chained searches (ds.chain, options.extend → base; refresh INHERITED
 *   from the base — a chain must not set refresh/queryParameters):
 *     - 14 chart chains: `| fields _time, <cols>` + the chart's original
 *       eval/fields stages (chart outputs byte-identical to baseline)
 *     - ds_sv_engine / ds_sv_hw: `| stats avg(...)` single-row chains feeding
 *       all 24 engine + hardware single-value tiles/gauges
 *   3 standalone (unchanged): ds_events (other index), ds_sv_feed, ds_sv_hec
 *
 * Chain limit: max 10 chains per base (7 + 9 here), max 2 chain levels.
 * Everything else (layout, structure, titles/options, seriesByName column
 * references) is untouched: chain output column names match the baseline
 * exactly, so viz references only change which ds id they point at.
 *
 * Outputs:
 *   - overwrites the canonical JSON + the app view XML
 *   - perf/spark-dashboard.baseline.json  (pre-optimization snapshot, rollback)
 *   - perf/queries-optimized.json         (for perf/measure.js: bases + emulated
 *                                          full pipelines + standalone)
 *   - perf/spark_perf.xml                 (A/B dashboard view file)
 */
const fs = require('fs');
const path = require('path');
const APP = path.resolve(__dirname, '../app/spark_dashboard');
const PERF = path.resolve(__dirname, '../perf');

const dashPath = path.join(__dirname, '..', 'dashboards/spark-dashboard.json');
const dashRaw = fs.readFileSync(dashPath, 'utf8');
const dash = JSON.parse(dashRaw);
const baselineCount = Object.keys(dash.dataSources).length;

// ---------- 1. build the two base mstats (17 engine + 12 hw columns) --------
const M = (metric, alias) => `avg(${metric}) AS ${alias}`;
const baseWhere = 'span=10s where index=ai-perf earliest=-10m';
const baseEngineQuery = [
  '| mstats',
  M('engine.vllm.prompt_tokens_per_sec', 'prompt_live'),
  M('engine.vllm.avg_prompt_tokens_per_sec', 'prompt_avg'),
  M('engine.vllm.per_request_prompt_tps', 'prompt_perreq'),
  M('engine.vllm.total_prompt_tokens', 'prompt_total'),
  M('engine.vllm.tokens_per_sec', 'decode_live'),
  M('engine.vllm.avg_tokens_per_sec', 'decode_avg'),
  M('engine.vllm.per_request_tps', 'decode_perreq'),
  M('engine.vllm.total_generation_tokens', 'decode_total'),
  M('engine.vllm.ttft_ms', 'ttft'),
  M('engine.vllm.e2e_latency_ms', 'e2e_ms'),
  M('engine.vllm.queue_time_ms', 'queue'),
  M('engine.vllm.tpot_ms', 'tpot'),
  M('engine.vllm.avg_batch_size', 'batch'),
  M('engine.vllm.req_running', 'active'),
  M('engine.vllm.req_waiting', 'queued'),
  M('engine.vllm.total_requests', 'total'),
  M('engine.vllm.swapped_requests', 'swapped'),
  M('engine.vllm.preemptions_total', 'preempt'),
  M('engine.vllm.kv_cache_percent', 'kv'),
  M('engine.vllm.prefix_cache_hit_rate', 'prefix_hit'),
  M('engine.vllm.prefix_cache_queries_total', 'prefix_q'),
  M('engine.vllm.spec_decode_acceptance_rate', 'tar'),
  M('engine.vllm.spec_decode_accepted_tokens_total', 'accepted'),
  M('engine.vllm.spec_decode_draft_tokens_total', 'draft'),
  baseWhere,
].join(', ');
const baseHwQuery = [
  '| mstats',
  M('gpu0.utilization_pct', 'util'),
  M('gpu0.temperature_celsius', 'temp'),
  M('gpu0.power_watts', 'power'),
  M('gpu0.memory_used_bytes', 'gpu_mem_used'),
  M('gpu0.memory_total_bytes', 'gpu_mem_total'),
  M('cpu.utilization_pct', 'cpu'),
  M('memory.used_bytes', 'mem_used'),
  M('memory.available_bytes', 'mem_avail'),
  M('disk.read_bytes_per_sec', 'disk_r'),
  M('disk.write_bytes_per_sec', 'disk_w'),
  M('network.rx_bytes_per_sec', 'rx'),
  M('network.tx_bytes_per_sec', 'tx'),
  baseWhere,
].join(', ');

// ---------- 2. derive chart chains from the existing chart queries ----------
// Baseline chart query shape:
//   | mstats <funs> span=10s where index=ai-perf earliest=-10m [ | eval ... ] [ | fields - ... ]
// Chain shape:  | fields _time, <aliases from the mstats stage> <original tail stages>
function toChain(id, q) {
  const stages = q.split(/\s*\|\s*/).map((s) => s.trim()).filter(Boolean);
  if (!stages[0].startsWith('mstats')) throw new Error(`${id}: expected mstats first stage, got: ${stages[0]}`);
  const aliases = [...stages[0].matchAll(/AS\s+([A-Za-z0-9_]+)/g)].map((m) => m[1]);
  if (!aliases.length) throw new Error(`${id}: no AS aliases found`);
  const tail = stages.slice(1);
  return `| fields _time, ${aliases.join(', ')}${tail.length ? ' | ' + tail.join(' | ') : ''}`;
}

// ---------- 3. sv chains (single-row 10m averages, aliases match baseline) ---
const svEngine = '| stats ' + [
  'avg(prompt_live) AS prompt_live', 'avg(prompt_avg) AS prompt_avg',
  'avg(prompt_perreq) AS prompt_perreq', 'avg(prompt_total) AS prompt_total',
  'avg(decode_live) AS decode_live', 'avg(decode_avg) AS decode_avg',
  'avg(decode_perreq) AS decode_perreq', 'avg(decode_total) AS decode_total',
  'avg(ttft) AS ttft', 'avg(e2e_ms) AS e2e', 'avg(queue) AS queue',
  'avg(tpot) AS tpot', 'avg(batch) AS batch',
  'avg(active) AS active', 'avg(queued) AS queued', 'avg(total) AS total',
  'avg(swapped) AS swapped', 'avg(preempt) AS preempt',
  'avg(kv) AS kv', 'avg(prefix_hit) AS prefix_hit', 'avg(prefix_q) AS prefix_q',
  'avg(tar) AS tar', 'avg(accepted) AS accepted', 'avg(draft) AS draft',
].join(', ');

const svHw =
  '| stats ' + [
    'avg(util) AS util', 'avg(temp) AS temp', 'avg(power) AS power',
    'avg(gpu_mem_used) AS mem_used', 'avg(gpu_mem_total) AS mem_total',
    'avg(cpu) AS cpu', 'avg(mem_used) AS mem_used_sys', 'avg(mem_avail) AS mem_avail',
    'avg(disk_r) AS r', 'avg(disk_w) AS w', 'avg(rx) AS rx', 'avg(tx) AS tx',
  ].join(', ') +
  ' | eval ' + [
    'mem_used_gb=round(mem_used/1073741824,1)', 'mem_total_gb=round(mem_total/1073741824,1)',
    'used_gb=round(mem_used_sys/1073741824,1)', 'avail_gb=round(mem_avail/1073741824,1)',
    'r_mbs=round(r/1048576,1)', 'w_mbs=round(w/1048576,1)', 'rx_mbs=round(rx/1048576,2)', 'tx_mbs=round(tx/1048576,2)',
  ].join(', ');

// ---------- 4. rebuild the dataSources map -----------------------------------
// DS3 10.4 chain model: type "ds.chain" + options.extend=<baseId>.
// Chains inherit the base's refresh/window; they must NOT set
// refresh or queryParameters themselves. Max 10 chains per base.
const ENGINE_CHARTS = ['ds_ch_prefill', 'ds_ch_decode', 'ds_ch_latency', 'ds_ch_e2e', 'ds_ch_requests', 'ds_ch_cache'];
const ds = {};
ds.ds_base_engine = {
  name: 'Base: engine metrics (10m, 10s buckets)',
  type: 'ds.search',
  options: { query: baseEngineQuery, queryParameters: {}, refresh: '5s' },
};
ds.ds_base_hw = {
  name: 'Base: hardware metrics (10m, 10s buckets)',
  type: 'ds.search',
  options: { query: baseHwQuery, queryParameters: {}, refresh: '5s' },
};
function chain(baseId, name, query) {
  return { name, type: 'ds.chain', options: { extend: baseId, query } };
}
// chart chains keep their ids → zero visualization changes
for (const [id, old] of Object.entries(dash.dataSources)) {
  if (!id.startsWith('ds_ch_')) continue;
  const baseId = ENGINE_CHARTS.includes(id) ? 'ds_base_engine' : 'ds_base_hw';
  ds[id] = chain(baseId, old.name.replace(' (10m)', ' (10m, chained)'), toChain(id, old.options.query));
}
ds.ds_sv_engine = chain('ds_base_engine', 'Engine single values (chained, 10m avg)', svEngine);
ds.ds_sv_hw = chain('ds_base_hw', 'Hardware single values (chained, 10m avg)', svHw);
// standalones stay
for (const id of ['ds_events', 'ds_sv_feed', 'ds_sv_hec']) ds[id] = dash.dataSources[id];
const chainsPerBase = Object.values(ds).filter((d) => d.type === 'ds.chain').reduce((m, d) => {
  m[d.options.extend] = (m[d.options.extend] || 0) + 1;
  return m;
}, {});
if (Object.values(chainsPerBase).some((n) => n > 10)) throw new Error('DS3 10.4 allows max 10 chains per base: ' + JSON.stringify(chainsPerBase));

// ---------- 5. re-point viz inputs -------------------------------------------
const SV_TO_ENGINE = new Set(['ds_sv_prefill', 'ds_sv_decode', 'ds_sv_latency', 'ds_sv_requests', 'ds_sv_cache']);
const SV_TO_HW = new Set(['ds_sv_gpu', 'ds_sv_cpu', 'ds_sv_mem', 'ds_sv_disk', 'ds_sv_net']);
let remapped = 0;
for (const v of Object.values(dash.visualizations)) {
  // DS3 stores the data-source refs at viz level: v.dataSources = { primary: ... }
  const refs = v.dataSources && typeof v.dataSources === 'object' ? v.dataSources : v.options?.dataSources;
  if (!refs || typeof refs !== 'object') continue;
  for (const key of Object.keys(refs)) {
    const from = refs[key];
    if (SV_TO_ENGINE.has(from)) { refs[key] = 'ds_sv_engine'; remapped++; }
    else if (SV_TO_HW.has(from)) { refs[key] = 'ds_sv_hw'; remapped++; }
  }
}

dash.dataSources = ds;

// ---------- 6. write outputs --------------------------------------------------
fs.mkdirSync(PERF, { recursive: true });
fs.writeFileSync(path.join(PERF, 'spark-dashboard.baseline.json'), dashRaw);

fs.writeFileSync(dashPath, JSON.stringify(dash, null, 2));

function viewXml(def, name) {
  return `<?xml version="1.0" encoding="utf-8"?>
<dashboard version="2" theme="dark">
  <label>${name}</label>
  <definition><![CDATA[${JSON.stringify(def)}]]></definition>
</dashboard>
`;
}
fs.mkdirSync(path.join(APP, 'default/data/ui/views'), { recursive: true });
fs.writeFileSync(path.join(APP, 'default/data/ui/views/spark_dashboard.xml'), viewXml(dash, 'Spark Dashboard'));
fs.writeFileSync(path.join(PERF, 'spark_perf.xml'), viewXml(dash, 'Spark Dashboard (perf)'));

// ---------- 7. optimized query list for the harness ---------------------------
// Emulate what each consumer does: base pipeline + chain stages concatenated.
// (Upper bound — in DS3 the base runs once per 5 s refresh and chains
// transform its materialized rows; chains have no independent timer.)
const bases = { ds_base_engine: baseEngineQuery, ds_base_hw: baseHwQuery };
const optimized = [];
for (const [id, q] of Object.entries(bases)) optimized.push({ id, name: 'BASE ' + id, query: q });
for (const [id, d] of Object.entries(ds)) {
  if (d.type === 'ds.chain') {
    optimized.push({ id: `${id}_emulated`, name: `emulated: ${d.name}`, query: bases[d.options.extend] + ' ' + d.options.query });
  } else {
    optimized.push({ id, name: d.name, query: d.options.query });
  }
}
fs.writeFileSync(path.join(PERF, 'queries-optimized.json'), JSON.stringify(optimized, null, 2));

const nChains = Object.values(ds).filter((d) => d.type === 'ds.chain').length;
console.log(`data sources: ${Object.keys(ds).length} (baseline: ${baselineCount} → 2 bases + ${nChains} chained [per-base: ${JSON.stringify(chainsPerBase)}] + 3 standalone)`);
console.log(`viz inputs remapped: ${remapped} (engine tiles → ds_sv_engine, hw tiles → ds_sv_hw; charts/events/feed/hec unchanged)`);
console.log(`wrote ${dashPath}`);
console.log(`wrote ${path.join(PERF, 'queries-optimized.json')} (${optimized.length} entries)`);
