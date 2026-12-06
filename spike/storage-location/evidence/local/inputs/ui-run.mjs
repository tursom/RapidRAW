import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { writeFile } from 'node:fs/promises';
import { createServer as createViteServer } from 'vite';
import { chromium } from '/root/.cache/rapidraw-browser-checks/node_modules/playwright/index.mjs';

const vite = await createViteServer({ server: { middlewareMode: true, hmr: false }, cacheDir: 'checks/storage-location-ui/.vite' });
const server = createServer(async (req, res) => {
  if (req.url.startsWith('/__storage')) {
    res.setHeader('Content-Type', 'text/html');
    res.end(await vite.transformIndexHtml(req.url, '<html><body><div id="root"></div><script type="module" src="/checks/storage-location-ui/fixture.tsx"></script></body></html>'));
  } else vite.middlewares(req, res, () => { res.statusCode = 404; res.end(); });
});
await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
const browser = await chromium.launch({ headless: true, executablePath: process.env.RAPIDRAW_BROWSER_PATH, args: ['--no-sandbox'] });
const base = `http://127.0.0.1:${server.address().port}/__storage`;
const results = [];
let page;
let errors;
const snap = () => page.evaluate(() => window.fixture.snapshot());
const call = (method, ...args) => page.evaluate(({ method, args }) => window.fixture[method](...args), { method, args });
const named = (name) => page.getByRole('button', { name, exact: true });
async function load(query = '') {
  if (page) await page.close();
  page = await browser.newPage({ viewport: { width: 900, height: 700 } });
  errors = [];
  page.on('pageerror', (e) => errors.push(String(e)));
  await page.goto(base + query);
  await page.waitForFunction(() => window.fixture && (window.fixture.snapshot().eventsReady || location.search.includes('android')));
  await page.waitForTimeout(80);
}
async function test(name, fn) {
  try { await fn(); assert.deepEqual(errors, []); results.push({ name, pass: true }); console.log('PASS', name); }
  catch (error) { results.push({ name, pass: false, error: String(error), browserErrors: errors }); console.log('FAIL', name, String(error), errors); }
}
async function choose() { await named('Change location…').click(); await page.getByRole('dialog').waitFor(); }
async function starts() { return (await snap()).calls?.filter?.((c) => c.cmd === 'storage_location_start') ?? await page.evaluate(() => window.fixture.calls.filter(c => c.cmd === 'storage_location_start')); }
try {
  await test('first choice never automatically prepares or migrates; Escape/backdrop blocked; native keyboard Continue and Stay', async () => {
    await load('?first');
    assert.equal((await snap()).dialog, 'first');
    assert.equal(await page.evaluate(() => window.fixture.calls.some(c => /prepare|start$/.test(c.cmd))), false);
    await call('resetLeaks');
    await page.keyboard.press('Escape');
    await page.locator('[data-storage-location-overlay]').click({ position: { x: 3, y: 3 } });
    assert.equal((await snap()).dialog, 'first');
    assert.deepEqual((await snap()).keyboardLeaks, []);
    await named('Continue').focus();
    await page.keyboard.press('Enter');
    await page.getByRole('dialog', { name: 'Change data storage location' }).waitFor();
    assert.equal((await snap()).plan.to, 'D:\\\\RapidRAW Data'.replace('\\\\', '\\'));
    await page.keyboard.press('Escape');
    assert.equal((await snap()).dialog, 'first');
    await named('Stay on system drive').click();
    assert.equal((await snap()).dialog, null);
    await call('refresh');
    assert.equal((await snap()).dialog, null);
  });
  await test('existing data requires confirmation, explains no copy/overwrite and warns for removable drive', async () => {
    await load(); await call('config', { existing: true, removable: true }); await choose();
    assert.equal((await snap()).plan.existing, true);
    await page.getByRole('dialog', { name: 'RapidRAW data already exists here' }).waitFor();
    assert.match(await page.getByRole('dialog').innerText(), /will not be copied/);
    assert.match(await page.getByRole('dialog').innerText(), /removable drive/);
    assert.equal((await starts()).length, 0);
    await page.keyboard.press('Escape');
    const plan = (await snap()).plan;
    await named('Change location…').click();
    assert.deepEqual((await snap()).plan, plan);
    assert.equal((await snap()).dialog, 'confirm');
  });
  await test('copy confirmation paths/bytes/cache/restart; block while flushing; cancel waits for save without starting', async () => {
    await load(); await choose();
    assert.match(await page.getByRole('dialog').innerText(), /Caches will not be copied/);
    await call('config', { heldFlush: true });
    await named('Start migration').click();
    assert.equal((await snap()).dialog, 'progress'); assert.equal((await snap()).inert, true);
    await named('Cancel').click();
    assert.equal((await snap()).dialog, 'progress'); assert.equal((await starts()).length, 0);
    await call('releaseSave');
    await page.waitForFunction(() => window.fixture.snapshot().dialog === 'confirm');
    assert.equal((await starts()).length, 0);
    assert.equal(await page.evaluate(() => window.fixture.calls.find(c => c.cmd === 'flush:start').dialog), 'progress');
  });
  await test('backend cancel acknowledgement keeps overlay until rollback completion; publishes noncancellable; restarts blocked', async () => {
    await load(); await choose(); await named('Start migration').click();
    await call('progress', 'copying'); await named('Cancel').click();
    assert.equal((await snap()).dialog, 'progress'); assert.equal((await snap()).cancelRequested, true);
    assert.equal(await page.evaluate(() => window.fixture.calls.filter(c => c.cmd === 'storage_location_cancel').length), 1);
    await page.keyboard.press('Escape'); assert.equal((await snap()).dialog, 'progress');
    await call('endStart'); await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
    await choose(); await named('Start migration').click(); await call('progress', 'publishing');
    assert.equal(await named('Cancel').isDisabled(), true);
    await call('endStart', true); await page.waitForFunction(() => window.fixture.snapshot().progress.phase === 'restarting');
    assert.equal(await named('Cancel').isDisabled(), true); await page.keyboard.press('Escape'); assert.equal((await snap()).dialog, 'progress');
  });
  await test('cancel during start handshake is deferred to backend progress, then rollback settles', async () => {
    await load(); await choose(); await named('Start migration').click(); await named('Cancel').click();
    assert.equal(await page.evaluate(() => window.fixture.calls.filter(c => c.cmd === 'storage_location_cancel').length), 0);
    await call('progress', 'copying');
    assert.equal(await page.evaluate(() => window.fixture.calls.filter(c => c.cmd === 'storage_location_cancel').length), 1);
    await call('endStart'); await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
  });
  await test('each actual busy field blocks migration without cancelling jobs', async () => {
    await load(); await choose();
    for (const field of ['activeAiTasks', 'aiCurrent', 'aiQueued', 'pendingAi', 'export', 'import', 'model', 'cancelling', 'isGeneratingAi', 'isGeneratingAiMask', 'isAutoStraightening', 'container']) {
      assert.equal(await call('busy', field), true, field);
      await named('Start migration').click();
      assert.equal((await snap()).dialog, 'confirm', field);
      assert.match((await snap()).error, /Wait for/);
    }
    assert.equal((await starts()).length, 0);
    assert.equal(await page.evaluate(() => window.fixture.calls.some(c => c.cmd.includes('cancel'))), false);
  });
  await test('busy state is checked again after flush', async () => {
    await load(); await choose(); await call('config', { heldFlush: true }); await named('Start migration').click();
    await call('busy', 'model'); await call('releaseSave');
    await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
    assert.equal((await starts()).length, 0); assert.match((await snap()).error, /Wait for/);
  });
  await test('failed save prevents start and reports localized actual error; failure never claims success', async () => {
    await load(); await choose(); await call('language', 'zh-CN'); await call('failSave');
    await named('开始迁移').click(); await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
    assert.equal((await starts()).length, 0); assert.match((await snap()).error, /未能完成存储操作.*disk \[测试\] disconnected/);
    assert.match(await page.locator('.Toastify').innerText(), /未能完成存储操作.*disk \[测试\] disconnected/);
  });
  await test('cleanup Keep persists false and retains settings entry; delete requires confirmation and sends no paths', async () => {
    await load('?cleanup'); await named('Keep').click(); assert.equal((await snap()).info.pendingCleanup.ask, false);
    await call('refresh'); assert.equal((await snap()).dialog, null);
    await named('Delete old data').click(); assert.equal((await snap()).dialog, 'delete');
    await named('Cancel').click(); assert.equal((await snap()).info.pendingCleanup.paths.length, 1);
    await named('Delete old data').click(); await named('Delete').click();
    assert.equal((await snap()).info.pendingCleanup, null);
    assert.deepEqual(await page.evaluate(() => window.fixture.calls.filter(c => c.cmd === 'storage_location_cleanup').map(c => c.args)), [{ delete: false }, { delete: true }]);
  });
  await test('automatic first cleanup is not prompted; macOS never shows first-run suggestion', async () => {
    await load('?cleanup&automatic'); assert.equal((await snap()).dialog, null);
    await load('?first&platform=macos'); assert.equal((await snap()).dialog, null);
  });
  await test('cleanup failure shows actual error and retains prompt and old paths', async () => {
    await load('?cleanup'); await call('config', { failure: { storage_location_cleanup: 'Permission denied [old]' } }); await named('Delete').click();
    assert.equal((await snap()).dialog, 'cleanup'); assert.match((await snap()).error, /Permission denied \[old\]/);
  });
  await test('native folder picker cancellation and validation error preserve first choice', async () => {
    await load('?first'); await call('config', { folder: null }); await named('Change…').click(); assert.equal((await snap()).dialog, 'first');
    await call('config', { folder: '/forbidden', failure: { storage_location_prepare: 'Target overlaps current data' } }); await named('Change…').click();
    assert.equal((await snap()).dialog, 'first'); assert.match((await snap()).error, /Target overlaps/);
  });
  await test('invalid re-selection discards the backend-invalidated plan and leaves an actionable first choice', async () => {
    await load('?first'); await named('Continue').click();
    assert.equal((await snap()).dialog, 'confirm');
    await call('config', { failure: { storage_location_prepare: 'Target cannot be used' } });
    await named('Choose another folder').click();
    assert.equal((await snap()).dialog, 'first'); assert.equal((await snap()).plan, null);
    await named('Stay on system drive').click(); assert.equal((await snap()).dialog, null);
  });
  await test('restore default uses null parent and explicit restore flag; open actual folder uses backend', async () => {
    await load(); await call('setInfo', { custom: true }); await call('refresh'); await named('Open folder').click(); await named('Restore default location').click();
    assert.deepEqual(await page.evaluate(() => window.fixture.calls.find(c => c.cmd === 'storage_location_prepare').args), { folder: null, restoreDefault: true });
    assert.equal((await snap()).plan.to, 'C:\\default');
    assert.equal(await page.evaluate(() => window.fixture.calls.filter(c => c.cmd === 'storage_location_open').length), 1);
  });
  await test('focus trap and capture isolate latched real SpeedEdit and Settings-like capture listeners', async () => {
    await load(); await page.keyboard.press('KeyW');
    assert.equal((await snap()).speed, true);
    await call('open'); await page.getByRole('dialog').waitFor(); await call('resetLeaks');
    const before = (await snap()).targetValue;
    for (const key of ['KeyW', 'ArrowRight', 'KeyR', 'KeyV', 'KeyQ', 'KeyE']) await page.keyboard.press(key);
    assert.equal((await snap()).targetValue, before); assert.deepEqual((await snap()).keyboardLeaks, []);
    for (let i = 0; i < 8; i++) { await page.keyboard.press('Tab'); assert.equal(await page.evaluate(() => !!document.activeElement?.closest('[role="dialog"]')), true); }
    await page.keyboard.press('Escape'); assert.equal((await snap()).dialog, null); assert.deepEqual((await snap()).keyboardLeaks, []);
    assert.equal((await snap()).inert, false);
  });
  await test('settings unmount keeps global migration state and progress alive', async () => {
    await load(); await choose(); await named('Start migration').click();
    await page.evaluate(() => document.getElementById('toggle-settings').click());
    assert.equal((await snap()).dialog, 'progress'); await call('progress', 'verifying');
    assert.equal((await snap()).progress.phase, 'verifying');
    await call('rejectStart', 'Copy verification failed'); await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
    assert.match((await snap()).error, /Copy verification failed/);
  });
  await test('all 15 remaining languages resolve missing keys through English fallback', async () => {
    await load();
    for (const language of ['de', 'zh-TW', 'pl', 'es', 'fr', 'it', 'pt', 'ja', 'ko', 'ru', 'uk', 'ca', 'nl', 'cs', 'lt']) {
      const text = await call('language', language); assert.equal(text.title, 'Data storage location'); assert.match(text.error, /test$/);
    }
  });
  await test('small-window dialog scrolls focused controls into view and has no horizontal overflow', async () => {
    await load('?first');
    await page.setViewportSize({ width: 420, height: 450 });
    await call('language', 'zh-CN');
    await page.screenshot({ path: 'checks/storage-location-ui/first-zh.png' });
    await named('继续').click();
    const dialog = page.getByRole('dialog');
    assert.equal(await dialog.evaluate(e => e.scrollWidth <= e.clientWidth + 1), true);
    for (let i = 0; i < 5; i++) await page.keyboard.press('Tab');
    assert.equal(await page.evaluate(() => {
      const focused = document.activeElement;
      const parent = focused?.closest('[role="dialog"]');
      if (!parent) return false;
      const a = focused.getBoundingClientRect(), b = parent.getBoundingClientRect();
      return a.top >= b.top && a.bottom <= b.bottom;
    }), true);
    await page.screenshot({ path: 'checks/storage-location-ui/confirm-zh-small.png' });
  });
  await test('Android renders no storage UI and no storage API is invoked even through actions', async () => {
    await load('?platform=android&first'); await call('androidActions');
    assert.equal(await page.getByRole('dialog').count(), 0); assert.equal(await named('Change location…').count(), 0);
    assert.deepEqual(await page.evaluate(() => window.fixture.calls), []);
  });
} finally {
  await page?.close(); await browser.close(); await vite.close(); await new Promise(resolve => server.close(resolve));
  await writeFile('checks/storage-location-ui/browser-results.json', JSON.stringify({ nativeTransport: 'mock', realProductionComponents: true, results }, null, 2));
}
console.log(`${results.filter(r => r.pass).length}/${results.length} passed`);
if (results.some(r => !r.pass)) process.exitCode = 1;
