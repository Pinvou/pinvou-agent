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
  settleRecoveryNotices,
  isActiveChildRecoveryNotice,
  recoveryNotice,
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
const userMsg = text => ({ role: 'user', content: [{ type: 'text', text }] });
const asstMsg = text => ({ role: 'assistant', content: [{ type: 'text', text }] });
const visibleWaits = items => items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly);

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

function installModelServiceErrors() {
  const sandbox = { window: {}, Date };
  vm.runInNewContext(readSrc('src/shared/model-service-errors.js'), sandbox);
  globalThis.PinvouModelServiceErrors = sandbox.window.PinvouModelServiceErrors;
}
installModelServiceErrors();

function bootWebBridge(recoveryApi = modelRecovery) {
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
    PinvouModelRecovery: recoveryApi,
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
    PinvouModelRecovery: recoveryApi,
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
    interaction: api.interaction || api,
  };
}

function chunkResponse(saved) {
  const encoded = Buffer.from(JSON.stringify(saved), 'utf8');
  return { offset: 0, total: encoded.length, download_id: 'dl-followup', data_base64: encoded.toString('base64'), eof: true };
}

function savedChunk(id, revision = 'rev-1', messages = [userMsg('Durable parent turn')]) {
  return chunkResponse({ metadata: { id, title: id }, artifacts: [], transcript_revision: revision, messages });
}

// ── Group A1: rollback never duplicates transcript or leaves optimistic items ──

test('restoreChildRecoveryNotices preserves prior items in place and appends only unmatched active child waits', () => {
  const prevPlain = [userBubble('u1'), { id: 'a1', type: 'assistant', text: 'a1' }, { id: 'u2', type: 'user', text: 'u2' }];
  const currOptimistic = [
    userBubble('u1 edited'), { id: 'a1x', type: 'assistant', text: 'a1' },
    { id: 'opt', type: 'assistant', text: '', streaming: true },
  ];
  assert.deepEqual(restoreChildRecoveryNotices(prevPlain, currOptimistic), prevPlain,
    'zero-recovery rollback returns previous items only');

  const child1 = { id: 10, type: 'system', text: 'wait 1', recoveryTurnId: 'agent:c1', modelRecovery: { agent_id: 'c1', state: 'waiting', attempt: 1, max_attempts: 5, turn_id: 'inner-c1' } };
  const fg = { id: 11, type: 'system', text: 'fg wait', recoveryTurnId: 'T1', modelRecovery: { state: 'waiting', attempt: 1, max_attempts: 5, operation_id: 'fg-op' } };
  const prev = [userBubble('u1'), fg, child1, asstBubble('a1')];
  const child1Next = { ...child1, text: 'wait 2', modelRecovery: { ...child1.modelRecovery, attempt: 2 } };
  const child2 = { id: 99, type: 'system', text: 'child 2 wait', recoveryTurnId: 'agent:c2', modelRecovery: { agent_id: 'c2', state: 'waiting', attempt: 1, max_attempts: 5 } };
  const curr = [
    userBubble('u1 edited'),
    child1Next,
    asstBubble(''),
    child2,
    { id: 100, type: 'assistant', text: '', streaming: true },
  ];
  const out = restoreChildRecoveryNotices(prev, curr);
  assert.equal(out.length, 5);
  assert.deepEqual(out.map(item => item.id), [prev[0].id, fg.id, child1Next.id, prev[3].id, child2.id]);
  assert.equal(out.filter(item => item.type === 'user').length, 1);
  assert.ok(!out.some(item => item.streaming));
  assert.equal(out[2].modelRecovery.attempt, 2);

  const historical = { text: 'HISTORICAL_STOPPED', modelRecovery: { agent_id: 'c9', state: 'stopped', attempt: 1, max_attempts: 5 } };
  const prevTurnWait = { text: 'PREV_T1_WAIT', recoveryTurnId: 'T1', modelRecovery: { agent_id: 'c9', state: 'waiting', attempt: 1, max_attempts: 5 } };
  const merged = restoreChildRecoveryNotices([historical, prevTurnWait], [{ ...prevTurnWait, text: 'CUR_T1_WAIT' }]);
  assert.deepEqual(merged.map(item => item.text), ['HISTORICAL_STOPPED', 'CUR_T1_WAIT']);

  const noOuterPrev = [
    { type: 'user', text: 'u1' },
    { type: 'system', text: 'wait attempt 1', modelRecovery: { agent_id: 'c1', state: 'waiting', attempt: 1, max_attempts: 5, turn_id: 't1' } },
  ];
  const noOuterCurr = [
    { type: 'user', text: 'u1 edited' },
    { type: 'system', text: 'wait attempt 2', modelRecovery: { agent_id: 'c1', state: 'waiting', attempt: 2, max_attempts: 5, turn_id: 't1' } },
  ];
  assert.deepEqual(restoreChildRecoveryNotices(noOuterPrev, noOuterCurr).map(item => item.text), ['u1', 'wait attempt 2']);
});

function userBubble(text) { return { id: `u-${text}`, type: 'user', text }; }
function asstBubble(text) { return { id: `a-${text}`, type: 'assistant', text }; }

test('Web bridge failed editLastTurn rollback restores exact prior chatItems without duplicates or streaming', async () => {
  const rt = bootWebBridge();
  const saved = {
    metadata: { id: 'S1', title: 'S1' }, artifacts: [], transcript_revision: 'rev-1',
    messages: [userMsg('q1'), asstMsg('a1'), userMsg('q2'), asstMsg('a2')],
  };
  rt.setHandler('web_access_load_session_chunk', () => chunkResponse(saved));
  rt.setHandler('get_session_timeline', async () => []);
  assert.equal(await rt.sessions.switchToSession('S1'), true);
  rt.setHandler('get_mode_state', async () => ({ mode: 'plan' }));
  let editCalled = false;
  rt.setHandler('edit_last_turn', async () => { editCalled = true; throw new Error('session_revision_conflict'); });
  const beforeItems = rt.view().chatItems.map(item => structuredClone(item));
  const beforeMessages = structuredClone(rt.view().messages);

  const editFn = rt.flat.editLastTurn || rt.interaction.editLastTurn;
  try { await editFn('EDITED q2'); } catch { /* bridge surfaces rejection as notice */ }
  assert.equal(editCalled, true, 'edit_last_turn failure path was actually exercised');
  const after = rt.view().chatItems;
  assert.equal(after.length, beforeItems.length + 1, 'only the single failure notice is appended after restored transcript');
  assert.deepEqual(after.slice(0, beforeItems.length), beforeItems, 'prior transcript items restored exactly and in order');
  assert.equal(after.filter(item => item.type === 'user').length, 2, 'no duplicate user bubbles');
  assert.equal(after.filter(item => item.streaming).length, 0, 'no optimistic streaming assistant left');
  assert.deepEqual(rt.view().messages, beforeMessages, 'prior messages restored');
});

