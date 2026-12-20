import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWebview } from '@tauri-apps/api/webview';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { useTranslation } from 'react-i18next';
import { toast } from 'react-toastify';
import { useEditorStore } from '../store/useEditorStore';
import { useLibraryStore } from '../store/useLibraryStore';
import { useSettingsStore } from '../store/useSettingsStore';
import { useStorageLocationStore } from '../store/useStorageLocationStore';
import { useUIStore } from '../store/useUIStore';
import { pendingAdjustmentCopy } from './useEditorActions';

interface PathReply {
  id: string;
  paths: string[] | null;
}

type ClipboardResult =
  | { kind: 'files'; paths: string[] }
  | { kind: 'image'; path: string }
  | { kind: 'marker' | 'none' | 'busy' | 'failed' };

type WebView2Window = Window & {
  chrome?: { webview?: { postMessageWithAdditionalObjects(message: string, files: File[]): void } };
};

const MAX_BYTES = 128 * 1024 * 1024;
const isDesktop = (os: string) => ['windows', 'linux', 'macos'].includes(os);

function blocked() {
  const ui = useUIStore.getState();
  return (
    useStorageLocationStore.getState().dialog !== null ||
    ui.isSettingsOpen ||
    ui.panelModal != null ||
    !!document.querySelector('[role="dialog"][aria-modal="true"]')
  );
}

// A successful WebView2 send is not evidence of a usable path. Correlate the
// native reply and fail closed on timeout, bridge errors or a partial list.
function windowsDrops(onError: () => void) {
  const pending = new Map<string, (paths: string[] | null) => void>();
  let disposed = false;
  const listener = getCurrentWebview().listen<PathReply>('intake-drop-paths', ({ payload }) => {
    pending.get(payload.id)?.(payload.paths);
  });
  let registration: Promise<void> | undefined;
  const register = () =>
    (registration ??= listener
      .then(() => {
        if (!disposed) return invoke<void>('register_drop_paths');
      })
      .catch((error) => {
        registration = undefined;
        throw error;
      }));
  void register().catch(() => {
    if (!disposed) onError();
  });

  async function resolve(files: File[]): Promise<string[]> {
    await register();
    const bridge = (window as WebView2Window).chrome?.webview;
    if (!bridge || disposed) throw new Error('WebView2 unavailable');
    const id = crypto.randomUUID();
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const response = new Promise<string[] | null>((done) => {
        pending.set(id, done);
        timer = setTimeout(() => done(null), 5000);
      });
      try {
        bridge.postMessageWithAdditionalObjects(JSON.stringify({ type: 'rapidraw-drop', id }), files);
      } catch (error) {
        // Only WebView2's explicit non-disk rejection permits a byte read. Never
        // load a large local RAW into JS just because the bridge is unavailable.
        if (!/additional File object is not a file on the disk/i.test(String(error))) throw error;
        if (files.length > 1) {
          const paths: string[] = [];
          let rejected = false;
          for (const file of files) {
            if (disposed) break;
            try {
              paths.push(...(await resolve([file])));
            } catch {
              rejected = true;
            }
          }
          if (rejected) onError();
          return paths;
        }
        const file = files[0];
        if (!file.size || file.size > MAX_BYTES) throw new Error('Invalid import size', { cause: error });
        return [await invoke<string>('import_image_bytes', new Uint8Array(await file.arrayBuffer()))];
      }
      const paths = await response;
      if (!paths || paths.length !== files.length) throw new Error('Missing file paths');
      return paths;
    } finally {
      clearTimeout(timer);
      pending.delete(id);
    }
  }
  return {
    resolve,
    dispose() {
      disposed = true;
      pending.forEach((finish) => finish(null));
      void listener.then((off) => off()).catch(() => {});
    },
  };
}

