import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import './helpers/i18n-all.js';
import * as modelRecovery from '../src/features/conversation/model-recovery.js';
import {
  isRecoveryNoticeClosedInTimeline,
  filterUnclosedRecoveryItems,
  analyzeRecoveryTimeline,
  restoreChildRecoveryNotices,
  upsertRecoveryNotice,
  sameRecoveryReceiptIdentity,
} from '../src/features/conversation/model-recovery.js';
import {
  createNativeLane,
  applyNativeChatEvent,
  appendLocalUserMessage,
  removeLocalUserMessage,
  hydrateNativeLane,
  projectNativeLane,
  loadNativeSessionLaneSnapshot,
} from '../src/features/codex/code-native-lane.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.join(here, '..');
const readSrc = relative => fs.readFileSync(path.join(appRoot, relative), 'utf8');
const deadline = Date.now() + 120_000;

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

const userMsg = text => ({ role: 'user', content: [{ type: 'text', text }] });
const visibleWaits = items => items.filter(item => (
  item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly
));

function bootWebBridge() {
  const storage = new Map();
  const localStorage = {
    getItem(key) { return storage.has(key) ? storage.get(key) : null; },
    setItem(key, value) { storage.set(key, String(value)); },
    removeItem(key) { storage.delete(key); },
  };
  const documentObject = {
    readyState: 'loading',
    addEventListener() {},
    createElement() { return { click() {}, remove() {}, style: {}, setAttribute() {} }; },
    body: { appendChild() {} },
  };
  const handlers = {};
  const listeners = {};
  const windowListeners = {};
  const commandAliases = {
    web_access_list_sessions: 'list_sessions',
    web_access_create_session: 'create_session',
    web_access_load_session_chunk: 'load_session_chunk',
  };
  const resolveCommand = name => commandAliases[name] || name;
  const windowObject = {
    PinvouPlatform: {
      kind: 'web', isWeb: true, capabilities: {},
      can: () => false, canInvoke: () => false, areInvokeCapabilitiesReady: () => true,
    },
    __TAURI__: {
      core: { invoke: (name, args) => {
        const command = resolveCommand(name);
        if (handlers[command]) return handlers[command](args);
        if (handlers[name]) return handlers[name](args);
        return Promise.resolve(null);
      } },
      event: { listen: async (name, fn) => { (listeners[name] = listeners[name] || []).push(fn); return function () {}; } },
      dialog: { open: async () => null },
    },
    location: { search: '', href: 'https://example.test/pinvou3/remote/' },
    localStorage,
    crypto: { randomUUID: () => '00000000-0000-4000-8000-000000000000' },
    performance: { now: () => 0 },
    atob: value => Buffer.from(String(value), 'base64').toString('binary'),
    btoa: value => Buffer.from(String(value), 'binary').toString('base64'),
    addEventListener(name, listener) { (windowListeners[name] = windowListeners[name] || []).push(listener); },
    removeEventListener(name, listener) { windowListeners[name] = (windowListeners[name] || []).filter(candidate => candidate !== listener); },
    dispatchEvent(event) { [...(windowListeners[event.type] || [])].forEach(listener => listener(event)); return true; },
    setTimeout,
    clearTimeout,
  };
  const context = vm.createContext({
    PinvouModelRecovery: modelRecovery,
    window: windowObject,
    document: documentObject,
    navigator: { mediaDevices: null },
    localStorage,
    console,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    structuredClone,
    URL,
    URLSearchParams,
    Blob,
    Uint8Array,
    ArrayBuffer,
    TextEncoder,
    TextDecoder,
  });
  vm.runInContext(readSrc('src/shared/bridge-shared-helpers.js'), context);
  vm.runInContext(readSrc('src/shared/bridge-messages.js'), context);
  vm.runInContext(readSrc('src/platform/web/bridge.js'), context);
  vm.runInContext(readSrc('src/platform/web/bridge/turn-terminal.js'), context);
  const flat = windowObject.TauriBridge;
  vm.runInContext(readSrc('src/platform/web/bridge/domain-adapter.js'), context);
  const api = windowObject.TauriBridge;
  return {
    flat,
    view() { return flat.getState(); },
    emit(name, payload) { (listeners[name] || []).forEach(fn => fn({ event: name, payload })); },
    setHandler(name, fn) { handlers[name] = fn; },
    sessions: api.sessions,
  };
}

function chunkResponse(saved) {
  const encoded = Buffer.from(JSON.stringify(saved), 'utf8');
  return {
    offset: 0, total: encoded.length, download_id: 'dl-recovery-review',
    data_base64: encoded.toString('base64'), eof: true,
  };
}

function savedChunk(id, revision = 'fixture-rev-1') {
  return chunkResponse({
    metadata: { id, title: id },
    artifacts: [],
    transcript_revision: revision,
    messages: [userMsg('Durable parent turn')],
  });
}

// ── Finding 1: inner receipt.turn_id vs outer event.turn_id namespace ─────────

test('Finding 1: no-op foreground waits closed by terminal rows or assistant_done are recognized closed', () => {
  const closedByStates = ['interrupted', 'stopped', 'cancelled', 'recovered'];
  for (const state of closedByStates) {
    const waiting = { agent_id: null, turn_id: 'engine-turn-1', attempt: 2, max_attempts: 5, state: 'waiting', next_retry_at_ms: deadline };
    const timeline = [
      { turn_id: 'ui_sess_100_0', event: 'user_start', timestamp: 1000 },
      { turn_id: 'ui_sess_100_0', event: 'model_recovery', timestamp: 1001, model_recovery: waiting },
      { turn_id: 'ui_sess_100_0', event: 'model_recovery', timestamp: 1002, model_recovery: { ...waiting, state, next_retry_at_ms: null } },
    ];
    const analysis = analyzeRecoveryTimeline(timeline);
    assert.equal(isRecoveryNoticeClosedInTimeline(waiting, analysis), true, `closed by ${state} without turn filter`);
    assert.equal(isRecoveryNoticeClosedInTimeline(waiting, timeline), true, `closed by ${state} via timeline array`);
    assert.equal(analysis.isReceiptClosed(waiting, 'ui_sess_100_0'), true, 'explicit outer turn id filter still finds entry');
    assert.equal(filterUnclosedRecoveryItems([
      { type: 'system', turnErrorNotice: true, modelRecovery: waiting },
    ], timeline).length, 0, `${state} closed wait filtered out`);
  }
  const waiting = { turn_id: 'eng-xyz', attempt: 1, max_attempts: 5, state: 'waiting', next_retry_at_ms: deadline };
  const doneTimeline = [
    { turn_id: 'turn_1000_1_sess', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn_1000_1_sess', event: 'model_recovery', timestamp: 1001, model_recovery: waiting },
    { turn_id: 'turn_1000_1_sess', event: 'assistant_done', timestamp: 1002, status: 'Completed' },
  ];
  assert.equal(isRecoveryNoticeClosedInTimeline(waiting, doneTimeline), true, 'assistant_done closes no-op foreground wait');
});

test('Finding 1: native hydrateNativeLane drops closed child and foreground no-op notices', () => {
  for (const closeState of ['interrupted', 'stopped', 'cancelled', 'recovered']) {
    const lane = createNativeLane();
    const childWait = { agent_id: 'child-X', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: childWait }, { language: 'en' });
    hydrateNativeLane(lane, { messages: [userMsg('q')] }, [
      { turn_id: 'agent:child-X', event: 'model_recovery', timestamp: 1001, model_recovery: { ...childWait, turn_id: 'origin-eng-77' } },
      { turn_id: 'agent:child-X', event: 'model_recovery', timestamp: 1002, model_recovery: { ...childWait, turn_id: 'origin-eng-77', state: closeState, next_retry_at_ms: null } },
    ], { language: 'en', busy: true });
    assert.equal(lane.items.filter(item => item.modelRecovery).length, 0,
      `live child wait closed by ${closeState} receipt row (no model_recovery_terminal, no closedAgents fallback)`);
  }
  const fgWait = { state: 'waiting', attempt: 2, max_attempts: 5, turn_id: 'engine-turn-9', next_retry_at_ms: deadline };
  const lane = createNativeLane();
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: { ...fgWait, turn_id: undefined } }, { language: 'en' });
  hydrateNativeLane(lane, { messages: [userMsg('q')] }, [
    { turn_id: 'turn_outer_1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn_outer_1', event: 'model_recovery', timestamp: 1001, model_recovery: fgWait },
    { turn_id: 'turn_outer_1', event: 'model_recovery', timestamp: 1002, model_recovery: { ...fgWait, state: 'stopped', next_retry_at_ms: null } },
  ], { language: 'en', busy: true });
  assert.equal(visibleWaits(lane.items).length, 0, 'closed foreground no-op wait with inner turn_id dropped on hydrate');
});

test('Finding 1: real Web bridge reopen does not resurrect closed no-op foreground wait with inner turn_id', async () => {
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  const receipt = { state: 'waiting', attempt: 2, max_attempts: 5, turn_id: 'eng-uuid-1', next_retry_at_ms: t0 + 120_000 };
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id));
  assert.equal(await rt.sessions.switchToSession('parent'), true);
  rt.emit('chat:turn_started', { session_id: 'parent' });
  rt.emit('chat:transient_error', { session_id: 'parent', error: 'Rate limit exceeded: fixture', model_recovery: receipt });
  assert.equal(visibleWaits(rt.view().chatItems).length, 1);
  const outerTurnId = rt.view().activeTurnTimelineId;
  assert.ok(outerTurnId && outerTurnId !== receipt.turn_id, 'outer turn id differs from inner receipt turn_id');
  assert.equal(await rt.sessions.switchToSession('other'), true);
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: outerTurnId, event: 'user_start', timestamp: t0 },
    { turn_id: outerTurnId, event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
    { turn_id: outerTurnId, event: 'model_recovery', timestamp: t0 + 20, model_recovery: { ...receipt, state: 'interrupted', next_retry_at_ms: null } },
    { turn_id: outerTurnId, event: 'assistant_done', timestamp: t0 + 30, status: 'Interrupted' },
  ]);
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id, 'fixture-rev-2'));
  assert.equal(await rt.sessions.switchToSession('parent'), true);
  assert.equal(visibleWaits(rt.view().chatItems).length, 0, 'reopened session must not show a stranded retry wait bubble');
});

// ── Finding 2: adoption stays on genuine single-lineage transitions ──────────

