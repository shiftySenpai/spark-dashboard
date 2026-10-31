#!/usr/bin/env node
/* Generates the Splunk Dashboard Studio 3.0 dashboard definition for spark-dashboard.
 *
 * Reproducible from Splunk-App/ui-map.md (the web UI structural map).
 * Theme: NVIDIA green #76B900 on #08080a. Data: index ai-perf (HEC exporter,
 * Splunk metrics data model, `event:"metric"` + `metric_name:*` fields).
 * All queries verified live against a 10.4 instance on 2026-08-21.
 *
 * Time windows are embedded in each query (mstats `earliest=` / search
 * modifier) because DS3 rolling windows per panel beat a global time input
 * for a 1-screen live monitor.
 */
const fs = require('fs');
const path = require('path');

const GREEN = '#76B900';
const WARN = '#eab308';
const CRIT = '#ef4444';
const TXT = '#f4f4f5';      // zinc-100
const LABEL = '#a1a1aa';    // zinc-400
const BLUE = '#3b82f6';
const PURPLE = '#a855f7';

// mstats time window must live in the WHERE search string (inline `earliest=`
// in the mstats option slot is rejected: "Option 'earliest=-5m' is invalid").
const M = (a) => {
  const t = a.find(x => /^earliest=/.test(x));
  const rest = a.filter(x => !/^earliest=/.test(x));
  return '| mstats ' + rest.join(', ') + ' where index=ai-perf' + (t ? ' ' + t : '');
};
const ds = (id, name, query, refresh = '5s') => ({
  type: 'ds.search',
  name,
  options: { query, refresh, queryParameters: {} },
});

