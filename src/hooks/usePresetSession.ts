import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useTranslation } from 'react-i18next';
import { Invokes, Preset } from '../components/ui/AppProperties';
import { useEditorStore } from '../store/useEditorStore';
import { ADJUSTMENT_GROUPS, Adjustments, INITIAL_ADJUSTMENTS, MaskContainer } from '../utils/adjustments';
import { isHistoryMode } from '../utils/appMode';
import { hasAiSubMasks, mergeAiMaskResults, stripAiMaskResults } from '../utils/maskUtils';
import { debouncedSave, useEditorActions } from './useEditorActions';
import { registerPresetAiReader } from '../utils/presetAiNotifications';

const evaluateCurveY = (curve: Array<{ x: number; y: number }>, targetX: number): number => {
  const len = curve.length;
  if (len === 1) return curve[0].y;
  if (targetX <= curve[0].x) return curve[0].y;
  if (targetX >= curve[len - 1].x) return curve[len - 1].y;

  for (let i = 0; i < len - 1; i++) {
    const p2 = curve[i + 1];
    if (targetX <= p2.x) {
      const p1 = curve[i];
      const range = p2.x - p1.x;
      return range === 0 ? p1.y : p1.y + ((targetX - p1.x) / range) * (p2.y - p1.y);
    }
  }
  return targetX;
};

type AdjustmentObject = Record<string, unknown>;

const mixAdjustments = (
  presetObj: AdjustmentObject,
  intensity: number,
  initialObj: AdjustmentObject = INITIAL_ADJUSTMENTS,
): AdjustmentObject => {
  const fraction = intensity / 100;

  if (fraction === 1) return { ...presetObj };

  const result: AdjustmentObject = {};
  const keys = Object.keys(presetObj);

  for (let i = 0; i < keys.length; i++) {
    const key = keys[i];
    const presetVal = presetObj[key];
    const initialVal = initialObj[key] !== undefined ? initialObj[key] : (INITIAL_ADJUSTMENTS as AdjustmentObject)[key];

    if (fraction === 0) {
      result[key] = initialVal;
    } else if (typeof presetVal === 'number') {
      result[key] = typeof initialVal === 'number' ? initialVal + (presetVal - initialVal) * fraction : presetVal;
    } else if (Array.isArray(presetVal)) {
      if (!Array.isArray(initialVal)) {
        result[key] = fraction > 0 ? presetVal : initialVal;
        continue;
      }

      if (presetVal.length > 0 && presetVal[0].x !== undefined && presetVal[0].y !== undefined) {
        const xVals: number[] = [];
        let p1 = 0,
          p2 = 0;
        const len1 = initialVal.length,
          len2 = presetVal.length;

        while (p1 < len1 && p2 < len2) {
          const x1 = initialVal[p1].x,
            x2 = presetVal[p2].x;
          if (x1 < x2) {
            xVals.push(x1);
            p1++;
          } else if (x1 > x2) {
            xVals.push(x2);
            p2++;
          } else {
            xVals.push(x1);
            p1++;
            p2++;
          }
        }
        while (p1 < len1) xVals.push(initialVal[p1++].x);
        while (p2 < len2) xVals.push(presetVal[p2++].x);

        const newCurve = new Array(xVals.length);

        for (let j = 0; j < xVals.length; j++) {
          const x = xVals[j];
          const yInit = evaluateCurveY(initialVal, x);
          const yPreset = evaluateCurveY(presetVal, x);
          const yInterp = yInit + (yPreset - yInit) * fraction;

          newCurve[j] = {
            x,
            y: yInterp < 0 ? 0 : yInterp > 255 ? 255 : yInterp,
          };
        }
        result[key] = newCurve;
      } else {
        result[key] = fraction > 0 ? presetVal : initialVal;
      }
    } else if (presetVal !== null && typeof presetVal === 'object') {
      result[key] = mixAdjustments(presetVal as AdjustmentObject, intensity, (initialVal || {}) as AdjustmentObject);
    } else {
      result[key] = fraction > 0 ? presetVal : initialVal;
    }
  }
  return result;
};