test('Finding 2: interleaved no-op tool wait, op main wait, and no-op tool recovered keep main wait open', () => {
  const toolWait = { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const mainWait = { operation_id: 'op-main', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const toolRec = { ...toolWait, state: 'recovered', next_retry_at_ms: null };
  const timeline = [
    { turn_id: 'turn_1000_1_sess', event: 'user_start', timestamp: 990 },
    { turn_id: 'turn_1000_1_sess', event: 'model_recovery', timestamp: 1000, model_recovery: toolWait },
    { turn_id: 'turn_1000_1_sess', event: 'model_recovery', timestamp: 1100, model_recovery: mainWait },
    { turn_id: 'turn_1000_1_sess', event: 'model_recovery', timestamp: 1200, model_recovery: toolRec },
  ];
  const analysis = analyzeRecoveryTimeline(timeline);
  assert.equal(analysis.isReceiptClosed(mainWait), false, 'op-main lineage never merged or closed by unrelated tool recovery');
  assert.deepEqual(analysis.waitingForegroundEntries().map(entry => entry.receipt.operation_id), ['op-main']);

  const lane = createNativeLane();
  for (const receipt of [toolWait, mainWait]) {
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: receipt }, { language: 'en' });
  }
  hydrateNativeLane(lane, { messages: [userMsg('hi')] }, timeline, { language: 'en', busy: true });
  const openMain = lane.items.filter(item => item.modelRecovery?.operation_id === 'op-main' && item.modelRecovery.state === 'waiting');
  assert.equal(openMain.length, 1, 'native hydration keeps op-main visible after tool recovery');
});

test('Finding 2: adoption refuses closed targets and concurrent lineage hijack', () => {
  // Two concurrent no-op/op child lineages on the same agent/attempt stay separate in both orders.
  for (const order of ['no-op-first', 'op-first']) {
    const a = { turn_id: 'agent:c1', event: 'model_recovery', timestamp: 1000, model_recovery: { agent_id: 'c1', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline } };
    const b = { turn_id: 'agent:c1', event: 'model_recovery', timestamp: 1010, model_recovery: { agent_id: 'c1', operation_id: 'op-B', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline + 60_000 } };
    const rows = order === 'no-op-first' ? [a, b] : [b, a];
    const analysis = analyzeRecoveryTimeline(rows);
    assert.equal(analysis.entries.length, 2, `distinct concurrent lineages not merged (${order})`);
    assert.equal(analysis.entries.filter(entry => !entry.closed).length, 2);
  }
  // Closed candidate is never adopted into and never reopened by adoption.
  const closedTarget = analyzeRecoveryTimeline([
    { turn_id: 'turn-1', event: 'user_start', timestamp: 1 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 2, model_recovery: { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline } },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 3, model_recovery: { state: 'recovered', attempt: 2, max_attempts: 20, next_retry_at_ms: null } },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 4, model_recovery: { operation_id: 'late-op', state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline } },
  ]);
  assert.equal(closedTarget.isReceiptClosed({ operation_id: 'late-op', attempt: 2, max_attempts: 20 }), false,
    'closed no-op entry is not hijacked by unrelated op receipt');
  assert.equal(closedTarget.entries[0].closedState, 'recovered', 'prior closed entry state untouched');
});

test('Finding 2: op-less waiting heartbeat mirrors onto a unique open op-keyed entry inside the 5s window', () => {
  // Positive mirror shape (the >5s refusal boundary is pinned by the
  // companion negative below): an op-less waiting heartbeat arriving after a
  // unique open op-keyed waiting entry on the same outer turn adopts that
  // entry in place when the retry deadlines sit within 5s of each other (3s
  // here); the entry keeps its operation_id and the newer heartbeat receipt
  // wins.
  // Cross-reference: the same adoptReceiptEntry mirror spec is asserted in
  // code_native_lane.test.mjs (Round-2 MAJOR block), which owns the unique
  // hydration round-trip leg; this file owns the analyzer-level boundaries
  // including the 5s-window negatives. A mirror-window change must update
  // both files.
  const opWait = {
    operation_id: 'op-mirror-3s', state: 'waiting', attempt: 1, max_attempts: 20,
    next_retry_at_ms: 1900000000000,
  };
  const lateHeartbeat = { state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: 1900000003000 };
  const mirror = analyzeRecoveryTimeline([
    { turn_id: 'turn-mirror-3s', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-mirror-3s', event: 'model_recovery', timestamp: 1001, model_recovery: opWait },
    { turn_id: 'turn-mirror-3s', event: 'model_recovery', timestamp: 1002, model_recovery: lateHeartbeat },
  ]);
  assert.equal(mirror.entries.length, 1, 'a 3s-deadline heartbeat mirrors onto the unique open op-keyed entry');
  assert.equal(mirror.entries[0].receipt.operation_id, 'op-mirror-3s', 'the mirrored entry keeps the operation identity');
  assert.equal(mirror.entries[0].receipt.next_retry_at_ms, 1900000003000, 'the newer heartbeat receipt wins in place');
  assert.deepEqual(mirror.waitingForegroundReceipts().map(receipt => receipt.operation_id), ['op-mirror-3s'],
    'the mirrored lineage reports exactly one waiting foreground card');

  // Boundary-adjacent positive (pins the 5000ms window constant from below):
  // a 4.9s deadline gap is still inside the mirror window and must adopt —
  // tightening the window below 4.9s (or changing its units) fails here.
  const nearWait = {
    operation_id: 'op-mirror-4p9s', state: 'waiting', attempt: 1, max_attempts: 20,
    next_retry_at_ms: 1900000000000,
  };
  const nearHeartbeat = { state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: 1900000004900 };
  const nearMirror = analyzeRecoveryTimeline([
    { turn_id: 'turn-mirror-4p9s', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-mirror-4p9s', event: 'model_recovery', timestamp: 1001, model_recovery: nearWait },
    { turn_id: 'turn-mirror-4p9s', event: 'model_recovery', timestamp: 1002, model_recovery: nearHeartbeat },
  ]);
  assert.equal(nearMirror.entries.length, 1, 'a 4.9s-deadline heartbeat still mirrors (inside the 5s window)');
  assert.equal(nearMirror.entries[0].receipt.operation_id, 'op-mirror-4p9s',
    'the boundary-adjacent mirrored entry keeps the operation identity');
  assert.equal(nearMirror.entries[0].receipt.next_retry_at_ms, 1900000004900,
    'the newer heartbeat receipt wins in place at the boundary-adjacent gap');
});

test('Finding 2: op-less waiting heartbeat with a retry deadline over 5s off never mirrors', () => {
  // The mirror-window boundary negative (model-recovery.js adoptReceiptEntry:
  // Math.abs(leftRetry - rightRetry) > 5000 refuses): the positive shape
  // above cited a "60s-gap negative above" that did not exist — this is that
  // negative. A 20s deadline gap (> the 5s mirror window, well inside any
  // widened boundary) is realistic backoff progression, not a same-wait
  // mirror: the op-less heartbeat must stay its own entry, the op-keyed entry
  // keeps its identity and its older deadline, and both stay open (render-
  // both lets closure heal the stale row).
  const opWait = {
    operation_id: 'op-mirror-20s', state: 'waiting', attempt: 1, max_attempts: 20,
    next_retry_at_ms: 1900000000000,
  };
  const lateHeartbeat = { state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: 1900000020000 };
  const mirror = analyzeRecoveryTimeline([
    { turn_id: 'turn-mirror-20s', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-mirror-20s', event: 'model_recovery', timestamp: 1001, model_recovery: opWait },
    { turn_id: 'turn-mirror-20s', event: 'model_recovery', timestamp: 1002, model_recovery: lateHeartbeat },
  ]);
  assert.equal(mirror.entries.length, 2, 'a 20s-deadline heartbeat never mirrors onto the op-keyed entry');
  const opEntry = mirror.entries.find(entry => entry.receipt.operation_id === 'op-mirror-20s');
  assert.ok(opEntry, 'the op-keyed entry survives the refused mirror');
  assert.equal(opEntry.receipt.next_retry_at_ms, 1900000000000, 'the op entry keeps its own (older) deadline');
  assert.equal(opEntry.receipt.attempt, 1, 'the op entry keeps its own attempt');
  assert.deepEqual(mirror.waitingForegroundReceipts().map(receipt => receipt.operation_id || null),
    ['op-mirror-20s', null],
    'both open lineages report waiting foreground cards (render-both, closure heals the stale row)');

  // Boundary-adjacent negative (pins the 5000ms window constant from above):
  // a 6s deadline gap sits just outside the 5s mirror window — widening the
  // window (e.g. to 15s) would admit it and fail this pin. Still realistic
  // backoff progression, not a same-wait mirror.
  const justOverWait = {
    operation_id: 'op-mirror-6s', state: 'waiting', attempt: 1, max_attempts: 20,
    next_retry_at_ms: 1900000000000,
  };
  const justOverHeartbeat = { state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: 1900000006000 };
  const justOverMirror = analyzeRecoveryTimeline([
    { turn_id: 'turn-mirror-6s', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-mirror-6s', event: 'model_recovery', timestamp: 1001, model_recovery: justOverWait },
    { turn_id: 'turn-mirror-6s', event: 'model_recovery', timestamp: 1002, model_recovery: justOverHeartbeat },
  ]);
  assert.equal(justOverMirror.entries.length, 2, 'a 6s-deadline heartbeat never mirrors (just outside the 5s window)');
  const justOverOpEntry = justOverMirror.entries.find(entry => entry.receipt.operation_id === 'op-mirror-6s');
  assert.ok(justOverOpEntry, 'the op-keyed entry survives the refused 6s mirror');
  assert.equal(justOverOpEntry.receipt.next_retry_at_ms, 1900000000000,
    'the op entry keeps its own (older) deadline at the boundary-adjacent gap');
  assert.deepEqual(justOverMirror.waitingForegroundReceipts().map(receipt => receipt.operation_id || null),
    ['op-mirror-6s', null],
    'both open lineages report waiting foreground cards after the refused 6s mirror');
});

// ── Finding 3: child no-op lineage spans attempts; rollback key carries turn ─

test('Finding 3: child no-op retry updates one notice card and one analyzer entry across attempts', () => {
  const items = [];
  const add = (text, extra) => items.push({ text, ...extra });
  const base = { agent_id: 'child-1', max_attempts: 5, next_retry_at_ms: deadline };
  upsertRecoveryNotice({ ...base, state: 'waiting', attempt: 1 }, items, add, 'en', 'agent:child-1');
  upsertRecoveryNotice({ ...base, state: 'waiting', attempt: 2 }, items, add, 'en', 'agent:child-1');
  assert.equal(items.length, 1, 'attempt 2 updates attempt 1 card in place');
  assert.equal(items[0].modelRecovery.attempt, 2);
  upsertRecoveryNotice({ ...base, state: 'stopped', attempt: 2, next_retry_at_ms: null }, items, add, 'en', 'agent:child-1');
  assert.equal(items.length, 1);
  assert.equal(items[0].modelRecovery.state, 'stopped');

  const analysis = analyzeRecoveryTimeline([
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 1, model_recovery: { ...base, state: 'waiting', attempt: 1 } },
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 2, model_recovery: { ...base, state: 'waiting', attempt: 2 } },
  ]);
  assert.equal(analysis.entries.length, 1, 'one child lineage entry');
  assert.equal(analysis.entries[0].receipt.attempt, 2);
  assert.equal(analysis.waitingForegroundEntries().length, 0, 'child entries never in foreground list');

  const closedAnalysis = analyzeRecoveryTimeline([
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 1, model_recovery: { ...base, state: 'waiting', attempt: 1 } },
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 2, model_recovery: { ...base, state: 'waiting', attempt: 2 } },
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 3, model_recovery: { ...base, state: 'stopped', attempt: 2, next_retry_at_ms: null } },
  ]);
  assert.equal(closedAnalysis.entries.filter(entry => !entry.closed).length, 0, 'terminal closes lineage across attempts');
  assert.equal(closedAnalysis.isReceiptClosed({ ...base, state: 'waiting', attempt: 1 }), true);

  // Higher-attempt recovered also closes prior open child attempt without stranding entry.
  const recAnalysis = analyzeRecoveryTimeline([
    { turn_id: 'agent:child-2', event: 'model_recovery', timestamp: 1, model_recovery: { ...base, agent_id: 'child-2', state: 'waiting', attempt: 1 } },
    { turn_id: 'agent:child-2', event: 'model_recovery', timestamp: 2, model_recovery: { ...base, agent_id: 'child-2', state: 'recovered', attempt: 2, next_retry_at_ms: null } },
  ]);
  assert.equal(recAnalysis.entries.filter(entry => !entry.closed).length, 0);
});

