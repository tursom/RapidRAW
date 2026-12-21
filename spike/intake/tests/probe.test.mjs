import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import test from 'node:test';
import vm from 'node:vm';
import { webcrypto } from 'node:crypto';
import * as dropResolution from '../web/drop-resolution.mjs';

// vm.Script is not an ES module. Inject the actual drop helpers into the test realm.
const source = (await readFile(new URL('../web/probe.js', import.meta.url), 'utf8'))
  .replace(/import \{[^}]+\} from '\.\/drop-resolution\.mjs';/, '');

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

class Element {
  value = '';
  checked = false;
  disabled = false;
  hidden = true;
  textContent = '';
  listeners = new Map();
  classes = new Set();
  classList = {
    add: (name) => this.classes.add(name),
    remove: (name) => this.classes.delete(name),
    toggle: (name, on) => on ? this.classes.add(name) : this.classes.delete(name),
  };

  addEventListener(type, listener) {
    const listeners = this.listeners.get(type) ?? [];
    listeners.push(listener);
    this.listeners.set(type, listeners);
  }

  fire(type, data = {}) {
    const event = { isTrusted: false, preventDefault() { this.defaultPrevented = true; }, ...data };
    const results = (this.listeners.get(type) ?? []).map((listener) => listener(event));
    return Promise.all(results);
  }
}

async function harness({ native = false, invoke, postMessage } = {}) {
  const elements = Object.fromEntries([
    'versions', 'source', 'case', 'log', 'preview', 'drop', 'clipboard', 'clipboard-mode',
    'additional', 'export', 'export-status', 'clear', 'observation', 'environment',
    'mac-capture', 'mac-capture-status', 'original-image', 'original-image-status',
  ].map((id) => [id, new Element()]));
  elements.clipboard.disabled = true;
  elements['clipboard-mode'].value = 'compare';
  const document = new Element();
  const downloads = [];
  const blobs = new Map();
  const revoked = [];
  const images = [];
  const saves = [];
  const calls = [];
  const messages = [];
  let nativeDrop;
  let additionalPaths;
  const window = {
    chrome: { webview: { postMessageWithAdditionalObjects(message, files) {
      messages.push({ message: JSON.parse(message), files });
      postMessage?.(message, files);
    } } },
  };
  if (native) {
    window.__TAURI__ = {
      core: { invoke(command, args) {
        calls.push({ command, args });
        if (command === 'environment') return Promise.resolve({ os: 'windows' });
        if (command === 'save_report') saves.push(args.report);
        return Promise.resolve().then(() => invoke?.(command, args));
      } },
      webview: { getCurrentWebview: () => ({ onDragDropEvent(callback) { nativeDrop = callback; } }) },
      event: { listen(name, callback) {
        assert.equal(name, 'spike-additional-paths');
        additionalPaths = callback;
      } },
    };
  }
  document.getElementById = (id) => {
    assert.ok(elements[id], `unexpected element ${id}`);
    return elements[id];
  };
  document.createElement = (tag) => {
    assert.equal(tag, 'a');
    return { click() { downloads.push(blobs.get(this.href)); } };
  };
  const context = vm.createContext({
    ...dropResolution, crypto: webcrypto,
    document, window, navigator: { userAgent: 'test VM' },
    location: { href: 'http://tauri.localhost/', origin: 'http://tauri.localhost' },
    performance: { now: () => 100 }, Blob,
    URL: {
      createObjectURL(blob) {
        const url = `blob:mock-${blobs.size}`;
        blobs.set(url, blob);
        return url;
      },
      revokeObjectURL: (url) => revoked.push(url),
    },
    Image: class { constructor() { images.push(this); } },
    // Downloads need no real timer. Pending image decodes intentionally never settle themselves.
    setTimeout: () => 1,
  });
  vm.runInContext(source, context, { filename: 'web/probe.js' });
  await new Promise(setImmediate);
  return {
    elements, document, images, downloads, saves, calls, messages, revoked,
    records: () => JSON.parse(vm.runInContext('JSON.stringify(records)', context)),
    nativeDrop: (payload) => nativeDrop({ payload }),
    additionalPaths: (payload) => additionalPaths({ payload }),
    async export() {
      await elements.export.fire('click');
      return native ? JSON.parse(JSON.stringify(saves.at(-1))) : JSON.parse(await downloads.at(-1).text());
    },
  };
}

