import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

// Scope: this file carries ONLY the updater-progress coverage that the
// pre-existing sibling updater_progress_state.test.mjs does not have. The
// sibling drives a pre-seeded `updateDownloading: true` harness and already
// pins — mutation-proven against src/platform/tauri/bridge/updater.js — burst
// coalescing into one 200 ms publication, the redundant-publication guard,
// percentage flooring, the 99 cap, the completion flush, download-failure
// cleanup, and cancellation ignoring late progress. Those assertions used to
// be duplicated here and have been removed; every one of them is caught by
// the sibling alone.
//
// Genuinely new here, and only here:
//   * invalid `update:progress` payloads are rejected outright rather than
//     coerced — total <= 0, non-finite/missing total, and non-finite/missing
//     downloaded. The sibling emits no such payload, so deleting any of those
//     guards from updater.js leaves the sibling green and turns only this file red.
//   * progress driven through the real downloadAndInstallUpdate() entry with a
//     live unresolved download promise, including the receipt-exclusive 100: a
//     progress event claiming downloaded === total still caps at 99.
function bootUpdater() {
  const source = readFileSync(new URL('../src/platform/tauri/bridge/updater.js', import.meta.url), 'utf8');
  const timers = new Map();
  let nextTimer = 0;
  let listener = null;
  let rejectDownload = null;
  const notifications = [];
  const window = {
    setTimeout(callback) { timers.set(++nextTimer, callback); return nextTimer; },
    clearTimeout(id) { timers.delete(id); },
    PinvouBridgeShared: { create: () => ({}) },
  };
  vm.runInNewContext(source, { window });
  const state = { updateInfo: { available: true, platform: 'windows' } };
  const updater = window.__PINVOU_TAURI_BRIDGE_FEATURES__.updater({
    state,
    notify: () => { notifications.push(state.updateProgress); },
    listen: (name, callback) => { assert.equal(name, 'update:progress'); listener = callback; },
    invoke: (name) => name === 'download_update'
      ? new Promise((resolve, reject) => { rejectDownload = reject; })
      : Promise.resolve(),
  });
  return {
    updater, state, notifications, timers,
    emit(payload) { listener({ payload }); },
    failDownload(message) { rejectDownload(new Error(message)); },
  };
}

test('invalid update:progress payloads are rejected outright, never coerced', async () => {
  const rt = bootUpdater();
  const pending = rt.updater.downloadAndInstallUpdate();
  rt.emit({ total: 0, downloaded: 10 });
  rt.emit({ total: 'x', downloaded: 10 });
  rt.emit({ total: 100, downloaded: 'x' });
  rt.emit({ total: 100 });
  rt.emit({});
  // A negative `downloaded` is emitted too, but no assertion is made about it:
  // the monotonic `nextProgress <= state.updateProgress` guard masks the
  // `downloaded < 0` branch (a negative percentage can never exceed a
  // non-negative published value), so that branch is not observable through
  // state and claiming otherwise would be an assertion that cannot fail.
  rt.emit({ total: 100, downloaded: -5 });
  assert.equal(rt.state.updateProgress, 0, 'an invalid payload must be ignored, not coerced to zero');
  assert.equal(rt.timers.size, 0, 'invalid payloads must not schedule a publication');
  rt.failDownload('fixture');
  assert.equal(await pending, false);
});

test('progress stays live through the real download entry and never publishes a receipt-exclusive 100', async () => {
  const rt = bootUpdater();
  const pending = rt.updater.downloadAndInstallUpdate();
  rt.emit({ downloaded: 37, total: 100 });
  assert.equal(rt.state.updateProgress, 37,
    'progress must be readable while the download promise is still pending');
  rt.emit({ total: 100, downloaded: 'x' });
  rt.emit({ total: 100 });
  assert.equal(rt.state.updateProgress, 37,
    'non-finite or missing downloaded must not overwrite a valid progress with NaN');
  assert.equal(rt.timers.size, 1, 'invalid downloaded values must not schedule extra publications');
  rt.emit({ downloaded: 100, total: 100 });
  assert.equal(rt.state.updateProgress, 99,
    'a progress event claiming the full download must still cap at 99 (100 belongs to the verified receipt)');
  rt.failDownload('fixture');
  assert.equal(await pending, false, 'a failed download resolves false');
});