test('Finding 3: restoreChildRecoveryNotices keys no-op items by turn and never cross-assigns', () => {
  const previous = [
    { text: 'A', modelRecovery: { state: 'interrupted', attempt: 1, max_attempts: 5, turn_id: 'turn-A' } },
    { text: 'B', modelRecovery: { state: 'interrupted', attempt: 1, max_attempts: 5, turn_id: 'turn-B' } },
  ];
  const current = [
    { text: 'B-live', modelRecovery: { state: 'waiting', attempt: 1, max_attempts: 5, turn_id: 'turn-B' } },
  ];
  const restored = restoreChildRecoveryNotices(previous, current);
  assert.equal(restored.length, 2);
  assert.equal(restored[0].modelRecovery.turn_id, 'turn-A');
  assert.equal(restored[0].text, 'A', 'turn A historical card not rewritten with turn B receipt');
  assert.equal(restored[1].modelRecovery.state, 'waiting');

  // Even without turn_id on receipts, a single current item never overwrites two previous items.
  const noTurnPrev = [
    { text: 'first', modelRecovery: { agent_id: 'c', state: 'waiting', attempt: 1, max_attempts: 5 } },
    { text: 'second', modelRecovery: { agent_id: 'c', state: 'waiting', attempt: 1, max_attempts: 5 } },
  ];
  const noTurnCurr = [{ text: 'updated', modelRecovery: { agent_id: 'c', state: 'stopped', attempt: 1, max_attempts: 5 } }];
  const out = restoreChildRecoveryNotices(noTurnPrev, noTurnCurr);
  assert.equal(out.length, 2);
  assert.equal(out[0].text, 'updated');
  assert.equal(out[0].modelRecovery.state, 'stopped');
  assert.equal(out[1].text, 'second', 'consumed current item cannot be assigned twice');
  assert.equal(out[1].modelRecovery.state, 'waiting');
});

// ── Finding 4: closure monotonicity and assistant_done turn-terminal memory ──

test('Finding 4: analyzer never regresses closed or finished turns on stale waiting', () => {
  const o1 = { operation_id: 'O1', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const afterRecovered = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'user_start', timestamp: 1 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: o1 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 3, model_recovery: { ...o1, state: 'recovered', next_retry_at_ms: null } },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 4, model_recovery: o1 },
  ]);
  assert.equal(afterRecovered.isReceiptClosed(o1), true);
  assert.equal(afterRecovered.waitingForegroundReceipts().length, 0);

  const o2 = { operation_id: 'O2', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const afterDone = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'user_start', timestamp: 1 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: o2 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: 3, status: 'Completed' },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 4, model_recovery: o2 },
  ]);
  assert.equal(afterDone.waitingForegroundEntries().length, 0, 'completed turn never reports open retry wait');
  assert.equal(isRecoveryNoticeClosedInTimeline(o2, [
    { turn_id: 'T1', event: 'user_start', timestamp: 1 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: o2 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: 3, status: 'Completed' },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 4, model_recovery: o2 },
  ]), true);

  const superseded = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'user_start', timestamp: 1 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: o2 },
    { turn_id: 'T1', event: 'user_start', timestamp: 3 },
    { turn_id: 'T2', event: 'user_start', timestamp: 4 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 5, model_recovery: o2 },
  ]);
  assert.equal(superseded.waitingForegroundEntries().length, 0, 'superseding user_start blocks stale waiting reopen');

  // Out-of-order stale row on an already superseded turn that had no entry yet.
  const lateAbandoned = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'user_start', timestamp: 1 },
    { turn_id: 'T2', event: 'user_start', timestamp: 2 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 3, model_recovery: o2 },
  ]);
  assert.equal(lateAbandoned.waitingForegroundEntries().length, 0,
    'stale waiting on previously superseded turn never opens an entry');

  // Genuine reopen contract: waiting(1) -> cancelled(2) -> waiting(3).
  const reopen = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'user_start', timestamp: 1 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: { ...o1, attempt: 1 } },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 3, model_recovery: { ...o1, state: 'cancelled', attempt: 2, next_retry_at_ms: null } },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 4, model_recovery: { ...o1, attempt: 3 } },
  ]);
  assert.equal(reopen.waitingForegroundReceipts().length, 1, 'cancelled then strictly newer waiting reopens');
  assert.equal(reopen.waitingForegroundReceipts()[0].attempt, 3);
});

test('Finding 4: upsertRecoveryNotice and end-to-end native live + hydrate ignore stale waits', () => {
  const items = [];
  const add = (text, extra) => items.push({ text, ...extra });
  const o1 = { operation_id: 'live-O1', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  upsertRecoveryNotice(o1, items, add, 'en', 'T1');
  upsertRecoveryNotice({ ...o1, state: 'recovered' }, items, add, 'en', 'T1');
  assert.equal(items[0].legacyConversationOnly, true);
  upsertRecoveryNotice(o1, items, add, 'en', 'T1');
  assert.equal(items.length, 1);
  assert.equal(items[0].legacyConversationOnly, true, 'stale waiting never clears legacyConversationOnly');
  assert.equal(items[0].modelRecovery.state, 'recovered');

  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'go');
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: o1 }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: { ...o1, state: 'recovered' } }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: o1 }, { language: 'en' });
  assert.equal(visibleWaits(lane.items).length, 0, 'live lane ignores same-attempt stale wait after recovered');

  const now = Date.now();
  // Lagging disk timeline has only the open waiting row and an earlier timestamp.
  hydrateNativeLane(lane, { messages: [userMsg('go')] }, [
    { turn_id: 'T_disk', event: 'user_start', timestamp: now - 10_000 },
    { turn_id: 'T_disk', event: 'model_recovery', timestamp: now - 9_000, model_recovery: o1 },
  ], { language: 'en', busy: true });
  assert.equal(visibleWaits(lane.items).length, 0, 'lagging disk stale waiting does not materialize fresh bubble');
  assert.equal(lane.items.filter(item => item.modelRecovery && !item.legacyConversationOnly).length, 0, 'no visible recovery bubble resurrected');

  // Timestamp-inverted local/fetched rows also keep terminal closure.
  const lane2 = createNativeLane();
  appendLocalUserMessage(lane2, 'go2');
  const opLate = { operation_id: 'op-late', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline };
  const fetchedInverted = [
    { turn_id: 'T_disk', event: 'user_start', timestamp: now - 10_000 },
    { turn_id: 'T_disk', event: 'model_recovery', timestamp: now + 5_000, model_recovery: opLate },
    { turn_id: 'T_disk', event: 'model_recovery', timestamp: now - 5_000, model_recovery: { ...opLate, state: 'stopped', next_retry_at_ms: null } },
  ];
  hydrateNativeLane(lane2, { messages: [userMsg('go2')] }, fetchedInverted, { language: 'en', busy: true });
  assert.equal(visibleWaits(lane2.items).length, 0, 'sorted timeline closes stop even when input order inverted');
});

// ── Finding 5: transitive identity and cross-turn scoped upsert ──────────────

test('Finding 5: sameRecoveryReceiptIdentity is transitive on turn triples and upsert never hijacks prior turn', () => {
  const noOp = { state: 'interrupted', attempt: 2, max_attempts: 20, next_retry_at_ms: null };
  const a = { ...noOp, turn_id: 'T1' };
  const b = { ...noOp, turn_id: null };
  const c = { ...noOp, turn_id: 'T2' };
  assert.equal(sameRecoveryReceiptIdentity(a, b), false);
  assert.equal(sameRecoveryReceiptIdentity(b, c), false);
  assert.equal(sameRecoveryReceiptIdentity(a, c), false);
  const x = { ...noOp, agent_id: 'ch' };
  const y = { ...noOp, agent_id: 'ch', turn_id: 'TY' };
  assert.equal(sameRecoveryReceiptIdentity(x, y), false, 'wildcard one-sided missing turn removed');
  assert.equal(sameRecoveryReceiptIdentity(x, { ...x, attempt: 3 }), true, 'child no-op identity is lineage scoped');

  const items = [];
  const add = (text, extra) => items.push({ text, ...extra });
  upsertRecoveryNotice(noOp, items, add, 'en', 'turn-1');
  const firstCard = items[0];
  const firstSnapshot = { text: firstCard.text, state: firstCard.modelRecovery.state, attempt: firstCard.modelRecovery.attempt };
  upsertRecoveryNotice({ ...noOp, state: 'waiting', next_retry_at_ms: deadline }, items, add, 'en', 'turn-2');
  assert.equal(items.length, 2, 'turn 2 waiting creates a new item instead of hijacking turn 1');
  assert.equal(items[0], firstCard, 'turn 1 card stays at its original position');
  assert.equal(items[0].modelRecovery.state, firstSnapshot.state);
  assert.equal(items[0].text, firstSnapshot.text);
  assert.equal(items[1].modelRecovery.state, 'waiting');
});