// ---------------------------------------------------------------- queries
const dataSources = {
  // single values — rolling 5 m average (2 m for counters)
  ds_sv_prefill: ds('ds_sv_prefill', 'Engine: prefill · 5m',
    M(['avg(engine.vllm.prompt_tokens_per_sec) AS prompt_live',
       'avg(engine.vllm.avg_prompt_tokens_per_sec) AS prompt_avg',
       'avg(engine.vllm.per_request_prompt_tps) AS prompt_perreq',
       'avg(engine.vllm.total_prompt_tokens) AS prompt_total',
       'earliest=-5m'])),
  ds_sv_decode: ds('ds_sv_decode', 'Engine: decode · 5m',
    M(['avg(engine.vllm.tokens_per_sec) AS decode_live',
       'avg(engine.vllm.avg_tokens_per_sec) AS decode_avg',
       'avg(engine.vllm.per_request_tps) AS decode_perreq',
       'avg(engine.vllm.total_generation_tokens) AS decode_total',
       'earliest=-5m'])),
  ds_sv_latency: ds('ds_sv_latency', 'Engine: latency · 5m',
    M(['avg(engine.vllm.ttft_ms) AS ttft',
       'avg(engine.vllm.e2e_latency_ms) AS e2e',
       'avg(engine.vllm.queue_time_ms) AS queue',
       'avg(engine.vllm.tpot_ms) AS tpot',
       'avg(engine.vllm.avg_batch_size) AS batch',
       'earliest=-5m'])),
  ds_sv_requests: ds('ds_sv_requests', 'Engine: requests · 5m',
    M(['avg(engine.vllm.req_running) AS active',
       'avg(engine.vllm.req_waiting) AS queued',
       'avg(engine.vllm.total_requests) AS total',
       'avg(engine.vllm.swapped_requests) AS swapped',
       'avg(engine.vllm.preemptions_total) AS preempt',
       'earliest=-5m'])),
  ds_sv_cache: ds('ds_sv_cache', 'Engine: cache & spec decode · 5m',
    M(['avg(engine.vllm.kv_cache_percent) AS kv',
       'avg(engine.vllm.prefix_cache_hit_rate) AS prefix_hit',
       'avg(engine.vllm.prefix_cache_queries_total) AS prefix_q',
       'avg(engine.vllm.spec_decode_acceptance_rate) AS tar',
       'avg(engine.vllm.spec_decode_accepted_tokens_total) AS accepted',
       'avg(engine.vllm.spec_decode_draft_tokens_total) AS draft',
       'earliest=-5m'])),
  ds_sv_gpu: ds('ds_sv_gpu', 'GPU · 5m',
    M(['avg(gpu0.utilization_pct) AS util',
       'avg(gpu0.temperature_celsius) AS temp',
       'avg(gpu0.power_watts) AS power',
       'avg(gpu0.memory_used_bytes) AS mem_used',
       'avg(gpu0.memory_total_bytes) AS mem_total',
       'earliest=-5m']) +
    ' | eval mem_used_gb=round(mem_used/1073741824,1), mem_total_gb=round(mem_total/1073741824,1)'),
  ds_sv_cpu: ds('ds_sv_cpu', 'CPU · 5m', M(['avg(cpu.utilization_pct) AS cpu', 'earliest=-5m'])),
  ds_sv_mem: ds('ds_sv_mem', 'Memory · 5m',
    M(['avg(memory.used_bytes) AS mem_used', 'avg(memory.available_bytes) AS mem_avail', 'earliest=-5m']) +
    ' | eval used_gb=round(mem_used/1073741824,1), avail_gb=round(mem_avail/1073741824,1)'),
  ds_sv_disk: ds('ds_sv_disk', 'Disk · 5m',
    M(['avg(disk.read_bytes_per_sec) AS r', 'avg(disk.write_bytes_per_sec) AS w', 'earliest=-5m']) +
    ' | eval r_mbs=round(r/1048576,1), w_mbs=round(w/1048576,1)'),
  ds_sv_net: ds('ds_sv_net', 'Network · 5m',
    M(['avg(network.rx_bytes_per_sec) AS rx', 'avg(network.tx_bytes_per_sec) AS tx', 'earliest=-5m']) +
    ' | eval rx_mbs=round(rx/1048576,2), tx_mbs=round(tx/1048576,2)'),
  ds_sv_feed: ds('ds_sv_feed', 'vLLM feed status',
    M(['count(engine.vllm.tokens_per_sec) AS c', 'earliest=-3m']) +
    ' | eval status=if(c>0,"live","down")'),
  ds_sv_hec: ds('ds_sv_hec', 'HEC export status',
    // Liveness = ai-perf data is actually arriving via HEC. The original
    // metric spark_dashboard.connectivity.test is only POSTed when the web UI
    // settings "Test" button is clicked (src/hec.rs), so a rolling average of
    // it is always empty → permanent "No results found".
    M(['count(gpu0.utilization_pct) AS c', 'earliest=-3m']) +
    ' | eval status=if(c>0,"live","down")'),
  // trend charts — rolling 10 m, 10 s span (60 points), mirrors the UI's
  // 300 s window / 1 Hz cadence at 3x the points
  ds_ch_prefill: ds('ds_ch_prefill', 'Chart: prefill · 10m',
    M(['avg(engine.vllm.prompt_tokens_per_sec) AS prompt_live',
       'avg(engine.vllm.avg_prompt_tokens_per_sec) AS prompt_avg',
       'avg(engine.vllm.per_request_prompt_tps) AS prompt_perreq',
       'span=10s', 'earliest=-10m'])),
  ds_ch_decode: ds('ds_ch_decode', 'Chart: decode · 10m',
    M(['avg(engine.vllm.tokens_per_sec) AS decode_live',
       'avg(engine.vllm.avg_tokens_per_sec) AS decode_avg',
       'avg(engine.vllm.per_request_tps) AS decode_perreq',
       'span=10s', 'earliest=-10m'])),
  ds_ch_latency: ds('ds_ch_latency', 'Chart: latency · 10m',
    M(['avg(engine.vllm.ttft_ms) AS ttft',
       'avg(engine.vllm.queue_time_ms) AS queue',
       'avg(engine.vllm.tpot_ms) AS tpot',
       'span=10s', 'earliest=-10m'])),
  ds_ch_e2e: ds('ds_ch_e2e', 'Chart: E2E latency · 10m',
    M(['avg(engine.vllm.e2e_latency_ms) AS e2e_ms', 'span=10s', 'earliest=-10m']) +
    ' | eval "E2E (s)"=round(e2e_ms/1000,2) | fields - e2e_ms'),
  ds_ch_requests: ds('ds_ch_requests', 'Chart: requests · 10m',
    M(['avg(engine.vllm.req_running) AS active',
       'avg(engine.vllm.req_waiting) AS queued',
       'avg(engine.vllm.total_requests) AS total',
       'span=10s', 'earliest=-10m'])),
  ds_ch_cache: ds('ds_ch_cache', 'Chart: cache · 10m',
    M(['avg(engine.vllm.kv_cache_percent) AS kv',
       'avg(engine.vllm.prefix_cache_hit_rate) AS prefix',
       'span=10s', 'earliest=-10m'])),
  ds_ch_gpu_util: ds('ds_ch_gpu_util', 'Chart: GPU util · 10m',
    M(['avg(gpu0.utilization_pct) AS util', 'span=10s', 'earliest=-10m'])),
  ds_ch_gpu_temp: ds('ds_ch_gpu_temp', 'Chart: GPU temp · 10m',
    M(['avg(gpu0.temperature_celsius) AS temp', 'span=10s', 'earliest=-10m'])),
  ds_ch_gpu_power: ds('ds_ch_gpu_power', 'Chart: GPU power · 10m',
    M(['avg(gpu0.power_watts) AS power', 'span=10s', 'earliest=-10m'])),
  ds_ch_gpu_mem: ds('ds_ch_gpu_mem', 'Chart: GPU memory · 10m',
    M(['avg(gpu0.memory_used_bytes) AS mem', 'span=10s', 'earliest=-10m']) +
    ' | eval "GPU Mem (GB)"=round(mem/1073741824,2) | fields - mem'),
  ds_ch_cpu: ds('ds_ch_cpu', 'Chart: CPU · 10m',
    M(['avg(cpu.utilization_pct) AS cpu', 'span=10s', 'earliest=-10m'])),
  ds_ch_mem: ds('ds_ch_mem', 'Chart: memory · 10m',
    M(['avg(memory.used_bytes) AS used', 'avg(memory.available_bytes) AS avail', 'span=10s', 'earliest=-10m']) +
    ' | eval "Used (GB)"=round(used/1073741824,2), "Avail (GB)"=round(avail/1073741824,2) | fields - used, avail'),
  ds_ch_disk: ds('ds_ch_disk', 'Chart: disk · 10m',
    M(['avg(disk.read_bytes_per_sec) AS r', 'avg(disk.write_bytes_per_sec) AS w', 'span=10s', 'earliest=-10m']) +
    ' | eval "Read (MB/s)"=round(r/1048576,2), "Write (MB/s)"=round(w/1048576,2) | fields - r, w'),
  ds_ch_net: ds('ds_ch_net', 'Chart: network · 10m',
    M(['avg(network.rx_bytes_per_sec) AS rx', 'avg(network.tx_bytes_per_sec) AS tx', 'span=10s', 'earliest=-10m']) +
    ' | eval "RX (MB/s)"=round(rx/1048576,2), "TX (MB/s)"=round(tx/1048576,2) | fields - rx, tx'),
  ds_events: ds('ds_events', 'GPU events · 24h',
    '| search index=main sourcetype=spark_dashboard_gpu_event earliest=-1h | head 15', '30s'),
};

