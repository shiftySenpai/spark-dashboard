#!/usr/bin/env node
/**
 * tools/to-events-mode.js
 *
 * Derives the **plain-events** twin of the canonical dashboard from
 * `dashboards/spark-dashboard.json`. The canonical definition queries a
 * metrics index with `mstats`; that is the right thing for metric events, but
 * an operator who chooses `metrics_mode: "events"` in the Export settings
 * dialog has one plain JSON event per sample in an ordinary index, where
 * `mstats` answers nothing at all.
 *
 * So this rewrites ONLY the data layer, and only the parts that name a metric:
 *
 *   | mstats avg(gpu0.utilization_pct) AS util, … , span=10s
 *     where index=ai-perf earliest=-10m
 *   → | search index=main sourcetype=spark_dashboard earliest=-10m
 *     | bin _time span=10s | stats avg(gpu0_utilization_pct) AS util, … by _time
 *
 * Dimension filters in the mstats WHERE clause carry over into the search
 * line: engine metrics name their identity in the `inference_engine` and
 * `model` fields on the event, not in the metric name, so the engine
 * base's `AND inference_engine=vllm` becomes a plain search term.
 *
 * The alias after `AS` is preserved verbatim, so the 16 `ds.chain` sources
 * (`| fields _time, util`), the 84 visualizations and the whole absolute layout
 * carry over untouched. Field names flatten exactly the way the exporter does
 * (`metric_name:gpu0.utilization_pct` → `gpu0_utilization_pct` — see
 * `src/hec.rs::event_field_name`), which is the contract between the two.
 *
 * The three sources that are not wide aggregates (the lifetime-token tile, the
 * data-feed pill, the HEC pill) are rewritten by hand below: a counter gauge
 * repeats its value in every sample, so "lifetime" is `max()` of the field
 * rather than `sum(_value)` of a metric series.
 *
 * Outputs (the canonical file is never modified):
 *   dashboards/spark-dashboard-events.json            # canonical JSON for the twin
 *   app/.../views/spark_dashboard_events.xml          # installable events view
 *   app/.../views/spark_dashboard.xml                 # installable metrics view
 *
 * Both installable views are re-emitted here so the app tree can never drift
 * from the two dashboard JSONs by hand.
 *
 * The engine/model **dropdown inputs** are copied verbatim apart from their
 * index: their option lists are plain searches (`stats count by
 * inference_engine`), which work in both modes because a metric event carries
 * `inference_engine`/`model` as searchable dimension fields too.
 *
 * Env: EVENTS_INDEX (default "ai-perf-events") — the index the exporter's
 * events mode writes to; SOURCETYPE is fixed by the exporter
 * (`spark_dashboard`).
 */
const fs = require('fs');
const path = require('path');

const ROOT = path.resolve(__dirname, '..');
const SRC = path.join(ROOT, 'dashboards/spark-dashboard.json');
const OUT = path.join(ROOT, 'dashboards/spark-dashboard-events.json');
const VIEW = path.join(ROOT, 'app/spark_dashboard/default/data/ui/views/spark_dashboard_events.xml');
const EVENTS_INDEX = process.env.EVENTS_INDEX || 'ai-perf-events';
const SOURCETYPE = 'spark_dashboard';

/** `gpu0.utilization_pct` → `gpu0_utilization_pct` (the exporter's flatten). */
const flat = (metric) => metric.replace(/\./g, '_');

/**
 * Dimension filters from the canonical mstats WHERE clause — e.g.
 * `AND inference_engine=vllm`. The events twin carries them into its search
 * line as ordinary search terms; `index`/`earliest`/`latest`/`span` are
 * time/index options, not dimensions.
 */
