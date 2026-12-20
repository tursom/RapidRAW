import { useCallback, useEffect, useRef } from 'react';
import { convertFileSrc, invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'react-toastify';
import { t } from 'i18next';
import type { ImageFile } from '../components/ui/AppProperties';
import { useEditorStore } from '../store/useEditorStore';
import { useLibraryStore } from '../store/useLibraryStore';
import { useProcessStore } from '../store/useProcessStore';
import { useSettingsStore } from '../store/useSettingsStore';
import { clearLibrarySelection, pendingMetadataWrites } from './useLibraryActions';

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

type Gallery = Pick<
  ReturnType<typeof useLibraryStore.getState>,
  'currentFolderPath' | 'activeAlbumId' | 'imageList' | 'imageRatings'
>;

const isDesktop = (platform: string) => ['windows', 'macos', 'linux'].includes(platform);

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
    if (!item.thumbnailPath || !item.previewPath) continue;
    const version = item.editHash ? `?v=${encodeURIComponent(item.editHash)}` : '';
    thumbnails[item.path] = convertFileSrc(item.thumbnailPath.replace(/\\/g, '/')) + version;
    mediumThumbnails[item.path] = convertFileSrc(item.previewPath.replace(/\\/g, '/')) + version;
  }
  if (Object.keys(thumbnails).length) {
    useProcessStore.getState().setProcess((state) => ({
      thumbnails: { ...state.thumbnails, ...thumbnails },
      mediumThumbnails: { ...state.mediumThumbnails, ...mediumThumbnails },
    }));
  }
}

export function useHistoryLibrary(selectImage: (path: string, open?: boolean) => Promise<void>, back: () => void) {
  const desktop = useSettingsStore((state) => isDesktop(state.osPlatform));
  const gallery = useRef<Gallery | null>(null);
  const generation = useRef(0);
  const pending = useRef(Promise.resolve());

  // Only serialize index mutations. Switching between existing entries must not wait for image decoding.
  const enqueue = useCallback((action: () => Promise<void>) => {
    pending.current = pending.current.then(action).catch(reportError);
    return pending.current;
  }, []);

  const install = useCallback(({ items }: HistoryIndex) => {
    const { isHistoryMode, currentFolderPath, activeAlbumId, imageList, imageRatings, setLibrary, multiSelectedPaths } =
      useLibraryStore.getState();
    if (!isHistoryMode) gallery.current = { currentFolderPath, activeAlbumId, imageList, imageRatings };
    seedThumbnails(items);
    const ratings = Object.fromEntries(items.map(({ path, image }) => [path, image.rating]));
    setLibrary({
      isHistoryMode: true,
      currentFolderPath: null,
      activeAlbumId: null,
      imageList: items.map(toImage),
      imageRatings: ratings,
      multiSelectedPaths: isHistoryMode ? multiSelectedPaths.filter((path) => Object.hasOwn(ratings, path)) : [],
    });
  }, []);

  const handleBackToLibrary = useCallback(() => {
    generation.current++;
    const { isHistoryMode, setLibrary } = useLibraryStore.getState();
    if (isHistoryMode && gallery.current) {
      setLibrary({
        ...gallery.current,
        isHistoryMode: false,
        isViewLoading: false,
        multiSelectedPaths: [],
        selectionAnchorPath: null,
      });
      gallery.current = null;
    }
    back();
  }, [back]);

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
      const { isHistoryMode } = useLibraryStore.getState();
      if (!isDesktop(useSettingsStore.getState().osPlatform) || (!open && !isHistoryMode))
        return selectImage(path, open);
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
          if (request !== generation.current && !useLibraryStore.getState().isHistoryMode) return;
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
        if (request !== generation.current && !useLibraryStore.getState().isHistoryMode) return;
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

  const initializeHistory = useCallback(async () => {
    if (!isDesktop(useSettingsStore.getState().osPlatform)) return false;
    const index = await loadHistory().catch(reportError);
    if (!index?.items.length) return false;
    const { initialFileToOpen, externalEditSession } = useProcessStore.getState();
    if (
      !generation.current &&
      !initialFileToOpen &&
      !externalEditSession &&
      !useLibraryStore.getState().currentFolderPath
    ) {
      install(index);
      const path = index.lastActivePath ?? index.items[index.items.length - 1].path;
      requestAnimationFrame(() => {
        if (!generation.current && useLibraryStore.getState().isHistoryMode) void handleImageSelect(path);
      });
    }
    requestAnimationFrame(() => void invoke('history_revalidate').catch(reportError));
    return true;
  }, [handleImageSelect, install]);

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
      if (!paths.length || !isDesktop(useSettingsStore.getState().osPlatform)) return;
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
          handleBackToLibrary();
          clearLibrarySelection();
        } else if (active && removed.has(active)) {
          const index = imageList.findIndex((image) => image.path === active);
          const left = imageList.slice(0, index).filter((image) => !removed.has(image.path));
          await activate((left[left.length - 1] ?? remaining[0]).path);
        }
      });
    },
    [activate, enqueue, handleBackToLibrary],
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
    handleBackToLibrary,
    handleRemoveFromHistory,
    openIntakePaths,
  };
}
