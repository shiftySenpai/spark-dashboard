# Background agent handoff — A/B deploy agent (stopped)

- **Agent:** `26205272-7628-4f3` ("A/B dashboard deploy + measure"), spawned by the
  main session at ~15:27 UTC 2026-08-22.
- **Transcript:** `/tmp/pi-subagents-1000/home-splunk-Apps-spark-dashboard/01a01bc1-e65b-7d15-bc2f-19b960ae07e5/tasks/26205272-7628-4f3.output` (JSONL, 27 events; last write 11:39:05 EDT — nothing since).

## What it did

1. Confirmed the first baseline harness run was invalid (all 27 entries HTTP 401 —
   auth header dropped / bash `!` history expansion in creds), accepted the parent's
   note that `baseline-r2` was being re-run.
2. Deployed the A/B dashboard through the web UI (Playwright): create dialog →
   Monaco paste → Apply → Save. **Success** — but the dialog auto-derived the view
   ID from the display name, so the live view became `spark_dashboard_perf`
   instead of the contracted `spark_perf`.
3. Investigated the rename problem: REST views API (the `spark_perf` 404 /
   `spark_dashboard_perf` 6189 B entries), found it runs as user `splunk` and the
   views dir is writable.
4. **Last action — where it left off:** a shell loop that `mv spark_dashboard_perf.xml
   spark_perf.xml` on disk and polled REST to see if the rename took. The transcript
   ends at that tool call with **no result event** — the child stalled/hung there and
   never finished or reported.

## How it was resolved (parent took over)

- Disk rename was dead on arrival anyway: on this 10.4 node-arch build the file
  watcher does not index directly-written/renamed view files (view changes must go
  through the UI save path).
- Parent re-deployed via `tools/apply-dashboard.js` with
  `VIEW_NAME=spark_dashboard_perf DISPLAY_NAME='Spark Dashboard (perf)' FORCE_EXISTS=1`
  (the contract view name was relaxed to `spark_dashboard_perf`), removed the orphan
  `spark_perf.xml` file, and rendered A/B green (0 "No results found").
- Real A/B numbers then captured from the live job list (see `test-results.md`,
  `REPORT.md`). Final state: production `spark_dashboard` = optimized, A/B copy
  `spark_dashboard_perf` left in place. No `spark_perf` artifact remains.

## Stop status (verified 2026-08-22 ~12:35 EDT)

- `ps`: no child processes of the main pi session; no orphaned chromium/playwright.
- `subagent` fleet view: **no active runs**; `interrupt`/`stop` for the run id both
  return "no run found in this session" (its runtime was lost across a session
  compaction — the registry no longer knows it, and the process is gone).
- Nothing to kill; the "stuck agent" indicator was a stale pre-compaction UI state.
