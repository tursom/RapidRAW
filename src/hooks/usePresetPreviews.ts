import { useLayoutEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Invokes, Panel, type PanelRegion, type Preset } from '../components/ui/AppProperties';
import { useEditorStore } from '../store/useEditorStore';
import { isPanelVisible, useUIStore } from '../store/useUIStore';
import { INITIAL_ADJUSTMENTS } from '../utils/adjustments';
import type { UserPreset } from './usePresets';

interface PresetPreviewsOptions {
  presets: Array<UserPreset>;
  expandedFolders: Set<string>;
  desktop: boolean;
}

type Previews = Record<string, string | null>;
type PreviewStatus = 'pending' | 'inflight' | 'done' | 'failed';

interface PreviewEntry {
  preset: Preset;
  folderId: string | null;
  status: PreviewStatus;
}

interface PreviewFlight {
  entry: PreviewEntry;
  epoch: number;
  androidSingle?: boolean;
}

const READY_DELAY_MS = 400;

function isDesktopPanelVisible() {
  const ui = useUIStore.getState();
  if (ui.activeView !== 'editor' || ui.isFullScreen) return false;
  if (!ui.isFullLayout) return ui.activePanel === Panel.Presets;
  if (!isPanelVisible(ui, Panel.Presets)) return false;

  return (Object.keys(ui.activePanels) as PanelRegion[]).some((region) => {
    const left = region.startsWith('left');
    return (
      ui.activePanels[region] === Panel.Presets &&
      ui.uiVisibility[left ? 'leftPanel' : 'rightPanel'] &&
      (left ? ui.leftPanelWidth : ui.rightPanelWidth) >= 200
    );
  });
}