test('Finding 5: real Web bridge turn-2 no-op wait never overwrites turn-1 interrupted bubble', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id));
  assert.equal(await rt.sessions.switchToSession('parent'), true);
  rt.emit('chat:turn_started', { session_id: 'parent' });
  rt.emit('chat:transient_error', {
    session_id: 'parent',
    error: 'Rate limit exceeded: fixture',
    model_recovery: { state: 'interrupted', attempt: 2, max_attempts: 20, next_retry_at_ms: null },
  });
  const turn1Item = rt.view().chatItems.find(item => item.modelRecovery?.state === 'interrupted');
  assert.ok(turn1Item, 'turn 1 interrupted bubble rendered');
  rt.emit('chat:done', { session_id: 'parent', status: 'interrupted', error: 'Rate limit exceeded: fixture' });
  rt.emit('chat:turn_started', { session_id: 'parent' });
  rt.emit('chat:transient_error', {
    session_id: 'parent',
    error: 'Rate limit exceeded: fixture',
    model_recovery: { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline },
  });
  const items = rt.view().chatItems;
  assert.equal(items.filter(item => item.modelRecovery).length, 2, 'two distinct turn recovery items coexist');
  assert.equal(items.find(item => item.modelRecovery)?.modelRecovery.state, 'interrupted');
  assert.ok(visibleWaits(items).some(item => item.modelRecovery.attempt === 2), 'turn 2 waiting card appended after history');
});

// ── Finding 6: native session open fetches fresh pending after load + fences ─

test('Finding 6: get_pending_user_inputs is fetched after load and survives live question race', async () => {
  const lane = createNativeLane();
  const loadD = deferred();
  const timelineD = deferred();
  const calls = [];
  let pendingSnapshot = [];
  const invoke = cmd => {
    calls.push(cmd);
    if (cmd === 'load_session') return loadD.promise;
    if (cmd === 'get_session_timeline') return timelineD.promise;
    if (cmd === 'get_pending_user_inputs') {
      return Promise.resolve({ busy: true, pending: pendingSnapshot });
    }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 's1', language: 'en', invoke });
  assert.equal(calls.includes('get_pending_user_inputs'), false, 'pending not fetched concurrently before load resolves');
  applyNativeChatEvent(lane, 'chat:user_input_required', {
    session_id: 's1', id: 'req-new', questions: [{ question: 'Pick one' }],
  });
  pendingSnapshot = [{ id: 'req-new', questions: [{ question: 'Pick one' }] }];
  loadD.resolve({ messages: [userMsg('hi')] });
  timelineD.resolve([]);
  const result = await run;
  assert.equal(result.stale, false);
  assert.ok(calls.indexOf('get_pending_user_inputs') > calls.indexOf('load_session'));
  const cards = result.lane.items.filter(item => item.type === 'user_input' && item.toolCallId === 'req-new');
  assert.equal(cards.length, 1, 'live question preserved exactly once');
  assert.equal(cards[0].resolved, false);
  assert.equal(result.lane.busy, true);
});

test('Finding 6: chat:done during final pending fetch fences stale busy and pending replay', async () => {
  const lane = createNativeLane();
  const pendD = deferred();
  const pendingCalled = deferred();
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('hi')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([]);
    if (cmd === 'get_pending_user_inputs') {
      pendingCalled.resolve();
      return pendD.promise;
    }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 's1', language: 'en', invoke });
  // get_pending_user_inputs is invoked after terminalFence capture, so resolving
  // here deterministically guarantees the fence was captured (no timer needed).
  await pendingCalled.promise;
  applyNativeChatEvent(lane, 'chat:done', { session_id: 's1', status: 'Completed' }, { language: 'en' });
  assert.equal(lane.busy, false);
  pendD.resolve({ busy: true, pending: [{ id: 'req-stale', questions: [{ question: 'Late?' }] }] });
  const result = await run;
  assert.equal(result.fenceChanged, true);
  assert.equal(result.lane.busy, false, 'stale busy=true ignored after chat:done');
  assert.equal(result.lane.thinking, null);
  assert.equal(result.lane.items.filter(item => item.type === 'user_input').length, 0, 'stale question not replayed');
});

test('Finding 6: answered question card is never reset to unresolved; busy null falls back to hadLiveTurn', async () => {
  const lane = createNativeLane();
  lane.busy = true; // hadLiveTurn trace for busy:null fallback
  const saved = { messages: [
    userMsg('hi'),
    { role: 'assistant', content: [{ type: 'tool_use', id: 'req-done', name: 'request_user_input', input: { questions: [{ question: 'Done?' }] } }] },
    { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'req-done', content: 'answered' }] },
  ] };
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve(saved);
    if (cmd === 'get_session_timeline') return Promise.resolve([]);
    if (cmd === 'get_pending_user_inputs') return Promise.resolve({ busy: null, pending: [{ id: 'req-done', questions: [{ question: 'Done?' }] }] });
    return Promise.resolve([]);
  };
  const result = await loadNativeSessionLaneSnapshot({ lane, sessionId: 's1', language: 'en', invoke });
  const cards = result.lane.items.filter(item => item.type === 'user_input');
  assert.equal(cards.length, 1);
  assert.equal(cards[0].resolved, true, 'already-answered question stays resolved');
  assert.equal(result.lane.busy, true, 'non-boolean pending busy falls back to hadLiveTurn');

  // Session switch guard aborts after pending fetch without mutating lane.
  const lane2 = createNativeLane();
  let stale = false;
  const invoke2 = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('hi')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([]);
    if (cmd === 'get_pending_user_inputs') return Promise.resolve().then(() => { stale = true; return { busy: true, pending: [{ id: 'x', questions: [{ question: 'x' }] }] }; });
    return Promise.resolve([]);
  };
  const out2 = await loadNativeSessionLaneSnapshot({ lane: lane2, sessionId: 's1', language: 'en', invoke: invoke2, isStale: () => stale });
  assert.equal(out2.stale, true);
  assert.equal(Boolean(lane2.hydrated), false);
  assert.equal(lane2.items.length, 0);
});