function transfer(files = []) {
  return { files, items: files.map((file) => ({ kind: 'file', type: file.type })),
    types: files.length ? ['Files'] : ['text/plain'], getData: () => '' };
}

const photo = { name: 'photo.png', type: 'image/png', size: 42, webkitRelativePath: '' };
const last = (h, type) => h.records().filter((entry) => entry.type === type).at(-1);
const plain = (value) => JSON.parse(JSON.stringify(value));

test('HTML records preserve supplied isTrusted and dragstart-to-dragend state; native is explicit', async () => {
  const h = await harness({ native: true });
  await h.document.fire('dragstart');
  assert.deepEqual(last(h, 'html-dragstart').data, { eventSource: 'html', isTrusted: false, internalDrag: true });
  await h.elements.drop.fire('dragenter', { isTrusted: true, dataTransfer: transfer([photo]) });
  assert.equal(last(h, 'html-enter').data.internalDrag, true);
  await h.elements.drop.fire('dragleave', { isTrusted: true });
  assert.equal(last(h, 'html-leave').data.internalDrag, true);
  await h.document.fire('drop', { isTrusted: true, dataTransfer: transfer([photo]) });
  const inside = last(h, 'html-drop').data;
  assert.equal(inside.isTrusted, true);
  assert.equal(inside.internalDrag, true);
  assert.equal(inside.files[0].name, photo.name);
  assert.equal(last(h, 'internal-drop-ignored').data.internalDrag, true);
  assert.equal(h.images.length, 0, 'internal drop is recorded without reading its bytes');
  await h.document.fire('dragend', { isTrusted: true });
  assert.deepEqual(last(h, 'html-dragend').data, { eventSource: 'html', isTrusted: true, internalDrag: false });
  await h.document.fire('drop', { dataTransfer: transfer() });
  assert.equal(last(h, 'html-drop').data.internalDrag, false);
  assert.equal(last(h, 'html-drop').data.isTrusted, false);
  await h.elements.drop.fire('paste', { isTrusted: true, clipboardData: transfer() });
  assert.equal(last(h, 'html-paste').data.isTrusted, true);
  assert.equal(last(h, 'html-paste').data.internalDrag, false);
  h.nativeDrop({ type: 'drop', paths: ['C:\\photo.png'] });
  const native = last(h, 'native-drop').data;
  assert.equal(native.eventSource, 'native');
  assert.equal(Object.hasOwn(native, 'isTrusted'), false);
  assert.equal(Object.hasOwn(native, 'internalDrag'), false);
});

test('clipboard prevents overlapping reads and recovers after busy, rejection, and success', async () => {
  let operation = deferred();
  const h = await harness({ native: true, invoke(command) {
    if (command === 'read_system_clipboard') return operation.promise;
  } });
  assert.equal(h.elements.clipboard.disabled, false);
  h.elements.source.value = 'original';
  const reading = h.elements.clipboard.fire('click');
  await h.elements.clipboard.fire('click');
  assert.equal(h.calls.filter((call) => call.command === 'read_system_clipboard').length, 1);
  assert.equal(h.elements.clipboard.disabled, true);
  const snapshot = await h.export();
  assert.equal(snapshot.snapshot.pendingCount, 1);
  assert.equal(snapshot.snapshot.pending[0].type, 'system-clipboard');
  h.elements.source.value = 'changed';
  operation.resolve({ status: 'busy' });
  await reading;
  assert.equal(last(h, 'system-clipboard').data.status, 'busy');
  assert.equal(last(h, 'system-clipboard').source, 'original');
  assert.equal(h.elements.clipboard.disabled, false);
  assert.equal((await h.export()).snapshot.complete, true);

  operation = deferred();
  const failing = h.elements.clipboard.fire('click');
  operation.reject('clipboard unavailable');
  await failing;
  assert.match(last(h, 'clipboard-error').data.error, /clipboard unavailable/);
  assert.equal(h.elements.clipboard.disabled, false);
  assert.equal((await h.export()).snapshot.pendingCount, 0);
  operation = deferred();
  const recovered = h.elements.clipboard.fire('click');
  operation.resolve({ status: 'image', width: 10 });
  await recovered;
  assert.equal(last(h, 'system-clipboard').data.status, 'image');
  assert.equal(h.elements.clipboard.disabled, false);
});

