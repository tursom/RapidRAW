interface PresetAiReader {
  path: string;
  ownedIds: ReadonlySet<string>;
  isCurrent(): boolean;
  changed(): void;
  saved(): void;
}

let reader: PresetAiReader | null = null;

export function registerPresetAiReader(next: PresetAiReader): () => void {
  reader = next;
  return () => {
    if (reader === next) reader = null;
  };
}

// The event carries no request identity. Owned payloads are notifications, never result data.
export function filterPresetAiResults<T>(path: string, subMasks: Record<string, T>) {
  const current = reader;
  if (!current || current.path !== path || !current.isCurrent()) {
    return { subMasks, intercepted: false, notify: () => {} };
  }
  const entries = Object.entries(subMasks);
  const remaining = entries.filter(([id]) => !current.ownedIds.has(id));
  const intercepted = remaining.length !== entries.length;
  return {
    subMasks: intercepted ? Object.fromEntries(remaining) : subMasks,
    intercepted,
    notify: () => {
      if (intercepted && reader === current && current.isCurrent()) current.changed();
    },
  };
}

export function notifyPresetAiSaveCompleted(path: string): void {
  if (reader?.path === path && reader.isCurrent()) reader.saved();
}