// ------------------------------------------------------------- elements
const visualizations = {};
const structure = [];
const put = (id, x, y, w, h) => structure.push({ item: id, type: 'block', position: { x, y, w, h } });

const md = (id, x, y, w, h, text, color) => {
  visualizations[id] = {
    type: 'splunk.markdown',
    options: { markdown: text, fontColor: color || TXT, backgroundColor: 'transparent' },
    showLastUpdated: false, showProgressBar: false,
  };
  put(id, x, y, w, h);
};
const rect = (id, x, y, w, h, fill = '#111115') => {
  visualizations[id] = {
    type: 'splunk.rectangle',
    options: { fillColor: fill, fillOpacity: 1, strokeColor: 'transparent' },
    showLastUpdated: false, showProgressBar: false,
  };
  put(id, x, y, w, h);
};
// single-value tile: label = panel title (top), value centered below
function tile(id, x, y, w, h, o) {
  const v = {
    type: o.radial ? 'splunk.singlevalueradial' : 'splunk.singlevalue',
    title: o.title,
    dataSources: { primary: o.ds },
    options: Object.assign({
      backgroundColor: 'transparent',
      sparklineDisplay: 'off',
      // literal majorValueField does NOT override field selection — pick the
      // series explicitly (pattern from shipped example dashboards).
      majorValue: '> primary | seriesByName(' + JSON.stringify(o.field) + ') | lastPoint()',
      numberPrecision: o.prec ?? 0,
      majorFontSize: o.size ?? 20,
      majorColor: o.color || TXT,
      align: o.align || 'center',
    }, o.extra || {}),
    showLastUpdated: false, showProgressBar: false,
  };
  if (o.unit) v.options.unit = o.unit;
  if (o.abbrev) v.options.shouldAbbreviateMajorValue = true;
  if (o.colorBy) {
    v.options.majorColor = '> majorValue | rangeValue(majorColorEditorConfig)';
    v.context = { majorColorEditorConfig: o.colorBy };
  }
  if (o.strokeBy) {
    v.options.radialStrokeColor = '> majorValue | rangeValue(radialStrokeColorEditorConfig)';
    v.context = { radialStrokeColorEditorConfig: o.strokeBy };
  }
  if (o.radial) {
    v.options.maxValue = o.maxValue ?? 100;
    v.options.radialBackgroundColor = 'rgba(255,255,255,0.06)';
  }
  visualizations[id] = v;
  put(id, x, y, w, h);
}
function lineChart(id, x, y, w, h, o) {
  visualizations[id] = {
    type: 'splunk.line',
    title: o.title,
    dataSources: { primary: o.ds },
    options: {
      backgroundColor: '#111115',
      seriesColorsByField: o.colors || {},
      legendDisplay: o.legend ?? 'off',
      xAxisTitleVisibility: 'hide',
      yAxisTitleVisibility: 'hide',
    },
    showLastUpdated: false, showProgressBar: false,
  };
  put(id, x, y, w, h);
}

