const { chromium } = require('/home/splunk/Apps/spark-dashboard/frontend/node_modules/playwright-core');
const fs = require('fs');
const path = require('path');
const OUT = path.join(__dirname, 'out');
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
  await page.goto('https://127.0.0.1:8000/en-US/account/login', { waitUntil: 'domcontentloaded' });
  await page.fill('input[name="username"]', process.env.SPLUNK_USER || 'claude');
  await page.fill('input[name="password"]', process.env.SPLUNK_PASSWORD);
  await page.keyboard.press('Enter');
  await page.waitForTimeout(6000);
  await page.goto('https://127.0.0.1:8000/en-US/app/search/spark_dashboard', { waitUntil: 'domcontentloaded', timeout: 40000 });
  await page.waitForTimeout(35000);
  const body = await page.evaluate(() => document.body.innerText);
  fs.writeFileSync(path.join(OUT, 'view-text.txt'), body);
  console.log(body.slice(0, 4500));
  await browser.close();
})().catch(e => { console.error('FATAL', e); process.exit(1); });
