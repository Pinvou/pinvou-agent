#!/usr/bin/env node
// Regression tests for PR #940 review item 7 and its cold-lane liveness follow-up:
// cold native-lane hydration must never adopt a body snapshot taken before a
// newer epoch bump over a completed live answer, and a cold lane that skips
// hydration after reread churn must self-heal once the turn stream goes quiet.
//
// Drives the real code-native-lane.js exports and reproduces the exact
// CodexAcpView.loadSession call sequence and native chat event listener hooks.

import assert from 'node:assert/strict';
import { test } from 'node:test';
import { cpSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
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
  for (let i = 0; i < 40; i += 1) await Promise.resolve();
}

function createFakeTimers() {
  let nextId = 1;
  const pending = new Map();
  return {
    setTimeout(callback, ms) {
      const id = nextId;
      nextId += 1;
      pending.set(id, { callback, ms });
      return id;
    },
    clearTimeout(id) {
      pending.delete(id);
    },
    get count() {
      return pending.size;
    },
    delays() {
      return [...pending.values()].map(entry => entry.ms);
    },
    runNext() {
      const first = pending.entries().next();
      if (first.done) return false;
      const [id, entry] = first.value;
      pending.delete(id);
      entry.callback();
      return true;
    },
  };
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
  const laneModule = await import(pathToFileURL(path.join(temp, 'features', 'codex', 'code-native-lane.js')).href);
  const {
    applyNativeChatEvent,
    createNativeColdHydrationRecovery,
    createNativeLane,
    hydrateNativeLane,
    projectNativeLane,
    refreshNativeTurnTimeline,
    resolveNativeHydrationSnapshot,
  } = laneModule;

  // Replays CodexAcpView.jsx loadSession native hydration + post-hydration hook
  // with controllable load_session IPC, an instant injected sleep, and a
  // reference to the real cold-hydration recovery scheduler.
  function startLoadSession(lane, { recovery = null, isCurrent = () => true, rereadHook = null } = {}) {
    const firstLoad = deferred();
    const rereadCalls = [];
    const sleeps = [];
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
        sleep: async ms => { sleeps.push(ms); },
        isCurrent,
      });
      hydrationResult = hydration;
      if (hydration.aborted) return null;
      if (!hydration.skip) {
        hydrateNativeLane(lane, hydration.saved, (lane.timelineReadEpoch || 0) === laneEpoch
          ? consistentTimeline
          : lane.timeline);
      }
      if (rereadHook) rereadHook(hydration);
      recovery?.onHydrationSettled(SESSION_ID, lane);
      return hydration;
    })();
    return {
      firstLoad,
      rereadCalls,
      sleeps,
      loadDone,
      getHydration: () => hydrationResult,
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

    // Pre-turn reread resolves late: rejected by its epoch check, backoff, then a fresh reread succeeds.
    load.rereadCalls[0].resolve(STALE_PRETURN_REREAD);
    await flushMicrotasks();
    assert.equal(load.rereadCalls.length, 2, 'mismatch on reread #1 schedules a bounded retry with a fresh epoch');
    assert.equal(load.sleeps.length, 1, 'one backoff pause happened between reread #1 and reread #2');
    load.rereadCalls[1].resolve(FRESH_CONSISTENT_SAVED);
    await load.loadDone;

    const texts = lane.items.filter(item => item.type === 'assistant').map(item => item.text);
    assert.ok(texts.includes('Completed live answer'), 'the completed answer survives in lane.items');
    assert.equal(load.rereadCalls.length, 2, 'no extra rereads once an epoch-consistent snapshot is available');
    assert.equal(load.sleeps.length, 1, 'no sleep after the final/accepted reread');
    assert.deepEqual(load.getHydration(), { saved: FRESH_CONSISTENT_SAVED, skip: false, aborted: false });
    assert.equal(lane.hydrated, true, 'hydrated is set only when an epoch-consistent snapshot was applied');
    const projected = projectNativeLane(lane, SESSION_ID);
    assert.ok(projected.turns.length >= 1, 'projected lane still renders turns');
  });

  await test('exhausted retries on a cold lane keep live items untouched, sleep only between attempts, and timeline refresh works', async () => {
    const lane = createNativeLane();
    const load = startLoadSession(lane);

    applyNativeChatEvent(lane, 'chat:turn_started', { session_id: SESSION_ID, turn_id: 'turn-live' });
    load.firstLoad.resolve(OLD_SAVED);
    await flushMicrotasks();
    assert.equal(load.rereadCalls.length, 1);

    applyNativeChatEvent(lane, 'chat:delta', { session_id: SESSION_ID, text: 'Completed live answer' });
    applyNativeChatEvent(lane, 'chat:done', { session_id: SESSION_ID, status: 'Completed' });
    assert.equal(lane.timelineReadEpoch, 2);
    const liveItemsBefore = [...lane.items];
    const liveTimelineBefore = lane.timeline;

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
    assert.equal(load.sleeps.length, 2, '2 sleeps for 3 attempts — never after the final attempt');
    assert.ok(load.sleeps.every(ms => ms >= 50 && ms <= 100), 'default backoff pause is 50-100ms');
    assert.deepEqual(load.getHydration(), { saved: null, skip: true, aborted: false });
    assert.equal(lane.hydrated, false, 'cold lane is not marked hydrated from a rejected stale snapshot');
    assert.deepEqual(lane.items, liveItemsBefore, 'live lane.items were never overwritten by the stale snapshot');
    assert.ok(lane.items.some(item => item.type === 'assistant' && item.text === 'Completed live answer'));
    assert.equal(lane.timeline, liveTimelineBefore, 'live lane.timeline was not swapped for the stale first read');

    const refreshed = await refreshNativeTurnTimeline(lane, async () => lane.timeline.map(event => (
      event.event === 'assistant_done' ? { ...event, timestamp: event.timestamp + 100 } : { ...event }
    )), () => true);
    assert.equal(refreshed, true, 'refreshNativeTurnTimeline still applies after an exhausted cold hydration');
    assert.ok(lane.items.some(item => item.type === 'assistant' && item.text === 'Completed live answer'));
  });

  await test('backoff checks ownership before and after sleeping and aborts promptly when session becomes non-current', async () => {
    const lane = createNativeLane();
    lane.timelineReadEpoch = 8;
    let rereads = 0;
    const sleeps = [];
    let current = true;
    const result = await resolveNativeHydrationSnapshot(lane, 7, OLD_SAVED, {
      reread: async () => {
        rereads += 1;
        lane.timelineReadEpoch += 1;
        return STALE_PRETURN_REREAD;
      },
      sleep: async ms => {
        sleeps.push(ms);
        current = false;
      },
      isCurrent: () => current,
    });
    assert.deepEqual(result, { saved: null, skip: true, aborted: true },
      'losing currentness during backoff aborts the load instead of skipping as a normal cold skip');
    assert.equal(rereads, 1, 'no further reread runs after ownership is lost during backoff');
    assert.equal(sleeps.length, 1);
  });

  await test('epoch captured immediately before each retry: fresh epoch on retry 2 is accepted without a 3rd reread', async () => {
    const lane = createNativeLane();
    lane.timelineReadEpoch = 4;
    let calls = 0;
    const sleeps = [];
    const result = await resolveNativeHydrationSnapshot(lane, 3, OLD_SAVED, {
      reread: async () => {
        calls += 1;
        if (calls === 1) {
          lane.timelineReadEpoch += 1;
          return STALE_PRETURN_REREAD;
        }
        return FRESH_CONSISTENT_SAVED;
      },
      sleep: async ms => { sleeps.push(ms); },
      isCurrent: () => true,
    });
    assert.equal(calls, 2);
    assert.equal(sleeps.length, 1);
    assert.deepEqual(result, { saved: FRESH_CONSISTENT_SAVED, skip: false, aborted: false });
  });

  await test('warm lane: persistent churn skips rebuild after bounded retries; transient churn retries to a consistent snapshot', async () => {
    const churnLane = createNativeLane();
    hydrateNativeLane(churnLane, OLD_SAVED);
    applyNativeChatEvent(churnLane, 'chat:turn_started', { session_id: SESSION_ID, turn_id: 'turn-live' });
    applyNativeChatEvent(churnLane, 'chat:delta', { session_id: SESSION_ID, text: 'Completed live answer' });
    applyNativeChatEvent(churnLane, 'chat:done', { session_id: SESSION_ID, status: 'Completed' });
    const warmItemsBefore = [...churnLane.items];
    churnLane.timelineReadEpoch += 1;
    const epochAtStart = churnLane.timelineReadEpoch - 1;
    let churnCalls = 0;
    const churnResult = await resolveNativeHydrationSnapshot(churnLane, epochAtStart - 1, OLD_SAVED, {
      reread: async () => {
        churnCalls += 1;
        churnLane.timelineReadEpoch += 1;
        return STALE_PRETURN_REREAD;
      },
      sleep: async () => {},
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
      sleep: async () => {},
      isCurrent: () => true,
    });
    assert.equal(settleCalls, 2);
    assert.deepEqual(settleResult, { saved: FRESH_CONSISTENT_SAVED, skip: false, aborted: false });
  });

  // Shared faithful runtime harness for the CodexAcpView hooks:
  // - loadSession native body path (laneEpoch -> resolveNativeHydrationSnapshot
  //   -> hydrateNativeLane when !skip -> recovery.onHydrationSettled),
  // - guardedReload (active session check before loadSession),
  // - native chat event listener (applyNativeChatEvent + chat:done hooks).
  function createSelfHealHarness(lane) {
    assert.equal(typeof createNativeColdHydrationRecovery, 'function',
      'code-native-lane.js exports createNativeColdHydrationRecovery');
    const timers = createFakeTimers();
    const state = {
      activeSessionId: SESSION_ID,
      mounted: true,
      laneInMap: lane,
      savedOnDisk: FRESH_CONSISTENT_SAVED,
      firstReadChurn: false,
      rereadChurn: false,
      // When set, the reread IPC rejects (CodexAcpView's onRereadFailure path:
      // hydration is skipped for warm and cold lanes alike).
      rereadFailure: false,
      // When set, runLoadSession awaits this promise AFTER onHydrationSettled
      // (CodexAcpView.jsx reports settlement before awaiting the restored
      // pending inputs, approvals and controls — a completion delivered during
      // those awaits still races the in-flight reload).
      holdAfterSettle: null,
      loadCalls: 0,
      rereadCalls: 0,
    };

    const bumpTurnBoundary = label => {
      applyNativeChatEvent(lane, 'chat:turn_started', { session_id: SESSION_ID, turn_id: label });
    };

    const runLoadSession = async () => {
      state.loadCalls += 1;
      const laneEpoch = lane.timelineReadEpoch || 0;
      const firstReadSnapshot = state.firstReadChurn ? OLD_SAVED : structuredClone(state.savedOnDisk);
      const [loaded, sessionTimeline] = await Promise.all([
        Promise.resolve(firstReadSnapshot),
        Promise.resolve(CONSISTENT_TIMELINE.map(event => ({ ...event }))),
      ]);
      // Model turn boundaries arriving while the first load_session IPC is in flight.
      if (state.firstReadChurn) bumpTurnBoundary(`first-churn-${state.loadCalls}`);
      const hydration = await resolveNativeHydrationSnapshot(lane, laneEpoch, loaded, {
        reread: async () => {
          state.rereadCalls += 1;
          if (state.rereadFailure) throw new Error(`load_session reread failed #${state.rereadCalls}`);
          if (state.rereadChurn) bumpTurnBoundary(`reread-churn-${state.rereadCalls}`);
          return structuredClone(STALE_PRETURN_REREAD);
        },
        sleep: async () => {},
        isCurrent: () => state.mounted && state.laneInMap === lane,
      });
      if (hydration.aborted) return null;
      if (!hydration.skip) {
        hydrateNativeLane(lane, hydration.saved, (lane.timelineReadEpoch || 0) === laneEpoch
          ? sessionTimeline
          : lane.timeline);
      }
      recovery.onHydrationSettled(SESSION_ID, lane);
      if (state.holdAfterSettle) await state.holdAfterSettle;
      return hydration;
    };

    // Same guard as guardedReload(sessionId) in CodexAcpView.jsx.
    const guardedReload = sessionId => (
      state.activeSessionId === sessionId ? runLoadSession() : Promise.resolve(null)
    );

    const recovery = createNativeColdHydrationRecovery(guardedReload, {
      isActive: (sessionId, laneArg) => state.mounted
        && state.activeSessionId === sessionId
        && state.laneInMap === laneArg,
      setTimeout: (cb, ms) => timers.setTimeout(cb, ms),
      clearTimeout: id => timers.clearTimeout(id),
    });

    return {
      timers,
      state,
      recovery,
      fireChatDone: () => {
        applyNativeChatEvent(lane, 'chat:done', { session_id: SESSION_ID, status: 'Completed' });
        recovery.onChatDone(SESSION_ID, lane);
      },
      guardedReload,
    };
  }

  await test('self-heal on quiet chat:done: cold lane latched unhydrated after churn hydrates full history and stops reloading once hydrated', async () => {
    const lane = createNativeLane();
    const harness = createSelfHealHarness(lane);
    harness.state.firstReadChurn = true;
    harness.state.rereadChurn = true;

    // Initial cold load races turn_started on first read and on all 3 rereads -> exhausts.
    await harness.guardedReload(SESSION_ID);
    await flushMicrotasks();
    assert.equal(harness.state.rereadCalls, 3, '3 bounded rereads attempted during churn');
    assert.equal(lane.hydrated, false, 'cold lane skipped hydration and is not yet hydrated');
    assert.equal(Boolean(SESSION_ID && lane.hydrated), false, 'sessionReady formula false while unhydrated');
    assert.deepEqual(harness.timers.delays(), [300], 'bounded delayed chain scheduled first 300ms retry');

    // Subsequent quiet chat:done bumps epoch once, turn finishes (no further churn),
    // and disk holds the full persisted history.
    harness.state.firstReadChurn = false;
    harness.state.rereadChurn = false;
    lane.items = [{ type: 'assistant', text: 'partial live text' }];
    harness.fireChatDone();
    for (let i = 0; i < 20 && !lane.hydrated; i += 1) {
      await flushMicrotasks();
    }
    await flushMicrotasks();

    assert.equal(lane.hydrated, true, 'quiet chat:done self-healed lane.hydrated to true');
    assert.equal(Boolean(SESSION_ID && lane.hydrated), true, 'sessionReady becomes true so send re-enables');
    const userAndAssistant = lane.items
      .filter(item => item.type === 'user' || item.type === 'assistant')
      .map(item => `${item.type}:${item.text}`);
    assert.deepEqual(userAndAssistant, [
      'user:Earlier question',
      'assistant:Earlier answer',
      'user:Live question',
      'assistant:Completed live answer',
    ], 'full persisted history loaded, including live answer and prior history');
    assert.equal(harness.timers.count, 0, 'no further recovery timer scheduled once hydrated');

    const loadsAtHydration = harness.state.loadCalls;
    const rereadsAtHydration = harness.state.rereadCalls;
    harness.fireChatDone();
    await flushMicrotasks();
    assert.equal(harness.state.loadCalls, loadsAtHydration, 'repeated chat:done after hydration triggers no extra loads');
    assert.equal(harness.state.rereadCalls, rereadsAtHydration, 'reread count stays flat once hydrated');
  });

  await test('self-heal on delayed timers: bounded chain recovers when churn subsides and never reloads inactive or disposed lanes', async () => {
    const lane = createNativeLane();
    const harness = createSelfHealHarness(lane);
    harness.state.firstReadChurn = true;
    harness.state.rereadChurn = true;

    await harness.guardedReload(SESSION_ID);
    assert.equal(lane.hydrated, false);
    assert.deepEqual(harness.timers.delays(), [300]);

    // Timer 1 fires while churn is still ongoing -> skips and advances to 800ms.
    harness.timers.runNext();
    for (let i = 0; i < 10 && harness.timers.delays()[0] !== 800; i += 1) await flushMicrotasks();
    assert.equal(lane.hydrated, false);
    assert.deepEqual(harness.timers.delays(), [800], 'second delayed retry scheduled at 800ms');

    // Churn subsides before timer 2 fires -> timer 2 heals and no timer 3 is scheduled.
    harness.state.firstReadChurn = false;
    harness.state.rereadChurn = false;
    harness.timers.runNext();
    for (let i = 0; i < 20 && !lane.hydrated; i += 1) await flushMicrotasks();
    assert.equal(lane.hydrated, true, 'delayed timer self-heal hydrated the cold lane once churn subsided');
    assert.equal(harness.timers.count, 0, 'no 1500ms follow-up scheduled after recovery succeeded');

    // Inactive guard: a fresh unhydrated lane with pending timer never reloads once session switched.
    const lane2 = createNativeLane();
    const harness2 = createSelfHealHarness(lane2);
    harness2.state.firstReadChurn = true;
    harness2.state.rereadChurn = true;
    await harness2.guardedReload(SESSION_ID);
    assert.equal(harness2.timers.count, 1);
    const loadsBeforeSwitch = harness2.state.loadCalls;
    harness2.state.activeSessionId = 'other-session';
    harness2.timers.runNext();
    harness2.recovery.onChatDone(SESSION_ID, lane2);
    await flushMicrotasks();
    assert.equal(harness2.state.loadCalls, loadsBeforeSwitch, 'neither timer nor chat:done reloads after switching active session');
    assert.equal(lane2.hydrated, false);
    harness2.recovery.cancel();
    assert.equal(harness2.timers.count, 0);
  });

  // PR #940 round-42 review P2: the third delayed retry's reload is the very
  // loadSession whose post-settlement awaits (CodexAcpView.jsx:2270–2303,
  // pending inputs / approvals / controls) deliver the final chat:done of a
  // turn. When that retry's reread fails, hydration is skipped, the settle
  // finds the whole three-step budget spent, and the completion delivered
  // during the awaits used to be dropped by onChatDone's in-flight gate —
  // after settlement the flag cleared with no retry armed (only rejected
  // reloads re-armed), so the cold lane never hydrated and sending stayed
  // disabled without any further event and without switching sessions. One
  // completion must be retained for the current activation and retried after
  // settlement while the lane is still cold. Pinned red: the drop left
  // lane.hydrated false forever.
  await test('round-42: a completion delivered during the spent third retry awaits is retained and retried after settlement', async () => {
    const lane = createNativeLane();
    const harness = createSelfHealHarness(lane);
    harness.state.firstReadChurn = true;
    harness.state.rereadChurn = true;

    // Initial cold load churns on the first read and all three rereads: skip,
    // and the bounded chain arms its first delayed retry.
    await harness.guardedReload(SESSION_ID);
    await flushMicrotasks();
    assert.equal(lane.hydrated, false);
    assert.deepEqual(harness.timers.delays(), [300]);

    // Delayed retries one and two also skip under churn: the chain advances
    // to 800ms and then 1500ms.
    harness.timers.runNext();
    for (let i = 0; i < 10 && harness.timers.delays()[0] !== 800; i += 1) await flushMicrotasks();
    assert.deepEqual(harness.timers.delays(), [800]);
    harness.timers.runNext();
    for (let i = 0; i < 10 && harness.timers.delays()[0] !== 1500; i += 1) await flushMicrotasks();
    assert.deepEqual(harness.timers.delays(), [1500]);

    // Third delayed retry: the reread fails (skip), and the load holds after
    // its settlement exactly where the view awaits pending inputs, approvals
    // and controls.
    harness.state.rereadFailure = true;
    const gate = deferred();
    harness.state.holdAfterSettle = gate.promise;
    harness.timers.runNext();
    await flushMicrotasks();
    assert.equal(lane.hydrated, false, 'the failed reread must skip hydration');
    assert.equal(harness.timers.count, 0, 'the three-step budget is spent');

    // The turn completes DURING those post-settlement awaits — the reload is
    // still in flight, so the completion used to be dropped here.
    harness.fireChatDone();
    await flushMicrotasks();

    // The awaits finish and the load settles. The retained completion must
    // retry after settlement while the lane is still cold; churn is over, so
    // the retry hydrates the lane and sending re-enables.
    harness.state.rereadFailure = false;
    harness.state.firstReadChurn = false;
    harness.state.rereadChurn = false;
    gate.resolve();
    for (let i = 0; i < 60 && !lane.hydrated; i += 1) await flushMicrotasks();
    assert.equal(
      lane.hydrated,
      true,
      'the retained completion must retry after settlement and heal the cold lane',
    );
    assert.equal(harness.timers.count, 0, 'no dangling recovery timer after the retry healed');
  });

  await test('recovery scheduler never overlaps its own reloads and cancel() neutralizes pending timers', async () => {
    const lane = createNativeLane();
    const timers = createFakeTimers();
    const gate = deferred();
    let reloadCalls = 0;
    const reload = () => {
      reloadCalls += 1;
      if (reloadCalls === 1) return gate.promise;
      return Promise.resolve();
    };
    const recovery = createNativeColdHydrationRecovery(reload, {
      isActive: () => true,
      delaysMs: [10, 20],
      setTimeout: (cb, ms) => timers.setTimeout(cb, ms),
      clearTimeout: id => timers.clearTimeout(id),
    });
    recovery.onChatDone(SESSION_ID, lane);
    await flushMicrotasks();
    assert.equal(reloadCalls, 1);
    // Second chat:done while first reload is still in flight must be coalesced (no overlap).
    recovery.onChatDone(SESSION_ID, lane);
    await flushMicrotasks();
    assert.equal(reloadCalls, 1, 'chat:done during an in-flight recovery reload does not start a second reload');
    gate.resolve();
    await flushMicrotasks();

    // Pending timer cancelled by cancel() leaves zero scheduled timers.
    lane.timelineReadEpoch = 1;
    recovery.onHydrationSettled(SESSION_ID, lane);
    assert.equal(timers.count, 1);
    recovery.cancel();
    assert.equal(timers.count, 0);
  });

  // PR #940 round-6 review (P2): when chat:done arrives while the initial
  // hydration read is still awaiting its timeline, the recovery scheduler
  // starts a second load that supersedes the first. If that second
  // load_session rejects, the swallowed rejection used to leave the cold lane
  // with no timer, no further trigger and lane.hydrated false forever —
  // sessionReady never flipped and the session could not send. A rejected
  // reload must hand control back to the bounded chain.
  await test('F7: a rejected recovery reload re-arms the bounded chain so the active session self-heals', async () => {
    const lane = createNativeLane();
    const timers = createFakeTimers();
    let reloadCalls = 0;
    const failReloads = 1;
    const reload = () => {
      reloadCalls += 1;
      if (reloadCalls <= failReloads) return Promise.reject(new Error('load_session failed'));
      lane.hydrated = true;
      return Promise.resolve();
    };
    const recovery = createNativeColdHydrationRecovery(reload, {
      isActive: () => true,
      delaysMs: [10, 20],
      setTimeout: (cb, ms) => timers.setTimeout(cb, ms),
      clearTimeout: id => timers.clearTimeout(id),
    });
    recovery.onChatDone(SESSION_ID, lane);
    await flushMicrotasks();
    assert.equal(reloadCalls, 1);
    assert.equal(lane.hydrated, false);

    // THE PIN: the rejection must not swallow the recovery — a bounded retry
    // is armed for the still-active, still-cold lane.
    assert.equal(timers.count, 1, 'a rejected reload re-arms the bounded delayed chain');
    assert.deepEqual(timers.delays(), [10]);
    timers.runNext();
    await flushMicrotasks();
    assert.equal(reloadCalls, 2, 'the re-armed retry reloads again');
    assert.equal(lane.hydrated, true, 'the retry heals the lane');
    assert.equal(timers.count, 0, 'a successful settle stops the chain');

    // Bounded: a persistently failing reload exhausts the chain and stops
    // (initial chat:done load + one retry per delay entry).
    const lane2 = createNativeLane();
    const timers2 = createFakeTimers();
    let failingCalls = 0;
    const failingRecovery = createNativeColdHydrationRecovery(() => {
      failingCalls += 1;
      return Promise.reject(new Error('down'));
    }, {
      isActive: () => true,
      delaysMs: [10, 20],
      setTimeout: (cb, ms) => timers2.setTimeout(cb, ms),
      clearTimeout: id => timers2.clearTimeout(id),
    });
    failingRecovery.onChatDone(SESSION_ID, lane2);
    await flushMicrotasks();
    timers2.runNext();
    await flushMicrotasks();
    timers2.runNext();
    await flushMicrotasks();
    assert.equal(failingCalls, 3, 'bounded chain: initial load plus one retry per delay entry');
    assert.equal(timers2.count, 0, 'the exhausted chain leaves no timer');

    // An inactive lane (user switched away) must not re-arm on rejection.
    const lane3 = createNativeLane();
    const timers3 = createFakeTimers();
    let inactiveCalls = 0;
    const inactiveRecovery = createNativeColdHydrationRecovery(() => {
      inactiveCalls += 1;
      return Promise.reject(new Error('down'));
    }, {
      isActive: () => false,
      delaysMs: [10],
      setTimeout: (cb, ms) => timers3.setTimeout(cb, ms),
      clearTimeout: id => timers3.clearTimeout(id),
    });
    inactiveRecovery.onChatDone(SESSION_ID, lane3);
    await flushMicrotasks();
    assert.equal(inactiveCalls, 0, 'inactive lanes never reload');
    assert.equal(timers3.count, 0, 'inactive lanes arm no retry on rejection');
  });

  // Round-16 review P2 (F8): the recovery controller instance is shared
  // across native lanes. A hydrated BACKGROUND session's completion used to
  // clear the armed delayed-retry timer of the cold ACTIVE session
  // unconditionally (lane.hydrated branch cleared before any ownership
  // check), leaving the active session unable to send. Every reset path must
  // confirm the caller owns the armed chain first.
  await test('background hydrated completions and settles do not cancel the active cold lane recovery', async () => {
    const laneA = createNativeLane();
    const laneB = createNativeLane();
    laneB.hydrated = true;
    const timers = createFakeTimers();
    const reloads = [];
    const recovery = createNativeColdHydrationRecovery(async sessionId => {
      reloads.push(sessionId);
      return null;
    }, {
      isActive: (sessionId, lane) => sessionId === 'session-a' && lane === laneA,
      setTimeout: (cb, ms) => timers.setTimeout(cb, ms),
      clearTimeout: id => timers.clearTimeout(id),
    });

    // The active cold lane settles unhydrated: the delayed chain arms.
    recovery.onHydrationSettled('session-a', laneA);
    assert.equal(timers.count, 1, 'precondition: the delayed retry is armed for the active cold lane');

    // A hydrated background session completes a turn: it must NOT touch the
    // armed owner's timer.
    recovery.onChatDone('session-b', laneB);
    assert.equal(timers.count, 1, 'a hydrated background chat:done must not clear the armed owner timer');

    // A background hydration settle must not reset the chain either.
    recovery.onHydrationSettled('session-b', laneB);
    assert.equal(timers.count, 1, 'a background hydration settle must not clear the armed owner timer');

    // The armed retry still fires and reloads the owning session.
    assert.equal(timers.runNext(), true);
    await flushMicrotasks();
    await flushMicrotasks();
    assert.deepEqual(reloads, ['session-a'], 'the owner retry fired for the owning session');
    recovery.cancel();
  });

  await test('owning chat:done still resets the chain and hydrated owner completion still stops it', async () => {
    const lane = createNativeLane();
    const timers = createFakeTimers();
    const reloads = [];
    const recovery = createNativeColdHydrationRecovery(async sessionId => {
      reloads.push(sessionId);
      return null;
    }, {
      isActive: (sessionId, laneArg) => sessionId === 'session-a' && laneArg === lane,
      setTimeout: (cb, ms) => timers.setTimeout(cb, ms),
      clearTimeout: id => timers.clearTimeout(id),
    });
    recovery.onHydrationSettled('session-a', lane);
    assert.equal(timers.count, 1);
    // The OWNER's chat:done (still unhydrated) resets and reloads directly.
    recovery.onChatDone('session-a', lane);
    assert.equal(timers.count, 0, 'owner chat:done resets the armed chain');
    await flushMicrotasks();
    await flushMicrotasks();
    assert.deepEqual(reloads, ['session-a']);
    // Owner arms again, then hydrates: the completion stops the chain.
    recovery.onHydrationSettled('session-a', lane);
    assert.equal(timers.count, 1);
    lane.hydrated = true;
    recovery.onChatDone('session-a', lane);
    assert.equal(timers.count, 0, 'owner hydrated completion stops the chain');
    recovery.cancel();
  });

  // Round-16 review P2 (F9): a failed reread must never adopt the first-read
  // snapshot. Reaching the reread loop means the epoch moved, so live events
  // (a newer answer/completion) landed during the timeline wait; hydrating
  // from the superseded body would erase them. Keep the live items and let
  // the cold-hydration recovery chain retry within its budget.
  await test('reread IPC failure keeps live items instead of adopting the superseded first read', async () => {
    const lane = createNativeLane();
    const laneEpochAtReadStart = 3;
    lane.timelineReadEpoch = 5;
    // Newer live answer + completion landed during the timeline wait.
    applyNativeChatEvent(lane, 'chat:turn_started', { session_id: SESSION_ID, turn_id: 'turn-live' });
    applyNativeChatEvent(lane, 'chat:delta', { session_id: SESSION_ID, text: 'Newer live answer' });
    applyNativeChatEvent(lane, 'chat:done', { session_id: SESSION_ID, status: 'Completed' });
    const liveItemsBefore = [...lane.items];
    let rereads = 0;
    const result = await resolveNativeHydrationSnapshot(lane, laneEpochAtReadStart, OLD_SAVED, {
      reread: async () => {
        rereads += 1;
        throw new Error('reread transport down');
      },
      sleep: async () => {},
      isCurrent: () => true,
    });
    assert.equal(rereads, 1, 'no retry on transport errors');
    assert.deepEqual(result, { saved: null, skip: true, aborted: false },
      'a failed reread must skip instead of adopting the superseded first read');
    assert.equal(lane.hydrated, false, 'the lane is left for the recovery chain to retry');
    assert.deepEqual(lane.items, liveItemsBefore, 'live items (the newer answer) stay intact');
    assert.ok(lane.items.some(item => item.type === 'assistant' && item.text === 'Newer live answer'),
      'the newer live answer was not overwritten by the stale first read');
  });

  // PR #940 round-31 review P2 (finding 5): a cold native session can inherit
  // an exhausted retry budget. The controller instance is shared across
  // native lanes, but the bounded-chain budget (nextDelayedStep) and the
  // in-flight flag were SINGLETON state: with session A's third delayed
  // recovery still in flight, the freshly opened session B got no chat:done
  // recovery (the shared in-flight flag returned early), no delayed chain
  // (the shared step was exhausted by A), and A's late response could not
  // hydrate B — with no further events, lane.hydrated stayed false and
  // sending stayed disabled. Budget and in-flight state must be tracked PER
  // LANE.
  await test('finding 5: a lane opened while another lane\'s final recovery reload is pending keeps its own budget', async () => {
    const timers = createFakeTimers();
    const laneA = createNativeLane();
    const laneB = createNativeLane();
    const active = { id: SESSION_ID, lane: laneA };
    const reloads = [];
    const gates = [];
    const recovery = createNativeColdHydrationRecovery(sessionId => {
      reloads.push(sessionId);
      const gate = deferred();
      gates.push(gate);
      return gate.promise;
    }, {
      isActive: (sessionId, laneArg) => active.id === sessionId && active.lane === laneArg,
      delaysMs: [10, 20, 30],
      setTimeout: (cb, ms) => timers.setTimeout(cb, ms),
      clearTimeout: id => timers.clearTimeout(id),
    });

    // Lane A's chain runs to its third delayed recovery, which stays in
    // flight (held gate) while the user switches sessions. Every reload
    // settle pairs with onHydrationSettled exactly like the production
    // loadSession tail does.
    recovery.onHydrationSettled(SESSION_ID, laneA);
    assert.equal(timers.count, 1, 'precondition: A arms its first delayed retry');
    timers.runNext();
    await flushMicrotasks();
    gates[0].resolve(null);
    await flushMicrotasks();
    recovery.onHydrationSettled(SESSION_ID, laneA);
    assert.deepEqual(timers.delays(), [20], 'A advances to its second retry');
    timers.runNext();
    await flushMicrotasks();
    gates[1].resolve(null);
    await flushMicrotasks();
    recovery.onHydrationSettled(SESSION_ID, laneA);
    assert.deepEqual(timers.delays(), [30], 'A advances to its third retry');
    timers.runNext();
    await flushMicrotasks();
    assert.deepEqual(reloads, [SESSION_ID, SESSION_ID, SESSION_ID],
      'precondition: A is executing its third delayed recovery');
    assert.equal(timers.count, 0, 'A has no armed timer while the reload is in flight');

    // The switch: B becomes the active lane while A's final reload is still
    // pending.
    active.id = 'session-b';
    active.lane = laneB;

    // B receives a completion during its initial timeline read.
    recovery.onChatDone('session-b', laneB);
    await flushMicrotasks();
    assert.deepEqual(
      reloads,
      [SESSION_ID, SESSION_ID, SESSION_ID, 'session-b'],
      'B must start its own chat:done recovery while A\'s reload is still in flight',
    );

    // B's reread fails once and the hydration settles with a skip: B must
    // arm its OWN bounded chain from its own (fresh) budget.
    gates[3].resolve(null);
    await flushMicrotasks();
    recovery.onHydrationSettled('session-b', laneB);
    assert.deepEqual(timers.delays(), [10], 'B arms its own chain at the first delay');

    // A's late reload settles: it must not disturb B's armed chain.
    gates[2].resolve(null);
    await flushMicrotasks();
    recovery.onHydrationSettled(SESSION_ID, laneA);
    assert.equal(timers.count, 1, 'B\'s armed chain survives A\'s late settlement');
    assert.deepEqual(timers.delays(), [10], 'the surviving chain is B\'s');

    // B's retry fires and heals the lane; no further timers remain.
    timers.runNext();
    await flushMicrotasks();
    assert.deepEqual(reloads.filter(id => id === 'session-b').length, 2,
      'B recovered through its own chat:done reload plus one delayed retry');
    laneB.hydrated = true;
    gates[4].resolve(null);
    await flushMicrotasks();
    recovery.onHydrationSettled('session-b', laneB);
    assert.equal(timers.count, 0, 'a hydrated B stops its chain');
    recovery.cancel();
  });

  // PR #940 round-36 review P2 (finding 4): a stale activation's recovery
  // state must not poison the re-activated session. Leave A while its third
  // delayed reload is in flight, switch to B, return to A before the old
  // response arrives: the spent step budget used to survive the switch, the
  // completion arriving during the new initial read was swallowed by the
  // stale in-flight flag (the onChatDone gate), the obsolete response
  // resolved without any retry, and the fresh read's settle found all three
  // steps spent — no timer, lane still cold, sending disabled with no further
  // event. The view now resets the lane's recovery on the session-switch edge
  // and a stale reload's settlement can no longer touch the current flight.
  await test('re-activation resets the spent recovery budget; the stale reload neither gates completion nor exhausts the fresh chain', async () => {
    const lane = createNativeLane();
    const timers = createFakeTimers();
    const state = { activeSessionId: SESSION_ID, requestEpoch: 0 };
    let loadCalls = 0;
    let churn = true; // every read skips hydration while the turn churn continues
    let thirdReloadGate = null;

    const bumpTurnBoundary = label => {
      applyNativeChatEvent(lane, 'chat:turn_started', { session_id: SESSION_ID, turn_id: label });
    };

    const runLoadSession = async () => {
      loadCalls += 1;
      const call = loadCalls;
      const readEpoch = state.requestEpoch;
      const laneEpoch = lane.timelineReadEpoch || 0;
      if (call === 4) {
        // The third delayed reload: still pending when the user switches
        // away and back (the reviewer's "leave during its third delayed
        // reload, return before the old response arrives").
        thirdReloadGate = deferred();
        await thirdReloadGate.promise;
      }
      if (churn) bumpTurnBoundary(`first-churn-${call}`);
      const hydration = await resolveNativeHydrationSnapshot(lane, laneEpoch, structuredClone(OLD_SAVED), {
        reread: async () => {
          if (churn) bumpTurnBoundary(`reread-churn-${call}`);
          return structuredClone(STALE_PRETURN_REREAD);
        },
        sleep: async () => {},
        isCurrent: () => state.requestEpoch === readEpoch,
      });
      if (hydration.aborted) return null;
      // CodexAcpView.jsx stale guard: a superseded read nulls out before the
      // hydration settle hook ever runs.
      if (state.requestEpoch !== readEpoch) return null;
      if (!hydration.skip) {
        hydrateNativeLane(lane, hydration.saved,
          (lane.timelineReadEpoch || 0) === laneEpoch
            ? CONSISTENT_TIMELINE.map(event => ({ ...event }))
            : lane.timeline);
      }
      recovery.onHydrationSettled(SESSION_ID, lane);
      return hydration;
    };

    const guardedReload = sessionId => (
      state.activeSessionId === sessionId ? runLoadSession() : Promise.resolve(null)
    );

    const recovery = createNativeColdHydrationRecovery(guardedReload, {
      isActive: (sessionId, laneArg) => state.activeSessionId === sessionId && laneArg === lane,
      setTimeout: (cb, ms) => timers.setTimeout(cb, ms),
      clearTimeout: id => timers.clearTimeout(id),
    });

    // Phase 1 — the initial read churns through its rereads and the bounded
    // delayed chain runs three reloads; the third stays in flight.
    runLoadSession();
    await flushMicrotasks();
    assert.equal(loadCalls, 1, 'fixture: the initial churn read skipped');
    assert.equal(lane.hydrated, false, 'fixture: the lane is cold');
    assert.deepEqual(timers.delays(), [300], 'fixture: the delayed chain armed');
    timers.runNext();
    await flushMicrotasks();
    timers.runNext();
    await flushMicrotasks();
    assert.equal(loadCalls, 3, 'fixture: two delayed reloads ran');
    timers.runNext();
    await flushMicrotasks();
    assert.equal(loadCalls, 4, 'fixture: the third delayed reload started');
    assert.ok(thirdReloadGate, 'fixture: the third delayed reload is in flight');

    // Phase 2 — switch to B, then return to A before the old response
    // arrives. The view's session-switch edge resets the lane's recovery
    // state (pre-fix this hook did not exist, which is the defect).
    state.activeSessionId = 'B';
    state.requestEpoch += 1;
    state.activeSessionId = SESSION_ID;
    state.requestEpoch += 1;
    if (typeof recovery.beginLaneActivation === 'function') {
      recovery.beginLaneActivation(lane);
    }

    // Phase 3 — the fresh activation read starts, and a completion for A
    // arrives while it is still in flight.
    const newRead = runLoadSession();
    await flushMicrotasks();
    const loadsAfterNewReadStarted = loadCalls;
    applyNativeChatEvent(lane, 'chat:done', { session_id: SESSION_ID, status: 'Completed' });
    recovery.onChatDone(SESSION_ID, lane);
    await flushMicrotasks();
    assert.ok(
      loadCalls > loadsAfterNewReadStarted,
      'the completion during the fresh read must not be swallowed by the stale in-flight reload',
    );

    // The obsolete response arrives late (nulls out at the stale guard) and
    // the fresh read settles with a skip.
    thirdReloadGate.resolve();
    await flushMicrotasks();
    await newRead;
    await flushMicrotasks();
    assert.deepEqual(
      timers.delays(),
      [300],
      'the fresh read must settle into a RESET budget, not the spent three-step chain',
    );

    // The churn subsides; the armed retry heals the lane and sending
    // re-enables.
    churn = false;
    timers.runNext();
    for (let i = 0; i < 20 && !lane.hydrated; i += 1) await flushMicrotasks();
    assert.equal(lane.hydrated, true, 'the re-activated session self-heals');
    assert.equal(Boolean(SESSION_ID && lane.hydrated), true, 'sessionReady flips so sending re-enables');
    assert.equal(timers.count, 0, 'no further timers once hydrated');
  });

  await test('CodexAcpView wires recovery into loadSession, guardedReload, chat:done, and unmount cleanup', () => {
    const viewSource = readFileSync(path.join(root, 'src', 'features', 'codex', 'CodexAcpView.jsx'), 'utf8');
    assert.ok(viewSource.includes('createNativeColdHydrationRecovery('), 'CodexAcpView constructs the recovery scheduler');
    assert.ok(viewSource.includes('sessionId => guardedReload(sessionId)'), 'recovery reload reuses guardedReload ownership check');
    assert.ok(viewSource.includes('coldHydrationRecoveryRef.current?.onHydrationSettled(id, lane);'),
      'loadSession reports settled hydration so skips arm recovery');
    assert.match(viewSource, /if \(name === 'chat:done'\) \{[^}]*coldHydrationRecoveryRef\.current\?\.onChatDone\(sessionId, lane\);/,
      'chat:done event listener notifies recovery scheduler');
    assert.ok(viewSource.includes('recovery?.cancel()'), 'unmount cleanup cancels pending recovery timers');
    assert.ok(
      viewSource.includes('beginLaneActivation'),
      'the session-switch edge resets the lane recovery state (round-36 finding 4)',
    );
  });
} finally {
  rmSync(temp, { recursive: true, force: true });
}