test('Finding 6: CodexAcpView native branch delegates to loadNativeSessionLaneSnapshot', () => {
  const source = readSrc('src/features/codex/CodexAcpView.jsx');
  const callStart = source.indexOf('loadNativeSessionLaneSnapshot({');
  assert.ok(callStart >= 0, 'native branch calls loadNativeSessionLaneSnapshot');
  // Paren-count the call so the slice covers the whole argument list: a naive
  // indexOf('});') terminator truncates silently if a future argument (an
  // inline callback or object) ever contains '});' itself.
  const callOpen = source.indexOf('(', callStart);
  assert.equal(callOpen, callStart + 'loadNativeSessionLaneSnapshot'.length,
    'the call stays directly paren-opened for the depth scan');
  let callDepth = 0;
  let callEnd = -1;
  for (let i = callOpen; i < source.length; i += 1) {
    if (source[i] === '(') callDepth += 1;
    else if (source[i] === ')') {
      callDepth -= 1;
      if (callDepth === 0) { callEnd = i; break; }
    }
  }
  assert.ok(callEnd > callStart, 'native loadNativeSessionLaneSnapshot call closes cleanly (paren-balanced)');
  const nativeCallBlock = source.slice(callStart, callEnd + 1);
  assert.match(nativeCallBlock, /isStale:\s*\(\)\s*=>\s*sessionLoadRequestRef\.current\s*!==\s*requestId/,
    'native loadNativeSessionLaneSnapshot call must pass the sessionLoadRequestRef guard');
  // Truncation/overshoot tripwires: the slice must reach the final argument
  // and must not run past the argument list, so the negative asserts below
  // keep covering the whole branch even after refactors move the anchors.
  assert.match(nativeCallBlock, /authoritative:\s*options\.authoritative === true,/,
    'the slice reaches the final call argument (no silent truncation)');
  assert.ok(!nativeCallBlock.includes('replayNativePendingApprovals'),
    'the slice stops inside the call (no overshoot past the argument list)');
  const nativeBranchStart = source.lastIndexOf('if (nativeSessionIdsRef.current.has(id))', callStart);
  assert.ok(nativeBranchStart >= 0 && nativeBranchStart < callStart, 'native branch guard located before call');
  const nativeBranchBlock = source.slice(nativeBranchStart, callEnd + 1);
  assert.doesNotMatch(nativeBranchBlock, /invoke\('get_pending_user_inputs'/,
    'native branch must not race a raw get_pending_user_inputs fetch outside the snapshot loader');
});

// ── Finding 7: closedAgents cleared on new child waiting ─────────────────────

test('Finding 7: old model_recovery_terminal never suppresses a later new child waiting observation', () => {
  const oldWait = { agent_id: 'child-1', operation_id: 'op-c-old', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const newWait = { agent_id: 'child-1', turn_id: 'origin-eng-2', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const timeline = [
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 1, model_recovery: oldWait },
    { turn_id: 'agent:child-1', event: 'model_recovery_terminal', timestamp: 2, agent_id: 'child-1' },
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 3, model_recovery: newWait },
  ];
  const analysis = analyzeRecoveryTimeline(timeline);
  assert.equal(isRecoveryNoticeClosedInTimeline(oldWait, analysis), true, 'oldWait is closed by model_recovery_terminal');
  assert.equal(analysis.isReceiptClosed(oldWait, null), true, 'analyzer marks oldWait closed');
  assert.equal(isRecoveryNoticeClosedInTimeline(newWait, analysis), false);
  assert.equal(isRecoveryNoticeClosedInTimeline(newWait, timeline), false);
  const openItem = { type: 'system', turnErrorNotice: true, modelRecovery: newWait };
  const closedItem = { type: 'system', turnErrorNotice: true, modelRecovery: oldWait };
  const filtered = filterUnclosedRecoveryItems([openItem, closedItem], timeline);
  assert.equal(filtered.length, 1, 'filter keeps exactly the open item out of two distinct candidates');
  assert.equal(filtered[0], openItem, 'surviving filter item is the new open wait, not oldWait');

  // Distinct-operation new child waiting whose row is still queued in the async
  // writer (omitted from disk): closedAgents from the older terminal must fail open.
  const unpersistedOpWait = { agent_id: 'child-1', operation_id: 'op-c-brand-new', turn_id: 'origin-eng-3', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const diskWithoutNewRow = timeline.slice(0, 2);
  const unpersistedAnalysis = analyzeRecoveryTimeline(diskWithoutNewRow);
  assert.equal(isRecoveryNoticeClosedInTimeline(unpersistedOpWait, unpersistedAnalysis), false,
    'op-bearing unpersisted child wait is not closed by stale closedAgents');
  const unpersistedItem = { type: 'system', turnErrorNotice: true, modelRecovery: unpersistedOpWait };
  assert.deepEqual(filterUnclosedRecoveryItems([unpersistedItem], diskWithoutNewRow), [unpersistedItem],
    'filter keeps unpersisted op-bearing wait when disk lags behind model_recovery_terminal');

  // Entry-pool fallback coverage: the prior model_recovery row keeps an entry
  // in entriesByAgent, and the unknown outer filters miss strict matching so
  // resolveMatch resolves via its cross-turn entry-pool fallback rather than
  // reaching the closedAgents fallback in isReceiptClosed.
  const priorWaitThenTerminalDisk = [
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 1, model_recovery: { ...oldWait, operation_id: undefined } },
    { turn_id: 'agent:child-1', event: 'model_recovery_terminal', timestamp: 2, agent_id: 'child-1' },
  ];
  const lateOpLessReceipt = { agent_id: 'child-1', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  // These two assertions isolate resolveMatch's cross-turn entry-pool fallback
  // (an existing entry for child-1 is present and reopened in place); the
  // dedicated terminal-only fixture below is what isolates closedAgents.add,
  // closedAgents.delete, and the closedAgents fallback read in isReceiptClosed.
  assert.equal(analyzeRecoveryTimeline(priorWaitThenTerminalDisk).isReceiptClosed(lateOpLessReceipt, 'agent:other-outer'), true,
    'entry-pool fallback reports closed when the agent entry was closed by model_recovery_terminal');

  const reopenedDisk = [
    ...priorWaitThenTerminalDisk,
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 3, model_recovery: { ...lateOpLessReceipt, turn_id: 'origin-after-terminal' } },
  ];
  assert.equal(analyzeRecoveryTimeline(reopenedDisk).isReceiptClosed(lateOpLessReceipt, 'agent:unrelated-group'), false,
    'entry-pool fallback reports open after a later child waiting row reopens the agent entry');

  // True terminal-only disk (ONLY a model_recovery_terminal row for child-1,
  // NO prior model_recovery row): entriesByAgent has no entry for child-1, so
  // resolveMatch returns { entry: null, tiedEntries: [] } and ONLY the
  // closedAgents fallback in isReceiptClosed can decide. Removing
  // closedAgents.add or the fallback read turns these asserts RED.
  const terminalOnlyAgentDisk = [
    { turn_id: 'agent:child-1', event: 'model_recovery_terminal', timestamp: 1, agent_id: 'child-1' },
  ];
  const terminalOnlyAnalysis = analyzeRecoveryTimeline(terminalOnlyAgentDisk);
  assert.equal(terminalOnlyAnalysis.entries.length, 0,
    'terminal-only disk creates no prior entry for child-1');
  assert.equal(terminalOnlyAnalysis.isReceiptClosed(lateOpLessReceipt, 'agent:child-1'), true,
    'closedAgents fallback closes an op-less child receipt when disk holds only model_recovery_terminal');
  assert.equal(terminalOnlyAnalysis.isReceiptClosed(lateOpLessReceipt, 'agent:other-outer'), true,
    'closedAgents fallback closes an unmatched op-less child receipt on a terminal-only disk');
  assert.equal(isRecoveryNoticeClosedInTimeline(lateOpLessReceipt, terminalOnlyAgentDisk), true,
    'isRecoveryNoticeClosedInTimeline agrees on the terminal-only closedAgents fallback');

  // Clear-then-unmatched-query leg: registers a known sibling turn id
  // ('agent:other-outer') so resolveMatch short-circuits before the cross-turn
  // entry-pool fallback and leaves the query unmatched (reaching closedAgents).
  // Before any new waiting row for child-1, the unmatched query returns true
  // via closedAgents; after an accepted child waiting row triggers
  // closedAgents.delete, the exact same unmatched query returns false (removing
  // closedAgents.delete turns this leg RED). A sibling agent without a new
  // waiting row stays closed as a control.
  const terminalWithKnownOtherTurn = [
    ...terminalOnlyAgentDisk,
    { turn_id: 'agent:other-outer', event: 'model_recovery_terminal', timestamp: 2, agent_id: 'child-other' },
  ];
  assert.equal(analyzeRecoveryTimeline(terminalWithKnownOtherTurn).isReceiptClosed(lateOpLessReceipt, 'agent:other-outer'), true,
    'before a new waiting row, unmatched query on a known sibling turn is closed via closedAgents');
  const clearedAfterAcceptedWait = [
    ...terminalWithKnownOtherTurn,
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 3, model_recovery: { ...lateOpLessReceipt, turn_id: 'origin-after-terminal' } },
  ];
  assert.equal(analyzeRecoveryTimeline(clearedAfterAcceptedWait).isReceiptClosed(lateOpLessReceipt, 'agent:other-outer'), false,
    'accepted child waiting clears closedAgents so an unmatched query returns false via the fallback');
  assert.equal(analyzeRecoveryTimeline(clearedAfterAcceptedWait).isReceiptClosed({ ...lateOpLessReceipt, agent_id: 'child-other' }, 'agent:child-1'), true,
    'sibling child-other with no new waiting row stays closed through the same unmatched fallback');

  // Rejected-wait control: a stale lower-attempt waiting row is rejected by
  // applyReceiptState (accepted === false), so closedAgents.delete must NOT
  // run and the unmatched query stays closed.
  const staleWaitAttempt1 = { agent_id: 'child-1', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const activeWaitAttempt2 = { ...staleWaitAttempt1, attempt: 2 };
  const staleAfterTerminalDisk = [
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 1, model_recovery: activeWaitAttempt2 },
    { turn_id: 'agent:child-1', event: 'model_recovery_terminal', timestamp: 2, agent_id: 'child-1' },
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 3, model_recovery: staleWaitAttempt1 },
    { turn_id: 'agent:other-outer', event: 'model_recovery_terminal', timestamp: 4, agent_id: 'child-other' },
  ];
  assert.equal(analyzeRecoveryTimeline(staleAfterTerminalDisk).isReceiptClosed(staleWaitAttempt1, 'agent:other-outer'), true,
    'a rejected lower-attempt waiting row must not clear closedAgents');

  const lane = createNativeLane();
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: newWait }, { language: 'en' });
  hydrateNativeLane(lane, { messages: [userMsg('q')] }, timeline, { language: 'en', busy: false });
  assert.equal(visibleWaits(lane.items).filter(item => item.modelRecovery.agent_id === 'child-1').length, 1,
    'native hydration preserves new live child wait after old agent terminal');
});

test('Finding 7: real Web bridge reopen keeps new no-op child wait after earlier agent terminal', async () => {
  const rt = bootWebBridge();
  const oldWait = { agent_id: 'child-1', operation_id: 'op-c-old', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const newWait = { agent_id: 'child-1', turn_id: 'origin-eng-2', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id));
  await rt.sessions.switchToSession('parent');
  rt.emit('chat:transient_error', { session_id: 'parent', error: 'Rate limit exceeded: fixture', model_recovery: newWait });
  assert.equal(visibleWaits(rt.view().chatItems).length, 1);
  await rt.sessions.switchToSession('other');
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 1, model_recovery: oldWait },
    { turn_id: 'agent:child-1', event: 'model_recovery_terminal', timestamp: 2, agent_id: 'child-1' },
    { turn_id: 'agent:child-1', event: 'model_recovery', timestamp: 3, model_recovery: newWait },
  ]);
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id, 'rev-after-terminal'));
  await rt.sessions.switchToSession('parent');
  assert.equal(visibleWaits(rt.view().chatItems).filter(item => item.modelRecovery.agent_id === 'child-1').length, 1);
});

// ── Finding 8: uiTurnIndex >= 0 guard and single candidate group per lineage ──

test('Finding 8: orphaned recovery notice with uiTurnIndex -1 is appended after first user bubble', () => {
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'q1');
  applyNativeChatEvent(lane, 'chat:transient_error', {
    model_recovery: { agent_id: 'c8', operation_id: 'c8-op', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline },
  }, { language: 'en' });
  removeLocalUserMessage(lane, lane.items.find(item => item.type === 'user').id);
  appendLocalUserMessage(lane, 'q2');
  hydrateNativeLane(lane, { messages: [userMsg('q2')] }, [
    { turn_id: 'Tq2', event: 'user_start', timestamp: Date.now() },
  ], { language: 'en', busy: true });
  const noticeIdx = lane.items.findIndex(item => item.modelRecovery?.operation_id === 'c8-op');
  const userIdx = lane.items.findIndex(item => item.type === 'user');
  assert.ok(noticeIdx > userIdx, `notice at ${noticeIdx} must come after user bubble at ${userIdx}`);
});

test('Finding 8: live candidate with inner turn_id and persisted candidate with concrete turnId merge once', () => {
  const lane = createNativeLane();
  lane.items.push({
    id: 1, type: 'system', turnErrorNotice: true, text: 'live wait',
    modelRecovery: { operation_id: 'opA', turn_id: 'inner-eng-1', state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline },
  });
  lane.items.push({ id: 2, type: 'user', text: 'q' });
  hydrateNativeLane(lane, { messages: [userMsg('q')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: Date.now() - 1000 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: Date.now() - 900, model_recovery: { operation_id: 'opA', state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline } },
  ], { language: 'en', busy: true });
  const rows = lane.items.filter(item => item.modelRecovery?.operation_id === 'opA');
  assert.equal(rows.length, 1, 'no duplicate foreground notices from split turn groups');
  const turn = projectNativeLane(lane, 's1', { language: 'en' }).turns.at(-1);
  assert.equal(turn.presentation.filter(item => item.type === 'system_notice').length, 1);
});

// ── Classic hydrateLiveSession: true branch on Web bridge ────────────────────

