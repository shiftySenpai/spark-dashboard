// Full flow: ensure dashboard exists (dialog create if not) → source editor →
// clipboard paste → Apply → Save → verify on disk.
const { chromium } = require('/home/splunk/Apps/spark-dashboard/frontend/node_modules/playwright-core');
const fs = require('fs');
const OUT = require('path').join(__dirname, 'out');
if (!process.env.SPLUNK_PASSWORD) { console.error('SPLUNK_PASSWORD env is required (the login is no longer hardcoded)'); process.exit(1); }
fs.mkdirSync(OUT, { recursive: true });

const DEF = fs.readFileSync(process.env.DEF_PATH || '/home/splunk/Apps/spark-dashboard/Splunk-App/dashboards/spark-dashboard.json', 'utf8');
const VIEW_NAME = process.env.VIEW_NAME || 'spark_dashboard';
const DISPLAY_NAME = process.env.DISPLAY_NAME || 'Spark Dashboard';
const VIEW_FILE = `/opt/splunk/etc/users/claude/search/local/data/ui/views/${VIEW_NAME}.xml`;

(async () => {
  const browser = await chromium.launch({
    executablePath: process.env.HOME + '/.cache/ms-playwright/chromium-1228/chrome-linux64/chrome',
    headless: true,
    args: ['--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage'],
  });
  const context = await browser.newContext({ viewport: { width: 1920, height: 1080 }, ignoreHTTPSErrors: true });
  await context.grantPermissions(['clipboard-read', 'clipboard-write'], { origin: 'https://127.0.0.1:8000' }).catch(() => {});
  const page = await context.newPage();
  page.setDefaultTimeout(40000);
  const t0 = Date.now();
  const step = (s) => console.log('[' + Math.round((Date.now() - t0) / 1000) + 's]', s);

  await page.goto('https://127.0.0.1:8000/en-US/account/login', { waitUntil: 'domcontentloaded' });
  await page.fill('input[name="username"]', process.env.SPLUNK_USER || 'claude');
  await page.fill('input[name="password"]', process.env.SPLUNK_PASSWORD);
  await page.keyboard.press('Enter');
  await page.waitForTimeout(6000);
  step('logged in');

  // --- does the dashboard exist?
  await page.goto('https://127.0.0.1:8000/en-US/app/search/dashboards', { waitUntil: 'domcontentloaded', timeout: 40000 });
  await page.waitForTimeout(10000);
  const exists = process.env.FORCE_EXISTS === '1' || await page.evaluate((t) => document.body.innerText.includes(t), DISPLAY_NAME);
  step('hub loaded, dashboard exists: ' + exists);

  if (!exists) {
    const clicked = await page.evaluate(() => {
      const btn = Array.from(document.querySelectorAll('button')).find(b => b.textContent.trim() === 'Create New Dashboard' && b.offsetParent !== null);
      if (!btn) return false;
      btn.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true }));
      return true;
    });
    if (!clicked) throw new Error('NO CREATE BUTTON');
    step('create button dispatched');
    await page.waitForTimeout(3000);
    await page.evaluate(() => {
      document.querySelector('[data-test="dashboard-type-udf"]').closest('button').click();
    });
    await page.waitForTimeout(400);
    await page.evaluate(() => {
      document.querySelector('[data-test="dashboard-layout-absolute"]').closest('button').click();
    });
    await page.waitForTimeout(400);
    // fill AFTER radio clicks (re-render can clobber React-controlled values),
    // via keystrokes so controlled inputs register state.
    const dlg = await page.$('[data-test="create-dashboard-dialog"]');
    const inputs = await dlg.$$('input[data-test="textbox"]');
    await inputs[0].evaluate(el => { el.focus(); el.select(); });
    await page.keyboard.type(DISPLAY_NAME);
    const areas = await dlg.$$('textarea[data-test="textbox"]');
    if (areas.length) {
      await areas[0].evaluate(el => { el.focus(); el.select(); });
      await page.keyboard.type(VIEW_NAME);
    }
    await page.waitForTimeout(400);
    const filledVals = await page.evaluate(() => {
      const box = document.querySelector('[data-test="create-dashboard-dialog"]');
      return Array.from(box.querySelectorAll('input, textarea')).map(e => e.value).join(' | ');
    });
    step('field values: ' + filledVals);
    const state = await page.evaluate(() => ({
      studio: document.querySelector('[data-test="dashboard-type-udf"]').closest('button').getAttribute('aria-checked'),
      abs: document.querySelector('[data-test="dashboard-layout-absolute"]').closest('button').getAttribute('aria-checked'),
    }));
    step('dialog: ' + JSON.stringify(state));
    for (let attempt = 1; attempt <= 3; attempt++) {
      await page.evaluate(() => document.querySelector('button[data-test="create-dashboard"]').click()).catch(() => {});
      step('create click #' + attempt + ', waiting 8s');
      await page.waitForTimeout(8000);
      const stillDlg = await page.$('[data-test="create-dashboard-dialog"]');
      if (!stillDlg) break;
      const dlgInfo = await page.evaluate(() => {
        const box = document.querySelector('[data-test="create-dashboard-dialog"]') || document.querySelector('[role="dialog"]');
        return box ? box.innerText.slice(0, 300).replace(/\n+/g, ' | ') : 'none';
      });
      step('still open: ' + dlgInfo);
    }
    const finalDlg = await page.$('[data-test="create-dashboard-dialog"]');
    if (finalDlg) throw new Error('dialog still open after retries');
    step('dashboard created, waiting for editor');
    await page.waitForTimeout(18000);
  }

  // --- go to editor (id = VIEW_NAME)
  await page.goto(`https://127.0.0.1:8000/en-US/app/search/${VIEW_NAME}/edit`, { waitUntil: 'domcontentloaded', timeout: 40000 });
  await page.waitForTimeout(15000);
  step('editor url: ' + page.url());

  // --- open source editor
  await page.click('button[data-test="source-button"], #source-button', { timeout: 20000 });
  step('source opened');
  await page.waitForTimeout(5000);

  // --- clipboard paste into monaco
  await page.evaluate(async (txt) => { await navigator.clipboard.writeText(txt); }, DEF);
  await page.click('.monaco-editor', { timeout: 20000 });
  await page.waitForTimeout(800);
  await page.keyboard.press('Control+a');
  await page.waitForTimeout(300);
  await page.keyboard.press('Control+v');
  await page.waitForTimeout(8000);
  const lines = await page.evaluate(() => document.querySelectorAll('.view-line').length);
  step('monaco view-lines after paste: ' + lines + ' (expect ~' + DEF.split('\n').length + ')');

  // --- Apply
  await page.evaluate(() => {
    Array.from(document.querySelectorAll('button')).filter(b => b.offsetParent !== null)
      .find(b => (b.textContent || '').trim() === 'Apply')?.click();
  });
  step('apply clicked, waiting 20s');
  await page.waitForTimeout(20000);
  const afterApply = await page.evaluate(() => ({
    srcOpen: !!document.querySelector('[data-test="source-editor-layout"], .monaco-editor'),
    hasPrefill: document.body.innerText.includes('PREFILL'),
    errs: document.body.innerText.match(/(invalid|error|failed|cannot)[^\n]{0,140}/gi)?.slice(0, 6) || [],
  }));
  step('after apply: ' + JSON.stringify(afterApply));

  // --- close source panel, save
  await page.evaluate(() => {
    Array.from(document.querySelectorAll('button')).filter(b => b.offsetParent !== null)
      .find(b => (b.textContent || '').trim() === 'Close')?.click();
  });
  await page.waitForTimeout(3000);
  await page.click('button[data-test="save-button"], #save-button', { timeout: 20000 }).catch(e => step('save FAIL: ' + e.message.split('\n')[0]));
  await page.waitForTimeout(10000);
  step('save attempted');

  // --- verify on disk
  let disk = null;
  try {
    const raw = fs.readFileSync(VIEW_FILE, 'utf8');
    const m = raw.match(/<definition><!\[CDATA\[([\s\S]*?)\]\]>/);
    disk = {
      fileLen: raw.length,
      defLen: m ? m[1].length : 0,
      defTitle: m ? (JSON.parse(m[1]).title) : null,
      nViz: m ? Object.keys(JSON.parse(m[1]).visualizations || {}).length : 0,
    };
  } catch (e) { disk = { error: e.message }; }
  step('DISK: ' + JSON.stringify(disk));
  await page.screenshot({ path: OUT + `/final-editor-${VIEW_NAME}.png` });
  await browser.close();
})().catch(e => { console.error('FATAL', e); process.exit(1); });
