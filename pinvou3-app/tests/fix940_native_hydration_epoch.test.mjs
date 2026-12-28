#!/usr/bin/env node
// Regression tests for PR #940 review item 7:
// cold native-lane hydration must never adopt a body snapshot taken before a
// newer epoch bump and overwrite a completed live answer with it.
//
// Drives the real code-native-lane.js exports and reproduces the exact
// CodexAcpView.loadSession call sequence (CodexAcpView.jsx:2205-2232 and the
// native chat event listener at CodexAcpView.jsx:3085-3091).

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { cpSync, copyFileSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-fix940-native-'));
writeFileSync(path.join(temp, 'package.json'), '{"type":"module"}\n');
mkdirSync(path.join(temp, 'features', 'conversation'), { recursive: true });
mkdirSync(path.join(temp, 'features', 'codex'), { recursive: true });
mkdirSync(path.join(temp, 'features', 'multiagent'), { recursive: true });
mkdirSync(path.join(temp, 'shared'), { recursive: true });
for (const file of ['conversation-model.js', 'deepseek-conversation.js', 'model-recovery.js']) {
  copyFileSync(path.join(root, 'src', 'features', 'conversation', file), path.join(temp, 'features', 'conversation', file));
}
copyFileSync(path.join(root, 'src', 'features', 'codex', 'code-native-lane.js'), path.join(temp, 'features', 'codex', 'code-native-lane.js'));
copyFileSync(path.join(root, 'src', 'features', 'multiagent', 'spawn-aggregation.mjs'), path.join(temp, 'features', 'multiagent', 'spawn-aggregation.mjs'));
copyFileSync(path.join(root, 'src', 'shared', 'internal-message.mjs'), path.join(temp, 'shared', 'internal-message.mjs'));
copyFileSync(path.join(root, 'src', 'shared', 'shell-tools.mjs'), path.join(temp, 'shared', 'shell-tools.mjs'));
copyFileSync(path.join(root, 'src', 'shared', 'path-utils.js'), path.join(temp, 'shared', 'path-utils.js'));
copyFileSync(path.join(root, 'src', 'shared', 'i18n.js'), path.join(temp, 'shared', 'i18n.js'));
cpSync(path.join(root, 'src', 'shared', 'i18n'), path.join(temp, 'shared', 'i18n'), { recursive: true });

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

async function flushMicrotasks() {
  for (let i = 0; i < 20; i += 1) await Promise.resolve();
}

function textMessage(role, text) {
  return { role, content: [{ type: 'text', text }] };
}

const SESSION_ID = 'native-epoch-session';
const OLD_SAVED = {
  messages: [
    textMessage('user', 'Earlier question'),
    textMessage('assistant', 'Earlier answer'),
  ],
};
const STALE_PRETURN_REREAD = {
  messages: [
    textMessage('user', 'Earlier question'),
    textMessage('assistant', 'Earlier answer'),
  ],
};
const FRESH_CONSISTENT_SAVED = {
  messages: [
    textMessage('user', 'Earlier question'),
    textMessage('assistant', 'Earlier answer'),
    textMessage('user', 'Live question'),
    textMessage('assistant', 'Completed live answer'),
  ],
};
const CONSISTENT_TIMELINE = [
  { turn_id: 'turn-old', event: 'user_start', timestamp: 1000 },
  { turn_id: 'turn-old', event: 'assistant_done', timestamp: 2000, status: 'Completed' },
];

try {
  const {
    applyNativeChatEvent,
    createNativeLane,
    hydrateNativeLane,
    projectNativeLane,
    refreshNativeTurnTimeline,
    resolveNativeHydrationSnapshot,
  } = await import(pathToFileURL(path.join(temp, 'features', 'codex', 'code-native-lane.js')).href);

  // Replays CodexAcpView.jsx:2205-2232 with a controllable load_session IPC and
  // records the hydration object returned by resolveNativeHydrationSnapshot.
  function startLoadSession(lane) {
    const firstLoad = deferred();
    const rereadCalls = [];
    let laneEpochAtAdoptReturn = null;
    let hydrationResult = null;
    const loadDone = (async () => {
      const laneEpoch = lane.timelineReadEpoch || 0;
      const [saved, sessionTimeline] = await Promise.all([
        firstLoad.promise,
        Promise.resolve(CONSISTENT_TIMELINE.map(event => ({ ...event }))),
      ]);
      const consistentSaved = saved;
      const consistentTimeline = sessionTimeline;
      const hydration = await resolveNativeHydrationSnapshot(lane, laneEpoch, consistentSaved, {
        reread: () => {
          const call = deferred();
          rereadCalls.push(call);
          return call.promise;
        },
        isCurrent: () => true,
      });
      hydrationResult = hydration;
      laneEpochAtAdoptReturn = lane.timelineReadEpoch || 0;
      if (hydration.aborted) return null;
      if (!hydration.skip) {
        hydrateNativeLane(lane, hydration.saved, (lane.timelineReadEpoch || 0) === laneEpoch
          ? consistentTimeline
          : lane.timeline);
      }
      return hydration;
    })();
    return {
      firstLoad,
      rereadCalls,
      loadDone,
      getHydration: () => hydrationResult,
      getAdoptEpoch: () => laneEpochAtAdoptReturn,
    };
  }

  await test('review repro: cold lane adopts an epoch-consistent reread and never erases the completed answer', async () => {
    const lane = createNativeLane();
    const load = startLoadSession(lane);
    assert.equal(lane.timelineReadEpoch || 0, 0, 'initial epoch is 0');

    // turn_started bumps epoch 0 -> 1 while the first load_session read is in flight.
    applyNativeChatEvent(lane, 'chat:turn_started', { session_id: SESSION_ID, turn_id: 'turn-live' });
    assert.equal(lane.timelineReadEpoch, 1);
    load.firstLoad.resolve(OLD_SAVED);
    await flushMicrotasks();
    assert.equal(load.rereadCalls.length, 1, 'advanced epoch triggers the first reread');

    // Streamed answer + chat:done land while the first reread is in flight (epoch 1 -> 2).
    applyNativeChatEvent(lane, 'chat:delta', { session_id: SESSION_ID, text: 'Completed live answer' });
    applyNativeChatEvent(lane, 'chat:done', { session_id: SESSION_ID, status: 'Completed' });
    assert.equal(lane.timelineReadEpoch, 2, 'chat:done advances epoch to 2');
    assert.ok(lane.items.some(item => item.type === 'assistant' && item.text === 'Completed live answer'));

    // Pre-turn reread resolves late: rejected by its epoch check, then a fresh reread succeeds.
    load.rereadCalls[0].resolve(STALE_PRETURN_REREAD);
    await flushMicrotasks();
    assert.equal(load.rereadCalls.length, 2, 'mismatch on reread #1 schedules a bounded retry with a fresh epoch');
    load.rereadCalls[1].resolve(FRESH_CONSISTENT_SAVED);
    await load.loadDone;

    const texts = lane.items.filter(item => item.type === 'assistant').map(item => item.text);
    assert.ok(texts.includes('Completed live answer'), 'the completed answer survives in lane.items');
    assert.equal(load.rereadCalls.length, 2, 'no extra rereads once an epoch-consistent snapshot is available');
    assert.deepEqual(load.getHydration(), { saved: FRESH_CONSISTENT_SAVED, skip: false, aborted: false });
    assert.equal(lane.hydrated, true, 'hydrated is set only when an epoch-consistent snapshot was applied');
    const projected = projectNativeLane(lane, SESSION_ID);
    assert.ok(projected.turns.length >= 1, 'projected lane still renders turns');
  });

  await test('exhausted retries on a cold lane keep live items untouched, do not mark hydrated, and keep timeline refresh working', async () => {
    const lane = createNativeLane();
    const load = startLoadSession(lane);

    applyNativeChatEvent(lane, 'chat:turn_started', { session_id: SESSION_ID, turn_id: 'turn-live' });
    load.firstLoad.resolve(OLD_SAVED);
    await flushMicrotasks();
    assert.equal(load.rereadCalls.length, 1);

    applyNativeChatEvent(lane, 'chat:delta', { session_id: SESSION_ID, text: 'Completed live answer' });
    applyNativeChatEvent(lane, 'chat:done', { session_id: SESSION_ID, status: 'Completed' });
    assert.equal(lane.timelineReadEpoch, 2);
    const liveItemsBefore = lane.items.slice();
    const liveTimelineBefore = lane.timeline;

    // Every reread resolves with a stale pre-turn snapshot after another turn event bumped the epoch again.
    for (let attempt = 0; attempt < 5; attempt += 1) {
      if (load.rereadCalls.length <= attempt) await flushMicrotasks();
      const pendingCall = load.rereadCalls[attempt];
      if (!pendingCall) break;
      applyNativeChatEvent(lane, 'chat:turn_started', {
        session_id: SESSION_ID,
        turn_id: `churn-turn-${attempt}`,
      });
      pendingCall.resolve(STALE_PRETURN_REREAD);
      await flushMicrotasks();
    }
    await load.loadDone;

    assert.equal(load.rereadCalls.length, 3, 'reread attempts are bounded at 3');
    assert.deepEqual(load.getHydration(), { saved: null, skip: true, aborted: false });
    assert.equal(lane.hydrated, false, 'cold lane is not marked hydrated from a rejected stale snapshot');
    assert.deepEqual(lane.items, liveItemsBefore, 'live lane.items were never overwritten by the stale snapshot');
    assert.ok(lane.items.some(item => item.type === 'assistant' && item.text === 'Completed live answer'));
    assert.equal(lane.timeline, liveTimelineBefore, 'live lane.timeline was not swapped for the stale first read');

    // Subsequent refreshNativeTurnTimeline does not depend on lane.hydrated and still updates lane.timeline.
    const refreshed = await refreshNativeTurnTimeline(lane, async () => lane.timeline.map(event => (
      event.event === 'assistant_done' ? { ...event, timestamp: event.timestamp + 100 } : { ...event }
    )), () => true);
    assert.equal(refreshed, true, 'refreshNativeTurnTimeline still applies after an exhausted cold hydration');
    assert.ok(lane.items.some(item => item.type === 'assistant' && item.text === 'Completed live answer'));
  });

  await test('epoch captured immediately before each retry: fresh epoch on retry 2 is accepted without a 3rd reread', async () => {
    const lane = createNativeLane();
    lane.timelineReadEpoch = 4;
    let calls = 0;
    const result = await resolveNativeHydrationSnapshot(lane, 3, OLD_SAVED, {
      reread: async () => {
        calls += 1;
        if (calls === 1) {
          lane.timelineReadEpoch += 1;
          return STALE_PRETURN_REREAD;
        }
        return FRESH_CONSISTENT_SAVED;
      },
      isCurrent: () => true,
    });
    assert.equal(calls, 2);
    assert.deepEqual(result, { saved: FRESH_CONSISTENT_SAVED, skip: false, aborted: false });
  });

  await test('warm lane: persistent churn skips rebuild after bounded retries; transient churn retries to a consistent snapshot', async () => {
    const churnLane = createNativeLane();
    hydrateNativeLane(churnLane, OLD_SAVED);
    applyNativeChatEvent(churnLane, 'chat:turn_started', { session_id: SESSION_ID, turn_id: 'turn-live' });
    applyNativeChatEvent(churnLane, 'chat:delta', { session_id: SESSION_ID, text: 'Completed live answer' });
    applyNativeChatEvent(churnLane, 'chat:done', { session_id: SESSION_ID, status: 'Completed' });
    const warmItemsBefore = churnLane.items.slice();
    churnLane.timelineReadEpoch += 1;
    const epochAtStart = churnLane.timelineReadEpoch - 1;
    let churnCalls = 0;
    const churnResult = await resolveNativeHydrationSnapshot(churnLane, epochAtStart - 1, OLD_SAVED, {
      reread: async () => {
        churnCalls += 1;
        churnLane.timelineReadEpoch += 1;
        return STALE_PRETURN_REREAD;
      },
      isCurrent: () => true,
    });
    assert.equal(churnCalls, 3, 'warm lane rereads are bounded too');
    assert.deepEqual(churnResult, { saved: null, skip: true, aborted: false });
    assert.equal(churnLane.hydrated, true, 'warm lane stays hydrated');
    assert.deepEqual(churnLane.items, warmItemsBefore, 'warm lane live items remain untouched');

    const settleLane = createNativeLane();
    hydrateNativeLane(settleLane, OLD_SAVED);
    settleLane.timelineReadEpoch = 5;
    let settleCalls = 0;
    const settleResult = await resolveNativeHydrationSnapshot(settleLane, 4, OLD_SAVED, {
      reread: async () => {
        settleCalls += 1;
        if (settleCalls === 1) settleLane.timelineReadEpoch = 6;
        return FRESH_CONSISTENT_SAVED;
      },
      isCurrent: () => true,
    });
    assert.equal(settleCalls, 2);
    assert.deepEqual(settleResult, { saved: FRESH_CONSISTENT_SAVED, skip: false, aborted: false });
  });
} finally {
  rmSync(temp, { recursive: true, force: true });
}