let revisionSeq = 0;
for (const bufferBusy of [false, true]) {
  test(`Web hydrateLiveSession=true (buffer busy=${bufferBusy}) keeps open fg waits and drops closed`, async () => {
    const rt = bootWebBridge();
    const t0 = Date.now() - 60_000;
    const openNoOp = { state: 'waiting', attempt: 2, max_attempts: 5, turn_id: 'inner-open', next_retry_at_ms: t0 + 120_000 };
    const closedOp = { state: 'waiting', attempt: 1, max_attempts: 5, operation_id: 'web-live-closed-op', next_retry_at_ms: t0 + 120_000 };
    rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id, `rev-${++revisionSeq}`));
    assert.equal(await rt.sessions.switchToSession('sched-live-web'), true);
    rt.emit('chat:turn_started', { session_id: 'sched-live-web' });
    if (!bufferBusy) rt.emit('chat:done', { session_id: 'sched-live-web', status: 'running' });
    rt.emit('chat:transient_error', { session_id: 'sched-live-web', error: 'Rate limit exceeded: open', model_recovery: openNoOp });
    rt.emit('chat:transient_error', { session_id: 'sched-live-web', error: 'Rate limit exceeded: closed', model_recovery: closedOp });
    assert.equal(await rt.sessions.switchToSession('other'), true);
    rt.setHandler('get_session_timeline', async () => [
      { turn_id: 'turn-web-live', event: 'user_start', timestamp: t0 },
      { turn_id: 'turn-web-live', event: 'model_recovery', timestamp: t0 + 10, model_recovery: openNoOp },
      { turn_id: 'turn-web-live', event: 'model_recovery', timestamp: t0 + 12, model_recovery: closedOp },
      { turn_id: 'turn-web-live', event: 'model_recovery', timestamp: t0 + 14, model_recovery: { ...closedOp, state: 'recovered' } },
    ]);
    assert.equal(await rt.flat.openScheduledRunChat({
      sessionId: 'sched-live-web', status: 'running', automationId: 'task', runId: 'run',
    }, { id: 'task' }), true);
    const kept = rt.view().chatItems.filter(item => item.modelRecovery);
    assert.equal(closedOpItems(rt.view().chatItems).length, 0, 'closed op wait dropped in hydrateLiveSession branch');
    assert.equal(kept.length, 1, 'open no-op wait kept and closed wait dropped in hydrateLiveSession branch');
    assert.equal(kept[0].modelRecovery.turn_id, 'inner-open');
  });
}

function closedOpItems(items) {
  return items.filter(item => item.modelRecovery?.operation_id === 'web-live-closed-op');
}

// ── Tauri chat-events.js chat:transient_error recorder behavioral coverage ────

test('Tauri chat-events recorder writes model_recovery row with ts for foreground and skips child receipts', () => {
  const root = { PinvouModelRecovery: modelRecovery };
  const listeners = {};
  const sandbox = {
    window: root, globalThis: root, PinvouModelRecovery: modelRecovery, setTimeout, clearTimeout, console,
  };
  vm.runInNewContext([
    readSrc('src/shared/bridge-shared-helpers.js'),
    readSrc('src/shared/bridge-messages.js'),
    readSrc('src/platform/tauri/bridge/chat-events.js'),
  ].join('\n'), sandbox, { filename: 'tauri-recovery-harness.js' });
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__['chat-events'];
  assert.equal(typeof factory, 'function');
  const state = {
    settings: { language: 'en' },
    chatItems: [],
    messages: [],
    modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
    sessions: [{ id: 's1' }],
    activeSessionId: 's1',
    activeTurnTimelineId: 'ui_s1_100_0',
    turnTimeline: [{ turn_id: 'ui_s1_100_0', event: 'user_start', timestamp: Date.now() - 100, ui_turn_index: 0 }],
    artifacts: [],
    turnUsageDirty: {},
    tokens: { input: 0, max: 0 },
  };
  const defaults = {
    state,
    listen: (event, handler) => { listeners[event] = handler; },
    notify: () => {},
    onSessionEvent: (_e, fn) => fn(),
    runSyncOnSession: (_sid, fn) => fn(),
    addChatItem: item => { state.chatItems.push(item); },
    addSystemItem: (text, meta) => { state.chatItems.push({ type: 'system', text, ...meta }); },
    bt: key => key,
    timeStr: () => '',
    invoke: () => Promise.resolve({}),
    turnUsageDirty: {},
    sessionStates: {},
    itemIdSeq: { value: 0 },
    toolMeta: {},
    pendingAssistantText: { value: '' },
    pendingAssistantBlocks: { value: [] },
    currentStreamText: { value: '' },
    currentStreamId: { value: 0 },
  };
  const context = new Proxy(defaults, {
    get(target, prop) {
      if (prop in target) return target[prop];
      return () => {};
    },
  });
  factory(context);
  const foreground = { state: 'waiting', operation_id: 'tauri-fg-op', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  listeners['chat:transient_error']({
    event: 'chat:transient_error',
    payload: { session_id: 's1', error: 'Rate limit exceeded: fixture', model_recovery: foreground },
  });
  const rows = state.turnTimeline.filter(event => event.event === 'model_recovery');
  assert.equal(rows.length, 1, 'foreground recovery row recorded on turn timeline');
  assert.equal(rows[0].turn_id, 'ui_s1_100_0');
  assert.equal(rows[0].ts, new Date(rows[0].timestamp).toISOString());
  assert.equal(rows[0].model_recovery.operation_id, 'tauri-fg-op');

  for (const agentId of ['child-t', 0]) {
    listeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: { session_id: 's1', error: 'Rate limit exceeded: fixture', model_recovery: { ...foreground, agent_id: agentId } },
    });
  }
  assert.equal(state.turnTimeline.filter(event => event.event === 'model_recovery').length, 1,
    'child receipts (including agent_id 0) skipped on foreground timeline');
  const recoveryItems = state.chatItems.filter(item => item?.modelRecovery);
  assert.equal(recoveryItems.length, 3,
    'real upsertRecoveryNotice added one foreground and two child notices (agent_id 0 included)');
  assert.ok(recoveryItems.some(item => item.modelRecovery.agent_id === 0 && item.modelRecovery.state === 'waiting'),
    'agent_id 0 child notice upserted by the real shared helper');
});


// Honest-label scope note: every assertion in this fixture is green against
// the pre-PR base too (the base restoreChildRecoveryNotices already appends
// only unmatched recovery notices), so the fixture does not discriminate base
// from PR-final behavior. It pins the PR intermediate-state regression: that
// regression existed only in an intermediate state of this PR, and this
// fixture exists to fail loudly if a later change reintroduces it.
// Cross-reference: this fixture is near-duplicated by
// recovery_review_followup.test.mjs ("restoreChildRecoveryNotices preserves
// prior items in place and appends only unmatched active child waits"),
// which covers strictly more shapes (matched child update, foreground op
// preservation, streaming and optimistic drops). The unique value here is
// the waiting/waiting two-prev leg: a prev child waiting card preserved
// beside a new current child waiting card, neither matching the other.
test('Review follow-up: restoreChildRecoveryNotices appends only unmatched recovery notices', () => {
  const previous = [
    { type: 'user', text: 'old question' },
    { type: 'assistant', text: 'old answer' },
    { text: 'waiting notice', modelRecovery: { agent_id: 'c', state: 'waiting', attempt: 1, max_attempts: 5 } },
  ];
  const current = [
    { type: 'user', text: 'optimistic question' },
    { type: 'assistant', text: '', streaming: true },
    { text: 'other notice', modelRecovery: { agent_id: 'd', state: 'waiting', attempt: 1, max_attempts: 5 } },
  ];
  const restored = restoreChildRecoveryNotices(previous, current);
  assert.equal(restored.length, 4, 'prior transcript plus one unmatched recovery notice');
  assert.equal(restored[0].text, 'old question');
  assert.equal(restored[1].text, 'old answer');
  assert.equal(restored[2].modelRecovery.agent_id, 'c');
  assert.equal(restored[3].modelRecovery.agent_id, 'd');
  assert.ok(!restored.some(item => item.text === 'optimistic question'), 'optimistic user row must not duplicate');
});

test('Review follow-up: agent_id 0 is a child in the native lane owning-turn scope', () => {
  const lane = createNativeLane();
  applyNativeChatEvent(lane, 'chat:transient_error', {
    model_recovery: { state: 'waiting', agent_id: 0, attempt: 1, max_attempts: 5, next_retry_at_ms: deadline },
  }, { language: 'en' });
  const notice = lane.items.find(item => item.modelRecovery);
  assert.ok(notice, 'agent_id 0 child notice exists');
  assert.equal(notice.recoveryTurnId, 'agent:0', 'numeric 0 is a real child agent id');
  assert.equal(lane.timeline.filter(event => event.event === 'model_recovery').length, 0,
    'child receipt with agent_id 0 stays off the foreground timeline');
});

// ── Round-8 A3: hiddenPriorSettles must be attempt-aware ────────────────────
// The gate suppressed a persisted waiting candidate whenever ANY non-waiting
// prior of the same lineage existed, never comparing attempts — so it also
// suppressed a STRICTLY NEWER-attempt waiting row that the shared analyzer
// (model-recovery.js:292-295) keeps open and the live upsert
// (shouldSkipExistingUpsert:853-859) reopens in place. Mirror those exact
// attempt semantics: cancelled/stopped settled priors only settle lagging
// (<= attempt) rows; recovered/interrupted are episode-final and always
// settle; unknown attempts cannot prove a reopen and stay suppressed.

function hiddenPriorHydrationFixture(hiddenReceipt) {
  const L = 1_000_000;
  const lane = createNativeLane();
  lane.items.push(
    { id: 1, type: 'user', text: 'prompt one' },
    {
      id: 2, type: 'system', turnErrorNotice: true, legacyConversationOnly: true,
      text: 'settled card copy',
      recoveryTurnId: 'ui_t1',
      modelRecovery: hiddenReceipt,
    },
  );
  lane.timeline.push(
    { turn_id: 'ui_t1', event: 'user_start', timestamp: L },
    { turn_id: 'ui_t1', event: 'model_recovery', timestamp: L + 10, model_recovery: hiddenReceipt },
  );
  return { lane, L };
}

const fetchedNewerWaitingRow = L => ({
  turn_id: 'turn_be_1', event: 'user_start', timestamp: L - 100,
});

test('A3 fix: a hidden cancelled attempt-1 prior no longer drops a strictly newer waiting row', () => {
  const hidden = { operation_id: 'op-x', state: 'cancelled', attempt: 1, max_attempts: 5, next_retry_at_ms: null };
  const { lane, L } = hiddenPriorHydrationFixture(hidden);
  hydrateNativeLane(lane, { messages: [userMsg('prompt one')] }, [
    fetchedNewerWaitingRow(L),
    { turn_id: 'turn_be_1', event: 'model_recovery', timestamp: L + 20,
      model_recovery: { operation_id: 'op-x', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: L + 120_000 } },
  ], { language: 'en', busy: true });
  const cards = lane.items.filter(item => item?.modelRecovery?.operation_id === 'op-x');
  assert.equal(cards.length, 1, `the attempt-2 waiting row of the cancelled lineage must materialize, got ${cards.length}`);
  assert.equal(cards[0].modelRecovery.state, 'waiting', 'the materialized card carries the open wait');
  assert.equal(cards[0].modelRecovery.attempt, 2, 'the materialized card carries the newer attempt');
});

