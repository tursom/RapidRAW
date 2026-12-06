type Flusher = () => void | Promise<unknown>;

const flushers = new Set<Flusher>();
const pending = new Set<Promise<unknown>>();
type Failure = { error: unknown; retry?: () => Promise<unknown> };
const failures = new Map<string, Failure>();
const latest = new Map<string, number>();
let sequence = 0;

/** Keep the original Promise contract while allowing migration to await every save. */
export function trackDataWrite<T>(key: string, operation: Promise<T>, retry?: () => Promise<T>): Promise<T> {
  const revision = ++sequence;
  latest.set(key, revision);
  pending.add(operation);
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
export function registerDataFlusher(flusher: Flusher): () => void {
  flushers.add(flusher);
  return () => {
    flushers.delete(flusher);
  };
}

export async function flushPendingDataWrites(): Promise<void> {
  // Retry only failures from before this barrier, once. A disconnected disk must
  // fail this attempt instead of causing an endless retry loop.
  const retryable = [...failures];
  for (const flusher of [...flushers]) await flusher();
  // A completion callback may enqueue another save, so drain until the set is empty.
  while (pending.size > 0) await Promise.allSettled([...pending]);
  for (const [key, failure] of retryable) {
    if (failures.get(key) !== failure || !failure.retry) continue;
    const retry = failure.retry;
    await trackDataWrite(key, Promise.resolve().then(retry), retry).catch(() => {});
  }
  while (pending.size > 0) await Promise.allSettled([...pending]);
  if (failures.size > 0) {
    const [key, { error }] = failures.entries().next().value!;
    throw new Error(`Could not save ${key}: ${String(error)}`);
  }
}