// ── Group A2 / #1032: unmatched op-less terminals and adoption ────────────────

test('unmatched op-less child terminals never close or duplicate op-bearing waits (analyzer, live, filter, hydrate)', () => {
  // Exact #1032 serde shapes: r1 has operation_id, outer turn_id is agent:childA;
  // r2 is an unmatched anonymous terminal passthrough with operation_id and turn_id omitted.
  const r1 = { agent_id: 'childA', operation_id: 'uuid-A', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline, state: 'waiting' };
  const r2 = { agent_id: 'childA', attempt: 1, max_attempts: 20, next_retry_at_ms: null, state: 'interrupted' };
  const rows = [
    { turn_id: 'agent:childA', event: 'model_recovery', timestamp: 1000, model_recovery: r1 },
    { turn_id: 'agent:childA', event: 'model_recovery', timestamp: 2000, model_recovery: r2 },
  ];
  const analysis = analyzeRecoveryTimeline(rows);
  assert.equal(analysis.isReceiptClosed(r1, null), false, 'analyzer keeps op-bearing uuid-A open');
  assert.equal(filterUnclosedRecoveryItems([{ modelRecovery: r1 }], rows).length, 1, 'filter keeps live op-A item');

  const lane = createNativeLane();
  for (const receipt of [r1, r2]) {
    applyNativeChatEvent(lane, 'chat:transient_error', { session_id: 's', error: 'Rate limit exceeded: model recovery state changed', model_recovery: receipt }, { language: 'en' });
  }
  const liveRecoveryItems = lane.items.filter(item => item.modelRecovery);
  assert.equal(liveRecoveryItems.length, 1, 'live view does not append a phantom interrupted bubble');
  assert.equal(liveRecoveryItems[0].modelRecovery.operation_id, 'uuid-A');
  assert.equal(liveRecoveryItems[0].modelRecovery.state, 'waiting');

  hydrateNativeLane(lane, { messages: [] }, rows, { language: 'en', busy: true });
  const hydrated = visibleWaits(lane.items);
  assert.equal(hydrated.length, 1, 'cold reload and live view agree on one open op-A card');
  assert.equal(hydrated[0].modelRecovery.operation_id, 'uuid-A');
});

test('adoption requires single open lineage on exact outer turn and never op-less terminal onto op-bearing entry', () => {
  // One open no-op entry (attempt 1) and one open op entry (attempt 2) share outer turn agent:c1.
  const noOpWait = { agent_id: 'c1', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const otherOpWait = { agent_id: 'c1', operation_id: 'op-other', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline + 60_000 };
  const opLateRec = { agent_id: 'c1', operation_id: 'op-late', state: 'recovered', attempt: 1, max_attempts: 5, next_retry_at_ms: null };
  const analysis = analyzeRecoveryTimeline([
    { turn_id: 'agent:c1', event: 'model_recovery', timestamp: 1, model_recovery: noOpWait },
    { turn_id: 'agent:c1', event: 'model_recovery', timestamp: 2, model_recovery: otherOpWait },
    { turn_id: 'agent:c1', event: 'model_recovery', timestamp: 3, model_recovery: opLateRec },
  ]);
  assert.equal(analysis.entries.length, 3, 'ambiguous cross-form terminal does not fuse into the single no-op pool candidate');
  assert.equal(analysis.isReceiptClosed(noOpWait, null), false, 'existing no-op lineage was not closed by op-late terminal');
  assert.equal(analysis.isReceiptClosed(otherOpWait, null), false, 'other op lineage untouched');
});

test('upsertRecoveryNotice cross-form closure fallback and equal-op scope independence', () => {
  // Non-waiting receipt with a newly minted operation_id closes the unique open no-op item in scope.
  const items = [];
  const add = (text, extra) => items.push({ text, ...extra });
  upsertRecoveryNotice({ state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline }, items, add, 'en', 'T1');
  assert.equal(items.length, 1);
  upsertRecoveryNotice({ operation_id: 'op-newly-stamped', state: 'recovered', attempt: 1, max_attempts: 5, next_retry_at_ms: null }, items, add, 'en', 'T1');
  assert.equal(items.length, 1, 'no extra card created by closure');
  assert.equal(items[0].modelRecovery.state, 'recovered');
  assert.equal(items[0].legacyConversationOnly, true, 'recovered closure hides the matched card');

  // Same operation_id on item and receipt ignores stale outer recoveryTurnId mismatch.
  const mixedScope = [{
    type: 'system', text: 'old', legacyConversationOnly: false, recoveryTurnId: 'ui_native_stale_1',
    modelRecovery: { operation_id: 'op-stable', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline },
  }];
  upsertRecoveryNotice({ operation_id: 'op-stable', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline + 5000 }, mixedScope,
    () => assert.fail('same operation_id must update in place, not append'), 'en', 'turn_backend_9');
  assert.equal(mixedScope[0].modelRecovery.attempt, 2);
  assert.equal(mixedScope[0].recoveryTurnId, 'turn_backend_9', 'recoveryTurnId refreshed to canonical outer scope');

  // Two open distinct op lineages in scope are never closed by an op-less foreground fallback.
  const multi = [];
  const multiAdd = (text, extra) => multi.push({ text, ...extra });
  upsertRecoveryNotice({ operation_id: 'op-A', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline }, multi, multiAdd, 'en', 'T9');
  upsertRecoveryNotice({ operation_id: 'op-B', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline }, multi, multiAdd, 'en', 'T9');
  upsertRecoveryNotice({ state: 'interrupted', attempt: 1, max_attempts: 5, next_retry_at_ms: null }, multi, multiAdd, 'en', 'T9');
  assert.equal(visibleWaits(multi).length, 2, 'two distinct open op lineages never closed by ambiguous fallback');
});

// ── Group A2: monotonicity, reopen rules, matchEntry closure safety ───────────

test('monotonicity: stale lower-attempt terminals and regressive equal-attempt deadlines are ignored', () => {
  const w3 = { operation_id: 'm-op', state: 'waiting', attempt: 3, max_attempts: 20, next_retry_at_ms: deadline };
  const an = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1, model_recovery: w3 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: { ...w3, state: 'stopped', attempt: 1, next_retry_at_ms: null } },
  ]);
  assert.equal(an.isReceiptClosed(w3, null), false, 'stopped attempt 1 does not close attempt 3 waiting');
  assert.equal(an.entries[0].receipt.attempt, 3);

  const items = [];
  const add = (text, extra) => items.push({ text, ...extra });
  upsertRecoveryNotice(w3, items, add, 'en', 'T1');
  upsertRecoveryNotice({ ...w3, state: 'interrupted', attempt: 1, next_retry_at_ms: null }, items, add, 'en', 'T1');
  assert.equal(items[0].modelRecovery.state, 'waiting');
  assert.equal(items[0].modelRecovery.attempt, 3);

  const anDeadline = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1, model_recovery: { ...w3, attempt: 2, next_retry_at_ms: 50_000 } },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: { ...w3, attempt: 2, next_retry_at_ms: 10_000 } },
  ]);
  assert.equal(anDeadline.entries[0].receipt.next_retry_at_ms, 50_000, 'analyzer keeps non-regressive retry deadline');
  const deadlineItems = [];
  const addDeadline = (text, extra) => deadlineItems.push({ text, ...extra });
  upsertRecoveryNotice({ ...w3, attempt: 3, next_retry_at_ms: 50_000 }, deadlineItems, addDeadline, 'en', 'T1');
  upsertRecoveryNotice({ ...w3, attempt: 3, next_retry_at_ms: 10_000 }, deadlineItems, addDeadline, 'en', 'T1');
  assert.equal(deadlineItems[0].modelRecovery.next_retry_at_ms, 50_000, 'live upsert keeps non-regressive retry deadline');

  // attempt: null must not coerce to numeric 0 in guards.
  const nullAttempt = analyzeRecoveryTimeline([
    { turn_id: 'T2', event: 'model_recovery', timestamp: 1, model_recovery: w3 },
    { turn_id: 'T2', event: 'model_recovery', timestamp: 2, model_recovery: { ...w3, state: 'interrupted', attempt: null, next_retry_at_ms: null } },
  ]);
  assert.equal(nullAttempt.isReceiptClosed(w3, null), true, 'unknown (null) attempt terminal still settles');
});