test('A3 control: a hidden cancelled prior still settles an equal-attempt waiting row', () => {
  const hidden = { operation_id: 'op-x', state: 'cancelled', attempt: 2, max_attempts: 5, next_retry_at_ms: null };
  const { lane, L } = hiddenPriorHydrationFixture(hidden);
  hydrateNativeLane(lane, { messages: [userMsg('prompt one')] }, [
    fetchedNewerWaitingRow(L),
    { turn_id: 'turn_be_1', event: 'model_recovery', timestamp: L + 20,
      model_recovery: { operation_id: 'op-x', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: L + 120_000 } },
  ], { language: 'en', busy: true });
  const cards = lane.items.filter(item => item?.modelRecovery?.operation_id === 'op-x');
  assert.equal(cards.length, 0, 'an equal-attempt waiting row stays suppressed (cancelled needs a strictly newer attempt)');
});

test('A3 control: a hidden recovered prior stays final against a newer waiting row', () => {
  const hidden = { operation_id: 'op-x', state: 'recovered', attempt: 1, max_attempts: 5, next_retry_at_ms: null };
  const { lane, L } = hiddenPriorHydrationFixture(hidden);
  hydrateNativeLane(lane, { messages: [userMsg('prompt one')] }, [
    fetchedNewerWaitingRow(L),
    { turn_id: 'turn_be_1', event: 'model_recovery', timestamp: L + 20,
      model_recovery: { operation_id: 'op-x', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: L + 120_000 } },
  ], { language: 'en', busy: true });
  const cards = lane.items.filter(item => item?.modelRecovery?.operation_id === 'op-x');
  assert.equal(cards.length, 0, 'recovered/interrupted episodes never reopen on hydration');
});

// ── Round-8 A16 P3-1: numeric turn_id must not bypass the regressive guard ──
// isRegressiveForegroundWaitingRow compared the persisted row's turn_id with
// the owning turn id using strict !==, while the analyzer normalizes ids with
// String(): a settled prior row whose turn_id is a NUMBER equal to the owning
// string ("42" vs 42 — hand-edited session JSON or a backend writer bug) was
// skipped, and the late regressive waiting replay passed the guard and was
// recorded into lane.timeline.

test('A16 fix: a numeric turn_id settled prior row still fires the regressive guard', () => {
  const regressiveWaiting = { operation_id: 'op-num', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline };
  const numericPriorLane = createNativeLane();
  numericPriorLane.timeline.push(
    { turn_id: '42', event: 'user_start', timestamp: 1000 },
    // The settled prior row carries a NUMERIC turn_id equal to the owning
    // string; its card is long gone (hydration drops settled terminal cards).
    { turn_id: 42, event: 'model_recovery', timestamp: 1010,
      model_recovery: { operation_id: 'op-num', state: 'recovered', attempt: 1, max_attempts: 5, next_retry_at_ms: null } },
  );
  applyNativeChatEvent(numericPriorLane, 'chat:transient_error', { session_id: 's',
    model_recovery: regressiveWaiting }, { language: 'en' });
  assert.equal(numericPriorLane.timeline.filter(event => (
    event.event === 'model_recovery' && event.model_recovery?.state === 'waiting'
  )).length, 0, 'the regressive waiting replay must be refused (not recorded) despite the numeric turn_id');
  assert.equal(numericPriorLane.items.some(item => item?.modelRecovery?.state === 'waiting'), false,
    'no waiting card may materialize from the regressive replay');

  // Control: the identical string-typed prior keeps firing the guard.
  const stringPriorLane = createNativeLane();
  stringPriorLane.timeline.push(
    { turn_id: '43', event: 'user_start', timestamp: 1000 },
    { turn_id: '43', event: 'model_recovery', timestamp: 1010,
      model_recovery: { operation_id: 'op-num', state: 'recovered', attempt: 1, max_attempts: 5, next_retry_at_ms: null } },
  );
  applyNativeChatEvent(stringPriorLane, 'chat:transient_error', { session_id: 's',
    model_recovery: { ...regressiveWaiting, turn_id: 1000 } }, { language: 'en' });
  assert.equal(stringPriorLane.timeline.filter(event => (
    event.event === 'model_recovery' && event.model_recovery?.state === 'waiting'
  )).length, 0, 'the string-typed control keeps refusing the regressive replay');
});

// ── Round-35 P2-7: an incomplete authoritative reload keeps the recovery UI ──

test('round-35 P2-7: rewind/undo retain the reload-only retry when the reload is incomplete (source tripwire)', () => {
  // After a committed rewind or undo, a failed get_session_timeline read
  // hydrates nothing (hydrateNativeLane's authoritative early return keeps
  // the prior content and the arming) but used to resolve normally, so both
  // confirmRewind and confirmRewindUndo closed the recovery UI while the
  // screen still displayed pre-rewind content. The React component closure is
  // not reachable from this vm harness, so the consumption contract is pinned
  // structurally: the loader surfaces `timelineFetchFailed`, the shared
  // reload orchestration maps it to `incomplete`, and both flows take the
  // reloadFailed (reload-only retry) path on `incomplete` BEFORE the
  // success-path close, surfacing the dedicated incomplete copy.
  const viewSource = readSrc('src/features/codex/CodexAcpView.jsx');
  const checkpointsSource = readSrc('src/features/codex/checkpoints.js');
  const laneSource = readSrc('src/features/codex/code-native-lane.js');

  // Loader surface: the snapshot loader result carries the failed fetch.
  assert.match(laneSource, /timelineFetchFailed,\s*\n\s*pendingUnavailable,/,
    'loadNativeSessionLaneSnapshot returns timelineFetchFailed next to pendingUnavailable');

  // Orchestration: reloadSessionAfterRewind maps reloadIncomplete to incomplete.
  const orchestrateStart = checkpointsSource.indexOf('export async function reloadSessionAfterRewind');
  const orchestrateBody = checkpointsSource.slice(orchestrateStart, checkpointsSource.indexOf('\n}', orchestrateStart));
  assert.match(orchestrateBody, /reloadIncomplete/,
    'reloadSessionAfterRewind reads the reload result reloadIncomplete flag');
  assert.match(orchestrateBody, /incomplete/,
    'reloadSessionAfterRewind returns the incomplete flag');

  const rewindStart = viewSource.indexOf('async function confirmRewind()');
  const undoStart = viewSource.indexOf('async function confirmRewindUndo()');
  const nextFn = viewSource.indexOf('async function resyncAcpSessionAfterGap(');
  assert.ok(rewindStart >= 0 && undoStart > rewindStart && nextFn > undoStart,
    'both mutation functions stay sliceable for this tripwire');
  const rewindBody = viewSource.slice(rewindStart, undoStart);
  const undoBody = viewSource.slice(undoStart, nextFn);
  for (const [name, body, closeMarker] of [
    ['confirmRewind', rewindBody, 'setRewindTarget(null)'],
    ['confirmRewindUndo', undoBody, 'setRewindUndoEntry(null)'],
  ]) {
    const reloadAwaitAt = body.indexOf('await reloadSessionAfterRewind({');
    const incompleteAt = body.indexOf('if (reloadIncomplete) {');
    const closeAt = body.indexOf(closeMarker);
    assert.ok(reloadAwaitAt >= 0, name + ' awaits the shared reload orchestration');
    assert.ok(incompleteAt > reloadAwaitAt, name + ' handles the incomplete arm after the reload await');
    assert.ok(closeAt > incompleteAt, name + ' closes the recovery UI only after the incomplete arm');
    assert.match(body, /incomplete: reloadIncomplete\s*} = await reloadSessionAfterRewind/,
      name + ' destructures the incomplete flag from the orchestration');
    // Brace-count the if-arm so the slice covers the whole block (a naive
    // first-'}' search stops at the setRewindTarget object literal).
    let armDepth = 0;
    let armEnd = incompleteAt;
    for (let i = incompleteAt; i < body.length; i += 1) {
      if (body[i] === '{') armDepth += 1;
      else if (body[i] === '}') {
        armDepth -= 1;
        if (armDepth === 0) { armEnd = i; break; }
      }
    }
    const incompleteArm = body.slice(incompleteAt, armEnd + 1);
    assert.match(incompleteArm, /reloadFailed: true/,
      name + ' retains the reload-only retry on the incomplete arm');
    assert.match(incompleteArm, /rewindReloadIncomplete/,
      name + ' surfaces the dedicated incomplete copy');
    assert.equal(body.split('if (reloadIncomplete) {').length - 1, 1,
      name + ' has exactly one incomplete arm');
  }
});

// ── C3 thin-branch pins: currently unpinned production arms ──────────────────

test('thin branch: failed pending fetch retries once and stays conservatively busy', async () => {
  // readPendingUserInputs (code-native-lane.js): a failing get_pending_user_
  // inputs read retries exactly once, and a double failure yields
  // pendingState == null → reconcileNativeSnapshotBusy returns the hadLiveTurn
  // fallback (null, never idle-false) while hydrateNativeLane resolves
  // pendingUnavailable conservatively (hadLiveTurn || persistedOpenWait).
  const lane = createNativeLane();
  lane.busy = true; // hadLiveTurn trace (cold remount with a live turn)
  let pendingCalls = 0;
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('hi')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([]);
    if (cmd === 'get_pending_user_inputs') {
      pendingCalls += 1;
      return Promise.reject(new Error('pending registry down'));
    }
    return Promise.resolve([]);
  };
  const result = await loadNativeSessionLaneSnapshot({ lane, sessionId: 's1', language: 'en', invoke });
  assert.equal(pendingCalls, 2, 'the failing pending fetch retries exactly once');
  assert.equal(result.pendingUnavailable, true, 'the double failure surfaces pendingUnavailable');
  assert.equal(result.lane.busy, true, 'pendingState == null keeps the conservative busy, never idle-false');

  // No live trace at all: the persisted open waiting row must keep the lane
  // conservatively busy and materialize its card (hadLiveTurn is false, so
  // the persistedOpenWait arm is the only busy evidence left).
  const persistedLane = createNativeLane();
  const now = Date.now();
  const result2 = await loadNativeSessionLaneSnapshot({
    lane: persistedLane, sessionId: 's2', language: 'en',
    invoke: cmd => {
      if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('hi')] });
      if (cmd === 'get_session_timeline') return Promise.resolve([
        { turn_id: 'T-open', event: 'user_start', timestamp: now - 1000 },
        { turn_id: 'T-open', event: 'model_recovery', timestamp: now - 900,
          model_recovery: { operation_id: 'op-open', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: now + 120_000 } },
      ]);
      if (cmd === 'get_pending_user_inputs') return Promise.reject(new Error('pending registry down'));
      return Promise.resolve([]);
    },
  });
  assert.equal(result2.pendingUnavailable, true);
  assert.equal(result2.lane.busy, true,
    'a persisted open wait keeps the conservative busy when the registry is unreadable');
  assert.equal(visibleWaits(result2.lane.items).filter(item => item.modelRecovery.operation_id === 'op-open').length, 1,
    'the persisted open wait materializes its card under pendingUnavailable');
});

