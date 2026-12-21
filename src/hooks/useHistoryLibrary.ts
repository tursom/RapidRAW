import { useCallback, useEffect, useRef, useState } from 'react';
import { convertFileSrc, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'react-toastify';
import { t } from 'i18next';
import type { ImageFile } from '../components/ui/AppProperties';
import { useEditorStore } from '../store/useEditorStore';
import { useLibraryStore } from '../store/useLibraryStore';
import { useProcessStore } from '../store/useProcessStore';
import { useSettingsStore } from '../store/useSettingsStore';
import { isHistoryMode } from '../utils/appMode';
import { pendingMetadataWrites } from './useLibraryActions';

interface HistoryItem {
  path: string;
  image: ImageFile;
  kind: 'local' | 'imported';
  sourceMissing: boolean;
  thumbnailPath?: string;
  previewPath?: string;
  editHash?: string;
}

interface HistoryIndex {
  items: HistoryItem[];
  lastActivePath: string | null;
}

async function loadHistory(): Promise<HistoryIndex> {
  // A rating/flag action can start while the previous snapshot is in transit.
  // Never overwrite an optimistic edit with that older snapshot.
  for (;;) {
    const writes = pendingMetadataWrites();
    await writes;
    const index = await invoke<HistoryIndex>('history_load');
    if (writes === pendingMetadataWrites()) return index;
  }
}

function reportError(error: unknown) {
  toast.error(t('historyStrip.error', { error: String(error) }));
}

function toImage(item: HistoryItem): ImageFile {
  // A history entry always stands alone, even for RAW/JPEG pairs with a saved grouping preference.
  return { ...item.image, path: item.path, group_id: null, historyKind: item.kind, historyMissing: item.sourceMissing };
}

function seedThumbnails(items: HistoryItem[]) {
  const thumbnails: Record<string, string> = {};
  const mediumThumbnails: Record<string, string> = {};
  for (const item of items) {
    const version = item.editHash ? `?v=${encodeURIComponent(item.editHash)}` : '';
    if (item.thumbnailPath) thumbnails[item.path] = convertFileSrc(item.thumbnailPath.replace(/\\/g, '/')) + version;
    if (item.previewPath) mediumThumbnails[item.path] = convertFileSrc(item.previewPath.replace(/\\/g, '/')) + version;
  }
  if (Object.keys(thumbnails).length || Object.keys(mediumThumbnails).length) {
    useProcessStore.getState().setProcess((state) => ({
      thumbnails: { ...state.thumbnails, ...thumbnails },
      mediumThumbnails: { ...state.mediumThumbnails, ...mediumThumbnails },
    }));
  }
}

export function useHistoryLibrary(
  selectImage: (path: string, open?: boolean) => Promise<void>,
  clearEditor: () => void,
) {
  const desktop = useSettingsStore((state) => !!state.osPlatform && isHistoryMode(state.osPlatform));
  const [historyReady, setHistoryReady] = useState(false);
  const generation = useRef(0);
  const pending = useRef(Promise.resolve());

  // Only serialize index mutations. Switching between existing entries must not wait for image decoding.
  const enqueue = useCallback((action: () => Promise<void>) => {
    pending.current = pending.current.then(action).catch(reportError);
    return pending.current;
  }, []);

  const install = useCallback(({ items }: HistoryIndex) => {
    const { setLibrary, multiSelectedPaths } = useLibraryStore.getState();
    seedThumbnails(items);
    const ratings = Object.fromEntries(items.map(({ path, image }) => [path, image.rating]));
    setLibrary({
      isHistoryMode: true,
      currentFolderPath: null,
      activeAlbumId: null,
      imageList: items.map(toImage),
      imageRatings: ratings,
      multiSelectedPaths: multiSelectedPaths.filter((path) => Object.hasOwn(ratings, path)),
    });
  }, []);

  const activate = useCallback(
    (path: string) => {
      useLibraryStore.getState().setLibrary((state) => ({
        historyScrollRequest: state.historyScrollRequest + 1,
        libraryActivePath: path,
        selectionAnchorPath: path,
        multiSelectedPaths: state.multiSelectedPaths.includes(path) ? state.multiSelectedPaths : [path],
      }));
      void selectImage(path);
      return invoke<void>('history_set_active', { path });
    },
    [selectImage],
  );

  const handleImageSelect = useCallback(
    (path: string, open = true, reopenSource = false) => {
      const request = ++generation.current;
      if (!isHistoryMode()) return selectImage(path, open);
      return enqueue(async () => {
        const state = useLibraryStore.getState();
        if (reopenSource || !state.isHistoryMode || !state.imageList.some((image) => image.path === path)) {
          // The backend resolves normalized aliases and adds any previously removed copies.
          const variants = await invoke<HistoryItem[]>('history_add', { paths: [path] });
          const copy = path.match(/\?vc=[a-f\d]{6}$/i)?.[0].toLowerCase();
          const item = copy ? variants.find((entry) => entry.path.toLowerCase().endsWith(copy)) : variants[0];
          if (!item) throw new Error(path);
          path = item.path;
          const index = await loadHistory();
          install(index);
        }
        if (request === generation.current) await activate(path);
      });
    },
    [activate, enqueue, install, selectImage],
  );

  const openIntakePaths = useCallback(
    (paths: string[]) => {
      if (!paths.length) return;
      const request = ++generation.current;
      return enqueue(async () => {
        const { lastPath, folders, unsupported } = await invoke<{
          lastPath: string | null;
          folders: number;
          unsupported: number;
        }>('intake_paths', { paths });
        if (unsupported) toast.info(t('intake.unsupported'));
        if (!lastPath) {
          if (folders) toast.info(t('intake.folder'));
          return;
        }
        const index = await loadHistory();
        install(index);
        if (request === generation.current) {
          // Never carry a previous multi-selection into a new external open.
          useLibraryStore.getState().setLibrary({ multiSelectedPaths: [lastPath] });
          await activate(lastPath);
        }
      });
    },
    [activate, enqueue, install],
  );

  const initializeHistory = useCallback(
    (openingFile: boolean) =>
      enqueue(async () => {
        const index = await loadHistory();
        install(index);
        if (!index.items.length) return;
        requestAnimationFrame(() => void invoke('history_revalidate').catch(reportError));
        // Explicit OS opens and drops take precedence, including ones received during history_load.
        if (openingFile || generation.current) return;
        const last = index.items.find((item) => item.path === index.lastActivePath) ?? index.items.at(-1)!;
        await activate(last.path);
      }).finally(() => setHistoryReady(true)),
    [activate, enqueue, install],
  );

  const refreshHistory = useCallback(
    () =>
      enqueue(async () => {
        const index = await loadHistory();
        if (useLibraryStore.getState().isHistoryMode) install(index);
      }),
    [enqueue, install],
  );

  const handleRemoveFromHistory = useCallback(
    (paths: string[]) => {
      if (!paths.length || !isHistoryMode()) return;
      return enqueue(async () => {
        const state = useLibraryStore.getState();
        const list = state.isHistoryMode ? state.imageList : (await loadHistory()).items;
        const removed = new Set(paths);
        if (!list.some((item) => removed.has(item.path))) {
          toast.info(t('historyStrip.notFound'));
          return;
        }
        await invoke('history_remove', { paths });
        toast.info(t('historyStrip.removed'));
        const { imageList, imageRatings, isHistoryMode, multiSelectedPaths, libraryActivePath, setLibrary } =
          useLibraryStore.getState();
        if (!isHistoryMode) return;
        // activate sets the requested path before waiting for the backend cache.
        // The editor can still show the previous photo. Activating a replacement
        // supersedes that in-flight selection, even when the replacement is already displayed.
        const active = libraryActivePath ?? useEditorStore.getState().selectedImage?.path;
        const remaining = imageList.filter((image) => !removed.has(image.path));
        const ratings = { ...imageRatings };
        for (const path of paths) delete ratings[path];
        const selection = multiSelectedPaths.filter((path) => !removed.has(path));
        setLibrary({
          imageList: remaining,
          imageRatings: ratings,
          multiSelectedPaths: selection.length || !active || removed.has(active) ? selection : [active],
          selectionAnchorPath: selection[0] ?? active ?? null,
        });
        if (!remaining.length) {
          clearEditor();
        } else if (active && removed.has(active)) {
          const index = imageList.findIndex((image) => image.path === active);
          const left = imageList.slice(0, index).filter((image) => !removed.has(image.path));
          await activate((left[left.length - 1] ?? remaining[0]).path);
        }
      });
    },
    [activate, enqueue, clearEditor],
  );

  useEffect(() => {
    if (!desktop) return;
    const updates = listen<HistoryItem>('history-item-updated', ({ payload: item }) => {
      const { isHistoryMode, imageList, imageRatings, setLibrary } = useLibraryStore.getState();
      if (!isHistoryMode) return;
      const i = imageList.findIndex((image) => image.path === item.path);
      if (i < 0) return;
      seedThumbnails([item]);
      const updated = imageList.slice();
      updated[i] = toImage(item);
      setLibrary({ imageList: updated, imageRatings: { ...imageRatings, [item.path]: item.image.rating } });
    });
    const errors = listen<string>('history-error', ({ payload }) => reportError(payload));
    return () => {
      for (const listener of [updates, errors]) void listener.then((unlisten) => unlisten());
    };
  }, [desktop]);

  return {
    initializeHistory,
    refreshHistory,
    handleImageSelect,
    historyReady,
    handleRemoveFromHistory,
    openIntakePaths,
  };
}