const AI_RESULT_KEYS = [
  'maskDataBase64',
  'mask_data_base64',
  'aiSource',
  'rotation',
  'flipHorizontal',
  'flipVertical',
  'orientationSteps',
];
const SUBJECT_RESULT_KEYS = ['startX', 'startY', 'endX', 'endY', 'boxSpaceWidth', 'boxSpaceHeight'];
const GEOMETRY_KEYS = ADJUSTMENT_GROUPS.geometry.flatMap((group) => group.keys);

function sameRecipe(left: unknown, right: unknown): boolean {
  if (left === right) return true;
  if (!left || !right || typeof left !== 'object' || typeof right !== 'object') return false;
  if (Array.isArray(left) !== Array.isArray(right)) return false;
  const a = left as AdjustmentObject;
  const b = right as AdjustmentObject;
  const keys = Object.keys(a).filter((key) => a[key] !== undefined);
  return (
    keys.length === Object.keys(b).filter((key) => b[key] !== undefined).length &&
    keys.every((key) => Object.hasOwn(b, key) && sameRecipe(a[key], b[key]))
  );
}

function sameSubjectBox(expected: AdjustmentObject, stored: AdjustmentObject): boolean {
  const coords = SUBJECT_RESULT_KEYS.slice(0, 4);
  if (!coords.every((key) => typeof expected[key] === 'number' && typeof stored[key] === 'number')) {
    return SUBJECT_RESULT_KEYS.every((key) => sameRecipe(expected[key], stored[key]));
  }
  const width = Number(expected.boxSpaceWidth);
  const height = Number(expected.boxSpaceHeight);
  const hasTargetSpace = typeof stored.boxSpaceWidth === 'number' && typeof stored.boxSpaceHeight === 'number';
  const scaleX = width > 0 && height > 0 && hasTargetSpace ? Number(stored.boxSpaceWidth) / width : 1;
  const scaleY = width > 0 && height > 0 && hasTargetSpace ? Number(stored.boxSpaceHeight) / height : 1;
  return coords.every(
    (key, index) => Math.abs(Number(expected[key]) * (index % 2 ? scaleY : scaleX) - Number(stored[key])) < 0.5,
  );
}

function inputParameters(parameters: AdjustmentObject, subject: boolean): AdjustmentObject {
  const excluded = subject ? [...AI_RESULT_KEYS, ...SUBJECT_RESULT_KEYS] : AI_RESULT_KEYS;
  return Object.fromEntries(Object.entries(parameters).filter(([key]) => !excluded.includes(key)));
}