// ------------------------------------------------------- canvas geometry
const W = 1560;

// ---- header
md('md_title', 16, 10, 420, 40, '# Spark Dashboard', TXT);
tile('sv_pill_feed', 1240, 14, 140, 34, {
  title: 'vLLM feed', ds: 'ds_sv_feed', field: 'status', size: 13, color: GREEN, align: 'center',
  extra: { sparklineDisplay: 'off' },
});
tile('sv_pill_hec', 1392, 14, 148, 34, {
  title: 'HEC export', ds: 'ds_sv_hec', field: 'status', size: 13, color: GREEN, align: 'center',
});

// ---- engines section (y 56..300)
rect('rect_engines', 8, 56, 1544, 244, '#0d0d10');
md('md_engines', 20, 60, 800, 42,
  '## Qwen3.8-27B-NVFP4\n\n`vLLM · Docker · GPU 0`   ·   1 inference engine', '#e4e4e7');

const GROUPS = [
  { key: 'prefill', x: 20, title: '**PREFILL**  ·  tok/s', ds: 'ds_sv_prefill' },
  { key: 'decode', x: 324, title: '**DECODE**  ·  tok/s', ds: 'ds_sv_decode' },
  { key: 'latency', x: 628, title: '**LATENCY**  ·  ms', ds: 'ds_sv_latency' },
  { key: 'requests', x: 932, title: '**REQUESTS**', ds: 'ds_sv_requests' },
  { key: 'cache', x: 1236, title: '**CACHE & SPEC DECODE**', ds: 'ds_sv_cache' },
];
const GW = 296, GY = 108, GH = 184;
const TROW = [140, 196, 252], TH = 54, COLX = [8, 150], CW = 138;

