// Exercise the real main window and keyboard handlers. IPC and WebView2 are test doubles,
// not evidence of a native browser drag, clipboard read or platform acceptance.
import assert from 'node:assert/strict';
import { createServer } from 'vite';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE ?? 'playwright');
const vite = await createServer({ server: { host: '127.0.0.1', port: 0, hmr: false } });
await vite.listen();
const browser = await chromium.launch({ headless: true });
try {
  const root = vite.resolvedUrls.local[0];
  const page = await browser.newPage({ viewport: { width: 1400, height: 840 } });
  page.setDefaultTimeout(8000);
  const errors = [];
  page.on('pageerror', (e) => {
    errors.push(String(e));
    console.error(e.stack);
  });
  await page.route('**/*', (route) => {
    const url = route.request().url();
    if (url === root) return route.fulfill({ contentType: 'text/html', body: '<div id="root"></div>' });
    return url.startsWith(root) ? route.continue() : route.abort();
  });
  await page.goto(root);
  await page.evaluate(async () => {
    window.__vite_plugin_react_preamble_installed__ = true;
    const { mockWindows, mockIPC, mockConvertFileSrc } = await import('/node_modules/@tauri-apps/api/mocks.js');
    mockWindows('main');
    mockConvertFileSrc('windows');
    window.__TAURI_OS_PLUGIN_INTERNALS__ = { platform: 'windows' };
    const emit = (await import('/node_modules/@tauri-apps/api/event.js')).emit;
    window.emit = emit;
    window.calls = [];
    window.bytes = [];
    window.rawReads = 0;
    window.clip = { kind: 'none' };
    const items = [];
    const add = (path) => {
      if (!items.some((i) => i.path === path))
        items.push({
          path,
          kind: path.startsWith('/web/') ? 'imported' : 'local',
          image: { path, rating: 0, tags: [] },
        });
    };
    mockIPC(
      (cmd, args) => {
        window.calls.push({ cmd, args });
        switch (cmd) {
          case 'load_settings':
            return { language: 'en', useWgpuRenderer: false };
          case 'history_load':
            return { items: structuredClone(items), lastActivePath: null };
          case 'intake_paths': {
            const folders = args.paths.filter((p) => p === '/folder');
            const valid = args.paths.filter((p) => p.endsWith('.jpg') || p.endsWith('.png') || p.endsWith('.NEF'));
            valid.forEach(add);
            return {
              lastPath: valid.at(-1) ?? null,
              folders: folders.length,
              unsupported: args.paths.length - folders.length - valid.length,
            };
          }
          case 'write_adjustments_marker':
            return new Promise((resolve) => {
              window.finishCopy = () => {
                window.clip = { kind: 'marker' };
                resolve();
              };
            });
          case 'read_system_clipboard':
            if (window.clip.kind === 'defer')
              return new Promise((resolve) => {
                window.finishRead = resolve;
              });
            if (window.clip.kind === 'throw') throw new Error('unavailable');
            return window.clip;
          case 'import_image_bytes':
            if (!(args instanceof Uint8Array)) throw new Error('expected binary IPC');
            window.bytes.push([...args]);
            return '/web/from-drop.png';
          case 'load_image':
            return { width: 640, height: 400, exif: {} };
          case 'load_metadata':
            return {};
          case 'get_ai_jobs_status':
            return { pending: [], running: [], failed: [], completed: [] };
          case 'get_supported_file_types':
            return ['jpg', 'png', 'nef'];
          case 'list_luts':
          case 'generate_lut_previews':
          case 'get_pending_ai_paths':
          case 'get_albums':
          case 'get_lensfun_makers':
          case 'load_presets':
            return [];
        }
      },
      { shouldMockEvents: true },
    );
    window.chrome ??= {};
    window.chrome.webview = {
      postMessageWithAdditionalObjects(message, files) {
        const { type, id } = JSON.parse(message);
        if (type !== 'rapidraw-drop' || typeof id !== 'string') throw new Error('bad message');
        if (files.some((f) => f.name === 'bridge-error')) throw new Error('COM failed');
        if (files.some((f) => f.name === 'web.png'))
          throw new Error('additional File object is not a file on the disk.');
        void emit('intake-drop-paths', { id: 'wrong', paths: ['/wrong.jpg'] });
        void emit('intake-drop-paths', { id, paths: files.map((f) => '/' + f.name) });
      },
    };
    window.drop = (names, internal = false) => {
      const dt = new DataTransfer();
      for (const name of names) {
        const file = new File([new Uint8Array([1, 4, 9])], name, { type: 'image/png' });
        dt.items.add(file);
      }
      if (!names.length) dt.setData('text/uri-list', 'https://example.invalid/only.jpg');
      const target = document.querySelector('#test-input') ?? document.body;
      const fire = (type) =>
        target.dispatchEvent(new DragEvent(type, { bubbles: true, cancelable: true, dataTransfer: dt }));
      if (internal) fire('dragstart');
      fire('dragenter');
      fire('dragover');
      const prevented = !fire('drop');
      if (internal) fire('dragend');
      return prevented;
    };
    const original = File.prototype.arrayBuffer;
    File.prototype.arrayBuffer = function () {
      if (this.name !== 'web.png') window.rawReads++;
      return original.call(this);
    };
    await import('/src/main.tsx');
    window.editor = (await import('/src/store/useEditorStore.ts')).useEditorStore;
    window.lib = (await import('/src/store/useLibraryStore.ts')).useLibraryStore;
    window.ui = (await import('/src/store/useUIStore.ts')).useUIStore;
    window.settings = (await import('/src/store/useSettingsStore.ts')).useSettingsStore;
    window.count = (cmd) => window.calls.filter((c) => c.cmd === cmd).length;
  });
  const count = (cmd) => page.evaluate((cmd) => window.count(cmd), cmd);
  const select = (path) =>
    page.waitForFunction(
      (p) => window.editor.getState().selectedImage?.path === p && window.editor.getState().selectedImage.isReady,
      path,
    );
  const paths = () => page.evaluate(() => window.lib.getState().imageList.map((i) => i.path));
  const paste = async (result, key = 'Control+v') => {
    await page.evaluate((value) => {
      window.clip = typeof value === 'string' ? { kind: value } : value;
    }, result);
    await page.keyboard.press(key);
  };
  await page.waitForFunction(() => window.count('register_drop_paths') && window.count('history_load'));
  await page.evaluate(() => {
    const input = document.createElement('input');
    input.id = 'test-input';
    document.body.appendChild(input);
    input.focus();
  });
  await paste('marker');
  assert.equal(await count('read_system_clipboard'), 0);
  await page.evaluate(() => {
    const dt = new DataTransfer();
    dt.items.add(new File(['a'], 'file.jpg'));
    window.dispatchEvent(new DragEvent('dragenter', { dataTransfer: dt }));
  });
  await page.getByText('Release to open images', { exact: true }).waitFor();
  assert(await page.evaluate(() => window.drop(['a.jpg', 'folder', 'b.NEF', 'bad.txt'])));
  await select('/b.NEF');
  await page.getByText('Release to open images', { exact: true }).waitFor({ state: 'hidden' });
  assert.deepEqual(await paths(), ['/a.jpg', '/b.NEF']);
  await page.evaluate(() => {
    document.getElementById('test-input').remove();
    window.drop(['internal.jpg'], true);
    window.drop([]);
    window.drop(['bridge-error']);
    window.drop(['folder']);
  });
  await page.waitForFunction(() => window.count('intake_paths') === 2);
  await page.evaluate(() => window.drop(['web.png']));
  await select('/web/from-drop.png');
  assert.deepEqual(await page.evaluate(() => window.bytes), [[1, 4, 9]]);
  assert.equal(await page.evaluate(() => window.rawReads), 0);
  await paste({ kind: 'image', path: '/web/from-drop.png' });
  await page.waitForFunction(() => window.count('intake_paths') === 4);
  assert.deepEqual(await paths(), ['/a.jpg', '/b.NEF', '/web/from-drop.png']);
  await paste({ kind: 'files', paths: ['/c.jpg', '/a.jpg'] });
  await select('/a.jpg');
  assert.deepEqual(await paths(), ['/a.jpg', '/b.NEF', '/web/from-drop.png', '/c.jpg']);
  await page.evaluate(() => window.editor.setState((s) => ({ adjustments: { ...s.adjustments, exposure: 1 } })));
  await page.keyboard.press('Control+c');
  await page.waitForFunction(() => !!window.finishCopy);
  const reads = await count('read_system_clipboard');
  await page.keyboard.press('Control+v');
  assert.equal(await count('read_system_clipboard'), reads);
  await page.evaluate(() => window.finishCopy());
  await page.waitForFunction(() => window.count('apply_adjustments_to_paths') === 1);
  for (const kind of ['busy', 'failed', 'throw', 'unknown']) await paste(kind);
  assert.equal(await count('apply_adjustments_to_paths'), 1);
  await paste('none');
  await page.waitForFunction(() => window.count('apply_adjustments_to_paths') === 2);
  await paste('defer');
  await page.waitForFunction(() => !!window.finishRead);
  const inFlight = await count('read_system_clipboard');
  await page.keyboard.press('Control+v');
  assert.equal(await count('read_system_clipboard'), inFlight);
  await page.evaluate(() => window.ui.getState().imageSelectHandler('/c.jpg'));
  await select('/c.jpg');
  await page.evaluate(() => window.finishRead({ kind: 'marker' }));
  await paste({ kind: 'image', path: '/web/screenshot.png' });
  await select('/web/screenshot.png');
  assert.equal(await count('apply_adjustments_to_paths'), 2);
  await page.evaluate(() => window.settings.setState({ osPlatform: 'macos' }));
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  await page.evaluate(() => window.emit('tauri://drag-drop', { paths: ['/mac.jpg'], position: { x: 1, y: 1 } }));
  await select('/mac.jpg');
  await paste({ kind: 'files', paths: ['/finder.jpg'] }, 'Meta+v');
  await select('/finder.jpg');
  await page.evaluate(() =>
    window.settings.setState((s) => ({
      appSettings: { ...s.appSettings, keybinds: { paste_adjustments: ['ctrl', 'alt', 'KeyV'] } },
    })),
  );
  await page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const oldCount = await count('read_system_clipboard');
  await paste('none');
  assert.equal(await count('read_system_clipboard'), oldCount);
  await paste({ kind: 'image', path: '/new.jpg' }, 'Meta+Alt+v');
  await select('/new.jpg');
  const beforeButton = await count('read_system_clipboard');
  await page.locator('button[data-tooltip="Paste Settings"]:visible').first().click();
  await page.waitForFunction(() => window.count('apply_adjustments_to_paths') === 3);
  assert.equal(await count('read_system_clipboard'), beforeButton);
  await page.keyboard.press('Escape');
  await page.evaluate(() => {
    window.lib.getState().setLibrary({ rootPaths: ['/mock'] });
    window.ui.getState().setUI({ isSettingsOpen: true });
  });
  await page.getByText('Processing', { exact: true }).first().click();
  await page.getByRole('button', { name: 'Open web images folder' }).click();
  assert.equal(await count('open_imported_folder'), 1);
  assert.deepEqual(errors, []);
  console.log(
    'Desktop intake: native/HTML drops, binary IPC, clipboard routing, guarded paste and custom shortcuts passed',
  );
} finally {
  await browser.close();
  await vite.close();
}