function readbackMasks(current: Adjustments, stored: Partial<Adjustments> | undefined, ownedIds: ReadonlySet<string>) {
  const unchanged = { masks: current.masks, resolvedIds: [] as string[], mismatch: true };
  if (
    !stored?.masks ||
    !GEOMETRY_KEYS.every((key) =>
      sameRecipe(current[key], stored[key] === undefined ? INITIAL_ADJUSTMENTS[key] : stored[key]),
    ) ||
    current.masks.length !== stored.masks.length
  )
    return unchanged;

  // Validate the whole current mask recipe before considering any returned result.
  for (let i = 0; i < current.masks.length; i++) {
    const { subMasks: expected, ...container } = current.masks[i];
    const { subMasks: actual, ...storedContainer } = stored.masks[i];
    if (!sameRecipe(container, storedContainer) || expected.length !== actual.length) return unchanged;
    for (let j = 0; j < expected.length; j++) {
      const { parameters: expectedParams = {}, ...recipe } = expected[j];
      const { parameters: storedParams = {}, ...storedRecipe } = actual[j];
      if (!sameRecipe(recipe, storedRecipe)) return unchanged;
      if (!ownedIds.has(expected[j].id)) {
        if (!sameRecipe(expectedParams, storedParams)) return unchanged;
      } else {
        const subject = expected[j].type === 'ai-subject';
        if (
          !sameRecipe(inputParameters(expectedParams, subject), inputParameters(storedParams, subject)) ||
          (subject && !sameSubjectBox(expectedParams, storedParams))
        )
          return unchanged;
      }
    }
  }

  let mismatch = false;
  const resolvedIds: string[] = [];
  const masks = current.masks.map((container, i) => ({
    ...container,
    subMasks: container.subMasks.map((subMask, j) => {
      if (!ownedIds.has(subMask.id) || subMask.parameters?.maskDataBase64) return subMask;
      const parameters = stored.masks![i].subMasks[j].parameters as AdjustmentObject | undefined;
      if (!parameters?.maskDataBase64) return subMask;
      // LoadMetadata reconciles against the current file; never compare to the preset's source stamp.
      // The result's transform describes its own mask space; cached masks may precede a global rotation.
      if (
        typeof parameters.maskDataBase64 !== 'string' ||
        typeof parameters.aiSource !== 'string' ||
        !parameters.aiSource ||
        typeof (parameters.rotation ?? 0) !== 'number' ||
        !Number.isFinite(parameters.rotation ?? 0) ||
        typeof (parameters.flipHorizontal ?? false) !== 'boolean' ||
        typeof (parameters.flipVertical ?? false) !== 'boolean' ||
        !Number.isInteger(parameters.orientationSteps ?? 0) ||
        Number(parameters.orientationSteps ?? 0) < 0 ||
        Number(parameters.orientationSteps ?? 0) > 255
      ) {
        mismatch = true;
        return subMask;
      }
      const keys = subMask.type === 'ai-subject' ? [...AI_RESULT_KEYS, ...SUBJECT_RESULT_KEYS] : AI_RESULT_KEYS;
      const result = Object.fromEntries(
        keys
          .filter((key) => key !== 'mask_data_base64' && parameters[key] !== undefined)
          .map((key) => [key, parameters[key]]),
      );
      resolvedIds.push(subMask.id);
      return { ...subMask, parameters: { ...subMask.parameters, ...result } };
    }),
  }));
  return { masks: resolvedIds.length ? masks : current.masks, resolvedIds, mismatch };
}

interface PresetSession {
  presetId: string;
  base: Adjustments;
  path: string | undefined;
  historyRevision: number;
  generation: number;
  request: number;
  masks: Array<MaskContainer>;
  hiddenMasks: Array<MaskContainer> | null;
  ownedIds: ReadonlySet<string>;
  stopNotifications?: () => void;
  readback?: { changed(): void; saved(): void };
}

interface PresetSessionState {
  activePresetId: string | null;
  baseAdjustments: Adjustments | null;
  presetIntensity: number;
}

const EMPTY_SESSION: PresetSessionState = {
  activePresetId: null,
  baseAdjustments: null,
  presetIntensity: 100,
};