test('thin branch: fence + live open turn re-fetches the pending registry', async () => {
  // The re-fetch arm (loadNativeSessionLaneSnapshot): fenceChanged &&
  // liveOpenBeforeHydrate must re-read the pending registry after the fence,
  // so the FRESH post-fence snapshot is what gets replayed and the stale
  // pre-fence snapshot (captured before the terminal) is dropped. Removing
  // the arm fails both asserts: the second read never happens and the stale
  // request would be replayed on the still-live lane.
  const lane = createNativeLane();
  const firstPendingReached = deferred();
  const firstPendingReply = deferred();
  const pendingReads = [];
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('hi')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([]);
    if (cmd === 'get_pending_user_inputs') {
      if (pendingReads.length === 0) {
        pendingReads.push('stale');
        firstPendingReached.resolve();
        return firstPendingReply.promise.then(() => (
          { busy: true, pending: [{ id: 'req-stale', questions: [{ question: 'Stale?' }] }] }
        ));
      }
      pendingReads.push('fresh');
      return Promise.resolve({ busy: true, pending: [{ id: 'req-fresh', questions: [{ question: 'Fresh?' }] }] });
    }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 's1', language: 'en', invoke });
  await firstPendingReached.promise;
  // Turn 1 finishes (fence bump) and turn 2 starts (live open) mid-load.
  applyNativeChatEvent(lane, 'chat:done', { session_id: 's1', status: 'Completed' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 's1', content: 'turn two' }, { language: 'en' });
  firstPendingReply.resolve();
  const result = await run;
  assert.deepEqual(pendingReads, ['stale', 'fresh'],
    'fenceChanged + liveOpenBeforeHydrate must re-fetch the pending registry');
  const cards = result.lane.items.filter(item => item.type === 'user_input');
  assert.equal(cards.length, 1, 'exactly one pending question is replayed');
  assert.equal(cards[0].toolCallId, 'req-fresh', 'the FRESH post-fence snapshot is what replays');
  assert.ok(!result.lane.items.some(item => item.toolCallId === 'req-stale'),
    'the stale pre-fence pending request is not replayed on the live lane');
});

test('thin branch: equal-attempt waiting replays with an older deadline are refused', () => {
  // Both refusal sites for the same-attempt regressive-deadline shape
  // (model-recovery.js): the analyzer apply path (applyReceiptState refuses a
  // same-attempt waiting replay whose deadline regresses) and the live upsert
  // path (shouldSkipExistingUpsert keeps the existing card in place).
  const L = Date.now();
  const opReceipt = retryAt => ({
    operation_id: 'op-eq-deadline', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: retryAt,
  });

  // Analyzer: the refused replay spawns no second lineage and the entry keeps
  // the NEWER deadline.
  const analysis = analyzeRecoveryTimeline([
    { turn_id: 'T-eq', event: 'user_start', timestamp: 1 },
    { turn_id: 'T-eq', event: 'model_recovery', timestamp: 2, model_recovery: opReceipt(L + 2000) },
    { turn_id: 'T-eq', event: 'model_recovery', timestamp: 3, model_recovery: opReceipt(L + 1000) },
  ]);
  assert.equal(analysis.entries.length, 1, 'the refused replay does not spawn a second lineage');
  assert.equal(analysis.entries[0].receipt.next_retry_at_ms, L + 2000,
    'the analyzer entry keeps the newer deadline (same-attempt regression refused)');

  // Live upsert: the regressive replay neither creates a second card nor
  // rewinds the card's deadline.
  const items = [];
  const add = (text, extra) => items.push({ text, ...extra });
  upsertRecoveryNotice(opReceipt(L + 2000), items, add, 'en', 'T-eq');
  upsertRecoveryNotice(opReceipt(L + 1000), items, add, 'en', 'T-eq');
  assert.equal(items.length, 1, 'the regressive replay does not create a second card');
  assert.equal(items[0].modelRecovery.next_retry_at_ms, L + 2000, 'the card keeps the newer deadline');

  // Direction control: a same-attempt NEWER deadline still updates in place
  // (the refusal is directional, not a blanket same-attempt skip).
  upsertRecoveryNotice(opReceipt(L + 3000), items, add, 'en', 'T-eq');
  assert.equal(items.length, 1);
  assert.equal(items[0].modelRecovery.next_retry_at_ms, L + 3000, 'deadline progression is not refused');
});

test('thin branch: ambiguous tied queries fail closed only when every candidate is closed', () => {
  // isReceiptClosed's all-closed tie rule (resolveMatch → selectBestMatch
  // ties): two equally-scoring lineages on distinct outer turns give no
  // single entry, so the query may report closed ONLY when every tied
  // candidate is closed; any open candidate stays fail-open.
  const tieRows = settled => [
    { turn_id: 'T-tie-1', event: 'user_start', timestamp: 1 },
    { turn_id: 'T-tie-1', event: 'model_recovery', timestamp: 2, model_recovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline } },
    ...(settled ? [
      { turn_id: 'T-tie-1', event: 'model_recovery', timestamp: 3, model_recovery: { state: 'recovered', attempt: 2, max_attempts: 5, next_retry_at_ms: null } },
    ] : []),
    { turn_id: 'T-tie-2', event: 'user_start', timestamp: 4 },
    { turn_id: 'T-tie-2', event: 'model_recovery', timestamp: 5, model_recovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline } },
    ...(settled ? [
      { turn_id: 'T-tie-2', event: 'model_recovery', timestamp: 6, model_recovery: { state: 'recovered', attempt: 2, max_attempts: 5, next_retry_at_ms: null } },
    ] : []),
  ];
  const tieQuery = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline };
  assert.equal(analyzeRecoveryTimeline(tieRows(false)).isReceiptClosed(tieQuery, 'T-query'), false,
    'a tie with open candidates stays fail-open (never reports closed)');
  assert.equal(analyzeRecoveryTimeline(tieRows(true)).isReceiptClosed(tieQuery, 'T-query'), true,
    'an all-closed tie fails CLOSED (ambiguous query reports closed)');
});

test('thin branch: native equal-attempt mixed fold refuses deadline skew over 5s', () => {
  // Upper-bound contrast pin for hasEqualAttemptDeadlineTwin
  // (code-native-lane.js): mergeReducedForegroundGroups folds an equal-attempt
  // op-less/op-keyed pair when retry deadlines sit within adoptReceiptEntry's
  // 5s tolerance (4.9s positive control folds to 1 card keeping the op lineage
  // id), and must REFUSE to fold when the deadline skew exceeds 5s (6s
  // contrast renders 2 distinct cards). Widening the 5000ms tolerance (e.g. to
  // 60000ms) turns the 6s refusal asserts RED; tightening below 4.9s turns the
  // positive control RED.
  const runMixedFold = (skewMs, opId) => {
    const baseDeadline = Date.now() + 120_000;
    const lane = createNativeLane();
    lane.busy = true;
    applyNativeChatEvent(lane, 'chat:user_message', { session_id: 's', content: 'turn 2 prompt' }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:transient_error', {
      model_recovery: {
        state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: baseDeadline,
      },
    }, { language: 'en' });
    const localStartTs = lane.timeline.find(event => event.event === 'user_start').timestamp;
    hydrateNativeLane(lane, {
      messages: [
        userMsg('turn 1 prompt'),
        { role: 'assistant', content: [{ type: 'text', text: 'turn 1 answer' }] },
        userMsg('turn 2 prompt'),
      ],
    }, [
      { turn_id: 'turn_be_1', event: 'user_start', timestamp: localStartTs - 30_000 },
      { turn_id: 'turn_be_1', event: 'assistant_done', timestamp: localStartTs - 29_000, status: 'Completed' },
      { turn_id: 'turn_be_2', event: 'user_start', timestamp: localStartTs + 5 },
      {
        turn_id: 'turn_be_2',
        event: 'model_recovery',
        timestamp: localStartTs + 10,
        model_recovery: {
          state: 'waiting',
          attempt: 2,
          max_attempts: 20,
          next_retry_at_ms: baseDeadline + skewMs,
          operation_id: opId,
        },
      },
    ], { language: 'en', busy: true });
    return { cards: visibleWaits(lane.items), baseDeadline };
  };

  // Lower-bound control: 4.9s skew sits inside the 5s tolerance and folds to 1 card.
  const inside = runMixedFold(4900, 'fg-fold-4p9s');
  assert.equal(inside.cards.length, 1,
    `4.9s-skewed equal-attempt mixed pair must fold to 1 card, got ${inside.cards.length}`);
  assert.equal(inside.cards[0].modelRecovery.operation_id, 'fg-fold-4p9s',
    'folded card keeps the op lineage identity');
  assert.equal(inside.cards[0].modelRecovery.next_retry_at_ms, inside.baseDeadline + 4900,
    'folded card keeps the newer deadline');

  // Upper-bound pin: 6s skew exceeds the 5s tolerance and must REFUSE to fold,
  // rendering both cards (matching adoptReceiptEntry's 5s refusal boundary).
  const outside = runMixedFold(6000, 'fg-fold-6s');
  assert.equal(outside.cards.length, 2,
    `6s-skewed equal-attempt mixed pair must refuse to fold and render 2 cards, got ${outside.cards.length}`);
  const opCard = outside.cards.find(card => card.modelRecovery.operation_id === 'fg-fold-6s');
  const opLessCard = outside.cards.find(card => !card.modelRecovery.operation_id);
  assert.ok(opCard, 'persisted op-keyed card survives unfolded');
  assert.equal(opCard.modelRecovery.next_retry_at_ms, outside.baseDeadline + 6000,
    'persisted op-keyed card keeps its own deadline');
  assert.ok(opLessCard, 'refused op-less live card stays rendered beside the op card');
  assert.equal(opLessCard.modelRecovery.next_retry_at_ms, outside.baseDeadline,
    'refused op-less live card keeps its own deadline');
});