const TILES = {
  prefill: [
    { title: 'LIVE', field: 'prompt_live', unit: 'tok/s', prec: 1, size: 22, color: GREEN },
    { title: 'AVG', field: 'prompt_avg', unit: 'tok/s', prec: 1 },
    { title: 'PER-REQ AVG', field: 'prompt_perreq', unit: 'tok/s', prec: 1 },
    { title: 'PROCESSED', field: 'prompt_total', unit: 'tok', abbrev: true },
  ],
  decode: [
    { title: 'LIVE', field: 'decode_live', unit: 'tok/s', prec: 1, size: 22, color: GREEN },
    { title: 'AVG', field: 'decode_avg', unit: 'tok/s', prec: 1 },
    { title: 'PER-REQ AVG', field: 'decode_perreq', unit: 'tok/s', prec: 1 },
    { title: 'GENERATED', field: 'decode_total', unit: 'tok', abbrev: true },
  ],
  latency: [
    { title: 'TTFT', field: 'ttft', unit: 'ms' },
    { title: 'E2E', field: 'e2e', unit: 'ms' },
    { title: 'QUEUE', field: 'queue', unit: 'ms' },
    { title: 'TPOT', field: 'tpot', unit: 'ms', prec: 1 },
    { title: 'BATCH', field: 'batch', unit: '/step', prec: 1 },
  ],
  requests: [
    { title: 'ACTIVE', field: 'active' },
    { title: 'QUEUED', field: 'queued' },
    { title: 'TOTAL', field: 'total' },
    { title: 'SWAPPED', field: 'swapped' },
    { title: 'PREEMPT', field: 'preempt' },
  ],
  cache: [
    { title: 'KV CACHE', field: 'kv', unit: '%',
      colorBy: [{ to: 70, value: GREEN }, { from: 70, to: 90, value: WARN }, { from: 90, value: CRIT }] },
    { title: 'PREFIX HIT', field: 'prefix_hit', unit: '%' },
    { title: 'PREFIX QUERIES', field: 'prefix_q', abbrev: true },
    { title: 'TAR', field: 'tar', unit: '%',
      colorBy: [{ to: 40, value: CRIT }, { from: 40, to: 70, value: WARN }, { from: 70, value: GREEN }] },
    { title: 'ACCEPTED', field: 'accepted', unit: 'tok', abbrev: true },
    { title: 'DRAFT', field: 'draft', unit: 'tok', abbrev: true },
  ],
};

for (const g of GROUPS) {
  rect('rect_g_' + g.key, g.x, GY, GW, GH);
  md('md_g_' + g.key, g.x + 10, GY + 6, GW - 20, 24, g.title, '#d4d4d8');
  const tiles = TILES[g.key];
  tiles.forEach((t, i) => {
    const row = Math.floor(i / 2), col = i % 2;
    const x = g.x + COLX[col], y = TROW[row];
    const wide = tiles.length % 2 === 1 && i === tiles.length - 1; // last odd tile spans row
    tile('sv_' + g.key + '_' + t.field, x, y, wide ? GW - 16 : CW, TH, {
      title: t.title, ds: g.ds, field: t.field, unit: t.unit, prec: t.prec,
      size: t.size, color: t.color, abbrev: t.abbrev, colorBy: t.colorBy,
    });
  });
}

// ---- engine trend charts (y 308..432)
const CHY = 308, CHH = 124, CHW = 246, CHX0 = 12, CHGAP = 8;
const CHARTS = [
  { key: 'prefill', ds: 'ds_ch_prefill', title: 'Prefill Throughput · tok/s',
    colors: { prompt_live: GREEN, prompt_avg: BLUE, prompt_perreq: PURPLE } },
  { key: 'decode', ds: 'ds_ch_decode', title: 'Decode Throughput · tok/s',
    colors: { decode_live: GREEN, decode_avg: BLUE, decode_perreq: PURPLE } },
  { key: 'latency', ds: 'ds_ch_latency', title: 'Latency · ms',
    colors: { ttft: '#f59e0b', queue: '#8b5cf6', tpot: '#ec4899' } },
  { key: 'e2e', ds: 'ds_ch_e2e', title: 'E2E Latency · s', colors: { 'E2E (s)': GREEN } },
  { key: 'requests', ds: 'ds_ch_requests', title: 'Requests',
    colors: { active: GREEN, queued: '#f59e0b', total: BLUE } },
  { key: 'cache', ds: 'ds_ch_cache', title: 'Cache · percent',
    colors: { kv: GREEN, prefix: BLUE } },
];
CHARTS.forEach((c, i) => lineChart('ch_' + c.key, CHX0 + i * (CHW + CHGAP), CHY, CHW, CHH,
  { title: c.title, ds: c.ds, colors: c.colors }));

