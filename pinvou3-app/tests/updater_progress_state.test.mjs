import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const updaterSource = fs.readFileSync(
  path.join(here, '..', 'src', 'platform', 'tauri', 'bridge', 'updater.js'),
  'utf8',
);

function loadUpdaterFeature(options = {}) {
  const listeners = new Map();
  const timers = new Map();
  let nextTimerId = 1;
  const root = {
    __PINVOU_TAURI_BRIDGE_FEATURES__: {},
    setTimeout(callback, delay) {
      const id = nextTimerId++;
      timers.set(id, { callback, delay });
      return id;
    },
    clearTimeout(id) {
      timers.delete(id);
    },
  };
  vm.runInNewContext(updaterSource, { window: root });

  const state = {
    updateProgress: 0,
    updateDownloading: true,
    updateCancelling: false,
    updateInfo: { available: true, platform: 'windows' },
    sessions: [],
    ...options.state,
  };
  const notifications = [];
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__.updater;
  const updater = factory({
    state,
    notify() {
      notifications.push(state.updateProgress);
    },
    invoke(command, args) {
      return options.invoke ? options.invoke(command, args) : Promise.resolve(null);
    },
    listen(name, callback) {
      listeners.set(name, callback);
    },
    refreshHistoryList() {
      return Promise.resolve();
    },
    getBuffer() {},
    bt(key) {
      return key;
    },
  });

  return {
    updater,
    state,
    notifications,
    emitProgress(downloaded, total) {
      listeners.get('update:progress')({ payload: { downloaded, total } });
    },
    flushTimers() {
      const callbacks = [...timers.values()].map(timer => timer.callback);
      timers.clear();
      for (const callback of callbacks) callback();
    },
    pendingTimerDelays() {
      return [...timers.values()].map(timer => timer.delay);
    },
    pendingTimerCount() {
      return timers.size;
    },
  };
}

test('update progress coalesces burst events before notifying the React tree', () => {
  const runtime = loadUpdaterFeature();

  for (let downloaded = 1; downloaded <= 500; downloaded += 1) {
    runtime.emitProgress(downloaded, 1000);
  }

  assert.equal(runtime.state.updateProgress, 50, 'the latest progress must remain immediately readable');
  assert.equal(runtime.pendingTimerCount(), 1, 'a burst must schedule only one UI publication');
  assert.deepEqual(runtime.pendingTimerDelays(), [200], 'progress publication must use the 200 ms interval');
  assert.deepEqual(runtime.notifications, [], 'the burst must not synchronously re-render the app');

  runtime.flushTimers();
  assert.deepEqual(runtime.notifications, [50], 'the coalesced publication must expose the latest percentage');
});

test('a repeated percentage does not schedule a redundant publication', () => {
  const runtime = loadUpdaterFeature();

  runtime.emitProgress(250, 1000);
  runtime.flushTimers();
  assert.deepEqual(runtime.notifications, [25]);

  runtime.emitProgress(250, 1000);
  runtime.flushTimers();
  assert.equal(runtime.pendingTimerCount(), 0, 'an unchanged percentage must not schedule a publication');
  assert.deepEqual(runtime.notifications, [25], 'an unchanged percentage must not re-notify');
});

test('completion flushes immediately and cancels a pending progress publication', async () => {
  // Port disposition: the open updater treats 100% as receipt-exclusive — the
  // progress stream caps at 99 (a progress event claiming full download must
  // not pre-empt a later failure), and the successful download_update receipt
  // publishes 100 immediately and cancels the stale coalescing timer. The
  // completion leg is therefore driven through downloadAndInstallUpdate's
  // receipt instead of a full progress event.
  const runtime = loadUpdaterFeature();

  runtime.emitProgress(250, 1000);
  assert.equal(runtime.pendingTimerCount(), 1, 'the in-flight percentage is scheduled for coalesced publication');

  // The harness boots with updateDownloading true so progress events pass the
  // listener gate; flip it before driving the download leg (its guard refuses
  // a download that is already flagged in-flight).
  runtime.state.updateDownloading = false;
  await runtime.updater.downloadAndInstallUpdate();

  assert.equal(runtime.state.updateProgress, 100, 'only the successful download receipt may publish 100%');
  assert.equal(runtime.pendingTimerCount(), 0, 'the receipt must cancel the stale delayed publication');
  runtime.flushTimers();
  assert.ok(!runtime.notifications.includes(25), 'a cancelled delayed publication must not fire later');
  assert.deepEqual(runtime.notifications, [0, 100, 100], 'the receipt publishes immediately exactly once');

  runtime.emitProgress(900, 1000);
  runtime.flushTimers();
  assert.equal(runtime.state.updateProgress, 100, 'late progress after completion must be ignored');
  assert.equal(runtime.pendingTimerCount(), 0, 'late progress must not schedule a publication');
  assert.deepEqual(runtime.notifications, [0, 100, 100], 'late progress after completion must not notify');
});