test('AdditionalObjects registration retries command rejection and failed native registration', async () => {
  let failCommand = true;
  const h = await harness({ native: true, invoke(command) {
    if (command === 'install_additional_receiver' && failCommand) throw 'register failed';
  } });
  h.elements.additional.checked = true;
  await h.elements.additional.fire('change');
  assert.match(last(h, 'additional-receiver-error').data.error, /register failed/);
  assert.equal((await h.export()).snapshot.pendingCount, 0);
  failCommand = false;
  await h.elements.additional.fire('change');
  const registering = await h.export();
  assert.equal(registering.snapshot.pending[0].type, 'additional-receiver-register');
  await h.elements.additional.fire('change');
  assert.equal(h.calls.filter((call) => call.command === 'install_additional_receiver').length, 2);
  h.additionalPaths({ phase: 'register', ok: false, error: 'COM failed' });
  assert.equal((await h.export()).snapshot.pendingCount, 0);
  await h.elements.additional.fire('change');
  assert.equal(h.calls.filter((call) => call.command === 'install_additional_receiver').length, 3);
  h.additionalPaths({ phase: 'register', ok: true });
  await h.elements.additional.fire('change');
  assert.equal(h.calls.filter((call) => call.command === 'install_additional_receiver').length, 3);
  assert.equal((await h.export()).snapshot.complete, true);
});

test('a late failed registration command does not unlock or erase a newer retry', async () => {
  const first = deferred();
  let attempts = 0;
  const h = await harness({ native: true, invoke(command) {
    if (command === 'install_additional_receiver' && ++attempts === 1) return first.promise;
  } });
  h.elements.additional.checked = true;
  const old = h.elements.additional.fire('change');
  await new Promise(setImmediate);
  h.additionalPaths({ phase: 'register', ok: false });
  await h.elements.additional.fire('change');
  first.reject('late rejection');
  await old;
  await h.elements.additional.fire('change');
  assert.equal(attempts, 2);
  assert.equal((await h.export()).snapshot.pendingCount, 1);
  h.additionalPaths({ phase: 'register', ok: true });
  assert.equal((await h.export()).snapshot.complete, true);
});

test('hung image exports immediately with pending details; decode success and failure settle independently', async () => {
  const h = await harness();
  h.elements.case.value = 'image case';
  await h.document.fire('drop', { dataTransfer: transfer([photo, { ...photo, name: 'bad.png' }]) });
  const snapshot = await h.export();
  assert.equal(snapshot.snapshot.complete, false);
  assert.equal(snapshot.snapshot.pendingCount, 2);
  assert.deepEqual(snapshot.snapshot.pending.map((item) => item.name), ['photo.png', 'bad.png']);
  assert.equal(snapshot.snapshot.pending[0].context.case, 'image case');
  assert.match(h.elements['export-status'].textContent, /不完整.*2/);
  assert.equal(h.elements.export.disabled, false);
  h.images[0].naturalWidth = 24;
  h.images[0].naturalHeight = 16;
  h.images[0].onload();
  assert.equal((await h.export()).snapshot.pendingCount, 1);
  h.images[1].onerror();
  const settled = await h.export();
  assert.equal(settled.snapshot.complete, true);
  assert.equal(last(h, 'html-image-decoded').data.width, 24);
  assert.equal(last(h, 'html-image-decode-error').data.name, 'bad.png');
  assert.equal(snapshot.snapshot.pendingCount, 2, 'earlier download is a frozen snapshot');
  assert.equal(snapshot.records.some((entry) => entry.type === 'html-image-decoded'), false);
});