export function useImageIntake(
  openPaths: (paths: string[]) => Promise<void> | undefined,
  pasteAdjustments: () => void,
) {
  const { t } = useTranslation();
  const os = useSettingsStore((s) => s.osPlatform);
  const [dragging, setDragging] = useState(false);
  const reading = useRef(false);

  const handleIntakePaste = useCallback(async () => {
    if (!isDesktop(os) || reading.current || blocked() || getCurrentWindow().label !== 'main') return;
    reading.current = true;
    const { selectedImage } = useEditorStore.getState();
    const { libraryActivePath, multiSelectedPaths } = useLibraryStore.getState();
    const copy = pendingAdjustmentCopy();
    try {
      await copy;
      if (copy !== pendingAdjustmentCopy()) return;
      const result = await invoke<ClipboardResult>('read_system_clipboard');
      if (blocked()) return;
      switch (result.kind) {
        case 'files':
          await openPaths(result.paths);
          break;
        case 'image':
          await openPaths([result.path]);
          break;
        case 'busy':
          toast.info(t('intake.busy'));
          break;
        case 'marker':
        case 'none': {
          const editor = useEditorStore.getState();
          const library = useLibraryStore.getState();
          if (
            editor.selectedImage !== selectedImage ||
            library.libraryActivePath !== libraryActivePath ||
            library.multiSelectedPaths !== multiSelectedPaths ||
            copy !== pendingAdjustmentCopy()
          )
            return;
          if (editor.copiedAdjustments && (selectedImage || multiSelectedPaths.length)) pasteAdjustments();
          else toast.info(t('intake.empty'));
          break;
        }
        default:
          toast.error(t('intake.failed'));
      }
    } catch {
      toast.error(t('intake.failed'));
    } finally {
      reading.current = false;
    }
  }, [os, openPaths, pasteAdjustments, t]);

  useEffect(() => {
    if (!isDesktop(os) || getCurrentWindow().label !== 'main') return;
    let internal = false;
    let disposed = false;
    const error = () => {
      if (!disposed) toast.error(t('intake.dropFailed'));
    };
    const bridge = os === 'windows' ? windowsDrops(error) : null;
    const reset = () => setDragging(false);
    const start = (event: DragEvent) => {
      // dnd-kit uses pointer events, not browser image drags.
      internal = true;
      // A cancelled dragstart never dispatches dragend.
      if (event.target instanceof HTMLImageElement) event.preventDefault();
      queueMicrotask(() => {
        if (event.defaultPrevented) internal = false;
      });
      reset();
    };
    const end = () => {
      internal = false;
      reset();
    };
    const over = (event: DragEvent) => {
      if (internal) return;
      event.preventDefault();
      if (bridge && !blocked() && event.dataTransfer?.types.includes('Files')) setDragging(true);
    };
    const leave = (event: DragEvent) => {
      if (!event.relatedTarget) reset();
    };
    const drop = (event: DragEvent) => {
      event.preventDefault();
      reset();
      if (internal || blocked()) return;
      const files = Array.from(event.dataTransfer?.files ?? []);
      if (!files.length) {
        toast.info(t('intake.unsupported'));
        return;
      }
      if (bridge) {
        void bridge
          .resolve(files)
          .then((paths) => {
            if (!disposed && !blocked()) return openPaths(paths);
          })
          .catch(error);
      }
    };
    // Keep native local paths on macOS/Linux. A web URL alone is never fetched.
    const native = bridge
      ? undefined
      : getCurrentWebview()
          .onDragDropEvent(({ payload }) => {
            if (disposed) return;
            if (payload.type === 'leave' || payload.type === 'drop') reset();
            if (internal || blocked()) return;
            if (payload.type === 'enter') setDragging(true);
            if (payload.type === 'drop') {
              if (payload.paths.length) void openPaths(payload.paths);
              else toast.info(t('intake.unsupported'));
            }
          })
          .catch(error);
    window.addEventListener('dragstart', start, true);
    window.addEventListener('dragend', end, true);
    window.addEventListener('dragenter', over, true);
    window.addEventListener('dragover', over, true);
    window.addEventListener('dragleave', leave, true);
    window.addEventListener('drop', drop, true);
    window.addEventListener('blur', reset);
    return () => {
      disposed = true;
      bridge?.dispose();
      void native?.then((off) => off?.());
      window.removeEventListener('dragstart', start, true);
      window.removeEventListener('dragend', end, true);
      window.removeEventListener('dragenter', over, true);
      window.removeEventListener('dragover', over, true);
      window.removeEventListener('dragleave', leave, true);
      window.removeEventListener('drop', drop, true);
      window.removeEventListener('blur', reset);
    };
  }, [os, openPaths, t]);

  return { dropHint: dragging ? t('intake.drop') : null, handleIntakePaste };
}