// ---- hardware cards
const HW = [
  // row 1: GPU
  { key: 'gpu_util', x: 12, title: '**GPU Utilization**  ·  GPU 0',
    gauge: { ds: 'ds_sv_gpu', field: 'util', unit: '%', color: GREEN },
    chart: { ds: 'ds_ch_gpu_util', colors: { util: GREEN } } },
  { key: 'gpu_temp', x: 396, title: '**GPU Temp**  ·  GPU 0',
    gauge: { ds: 'ds_sv_gpu', field: 'temp', unit: '°C',
      strokeBy: [{ to: 70, value: GREEN }, { from: 70, to: 85, value: WARN }, { from: 85, value: CRIT }] },
    chart: { ds: 'ds_ch_gpu_temp', colors: { temp: GREEN } } },
  { key: 'gpu_power', x: 780, title: '**GPU Power**  ·  GPU 0',
    sv: { ds: 'ds_sv_gpu', field: 'power', unit: 'W', size: 30, color: GREEN },
    chart: { ds: 'ds_ch_gpu_power', colors: { power: '#eab308' } } },
  { key: 'gpu_mem', x: 1164, title: '**GPU Memory**  ·  GPU 0',
    sv: { ds: 'ds_sv_gpu', field: 'mem_used_gb', unit: 'GB', size: 30, color: GREEN },
    chart: { ds: 'ds_ch_gpu_mem', colors: { 'GPU Mem (GB)': GREEN } } },
  // row 2
  { key: 'cpu', x: 12, title: '**CPU**',
    gauge: { ds: 'ds_sv_cpu', field: 'cpu', unit: '%',
      strokeBy: [{ to: 80, value: GREEN }, { from: 80, to: 95, value: WARN }, { from: 95, value: CRIT }] },
    chart: { ds: 'ds_ch_cpu', colors: { cpu: GREEN } } },
  { key: 'mem', x: 396, title: '**Memory**',
    sv2: [
      { title: 'USED', ds: 'ds_sv_mem', field: 'used_gb', unit: 'GB', prec: 1 },
      { title: 'AVAILABLE', ds: 'ds_sv_mem', field: 'avail_gb', unit: 'GB', prec: 1 },
    ],
    chart: { ds: 'ds_ch_mem', colors: { 'Used (GB)': GREEN, 'Avail (GB)': BLUE } } },
  { key: 'disk', x: 780, title: '**Disk I/O**',
    sv2: [
      { title: 'READ', ds: 'ds_sv_disk', field: 'r_mbs', unit: 'MB/s', prec: 1, color: GREEN },
      { title: 'WRITE', ds: 'ds_sv_disk', field: 'w_mbs', unit: 'MB/s', prec: 1, color: '#f59e0b' },
    ],
    chart: { ds: 'ds_ch_disk', colors: { 'Read (MB/s)': GREEN, 'Write (MB/s)': '#f59e0b' } } },
  { key: 'net', x: 1164, title: '**Network**',
    sv2: [
      { title: 'RX', ds: 'ds_sv_net', field: 'rx_mbs', unit: 'MB/s', prec: 2 },
      { title: 'TX', ds: 'ds_sv_net', field: 'tx_mbs', unit: 'MB/s', prec: 2 },
    ],
    chart: { ds: 'ds_ch_net', colors: { 'RX (MB/s)': BLUE, 'TX (MB/s)': '#a855f7' } } },
];
const HWY = [440, 658], HWW = 372, HWH = 210;
HW.forEach((card, i) => {
  const y = HWY[Math.floor(i / 4)], x = card.x;
  rect('rect_' + card.key, x, y, HWW, HWH);
  md('md_' + card.key, x + 12, y + 8, HWW - 24, 24, card.title, '#e4e4e7');
  if (card.gauge) {
    tile('g_' + card.key, x + 16, y + 44, 116, 156,
      Object.assign({ radial: true }, card.gauge));
  } else if (card.sv) {
    tile('g_' + card.key, x + 16, y + 44, 116, 156, card.sv);
  } else if (card.sv2) {
    tile('g_' + card.key + '_a', x + 16, y + 44, 116, 72, card.sv2[0]);
    tile('g_' + card.key + '_b', x + 16, y + 124, 116, 72, card.sv2[1]);
  }
  lineChart('c_' + card.key, x + 138, y + 48, 224, 152, card.chart);
});

// ---- console / GPU events (y 876..992)
rect('rect_console', 8, 876, 1544, 116);
md('md_console', 20, 884, 600, 24, '**Console · GPU Events**  (last 24 h — XID / thermal / power)', LABEL);
visualizations['tab_events'] = {
  type: 'splunk.table',
  dataSources: { primary: 'ds_events' },
  options: {
    backgroundColor: 'transparent',
    headers: ['_time', 'host', 'gpu_index', 'event_type', 'detail'],
    headerVisibility: 'inline',
  },
  showLastUpdated: false, showProgressBar: false,
};
put('tab_events', 16, 910, 1528, 76);