// All scheduling state is imperative: dragging and observer notifications must not
// render the panel. Only a changed preview or an actual flight changes React state.
function createPreviewController(publishPreviews: (previews: Previews) => void, publishBusy: (busy: boolean) => void) {
  let mounted = false;
  let desktop = false;
  let epoch = 0;
  let path: string | null = null;
  let ready = false;
  let historyRevision = -1;
  let readyAfter = 0;
  let imageUnavailable = false;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let busy = false;
  let previews: Previews = {};
  let entries = new Map<string, PreviewEntry>();
  let expandedFolders = new Set<string>();
  // A handler may request a newly saved preset before React commits its list.
  // Keep that request pending until the exact returned object appears in props.
  const requested = new Map<string, Preset>();
  const cards = new Map<string, HTMLElement>();
  const cardIds = new Map<Element, string>();
  const visible = new Set<string>();
  let scrollRoot: HTMLElement | null = null;
  let observer: IntersectionObserver | null = null;
  let flight: PreviewFlight | null = null;
  // Legacy Android single refreshes start immediately, alongside the batch.
  // Retain the latest token until commit so a precommit result survives reconciliation.
  const androidSingles = new Map<string, PreviewFlight>();
  const androidFlights = new Set<PreviewFlight>();

  function setBusy(value: boolean) {
    value ||= !desktop && androidFlights.size > 0;
    if (!mounted || busy === value) return;
    busy = value;
    publishBusy(value);
  }

  function clearTimer() {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  }

  function revoke(url: string | null | undefined) {
    if (url) URL.revokeObjectURL(url);
  }

  function removePreviews(ids: Iterable<string>) {
    let next: Previews | null = null;
    for (const id of ids) {
      if (!Object.prototype.hasOwnProperty.call(previews, id)) continue;
      if (!next) next = { ...previews };
      revoke(next[id]);
      delete next[id];
    }
    if (next) {
      previews = next;
      if (mounted) publishPreviews(previews);
    }
  }

  function invalidate() {
    epoch++;
    androidSingles.clear();
    imageUnavailable = false;
    clearTimer();
    removePreviews(Object.keys(previews));
    for (const [id, entry] of entries) {
      // Replace, rather than mutate, so an older flight cannot publish its result.
      entries.set(id, { ...entry, status: 'pending' });
    }
    readyAfter = desktop && ready ? Date.now() + READY_DELAY_MS : 0;
    // Keep flight occupied until invoke settles; invalidation is not cancellation.
  }

  function isCurrent(current: PreviewFlight) {
    return (
      mounted &&
      ready &&
      current.epoch === epoch &&
      (current.androidSingle
        ? androidSingles.get(current.entry.preset.id) === current
        : entries.get(current.entry.preset.id) === current.entry &&
          !requested.has(current.entry.preset.id) &&
          (desktop || !androidSingles.has(current.entry.preset.id)))
    );
  }

  async function generate(current: PreviewFlight) {
    const { entry } = current;
    try {
      const imageData = await invoke<Uint8Array>(Invokes.GeneratePresetPreview, {
        jsAdjustments: { ...INITIAL_ADJUSTMENTS, ...entry.preset.adjustments },
      });
      if (!isCurrent(current)) return;

      const url = URL.createObjectURL(new Blob([new Uint8Array(imageData)], { type: 'image/jpeg' }));
      revoke(previews[entry.preset.id]);
      previews = { ...previews, [entry.preset.id]: url };
      entry.status = 'done';
      publishPreviews(previews);
    } catch (error) {
      if (!isCurrent(current)) return;
      const message = String(error);
      const unavailable = message.includes('No original image loaded') || message.includes('cancelled');
      if (current.androidSingle) {
        entry.status = 'failed';
        // Legacy single failures do not stop the independent batch queue.
        if (unavailable) return;
        revoke(previews[entry.preset.id]);
      }
      // Null is a display value, not a cache miss. Failed entries stay terminal
      // for this version until explicitly requested or a new image epoch begins.
      entry.status = 'failed';
      previews = { ...previews, [entry.preset.id]: null };
      publishPreviews(previews);
      if (unavailable) {
        imageUnavailable = true;
      } else {
        console.error(`Failed to generate preview for preset ${entry.preset.name}:`, error);
      }
    } finally {
      if (current.androidSingle) androidFlights.delete(current);
      if (flight === current) flight = null;
      if (mounted) pump();
    }
  }

  function pump() {
    if (!mounted) return;
    if (flight) {
      setBusy(true);
      return;
    }
    if (
      !path ||
      !ready ||
      imageUnavailable ||
      (desktop && (!isDesktopPanelVisible() || useEditorStore.getState().isSliderDragging))
    ) {
      clearTimer();
      setBusy(false);
      return;
    }
    const delay = readyAfter - Date.now();
    if (desktop && delay > 0) {
      if (timer === null) {
        timer = setTimeout(() => {
          timer = null;
          pump();
        }, delay);
      }
      setBusy(false);
      return;
    }

    for (const [id, entry] of entries) {
      if (
        entry.status !== 'pending' ||
        requested.has(id) ||
        (entry.folderId !== null && !expandedFolders.has(entry.folderId)) ||
        (desktop && !visible.has(id))
      ) {
        continue;
      }
      entry.status = 'inflight';
      const current = { entry, epoch };
      flight = current;
      setBusy(true);
      void generate(current);
      return;
    }
    setBusy(false);
  }

  function resetObserver() {
    observer?.disconnect();
    observer = null;
    visible.clear();
    if (!mounted || !desktop || !scrollRoot || typeof IntersectionObserver === 'undefined') return;

    const nextObserver = new IntersectionObserver(
      (notifications) => {
        if (!mounted || observer !== nextObserver) return;
        for (const notification of notifications) {
          const id = cardIds.get(notification.target);
          if (id === undefined) continue;
          if (notification.isIntersecting && notification.intersectionRatio > 0) visible.add(id);
          else visible.delete(id);
        }
        pump();
      },
      // A zero-area edge touch can already be isIntersecting. The positive
      // threshold also notifies when that card first gains visible area.
      { root: scrollRoot, rootMargin: '0px', threshold: [0, Number.EPSILON] },
    );
    observer = nextObserver;
    for (const node of cards.values()) observer.observe(node);
  }

  function syncEditor() {
    const editor = useEditorStore.getState();
    const nextPath = editor.selectedImage?.path ?? null;
    const nextReady = !!editor.selectedImage?.isReady;
    // A transient native failure pauses this image only until the next ready
    // editor sync. Keep the failed card terminal; let other pending cards resume.
    if (desktop && nextReady) imageUnavailable = false;
    if (nextPath !== path || nextReady !== ready || (desktop && historyRevision !== editor.historyRevision)) {
      path = nextPath;
      ready = nextReady;
      historyRevision = editor.historyRevision;
      invalidate();
    }
  }

  return {
    mount() {
      mounted = true;
      syncEditor();
      resetObserver();
      // Publish a cleared snapshot on a StrictMode effect remount as well.
      publishPreviews(previews);
      busy = !!flight || (!desktop && androidFlights.size > 0);
      publishBusy(busy);
      const unsubscribeEditor = useEditorStore.subscribe((state, previous) => {
        if (
          state.selectedImage?.path === previous.selectedImage?.path &&
          state.selectedImage?.isReady === previous.selectedImage?.isReady &&
          (!desktop || state.historyRevision === previous.historyRevision) &&
          (!desktop || state.isSliderDragging === previous.isSliderDragging) &&
          !(desktop && imageUnavailable)
        ) {
          return;
        }
        syncEditor();
        pump();
      });
      const unsubscribeUI = useUIStore.subscribe((state, previous) => {
        if (
          desktop &&
          (state.activeView !== previous.activeView ||
            state.isFullScreen !== previous.isFullScreen ||
            state.isFullLayout !== previous.isFullLayout ||
            state.activePanel !== previous.activePanel ||
            state.activePanels !== previous.activePanels ||
            state.uiVisibility !== previous.uiVisibility ||
            state.leftPanelWidth !== previous.leftPanelWidth ||
            state.rightPanelWidth !== previous.rightPanelWidth)
        ) {
          pump();
        }
      });
      pump();
      return () => {
        mounted = false;
        unsubscribeEditor();
        unsubscribeUI();
        invalidate();
        observer?.disconnect();
        observer = null;
        visible.clear();
        requested.clear();
      };
    },

    configure(options: PresetPreviewsOptions) {
      const modeChanged = desktop !== options.desktop;
      desktop = options.desktop;
      expandedFolders = new Set(options.expandedFolders);
      const next = new Map<string, PreviewEntry>();
      const add = (preset: Preset, folderId: string | null) => {
        const previous = entries.get(preset.id);
        const single = !desktop ? androidSingles.get(preset.id) : undefined;
        if (single?.entry.preset === preset) {
          single.entry.folderId = folderId;
          next.set(preset.id, single.entry);
        } else if (previous?.preset === preset) {
          previous.folderId = folderId;
          next.set(preset.id, previous);
        } else {
          androidSingles.delete(preset.id);
          next.set(preset.id, { preset, folderId, status: 'pending' });
        }
        if (requested.get(preset.id) === preset || previous?.preset !== preset) requested.delete(preset.id);
      };
      // Match legacy batch priority: all root presets, then expanded folders.
      for (const item of options.presets) {
        if (item.preset) add(item.preset, null);
      }
      if (!desktop) {
        for (const folderId of expandedFolders) {
          const folder = options.presets.find((item) => item.folder?.id === folderId)?.folder;
          if (folder) {
            for (const preset of folder.children as Preset[]) add(preset, folderId);
          }
        }
      }
      for (const item of options.presets) {
        if (!item.folder) continue;
        if (!desktop && expandedFolders.has(item.folder.id ?? '')) continue;
        for (const preset of item.folder.children as Preset[]) add(preset, item.folder.id ?? null);
      }
      const obsolete = new Set([...entries.keys()].filter((id) => next.get(id)?.preset !== entries.get(id)?.preset));
      for (const id of androidSingles.keys()) {
        if (!next.has(id)) {
          androidSingles.delete(id);
          obsolete.add(id);
        }
      }
      entries = next;
      removePreviews(
        [...obsolete].filter((id) => desktop || !next.has(id) || next.get(id) !== androidSingles.get(id)?.entry),
      );
      for (const id of requested.keys()) {
        // A request for a brand-new preset may precede its first committed list.
        // Existing deleted entries, however, must not retain pending versions.
        if (!entries.has(id) && obsolete.has(id)) requested.delete(id);
      }
      if (modeChanged) {
        syncEditor();
        invalidate();
        resetObserver();
      }
      pump();
    },

    registerCard(id: string, node: HTMLElement | null) {
      const previous = cards.get(id);
      if (previous === node || (!previous && !node)) return;
      if (previous) {
        observer?.unobserve(previous);
        cardIds.delete(previous);
        cards.delete(id);
      }
      visible.delete(id);
      if (node) {
        cards.set(id, node);
        cardIds.set(node, id);
        observer?.observe(node);
      }
    },

    setScrollRoot(node: HTMLElement | null) {
      if (scrollRoot === node) return;
      scrollRoot = node;
      resetObserver();
      pump();
    },

    requestPreview(preset: Preset) {
      if (!mounted) return;
      const previous = entries.get(preset.id);
      if (!desktop) {
        if (!ready) return;
        const entry: PreviewEntry = { preset, folderId: previous?.folderId ?? null, status: 'inflight' };
        const current: PreviewFlight = { entry, epoch, androidSingle: true };
        androidSingles.set(preset.id, current);
        androidFlights.add(current);
        if (previous?.preset === preset) entries.set(preset.id, entry);
        setBusy(true);
        return generate(current);
      }
      removePreviews([preset.id]);
      if (previous?.preset === preset) {
        entries.set(preset.id, { ...previous, status: 'pending' });
        requested.delete(preset.id);
      } else {
        requested.set(preset.id, preset);
      }
      pump();
    },

    invalidateAll() {
      if (!mounted) return;
      invalidate();
      pump();
    },
  };
}

/**
 * Desktop previews need both the actual scrolling container and registered cards.
 * Android ignores those registrations and generates all roots/expanded folders.
 * Desktop requestPreview queues a refresh behind all scheduling gates. Android
 * retains the legacy immediate single refresh, which may overlap its batch queue.
 */
export function usePresetPreviews(options: PresetPreviewsOptions) {
  const [previews, setPreviews] = useState<Previews>({});
  const [isGeneratingPreviews, setIsGeneratingPreviews] = useState(false);
  const controllerRef = useRef<ReturnType<typeof createPreviewController> | null>(null);
  if (!controllerRef.current) controllerRef.current = createPreviewController(setPreviews, setIsGeneratingPreviews);
  const controller = controllerRef.current;

  useLayoutEffect(() => controller.mount(), [controller]);
  useLayoutEffect(() => {
    controller.configure(options);
  }, [controller, options.presets, options.expandedFolders, options.desktop]);

  return {
    previews,
    isGeneratingPreviews,
    registerCard: controller.registerCard,
    setScrollRoot: controller.setScrollRoot,
    requestPreview: controller.requestPreview,
    invalidateAll: controller.invalidateAll,
  };
}
