import assert from 'node:assert/strict';
import { flushPendingDataWrites, registerDataFlusher, trackDataWrite } from '../../src/utils/pendingDataWrites.ts';

let resolveSave;
const save = new Promise((resolve) => {
  resolveSave = resolve;
});
const unregister = registerDataFlusher(() => {
  trackDataWrite('test:delayed', save);
});
let flushed = false;
const flushing = flushPendingDataWrites().then(() => {
  flushed = true;
});
await Promise.resolve();
assert.equal(flushed, false, 'migration must await a save created by a flusher');
resolveSave();
await flushing;
unregister();

let rejectOld;
const old = new Promise((resolve, reject) => {
  rejectOld = reject;
});
trackDataWrite('test:revision', old);
await trackDataWrite('test:revision', Promise.resolve());
rejectOld(new Error('obsolete save failed'));
await flushPendingDataWrites();

await trackDataWrite('test:failure', Promise.reject(new Error('disk unavailable'))).catch(() => {});
await assert.rejects(
  flushPendingDataWrites(),
  /disk unavailable/,
  'a swallowed UI rejection must still block migration',
);
await trackDataWrite('test:failure', Promise.resolve());
await flushPendingDataWrites();

let available = false;
let attempts = 0;
const retrySave = () => {
  attempts += 1;
  return available ? Promise.resolve() : Promise.reject(new Error('drive offline'));
};
await trackDataWrite('test:retry', retrySave(), retrySave).catch(() => {});
await assert.rejects(flushPendingDataWrites(), /drive offline/);
assert.equal(attempts, 2, 'one failed retry per barrier, without looping');
available = true;
await flushPendingDataWrites();
assert.equal(attempts, 3, 'reconnecting retries the same snapshot without another edit');
await flushPendingDataWrites();
assert.equal(attempts, 3, 'successful retry must clear the dirty failure');

let futureHistoryFlushed = false;
const removeHistory = registerDataFlusher(() => {
  futureHistoryFlushed = true;
});
await flushPendingDataWrites();
assert.equal(futureHistoryFlushed, true);
removeHistory();
console.log(
  'Pending data-write contracts passed: wait, stale failure, current failure, reconnect retry, future history hook.',
);
