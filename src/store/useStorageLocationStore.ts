import { create } from 'zustand';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { toast } from 'react-toastify';
import i18n from 'i18next';
import { useSettingsStore } from './useSettingsStore';
import { useEditorStore } from './useEditorStore';
import { isJobActive, useProcessStore } from './useProcessStore';
import { Status } from '../components/ui/ExportImportProperties';
import { flushPendingDataWrites } from '../utils/pendingDataWrites';

export interface StorageLocationInfo {
  currentPath: string;
  custom: boolean;
  bytes: number;
  firstRunParent?: string | null;
  firstRunTarget?: string | null;
  pendingCleanup?: { paths: string[]; bytes: number; ask: boolean; automatic?: boolean } | null;
  busy: boolean;
}

export interface StorageLocationPlan {
  id: string;
  from: string;
  to: string;
  bytes: number;
  existing: boolean;
  removable: boolean;
  firstRun: boolean;
}

export interface StorageLocationProgress {
  phase: string;
  copiedBytes: number;
  totalBytes: number;
  publishedTarget?: string;
}

type Dialog = 'first' | 'choose' | 'confirm' | 'progress' | 'cleanup' | 'delete' | null;

interface StorageLocationState {
  info: StorageLocationInfo | null;
  plan: StorageLocationPlan | null;
  dialog: Dialog;
  working: boolean;
  error: string | null;
  progress: StorageLocationProgress;
  cancelRequested: boolean;
  ownsStart: boolean;
  eventsReady: boolean;
  refresh(): Promise<void>;
  openChange(): Promise<void>;
  chooseFolder(): Promise<void>;
  restoreDefault(): Promise<void>;
  prepare(folder: string | null, restoreDefault?: boolean): Promise<void>;
  continueFirst(): Promise<void>;
  stayDefault(): Promise<void>;
  close(): void;
  start(): Promise<void>;
  cancel(): Promise<void>;
  receiveProgress(progress: StorageLocationProgress): void;
  requestCleanup(): void;
  cleanup(deleteOld: boolean): Promise<void>;
  openFolder(): Promise<void>;
  reportError(error: unknown): void;
}

const isDesktop = () => ['windows', 'macos', 'linux'].includes(useSettingsStore.getState().osPlatform);
const isFirstChoice = (info: StorageLocationInfo | null) =>
  useSettingsStore.getState().osPlatform === 'windows' && !!info?.firstRunParent && !!info.firstRunTarget;

/** Check live fields again after flushing: a queued job may have started in the meantime. */
export function isStorageLocationBusy(): boolean {
  const process = useProcessStore.getState();
  const editor = useEditorStore.getState();
  return (
    Object.keys(process.activeAiTasks).length > 0 ||
    process.aiJobs.current !== null ||
    process.aiJobs.queued > 0 ||
    Object.keys(process.aiPendingPaths).length > 0 ||
    Object.values(process.jobs).some((job) => isJobActive(job.status)) ||
    [Status.Exporting, Status.Cancelling].includes(process.exportState.status) ||
    [Status.Importing, Status.Cancelling].includes(process.importState.status) ||
    editor.isGeneratingAi ||
    editor.isGeneratingAiMask ||
    editor.isAutoStraightening ||
    editor.adjustments.aiPatches.some((container) => container.isLoading)
  );
}

const emptyProgress: StorageLocationProgress = { phase: 'flushing', copiedBytes: 0, totalBytes: 0 };
const cannotCancel = (phase: string) => ['publishing', 'restarting', 'failed', 'cancelled'].includes(phase);
const acknowledged = (phase: string) => ['ready', 'copying', 'verifying', 'checkingsource'].includes(phase);
let attachedRefreshTimer: ReturnType<typeof setTimeout> | undefined;