test('reopen contract: recovered/interrupted stay closed, cancelled/stopped reopen only on strictly newer attempt', () => {
  for (const terminalState of ['recovered', 'interrupted']) {
    const an = analyzeRecoveryTimeline([
      { turn_id: 'T1', event: 'model_recovery', model_recovery: { operation_id: 'r1', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline } },
      { turn_id: 'T1', event: 'model_recovery', model_recovery: { operation_id: 'r1', state: terminalState, attempt: 2, next_retry_at_ms: null } },
      { turn_id: 'T1', event: 'model_recovery', model_recovery: { operation_id: 'r1', state: 'waiting', attempt: 5, next_retry_at_ms: deadline } },
    ]);
    assert.equal(an.isReceiptClosed({ operation_id: 'r1' }, null), true, `${terminalState} never reopens on higher attempt`);
  }
  for (const terminalState of ['cancelled', 'stopped']) {
    const sameAttempt = analyzeRecoveryTimeline([
      { turn_id: 'T1', event: 'model_recovery', model_recovery: { operation_id: 'r2', state: terminalState, attempt: 2, max_attempts: 5, next_retry_at_ms: null } },
      { turn_id: 'T1', event: 'model_recovery', model_recovery: { operation_id: 'r2', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline } },
    ]);
    assert.equal(sameAttempt.isReceiptClosed({ operation_id: 'r2' }, null), true, `${terminalState} same attempt does not reopen`);
    const newer = analyzeRecoveryTimeline([
      { turn_id: 'T1', event: 'model_recovery', model_recovery: { operation_id: 'r2', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline } },
      { turn_id: 'T1', event: 'model_recovery', model_recovery: { operation_id: 'r2', state: terminalState, attempt: 2, max_attempts: 5, next_retry_at_ms: null } },
      { turn_id: 'T1', event: 'model_recovery', model_recovery: { operation_id: 'r2', state: 'waiting', attempt: 3, max_attempts: 5, next_retry_at_ms: deadline } },
    ]);
    assert.equal(newer.isReceiptClosed({ operation_id: 'r2' }, null), false, `${terminalState} reopens on strictly higher attempt`);
  }
});

test('matchEntry never binds op-bearing query to op-less entry and enforces turnFilter on fallback', () => {
  const closedNoOp = { turn_id: 'inner-1', state: 'stopped', attempt: 1, max_attempts: 5, next_retry_at_ms: null };
  const timeline = [
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1, model_recovery: closedNoOp },
  ];
  const analysis = analyzeRecoveryTimeline(timeline);
  const opQuery = { operation_id: 'unrelated-op', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  assert.equal(analysis.matchEntry(opQuery, null), null, 'op-bearing query never matches op-less closed entry');
  assert.equal(analysis.isReceiptClosed(opQuery, null), false, 'unmatched op-bearing query fails open');

  const nullTurnEntry = analyzeRecoveryTimeline([
    { turn_id: null, event: 'model_recovery', timestamp: 1, model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, turn_id: 'inner-x' } },
  ]);
  assert.equal(nullTurnEntry.matchEntry({ state: 'waiting', attempt: 1, max_attempts: 5 }, 'T-specific') === null, true,
    'turnFilter excludes entries with null outer turnId');
});

