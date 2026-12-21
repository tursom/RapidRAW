// Real renderer, mocked Tauri commands. No native platform acceptance implied.
import assert from 'node:assert/strict';
import { createServer } from 'vite';

const { chromium } = await import(process.env.PLAYWRIGHT_MODULE ?? 'playwright');
const vite = await createServer({ server: { host: '127.0.0.1', port: 0, hmr: false } });
await vite.listen();
const root = vite.resolvedUrls.local[0];
const browser = await chromium.launch({ headless: true });
const errors = [];
const upstream = [];
async function start(scenario) {
  const page = await browser.newPage({ viewport: { width: 1360, height: 810 } });
  page.setDefaultTimeout(8000);
  page.on('pageerror', (error) => {
    errors.push(error.message);
    console.error(error.stack);
  });
  await page.route('**/*', (route) => {
    const url = route.request().url();
    if (url === root) return route.fulfill({ contentType: 'text/html', body: '<div id="root"></div>' });
    if (url.startsWith('http://asset.localhost/'))
      return route.fulfill({
        contentType: 'image/png',
        headers: { 'Access-Control-Allow-Origin': '*' },
        body: Buffer.from(
          'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=',
          'base64',
        ),
      });
    if (url.includes('releases/latest')) upstream.push(url);
    return url.startsWith(root) ? route.continue() : route.abort();
  });
  await page.goto(root);
  await page.evaluate(async (scenario) => {
    window.__vite_plugin_react_preamble_installed__ = true;
    const { mockWindows, mockIPC, mockConvertFileSrc } = await import('/node_modules/@tauri-apps/api/mocks.js');
    mockWindows('main');
    mockConvertFileSrc('windows');
    window.__TAURI_OS_PLUGIN_INTERNALS__ = { platform: ['android', 'macos'].includes(scenario) ? scenario : 'windows' };
    window.calls = [];
    window.picked = null;
    let firstRun = scenario === 'fresh';
    const item = (path) => ({
      path,
      kind: 'local',
      image: { path, rating: 0, tags: [] },
      previewPath: `/preview${path}`,
    });
    let items = firstRun || scenario === 'macos' ? [] : ['/last.jpg', '/other.jpg'].map(item);
    mockIPC(
      (cmd, args) => {
        window.calls.push(cmd);
        switch (cmd) {
          case 'load_settings':
            return {
              language: scenario === 'macos' ? 'zh-CN' : 'en',
              useWgpuRenderer: false,
              rootFolders: ['/old'],
              pinnedFolders: ['/pinned'],
              lastFolderState: { currentFolderPath: '/old' },
              keybinds: { toggle_folder_tree: ['ctrl', 'KeyG'] },
              workspace: {
                panelLayout: { leftTop: ['tethering', 'folderTree'] },
                activePanels: { leftTop: 'folderTree' },
              },
              immich: { serverUrl: 'https://example.invalid' },
              editInApps: [{ name: 'Legacy app', path: '/old' }],
            };
          case 'plugin:app|version':
            return '11.42.0';
          case 'plugin:dialog|open':
            return window.picked;
          case 'frontend_ready':
            return scenario === 'launch' ? { openWithFile: '/launch.jpg' } : {};
          case 'storage_location_info':
            return {
              currentPath: 'C:/App',
              bytes: 42,
              custom: false,
              busy: false,
              ...(firstRun && { firstRunTarget: 'D:/RapidRAW Data', firstRunParent: 'D:/' }),
            };
          case 'storage_location_stay_default':
            firstRun = false;
            break;
          case 'history_load':
            return structuredClone({ items, lastActivePath: '/last.jpg' });
          case 'history_add': {
            const added = args.paths.map(item);
            items.push(...added);
            return added;
          }
          case 'intake_paths':
            items.push(...args.paths.map(item));
            return { lastPath: args.paths.at(-1), folders: 0, unsupported: 0 };
          case 'history_remove':
            items = items.filter(({ path }) => !args.paths.includes(path));
            break;
          case 'get_supported_file_types':
            return { nonRaw: ['jpg'], raw: ['nef'] };
          case 'load_metadata':
            return {};
          case 'load_image': {
            const image = { width: 600, height: 400, exif: {} };
            if (args.path === '/bad.jpg') throw new Error('Test decode failure');
            if (args.path === '/last.jpg')
              return new Promise((resolve) => {
                window.release = () => resolve(image);
              });
            return image;
          }
          case 'get_ai_jobs_status':
            return { current: null, queued: 1, paused: true, completed: 0, failed: [] };
          case 'list_luts':
          case 'generate_lut_previews':
          case 'get_pending_ai_paths':
          case 'get_albums':
          case 'get_pinned_folder_trees':
          case 'fetch_community_presets':
          case 'get_lensfun_makers':
          case 'load_presets':
            return [];
        }
      },
      { shouldMockEvents: true },
    );
    await import('/src/main.tsx');
    window.ui = (await import('/src/store/useUIStore.ts')).useUIStore;
    window.editor = (await import('/src/store/useEditorStore.ts')).useEditorStore;
    window.lib = (await import('/src/store/useLibraryStore.ts')).useLibraryStore;
    window.settings = (await import('/src/store/useSettingsStore.ts')).useSettingsStore;
  }, scenario);
  await page.waitForFunction(
    (cmd) => window.calls.includes(cmd),
    scenario === 'android' ? 'frontend_ready' : 'history_load',
  );
  return page;
}
const settings = (page) => page.locator('[data-workspace-actions] [aria-label="Settings"]');
const text = (page, value) => page.getByText(value, { exact: true });
async function verify(page) {
  const result = await page.evaluate(() => ({
    history: window.lib.getState().isHistoryMode,
    view: window.ui.getState().activeView,
    legacy: window.calls.filter((c) =>
      /get_pinned_folder_trees|list_images|immich|is_tethering_supported|^delete/.test(c),
    ),
    forbidden: document.querySelectorAll(
      '[data-bench-id="back-to-library"],[data-tooltip="Quick Filter"],[data-panel="folderTree"],[data-panel="tethering"]',
    ).length,
    ready: window.calls.filter((c) => c === 'frontend_ready').length,
  }));
  assert.deepEqual(result, { history: true, view: 'editor', legacy: [], forbidden: 0, ready: 1 });
  assert.equal(await settings(page).count(), 1);
  assert.deepEqual(upstream, []);
  assert.deepEqual(errors, []);
}
async function jobs(page) {
  await page.locator('[data-workspace-actions] [aria-haspopup]').click();
  await page.locator('[data-tooltip="Resume AI processing"]').click();
  assert(await page.evaluate(() => window.calls.includes('resume_ai_jobs')));
  await page.keyboard.press('Escape');
  await page.locator('[role="menu"]').waitFor({ state: 'hidden' });
}
async function community(page) {
  await page.locator('[data-tooltip="Explore Community Presets"]').click();
  await text(page, 'Community Presets').waitFor();
  await page.locator('header').filter({ hasText: 'Community Presets' }).locator('button').first().click();
  await page.waitForFunction(() => window.ui.getState().activeView === 'editor');
}
try {
  const fresh = await start('fresh');
  const dialog = fresh.getByRole('dialog', { name: 'Choose where to store data' });
  await dialog.waitFor();
  await fresh.keyboard.press('Escape');
  assert(await dialog.isVisible());
  await dialog.getByText('Stay on system drive').click();
  const open = fresh.getByRole('button', { name: 'Open images', exact: true });
  await open.waitFor();
  await text(fresh, 'Images you open will appear here').waitFor();
  await text(fresh, 'Or press Ctrl+V to paste an image').waitFor();
  await text(fresh, 'No presets saved yet. Edit an image and click + to save one, or import a preset file.').waitFor();
  for (const [language, label] of [
    ['de', 'Einstellungen'],
    ['en', 'Settings'],
  ]) {
    await fresh.evaluate(
      (language) => window.settings.setState(({ appSettings }) => ({ appSettings: { ...appSettings, language } })),
      language,
    );
    await fresh.locator(`[data-workspace-actions] [aria-label="${label}"]`).waitFor();
    await text(fresh, 'Drop images here to get started').waitFor();
  }
  if (process.env.EDITOR_SCREENSHOTS) await fresh.screenshot({ path: `${process.env.EDITOR_SCREENSHOTS}/empty.png` });
  for (const label of ['Info', 'Export', 'Crop', 'Masks', 'Save as new preset']) {
    assert(await fresh.locator(`button[data-tooltip="${label}"]`).first().isDisabled(), label);
  }
  await fresh.keyboard.press('Control+g');
  await fresh.keyboard.press('Escape');
  await verify(fresh);
  await jobs(fresh);
  await community(fresh);
  await fresh.evaluate(() =>
    window.settings.setState(({ appSettings }) => ({
      appSettings: { ...appSettings, decorations: true, keybinds: { paste_adjustments: ['ctrl', 'alt', 'KeyV'] } },
    })),
  );
  await text(fresh, 'Or press Ctrl+Alt+V to paste an image').waitFor();
  await jobs(fresh);
  await settings(fresh).click();
  await text(fresh, 'Version 11.42.0').waitFor();
  for (const section of ['General', 'Processing', 'Controls']) {
    await text(fresh, section).first().click();
    if (section === 'Processing') await text(fresh, 'Data storage location').first().waitFor();
    if (section === 'Controls') await text(fresh, 'Open settings').waitFor();
    assert.doesNotMatch(
      await fresh.locator('body').innerText(),
      /Immich|Tethering|Toggle Folder Tree|AI Tagging|Edit in other|Toggle EXIF overlay|Legacy app/i,
    );
  }
  await fresh.keyboard.press('Escape');
  await fresh.keyboard.press('Control+,');
  await text(fresh, 'Version 11.42.0').waitFor();
  await fresh.keyboard.press('Escape');
  await open.click();
  assert(await open.isVisible());
  await fresh.evaluate(() => {
    window.picked = ['/bad.jpg'];
  });
  await open.click();
  await fresh.waitForFunction(() => window.calls.includes('load_image') && !window.editor.getState().selectedImage);
  assert.deepEqual(await fresh.evaluate(() => window.lib.getState().multiSelectedPaths), []);
  await verify(fresh);
  await fresh.evaluate(() => {
    window.picked = ['/a.jpg', '/b.nef'];
  });
  await open.click();
  await fresh.waitForFunction(() => window.editor.getState().selectedImage?.path === '/b.nef');
  await fresh.keyboard.press('Escape');
  await verify(fresh);
  await fresh.close();

  const restored = await start('restore');
  await restored.waitForFunction(() => !!window.release);
  await restored.locator('svg image[href*="preview%2Flast.jpg"]').first().waitFor();
  await restored.evaluate(() => window.release());
  await restored.waitForFunction(() => window.editor.getState().selectedImage?.isReady);
  await community(restored);
  await restored.keyboard.press('Escape');
  assert.equal(await restored.evaluate(() => window.editor.getState().selectedImage?.path), '/last.jpg');
  for (const target of [
    restored.locator('svg image[href*="preview%2Flast.jpg"]').first(),
    restored.locator('[aria-current="true"][data-tooltip]'),
  ]) {
    const bounds = await target.boundingBox();
    assert(bounds);
    await restored.mouse.click(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2, { button: 'right' });
    await text(restored, 'Productivity').hover();
    await text(restored, 'Frame Editor').waitFor();
    const menu = await restored.locator('[role="menu"]').allInnerTexts();
    assert.doesNotMatch(
      menu.join('\n'),
      /cull|tagging|album|immich|merge|physical copy|legacy app|delete (file|image)|copy image$/im,
    );
    await restored.keyboard.press('Escape');
    await restored.locator('[role="menu"]').first().waitFor({ state: 'hidden' });
  }
  await restored.locator('[data-tooltip="Info"]').click();
  await text(restored, 'Rating & Labels').click();
  assert.equal(await restored.getByPlaceholder('Add tag...').count(), 0);
  await restored.keyboard.press('Escape');
  await restored.locator('[data-tooltip="Export"]').click();
  await restored.getByRole('dialog').waitFor();
  await restored.keyboard.press('Escape');
  await restored.getByRole('dialog').waitFor({ state: 'hidden' });
  await restored.evaluate(() => {
    const ui = window.ui.getState();
    ui.setPanel('tethering');
    ui.setPanel('folderTree');
    ui.setUI({ activeView: 'library' });
  });
  await verify(restored);
  for (const mode of ['decorations', 'windowFullscreen', 'canvasFullscreen']) {
    await restored.evaluate((mode) => {
      window.settings.setState(({ appSettings }) => ({
        appSettings: { ...appSettings, decorations: mode === 'decorations' },
      }));
      window.ui
        .getState()
        .setUI({ isWindowFullScreen: mode === 'windowFullscreen', isFullScreen: mode === 'canvasFullscreen' });
    }, mode);
    await settings(restored).click();
    await text(restored, 'Version 11.42.0').waitFor();
    await restored.keyboard.press('Escape');
    await jobs(restored);
    await verify(restored);
  }
  await restored.keyboard.press('Escape');
  await restored.evaluate(() =>
    window.settings.setState(({ appSettings }) => ({ appSettings: { ...appSettings, decorations: true } })),
  );
  await restored.setViewportSize({ width: 800, height: 600 });
  await settings(restored).click();
  await text(restored, 'Version 11.42.0').waitFor();
  await restored.keyboard.press('Escape');
  await jobs(restored);
  if (process.env.EDITOR_SCREENSHOTS)
    await restored.screenshot({ path: `${process.env.EDITOR_SCREENSHOTS}/small.png` });
  await restored.setViewportSize({ width: 480, height: 830 });
  await restored.waitForFunction(() => !window.ui.getState().isFullLayout);
  await settings(restored).click();
  await text(restored, 'Version 11.42.0').waitFor();
  await restored.keyboard.press('Escape');
  await restored.getByRole('button', { name: 'Presets', exact: true }).click();
  await restored.locator('[data-tooltip="Explore Community Presets"]').click();
  await text(restored, 'Community Presets').waitFor();
  await restored.keyboard.press('Escape');
  await verify(restored);
  await restored.close();

  const launch = await start('launch');
  await launch.waitForFunction(() => window.editor.getState().selectedImage?.path === '/launch.jpg');
  assert.equal(await launch.evaluate(() => window.calls.filter((c) => c === 'load_image').length), 1);
  await verify(launch);
  await launch.close();
  const mac = await start('macos');
  await text(mac, '打开图片').waitFor();
  await text(mac, '也可以直接按 ⌘+V 粘贴图片').waitFor();
  await mac.keyboard.press('Meta+,');
  await mac.waitForFunction(() => window.ui.getState().isSettingsOpen);
  await mac.keyboard.press('Escape');
  assert.equal(await mac.getByRole('dialog').count(), 0);
  assert.deepEqual(upstream, []);
  await mac.close();
  const android = await start('android');
  await text(android, 'Continue Session').waitFor();
  assert.equal(await android.locator('[data-workspace-actions]').count(), 0);
  assert(
    await android.evaluate(
      () => !window.calls.includes('history_load') && window.ui.getState().activeView === 'library',
    ),
  );
  assert.deepEqual(errors, []);
  console.log(
    'Editor-only startup, preview, launch priority, empty, settings, storage prompt, jobs, community, Escape and fullscreen passed',
  );
} finally {
  await browser.close();
  await vite.close();
}