export const useStorageLocationStore = create<StorageLocationState>((set, get) => ({
  info: null,
  plan: null,
  dialog: null,
  working: false,
  error: null,
  progress: emptyProgress,
  cancelRequested: false,
  ownsStart: false,
  eventsReady: false,

  reportError: (error) => {
    const message = i18n.t('storageLocation.error', { error: String(error) });
    set({ error: message });
    toast.error(message);
  },

  refresh: async () => {
    if (!isDesktop()) return;
    try {
      const info = await invoke<StorageLocationInfo>('storage_location_info');
      set((state) => ({
        info,
        ...(state.dialog === 'progress' && !state.ownsStart && !info.busy && state.progress.phase !== 'restarting'
          ? {
              dialog: isFirstChoice(info) ? ('first' as const) : null,
              working: false,
              cancelRequested: false,
              plan: null,
            }
          : {}),
        ...(!state.dialog && !state.working && state.eventsReady
          ? {
              ...(info.busy
                ? {
                    working: true,
                    error: null,
                    plan: null,
                    cancelRequested: false,
                    progress: { ...emptyProgress, phase: 'starting' },
                  }
                : {}),
              dialog: info.busy
                ? ('progress' as const)
                : isFirstChoice(info)
                  ? ('first' as const)
                  : info.pendingCleanup?.ask && !info.pendingCleanup.automatic
                    ? ('cleanup' as const)
                    : null,
            }
          : {}),
      }));
    } catch (error) {
      get().reportError(error);
    } finally {
      // An attached migration has no local start Promise to await. Terminal
      // events precede BusyGuard dropping, so keep blocking until info confirms
      // rollback is complete. Polling also covers a terminal event missed on attach.
      clearTimeout(attachedRefreshTimer);
      if (get().dialog === 'progress' && !get().ownsStart && get().progress.phase !== 'restarting') {
        const terminal = ['failed', 'cancelled'].includes(get().progress.phase);
        attachedRefreshTimer = setTimeout(() => void get().refresh(), terminal ? 250 : 1000);
      }
    }
  },

  openChange: async () => {
    if (!isDesktop() || get().working || get().info?.busy || get().dialog) return;
    if (get().plan) set({ dialog: 'confirm', error: null });
    else await get().chooseFolder();
  },

  chooseFolder: async () => {
    if (!isDesktop() || get().working || get().dialog === 'progress') return;
    const previous = get().dialog;
    set({ dialog: previous ?? 'choose', working: true, error: null });
    try {
      const folder = await open({ directory: true, multiple: false });
      if (typeof folder === 'string') {
        // prepare owns the busy flag while validating the selected parent folder.
        set({ working: false });
        await get().prepare(folder);
      } else {
        set({ dialog: previous });
      }
    } catch (error) {
      get().reportError(error);
      set({ dialog: previous });
    } finally {
      set({ working: false });
    }
  },

  prepare: async (folder, restoreDefault = false) => {
    if (!isDesktop() || get().working || get().dialog === 'progress') return;
    // Preparing any destination invalidates the backend's previous plan, even on failure.
    set({ working: true, error: null, plan: null });
    try {
      const plan = await invoke<StorageLocationPlan>('storage_location_prepare', { folder, restoreDefault });
      set({ plan, dialog: 'confirm' });
    } catch (error) {
      get().reportError(error);
      set({ dialog: isFirstChoice(get().info) ? 'first' : null });
    } finally {
      set({ working: false });
    }
  },

  restoreDefault: async () => {
    if (!isDesktop() || !get().info?.custom || get().dialog) return;
    set({ dialog: 'choose' });
    await get().prepare(null, true);
  },

  continueFirst: async () => {
    const { info, plan } = get();
    if (!isFirstChoice(info)) return;
    if (plan?.firstRun) set({ dialog: 'confirm' });
    else await get().prepare(info!.firstRunParent!);
  },

  stayDefault: async () => {
    if (!isDesktop() || !isFirstChoice(get().info) || get().working) return;
    set({ working: true, error: null });
    try {
      await invoke('storage_location_stay_default');
      set({ dialog: null, plan: null, info: { ...get().info!, firstRunParent: null, firstRunTarget: null } });
    } catch (error) {
      get().reportError(error);
    } finally {
      set({ working: false });
    }
  },

  close: () => {
    const { dialog, info, working } = get();
    if (working || dialog === 'progress' || dialog === 'first') return;
    if (dialog === 'cleanup') return; // Keeping data must persist the user's choice on the backend.
    set({ dialog: isFirstChoice(info) ? 'first' : null, error: null });
  },

  start: async () => {
    const { plan } = get();
    if (!isDesktop() || !plan || !get().eventsReady || get().working || get().dialog !== 'confirm') return;
    if (isStorageLocationBusy()) {
      const message = i18n.t('storageLocation.waitForTasks');
      set({ error: message });
      toast.info(message);
      return;
    }
    // Block interaction before flushing. Cancellation never interrupts a save in flight.
    set({
      dialog: 'progress',
      working: true,
      ownsStart: true,
      cancelRequested: false,
      error: null,
      progress: emptyProgress,
    });
    let started = false;
    try {
      await flushPendingDataWrites();
      if (get().cancelRequested) {
        set({ dialog: 'confirm' });
        return;
      }
      if (isStorageLocationBusy()) throw new Error(i18n.t('storageLocation.waitForTasks'));
      set({ progress: { ...emptyProgress, phase: 'starting', totalBytes: plan.existing ? 0 : plan.bytes } });
      started = true;
      await invoke('storage_location_start', { id: plan.id });
      // Success means the backend has committed the pointer and requested restart.
      set({ progress: { ...get().progress, phase: 'restarting' } });
    } catch (error) {
      const cancelled = get().cancelRequested && get().progress.phase === 'cancelled';
      if (!cancelled) get().reportError(error);
      // start resolves/rejects only after backend rollback. Never dismiss on cancel acknowledgement.
      set({ dialog: isFirstChoice(get().info) ? 'first' : null, plan: null });
    } finally {
      if (!started || get().progress.phase !== 'restarting')
        set({ working: false, ownsStart: false, cancelRequested: false });
    }
  },

  cancel: async () => {
    const { progress, dialog, cancelRequested } = get();
    if (!isDesktop() || dialog !== 'progress' || cancelRequested || cannotCancel(progress.phase)) return;
    set({ cancelRequested: true });
    // `starting` is frontend-only. Backend `ready` acknowledges that its token
    // has been reset, including when selecting an existing target without copying.
    if (!acknowledged(progress.phase)) return;
    try {
      await invoke('storage_location_cancel');
    } catch (error) {
      get().reportError(error);
      set({ cancelRequested: false });
    }
  },

  receiveProgress: (progress) => {
    if (!isDesktop() || get().dialog !== 'progress') return;
    const previous = get().progress.phase;
    set({ progress });
    if (['flushing', 'starting'].includes(previous) && get().cancelRequested && acknowledged(progress.phase)) {
      void invoke('storage_location_cancel').catch((error: unknown) => {
        get().reportError(error);
        set({ cancelRequested: false });
      });
    }
    if (!get().ownsStart && ['failed', 'cancelled'].includes(progress.phase)) {
      if (progress.phase === 'failed' && !get().error) get().reportError('Migration failed');
      void get().refresh();
    }
  },

  requestCleanup: () => {
    if (isDesktop() && get().info?.pendingCleanup && !get().working && !get().dialog) {
      set({ dialog: 'delete', error: null });
    }
  },

  cleanup: async (deleteOld) => {
    if (!isDesktop() || get().working || !['cleanup', 'delete'].includes(get().dialog ?? '')) return;
    set({ working: true, error: null });
    try {
      const info = await invoke<StorageLocationInfo>('storage_location_cleanup', { delete: deleteOld });
      set({ info, dialog: null });
    } catch (error) {
      get().reportError(error);
    } finally {
      set({ working: false });
    }
  },

  openFolder: async () => {
    if (!isDesktop()) return;
    try {
      await invoke('storage_location_open');
    } catch (error) {
      get().reportError(error);
    }
  },
}));
