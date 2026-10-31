#!/usr/bin/env bash
# tools/promote.sh — copy the optimized (base+chain) dashboard to production.
# Run AFTER the A/B dashboard has rendered green. Steps are idempotent.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "==> 1/4 apply both definitions to the production views (UI save path)"
VIEW_NAME=spark_dashboard DISPLAY_NAME='Spark Dashboard' node tools/apply-dashboard.js
VIEW_NAME=spark_dashboard_events DISPLAY_NAME='Spark Dashboard (Events)' \
  DEF_PATH="$PWD/dashboards/spark-dashboard-events.json" node tools/apply-dashboard.js

echo "==> 2/4 sync the installable app tree"
APP_SRC=app/spark_dashboard
APP_DST=/opt/splunk/etc/apps/spark_dashboard
for rel in app.conf \
  default/data/ui/nav/default.xml \
  default/data/ui/views/spark_dashboard.xml \
  default/data/ui/views/spark_dashboard_events.xml; do
  mkdir -p "$APP_DST/$(dirname "$rel")"
  cp "$APP_SRC/$rel" "$APP_DST/$rel"
done
rm -f spark_dashboard.tgz
tar -czf spark_dashboard.tgz -C app spark_dashboard
echo "    app tree + tgz synced ($(du -h spark_dashboard.tgz | cut -f1))"

echo "==> 3/4 sync the admin copy (disk; served after next splunkd restart —"
cp app/spark_dashboard/default/data/ui/views/spark_dashboard.xml \
  /opt/splunk/etc/users/admin/search/local/data/ui/views/spark.xml
echo "    the running admin view stays on the cached definition until then)"
echo "    (no admin copy for the events view: it has no cached instance to bust)"

echo "==> 4/4 render-check production"
node tools/render-check.js spark_dashboard 50000