// ---------------------------------------------------------------- model
// Global time input: the rolling windows live inside each query (mstats
// earliest=), so the job window only needs to be a superset: -15m covers
// the 10 m chart window + buffer. (Default definition ships -24h@h,now.)
const def = {
  title: 'Spark Dashboard',
  description: 'Rebuild of the spark-dashboard web UI in Splunk Dashboard Studio 3.0 (absolute layout). ' +
    'Live vLLM engine + hardware metrics from index ai-perf, exported by the spark-dashboard HEC exporter ' +
    '(Splunk metrics data model). Original updates on a 1 s WebSocket push; this dashboard polls every 5 s. ' +
    'GPU events stream to index main (sourcetype spark_dashboard_gpu_event).',
  inputs: {
    input_global_trp: {
      type: 'input.timerange',
      options: { token: 'global_time', defaultValue: '-15m,now' },
      title: 'Global Time Range',
    },
  },
  defaults: {
    dataSources: {
      'ds.search': {
        options: {
          queryParameters: {
            latest: '$global_time.latest$',
            earliest: '$global_time.earliest$',
          },
        },
      },
      'ds.spl2': {
        options: {
          queryParameters: {
            latest: '$global_time.latest$',
            earliest: '$global_time.earliest$',
          },
        },
      },
    },
    visualizations: { global: { showProgressBar: true } },
  },
  visualizations,
  dataSources,
  expressions: {},
  applicationProperties: {},
  layout: {
    options: {},
    globalInputs: ['input_global_trp'],
    tabs: { items: [{ layoutId: 'layout_1', label: 'Spark' }] },
    layoutDefinitions: {
      layout_1: {
        type: 'absolute',
        options: { width: W, height: 1000, display: 'auto', backgroundColor: '#08080a' },
        structure,
      },
    },
  },
};

// ------------------------------------------------- outputs: JSON + view XML
// The canonical definition is the one on disk: the user's 2026-08-22
// cosmetic revision (2500x1400 layout) + the perf-tuned base+chain data
// layer (perf/REPORT.md). This generator is the PRE-optimization
// scaffold — refuse to clobber the canonical file unless FORCE=1.
// Canonical JSON lives OUTSIDE the app template (a non-standard folder in a
// shipped app confuses Splunk app bootstrap; the app only ships app.conf + default/).
const outJson = path.resolve(__dirname, '../dashboards/spark-dashboard.json');
if (fs.existsSync(outJson) && !process.env.FORCE) {
  console.error('REFUSED:', outJson, 'exists and is the canonical definition (user layout + optimized data layer).');
  console.error('This generator is a pre-optimization scaffold; re-run with FORCE=1 to overwrite (data layer would regress to 27 sources until tools/optimize-data-sources.js is re-run).');
  process.exit(1);
}
fs.mkdirSync(path.dirname(outJson), { recursive: true });
fs.writeFileSync(outJson, JSON.stringify(def, null, 2));

// Views ship in the app's DEFAULT context (universal convention for local
// apps — verified against every app on a live 10.4 instance; release/local
// is a deployment-server concept and does not load for local apps).
const viewXml = path.resolve(__dirname, '../app/spark_dashboard/default/data/ui/views/spark_dashboard.xml');
fs.mkdirSync(path.dirname(viewXml), { recursive: true });
const jsonForCdata = JSON.stringify(def, null, 1).replace(/]]>/g, ']] ]>');
const xml = '<dashboard version="2" theme="dark">\n'
  + '    <label>Spark Dashboard</label>\n'
  + '    <description>' + def.description + '</description>\n'
  + '    <definition><![CDATA[\n' + jsonForCdata + '\n    ]]></definition>\n'
  + '</dashboard>\n';
fs.writeFileSync(viewXml, xml);

console.log('wrote', outJson);
console.log('wrote', viewXml);
console.log('visualizations:', Object.keys(visualizations).length,
  '| dataSources:', Object.keys(dataSources).length,
  '| structure items:', structure.length);
