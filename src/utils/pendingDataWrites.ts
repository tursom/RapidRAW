type Flusher = () => void | Promise<unknown>;

type Scope = 'edits' | 'all';
const flushers = new Map<Flusher, Scope>();
const pending = new Map<Promise<unknown>, string>();
type Failure = { error: unknown; retry?: () => Promise<unknown> };
const failures = new Map<string, Failure>();
const latest = new Map<string, number>();
let sequence = 0;

/** Keep the original Promise contract while allowing migration to await every save. */
export function trackDataWrite<T>(key: string, operation: Promise<T>, retry?: () => Promise<T>): Promise<T> {
  const revision = ++sequence;
  latest.set(key, revision);
  pending.set(operation, key);
  void operation.then(
    () => {
      if (latest.get(key) === revision) failures.delete(key);
      pending.delete(operation);
    },
    (error: unknown) => {
      if (latest.get(key) === revision) failures.set(key, { error, retry });
      pending.delete(operation);
    },
  );
  return operation;
}

/** Register every queue stage, including work that has not reached a debounce yet. */
export function registerDataFlusher(flusher: Flusher, scope: Scope = 'all'): () => void {
  flushers.set(flusher, scope);
  return () => {
    flushers.delete(flusher);
  };
}

/** File operations need the same failure/retry barrier as migration, without saving unrelated workspace settings. */
export async function flushPendingDataWrites(scope: Scope = 'all'): Promise<void> {
  const matches = (key: string) => scope === 'all' || key.startsWith('adjustments:') || key.startsWith('auto-sync:');
  const drain = async () => {
    // Completing one save can enqueue another.
    while (pending.size) {
      const writes = [...pending].filter(([, key]) => matches(key)).map(([operation]) => operation);
      if (!writes.length) break;
      await Promise.allSettled(writes);
    }
  };
  // Retry only failures from before this barrier, once. A disconnected disk must
  // fail this attempt instead of causing an endless retry loop.
  const retryable = [...failures].filter(([key]) => matches(key));
  for (const [flusher, kind] of [...flushers]) {
    if (scope === 'all' || kind === scope) await flusher();
  }
  await drain();
  for (const [key, failure] of retryable) {
    if (failures.get(key) !== failure || !failure.retry) continue;
    const retry = failure.retry;
    await trackDataWrite(key, Promise.resolve().then(retry), retry).catch(() => {});
  }
  await drain();
  for (const [key, { error }] of failures) {
    if (matches(key)) throw new Error(`Could not save ${key}: ${String(error)}`);
  }
}