test('AdditionalObjects pending responses correlate out of order; uncorrelated failure stays incomplete', async () => {
  const h = await harness({ native: true });
  h.elements.additional.checked = true;
  for (const source of ['first', 'second']) {
    h.elements.source.value = source;
    await h.document.fire('drop', { dataTransfer: transfer([{ ...photo, type: 'application/octet-stream' }]) });
  }
  const before = await h.export();
  assert.equal(before.snapshot.pendingCount, 2);
  assert.equal(before.snapshot.pending.every((item) => item.type === 'additional-objects-receive'), true);
  assert.equal(h.messages[0].files[0].name, photo.name);
  const contexts = h.messages.map((entry) => entry.message.context);
  h.additionalPaths({ phase: 'receive', ok: true, context: contexts[1], paths: ['second'] });
  assert.equal(last(h, 'additional-paths').data.eventSource, 'native');
  assert.equal(Object.hasOwn(last(h, 'additional-paths').data, 'isTrusted'), false);
  const middle = await h.export();
  assert.equal(middle.snapshot.pendingCount, 1);
  assert.equal(middle.snapshot.pending[0].context.source, 'first');
  h.additionalPaths({ phase: 'receive', ok: false, error: 'no context from native' });
  assert.equal((await h.export()).snapshot.pendingCount, 1);
  h.additionalPaths({ phase: 'receive', ok: false, context: contexts[0], error: 'not a disk file' });
  assert.equal((await h.export()).snapshot.complete, true);
  assert.equal(before.snapshot.pendingCount, 2);
});

test('AdditionalObjects send failure records error without leaving a pending receive', async () => {
  const h = await harness({ postMessage() { throw 'bridge failed'; } });
  h.elements.additional.checked = true;
  await h.document.fire('drop', { dataTransfer: transfer() });
  assert.match(last(h, 'additional-objects-error').data.error, /bridge failed/);
  assert.equal((await h.export()).snapshot.pendingCount, 0);
});

test('native save freezes nested records, context and pending state while events, clear and completion continue', async () => {
  const save = deferred();
  const h = await harness({ native: true, invoke(command) {
    if (command === 'save_report') return save.promise;
  } });
  h.elements.case.value = 'at click';
  await h.document.fire('drop', { dataTransfer: transfer([photo]) });
  const payload = { phase: 'receive', ok: true, paths: ['original'] };
  h.additionalPaths(payload);
  const exporting = h.elements.export.fire('click');
  await new Promise(setImmediate);
  assert.equal(h.elements.export.disabled, true);
  const snapshot = plain(h.saves[0]);
  await h.elements.export.fire('click');
  assert.equal(h.saves.length, 1, 'overlapping save is ignored even if handler is called directly');
  payload.paths.push('mutated later');
  h.elements.case.value = 'after click';
  await h.elements.observation.fire('click');
  await h.elements.clear.fire('click');
  h.images[0].onerror();
  assert.deepEqual(plain(h.saves[0]), snapshot);
  assert.equal(snapshot.currentContext.case, 'at click');
  assert.equal(snapshot.snapshot.pendingCount, 1);
  save.resolve('/saved/report.json');
  await exporting;
  assert.equal(h.elements.export.disabled, false);
  assert.equal(last(h, 'report-saved').case, 'at click');
  const next = await h.export();
  assert.equal(next.snapshot.complete, true);
  assert.equal(next.currentContext.case, 'after click');
  assert.equal(next.records.some((entry) => entry.type === 'html-drop'), false);
});

test('failed native export restores the button and permits another save', async () => {
  let fail = true;
  const h = await harness({ native: true, invoke(command) {
    if (command === 'save_report' && fail) throw 'disk full';
    return '/saved/report.json';
  } });
  await h.elements.export.fire('click');
  assert.equal(h.elements.export.disabled, false);
  assert.match(h.elements['export-status'].textContent, /导出失败.*disk full/);
  assert.match(last(h, 'report-save-error').data.error, /disk full/);
  fail = false;
  await h.elements.export.fire('click');
  assert.equal(h.saves.length, 2);
  assert.equal(last(h, 'report-saved').data.path, '/saved/report.json');
});