test('cancellation removes pending work and ignores late progress events', () => {
  const runtime = loadUpdaterFeature();

  runtime.emitProgress(250, 1000);
  runtime.updater.cancelUpdate();

  assert.equal(runtime.pendingTimerCount(), 0, 'cancellation must remove the pending progress publication');
  assert.deepEqual(runtime.notifications, [25], 'the cancellation state change must publish once');

  runtime.emitProgress(500, 1000);
  runtime.flushTimers();
  assert.equal(runtime.state.updateProgress, 25, 'progress arriving after cancellation must be ignored');
  assert.deepEqual(runtime.notifications, [25], 'late progress after cancellation must not notify');
});

test('download failure removes pending work and ignores late progress events', async () => {
  let rejectDownload;
  const download = new Promise((resolve, reject) => {
    rejectDownload = reject;
  });
  const runtime = loadUpdaterFeature({
    state: { updateDownloading: false },
    invoke(command) {
      return command === 'download_update' ? download : Promise.resolve(null);
    },
  });

  const result = runtime.updater.downloadAndInstallUpdate();
  runtime.emitProgress(250, 1000);
  assert.equal(runtime.pendingTimerCount(), 1);

  rejectDownload(new Error('network unavailable'));
  assert.equal(await result, false);
  assert.equal(runtime.pendingTimerCount(), 0, 'failure must remove the pending progress publication');
  assert.equal(runtime.state.updateDownloading, false);
  assert.match(runtime.state.updateError, /network unavailable/);

  const notificationsAfterFailure = [...runtime.notifications];
  runtime.emitProgress(500, 1000);
  runtime.flushTimers();
  assert.equal(runtime.state.updateProgress, 25, 'progress arriving after failure must be ignored');
  assert.deepEqual(runtime.notifications, notificationsAfterFailure, 'late progress after failure must not notify');
});

test('out-of-range progress payloads cap below the receipt-exclusive 100', () => {
  // Port disposition: the progress stream caps at 99 — an over-total payload
  // must not claim the success value that only the download receipt may
  // publish. The negative leg below is held by the monotonic guard at
  // updater.js:46 (`nextProgress <= state.updateProgress`): a negative payload
  // yields a negative nextProgress, which can never exceed an already-published
  // non-negative percentage. It is NOT the `downloaded < 0` clause at
  // updater.js:42 — that clause is unobservable from this baseline and is
  // pinned separately below.
  const runtime = loadUpdaterFeature();

  runtime.emitProgress(1500, 1000);
  runtime.flushTimers();
  assert.equal(runtime.state.updateProgress, 99, 'an over-total payload must cap at 99, not the receipt-exclusive 100');
  assert.deepEqual(runtime.notifications, [99]);

  const negative = loadUpdaterFeature();
  negative.emitProgress(250, 1000);
  negative.emitProgress(-300, 1000);
  negative.flushTimers();
  assert.equal(negative.state.updateProgress, 25, 'a negative payload must not regress the published percentage');
  assert.deepEqual(negative.notifications, [25], 'the coalesced publication must expose the last valid percentage');
});

test('a negative downloaded payload is rejected by the downloaded < 0 clause itself', () => {
  // updater.js:42 rejects `downloaded < 0` outright, but from the shipped
  // baseline (state.updateProgress = 0) that clause is unobservable: a negative
  // payload always yields a negative nextProgress, so the monotonic guard at
  // updater.js:46 already returns and masks it. The only window in which the
  // clause is load-bearing is a baseline that is itself negative — an artificial
  // precondition, stated here rather than hidden. Seeded that way, dropping
  // `|| downloaded < 0` publishes nextProgress = -30 over the -50 baseline and
  // schedules a notification; with the clause the payload is dropped outright.
  const runtime = loadUpdaterFeature({ state: { updateProgress: -50 } });

  runtime.emitProgress(-300, 1000);
  assert.equal(runtime.state.updateProgress, -50,
    'a negative downloaded payload must be rejected outright, not published over the baseline');
  assert.equal(runtime.pendingTimerCount(), 0,
    'a rejected negative payload must not schedule a coalesced publication');
  runtime.flushTimers();
  assert.deepEqual(runtime.notifications, [],
    'a rejected negative payload must not notify the React tree');
});

test('progress percentages floor to the integer percentage below the cap', () => {
  // Port disposition: the coalescer floors (Math.min(99, Math.floor(...)));
  // 24.9% reads as 24 until the next event crosses 25.
  const runtime = loadUpdaterFeature();

  runtime.emitProgress(249, 1000);
  assert.equal(runtime.state.updateProgress, 24, '24.9% floors to 24; rounding up is not the ported contract');
});