export function usePresetSession({ desktop = isHistoryMode() }: { desktop?: boolean } = {}) {
  const { t } = useTranslation();
  const { setAdjustments } = useEditorActions();
  // Preserve Android's current-render base without subscribing desktop renders to adjustments.
  const legacyAdjustments = useEditorStore((state) => (desktop ? null : state.adjustments));
  const [view, setView] = useState<PresetSessionState>(EMPTY_SESSION);
  const sessionRef = useRef<PresetSession | null>(null);
  const generationRef = useRef(0);
  const ownAdjustmentWrite = useRef<Adjustments | null>(null);

  const isCurrentSession = useCallback((session: PresetSession) => {
    const state = useEditorStore.getState();
    return (
      sessionRef.current === session &&
      generationRef.current === session.generation &&
      state.selectedImage?.isReady &&
      state.selectedImage.path === session.path &&
      state.historyRevision === session.historyRevision &&
      state.adjustments.masks === session.masks
    );
  }, []);

  const invalidate = useCallback(() => {
    generationRef.current++;
    if (!sessionRef.current) return;
    sessionRef.current.stopNotifications?.();
    sessionRef.current.readback = undefined;
    sessionRef.current = null;
    setView(EMPTY_SESSION);
  }, []);

  useEffect(() => {
    const unsubscribe = useEditorStore.subscribe((state, previous) => {
      const pathChanged = state.selectedImage?.path !== previous.selectedImage?.path;
      const becameUnready = previous.selectedImage?.isReady && !state.selectedImage?.isReady;
      if (desktop) {
        if (
          pathChanged ||
          becameUnready ||
          state.historyRevision !== previous.historyRevision ||
          (state.adjustments !== previous.adjustments && state.adjustments !== ownAdjustmentWrite.current)
        ) {
          invalidate();
        }
      } else if (pathChanged || becameUnready) {
        invalidate();
      }
    });
    return () => {
      unsubscribe();
      generationRef.current++;
      sessionRef.current?.stopNotifications?.();
      if (sessionRef.current) sessionRef.current.readback = undefined;
      sessionRef.current = null;
    };
  }, [desktop, invalidate]);

  const writeAdjustments = useCallback(
    (adjustments: Adjustments, label?: string) => {
      // Match the actual reference so a nested, unrelated store write is still external.
      ownAdjustmentWrite.current = adjustments;
      try {
        setAdjustments(() => adjustments, label);
      } finally {
        ownAdjustmentWrite.current = null;
      }
    },
    [setAdjustments],
  );

  const resolvePresetAiMasks = useCallback(
    (session: PresetSession, presetMasks: Array<MaskContainer>) => {
      const path = useEditorStore.getState().selectedImage?.path;
      if (!path) return;
      const request = ++session.request;
      if (!desktop) {
        // Preserve Android's original immediate read and path-only completion guard.
        debouncedSave.flush();
        invoke(Invokes.ApplyAdjustmentsToPaths, { paths: [path], adjustments: { masks: presetMasks } })
          .then(() => invoke<{ adjustments?: Partial<Adjustments> }>(Invokes.LoadMetadata, { path }))
          .then((meta) => {
            if (!meta?.adjustments?.masks || useEditorStore.getState().selectedImage?.path !== path) return;
            useEditorStore.getState().setEditor((state) => ({
              adjustments: {
                ...state.adjustments,
                masks: mergeAiMaskResults(state.adjustments.masks || [], meta.adjustments!.masks!),
              },
            }));
          })
          .catch((err) => console.error('Failed to resolve preset AI masks:', err));
        return;
      }

      const isCurrent = () => session.request === request && isCurrentSession(session);
      const missing = () => hasAiSubMasks(session.masks, true);
      let applying = true;
      let reading = false;
      let dirty = 0;
      let saves = 0;
      let waitingForSave = false;
      const read = async () => {
        if (applying || reading || !isCurrent() || !missing()) return;
        reading = true;
        const seenDirty = dirty;
        const seenSaves = saves;
        try {
          const meta = await invoke<{ adjustments?: Partial<Adjustments> }>(Invokes.LoadMetadata, { path });
          if (!isCurrent()) return;
          const state = useEditorStore.getState();
          const result = readbackMasks(state.adjustments, meta?.adjustments, session.ownedIds);
          waitingForSave = result.mismatch;
          if (result.resolvedIds.length) {
            const adjustments = { ...state.adjustments, masks: result.masks };
            session.masks = result.masks;
            ownAdjustmentWrite.current = adjustments;
            try {
              state.setEditor({ adjustments });
            } finally {
              ownAdjustmentWrite.current = null;
            }
            if (isCurrent()) result.resolvedIds.forEach((id) => state.patchesSentToBackend.delete(id));
          }
          // A real save can complete while this read still holds an older snapshot.
          if (waitingForSave && saves !== seenSaves) dirty++;
        } catch (err) {
          console.error('Failed to read preset AI masks:', err);
        } finally {
          reading = false;
          if (isCurrent() && missing() && dirty !== seenDirty) void read();
        }
      };
      session.readback = {
        changed: () => {
          if (!isCurrent() || !missing()) return;
          dirty++;
          void read();
        },
        saved: () => {
          if (!isCurrent() || !missing()) return;
          saves++;
          if (waitingForSave) {
            dirty++;
            void read();
          }
        },
      };

      // Preserve flush -> native apply -> first read. Later notifications only coalesce reads.
      debouncedSave.flush();
      if (!isCurrent()) return;
      invoke(Invokes.ApplyAdjustmentsToPaths, { paths: [path], adjustments: { masks: presetMasks } })
        .then(() => {
          applying = false;
          if (isCurrent()) void read();
        })
        .catch((err) => {
          if (session.request === request) session.readback = undefined;
          console.error('Failed to resolve preset AI masks:', err);
        });
    },
    [desktop, isCurrentSession],
  );

  const applyPreset = useCallback(
    (preset: Preset) => {
      const state = useEditorStore.getState();
      if (desktop && !state.selectedImage?.isReady) return;

      const previousSession = sessionRef.current;
      if (previousSession?.presetId === preset.id) {
        const base = previousSession.base;
        invalidate();
        writeAdjustments({ ...state.adjustments, ...base });
        return;
      }

      const presetMasks = preset.adjustments.masks || [];
      const hasAiMasks = hasAiSubMasks(presetMasks);
      const adjustments = {
        ...state.adjustments,
        ...preset.adjustments,
        ...(hasAiMasks ? { masks: stripAiMaskResults(presetMasks) } : {}),
      };
      const session: PresetSession = {
        presetId: preset.id,
        base: desktop ? state.adjustments : (legacyAdjustments ?? state.adjustments),
        path: state.selectedImage?.path,
        historyRevision: state.historyRevision,
        generation: ++generationRef.current,
        request: 0,
        masks: adjustments.masks,
        hiddenMasks: null,
        ownedIds: new Set(
          presetMasks.flatMap((container) =>
            container.subMasks
              .filter((subMask) => hasAiSubMasks([{ ...container, subMasks: [subMask] }]))
              .map((subMask) => subMask.id),
          ),
        ),
      };
      previousSession?.stopNotifications?.();
      if (previousSession) previousSession.readback = undefined;
      sessionRef.current = session;
      if (desktop && session.path && session.ownedIds.size) {
        session.stopNotifications = registerPresetAiReader({
          path: session.path,
          ownedIds: session.ownedIds,
          isCurrent: () => !!isCurrentSession(session),
          changed: () => session.readback?.changed(),
          saved: () => session.readback?.saved(),
        });
      }
      setView({ activePresetId: preset.id, baseAdjustments: session.base, presetIntensity: 100 });

      if (hasAiMasks && !desktop) resolvePresetAiMasks(session, presetMasks);
      writeAdjustments(adjustments, `${t('editor.presets.types.preset')}: ${preset.name}`);
      // Install the masks before capturing their reference for the desktop completion guard.
      if (hasAiMasks && desktop && sessionRef.current === session) resolvePresetAiMasks(session, presetMasks);
    },
    [desktop, legacyAdjustments, invalidate, isCurrentSession, resolvePresetAiMasks, t, writeAdjustments],
  );

  const changeIntensity = useCallback(
    (preset: Preset, intensity: number) => {
      const state = useEditorStore.getState();
      if (desktop && !state.selectedImage?.isReady) return;
      const session = sessionRef.current;
      if (!session || session.presetId !== preset.id) return;

      setView((previous) => ({ ...previous, presetIntensity: intensity }));
      const { masks: presetMasks, ...presetAdjustments } = preset.adjustments;
      const mixed = mixAdjustments(presetAdjustments, intensity);
      let resolveMasks = false;

      if (presetMasks !== undefined) {
        const currentMasks = state.adjustments.masks;
        if (intensity === 0) {
          if (currentMasks?.length) session.hiddenMasks = currentMasks;
          mixed.masks = INITIAL_ADJUSTMENTS.masks;
          session.request++;
          session.readback = undefined;
        } else if (session.hiddenMasks || !currentMasks?.length) {
          const restoredMasks = session.hiddenMasks || stripAiMaskResults(presetMasks);
          session.hiddenMasks = null;
          resolveMasks = hasAiSubMasks(restoredMasks, true);
          mixed.masks = restoredMasks;
        }
      }

      const adjustments = { ...state.adjustments, ...mixed };
      session.masks = adjustments.masks;
      if (resolveMasks && !desktop) resolvePresetAiMasks(session, presetMasks!);
      writeAdjustments(adjustments);
      if (resolveMasks && desktop && sessionRef.current === session) resolvePresetAiMasks(session, presetMasks!);
    },
    [desktop, resolvePresetAiMasks, writeAdjustments],
  );

  return { ...view, applyPreset, changeIntensity, clear: invalidate, invalidate };
}
