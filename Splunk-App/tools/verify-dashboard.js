// Final verification: open the dashboard view, scan for live values + errors, screenshot.
const { chromium } = require('/home/splunk/Apps/spark-dashboard/frontend/node_modules/playwright-core');
const fs = require('fs');
const OUT = require('path').join(__dirname, 'out');
if (!process.env.SPLUNK_PASSWORD) { console.error('SPLUNK_PASSWORD env is required (the login is no longer hardcoded)'); process.exit(1); }
fs.mkdirSync(OUT, { recursive: true });
(async () => {
  const browser = await chromium.launch({
    executablePath: process.env.HOME + '/.cache/ms-playwright/chromium-1228/chrome-linux64/chrome',
    headless: true, args: ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage'],
  });
  const context = await browser.newContext({ viewport: { width: 1920, height: 1080 }, ignoreHTTPSErrors: true });
  const page = await context.newPage();
  page.setDefaultTimeout(40000);
  const t0 = Date.now();
  const step = (s) => console.log('[' + Math.round((Date.now() - t0) / 1000) + 's]', s);

  await page.goto('https://127.0.0.1:8000/en-US/account/login', { waitUntil: 'domcontentloaded' });
  await page.fill('input[name="username"]', process.env.SPLUNK_USER || 'claude');
  await page.fill('input[name="password"]', process.env.SPLUNK_PASSWORD);
  await page.keyboard.press('Enter');
  await page.waitForTimeout(6000);
  await page.goto('https://127.0.0.1:8000/en-US/app/search/spark_dashboard', { waitUntil: 'domcontentloaded', timeout: 40000 });
  step('view loaded, waiting 40s for 27 searches to run');
  await page.waitForTimeout(40000);

  const scan = await page.evaluate(() => {
    const body = document.body.innerText;
    const errors = body.match(/(Error in|Failed to|failed to|invalid)[^\n]{0,140}/gi) || [];
    const nums = body.match(/\d{1,3}(?:\.\d+)?\s*(?:%|°C|W|GB|MB|ms|tps|req|tokens|vLLM|KV|PREFILL|DECODE)?/g) || [];
    const titles = ['PREFILL', 'DECODE', 'GPU', 'CPU', 'Memory', 'KV Cache', 'Events', 'Engine', 'vLLM']
      .map(k => body.includes(k));
    return {
      bodyLen: body.length,
      titles: titles.filter(Boolean).length + '/9 present',
      errorCount: errors.length,
      errors: errors.slice(0, 5),
      numericSamples: nums.slice(0, 20).join(', ').slice(0, 300),
    };
  });
  step('SCAN: ' + JSON.stringify(scan, null, 1));
  await page.screenshot({ path: OUT + '/view-final.png', fullPage: false });
  await page.screenshot({ path: OUT + '/view-full.png', fullPage: true });
  await browser.close();
})().catch(e => { console.error('FATAL', e); process.exit(1); });