test('foreground receipts close on owning turn assistant_done or supersession even when receipt row unpersisted', () => {
  const r = { operation_id: 'op-unpersisted', state: 'waiting', attempt: 1, max_attempts: 3, next_retry_at_ms: deadline };
  const doneTl = [
    { turn_id: 'T1', event: 'user_start', timestamp: 100 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: 200, status: 'Completed' },
  ];
  assert.equal(isRecoveryNoticeClosedInTimeline(r, doneTl, 'T1'), true, 'outerTurnId owning turn done closes unpersisted receipt');
  assert.equal(filterUnclosedRecoveryItems([{ modelRecovery: r, recoveryTurnId: 'T1' }], doneTl).length, 0, 'filter drops owning-turn-done foreground notice');

  const supersededTl = [
    { turn_id: 'T1', event: 'user_start', timestamp: 100 },
    { turn_id: 'T2', event: 'user_start', timestamp: 200 },
  ];
  assert.equal(analyzeRecoveryTimeline(supersededTl).isReceiptClosed(r, 'T1'), true, 'superseded owning turn closes unpersisted receipt');

  // byKey op lookup ignores outer namespace mismatch without closing an open op entry.
  const openOpTl = [
    { turn_id: 'turn_disk_1', event: 'user_start', timestamp: 100 },
    { turn_id: 'turn_disk_1', event: 'model_recovery', timestamp: 110, model_recovery: r },
  ];
  assert.equal(isRecoveryNoticeClosedInTimeline(r, openOpTl, 'ui_local_namespace_9'), false,
    'op-keyed byKey hit ignores mismatched local recoveryTurnId filter and stays open');
});

test('agent_id 0 child contract is consistent across analyzer, text, settle, and native lane', () => {
  const w0 = { agent_id: 0, state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  assert.equal(isActiveChildRecoveryNotice({ modelRecovery: w0 }), true);
  assert.ok(recoveryNotice(w0, 'en').startsWith('Subtask 0:'), 'child prefix uses normalized agent id 0');
  const an = analyzeRecoveryTimeline([
    { turn_id: 'agent:0', event: 'model_recovery', model_recovery: w0 },
    { turn_id: 'agent:0', event: 'model_recovery_terminal', agent_id: 0 },
  ]);
  assert.equal(an.isReceiptClosed(w0, null), true, 'agent_id 0 terminal event closes agent_id 0 wait');

  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'parent');
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: w0 }, { language: 'en' });
  assert.equal(lane.timeline.filter(row => row.event === 'model_recovery').length, 0, 'agent_id 0 never pushed to foreground timeline');
  applyNativeChatEvent(lane, 'chat:done', { status: 'Completed' }, { language: 'en' });
  const childItem = lane.items.find(item => item.modelRecovery);
  assert.equal(childItem.modelRecovery.state, 'waiting');
  assert.equal(childItem.recoveryTurnId, 'agent:0');
  settleRecoveryNotices([childItem], 'Completed', null, 'en');
  assert.equal(childItem.modelRecovery.state, 'waiting', 'settleRecoveryNotices skips agent_id 0 child');
});

test('filterUnclosedRecoveryItems skips timeline analysis when no item is an active notice', () => {
  const closedItem = { type: 'system', legacyConversationOnly: true, modelRecovery: { state: 'waiting', attempt: 1, max_attempts: 5 } };
  const explosiveTimeline = new Proxy([], {
    get(target, prop, receiver) {
      if (prop === Symbol.iterator) throw new Error('timeline must not be iterated');
      return Reflect.get(target, prop, receiver);
    },
  });
  assert.deepEqual(filterUnclosedRecoveryItems([closedItem], explosiveTimeline), []);
});

// ── Group B: native lane hydration scope, turn mapping, fence, dedupe ─────────

test('native hydration refreshes recoveryTurnId so attempt-2 heartbeat and recovered settle one card (foreground and child)', async () => {
  // Foreground: hydrate from lagging disk while live, then live attempt 2 + recovered.
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'q1');
  const localStart = lane.timeline.find(event => event.event === 'user_start');
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: {
    operation_id: 'op-fg-h', turn_id: 'T1_backend', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline,
  } }, { language: 'en' });
  const fetched = [
    { turn_id: 'T1_backend', event: 'user_start', timestamp: localStart.timestamp },
    { turn_id: 'T1_backend', event: 'model_recovery', timestamp: localStart.timestamp + 1, model_recovery: {
      operation_id: 'op-fg-h', turn_id: 'T1_backend', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline,
    } },
  ];
  hydrateNativeLane(lane, { messages: [userMsg('q1')] }, fetched, { language: 'en', busy: true });
  const fgItemsAfterHydrate = lane.items.filter(item => item.modelRecovery);
  assert.equal(fgItemsAfterHydrate.length, 1);
  assert.equal(fgItemsAfterHydrate[0].recoveryTurnId, 'T1_backend', 'hydrated foreground item uses canonical outer turn id');

  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: {
    operation_id: 'op-fg-h', turn_id: 'T1_backend', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline + 10_000,
  } }, { language: 'en' });
  const fgAfterAttempt2 = lane.items.filter(item => item.modelRecovery && !item.legacyConversationOnly);
  assert.equal(fgAfterAttempt2.length, 1, 'attempt 2 updates the single hydrated card in place');
  assert.equal(fgAfterAttempt2[0].modelRecovery.attempt, 2);
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: {
    operation_id: 'op-fg-h', turn_id: 'T1_backend', state: 'recovered', attempt: 2, max_attempts: 5, next_retry_at_ms: null,
  } }, { language: 'en' });
  assert.equal(visibleWaits(lane.items).length, 0, 'recovered closes the foreground card with zero stuck waiting');

  // Child: child scope recoveryTurnId stays agent:<id> and matches live child upserts.
  const childLane = createNativeLane();
  const childWait = { agent_id: 'child-h', operation_id: 'op-child-h', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  applyNativeChatEvent(childLane, 'chat:transient_error', { model_recovery: childWait }, { language: 'en' });
  hydrateNativeLane(childLane, { messages: [userMsg('q')] }, [
    { turn_id: 'root-t1', event: 'user_start', timestamp: Date.now() - 100 },
  ], { language: 'en', busy: true });
  const childItems = childLane.items.filter(item => item.modelRecovery);
  assert.equal(childItems.length, 1);
  assert.equal(childItems[0].recoveryTurnId, 'agent:child-h', 'child item recoveryTurnId keeps child scope convention');
  applyNativeChatEvent(childLane, 'chat:transient_error', { model_recovery: { ...childWait, attempt: 2 } }, { language: 'en' });
  const childAfter2 = childLane.items.filter(item => item.modelRecovery);
  assert.equal(childAfter2.length, 1, 'child attempt 2 heartbeat updates one card');
  assert.equal(childAfter2[0].modelRecovery.attempt, 2);
  applyNativeChatEvent(childLane, 'chat:transient_error', { model_recovery: { ...childWait, state: 'recovered', next_retry_at_ms: null } }, { language: 'en' });
  assert.equal(visibleWaits(childLane.items).length, 0, 'child recovered closes the card');
});

