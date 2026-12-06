'use strict';

const $ = (id) => document.getElementById(id);
const records = [];
let environment = { userAgent: navigator.userAgent, href: location.href, origin: location.origin };
let previewUrl;
let additionalReceiverInstalled = false;
let additionalReceiverRequested = false;
let additionalRegistration;
let internalDrag = false;
let clipboardReading = false;
let exporting = false;
let nextPendingId = 0;
const pending = new Map();

function beginPending(type, context, details = {}) {
  const id = ++nextPendingId;
  pending.set(id, { id, type, startedAt: new Date().toISOString(), context, ...details });
  return id;
}

function htmlEventData(event) {
  return { eventSource: 'html', isTrusted: event.isTrusted, internalDrag };
}

function record(type, data, context = currentContext()) {
  records.push({ at: new Date().toISOString(), type, ...context, data });
  $('log').textContent = JSON.stringify(records.slice(-30), null, 2);
}

function currentContext() {
  return { versions: $('versions').value, source: $('source').value, case: $('case').value };
}

function errorText(error) {
  return error instanceof Error ? error.message : String(error);
}

function decodeImage(file, context) {
  if (!file.type.startsWith('image/')) return;
  const started = performance.now();
  const url = URL.createObjectURL(file);
  const image = new Image();
  const id = beginPending('html-image-decode', context, { name: file.name });
  image.onload = () => {
    pending.delete(id);
    record(
      'html-image-decoded',
      {
        name: file.name,
        width: image.naturalWidth,
        height: image.naturalHeight,
        bytes: file.size,
        elapsedMs: performance.now() - started,
      },
      context,
    );
    if (previewUrl) URL.revokeObjectURL(previewUrl);
    previewUrl = url;
    $('preview').src = url;
    $('preview').hidden = false;
  };
  image.onerror = () => {
    pending.delete(id);
    record('html-image-decode-error', { name: file.name, elapsedMs: performance.now() - started }, context);
    URL.revokeObjectURL(url);
  };
  image.src = url;
}

function inspectTransfer(transfer, type, event) {
  if (!transfer) return;
  const context = currentContext();
  const files = Array.from(transfer.files);
  record(
    type,
    {
      ...htmlEventData(event),
      types: Array.from(transfer.types),
      items: Array.from(transfer.items).map((item) => {
        const entry = item.webkitGetAsEntry?.();
        return { kind: item.kind, type: item.type, isDirectory: entry?.isDirectory ?? null };
      }),
      files: files.map((file) => ({
        name: file.name,
        type: file.type,
        bytes: file.size,
        // Not a standard browser API; record absence instead of inventing a path.
        path: typeof file.path === 'string' ? file.path : null,
        relativePath: file.webkitRelativePath,
      })),
      strings: Object.fromEntries(
        ['text/uri-list', 'text/html', 'text/plain'].map((format) => {
          const text = transfer.getData(format);
          return [format, { length: text.length, preview: text.slice(0, 4096) }];
        }),
      ),
    },
    context,
  );
  files.forEach((file) => decodeImage(file, context));
  if ($('additional').checked && type === 'html-drop') {
    const bridge = window.chrome?.webview;
    const id = beginPending('additional-objects-receive', context, { files: files.length });
    try {
      if (typeof bridge?.postMessageWithAdditionalObjects !== 'function') {
        throw new Error('postMessageWithAdditionalObjects unavailable');
      }
      // Wry's existing IPC handler expects a string; object messages stop later COM subscribers.
      bridge.postMessageWithAdditionalObjects(
        JSON.stringify({ type: 'intake-spike', context: { ...context, additionalRequestId: id } }),
        files,
      );
      record(
        'additional-objects-sent',
        { requestId: id, files: files.length, nativeReceiverInstalled: additionalReceiverInstalled },
        context,
      );
    } catch (error) {
      pending.delete(id);
      record('additional-objects-error', { requestId: id, error: errorText(error) }, context);
    }
  }
}