function dimensionFilters(query) {
  const options = new Set(['index', 'earliest', 'latest', 'span']);
  return [...query.matchAll(/\bAND\s+(\w+)=("[^"]*"|\S+)/g)]
    .map((m) => [m[1], m[2]])
    .filter(([name]) => !options.has(name))
    .map(([name, value]) => `${name}=${value}`);
}
/**
 * A wide `mstats avg(m) AS a, …` aggregate becomes a bucketed `stats` over the
 * flattened names. `by _time` is what keeps the chain sources' `_time` column.
 */
function wideAggregate({ span, earliest, pairs, tail, filters = [] }) {
  const terms = [...filters, `earliest=${earliest}`].join(' ');
  const source = `| search index=${EVENTS_INDEX} sourcetype=${SOURCETYPE} ${terms}`;
  const stats = pairs
    .map(([metric, alias]) => `avg(${flat(metric)}) AS ${alias}`)
    .join(', ');
  return `${source} | bin _time span=${span} | stats ${stats} by _time${tail ? ' ' + tail : ''}`;
}

const AVG_PAIRS = /avg\(([^)]+)\)\s+AS\s+(\w+)/g;

function parsePairs(query) {
  const pairs = [];
  for (const match of query.matchAll(AVG_PAIRS)) pairs.push([match[1].trim(), match[2]]);
  return pairs;
}

/**
 * id → rewritten query. Anything absent from this map is copied verbatim.
 * NON_MSTATS also reaches the switch for sources that are already searches
 * but still name the metrics index and must follow EVENTS_INDEX.
 */
const NON_MSTATS = new Set(['ds_events', 'ds_input_engines', 'ds_input_models']);
function rewrite(id, source) {
  const query = source.options.query;
  if (!/\bmstats\b/i.test(query) && !NON_MSTATS.has(id)) return query;

  const span = query.match(/span=(\w+)/)?.[1] ?? '10s';
  const earliest = query.match(/earliest=(-?\w+)/)?.[1] ?? '-10m';

  switch (id) {
    case 'ds_base_engine':
    case 'ds_base_hw':
      return wideAggregate({
        span,
        earliest,
        pairs: parsePairs(query),
        filters: dimensionFilters(query),
        tail: '| eval ref_time=now()',
      });

    case 'ds_events':
      // GPU events always ride the events index, in either mode.
      return (
        `| search index=${EVENTS_INDEX} sourcetype=spark_dashboard_gpu_event earliest=-1h` +
        ' | head 15'
      );

    case 'ds_input_engines':
      return (
        `| search index=${EVENTS_INDEX} sourcetype=${SOURCETYPE} earliest=-7d` +
        ' | stats count by inference_engine | fields inference_engine | sort inference_engine'
      );

    case 'ds_input_models':
      return (
        `| search index=${EVENTS_INDEX} sourcetype=${SOURCETYPE} inference_engine=$engine$ earliest=-7d` +
        ' | stats count by model | fields model | sort model'
      );

    case 'ds_sv_feed':
      // "is anything arriving" over the last 3 minutes — count of samples that
      // carry the engine's decode-rate field, which is what the metric counted.
      // The dropdown tokens arrive as `$engine$`/`$model$` from the inputs.
      return (
        `| search index=${EVENTS_INDEX} sourcetype=${SOURCETYPE} inference_engine=$engine$ model=$model$ earliest=-3m` +
        ' | stats count(tokens_per_sec) AS c' +
        ' | eval status=if(c>0,"live","down")'
      );

    case 'ds_sv_hec':
      // The connectivity heartbeat is an event carrying
      // spark_dashboard_connectivity_test in this mode (src/hec.rs).
      return (
        `| search index=${EVENTS_INDEX} sourcetype=${SOURCETYPE} spark_dashboard_connectivity_test=* earliest=-1h` +
        ' | eval ref_time=now()' +
        ' | stats count AS c, latest(_time) AS last_seen, max(ref_time) AS ref_time' +
        ' | eval status=if(c=0,"unconfigured",if(ref_time-last_seen>180,"down","live"))'
      );

    case 'ds_eRZ5qtxj':
      // total_generation_tokens is a monotonic counter, so its lifetime value
      // is the maximum seen, not a sum across samples (which would double-count).
      // No inline `earliest`: this source carries its own queryParameters
      // (earliest=0), exactly as the metrics version did.
      return (
        `| search index=${EVENTS_INDEX} sourcetype=${SOURCETYPE} inference_engine=$engine$ model=$model$` +
        ' | stats max(total_generation_tokens) as max_token' +
        ' | rename max_token as lifetime_token_gen' +
        ' | table lifetime_token_gen'
      );

    default:
      throw new Error(`${id}: an mstats source this tool does not know — refusing to emit a panel that silently returns nothing`);
  }
}

/**
 * Guard: every field a `ds.chain` selects must be an alias its base actually
 * emits. Four chains here once named the pre-`optimize-data-sources.js` aliases
 * (`used`, `avail`, `r`, `w`, `mem`, `prefix`) and rendered as silently empty
 * panels in both dashboards; this check is what catches that class of breakage.
 */
function assertChainFieldsResolve(def) {
  for (const [id, src] of Object.entries(def.dataSources)) {
    if (src.type !== 'ds.chain') continue;
    const base = def.dataSources[src.options.extend];
    if (!base) throw new Error(`${id}: unknown base "${src.options.extend}"`);
    const aliases = new Set([...base.options.query.matchAll(/AS\s+(\w+)/g)].map((m) => m[1]));
    const wanted = src.options.query.match(/\|\s*fields\s+(?!-)([^|]+)/);
    if (!wanted) continue;
    const fields = wanted[1].split(',').map((s) => s.trim()).filter((s) => s && s !== '_time');
    for (const f of fields) {
      if (!aliases.has(f)) {
        throw new Error(
          `${id}: selects "${f}", which base ${src.options.extend} never emits ` +
          `(it emits: ${[...aliases].join(', ')}) — the panel renders empty`
        );
      }
    }
  }
}

function viewXml(def, name) {
  return `<?xml version="1.0" encoding="utf-8"?>
<dashboard version="2" theme="dark">
  <label>${name}</label>
  <definition><![CDATA[${JSON.stringify(def)}]]></definition>
</dashboard>
`;
}

const SRC_RAW = fs.readFileSync(SRC, 'utf8');
const dash = JSON.parse(SRC_RAW);
// shortcut: only the leading "| fields" list of each chain is checked; a chain
// that names fields only inside stats/eval is not validated here.
assertChainFieldsResolve(dash);
let rewritten = 0;
for (const [id, source] of Object.entries(dash.dataSources)) {
  const next = rewrite(id, source);
  if (next !== source.options.query) {
    source.options.query = next;
    rewritten += 1;
  }
}

dash.title = 'Spark Dashboard (Events)';
dash.description =
  'spark-dashboard live monitor over plain JSON events (Export settings → Metric samples → Plain events). ' +
  'Searches with stats, not mstats. The metrics-mode twin is "Spark Dashboard (Metrics)".';

fs.writeFileSync(OUT, JSON.stringify(dash, null, 2) + '\n');
fs.mkdirSync(path.dirname(VIEW), { recursive: true });
fs.writeFileSync(VIEW, viewXml(dash, 'Spark Dashboard')); // nav default
const CANON_VIEW = path.join(ROOT, 'app/spark_dashboard/default/data/ui/views/spark_dashboard.xml');
fs.writeFileSync(CANON_VIEW, viewXml(JSON.parse(SRC_RAW), 'Spark Dashboard (Metrics)'));

console.log(`index: ${EVENTS_INDEX}  sourcetype: ${SOURCETYPE}`);
console.log(`data sources: ${Object.keys(dash.dataSources).length} (${rewritten} rewritten to stats, ${Object.keys(dash.dataSources).length - rewritten} copied)`);
console.log(`visualizations + layout copied verbatim: ${Object.keys(dash.visualizations).length} viz`);
console.log(`wrote ${path.relative(ROOT, OUT)}`);
console.log(`wrote ${path.relative(ROOT, VIEW)}`);
console.log(`wrote ${path.relative(ROOT, CANON_VIEW)}`);