test('unpaired local turn-2 user_start survives lagging snapshot and later chat:done closes turn 2', () => {
  const t0 = Date.now() - 60_000;
  const lane = createNativeLane();
  lane.items.push({ id: 1, type: 'user', text: 'turn 2 prompt' });
  lane.timeline.push(
    { turn_id: 'ui_native_late', event: 'user_start', timestamp: t0 + 4000, ui_turn_index: 0 },
    { turn_id: 'ui_native_late', event: 'model_recovery', timestamp: t0 + 4100, ts: new Date(t0 + 4100).toISOString(), model_recovery: {
      operation_id: 'op-late-local', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: t0 + 90_000,
    } },
  );
  hydrateNativeLane(lane, { messages: [userMsg('turn 2 prompt')] }, [
    { turn_id: 'turn_be_1', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_be_1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Completed' },
  ], { language: 'en', busy: true });
  assert.deepEqual(lane.timeline.filter(event => event.event === 'user_start').map(event => event.turn_id),
    ['turn_be_1', 'ui_native_late'], 'unpaired local turn 2 start kept and never paired onto completed turn 1');
  assert.ok(lane.timeline.filter(event => event.event === 'model_recovery').every(row => row.turn_id === 'ui_native_late'),
    'foreground recovery row is not rebound onto completed turn 1');

  applyNativeChatEvent(lane, 'chat:done', { status: 'Interrupted', error: 'Rate limit exceeded: fixture' }, { language: 'en' });
  const doneRows = lane.timeline.filter(event => event.event === 'assistant_done');
  assert.equal(doneRows.length, 2, 'turn 2 chat:done writes its own assistant_done');
  const turn2Done = doneRows.find(row => row.turn_id === 'ui_native_late');
  assert.ok(turn2Done, 'assistant_done written on turn 2 user_start turn id');
  assert.equal(turn2Done.status, 'Interrupted');
  assert.equal(turn2Done.error, 'Rate limit exceeded: fixture');
  const turn = projectNativeLane(lane, 's', { language: 'en' }).turns.at(-1);
  assert.equal(turn.status, 'Interrupted');
  assert.ok(String(turn.error || '').includes('Rate limit exceeded'));
});

test('loadNativeSessionLaneSnapshot fenceChanged preserves newer turn 2 turn state and drops stale turn-1 done only when no newer turn', async () => {
  const lane = createNativeLane();
  const pendingReached = deferred();
  const pendingReply = deferred();
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('q1'), userMsg('q2')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([
      { turn_id: 'T1_backend', event: 'user_start', timestamp: Date.now() - 10_000 },
      { turn_id: 'T1_backend', event: 'assistant_done', timestamp: Date.now() - 9000, status: 'Completed' },
    ]);
    if (cmd === 'get_pending_user_inputs') {
      pendingReached.resolve();
      return pendingReply.promise;
    }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'S1', language: 'en', invoke });
  await pendingReached.promise;
  applyNativeChatEvent(lane, 'chat:done', { session_id: 'S1', status: 'Completed' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'S1', content: 'q2' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:transient_error', { session_id: 'S1', model_recovery: {
    operation_id: 'op-t2-live', state: 'waiting', attempt: 1, max_attempts: 10, next_retry_at_ms: deadline,
  } }, { language: 'en' });
  pendingReply.resolve({ busy: true, pending: [] });
  const result = await run;
  assert.equal(result.fenceChanged, true);
  assert.equal(result.lane.busy, true, 'newer live turn keeps busy despite older turn fence change');
  assert.ok(result.lane.thinking && result.lane.thinking.active, 'newer live turn keeps thinking');
  assert.equal(visibleWaits(result.lane.items).filter(item => item.modelRecovery.operation_id === 'op-t2-live').length, 1,
    'newer live turn waiting notice survives hydration');
});

test('late regressive waiting after interrupted yields one 3/20 rate_limit card live and after hydration', () => {
  for (const withHydrate of [false, true]) {
    const t0 = Date.now() - 30_000;
    const wait1 = { operation_id: 'op-late-clamp', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: t0 + 30_000 };
    const int3 = { ...wait1, state: 'interrupted', attempt: 3 };
    const lateWait = { ...wait1, next_retry_at_ms: t0 + 90_000 };
    const lane = createNativeLane();
    appendLocalUserMessage(lane, 'q');
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: wait1 }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: int3, error: 'Rate limit exceeded: fixture' }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: lateWait, error: 'Rate limit exceeded: fixture' }, { language: 'en' });
    if (withHydrate) {
      hydrateNativeLane(lane, { messages: [userMsg('q')] }, [
        { turn_id: 'turn_be_late', event: 'user_start', timestamp: t0, ui_turn_index: 0 },
        { turn_id: 'turn_be_late', event: 'model_recovery', timestamp: t0 + 20_000, model_recovery: wait1 },
      ], { language: 'en', busy: true });
    }
    applyNativeChatEvent(lane, 'chat:done', { status: 'Interrupted', error: 'Rate limit exceeded: fixture' }, { language: 'en' });
    const turn = projectNativeLane(lane, 's', { language: 'en' }).turns.at(-1);
    assert.equal(turn.userError?.recoveryOperationId, 'op-late-clamp', `recoveryOperationId preserved (hydrate=${withHydrate})`);
    assert.ok(String(turn.userError?.message || '').includes('3/20'), `message shows attempt 3/20: ${turn.userError?.message}`);
    const recoveryNotices = turn.presentation.filter(item => item.type === 'system_notice' && item.legacyItem?.modelRecovery);
    assert.equal(recoveryNotices.length, 0, `no duplicate recovery system_notice beside userError (hydrate=${withHydrate})`);
  }
});

