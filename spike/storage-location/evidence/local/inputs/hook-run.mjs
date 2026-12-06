import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { writeFile } from 'node:fs/promises';
import { createServer as createViteServer } from '/root/dev/work/tbt/RapidRAW/node_modules/vite/dist/node/index.js';
import { chromium } from '/root/.cache/rapidraw-browser-checks/node_modules/playwright/index.mjs';
const out = '/root/dev/work/tbt/RapidRAW/checks/storage-location-native/frontend-regressions';
const vite = await createViteServer({ root: '/root/dev/work/tbt/RapidRAW', resolve: { dedupe: ['react', 'react-dom', '@tauri-apps/api'] }, server: { middlewareMode: true, hmr: false, fs: { allow: ['/root/dev/work/tbt'] } }, cacheDir: out + '/.vite' });
const server = createServer(async (req, res) => {
  if (req.url.startsWith('/__review')) {
    res.setHeader('Content-Type', 'text/html');
    res.end(await vite.transformIndexHtml(req.url, `<html><body><div id="root"></div><script type="module" src="/@fs${out}/fixture.tsx"></script></body></html>`));
  } else vite.middlewares(req, res, () => { res.statusCode = 404; res.end(); });
});
await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const browser = await chromium.launch({ headless: true, executablePath: process.env.RAPIDRAW_BROWSER_PATH, args: ['--no-sandbox'] });
let page, errors;
const results = [];
const call = (method, ...args) => page.evaluate(({ method, args }) => window.fixture[method](...args), { method, args });
const snapshot = () => call('snapshot');
const calls = (kind) => page.evaluate(kind => window.fixture.calls.filter(c => c.cmd === (window.fixture.commands[kind] ?? kind)), kind);
async function load(query = '') {
  await page?.close();
  page = await browser.newPage();
  page.setDefaultTimeout(8000);
  errors = [];
  page.on('pageerror', error => errors.push(String(error)));
  await page.goto(`http://127.0.0.1:${server.address().port}/__review${query}`);
  await page.waitForFunction(() => window.fixture && !window.fixture.snapshot().presetsLoading && (window.fixture.snapshot().eventsReady || location.search.includes('android')));
  await page.waitForTimeout(90); // establish the real hook's initial ready-image baseline
}
async function waitCalls(kind, count = 1) {
  await page.waitForFunction(({ kind, count }) => window.fixture.calls.filter(c => c.cmd === (window.fixture.commands[kind] ?? kind)).length >= count, { kind, count });
}
async function test(name, fn) {
  try { await fn(); assert.deepEqual(errors, []); results.push({ name, pass: true }); console.log('PASS', name); }
  catch (error) { results.push({ name, pass: false, error: String(error), browserErrors: errors }); console.log('FAIL', name, String(error), errors); }
}
try {
  await test('real image hook drains same-turn pre-idle edit and holds start for both metadata and auto-sync', async () => {
    await load(); await call('prepare'); await call('hold', 'edit'); await call('hold', 'sync');
    await call('editAndStart', { exposure: 1.25 });
    await waitCalls('edit'); await waitCalls('sync');
    assert.equal((await calls('storage_location_start')).length, 0);
    assert.equal((await calls('edit'))[0].args.adjustments.exposure, 1.25);
    assert.equal((await calls('edit'))[0].phase, 'flushing');
    assert.deepEqual((await calls('sync'))[0].args, { paths: ['other.raw'], adjustments: { exposure: 1.25 } });
    assert.equal((await snapshot()).inert, true);
    await call('release', 'edit'); await page.waitForTimeout(30);
    assert.equal((await calls('storage_location_start')).length, 0);
    await call('release', 'sync'); await waitCalls('storage_location_start');
    await page.waitForTimeout(380);
    assert.equal((await calls('edit')).length, 1); assert.equal((await calls('sync')).length, 1);
  });
  await test('real image hook drains a live dragging edit before the idle callback can exist', async () => {
    await load(); await call('prepare'); await call('editAndStart', { exposure: 2 }, true);
    await waitCalls('storage_location_start');
    assert.equal((await calls('edit'))[0].args.adjustments.exposure, 2);
    assert.equal((await calls('sync'))[0].args.adjustments.exposure, 2);
  });
  await test('save barrier persists actual adjustments while an unsaved preview override is active', async () => {
    await load(); await call('prepare'); await call('edit', { exposure: 0.75 }); await call('preview', 4.5); await call('start');
    await waitCalls('storage_location_start');
    assert.equal((await calls('edit'))[0].args.adjustments.exposure, 0.75);
    assert.equal((await calls('sync'))[0].args.adjustments.exposure, 0.75);
  });
  await test('failed metadata blocks migration, retries once per later flush, and recovers without another edit', async () => {
    await load(); await call('fail', 'edit', 'disk disconnected'); await call('prepare'); await call('editAndStart', { exposure: 1 });
    await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
    assert.equal((await calls('storage_location_start')).length, 0);
    assert.match((await snapshot()).error, /disk disconnected/);
    assert.equal((await calls('edit')).length, 1);
    assert.equal((await call('flush')).ok, false);
    assert.equal((await calls('edit')).length, 2);
    await call('fail', 'edit'); await call('prepare'); await call('start'); await waitCalls('storage_location_start');
    assert.equal((await calls('edit')).length, 3);
    assert.equal((await calls('edit'))[2].args.adjustments.exposure, 1);
    assert.equal((await call('flush')).ok, true);
    assert.equal((await calls('edit')).length, 3);
  });
  await test('failed auto-sync blocks migration and retries the unchanged delta after reconnect', async () => {
    await load(); await call('fail', 'sync', 'sync disk missing'); await call('prepare'); await call('editAndStart', { contrast: 20 });
    await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
    assert.equal((await calls('storage_location_start')).length, 0);
    await call('fail', 'sync'); await call('prepare'); await call('start'); await waitCalls('storage_location_start');
    assert.equal((await calls('sync')).length, 2);
    assert.deepEqual((await calls('sync'))[1].args.adjustments, { contrast: 20 });
  });
  await test('newer auto-sync merges dirty fields and cannot erase a previously failed delta', async () => {
    await load(); await call('fail', 'sync', 'disk missing'); await call('edit', { exposure: 1.5 });
    assert.equal((await call('flush')).ok, false);
    await call('edit', { contrast: 30 }); assert.equal((await call('flush')).ok, false);
    await call('fail', 'sync'); assert.equal((await call('flush')).ok, true);
    const sync = await calls('sync');
    assert.deepEqual(sync.at(-1).args.adjustments, { exposure: 1.5, contrast: 30 });
    assert.equal(sync.length, 3);
  });
  await test('real presets hook retains a failed snapshot, blocks migration, and retries without a new preset change', async () => {
    await load(); await call('fail', 'presets', 'presets disk disconnected'); await call('addPreset', 'Keep me');
    await call('prepare'); await call('start');
    await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
    assert.equal((await calls('storage_location_start')).length, 0);
    assert.equal((await calls('presets')).length, 1);
    await call('fail', 'presets'); await call('prepare'); await call('start'); await waitCalls('storage_location_start');
    const writes = await calls('presets'); assert.equal(writes.length, 2);
    assert.deepEqual(writes[1].args, writes[0].args);
    assert.equal(writes[1].args.presets[0].preset.name, 'Keep me');
  });
  await test('newer preset snapshot supersedes stale retry, including a retry retained across hook unmount', async () => {
    await load(); await call('fail', 'presets', 'disk missing'); const preset = await call('addPreset', 'Old');
    assert.equal((await call('flush')).ok, false);
    await call('renamePreset', preset.id, 'Newest');
    await call('unmountPresets'); await page.waitForTimeout(30);
    await call('fail', 'presets'); assert.equal((await call('flush')).ok, true);
    assert.equal((await calls('presets')).at(-1).args.presets[0].preset.name, 'Newest');
    assert.equal((await calls('presets')).length, 3);
  });
  await test('late rejection of superseded tracked write cannot resurrect its failure or stale retry', async () => {
    await load(); await call('revisionRace'); assert.equal((await call('flush')).ok, true);
  });
  for (const terminal of ['failed', 'cancelled']) {
    await test(`attached ${terminal} remains blocked until backend info busy=false, then becomes usable`, async () => {
      await load('?attached'); assert.equal((await snapshot()).dialog, 'progress'); assert.equal((await snapshot()).ownsStart, false);
      await call('progress', terminal); await page.waitForTimeout(220);
      assert.equal((await snapshot()).dialog, 'progress'); assert.equal((await snapshot()).inert, true);
      assert.equal(await page.getByRole('button', { name: 'Cancel', exact: true }).isDisabled(), true);
      if (terminal === 'failed') assert.match((await snapshot()).error, /Migration failed/);
      assert.equal((await calls('storage_location_start')).length, 0);
      await call('setBusy', false);
      await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
      assert.equal((await snapshot()).working, false); assert.equal((await snapshot()).inert, false);
      await call('prepare'); assert.equal((await snapshot()).dialog, 'confirm');
    });
  }
  await test('attached operation also recovers if terminal event was missed', async () => {
    await load('?attached'); await call('setBusy', false);
    await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
    assert.equal((await snapshot()).working, false);
  });
  await test('owned terminal event and backend cancel acknowledgement do not unblock before start promise settles', async () => {
    await load(); await call('prepare'); await call('start'); await waitCalls('storage_location_start');
    await call('progress', 'ready'); await call('cancel'); await call('progress', 'cancelled');
    await call('setBusy', false); await call('refresh'); await page.waitForTimeout(150);
    assert.equal((await snapshot()).dialog, 'progress'); assert.equal((await snapshot()).ownsStart, true);
    await call('finish'); await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
    assert.equal((await snapshot()).ownsStart, false);
  });
  await test('existing-target cancel during starting is delivered exactly once on ready acknowledgement', async () => {
    await load('?existing'); await call('prepare'); await call('start'); await waitCalls('storage_location_start');
    assert.equal((await snapshot()).progress.phase, 'starting'); await call('cancel');
    assert.equal((await calls('storage_location_cancel')).length, 0);
    await call('progress', 'ready'); await waitCalls('storage_location_cancel');
    await call('progress', 'ready'); await call('progress', 'checkingsource');
    assert.equal((await calls('storage_location_cancel')).length, 1);
    assert.equal((await snapshot()).dialog, 'progress');
    await call('progress', 'cancelled'); await call('finish');
    await page.waitForFunction(() => window.fixture.snapshot().dialog === null);
  });
  for (const phase of ['copying', 'verifying', 'checkingsource']) {
    await test(`${phase} acknowledges and delivers deferred cancellation`, async () => {
      await load(); await call('prepare'); await call('start'); await waitCalls('storage_location_start'); await call('cancel'); await call('progress', phase);
      await waitCalls('storage_location_cancel'); assert.equal((await calls('storage_location_cancel')).length, 1);
    });
  }
  await test('Android keeps legacy debounce timing, batch auto-sync paths and zero migration API calls', async () => {
    await load('?android'); await call('edit', { exposure: 2 });
    assert.equal((await call('flush')).ok, true); assert.equal((await calls('edit')).length, 0);
    await waitCalls('edit'); assert.equal((await calls('edit'))[0].args.adjustments.exposure, 2);
    assert.deepEqual((await calls('sync'))[0].args.paths, ['other.raw', 'third.raw']);
    assert.equal((await calls('sync')).length, 1);
    assert.equal(await page.evaluate(() => window.fixture.calls.filter(c => c.cmd.startsWith('storage_location_')).length), 0);
    await call('addPreset', 'Android'); assert.equal((await call('flush')).ok, true);
    assert.equal((await calls('presets')).length, 0); await waitCalls('presets');
    await call('fail', 'edit', 'android disk'); await call('edit', { exposure: 3 }); await waitCalls('edit', 2);
    assert.equal((await call('flush')).ok, true); assert.equal((await calls('edit')).length, 2);
  });
} finally {
  await page?.close(); await browser.close(); await vite.close(); await new Promise(resolve => server.close(resolve));
  await writeFile(out + '/browser-results.json', JSON.stringify({ nativeTransport: 'mock', realHooks: ['useImageProcessing', 'useEditorActions', 'usePresets'], results }, null, 2));
}
console.log(`${results.filter(r => r.pass).length}/${results.length} passed`);
if (results.some(r => !r.pass)) process.exitCode = 1;