// Prevent navigation even when the file is released outside the test box.
document.addEventListener('dragstart', (event) => {
  internalDrag = true;
  record('html-dragstart', htmlEventData(event));
}, true);
document.addEventListener('dragend', (event) => {
  internalDrag = false;
  record('html-dragend', htmlEventData(event));
}, true);
document.addEventListener('dragover', (event) => event.preventDefault());
document.addEventListener('drop', (event) => {
  event.preventDefault();
  $('drop').classList.remove('over');
  inspectTransfer(event.dataTransfer, 'html-drop', event);
});
$('drop').addEventListener('dragenter', (event) => {
  event.preventDefault();
  $('drop').classList.add('over');
  record('html-enter', { ...htmlEventData(event), types: Array.from(event.dataTransfer?.types ?? []) });
});
$('drop').addEventListener('dragleave', (event) => {
  $('drop').classList.remove('over');
  record('html-leave', htmlEventData(event));
});
$('drop').addEventListener('paste', (event) => {
  event.preventDefault();
  inspectTransfer(event.clipboardData, 'html-paste', event);
});
$('clipboard').addEventListener('click', async () => {
  if (clipboardReading) return;
  clipboardReading = true;
  const context = currentContext();
  const started = performance.now();
  const id = beginPending('system-clipboard', context);
  $('clipboard').disabled = true;
  record('clipboard-start', {}, context);
  try {
    const result = await window.__TAURI__.core.invoke('read_system_clipboard', {
      imageMode: $('clipboard-mode').value,
    });
    record('system-clipboard', { ...result, roundTripMs: performance.now() - started }, context);
  } catch (error) {
    record('clipboard-error', { error: errorText(error), roundTripMs: performance.now() - started }, context);
  } finally {
    pending.delete(id);
    clipboardReading = false;
    $('clipboard').disabled = false;
  }
});
$('export').addEventListener('click', async () => {
  if (exporting) return;
  exporting = true;
  $('export').disabled = true;
  const context = currentContext();
  try {
    // Freeze all nested data before any asynchronous save or subsequent probe events.
    const data = JSON.parse(JSON.stringify({
      schema: 1,
      environment,
      currentContext: context,
      exportedAt: new Date().toISOString(),
      snapshot: { complete: pending.size === 0, pendingCount: pending.size, pending: [...pending.values()] },
      records,
    }));
    $('export-status').textContent = data.snapshot.complete
      ? '当前快照无未完成任务。'
      : `当前快照不完整：${data.snapshot.pendingCount} 项任务未完成（详见 JSON snapshot.pending），可稍后再次导出。`;
    if (window.__TAURI__) {
      const path = await window.__TAURI__.core.invoke('save_report', { report: data });
      record('report-saved', { path }, context);
      return;
    }
    const url = URL.createObjectURL(new Blob([JSON.stringify(data, null, 2)], { type: 'application/json' }));
    const link = document.createElement('a');
    link.href = url;
    link.download = `intake-spike-${Date.now()}.json`;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  } catch (error) {
    record('report-save-error', { error: errorText(error) }, context);
    $('export-status').textContent = `导出失败：${errorText(error)}`;
  } finally {
    exporting = false;
    $('export').disabled = false;
  }
});
$('clear').addEventListener('click', () => {
  records.length = 0;
  $('log').textContent = '';
});
$('observation').addEventListener('click', () => record('manual-observation', {}));

async function initialize() {
  const api = window.__TAURI__;
  if (!api) {
    $('environment').textContent = '普通浏览器：只能测试 HTML5 事件；系统剪贴板与原生拖放需要 Tauri。';
    record('environment', environment);
    return;
  }
  try {
    environment = { ...environment, ...(await api.core.invoke('environment')) };
    $('environment').textContent = JSON.stringify(environment);
    record('environment', environment);
    await api.webview.getCurrentWebview().onDragDropEvent((event) => {
      record(`native-${event.payload.type}`, { ...event.payload, eventSource: 'native' });
      $('drop').classList.toggle('over', ['enter', 'over'].includes(event.payload.type));
    });
    if (environment.os === 'windows') {
      await api.event.listen('spike-additional-paths', ({ payload }) => {
        if (payload.phase === 'register') {
          additionalReceiverInstalled = payload.ok;
          additionalReceiverRequested = false;
          pending.delete(additionalRegistration);
          additionalRegistration = undefined;
        } else if (payload.phase === 'receive') {
          // Native failures may omit context. Leave unmatched requests visibly pending;
          // guessing which concurrent request failed would falsely mark a snapshot complete.
          const id = payload.context?.additionalRequestId;
          if (pending.get(id)?.type === 'additional-objects-receive') pending.delete(id);
        }
        record('additional-paths', { ...payload, eventSource: 'native' }, payload.context ?? currentContext());
      });
      $('additional').addEventListener('change', async () => {
        if (!$('additional').checked || additionalReceiverRequested || additionalReceiverInstalled) return;
        additionalReceiverRequested = true;
        const context = currentContext();
        const id = beginPending('additional-receiver-register', context);
        additionalRegistration = id;
        try {
          await api.core.invoke('install_additional_receiver');
        } catch (error) {
          if (additionalRegistration === id) {
            additionalReceiverRequested = false;
            additionalRegistration = undefined;
            pending.delete(id);
          }
          record('additional-receiver-error', { error: errorText(error) }, context);
        }
      });
    }
    $('clipboard').disabled = false;
  } catch (error) {
    record('initialization-error', { error: errorText(error) });
    $('environment').textContent = `初始化失败：${errorText(error)}`;
  }
}

initialize();