test('optimistic appendLocalUserMessage rollback restores prior turn-1 waiting and busy, including rehydrate', () => {
  const t0 = Date.now() - 60_000;
  const r1 = { operation_id: 'op-rb-prior', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline };
  const rows = [
    { turn_id: 'turn_be_1', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_be_1', event: 'model_recovery', timestamp: t0 + 100, model_recovery: r1 },
  ];
  for (const priorBusy of [true, false]) {
    const lane = createNativeLane();
    hydrateNativeLane(lane, { messages: [userMsg('turn 1')] }, rows, { language: 'en', busy: true });
    lane.busy = priorBusy;
    assert.equal(visibleWaits(lane.items).length, 1);
    const id2 = appendLocalUserMessage(lane, 'turn 2 optimistic');
    assert.equal(visibleWaits(lane.items).length, 0, 'optimistic start settles prior foreground wait');
    removeLocalUserMessage(lane, id2);
    assert.equal(visibleWaits(lane.items).length, 1, `prior waiting visible again after rollback (priorBusy=${priorBusy})`);
    assert.equal(lane.busy, priorBusy, 'prior busy flag restored');
    hydrateNativeLane(lane, { messages: [userMsg('turn 1')] }, rows, { language: 'en', busy: true });
    assert.equal(visibleWaits(lane.items).length, 1, `rehydrate still shows open turn-1 wait (priorBusy=${priorBusy})`);
  }
});

test('partial priorItems placements land in owning turn slice and merge one foreground retry loop bubble', () => {
  // Case F: live child wait after partial user bubble for turn 2 -> placed in turn 2 slice.
  const t0 = Date.now() - 60_000;
  const childLane = createNativeLane();
  childLane.busy = true;
  applyNativeChatEvent(childLane, 'chat:user_message', { session_id: 's', content: 'turn 2 prompt' }, { language: 'en' });
  applyNativeChatEvent(childLane, 'chat:transient_error', { model_recovery: {
    agent_id: 'child-bg', operation_id: 'child-bg-op', state: 'waiting', attempt: 1, max_attempts: 10, next_retry_at_ms: deadline,
  } }, { language: 'en' });
  const localStartTs = childLane.timeline.find(event => event.event === 'user_start').timestamp;
  const fullSaved = { messages: [userMsg('turn 1 prompt'), asstMsg('turn 1 answer'), userMsg('turn 2 prompt')] };
  const fullFetched = [
    { turn_id: 'turn_be_1', event: 'user_start', timestamp: localStartTs - 30_000 },
    { turn_id: 'turn_be_1', event: 'assistant_done', timestamp: localStartTs - 29_000, status: 'Completed' },
    { turn_id: 'turn_be_2', event: 'user_start', timestamp: localStartTs + 5 },
  ];
  hydrateNativeLane(childLane, fullSaved, fullFetched, { language: 'en', busy: true });
  let turns = projectNativeLane(childLane, 's', { language: 'en' }).turns;
  const childPerTurn = turns.map(turn => turn.presentation.filter(item => item.legacyItem?.modelRecovery).map(item => item.legacyItem.modelRecovery.operation_id));
  assert.deepEqual(childPerTurn, [[], ['child-bg-op']], 'child notice placed in turn 2 slice, not turn 1');

  // Case G: live no-op and persisted op on turn 2 merge to ONE bubble in turn 2 slice.
  const mixLane = createNativeLane();
  mixLane.busy = true;
  applyNativeChatEvent(mixLane, 'chat:user_message', { session_id: 's', content: 'turn 2 prompt' }, { language: 'en' });
  applyNativeChatEvent(mixLane, 'chat:transient_error', { model_recovery: {
    state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline,
  } }, { language: 'en' });
  const mixLocalTs = mixLane.timeline.find(event => event.event === 'user_start').timestamp;
  hydrateNativeLane(mixLane, fullSaved, [
    { turn_id: 'turn_be_1', event: 'user_start', timestamp: mixLocalTs - 30_000 },
    { turn_id: 'turn_be_1', event: 'assistant_done', timestamp: mixLocalTs - 29_000, status: 'Completed' },
    { turn_id: 'turn_be_2', event: 'user_start', timestamp: mixLocalTs + 5 },
    { turn_id: 'turn_be_2', event: 'model_recovery', timestamp: mixLocalTs + 10, model_recovery: {
      state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline + 500, operation_id: 'fg-persisted-op',
    } },
  ], { language: 'en', busy: true });
  turns = projectNativeLane(mixLane, 's', { language: 'en' }).turns;
  const mixPerTurn = turns.map(turn => turn.presentation.filter(item => item.legacyItem?.modelRecovery));
  assert.equal(mixPerTurn[0].length, 0, 'turn 1 has no leaked recovery bubble');
  assert.equal(mixPerTurn[1].length, 1, 'one merged foreground retry bubble in turn 2');

  // Two genuinely distinct op lineages on the SAME owning turn stay separate.
  const twoOps = createNativeLane();
  twoOps.busy = true;
  twoOps.items.push({ id: 1, type: 'user', text: 'turn 1' });
  hydrateNativeLane(twoOps, { messages: [userMsg('turn 1')] }, [
    { turn_id: 'turn_one', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_one', event: 'model_recovery', timestamp: t0 + 10, model_recovery: { operation_id: 'conc-A', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline } },
    { turn_id: 'turn_one', event: 'model_recovery', timestamp: t0 + 20, model_recovery: { operation_id: 'conc-B', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline } },
  ], { language: 'en', busy: true });
  assert.equal(visibleWaits(twoOps.items).length, 2, 'distinct concurrent op lineages are not merged into one');
});

test('send_error ghost user bubble never steals preceding Failed turn status and never shifts recovery slice', () => {
  const t0 = Date.now() - 60_000;
  const lane = createNativeLane();
  hydrateNativeLane(lane, { messages: [userMsg('turn 1'), userMsg('ghost rejected'), userMsg('turn 2')] }, [
    { turn_id: 'turn_1', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Failed', error: 'Rate limit exceeded: turn1 failed' },
    { turn_id: 'turn_ghost', event: 'user_start', timestamp: t0 + 2000 },
    { turn_id: 'turn_ghost', event: 'assistant_done', timestamp: t0 + 2001, status: 'send_error', error: 'busy' },
    { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 3000 },
    { turn_id: 'turn_2', event: 'assistant_done', timestamp: t0 + 4000, status: 'Interrupted', error: 'Rate limit exceeded: turn2 int' },
  ], { language: 'en', busy: false });
  const turns = projectNativeLane(lane, 's', { language: 'en' }).turns;
  assert.deepEqual(turns.map(turn => [turn.userText, turn.status]), [
    ['turn 1', 'Failed'], ['ghost rejected', 'completed'], ['turn 2', 'Interrupted'],
  ]);
  assert.ok(String(turns[0].error).includes('turn1 failed'));
  assert.equal(turns[1].error, null);

  const placement = createNativeLane();
  hydrateNativeLane(placement, { messages: [userMsg('real turn'), userMsg('rejected prompt'), userMsg('second real turn')] }, [
    { turn_id: 'turn_1', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_1', event: 'assistant_done', timestamp: t0 + 500, status: 'Completed' },
    { turn_id: 'turn_ghost', event: 'user_start', timestamp: t0 + 600 },
    { turn_id: 'turn_ghost', event: 'assistant_done', timestamp: t0 + 610, status: 'send_error' },
    { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 700 },
    { turn_id: 'turn_2', event: 'model_recovery', timestamp: t0 + 800, model_recovery: { operation_id: 't2-wait', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline } },
  ], { language: 'en', busy: true });
  const order = placement.items.map(item => item.type === 'user' ? `user:${item.text}` : (item.modelRecovery ? 'recovery' : item.type));
  assert.deepEqual(order.slice(-3), ['user:rejected prompt', 'user:second real turn', 'recovery'],
    'turn 2 recovery placed inside turn 2 slice after its user bubble');
});

test('chat:done hides non-waiting foreground recovery notices consistently with hydration for all statuses', () => {
  for (const [status, error] of [['Interrupted', 'Rate limit exceeded: int'], ['Failed', 'Rate limit exceeded: fatal']]) {
    const lane = createNativeLane();
    appendLocalUserMessage(lane, 'q');
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: { operation_id: `op-live-${status}`, state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline } }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:done', { status, error }, { language: 'en' });
    const liveVisible = projectNativeLane(lane, 's', { language: 'en' }).turns.at(-1)
      .presentation.filter(item => item.legacyItem?.modelRecovery);
    assert.equal(liveVisible.length, 0, `${status}: live view has 0 standalone recovery bubbles after chat:done`);
  }
});

// ── Group C: bridge open-turn alignment, lazy analysis, cached restore ────────

test('bridge-messages owningTurnId and recordModelRecoveryTimeline turn_id use identical open-turn resolution', () => {
  const context = vm.createContext({
    PinvouModelRecovery: modelRecovery, window: {}, console, setTimeout, clearTimeout, structuredClone,
  });
  vm.runInContext(readSrc('src/shared/bridge-shared-helpers.js'), context);
  vm.runInContext(readSrc('src/shared/bridge-messages.js'), context);
  const shared = context.window.PinvouBridgeShared;
  const messages = context.window.PinvouBridgeMessages;

  // T2 user_start appears after T1 user_start, then T1 gets assistant_done AFTER T2's user_start
  // (out-of-order local append): raw reverse scan would pick T1 while open-start scan picks T2.
  const state = {
    settings: { language: 'en' },
    chatItems: [],
    activeTurnTimelineId: null,
    turnTimeline: [
      { turn_id: 'T1', event: 'user_start', timestamp: 10 },
      { turn_id: 'T2', event: 'user_start', timestamp: 20 },
      { turn_id: 'T1', event: 'assistant_done', timestamp: 30, status: 'Completed' },
    ],
  };
  const receipt = { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const row = shared.recordModelRecoveryTimeline(state, null, receipt);
  assert.equal(row.turn_id, 'T2', 'recorder uses latest OPEN timeline start');
  const bubbleResult = messages.addModelServiceErrorNotice({ model_recovery: receipt, error: 'Rate limit exceeded' }, state,
    (text, extra) => state.chatItems.push({ type: 'system', text, ...extra }), false);
  assert.equal(bubbleResult, true);
  const bubble = state.chatItems.find(item => item.modelRecovery);
  assert.ok(bubble, 'bubble created via upsert');
  assert.equal(bubble.recoveryTurnId, row.turn_id, 'bubble recoveryTurnId matches timeline row turn_id');

  // Standalone fallback (no PinvouBridgeShared on window) also picks the same open turn.
  const standaloneWindow = {};
  standaloneWindow.PinvouModelRecovery = modelRecovery;
  const standaloneCtx = vm.createContext({ window: standaloneWindow, PinvouModelRecovery: modelRecovery });
  vm.runInContext(readSrc('src/shared/bridge-messages.js'), standaloneCtx);
  const state2 = { settings: { language: 'en' }, chatItems: [], turnTimeline: state.turnTimeline.map(event => ({ ...event })) };
  standaloneWindow.PinvouBridgeMessages.addModelServiceErrorNotice({ model_recovery: receipt, error: 'Rate limit exceeded' }, state2,
    (text, extra) => state2.chatItems.push({ type: 'system', text, ...extra }), false);
  assert.equal(state2.chatItems[0].recoveryTurnId, 'T2', 'standalone bridge-messages fallback also uses latest open start');
});

test('commitReconciledWorkingSet computes recovery analysis lazily once and keeps only child waits', () => {
  const counts = { analyze: 0 };
  const recoveryApi = {
    ...modelRecovery,
    analyzeRecoveryTimeline(...args) {
      counts.analyze += 1;
      return modelRecovery.analyzeRecoveryTimeline(...args);
    },
  };
  const windowObject = { PinvouModelRecovery: recoveryApi };
  const context = vm.createContext({ window: windowObject, globalThis: windowObject, console });
  vm.runInContext(readSrc('src/shared/bridge-shared-helpers.js'), context);
  const bridgeWindow = context.window;

  function makeState(chatItems) {
    return { messages: [], chatItems, artifacts: [], turnTimeline: [], busy: false };
  }
  function commit(state) {
    const shared = bridgeWindow.PinvouBridgeShared.create('web', {
      state,
      runSyncOnSession(_sid, fn) { fn(); },
      resetPendingAssistant() {},
      stopThinking() {},
      rerenderFromMessages() {},
      filterSessionArtifacts(list) { return list || []; },
      mergeHydratedArtifacts(list) { return list || []; },
      mergeHydratedChatItems(kept) { state.chatItems.push(...kept); },
      saveWorkingSetTo() {},
      notify() {},
      currentStreamId: { value: 0 },
      currentStreamText: { value: '' },
      pendingAssistantText: { value: '' },
      pendingAssistantBlocks: { value: [] },
    });
    shared.commitReconciledWorkingSet('s1', {}, { messages: [], artifacts: [] });
    return shared;
  }

  counts.analyze = 0;
  commit(makeState([{ type: 'user', text: 'hello' }]));
  assert.equal(counts.analyze, 0, 'no recovery analysis when no child candidates exist');

  const childA = { type: 'system', modelRecovery: { agent_id: 'c1', operation_id: 'ca', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline } };
  const childB = { type: 'system', modelRecovery: { agent_id: 'c2', operation_id: 'cb', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline } };
  const fgItem = { type: 'system', turnErrorNotice: true, modelRecovery: { operation_id: 'fg', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline } };
  const state2 = makeState([childA, childB, fgItem]);
  const shared2 = commit(state2);
  assert.equal(counts.analyze, 1, 'single analysis shared across all child candidates');
  assert.equal(state2.chatItems.filter(item => item.modelRecovery).length, 2, 'only the two open child waits survive');
  assert.equal(shared2.liveChatItemKeptForHydration(fgItem), false, 'foreground recovery not kept by hydration predicate');
  assert.equal(shared2.liveChatItemKeptForHydration(childA), true, 'active child recovery kept by hydration predicate');
});

test('Web session switch drops closed turn-1 cached notice, keeps unpersisted op child wait, and skips cached filter on live branch', async () => {
  let filterCalls = 0;
  const countingRecovery = {
    ...modelRecovery,
    filterUnclosedRecoveryItems(...args) {
      filterCalls += 1;
      return modelRecovery.filterUnclosedRecoveryItems(...args);
    },
  };
  const rt = bootWebBridge(countingRecovery);
  const saved = {
    metadata: { id: 'S1', title: 'S1' }, artifacts: [], transcript_revision: 'rev-1',
    messages: [userMsg('q1'), asstMsg('a1')],
  };
  rt.setHandler('web_access_load_session_chunk', ({ id }) => chunkResponse({ ...saved, metadata: { id, title: id } }));
  rt.setHandler('get_session_timeline', async () => []);
  await rt.sessions.switchToSession('S1');
  rt.emit('chat:turn_started', { session_id: 'S1' });
  const r1 = { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  rt.emit('chat:transient_error', { session_id: 'S1', error: 'Rate limit exceeded', model_recovery: r1 });
  const outerT1 = rt.view().activeTurnTimelineId;
  assert.equal(visibleWaits(rt.view().chatItems).length, 1);
  await rt.sessions.switchToSession('S2');

  rt.setHandler('get_session_timeline', async sessionArg => (sessionArg?.sessionId === 'S1' || sessionArg === 'S1') ? [
    { turn_id: outerT1, event: 'user_start', timestamp: Date.now() - 5000 },
    { turn_id: outerT1, event: 'model_recovery', timestamp: Date.now() - 4000, model_recovery: r1 },
    { turn_id: outerT1, event: 'assistant_done', timestamp: Date.now() - 3000, status: 'Completed' },
    { turn_id: 'T2_outer', event: 'user_start', timestamp: Date.now() - 2000 },
  ] : []);
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id, 'rev-2', saved.messages));
  filterCalls = 0;
  await rt.sessions.switchToSession('S1');
  assert.equal(rt.view().chatItems.filter(item => item.modelRecovery && !item.legacyConversationOnly).length, 0,
    'closed turn-1 cached foreground wait not resurrected on switch back');
  assert.equal(filterCalls, 0, 'live-presentation branch never runs cachedRecoveryNotices filter');

  // Unpersisted child op-B live notice survives closedAgents from an earlier op-A terminal on disk.
  const rt2 = bootWebBridge();
  rt2.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id));
  rt2.setHandler('get_session_timeline', async () => []);
  await rt2.sessions.switchToSession('C1');
  const liveOpB = { agent_id: 'child-9', operation_id: 'op-B-new', turn_id: 'origin-B', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  rt2.emit('chat:transient_error', { session_id: 'C1', error: 'Rate limit exceeded', model_recovery: liveOpB });
  assert.equal(visibleWaits(rt2.view().chatItems).length, 1);
  await rt2.sessions.switchToSession('other-session');
  rt2.setHandler('get_session_timeline', async () => [
    { turn_id: 'agent:child-9', event: 'model_recovery', timestamp: 1, model_recovery: { ...liveOpB, operation_id: 'op-A-old' } },
    { turn_id: 'agent:child-9', event: 'model_recovery_terminal', timestamp: 2, agent_id: 'child-9' },
  ]);
  rt2.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id, 'rev-3'));
  await rt2.sessions.switchToSession('C1');
  const keptB = rt2.view().chatItems.filter(item => item.modelRecovery?.operation_id === 'op-B-new' && !item.legacyConversationOnly);
  assert.equal(keptB.length, 1, 'live child op-B notice kept across switch even though its row has not hit disk');
});
