// Run from the repository root with Playwright and its Chromium browser installed.
import assert from 'node:assert/strict';
import { createServer } from 'vite';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE ?? 'playwright');
const vite = await createServer({ server: { host: '127.0.0.1', port: 0, strictPort: false, hmr: false } });
await vite.listen();
const browser = await chromium.launch({ headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 1380, height: 800 } });
  page.setDefaultTimeout(6000);
  const errors = [];
  page.on('pageerror', (e) => {
    errors.push(String(e));
    console.error(e.stack);
  });
  const root = vite.resolvedUrls.local[0];
  await page.route('**/*', (route) => {
    const url = route.request().url();
    if (url === root) return route.fulfill({ contentType: 'text/html', body: '<div id="root"></div>' });
    if (url.startsWith(root)) return route.continue();
    return route.abort();
  });
  await page.goto(root);
  await page.evaluate(async () => {
    window.__vite_plugin_react_preamble_installed__ = true;
    const { mockWindows, mockIPC, mockConvertFileSrc } = await import('/node_modules/@tauri-apps/api/mocks.js');
    mockWindows('main');
    mockConvertFileSrc('linux');
    window.__TAURI_OS_PLUGIN_INTERNALS__ = { platform: 'linux' };
    window.calls = [];
    const entry = (path) => ({
      path,
      image: { path, is_edited: true, is_virtual_copy: path.includes('?vc='), rating: 2, tags: [], group_id: 'pair' },
      kind: path === '/a.jpg' ? 'imported' : 'local',
      thumbnailPath: `/thumbs/${path.slice(1)}.small.jpg`,
      previewPath: `/thumbs/${path.slice(1)}.medium.jpg`,
    });
    let items = ['/z.jpg', '/a.jpg', '/b.jpg'].map(entry);
    let lastActivePath = '/a.jpg';
    let collageCount = 0;
    let hasCopy = false;
    mockIPC(
      (cmd, args) => {
        window.calls.push({ cmd, args });
        switch (cmd) {
          case 'load_settings':
            return {
              language: 'en',
              useWgpuRenderer: false,
              rootFolders: ['/old'],
              grouping: 'raw',
              filterCriteria: { rating: 5 },
            };
          case 'history_load':
            return { items, lastActivePath };
          case 'create_virtual_copy': {
            const path = args.sourceVirtualPath + '?vc=abcdef';
            hasCopy = true;
            items.push(entry(path));
            return path;
          }
          case 'generate_preview_for_path': {
            const preview = document.createElement('canvas');
            preview.width = 160;
            preview.height = 90;
            return Uint8Array.from(atob(preview.toDataURL('image/jpeg').split(',')[1]), (c) => c.charCodeAt(0));
          }
          case 'save_collage': {
            const path = `/history/imported/result-${++collageCount}.jpg`;
            items.push({ ...entry(path), kind: 'imported' });
            return path;
          }
          case 'history_add': {
            const path = args.paths[0];
            if (!items.some((i) => i.path === path)) items = [...items, entry(path)];
            if (path === '/z.jpg' && hasCopy && !items.some((i) => i.image.is_virtual_copy))
              items.push(entry(path + '?vc=abcdef'));
            return items.filter((i) => i.path === path || i.path.startsWith(path + '?vc='));
          }
          case 'history_set_active':
            lastActivePath = args.path;
            break;
          case 'history_remove':
            items = items.filter((i) => !args.paths.includes(i.path));
            break;
          case 'load_image':
            return { width: 600, height: 400, exif: {} };
          case 'load_metadata':
            return {};
          case 'get_ai_jobs_status':
            return { pending: [], running: [], failed: [], completed: [] };
          case 'get_supported_file_types':
            return ['jpg'];
          case 'list_luts':
          case 'generate_lut_previews':
          case 'get_pending_ai_paths':
          case 'get_albums':
          case 'load_presets':
            return [];
        }
      },
      { shouldMockEvents: true },
    );
    await import('/src/main.tsx');
    const { useLibraryStore } = await import('/src/store/useLibraryStore.ts');
    const { useUIStore } = await import('/src/store/useUIStore.ts');
    const { useEditorStore } = await import('/src/store/useEditorStore.ts');
    const { useProcessStore } = await import('/src/store/useProcessStore.ts');
    const { useSettingsStore } = await import('/src/store/useSettingsStore.ts');
    window.settings = useSettingsStore;
    window.emit = (await import('/node_modules/@tauri-apps/api/event.js')).emit;
    window.entry = entry;
    window.lib = useLibraryStore;
    window.ui = useUIStore;
    window.editor = useEditorStore;
    window.processStore = useProcessStore;
  });
  await page.waitForFunction(() => window.editor.getState().selectedImage?.isReady);
  const current = page.locator('[aria-current="true"][data-tooltip]');
  await current.waitFor();
  await page.waitForTimeout(400); // Exceed the thumbnail queue's maxWait.
  const snapshot = () =>
    page.evaluate(() => ({
      paths: window.lib.getState().imageList.map((image) => image.path),
      selected: window.editor.getState().selectedImage?.path,
      preview: window.processStore.getState().mediumThumbnails['/a.jpg'],
      requests: window.calls.filter(({ cmd }) => /history|^delete|thumbnail_queue|list_images/.test(cmd)),
    }));
  const restored = await snapshot();
  assert.deepEqual(restored.paths, ['/z.jpg', '/a.jpg', '/b.jpg']);
  assert.equal(restored.selected, '/a.jpg');
  assert.match(restored.preview, /medium/);
  assert(!restored.requests.some(({ cmd }) => /thumbnail_queue|list_images/.test(cmd)));
  assert.equal(restored.requests.filter(({ cmd }) => cmd === 'history_revalidate').length, 1);
  await page.evaluate(() => window.emit('history-item-updated', { ...window.entry('/a.jpg'), editHash: 'updated' }));
  assert.match((await snapshot()).preview, /v=updated/);
  const option = (label) => page.getByText(label, { exact: true });
  await current.getByText('Web image').waitFor();
  await current.click({ button: 'right' });
  await option('Remove from filmstrip').waitFor();
  assert.equal(await option('Rename Image').count(), 0);
  await page.keyboard.press('Escape');
  await option('Remove from filmstrip').waitFor({ state: 'hidden' });
  await page.keyboard.press('Delete');
  await page.waitForFunction(() => window.editor.getState().selectedImage?.path === '/z.jpg');
  const afterDelete = await snapshot();
  assert.deepEqual(afterDelete.paths, ['/z.jpg', '/b.jpg']);
  await current.click({ button: 'right' });
  await option('Rename Image').waitFor();
  await option('Virtual Copy').click();
  await option('Remove from filmstrip').waitFor({ state: 'hidden' });
  await page.waitForFunction(() => window.editor.getState().selectedImage?.path === '/z.jpg?vc=abcdef');
  assert.deepEqual((await snapshot()).paths, ['/z.jpg', '/b.jpg', '/z.jpg?vc=abcdef']);
  await current.click({ button: 'right' });
  await option('Remove from filmstrip').click();
  await page.waitForFunction(() => window.editor.getState().selectedImage?.path === '/b.jpg');
  await option('Remove from filmstrip').waitFor({ state: 'hidden' });
  await page.evaluate(() => window.processStore.getState().setProcess({ initialFileToOpen: '/z.jpg' }));
  await page.waitForFunction(() => window.lib.getState().imageList.length === 3);
  assert.deepEqual((await snapshot()).paths, ['/z.jpg', '/b.jpg', '/z.jpg?vc=abcdef']);
  for (const [index, label] of ['Frame Editor', 'Create Collage'].entries()) {
    if (index)
      await page.evaluate(() =>
        window.lib.getState().setLibrary({ multiSelectedPaths: ['/b.jpg', '/history/imported/result-1.jpg'] }),
      );
    await current.click({ button: 'right' });
    await option('Productivity').hover();
    await option(label).click();
    await page.getByRole('button', { name: 'Save Collage', exact: true }).click();
    await page.getByRole('button', { name: 'Done', exact: true }).click();
    const result = await snapshot();
    assert.equal(result.paths.at(-1), `/history/imported/result-${index + 1}.jpg`);
    assert.equal(result.selected, result.paths.at(-1));
    await page.getByRole('button', { name: 'Done', exact: true }).waitFor({ state: 'hidden' });
  }
  await page.evaluate(() => {
    window.processStore.getState().setProcess({ initialFileToOpen: '/new.jpg' });
  });
  await page.waitForFunction(() => window.editor.getState().selectedImage?.path === '/new.jpg');
  await page.evaluate(async () => {
    const open = window.ui.getState().imageSelectHandler;
    await Promise.all([open('/z.jpg'), open('/b.jpg'), open('/new.jpg')]);
    await window.emit('history-item-updated', window.entry('/a.jpg'));
  });
  assert.equal((await snapshot()).selected, '/new.jpg');
  assert(!(await snapshot()).paths.includes('/a.jpg'));
  await page.evaluate(() => {
    window.settings.setState({ osPlatform: 'macos' });
    window.lib.getState().setLibrary({
      multiSelectedPaths: window.lib
        .getState()
        .imageList.slice(1)
        .map(({ path }) => path),
    });
  });
  await page.keyboard.press('Meta+Backspace');
  await page.waitForFunction(() => window.editor.getState().selectedImage?.path === '/z.jpg');
  assert.deepEqual((await snapshot()).paths, ['/z.jpg']);
  await page.keyboard.press('Delete');
  await page.waitForFunction(() => !window.editor.getState().selectedImage);
  assert(!(await snapshot()).requests.some(({ cmd }) => cmd.startsWith('delete')));
  assert.deepEqual(errors, []);
  console.log('Filmstrip restore, thumbnail updates, menus, copies, frame, collage, repeated opens and removal passed');
} finally {
  await browser.close();
  await vite.close();
}
