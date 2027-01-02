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
  markNativeLaneAuthoritativeReload,
} from '../src/features/codex/code-native-lane.js';
import { pairDeepSeekTimeline, projectDeepSeekConversation } from '../src/features/conversation/deepseek-conversation.js';
import { reloadSessionAfterRewind } from '../src/features/codex/checkpoints.js';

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
  // Counter-unique instead of a constant: id-keyed assertions within one
  // boot must never be decided by uuid collisions. The counter resets per
  // bootWebBridge call — ids repeat across boots, which is safe because
  // each boot owns isolated bridge/lane state.
  let uuidSeq = 0;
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
    crypto: { randomUUID: () => `00000000-0000-4000-8000-${String(++uuidSeq).padStart(12, '0')}` },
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
  assert.equal(multi.length, 2, 'no phantom interrupted card beside the two open lineages');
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
  hydrateNativeLane(lane, { messages: [userMsg('turn 1 prompt'), userMsg('turn 2 prompt')] }, [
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

  // Contrast leg for the name's "only when no newer turn" clause: the same
  // completed turn-1 timeline with the terminal fence firing during the load
  // but NO newer live turn. The stale done is now honored: the observed
  // terminal with no later live activity forces the lane idle despite the
  // stale pending busy=true, and the stale pre-fence pending question is
  // not replayed.
  {
    const idleLane = createNativeLane();
    const idleReached = deferred();
    const idleReply = deferred();
    const idleInvoke = cmd => {
      if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('q1')] });
      if (cmd === 'get_session_timeline') return Promise.resolve([
        { turn_id: 'T1_backend', event: 'user_start', timestamp: Date.now() - 10_000 },
        { turn_id: 'T1_backend', event: 'assistant_done', timestamp: Date.now() - 9000, status: 'Completed' },
      ]);
      if (cmd === 'get_pending_user_inputs') { idleReached.resolve(); return idleReply.promise; }
      return Promise.resolve([]);
    };
    const idleRun = loadNativeSessionLaneSnapshot({ lane: idleLane, sessionId: 'S1-idle', language: 'en', invoke: idleInvoke });
    await idleReached.promise;
    applyNativeChatEvent(idleLane, 'chat:done', { session_id: 'S1-idle', status: 'Completed' }, { language: 'en' });
    idleReply.resolve({ busy: true, pending: [{ id: 'req-stale', questions: [{ id: 'x', question: 'Pick?' }] }] });
    const idleResult = await idleRun;
    assert.equal(idleResult.fenceChanged, true, 'contrast: the same fence fired with no newer turn');
    assert.equal(idleResult.lane.busy, false, 'no newer turn: the stale turn-1 done is honored and the lane goes idle');
    assert.equal(idleResult.lane.items.filter(item => item.type === 'user_input' && item.toolCallId === 'req-stale').length, 0,
      'no newer turn: the stale pre-fence pending question is not replayed');
  }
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
        { turn_id: 'turn_be_late', event: 'user_start', timestamp: t0 },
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

test('send_error ghost turn never shifts recovery slice placement', () => {
  const t0 = Date.now() - 60_000;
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

test('placements slice map keeps findIndex first-occurrence semantics on duplicate turn ids', () => {
  // The slice lookup is a prebuilt turn_id → position Map built once per
  // hydrate (perf: the old findIndex rescanned every alignment start for each
  // candidate resolution). Duplicate turn ids in the alignment starts are the
  // semantic edge the Map must preserve: FIRST occurrence wins (findIndex
  // semantics), so a naive last-write Map build would shift the notice into
  // the duplicate occurrence's slice.
  const t0 = Date.now() - 60_000;
  const lane = createNativeLane();
  hydrateNativeLane(lane, { messages: [userMsg('first prompt'), userMsg('second prompt')] }, [
    { turn_id: 'turn_dup', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_dup', event: 'user_start', timestamp: t0 + 1000 },
    // The open wait must sit on the LAST start's turn (the analyzer closes
    // foreground waits on superseded start turns), so the duplicate id's
    // second occurrence is the live turn while slice resolution must still
    // bind to the FIRST occurrence.
    { turn_id: 'turn_dup', event: 'model_recovery', timestamp: t0 + 2000, model_recovery: { operation_id: 'op-dup', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline } },
  ], { language: 'en', busy: true });
  assert.equal(visibleWaits(lane.items).length, 1, 'one open foreground wait materializes');
  const perTurn = projectNativeLane(lane, 'dup', { language: 'en' }).turns
    .map(turn => turn.presentation.filter(item => item.legacyItem?.modelRecovery).length);
  assert.deepEqual(perTurn, [1, 0],
    'the wait lands in the FIRST turn_dup slice (findIndex semantics), not the duplicate occurrence');
});

test('bare transient warnings and careful_blocked cards survive a switch-back hydration', () => {
  // Live lane: a bare-string error bubble (not model-service classified) and
  // a dangerous-tool careful_blocked card render pre-switch. Both are
  // live-only (saved transcripts never restore them) and predate the
  // switch-away baseline, so the changed-since-baseline arm never covered
  // them and the switch back used to wipe them silently.
  const now = Date.now();
  const lane = createNativeLane();
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 's', content: 'do it' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:transient_error', { error: 'upstream socket reset' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:tool_end', {
    id: 'tool-1', output: 'denied', success: false,
    metadata: { safety_level: 'dangerous', blocked: true, reason: 'destructive' },
  }, { language: 'en' });
  const bareWarning = item => item.type === 'system' && typeof item.text === 'string'
    && item.text.startsWith('⚠️') && item.text.includes('upstream socket reset');
  assert.ok(lane.items.some(bareWarning), 'pre: bare transient warning rendered');
  assert.equal(lane.items.filter(item => item.type === 'careful_blocked').length, 1, 'pre: careful_blocked card rendered');
  // Switch back: non-authoritative hydration rebuilds from the saved transcript.
  hydrateNativeLane(lane, { messages: [userMsg('do it')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: now },
  ], { language: 'en', busy: true });
  assert.ok(lane.items.some(bareWarning), 'bare transient warning survives the switch-back');
  assert.equal(lane.items.filter(item => item.type === 'careful_blocked').length, 1,
    'careful_blocked card survives the switch-back');

  // An authoritative reload (rewind/undo) intentionally drops prior live state.
  applyNativeChatEvent(lane, 'chat:transient_error', { error: 'second bare failure' }, { language: 'en' });
  hydrateNativeLane(lane, { messages: [userMsg('do it')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: now },
  ], { language: 'en', busy: true, authoritative: true });
  assert.equal(lane.items.some(bareWarning), false, 'authoritative reload drops the surviving transient warning');
  assert.equal(lane.items.some(item => item.type === 'system' && String(item.text || '').includes('second bare failure')), false,
    'authoritative reload drops the newly rendered transient too');
});

test('chat:done hides non-waiting foreground recovery notices consistently with hydration for all statuses', () => {
  // Covers every settleRecoveryNotices status family: Completed with no error
  // settles recovered, Interrupted/Cancelled with no error settle cancelled,
  // and an errored terminal settles stopped — the hide loop runs on all of
  // them, so the live view must drop the standalone bubble in each case.
  for (const [status, error] of [
    ['Completed', null],
    ['Interrupted', null],
    ['Cancelled', null],
    ['Failed', 'Rate limit exceeded: fatal'],
  ]) {
    const lane = createNativeLane();
    appendLocalUserMessage(lane, 'q');
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: { operation_id: `op-live-${status}`, state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline } }, { language: 'en' });
    // Creation precondition: the hide assertions below are only meaningful
    // when the waiting card actually existed before chat:done — a no-op
    // creation regression must fail here instead of passing vacuously
    // through the post-done zero-count.
    assert.equal(visibleWaits(lane.items).length, 1, `${status}: pre: the waiting card exists before chat:done`);
    applyNativeChatEvent(lane, 'chat:done', { status, error }, { language: 'en' });
    const liveVisible = projectNativeLane(lane, 's', { language: 'en' }).turns.at(-1)
      .presentation.filter(item => item.legacyItem?.modelRecovery);
    assert.equal(liveVisible.length, 0, `${status}: live view has 0 standalone recovery bubbles after chat:done`);
  }

  // Consistency leg: hydration never restores non-waiting foreground
  // recovery bubbles (terminal presentation comes from the collapsed
  // timeline card), so the hidden live view above must agree with the
  // post-hydration reconstruction for the same settled status family.
  for (const [status, settledState] of [
    ['Completed', 'recovered'],
    ['Interrupted', 'cancelled'],
    ['Cancelled', 'cancelled'],
    ['Failed', 'stopped'],
  ]) {
    const lane = createNativeLane();
    hydrateNativeLane(lane, { messages: [userMsg('q')] }, [
      { turn_id: 'T1', event: 'user_start', timestamp: deadline - 130_000 },
      { turn_id: 'T1', event: 'model_recovery', timestamp: deadline - 129_000, model_recovery: { operation_id: `op-hydr-${status}`, state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline } },
      { turn_id: 'T1', event: 'model_recovery', timestamp: deadline - 128_000, model_recovery: { operation_id: `op-hydr-${status}`, state: settledState, attempt: 2, max_attempts: 20, next_retry_at_ms: null } },
    ], { language: 'en', busy: false });
    const hydratedVisible = projectNativeLane(lane, 's', { language: 'en' }).turns.at(-1)
      .presentation.filter(item => item.legacyItem?.modelRecovery);
    assert.equal(hydratedVisible.length, 0, `${status}: hydrated view has 0 standalone recovery bubbles (agrees with the hidden live view)`);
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

  // Distinguish latest-open from a naive reverse scan: the last array start T2
  // is already completed, so the remaining open start T1 is the owning turn.
  const stateCompletedLast = {
    settings: { language: 'en' },
    chatItems: [],
    activeTurnTimelineId: null,
    turnTimeline: [
      { turn_id: 'T1', event: 'user_start', timestamp: 10 },
      { turn_id: 'T2', event: 'user_start', timestamp: 20 },
      { turn_id: 'T2', event: 'assistant_done', timestamp: 30, status: 'Completed' },
    ],
  };
  const rowCompleted = shared.recordModelRecoveryTimeline(stateCompletedLast, null, receipt);
  assert.equal(rowCompleted.turn_id, 'T1', 'recorder skips completed last start and uses remaining open turn');

  // Standalone fallback (no PinvouBridgeShared on window) also picks the same open turn.
  const standaloneWindow = {};
  standaloneWindow.PinvouModelRecovery = modelRecovery;
  const standaloneCtx = vm.createContext({ window: standaloneWindow, PinvouModelRecovery: modelRecovery });
  vm.runInContext(readSrc('src/shared/bridge-messages.js'), standaloneCtx);
  const state2 = { settings: { language: 'en' }, chatItems: [], turnTimeline: state.turnTimeline.map(event => ({ ...event })) };
  standaloneWindow.PinvouBridgeMessages.addModelServiceErrorNotice({ model_recovery: receipt, error: 'Rate limit exceeded' }, state2,
    (text, extra) => state2.chatItems.push({ type: 'system', text, ...extra }), false);
  assert.equal(state2.chatItems[0].recoveryTurnId, 'T2', 'standalone bridge-messages fallback also uses latest open start');
  const state3 = { settings: { language: 'en' }, chatItems: [],
    turnTimeline: stateCompletedLast.turnTimeline.map(event => ({ ...event })) };
  standaloneWindow.PinvouBridgeMessages.addModelServiceErrorNotice({ model_recovery: receipt, error: 'Rate limit exceeded' }, state3,
    (text, extra) => state3.chatItems.push({ type: 'system', text, ...extra }), false);
  assert.equal(state3.chatItems[0].recoveryTurnId, 'T1', 'standalone fallback also skips completed last start');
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


// ── Fix-wave regressions: P1/P2 review findings ─────────────────────────────

test('P1-1 classic bridge resolves local ui_* recoveryTurnId against backend turn_* timeline (cached, live, cold)', async () => {
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  const receipt = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 };
  let revision = 0;
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id, `ns-rev-${++revision}`));
  rt.setHandler('get_session_timeline', async () => []);
  assert.equal(await rt.sessions.switchToSession('parent'), true);
  rt.emit('chat:turn_started', { session_id: 'parent' });
  rt.emit('chat:transient_error', {
    session_id: 'parent', error: 'Rate limit exceeded: fixture', model_recovery: receipt,
  });
  const cached = visibleWaits(rt.view().chatItems);
  assert.equal(cached.length, 1);
  const localTurnId = cached[0].recoveryTurnId;
  assert.ok(localTurnId && localTurnId.startsWith('ui_'), 'cached notice carries local ui_* turn id');

  await rt.sessions.switchToSession('other');
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn_be_open', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_be_open', event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
    { turn_id: 'turn_be_open', event: 'model_recovery', timestamp: t0 + 20,
      model_recovery: { ...receipt, state: 'interrupted', next_retry_at_ms: null } },
    { turn_id: 'turn_be_open', event: 'assistant_done', timestamp: t0 + 30, status: 'Interrupted' },
  ]);
  // Live-presentation restore path (hydrateLiveSession=true) with the cached ui_* notice.
  rt.emit('chat:turn_started', { session_id: 'other' });
  rt.emit('chat:transient_error', {
    session_id: 'other', error: 'Rate limit exceeded: fixture', model_recovery: receipt,
  });
  await rt.sessions.switchToSession('parent');
  assert.equal(visibleWaits(rt.view().chatItems).length, 0,
    'cached restore drops op-less foreground wait closed by backend turn terminal');

  // Cold reopen (no cached buffer) reconstructs an unclosed persisted foreground wait.
  const coldReceipt = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 };
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn_be_cold', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_be_cold', event: 'model_recovery', timestamp: t0 + 10, model_recovery: coldReceipt },
  ]);
  assert.equal(await rt.sessions.switchToSession('cold-foreground'), true);
  const coldWait = visibleWaits(rt.view().chatItems);
  assert.equal(coldWait.length, 1, 'cold reopen materializes unclosed persisted foreground wait');
  assert.equal(coldWait[0].recoveryTurnId, 'turn_be_cold');
});

test('P1-1 classic bridge live hydrate drops closed ui_* no-op wait against backend turn id', async () => {
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  const receipt = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 };
  let revision = 0;
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id, `live-ns-${++revision}`));
  assert.equal(await rt.sessions.switchToSession('sched-live-ns'), true);
  rt.emit('chat:turn_started', { session_id: 'sched-live-ns' });
  rt.emit('chat:transient_error', {
    session_id: 'sched-live-ns', error: 'Rate limit exceeded: fixture', model_recovery: receipt,
  });
  const liveWait = visibleWaits(rt.view().chatItems);
  assert.equal(liveWait.length, 1);
  assert.ok(String(liveWait[0].recoveryTurnId || '').startsWith('ui_'));
  await rt.sessions.switchToSession('other');
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn_other_backend', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_other_backend', event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
    { turn_id: 'turn_other_backend', event: 'model_recovery', timestamp: t0 + 20,
      model_recovery: { ...receipt, state: 'stopped', next_retry_at_ms: null } },
  ]);
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'sched-live-ns', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  assert.equal(visibleWaits(rt.view().chatItems).length, 0,
    'hydrateLiveSession cached filter consults backend turn_* timeline despite local ui_* recoveryTurnId');
});

test('P1-2 attempt N to N+1 cross-form adoption closes foreground and child waits', () => {
  const wait = { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const terminal = { operation_id: 'op-adopt-n1', state: 'interrupted', attempt: 2, max_attempts: 5, next_retry_at_ms: null };
  const analysis = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'user_start', timestamp: 1 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: wait },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 3, model_recovery: terminal },
  ]);
  assert.equal(analysis.entries.length, 1, 'foreground attempt N+1 terminal adopts attempt N wait');
  assert.equal(analysis.isReceiptClosed(wait), true);
  assert.equal(analysis.waitingForegroundEntries().length, 0);

  const lane = createNativeLane();
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: wait }, { language: 'en' });
  hydrateNativeLane(lane, { messages: [userMsg('q')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1001, model_recovery: wait },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1002, model_recovery: terminal },
  ], { language: 'en', busy: true });
  assert.equal(visibleWaits(lane.items).length, 0, 'hydration materializes no stale attempt-1 wait');

  const childWait = { agent_id: 'c-n1', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const childRecovered = { agent_id: 'c-n1', operation_id: 'child-n1-op', state: 'recovered', attempt: 2, max_attempts: 5, next_retry_at_ms: null };
  const childAnalysis = analyzeRecoveryTimeline([
    { turn_id: 'agent:c-n1', event: 'model_recovery', timestamp: 1, model_recovery: childWait },
    { turn_id: 'agent:c-n1', event: 'model_recovery', timestamp: 2, model_recovery: childRecovered },
  ]);
  assert.equal(childAnalysis.entries.length, 1, 'child attempt N+1 adoption closes attempt N wait');
  assert.equal(childAnalysis.isReceiptClosed(childWait), true);
  assert.equal(childAnalysis.entries[0].receipt.operation_id, 'child-n1-op');

  // A stale lower-attempt terminal must not adopt/close a higher-attempt wait.
  const higherWait = { ...wait, attempt: 3 };
  const lowerTerminal = { ...terminal, operation_id: 'op-lower', attempt: 2 };
  const lowerAnalysis = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'user_start', timestamp: 1 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: higherWait },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 3, model_recovery: lowerTerminal },
  ]);
  assert.equal(lowerAnalysis.isReceiptClosed(higherWait), false, 'lower attempt terminal never closes higher attempt wait');
  assert.equal(lowerAnalysis.waitingForegroundEntries().length, 1);
});

test('P1-3 live events during pending await survive hydration and rehydration preserves stream', async () => {
  const lane = createNativeLane();
  const pendingReached = deferred();
  const pendingReply = deferred();
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [] });
    if (cmd === 'get_session_timeline') return Promise.resolve([]);
    if (cmd === 'get_pending_user_inputs') {
      pendingReached.resolve();
      return pendingReply.promise;
    }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'live1', language: 'en', invoke });
  await pendingReached.promise;
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'live1', content: 'hello live' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:tool_start', { session_id: 'live1', id: 'tool-1', name: 'shell', args: {} }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:delta', { session_id: 'live1', text: 'partial stream' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:user_input_required', {
    session_id: 'live1', id: 'req-live-1', questions: [{ id: 'q', question: 'Pick?' }],
  }, { language: 'en' });
  pendingReply.resolve({ busy: true, pending: [{ id: 'req-live-1', questions: [{ id: 'q', question: 'Pick?' }] }] });
  const result = await run;
  assert.equal(result.lane.busy, true);
  assert.equal(result.lane.streamText, 'partial stream', 'live delta stream survives hydration');
  assert.equal(result.lane.items.filter(item => item.type === 'user' && item.text === 'hello live').length, 1);
  assert.equal(result.lane.items.filter(item => item.type === 'tool' && item.toolId === 'tool-1').length, 1);
  assert.equal(result.lane.items.filter(item => item.type === 'user_input' && item.toolCallId === 'req-live-1').length, 1);
  assert.equal(result.lane.items.filter(item => item.type === 'assistant' && item.streaming).length, 1);

  // Reconnect/switch-back rehydration must not wipe the accumulated live stream.
  const pendingAgain = deferred();
  const pendingReachedAgain = deferred();
  const invokeAgain = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [] });
    if (cmd === 'get_session_timeline') return Promise.resolve([]);
    if (cmd === 'get_pending_user_inputs') {
      pendingReachedAgain.resolve();
      return pendingAgain.promise;
    }
    return Promise.resolve([]);
  };
  const rerun = loadNativeSessionLaneSnapshot({ lane, sessionId: 'live1', language: 'en', invoke: invokeAgain });
  await pendingReachedAgain.promise;
  pendingAgain.resolve({ busy: true, pending: [] });
  const second = await rerun;
  assert.equal(second.lane.streamText, 'partial stream', 'reconnect rehydration keeps accumulated stream');
  assert.equal(second.lane.items.filter(item => item.type === 'assistant' && item.streaming).length, 1,
    'rehydration does not duplicate the streaming assistant item');
  assert.equal(second.lane.items.filter(item => item.type === 'tool' && item.toolId === 'tool-1').length, 1);
  assert.equal(second.lane.items.filter(item => item.type === 'user' && item.text === 'hello live').length, 1);

  // Optimistic send re-echo after hydration must not create a duplicate local start.
  const optimistic = createNativeLane();
  appendLocalUserMessage(optimistic, 'optimistic prompt');
  const optPending = deferred();
  const optReached = deferred();
  const optInvoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [] });
    if (cmd === 'get_session_timeline') return Promise.resolve([]);
    if (cmd === 'get_pending_user_inputs') {
      optReached.resolve();
      return optPending.promise;
    }
    return Promise.resolve([]);
  };
  const optRun = loadNativeSessionLaneSnapshot({ lane: optimistic, sessionId: 'opt1', language: 'en', invoke: optInvoke });
  await optReached.promise;
  optPending.resolve({ busy: true, pending: [] });
  await optRun;
  applyNativeChatEvent(optimistic, 'chat:user_message', { session_id: 'opt1', content: 'optimistic prompt' }, { language: 'en' });
  assert.equal(optimistic.items.filter(item => item.type === 'user' && item.text === 'optimistic prompt').length, 1);
  assert.equal(optimistic.timeline.filter(event => event.event === 'user_start').length, 1,
    'echo after hydration reuses the single local start');
});

test('P1-4 busy/liveness reconciliation: stale busy false, start-then-done, cold busy thinking', async () => {
  // (a) stale busy=false must not override a live new turn.
  {
    const lane = createNativeLane();
    const pendingReached = deferred();
    const pendingReply = deferred();
    const invoke = cmd => {
      if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('old')] });
      if (cmd === 'get_session_timeline') return Promise.resolve([
        { turn_id: 'T0', event: 'user_start', timestamp: Date.now() - 5000 },
        { turn_id: 'T0', event: 'assistant_done', timestamp: Date.now() - 4000, status: 'Completed' },
      ]);
      if (cmd === 'get_pending_user_inputs') { pendingReached.resolve(); return pendingReply.promise; }
      return Promise.resolve([]);
    };
    const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'livea', language: 'en', invoke });
    await pendingReached.promise;
    applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'livea', content: 'new live turn' }, { language: 'en' });
    pendingReply.resolve({ busy: false, pending: [] });
    const result = await run;
    assert.equal(result.lane.busy, true, 'stale pending busy=false does not clear live new turn');
    assert.ok(result.lane.thinking && result.lane.thinking.active, 'live thinking retained');
  }
  // (b) start-then-done during await must not stay busy on stale busy=true.
  {
    const lane = createNativeLane();
    const pendingReached = deferred();
    const pendingReply = deferred();
    const invoke = cmd => {
      if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('old')] });
      if (cmd === 'get_session_timeline') return Promise.resolve([]);
      if (cmd === 'get_pending_user_inputs') { pendingReached.resolve(); return pendingReply.promise; }
      return Promise.resolve([]);
    };
    const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'liveb', language: 'en', invoke });
    await pendingReached.promise;
    applyNativeChatEvent(lane, 'chat:done', { session_id: 'liveb', status: 'Completed' }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'liveb', content: 'turn two' }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:done', { session_id: 'liveb', status: 'Completed' }, { language: 'en' });
    pendingReply.resolve({ busy: true, pending: [] });
    const result = await run;
    assert.equal(result.lane.busy, false, 'start-then-done stays idle despite stale pending busy=true');
    assert.equal(result.lane.thinking, null);
  }
  // (c) cold busy restore synthesizes thinking.
  {
    const lane = createNativeLane();
    const invoke = cmd => {
      if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('cold')] });
      if (cmd === 'get_session_timeline') return Promise.resolve([
        { turn_id: 'Tc', event: 'user_start', timestamp: Date.now() - 1000 },
      ]);
      if (cmd === 'get_pending_user_inputs') return Promise.resolve({ busy: true, pending: [] });
      return Promise.resolve([]);
    };
    const result = await loadNativeSessionLaneSnapshot({ lane, sessionId: 'coldb', language: 'en', invoke });
    assert.equal(result.lane.busy, true);
    assert.ok(result.lane.thinking && result.lane.thinking.active, 'cold busy restore synthesizes active thinking');
  }
});

test('P1-5 fenceChanged keeps fresh pending question replay for a live new turn', async () => {
  const lane = createNativeLane();
  const pendingReached = deferred();
  const pendingReply = deferred();
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('q1')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([
      { turn_id: 'T1', event: 'user_start', timestamp: Date.now() - 10_000 },
      { turn_id: 'T1', event: 'assistant_done', timestamp: Date.now() - 9_000, status: 'Completed' },
    ]);
    if (cmd === 'get_pending_user_inputs') { pendingReached.resolve(); return pendingReply.promise; }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'fenceq', language: 'en', invoke });
  await pendingReached.promise;
  applyNativeChatEvent(lane, 'chat:done', { session_id: 'fenceq', status: 'Completed' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'fenceq', content: 'q2' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:user_input_required', {
    session_id: 'fenceq', id: 'req-turn2', questions: [{ id: 'x', question: 'Pick?' }],
  }, { language: 'en' });
  pendingReply.resolve({ busy: true, pending: [{ id: 'req-turn2', questions: [{ id: 'x', question: 'Pick?' }] }] });
  const result = await run;
  assert.equal(result.fenceChanged, true);
  assert.equal(result.lane.busy, true);
  const cards = result.lane.items.filter(item => item.type === 'user_input' && item.toolCallId === 'req-turn2');
  assert.equal(cards.length, 1, 'active question card preserved/replayed for live new turn');
  assert.equal(cards[0].resolved, false);
  assert.equal(cards[0].cardState, 'active');
});

test('P1-6 stale local ui_turn_index never overwrites hydrated turn error and 30s skew maps', () => {
  const t0 = Date.now() - 60_000;
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'q2');
  applyNativeChatEvent(lane, 'chat:done', { status: 'Completed' }, { language: 'en' });
  assert.ok(lane.timeline.find(event => event.event === 'user_start').ui_turn_index === 0,
    'precondition: local live turn carries stale index 0');
  hydrateNativeLane(lane, { messages: [userMsg('q1'), userMsg('q2')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: t0 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Interrupted', error: 'Rate limit exceeded: turn1' },
  ], { language: 'en', busy: false });
  const turns = projectNativeLane(lane, 'stale-index', { language: 'en' }).turns;
  assert.equal(turns[0].status, 'Interrupted', 'hydrated T1 keeps Interrupted status');
  assert.ok(String(turns[0].error || '').includes('Rate limit exceeded: turn1'), 'hydrated T1 keeps its error');
  assert.equal(turns[1].status, 'Completed', 'unpaired local turn maps to its own user bubble');

  // 30s client clock skew: local start still maps to backend turn without duplication.
  const skewLane = createNativeLane();
  appendLocalUserMessage(skewLane, 'skew turn');
  const localStart = skewLane.timeline.find(event => event.event === 'user_start');
  const skewReceipt = { operation_id: 'skew-op', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  applyNativeChatEvent(skewLane, 'chat:transient_error', { model_recovery: skewReceipt }, { language: 'en' });
  hydrateNativeLane(skewLane, { messages: [userMsg('skew turn')] }, [
    { turn_id: 'turn_skew', event: 'user_start', timestamp: localStart.timestamp + 30_000 },
    { turn_id: 'turn_skew', event: 'model_recovery', timestamp: localStart.timestamp + 30_010, model_recovery: skewReceipt },
    { turn_id: 'turn_skew', event: 'assistant_done', timestamp: localStart.timestamp + 30_020, status: 'Interrupted' },
  ], { language: 'en', busy: false });
  assert.deepEqual(skewLane.timeline.filter(event => event.event === 'user_start').map(event => event.turn_id),
    ['turn_skew'], '30s skew local start pairs onto backend start');
  assert.ok(skewLane.timeline.filter(event => event.event === 'model_recovery')
    .every(event => event.turn_id === 'turn_skew'), 'recovery row stays on mapped backend turn');
  const pairedSkewStart = skewLane.timeline.find(event => event.event === 'user_start' && event.turn_id === 'turn_skew');
  assert.equal(pairedSkewStart.timestamp - localStart.timestamp, 30_000,
    'precondition: the paired fixture timestamps really carry the +30s server-ahead skew');

  // Multi-turn op-less skew with an exact anchor calibrating clock offset:
  // local clock runs 30s ahead of backend timestamps; the second op-less turn
  // must still pair by calibrated proximity rather than remain a duplicate.
  const base = Date.now() - 60_000;
  const skewed = createNativeLane();
  skewed.items.push({ id: 1, type: 'user', text: 'anchor prompt' }, { id: 2, type: 'user', text: 'second prompt' });
  skewed.timeline.push(
    { turn_id: 'turn_exact_anchor', event: 'user_start', timestamp: base + 30_000 },
    { turn_id: 'turn_exact_anchor', event: 'assistant_done', timestamp: base + 31_000, status: 'Completed' },
    { turn_id: 'ui_native_second', event: 'user_start', timestamp: base + 30_100 },
    { turn_id: 'ui_native_second', event: 'assistant_done', timestamp: base + 31_100, status: 'Completed' },
  );
  hydrateNativeLane(skewed, { messages: [userMsg('anchor prompt'), userMsg('second prompt')] }, [
    { turn_id: 'turn_exact_anchor', event: 'user_start', timestamp: base },
    { turn_id: 'turn_exact_anchor', event: 'assistant_done', timestamp: base + 1000, status: 'Completed' },
    { turn_id: 'turn_backend_second', event: 'user_start', timestamp: base + 100 },
    { turn_id: 'turn_backend_second', event: 'assistant_done', timestamp: base + 1100, status: 'Completed' },
  ], { language: 'en', busy: false });
  assert.deepEqual(skewed.timeline.filter(event => event.event === 'user_start').map(event => event.turn_id),
    ['turn_exact_anchor', 'turn_backend_second'], 'op-less second turn pairs under 30s skew using calibrated offset');
  assert.deepEqual(projectNativeLane(skewed, 'skew-multi', { language: 'en' }).turns.map(turn => turn.status),
    ['Completed', 'Completed'], 'both op-less skewed turns project their own lifecycle');
});

test('P1-7 rewind/undo authoritative reload drops prior timeline extras', () => {
  const t0 = Date.now() - 60_000;
  const lane = createNativeLane();
  hydrateNativeLane(lane, {
    messages: [userMsg('one'), asstMsg('a1'), userMsg('two'), asstMsg('a2'), userMsg('three')],
  }, [
    { turn_id: 'T1', event: 'user_start', timestamp: t0 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Interrupted', error: 'Rate limit exceeded: turn1' },
    { turn_id: 'T2', event: 'user_start', timestamp: t0 + 2000 },
    { turn_id: 'T2', event: 'assistant_done', timestamp: t0 + 3000, status: 'Failed', error: 'boom' },
    { turn_id: 'T3', event: 'user_start', timestamp: t0 + 4000 },
  ], { language: 'en', busy: true });
  hydrateNativeLane(lane, { messages: [userMsg('one'), asstMsg('a1')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: t0 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Interrupted', error: 'Rate limit exceeded: turn1' },
  ], { language: 'en', busy: false, authoritative: true });
  const turns = projectNativeLane(lane, 'rewind', { language: 'en' }).turns;
  assert.equal(turns.length, 1, 'rewind authoritative reload drops truncated turns');
  assert.equal(turns[0].status, 'Interrupted');
  assert.ok(String(turns[0].error || '').includes('Rate limit exceeded: turn1'), 'kept turn keeps its own error');
  assert.ok(!String(turns[0].error || '').includes('boom'), 'dropped T2 error never re-pairs onto kept turn');
});

test('P1-8 failed pending fetch is not treated as idle and keeps persisted foreground wait', async () => {
  const lane = createNativeLane();
  let pendingCalls = 0;
  const t0 = Date.now() - 1000;
  const wait = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 };
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('q')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([
      { turn_id: 'Tf', event: 'user_start', timestamp: t0 },
      { turn_id: 'Tf', event: 'model_recovery', timestamp: t0 + 10, model_recovery: wait },
    ]);
    if (cmd === 'get_pending_user_inputs') {
      pendingCalls += 1;
      return Promise.reject(new Error('pending read failed'));
    }
    return Promise.resolve([]);
  };
  const result = await loadNativeSessionLaneSnapshot({ lane, sessionId: 'pendingfail', language: 'en', invoke });
  assert.ok(pendingCalls >= 2, 'pending fetch retried before giving up');
  assert.equal(result.pendingUnavailable, true);
  assert.equal(result.lane.busy, true, 'unavailable pending registry does not force idle while wait is open');
  assert.equal(visibleWaits(result.lane.items).length, 1, 'persisted open foreground wait is kept conservatively');
});

test('P1-9 crossFormRecoveryItemMatch requires XOR operation_id presence', () => {
  const opA = { text: 'A', modelRecovery: { agent_id: 'c', operation_id: 'op-A', state: 'waiting', attempt: 1, max_attempts: 5 } };
  const opB = { text: 'B', modelRecovery: { agent_id: 'c', operation_id: 'op-B', state: 'waiting', attempt: 1, max_attempts: 5 } };
  const restored = restoreChildRecoveryNotices([opA, opB], [opB]);
  assert.deepEqual(restored.map(item => item.modelRecovery.operation_id), ['op-A', 'op-B'],
    'two distinct operation ids never steal/duplicate each other');
  const cross = restoreChildRecoveryNotices([opA], [opB]);
  assert.deepEqual(cross.map(item => item.modelRecovery.operation_id), ['op-A', 'op-B'],
    'different operation id never replaces previous op-bearing card');
  const fgA = { text: 'fgA', modelRecovery: { operation_id: 'fg-A', state: 'waiting', attempt: 1, max_attempts: 5 } };
  const fgB = { text: 'fgB', modelRecovery: { operation_id: 'fg-B', state: 'waiting', attempt: 1, max_attempts: 5 } };
  const fgRestored = restoreChildRecoveryNotices([fgA], [fgB]);
  assert.deepEqual(fgRestored.map(item => item.modelRecovery.operation_id), ['fg-A'],
    'foreground op-bearing card is not stolen by a different operation id');
});

test('P1-10 recovered/interrupted finality resists equal/lower-attempt stopped/cancelled (analyzer + live)', () => {
  for (const finalState of ['recovered', 'interrupted']) {
    for (const staleState of ['stopped', 'cancelled']) {
      const wait = { operation_id: `final-${finalState}`, state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline };
      const analysis = analyzeRecoveryTimeline([
        { turn_id: 'T1', event: 'model_recovery', timestamp: 1, model_recovery: wait },
        { turn_id: 'T1', event: 'model_recovery', timestamp: 2, model_recovery: { ...wait, state: finalState, next_retry_at_ms: null } },
        { turn_id: 'T1', event: 'model_recovery', timestamp: 3, model_recovery: { ...wait, state: staleState, attempt: 2, next_retry_at_ms: null } },
      ]);
      assert.equal(analysis.entries[0].receipt.state, finalState,
        `${finalState} not overwritten by equal-attempt ${staleState}`);
      assert.equal(analysis.isReceiptClosed(wait), true, `${finalState} stays closed`);
      assert.equal(analysis.waitingForegroundEntries().length, 0, 'recovered/interrupted episode never reopens');

      const items = [];
      const add = (text, extra) => items.push({ text, ...extra });
      upsertRecoveryNotice(wait, items, add, 'en', 'T1');
      upsertRecoveryNotice({ ...wait, state: finalState, next_retry_at_ms: null }, items, add, 'en', 'T1');
      upsertRecoveryNotice({ ...wait, state: staleState, attempt: 2, next_retry_at_ms: null }, items, add, 'en', 'T1');
      upsertRecoveryNotice({ ...wait, state: 'waiting', attempt: 3, next_retry_at_ms: deadline }, items, add, 'en', 'T1');
      assert.equal(items.length, 1);
      assert.equal(items[0].modelRecovery.state, finalState,
        `live upsert keeps ${finalState} finality against stale ${staleState}`);
    }
  }
});

test('P2-1 live upsert and analyzer agree: op-less terminal never closes op-bearing wait; hydrate round-trip', () => {
  const opWait = { operation_id: 'op-keep-open', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  const opLessInterrupted = { state: 'interrupted', attempt: 2, max_attempts: 5, next_retry_at_ms: null };
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'q');
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: opWait }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: opLessInterrupted }, { language: 'en' });
  assert.equal(visibleWaits(lane.items).filter(item => item.modelRecovery.operation_id === 'op-keep-open').length, 1,
    'live op-bearing card stays open against op-less terminal');
  assert.equal(lane.items.filter(item => item.modelRecovery).length, 1,
    'no separate interrupted bubble beside the open op-bearing wait');
  const analysis = analyzeRecoveryTimeline(lane.timeline);
  assert.equal(analysis.isReceiptClosed(opWait, null), false, 'analyzer keeps op-bearing wait open');
  hydrateNativeLane(lane, { messages: [userMsg('q')] }, lane.timeline.map(event => ({ ...event })), { language: 'en', busy: true });
  assert.equal(visibleWaits(lane.items).filter(item => item.modelRecovery.operation_id === 'op-keep-open').length, 1,
    'hydrate round-trip agrees with live upsert');
  assert.equal(lane.items.filter(item => item.modelRecovery).length, 1,
    'hydrate bubble count matches live suppression');
});

test('P2-2 restoreChildRecoveryNotices dedupes mixed-form one lineage across attempts', () => {
  const previous = [
    { text: 'wait-mid', recoveryTurnId: 'agent:c', modelRecovery: { agent_id: 'c', state: 'waiting', attempt: 1, max_attempts: 5 } },
  ];
  const current = [
    { text: 'wait-op', recoveryTurnId: 'agent:c', modelRecovery: { agent_id: 'c', operation_id: 'op-mixed', state: 'waiting', attempt: 2, max_attempts: 5 } },
  ];
  const restored = restoreChildRecoveryNotices(previous, current);
  assert.equal(restored.length, 1);
  assert.equal(restored[0].modelRecovery.operation_id, 'op-mixed');
});

test('P2-3 agent_id 0 classic listener keeps presentationOnly and skips turnUsageDirty', () => {
  const root = { PinvouModelRecovery: modelRecovery };
  const listeners = {};
  const seenOptions = [];
  const state = {
    settings: { language: 'en' },
    chatItems: [],
    messages: [],
    modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
    sessions: [{ id: 's1' }],
    activeSessionId: 's1',
    activeTurnTimelineId: 'ui_s1_100_0',
    turnTimeline: [{ turn_id: 'ui_s1_100_0', event: 'user_start', timestamp: Date.now() - 100 }],
    artifacts: [],
    turnUsageDirty: {},
    tokens: { input: 0, max: 0 },
  };
  const defaults = {
    state,
    listen: (event, handler) => { listeners[event] = handler; },
    notify: () => {},
    onSessionEvent: (_e, fn, options) => { seenOptions.push(options); fn(); },
    runSyncOnSession: (_sid, fn) => fn(),
    addChatItem: item => { state.chatItems.push(item); },
    addSystemItem: (text, meta) => { state.chatItems.push({ type: 'system', text, ...meta }); },
    bt: key => key,
    timeStr: () => '',
    invoke: () => Promise.resolve({}),
    turnUsageDirty: state.turnUsageDirty,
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
  const sandbox = {
    window: root, globalThis: root, PinvouModelRecovery: modelRecovery,
    setTimeout, clearTimeout, console,
  };
  vm.runInNewContext([
    readSrc('src/shared/bridge-shared-helpers.js'),
    readSrc('src/shared/bridge-messages.js'),
    readSrc('src/platform/tauri/bridge/chat-events.js'),
  ].join('\n'), sandbox, { filename: 'tauri-agent0-harness.js' });
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__['chat-events'];
  factory(context);
  const childReceipt = {
    agent_id: 0, operation_id: 'child-zero-op', state: 'waiting', attempt: 1, max_attempts: 5,
    next_retry_at_ms: deadline,
  };
  listeners['chat:transient_error']({
    event: 'chat:transient_error',
    payload: { session_id: 's1', error: 'Rate limit exceeded: child', model_recovery: childReceipt },
  });
  assert.equal(seenOptions.at(-1).presentationOnly, true, 'agent_id 0 is routed presentation-only');
  assert.equal(state.turnUsageDirty.s1, undefined, 'agent_id 0 child does not mark retry usage dirty');
  const foregroundReceipt = { ...childReceipt, agent_id: undefined, operation_id: 'fg-op' };
  listeners['chat:transient_error']({
    event: 'chat:transient_error',
    payload: { session_id: 's1', error: 'Rate limit exceeded: fg', model_recovery: foregroundReceipt },
  });
  assert.equal(seenOptions.at(-1).presentationOnly, false, 'foreground receipt keeps normal presentation');
  assert.equal(state.turnUsageDirty.s1, true, 'foreground retry marks turn usage dirty');
});

test('P2-3 web background agent_id 0 child event stays presentationOnly', async () => {
  const rt = bootWebBridge();
  let durableLoads = 0;
  rt.setHandler('web_access_load_session_chunk', ({ id }) => { durableLoads += 1; return savedChunk(id); });
  rt.setHandler('get_session_timeline', async () => []);
  assert.equal(await rt.sessions.switchToSession('parent'), true);
  const before = durableLoads;
  rt.emit('chat:transient_error', {
    session_id: 'bg-zero-child',
    error: 'Rate limit exceeded: child',
    model_recovery: { agent_id: 0, operation_id: 'zero-bg-op', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline },
  });
  assert.equal(rt.view().sessionBusy?.['bg-zero-child'] ?? false, false,
    'agent_id 0 child is presentation-only: background buffer is not busy/remoteTurnActive');
  assert.equal(await rt.sessions.switchToSession('bg-zero-child'), true);
  assert.equal(durableLoads, before + 1,
    'agent_id 0 child is presentation-only and must not mark the background buffer as a remote turn');
});

test('P2-5 untagged closed fallback tie fails closed', () => {
  const a = { state: 'stopped', attempt: 1, max_attempts: 5, next_retry_at_ms: null };
  const b = { ...a };
  const analysis = analyzeRecoveryTimeline([
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1, model_recovery: a },
    { turn_id: 'T2', event: 'model_recovery', timestamp: 2, model_recovery: b },
  ]);
  const query = { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  assert.equal(analysis.matchEntry(query), null, 'two closed candidates tie -> no arbitrary match');
  assert.equal(analysis.isReceiptClosed(query), true, 'all-closed tie fails closed');
});

test('P2-6 deepseek terminal enrichment handles trailing/op-less receipt and dedupes legacy card', () => {
  const events = [
    { turn_id: 'T1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: 2000, status: 'Interrupted', error: 'Rate limit exceeded: fixture' },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 3000, model_recovery: {
      state: 'interrupted', attempt: 2, max_attempts: 5, next_retry_at_ms: null,
    } },
  ];
  const paired = pairDeepSeekTimeline(events, { language: 'en' });
  assert.equal(paired[0].userError.kind, 'rate_limit', 'trailing receipt enriches terminal');
  assert.ok(paired[0].userError.message.includes('2/5'), paired[0].userError.message);
  const projected = projectDeepSeekConversation({
    chatItems: [
      { id: 1, type: 'user', text: 'q' },
      { id: 2, type: 'system', text: 'legacy interrupted', turnErrorNotice: true,
        modelRecovery: { state: 'interrupted', attempt: 2, max_attempts: 5, next_retry_at_ms: null } },
    ],
    busy: false,
    tokens: null,
    sessionId: 'ds-opless',
    timelineEvents: events,
    language: 'en',
  });
  assert.equal(projected.turns[0].userError?.kind, 'rate_limit');
  assert.equal(projected.turns[0].presentation.filter(item => item.type === 'system_notice'
    && item.legacyItem?.modelRecovery).length, 0, 'op-less legacy interrupted card hidden beside typed error');

  // agent_id 0 child interrupted notice is NOT hidden even when its operation id matches.
  const childProjected = projectDeepSeekConversation({
    chatItems: [
      { id: 1, type: 'user', text: 'q' },
      { id: 2, type: 'system', text: 'child 0 interrupted', turnErrorNotice: true,
        modelRecovery: { agent_id: 0, operation_id: 'shared-op-0', state: 'interrupted', attempt: 2, max_attempts: 5, next_retry_at_ms: null } },
    ],
    busy: false,
    tokens: null,
    sessionId: 'ds-child0',
    timelineEvents: [
      { turn_id: 'T1', event: 'user_start', timestamp: 1000 },
      { turn_id: 'T1', event: 'assistant_done', timestamp: 2000, status: 'Interrupted', error: 'Rate limit exceeded: fixture' },
      { turn_id: 'T1', event: 'model_recovery', timestamp: 3000, model_recovery: {
        operation_id: 'shared-op-0', state: 'interrupted', attempt: 1, max_attempts: 5, next_retry_at_ms: null,
      } },
    ],
    language: 'en',
  });
  assert.equal(childProjected.turns[0].userError?.recoveryOperationId, 'shared-op-0');
  assert.equal(childProjected.turns[0].presentation.filter(item => item.type === 'system_notice'
    && item.legacyItem?.modelRecovery?.agent_id === 0).length, 1, 'agent_id 0 child card stays visible');
});

test('P2-7 optimistic rollback across hydration never removes fetched start or restores stale busy', () => {
  const t0 = Date.now();
  const lane = createNativeLane();
  hydrateNativeLane(lane, { messages: [userMsg('old')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: t0 - 5000 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: t0 - 4000, status: 'Completed' },
  ], { language: 'en', busy: false });
  const wait = { operation_id: 'op-undo-hydro', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  hydrateNativeLane(lane, { messages: [userMsg('old')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: t0 - 5000 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: t0 - 4000, status: 'Completed' },
    { turn_id: 'T2', event: 'user_start', timestamp: t0 - 1000 },
    { turn_id: 'T2', event: 'model_recovery', timestamp: t0 - 900, model_recovery: wait },
  ], { language: 'en', busy: true });
  const id = appendLocalUserMessage(lane, 'optimistic two');
  const localStart = lane.timeline.find(event => event.event === 'user_start' && String(event.turn_id).startsWith('ui_native'));
  assert.ok(localStart);
  // Hydration lands while the optimistic chat invoke is still in flight: backend
  // snapshot has an open turn T3 and authoritative busy=true.
  hydrateNativeLane(lane, { messages: [userMsg('old')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: t0 - 5000 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: t0 - 4000, status: 'Completed' },
    { turn_id: 'T2', event: 'user_start', timestamp: t0 - 1000 },
    { turn_id: 'T3', event: 'user_start', timestamp: localStart.timestamp + 5 },
  ], { language: 'en', busy: true });
  removeLocalUserMessage(lane, id);
  const starts = lane.timeline.filter(event => event.event === 'user_start').map(event => event.turn_id);
  assert.ok(starts.includes('T3'), 'rollback never removes a fetched user_start');
  assert.equal(lane.items.filter(item => item.type === 'user' && item.text === 'optimistic two').length, 0);
  assert.equal(lane.busy, true, 'rollback keeps hydrated busy state instead of stale pre-send false');
  assert.ok(lane.thinking && lane.thinking.active);
});

test('P2-8 stale regressive waiting receipt creates no phantom notice bubble', () => {
  const lane = createNativeLane();
  const wait = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline };
  hydrateNativeLane(lane, { messages: [userMsg('q')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1001, model_recovery: wait },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1002, model_recovery: { ...wait, state: 'interrupted', next_retry_at_ms: null } },
  ], { language: 'en', busy: true });
  assert.equal(lane.items.filter(item => item.modelRecovery).length, 0, 'precondition: interrupted has no live card');
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: wait }, { language: 'en' });
  assert.equal(lane.items.filter(item => item.modelRecovery).length, 0,
    'stale regressive waiting does not create a phantom card when timeline already interrupted');
});

test('P2-4 model_recovery_terminal rejects regressive attempt and keeps closedAgents closed', () => {
  const waiting3 = { agent_id: 'c-term', operation_id: 'op-term', state: 'waiting', attempt: 3, max_attempts: 5, next_retry_at_ms: deadline };
  const regressive = analyzeRecoveryTimeline([
    { turn_id: 'agent:c-term', event: 'model_recovery', timestamp: 1, model_recovery: waiting3 },
    { turn_id: 'agent:c-term', event: 'model_recovery_terminal', timestamp: 2, agent_id: 'c-term' },
    { turn_id: 'agent:c-term', event: 'model_recovery', timestamp: 3, model_recovery: { ...waiting3, attempt: 1 } },
  ]);
  assert.equal(regressive.isReceiptClosed(waiting3, null), true, 'agent terminal rejects stale lower-attempt reopen');

  // A rejected stale waiting after recovered + terminal must not clear closedAgents.
  const stale = analyzeRecoveryTimeline([
    { turn_id: 'agent:c2', event: 'model_recovery', timestamp: 1, model_recovery: { agent_id: 'c2', operation_id: 'op-c2', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline } },
    { turn_id: 'agent:c2', event: 'model_recovery', timestamp: 2, model_recovery: { agent_id: 'c2', operation_id: 'op-c2', state: 'recovered', attempt: 2, max_attempts: 5, next_retry_at_ms: null } },
    { turn_id: 'agent:c2', event: 'model_recovery_terminal', timestamp: 3, agent_id: 'c2' },
    { turn_id: 'agent:c2', event: 'model_recovery', timestamp: 4, model_recovery: { agent_id: 'c2', operation_id: 'op-c2', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline } },
  ]);
  const unmatchedOpLess = { agent_id: 'c2', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline };
  assert.equal(stale.isReceiptClosed(unmatchedOpLess, 'unrelated-group'), true,
    'rejected stale wait leaves closedAgents tombstone intact');
});


// ── Verification-lane fix-wave regressions (2026-12-25) ─────────────────────

async function pendingHydrationLane({ saved, timeline, sessionId = 'V1', lane: existingLane }) {
  const lane = existingLane || createNativeLane();
  const pendingReached = deferred();
  const pendingReply = deferred();
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: saved || [] });
    if (cmd === 'get_session_timeline') return Promise.resolve(timeline || []);
    if (cmd === 'get_pending_user_inputs') {
      pendingReached.resolve();
      return pendingReply.promise;
    }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId, language: 'en', invoke });
  await pendingReached.promise;
  return { lane, run, resolvePending: pendingReply.resolve };
}

test('V-P1-1 completed live assistant/tool/question/plan during pending await survive hydration', async () => {
  {
    const h = await pendingHydrationLane({});
    applyNativeChatEvent(h.lane, 'chat:user_message', { session_id: 'V1', content: 'hello' }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:delta', { session_id: 'V1', text: 'THE ANSWER' }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
    h.resolvePending({ busy: false, pending: [] });
    const result = await h.run;
    assert.equal(result.lane.busy, false);
    assert.equal(result.lane.items.filter(item => item.type === 'user' && item.text === 'hello').length, 1);
    const assistants = result.lane.items.filter(item => item.type === 'assistant');
    assert.equal(assistants.length, 1, 'completed assistant during await is preserved');
    assert.equal(assistants[0].text, 'THE ANSWER');
    assert.equal(assistants[0].streaming, false);
  }
  {
    const h = await pendingHydrationLane({});
    applyNativeChatEvent(h.lane, 'chat:user_message', { session_id: 'V1', content: 'run tool' }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:tool_start', { session_id: 'V1', id: 'tool-v', name: 'shell', args: { cmd: 'ls' } }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:tool_end', { session_id: 'V1', id: 'tool-v', name: 'shell', output: 'ok', success: true }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
    h.resolvePending({ busy: false, pending: [] });
    const result = await h.run;
    const tools = result.lane.items.filter(item => item.type === 'tool' && item.toolId === 'tool-v');
    assert.equal(tools.length, 1, 'completed tool card during await is preserved');
    assert.equal(tools[0].state, 'done');
    assert.equal(tools[0].success, true);
    assert.equal(tools[0].output, 'ok');
  }
  {
    const h = await pendingHydrationLane({});
    applyNativeChatEvent(h.lane, 'chat:user_message', { session_id: 'V1', content: 'ask' }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:user_input_required', {
      session_id: 'V1', id: 'req-v', questions: [{ id: 'q', question: 'Pick?' }],
    }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:tool_end', {
      session_id: 'V1', id: 'req-v', name: 'request_user_input', success: true,
    }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
    h.resolvePending({ busy: false, pending: [] });
    const result = await h.run;
    const cards = result.lane.items.filter(item => item.type === 'user_input' && item.toolCallId === 'req-v');
    assert.equal(cards.length, 1, 'resolved question card during await is preserved');
    assert.equal(cards[0].resolved, true);
    assert.equal(cards[0].cardState, 'submitted');
  }
  {
    const h = await pendingHydrationLane({});
    applyNativeChatEvent(h.lane, 'chat:user_message', { session_id: 'V1', content: 'plan' }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:plan_ready', {
      session_id: 'V1', plan_id: 'plan-v', plan_snapshot: { items: [{ step: 'a', status: 'pending' }] },
    }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
    h.resolvePending({ busy: false, pending: [] });
    const result = await h.run;
    const cards = result.lane.items.filter(item => item.type === 'plan_card' && item.planId === 'plan-v');
    assert.equal(cards.length, 1, 'plan card created during await is preserved');
    assert.equal(cards[0].cardState, 'active');
  }
});

test('V-P1-2 repeated user text during load never lets local start steal fetched turn index', async () => {
  const t0 = Date.now() - 60_000;
  const h = await pendingHydrationLane({
    saved: [userMsg('continue')],
    timeline: [
      { turn_id: 'T1', event: 'user_start', timestamp: t0 },
      { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Interrupted', error: 'Rate limit exceeded: old' },
    ],
  });
  appendLocalUserMessage(h.lane, 'continue');
  applyNativeChatEvent(h.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
  h.resolvePending({ busy: false, pending: [] });
  const result = await h.run;
  const starts = result.lane.timeline.filter(event => event.event === 'user_start');
  const localStart = starts.find(event => String(event.turn_id).startsWith('ui_native_'));
  assert.ok(localStart);
  assert.equal(localStart.ui_turn_index, 1, 'local start takes the new trailing slot, never the fetched start slot');
  const turns = projectNativeLane(result.lane, 'V1', { language: 'en' }).turns;
  assert.equal(turns.length, 2);
  assert.equal(turns[0].status, 'Interrupted', 'fetched turn keeps its terminal status');
  assert.ok(String(turns[0].error || '').includes('Rate limit exceeded: old'));
  assert.equal(turns[1].userText, 'continue', 'repeated optimistic prompt stays a separate trailing turn');
});

test('P2-1 send_error ghost row never disables the repeated-prompt gate', async () => {
  const t0 = Date.now() - 60_000;
  // One send_error ghost turn (backend persists its user_start for the rejected
  // send) used to deflate fetchedUserStartsAligned, silently switching the gate
  // OFF so the repeat merged into the old Interrupted turn (1 user / 1 turn).
  const ghostHarness = await pendingHydrationLane({
    saved: [userMsg('continue')],
    timeline: [
      { turn_id: 'T1', event: 'user_start', timestamp: t0 },
      { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Interrupted', error: 'Rate limit exceeded: old' },
      { turn_id: 'T_ghost', event: 'user_start', timestamp: t0 + 2000 },
      { turn_id: 'T_ghost', event: 'assistant_done', timestamp: t0 + 2001, status: 'send_error' },
    ],
  });
  appendLocalUserMessage(ghostHarness.lane, 'continue');
  applyNativeChatEvent(ghostHarness.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
  ghostHarness.resolvePending({ busy: false, pending: [] });
  const ghostResult = await ghostHarness.run;
  {
    const users = ghostResult.lane.items.filter(item => item.type === 'user');
    assert.equal(users.length, 2, 'ghost row must not disable the gate: repeat stays its own user item');
    const turns = projectNativeLane(ghostResult.lane, 'V1', { language: 'en' }).turns;
    assert.equal(turns.length, 2, '2 turns: the old Interrupted turn and the trailing repeat');
    assert.equal(turns[0].status, 'Interrupted', 'old turn keeps its terminal status');
    assert.ok(String(turns[0].error || '').includes('Rate limit exceeded: old'));
    assert.equal(turns[1].userText, 'continue', 'repeat is its own trailing turn');
    assert.equal(turns[1].status, 'Completed', 'repeat terminal recorded on its own local start');
  }
  // No-ghost control: the same shape without the ghost row is unchanged.
  const noGhostHarness = await pendingHydrationLane({
    saved: [userMsg('continue')],
    timeline: [
      { turn_id: 'T1', event: 'user_start', timestamp: t0 },
      { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Interrupted', error: 'Rate limit exceeded: old' },
    ],
  });
  appendLocalUserMessage(noGhostHarness.lane, 'continue');
  applyNativeChatEvent(noGhostHarness.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
  noGhostHarness.resolvePending({ busy: false, pending: [] });
  const noGhostResult = await noGhostHarness.run;
  {
    const turns = projectNativeLane(noGhostResult.lane, 'V1', { language: 'en' }).turns;
    assert.equal(turns.length, 2, 'control: no-ghost shape keeps the repeat trailing');
    assert.equal(turns[0].status, 'Interrupted');
    assert.equal(turns[1].userText, 'continue');
    assert.equal(turns[1].status, 'Completed');
  }
});

test('P2-2 unanchored server-ahead skew keeps the repeat trailing and records its terminal', async () => {
  // probeB1/B2 shape: old turn done 11s before the repeat in client time,
  // server clock +60s ahead, no exact/op anchor. The uncalibrated gate compared
  // server-stamped terminals against client echo timestamps and absorbed the
  // repeat into the old turn; the skewed pairing guard then consumed the
  // in-flight local start so chat:done recorded NO assistant_done at all.
  const now = Date.now();
  const skew = 60_000;
  const harness = await pendingHydrationLane({
    saved: [userMsg('continue')],
    timeline: [
      { turn_id: 'T1', event: 'user_start', timestamp: now - 16_000 + skew },
      { turn_id: 'T1', event: 'assistant_done', timestamp: now - 11_000 + skew, status: 'Interrupted', error: 'Rate limit exceeded: old' },
    ],
  });
  appendLocalUserMessage(harness.lane, 'continue');
  harness.resolvePending({ busy: true, pending: [] });
  const result = await harness.run;
  const userTexts = result.lane.items.filter(item => item.type === 'user').map(item => item.text);
  assert.equal(userTexts.length, 2, 'skew: repeat stays its own trailing user, never merged into the old turn');
  const startIds = result.lane.timeline.filter(event => event.event === 'user_start').map(event => String(event.turn_id));
  assert.ok(startIds.some(id => id.startsWith('ui_native_')),
    'skew: in-flight local start must not be consumed as a pairing duplicate of the done-bearing old turn');
  applyNativeChatEvent(result.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
  const dones = result.lane.timeline.filter(event => event.event === 'assistant_done');
  assert.equal(dones.filter(event => event.turn_id !== 'T1').length, 1,
    'skew: the new turn terminal IS recorded on the surviving local start (silent swallow gone)');
  assert.equal(dones.some(event => event.turn_id === 'T1' && event.status === 'Interrupted'), true,
    'old turn keeps its Interrupted terminal record');
  assert.equal(dones.some(event => String(event.turn_id).startsWith('ui_native_') && event.status === 'Completed'), true,
    'new turn carries its own Completed terminal');
  // Note: projection-level turn ordering stays stamp-order sensitive under
  // unanchored skew (the ui_turn_index positional recompute is a separate
  // cross-clock pass, unchanged here); these pins cover the gate/pairing/
  // terminal-recording fixes themselves.
});

test('P2-2 anchored skew calibrates gate and pairing via a nonzero offset', () => {
  // An exact turn_id match elsewhere in the timeline anchors the offset
  // (+60s): the calibrated gate comparison and calibrated pairing done-guard
  // both refuse to absorb the repeat, proving the calibration path (not just
  // the unanchored refusal) keeps the trailing turn.
  const now = Date.now();
  const skew = 60_000;
  const lane = createNativeLane();
  lane.items.push({ id: 1, type: 'user', text: 'anchor prompt', localEchoTs: now - 60_000 });
  lane.timeline.push(
    { turn_id: 'turn_anchor', event: 'user_start', timestamp: now - 60_000 },
    { turn_id: 'turn_anchor', event: 'assistant_done', timestamp: now - 59_000, status: 'Completed' },
  );
  appendLocalUserMessage(lane, 'continue'); // in-flight repeat echo at ~now (client clock)
  hydrateNativeLane(lane, { messages: [userMsg('anchor prompt'), userMsg('continue')] }, [
    { turn_id: 'turn_anchor', event: 'user_start', timestamp: now - 60_000 + skew },
    { turn_id: 'turn_anchor', event: 'assistant_done', timestamp: now - 59_000 + skew, status: 'Completed' },
    { turn_id: 'T_old', event: 'user_start', timestamp: now - 16_000 + skew },
    { turn_id: 'T_old', event: 'assistant_done', timestamp: now - 11_000 + skew, status: 'Interrupted', error: 'old' },
  ], { language: 'en', busy: true });
  // 2 hydrated users (anchor + continue from the saved transcript) + the
  // trailing repeat; the anchor itself absorbs into its exact-mapped row.
  const userTexts = lane.items.filter(item => item.type === 'user').map(item => item.text);
  assert.equal(userTexts.length, 3, 'anchored calibration keeps the repeat as its own trailing user');
  const startIds = lane.timeline.filter(event => event.event === 'user_start').map(event => String(event.turn_id));
  assert.ok(startIds.includes('turn_anchor') && startIds.includes('T_old'), 'anchor maps exactly; old turn keeps its own row');
  assert.ok(startIds.some(id => id.startsWith('ui_native_')), 'calibrated pairing refuses to consume the in-flight local start');
  applyNativeChatEvent(lane, 'chat:done', { session_id: 'anch', status: 'Completed' }, { language: 'en' });
  const dones = lane.timeline.filter(event => event.event === 'assistant_done');
  assert.equal(dones.filter(event => String(event.turn_id).startsWith('ui_native_')).length, 1,
    'anchored skew: the repeat terminal is recorded on the surviving local start');
  assert.equal(dones.some(event => event.turn_id === 'T_old' && event.status === 'Interrupted'), true,
    'old turn keeps its Interrupted terminal');
});

test('P3 multi-anchor clock calibration takes the median offset, not the first', () => {
  // Three exact-id anchor pairs with disagreeing deltas (noisy anchors, one
  // outlier per side): the calibration must land on the MIDDLE delta
  // (+60s). Taking the first-recorded delta (+20s) would mis-calibrate the
  // gate by 40s and fold a genuinely older completed turn into the echo.
  const now = Date.now();
  const lane = createNativeLane();
  lane.items.push(
    { id: 1, type: 'user', text: 'anchor A' },
    { id: 2, type: 'user', text: 'anchor B' },
    { id: 3, type: 'user', text: 'anchor C' },
  );
  // Prior anchor starts in an order whose FIRST delta is the +20s outlier.
  lane.timeline.push(
    { turn_id: 'turn_a', event: 'user_start', timestamp: now - 120_000 },
    { turn_id: 'turn_b', event: 'user_start', timestamp: now - 110_000 },
    { turn_id: 'turn_c', event: 'user_start', timestamp: now - 100_000 },
  );
  appendLocalUserMessage(lane, 'continue'); // in-flight repeat echo at ~now (client clock)
  hydrateNativeLane(lane, { messages: [userMsg('anchor A'), userMsg('anchor B'), userMsg('anchor C'), userMsg('continue'), asstMsg('older reply')] }, [
    // Fetched stamps carry the true +60s skew; the anchors disagree around it.
    { turn_id: 'turn_a', event: 'user_start', timestamp: now - 100_000 }, // delta +20s (outlier)
    { turn_id: 'turn_b', event: 'user_start', timestamp: now - 50_000 },  // delta +60s (median)
    { turn_id: 'turn_c', event: 'user_start', timestamp: now },           // delta +100s (outlier)
    // The older saved 'continue' turn completed at client-domain now-20s
    // (server stamp now+40s). Calibrated at the median +60s the gate sees
    // now-20s < now-1s and refuses; mis-calibrated at +20s it sees now+20s
    // and would absorb.
    { turn_id: 'T_old', event: 'user_start', timestamp: now - 19_000 },
    { turn_id: 'T_old', event: 'assistant_done', timestamp: now + 40_000, status: 'Completed' },
  ], { language: 'en', busy: true });
  assert.deepEqual(lane.items.filter(item => item.type === 'user').map(item => item.text),
    ['anchor A', 'anchor B', 'anchor C', 'continue', 'continue'],
    'median-calibrated gate keeps the in-flight repeat trailing behind the older completed turn');
});

test('P2-2 control: running fetched turn (no done) still absorbs the optimistic echo', () => {
  // terminalTs == null keeps current merge behavior: the hydrated row IS the
  // echo's own in-flight turn, so the optimistic bubble folds into it.
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'go');
  const t0 = Date.now() - 2_000;
  hydrateNativeLane(lane, { messages: [userMsg('go')] }, [
    { turn_id: 'T_run', event: 'user_start', timestamp: t0 },
  ], { language: 'en', busy: true });
  const users = lane.items.filter(item => item.type === 'user');
  assert.equal(users.length, 1, 'terminal-free fetched turn still absorbs the optimistic echo (unchanged)');
  assert.equal(lane.timeline.filter(event => event.event === 'user_start').length, 1, 'one turn record, no duplicates');
});

test('V-P1-3 namespace fallback prefers open compatible lineage and fails open on ambiguous open', () => {
  const oldWait = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline };
  const timeline = [
    { turn_id: 'turn_old', event: 'user_start', timestamp: 1 },
    { turn_id: 'turn_old', event: 'model_recovery', timestamp: 2, model_recovery: oldWait },
    { turn_id: 'turn_old', event: 'model_recovery', timestamp: 3,
      model_recovery: { ...oldWait, state: 'stopped', next_retry_at_ms: null } },
    { turn_id: 'turn_new', event: 'user_start', timestamp: 4 },
    { turn_id: 'turn_new', event: 'model_recovery', timestamp: 5,
      model_recovery: { ...oldWait, attempt: 3 } },
  ];
  const cached = { type: 'system', turnErrorNotice: true, modelRecovery: oldWait, recoveryTurnId: 'ui_local_9' };
  assert.equal(filterUnclosedRecoveryItems([cached], timeline).length, 1,
    'open compatible lineage keeps active wait despite older closed attempt match');
  assert.equal(filterUnclosedRecoveryItems([cached], timeline.slice(0, 3)).length, 0,
    'closed-only timeline still drops the cached wait');

  const ambiguousOpen = [
    ...timeline,
    { turn_id: 'turn_new_2', event: 'user_start', timestamp: 6 },
    { turn_id: 'turn_new_2', event: 'model_recovery', timestamp: 7,
      model_recovery: { ...oldWait, attempt: 4 } },
  ];
  assert.equal(filterUnclosedRecoveryItems([cached], ambiguousOpen).length, 1,
    'ambiguous open candidates fail open instead of hiding an active wait');
});

test('V-P1-4 authoritative reload stays pending across stale load and is consumed on switch back', async () => {
  const t0 = Date.now() - 60_000;
  const lane = createNativeLane();
  hydrateNativeLane(lane, {
    messages: [userMsg('one'), asstMsg('a1'), userMsg('two'), asstMsg('a2'), userMsg('three')],
  }, [
    { turn_id: 'T1', event: 'user_start', timestamp: t0 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Interrupted', error: 'Rate limit exceeded: turn1' },
    { turn_id: 'T2', event: 'user_start', timestamp: t0 + 2000 },
    { turn_id: 'T2', event: 'assistant_done', timestamp: t0 + 3000, status: 'Failed', error: 'boom' },
    { turn_id: 'T3', event: 'user_start', timestamp: t0 + 4000 },
  ], { language: 'en', busy: true });
  markNativeLaneAuthoritativeReload(lane);
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('one'), asstMsg('a1')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([
      { turn_id: 'T1', event: 'user_start', timestamp: t0 },
      { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Interrupted', error: 'Rate limit exceeded: turn1' },
    ]);
    if (cmd === 'get_pending_user_inputs') return Promise.resolve({ busy: false, pending: [] });
    return Promise.resolve([]);
  };
  // Stale authoritative in-flight load (user switched away while loading).
  const staleResult = await loadNativeSessionLaneSnapshot({
    lane, sessionId: 'auth', language: 'en', invoke, isStale: () => true, authoritative: true,
  });
  assert.equal(staleResult.stale, true);
  assert.equal(lane.needsAuthoritativeReload, true, 'stale authoritative load stays pending');
  // Switching back issues a normal (non-authoritative) loadSession call.
  const reloaded = await loadNativeSessionLaneSnapshot({ lane, sessionId: 'auth', language: 'en', invoke });
  assert.equal(reloaded.authoritative, true, 'next load consumes pending authority flag');
  assert.equal(lane.needsAuthoritativeReload, false);
  const turns = projectNativeLane(lane, 'auth', { language: 'en' }).turns;
  assert.equal(turns.length, 1, 'truncated turns dropped on switch-back');
  assert.ok(String(turns[0].error || '').includes('Rate limit exceeded: turn1'));
});

test('V-P1-4 CodexAcpView marks authority before rewind/undo backend mutation and guarded reload', () => {
  const source = readSrc('src/features/codex/CodexAcpView.jsx');
  const rewindCall = source.indexOf("invoke('rewind_to_turn'");
  const rewindMark = source.lastIndexOf('markNativeLaneAuthoritativeReload', rewindCall);
  assert.ok(rewindCall > 0 && rewindMark > 0 && rewindMark < rewindCall,
    'rewind marks lane authoritative before invoking rewind_to_turn');
  const undoCall = source.indexOf("invoke('undo_last_rewind'");
  const undoMark = source.lastIndexOf('markNativeLaneAuthoritativeReload', undoCall);
  assert.ok(undoCall > 0 && undoMark > 0 && undoMark < undoCall,
    'undo marks lane authoritative before invoking undo_last_rewind');
  // Anchor presence first: the slice below is bounded by two source markers.
  // If either marker is reworded, indexOf silently returns -1 and the slice
  // degrades to a near-whole-file scan that could match almost anywhere.
  assert.ok(source.includes('function guardedReload'),
    'anchor "function guardedReload" must exist in CodexAcpView.jsx');
  assert.ok(source.includes('// 打开回退确认弹窗'),
    'anchor comment "// 打开回退确认弹窗" must exist in CodexAcpView.jsx');
  const guarded = source.slice(source.indexOf('function guardedReload'), source.indexOf('// 打开回退确认弹窗'));
  assert.match(guarded, /markNativeLaneAuthoritativeReload/,
    'guardedReload persists authority even when the immediate reload is skipped');
});

test('P3-4 authoritative reload with a failing timeline fetch preserves the lane', async () => {
  // F1 P3-4: the `.catch(() => [])` swallow made a failed fetch
  // indistinguishable from a genuinely empty timeline, so an authoritative
  // reload wiped lane.timeline and every timeline-derived notice on NO new
  // evidence. The failure sentinel now skips the reconstruction: prior
  // content stays, needsAuthoritativeReload stays armed for a later retry,
  // and the retry consumes the flag and rebuilds as before.
  const lane = createNativeLane();
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'auth', content: 'one' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: { operation_id: 'op-p34', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline } }, { language: 'en' });
  const timelineBefore = lane.timeline.length;
  const usersBefore = lane.items.filter(item => item.type === 'user').length;
  assert.ok(lane.items.some(item => item.modelRecovery), 'pre: recovery notice rendered');
  markNativeLaneAuthoritativeReload(lane);
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('one'), asstMsg('a1')] });
    if (cmd === 'get_session_timeline') return Promise.reject(new Error('timeline backend down'));
    if (cmd === 'get_pending_user_inputs') return Promise.resolve({ busy: false, pending: [] });
    return Promise.resolve([]);
  };
  const result = await loadNativeSessionLaneSnapshot({ lane, sessionId: 'auth', language: 'en', invoke, authoritative: true });
  assert.equal(result.stale, false);
  assert.equal(lane.needsAuthoritativeReload, true, 'authority stays armed for a later retry');
  assert.equal(lane.timeline.length, timelineBefore, 'the failed authoritative reload does not wipe lane.timeline');
  assert.equal(lane.items.filter(item => item.type === 'user').length, usersBefore, 'prior items stay untouched');
  assert.ok(lane.items.some(item => item.modelRecovery), 'the recovery notice survives the failed authoritative reload');

  // A later successful authoritative load consumes the armed flag and rebuilds.
  const invoke2 = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('one'), asstMsg('a1')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([
      { turn_id: 'T1', event: 'user_start', timestamp: Date.now() - 60_000 },
      { turn_id: 'T1', event: 'assistant_done', timestamp: Date.now() - 59_000, status: 'Interrupted', error: 'Rate limit exceeded: turn1' },
    ]);
    if (cmd === 'get_pending_user_inputs') return Promise.resolve({ busy: false, pending: [] });
    return Promise.resolve([]);
  };
  const retry = await loadNativeSessionLaneSnapshot({ lane, sessionId: 'auth', language: 'en', invoke: invoke2 });
  assert.equal(retry.authoritative, true, 'the retry consumes the armed authority');
  assert.equal(lane.needsAuthoritativeReload, false);
  const turns = projectNativeLane(lane, 'auth', { language: 'en' }).turns;
  assert.equal(turns.length, 1, 'the successful authoritative reconstruction truncates as before');
});

test('V-P2 fenceChanged live new turn re-fetches fresh pending and drops stale pre-fence request', async () => {
  const lane = createNativeLane();
  const pendingReached = deferred();
  const pendingReply = deferred();
  let pendingCalls = 0;
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('q1')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([
      { turn_id: 'T1', event: 'user_start', timestamp: Date.now() - 10_000 },
      { turn_id: 'T1', event: 'assistant_done', timestamp: Date.now() - 9_000, status: 'Completed' },
    ]);
    if (cmd === 'get_pending_user_inputs') {
      pendingCalls += 1;
      if (pendingCalls === 1) {
        pendingReached.resolve();
        return pendingReply.promise;
      }
      return Promise.resolve({ busy: true, pending: [{ id: 'req-fresh', questions: [{ id: 'n', question: 'New?' }] }] });
    }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'freshp', language: 'en', invoke });
  await pendingReached.promise;
  applyNativeChatEvent(lane, 'chat:done', { session_id: 'freshp', status: 'Completed' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'freshp', content: 'q2' }, { language: 'en' });
  pendingReply.resolve({ busy: true, pending: [{ id: 'req-stale', questions: [{ id: 'o', question: 'Old?' }] }] });
  const result = await run;
  assert.ok(pendingCalls >= 2, 'pending registry re-fetched after fence for live new turn');
  assert.equal(result.fenceChanged, true);
  assert.equal(result.lane.busy, true);
  assert.equal(result.lane.items.filter(item => item.type === 'user_input' && item.toolCallId === 'req-stale').length, 0,
    'stale pre-fence pending request is not replayed');
  assert.equal(result.lane.items.filter(item => item.type === 'user_input' && item.toolCallId === 'req-fresh').length, 1,
    'fresh post-fence pending request is replayed');
});

test('V-P2 live tool/delta/optimistic events during await keep liveness despite stale busy=false', async () => {
  {
    const h = await pendingHydrationLane({});
    applyNativeChatEvent(h.lane, 'chat:tool_start', { session_id: 'V1', id: 't-live', name: 'shell', args: {} }, { language: 'en' });
    h.resolvePending({ busy: false, pending: [] });
    const result = await h.run;
    assert.equal(result.lane.busy, true, 'tool_start during await keeps lane busy');
    assert.ok(result.lane.thinking && result.lane.thinking.active);
    assert.equal(result.lane.items.filter(item => item.type === 'tool' && item.toolId === 't-live').length, 1);
  }
  {
    const h = await pendingHydrationLane({});
    applyNativeChatEvent(h.lane, 'chat:delta', { session_id: 'V1', text: 'partial live' }, { language: 'en' });
    h.resolvePending({ busy: false, pending: [] });
    const result = await h.run;
    assert.equal(result.lane.busy, true, 'delta during await keeps lane busy');
    assert.equal(result.lane.streamText, 'partial live');
    assert.equal(result.lane.items.filter(item => item.type === 'assistant' && item.streaming).length, 1);
  }
  {
    const h = await pendingHydrationLane({});
    appendLocalUserMessage(h.lane, 'optimistic live');
    h.resolvePending({ busy: false, pending: [] });
    const result = await h.run;
    assert.equal(result.lane.busy, true, 'optimistic append during await keeps lane busy');
    assert.equal(result.lane.items.filter(item => item.type === 'user' && item.text === 'optimistic live').length, 1);
    assert.equal(result.lane.timeline.filter(event => event.event === 'user_start').length, 1);
  }
});

test('V-P2 stream supersede check is scoped to same turn and attachments dedupe on hydration', async () => {
  {
    const h = await pendingHydrationLane({
      saved: [userMsg('old prompt'), asstMsg('Hello world from old turn')],
      timeline: [],
    });
    applyNativeChatEvent(h.lane, 'chat:user_message', { session_id: 'V1', content: 'new prompt' }, { language: 'en' });
    applyNativeChatEvent(h.lane, 'chat:delta', { session_id: 'V1', text: 'Hello' }, { language: 'en' });
    h.resolvePending({ busy: true, pending: [] });
    const result = await h.run;
    const streaming = result.lane.items.filter(item => item.type === 'assistant' && item.streaming);
    assert.equal(streaming.length, 1, 'new turn stream sharing an old assistant prefix is not suppressed');
    assert.equal(streaming[0].text, 'Hello');
    assert.equal(result.lane.streamText, 'Hello');
  }
  {
    // Locally terminated echo: normalization pins stay on the pure dedupe
    // absorb path (round-5 P2-3: an in-flight zero-evidence echo refuses on
    // the misaligned arm).
    const lane = createNativeLane();
    const echoTs = Date.now();
    lane.items.push({ id: 1, type: 'user', text: 'see a.png\n📎 file.png', localEchoTs: echoTs });
    lane.timeline.push({ turn_id: 'ui_native_vp2', event: 'assistant_done', timestamp: echoTs + 500, status: 'Completed' });
    hydrateNativeLane(lane, { messages: [userMsg('see a.png')] }, [], { language: 'en', busy: true });
    const users = lane.items.filter(item => item.type === 'user');
    assert.equal(users.length, 1, 'decorated optimistic attachment bubble does not duplicate saved plain text');
    assert.equal(users[0].text, 'see a.png');
    assert.ok(users[0].localEchoTs, 'matched saved user keeps the local echo marker');
  }
});

test('V-P2 crossFormRecoveryItemMatch requires monotonic attempt and scoped lineage', () => {
  const noOuterPrev = { text: 'prev', modelRecovery: { agent_id: 'c', state: 'waiting', attempt: 1, max_attempts: 5 } };
  const noOuterCurr = { text: 'curr', modelRecovery: { agent_id: 'c', operation_id: 'op-x', state: 'waiting', attempt: 2, max_attempts: 5 } };
  assert.equal(restoreChildRecoveryNotices([noOuterPrev], [noOuterCurr]).length, 2,
    'child lineages without outer turn are not conflated');
  const innerPrev = { text: 'prev', modelRecovery: { agent_id: 'c', turn_id: 'inner-1', state: 'waiting', attempt: 1, max_attempts: 5 } };
  const innerCurr = { text: 'curr', modelRecovery: { agent_id: 'c', turn_id: 'inner-1', operation_id: 'op-x', state: 'waiting', attempt: 2, max_attempts: 5 } };
  assert.equal(restoreChildRecoveryNotices([innerPrev], [innerCurr]).length, 1,
    'same inner turn cross-form attempt N->N+1 merges one lineage');
  const regressiveCurr = { text: 'stale', modelRecovery: { agent_id: 'c', turn_id: 'inner-1', operation_id: 'op-y', state: 'waiting', attempt: 1, max_attempts: 5 } };
  assert.equal(restoreChildRecoveryNotices([innerCurr], [regressiveCurr]).length, 2,
    'regressive attempt never matches a newer cross-form lineage');
});

test('P2-1 op-less cached/persisted dedupe fallback is symmetric and op-id scoped', () => {
  const context = vm.createContext({
    PinvouModelRecovery: modelRecovery, window: {}, console, setTimeout, clearTimeout, structuredClone,
  });
  vm.runInContext(readSrc('src/shared/bridge-shared-helpers.js'), context);
  const dedupe = context.window.PinvouBridgeShared.dedupeCachedAndPersistedRecoveryNotices;
  const notice = (receipt, turnId, text) => ({
    type: 'system', turnErrorNotice: true, modelRecovery: receipt, recoveryTurnId: turnId, text,
  });
  const wait = attempt => ({ state: 'waiting', attempt, max_attempts: 5, next_retry_at_ms: deadline });

  // Reverse direction: cached attempt-2 live card + persisted OPEN attempt-1
  // row. The one-directional cached-older fallback failed this pair and left
  // the same open wait rendered twice; the symmetric rule keeps the newer
  // cached receipt and grafts the persisted backend turn id onto it so later
  // closure checks keep matching the backend timeline.
  // Twin leg: the P4-6 "(b) Continuity boundary" pin below asserts the same cached-newer collapse shape — move both together under a dedupe-gate refactor.
  const cachedNewer = dedupe(
    [notice(wait(2), 'ui_local_newer')],
    [notice(wait(1), 'turn_backend_open')],
    modelRecovery,
  );
  assert.equal(cachedNewer.length, 1, 'newer cached attempt absorbs the older persisted open row');
  assert.equal(cachedNewer[0].modelRecovery.attempt, 2, 'newer cached receipt is kept');
  assert.equal(cachedNewer[0].recoveryTurnId, 'turn_backend_open',
    'kept cached copy carries the persisted backend turn id for closure checks');

  // Shipped-direction mirror: cached attempt-1 + persisted attempt-2 keeps
  // the newer persisted copy when the deadline moved forward monotonically
  // (retry backoff strictly advances the absolute retry time). An attempt
  // tie also keeps the persisted reconstruction from the authoritative
  // timeline when the deadlines are equal (a true tie — same receipt
  // content); the equal-deadline NON-tie shape renders both instead (see
  // the round-5 direction-aware gate pin).
  // Twin leg: the P4-6 "(d) Canonical same-wait progression" pin below asserts the same persisted-newer collapse shape — move both together under a dedupe-gate refactor.
  const persistedNewer = dedupe(
    [notice(wait(1), 'ui_local_old')],
    [notice({ ...wait(2), next_retry_at_ms: deadline + 60_000 }, 'turn_backend_new')],
    modelRecovery,
  );
  assert.equal(persistedNewer.length, 1, 'older cached attempt absorbs into the newer persisted row');
  assert.equal(persistedNewer[0].modelRecovery.attempt, 2);
  assert.equal(persistedNewer[0].recoveryTurnId, 'turn_backend_new');
  const tiedAttempts = dedupe(
    [notice(wait(1), 'ui_local_tie', 'cached tie')],
    // The persisted receipt's inner turn_id defeats the strict identity
    // predicate (the cached receipt carries none), so the tie is decided by
    // the op-less fallback itself: persisted wins on equal attempts.
    [notice({ ...wait(1), turn_id: 'turn_inner_tie' }, 'turn_backend_tie', 'persisted tie')],
    modelRecovery,
  );
  assert.equal(tiedAttempts.length, 1, 'attempt tie dedupes to one notice');
  assert.equal(tiedAttempts[0].recoveryTurnId, 'turn_backend_tie', 'attempt tie keeps the persisted reconstruction');
  // The count and turn-id assertions above would also pass if a tie
  // regression let the cached copy win and merely graft the persisted turn
  // id (the graft arm covers the loser). The texts differ on purpose, so
  // assert the persisted text to pin the winner identity itself — the same
  // completion the strict-pair tie pin below carries.
  assert.equal(tiedAttempts[0].text, 'persisted tie',
    'op-less attempt tie keeps the persisted text, not the cached copy');

  // Op-scope: two foreground receipts with distinct explicit operation ids
  // are distinct receipts (recoveryReceiptKey semantics) — the op-less
  // fallback must never collapse them onto the open operation's card.
  const distinctOps = dedupe(
    [notice({ ...wait(1), operation_id: 'op-cached' }, 'ui_op_cached')],
    [notice({ ...wait(1), operation_id: 'op-persisted' }, 'turn_op_open')],
    modelRecovery,
  );
  assert.equal(distinctOps.length, 2, 'distinct explicit operation ids are never merged by the op-less fallback');
  assert.equal(distinctOps[0].modelRecovery.operation_id, 'op-cached');
  assert.equal(distinctOps[1].modelRecovery.operation_id, 'op-persisted');
  assert.equal(distinctOps[0].recoveryTurnId, 'ui_op_cached', 'kept explicit-operation notice keeps its own turn id');
});

test('P2-3 strict cached/persisted dedupe match also keeps the newer receipt', () => {
  const context = vm.createContext({
    PinvouModelRecovery: modelRecovery, window: {}, console, setTimeout, clearTimeout, structuredClone,
  });
  vm.runInContext(readSrc('src/shared/bridge-shared-helpers.js'), context);
  const dedupe = context.window.PinvouBridgeShared.dedupeCachedAndPersistedRecoveryNotices;
  const notice = (receipt, turnId, text) => ({
    type: 'system', turnErrorNotice: true, modelRecovery: receipt, recoveryTurnId: turnId, text,
  });
  const wait = (attempt, retryAt) => ({
    state: 'waiting', attempt, max_attempts: 5, next_retry_at_ms: retryAt,
  });

  // Classic restore with the SAME explicit operation on both sides: a strict
  // identity pair. The cached live card froze at attempt 1 (stale text +
  // deadline) while the authoritative timeline reconstructed the advanced
  // attempt-2 receipt. The strict match must apply the same freshness policy
  // as the op-less fallback: keep the newer receipt, not the cached one.
  const keptNewerPersisted = dedupe(
    [notice({ ...wait(1, deadline), operation_id: 'op-strict' }, 'ui_op_stale', 'Retrying 1/5 (old deadline)')],
    [notice({ ...wait(2, deadline + 60_000), operation_id: 'op-strict' }, 'turn_op_strict', 'Retrying 2/5 (new deadline)')],
    modelRecovery,
  );
  assert.equal(keptNewerPersisted.length, 1, 'strict identity match still dedupes to one notice');
  assert.equal(keptNewerPersisted[0].modelRecovery.attempt, 2, 'newer persisted receipt is retained on a strict match');
  assert.equal(keptNewerPersisted[0].text, 'Retrying 2/5 (new deadline)', 'retained notice shows the persisted text');
  assert.equal(keptNewerPersisted[0].modelRecovery.next_retry_at_ms, deadline + 60_000,
    'retained notice carries the newer persisted deadline');
  assert.equal(keptNewerPersisted[0].recoveryTurnId, 'turn_op_strict',
    'retained notice keeps the persisted backend turn id');

  // Mirror policy on strict pairs (matches the op-less fallback below it):
  // the newer cached receipt wins and is grafted with the persisted backend
  // turn id for closure checks; an attempt tie keeps the persisted
  // reconstruction from the authoritative timeline.
  const keptNewerCached = dedupe(
    [notice({ ...wait(3, deadline), operation_id: 'op-mirror' }, 'ui_op_newer', 'cached 3/5')],
    [notice({ ...wait(2, deadline - 60_000), operation_id: 'op-mirror' }, 'turn_op_mirror', 'persisted 2/5')],
    modelRecovery,
  );
  assert.equal(keptNewerCached.length, 1, 'newer cached attempt absorbs the older persisted strict pair');
  assert.equal(keptNewerCached[0].modelRecovery.attempt, 3, 'newer cached receipt wins a strict pair too');
  assert.equal(keptNewerCached[0].recoveryTurnId, 'turn_op_mirror',
    'kept cached copy grafts the persisted backend turn id');
  const tiedStrict = dedupe(
    [notice({ ...wait(2, deadline), operation_id: 'op-tie' }, 'ui_op_tie', 'cached tie')],
    [notice({ ...wait(2, deadline), operation_id: 'op-tie' }, 'turn_op_tie', 'persisted tie')],
    modelRecovery,
  );
  assert.equal(tiedStrict.length, 1, 'attempt tie on a strict pair dedupes to one notice');
  assert.equal(tiedStrict[0].recoveryTurnId, 'turn_op_tie', 'attempt tie keeps the persisted reconstruction');
  // The count and turn-id assertions above would also pass if a tie
  // regression let the cached copy win and merely graft the persisted turn
  // id. The texts differ on purpose, so assert the persisted text to pin the
  // winner identity itself.
  assert.equal(tiedStrict[0].text, 'persisted tie', 'attempt tie keeps the persisted text, not the cached copy');
});

test('P2-1 strict turn-id dedupe never cross-collapses distinct-op cards on one turn', () => {
  const context = vm.createContext({
    PinvouModelRecovery: modelRecovery, window: {}, console, setTimeout, clearTimeout, structuredClone,
  });
  vm.runInContext(readSrc('src/shared/bridge-shared-helpers.js'), context);
  const dedupe = context.window.PinvouBridgeShared.dedupeCachedAndPersistedRecoveryNotices;
  const notice = (receipt, turnId, text) => ({
    type: 'system', turnErrorNotice: true, modelRecovery: receipt, recoveryTurnId: turnId, text,
  });
  const wait = (attempt, retryAt) => ({
    state: 'waiting', attempt, max_attempts: 5, next_retry_at_ms: retryAt,
  });

  // Two DISTINCT foreground waits share one owning turn (the item layer
  // supports two distinct-op cards on one turn — model-recovery.js
  // isUpsertTargetMatch requires operation-id equality and
  // findClosureFallbackIndex refuses a scope with two open op ids). The op2
  // card is listed first so the scan meets it before the op1 card: the
  // turn-id branch of the strict-pair predicate must not let the persisted
  // op1 reconstruction collapse into the op2 card (op2 swallowed, op1
  // rendered twice). Operation identity is the only discriminator left when
  // every row carries the same outer turn id.
  const combined = dedupe(
    [
      notice({ ...wait(1, deadline), operation_id: 'op-two' }, 'turn_owner', 'cached op-two'),
      notice({ ...wait(1, deadline), operation_id: 'op-one' }, 'turn_owner', 'cached op-one'),
    ],
    [notice({ ...wait(2, deadline + 60_000), operation_id: 'op-one' }, 'turn_owner', 'persisted op-one')],
    modelRecovery,
  );
  assert.equal(combined.length, 2, 'both distinct-op cards survive beside the persisted reconstruction');
  assert.equal(combined.filter(item => item.modelRecovery.operation_id === 'op-two').length, 1,
    'the op-two card is not swallowed by the persisted op-one row');
  assert.equal(combined.filter(item => item.modelRecovery.operation_id === 'op-one').length, 1,
    'op-one is not rendered twice');
  assert.equal(combined[1].modelRecovery.attempt, 2,
    'the persisted op-one reconstruction still replaces the stale cached op-one card');
});

test('P2-2 persisted two-newline attachment separator matches the optimistic bubble', () => {
  // Locally terminated echo: this pin targets separator normalization, so it
  // stays on the pure dedupe absorb path (round-5 P2-3: an in-flight
  // zero-evidence echo refuses on the misaligned arm).
  const lane = createNativeLane();
  const echoTs = Date.now();
  lane.items.push({ id: 1, type: 'user', text: 'see a.png\n📎 file.png', localEchoTs: echoTs });
  lane.timeline.push({ turn_id: 'ui_native_sep', event: 'assistant_done', timestamp: echoTs + 500, status: 'Completed' });
  // chat.rs display_chat_message persists "message\n\n📎 names" while the
  // optimistic bubble joins the marker with a single newline; the separator
  // difference must not defeat sameUserBubbleText or the saved turn renders
  // a duplicate user bubble beside its optimistic counterpart.
  hydrateNativeLane(lane, { messages: [userMsg('see a.png\n\n📎 ["file.png"]')] }, [], { language: 'en', busy: true });
  const users = lane.items.filter(item => item.type === 'user');
  assert.equal(users.length, 1, 'persisted two-newline attachment form does not duplicate the optimistic bubble');
  assert.equal(users[0].text, 'see a.png\n\n📎 ["file.png"]');
  assert.ok(users[0].localEchoTs, 'matched saved user keeps the local echo marker');
});

// ── Round-4 fix-wave pins: re-hydration refusal, ghost dual-case, references ─

function hydrateOptimisticAgainstSaved(savedText, optimisticText) {
  const lane = createNativeLane();
  const localEchoTs = Date.now();
  lane.items.push({ id: 1, type: 'user', text: optimisticText, localEchoTs });
  // These fixtures pin TEXT normalization parity, not absorption policy; a
  // locally terminated echo keeps them on the pure-dedupe absorb path under
  // the misaligned-arm evidence rule (an in-flight zero-evidence echo now
  // refuses instead of absorbing — see the round-5 P2-3 pin).
  lane.timeline.push({
    turn_id: 'ui_native_norm', event: 'assistant_done', timestamp: localEchoTs + 500, status: 'Completed',
  });
  hydrateNativeLane(lane, { messages: [userMsg(savedText)] }, [], { language: 'en', busy: true });
  return lane.items.filter(item => item.type === 'user');
}

test('P4-1 realistic reconnect re-hydration under server-ahead skew keeps the in-flight repeat trailing', async () => {
  const now = Date.now();
  const skew = 60_000;
  // Cold open: the backend timeline rows are already persisted with a +60s
  // server-ahead clock while the transcript message has not landed yet, so the
  // lane keeps the fetched rows verbatim (the next hydration's clones).
  const first = await pendingHydrationLane({
    saved: [],
    timeline: [
      { turn_id: 'T1', event: 'user_start', timestamp: now - 16_000 + skew },
      { turn_id: 'T1', event: 'assistant_done', timestamp: now - 11_000 + skew, status: 'Interrupted', error: 'Rate limit exceeded: old' },
    ],
  });
  first.resolvePending({ busy: false, pending: [] });
  await first.run;
  assert.equal(first.lane.timeline.length, 2, 'hydration wrote the fetched rows verbatim');

  // Reconnect on the SAME lane (the realistic reconnect shape): the old turn
  // message has landed and the user repeats it while the load is in flight.
  const second = await pendingHydrationLane({
    lane: first.lane,
    saved: [userMsg('continue')],
    timeline: [
      { turn_id: 'T1', event: 'user_start', timestamp: now - 16_000 + skew },
      { turn_id: 'T1', event: 'assistant_done', timestamp: now - 11_000 + skew, status: 'Interrupted', error: 'Rate limit exceeded: old' },
    ],
  });
  appendLocalUserMessage(second.lane, 'continue');
  second.resolvePending({ busy: false, pending: [] });
  const result = await second.run;
  assert.deepEqual(result.lane.items.filter(item => item.type === 'user').map(item => item.text),
    ['continue', 'continue'],
    'verbatim clones never calibrate the gate: the in-flight repeat stays trailing');
  assert.ok(result.lane.timeline.some(event => event.event === 'user_start'
    && String(event.turn_id).startsWith('ui_native_')), 'the in-flight local start survives pairing');
  applyNativeChatEvent(result.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
  const dones = result.lane.timeline.filter(event => event.event === 'assistant_done');
  assert.equal(dones.some(event => event.turn_id === 'T1' && event.status === 'Interrupted'), true,
    'the old turn keeps its own Interrupted terminal record');
  assert.equal(dones.filter(event => String(event.turn_id).startsWith('ui_native_')).length, 1,
    'the repeat terminal is recorded on the surviving local start instead of being swallowed');
});

test('P4-1 isolation variant: pre-seeded hydration clones poison the gate on a partial prior lane', () => {
  const now = Date.now();
  const skew = 60_000;
  const fetchedRows = [
    { turn_id: 'T1', event: 'user_start', timestamp: now - 16_000 + skew },
    { turn_id: 'T1', event: 'assistant_done', timestamp: now - 11_000 + skew, status: 'Interrupted', error: 'Rate limit exceeded: old' },
  ];
  // Partial prior lane: only the in-flight repeat is an item while the
  // timeline already holds the verbatim server-stamped rows a previous
  // non-authoritative hydration wrote back. This isolates the poisoned gate
  // the realistic reconnect above carries (self-protected by cursor
  // consumption there would be observable only through these clones).
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'continue');
  lane.timeline.push(...fetchedRows.map(row => ({ ...row })));
  hydrateNativeLane(lane, { messages: [userMsg('continue')] }, fetchedRows, { language: 'en', busy: true });
  assert.deepEqual(lane.items.filter(item => item.type === 'user').map(item => item.text),
    ['continue', 'continue'], 'clone self-pairs never calibrate the gate: the repeat stays trailing');
  assert.ok(lane.timeline.some(event => event.event === 'user_start'
    && String(event.turn_id).startsWith('ui_native_')), 'the in-flight local start survives pairing');
  applyNativeChatEvent(lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
  const dones = lane.timeline.filter(event => event.event === 'assistant_done');
  assert.equal(dones.filter(event => String(event.turn_id).startsWith('ui_native_')).length, 1,
    'the repeat terminal is recorded on the surviving local start');
});

test('P4-2 send_error ghost with a persisted bubble keeps the repeated-prompt gate on (dual-case)', async () => {
  const t0 = Date.now() - 60_000;
  const ghostTimeline = [
    { turn_id: 'T1', event: 'user_start', timestamp: t0 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 1000, status: 'Interrupted', error: 'Rate limit exceeded: old' },
    { turn_id: 'T_ghost', event: 'user_start', timestamp: t0 + 2000 },
    { turn_id: 'T_ghost', event: 'assistant_done', timestamp: t0 + 2001, status: 'send_error' },
  ];
  // The rejected send persists BOTH its user_start row and its user bubble:
  // the hydrated bubbles align 1:1 with ALL user starts (ghost included), so
  // the gate stays on instead of silently switching off on a count mismatch.
  const harness = await pendingHydrationLane({
    saved: [userMsg('continue'), userMsg('rejected send')],
    timeline: ghostTimeline,
  });
  appendLocalUserMessage(harness.lane, 'continue');
  applyNativeChatEvent(harness.lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
  harness.resolvePending({ busy: false, pending: [] });
  const result = await harness.run;
  assert.deepEqual(result.lane.items.filter(item => item.type === 'user').map(item => item.text),
    ['continue', 'rejected send', 'continue'], 'persisted ghost bubble keeps the gate on: the repeat stays trailing');
  // Round-5 P2-4 per-turn status assertions: the ghost row is an admitted
  // turn with NO record of its own (send_error records are filtered from the
  // projection), so the tail-biased trailing fallback used to shift every
  // fetched record one row forward — turn 1 wearing turn 0's Interrupted
  // error card while turn 0 went generic. Stamping aligned fetched starts
  // with their ui_turn_index lets primary pairing attach each record to its
  // own row.
  const dualTurns = projectNativeLane(result.lane, 'V1', { language: 'en' }).turns;
  assert.equal(dualTurns[0].status, 'Interrupted', 'turn 0 keeps its own Interrupted terminal');
  assert.ok(String(dualTurns[0].error || '').includes('Rate limit exceeded: old'),
    'turn 0 keeps its own error card');
  assert.notEqual(dualTurns[1].status, 'Interrupted', 'the ghost row never wears turn 0\'s Interrupted card');
  assert.equal(dualTurns[1].error, null, 'the ghost row carries no error of its own');
  assert.equal(dualTurns[2].status, 'Completed', 'the live repeat carries its own Completed terminal');

  // Control (the pinned ghost-WITHOUT-bubble shape): the gate stays on via the
  // visible-start case and the repeat still trails.
  const control = await pendingHydrationLane({
    saved: [userMsg('continue')],
    timeline: ghostTimeline,
    sessionId: 'V2',
  });
  appendLocalUserMessage(control.lane, 'continue');
  applyNativeChatEvent(control.lane, 'chat:done', { session_id: 'V2', status: 'Completed' }, { language: 'en' });
  control.resolvePending({ busy: false, pending: [] });
  const controlResult = await control.run;
  assert.equal(controlResult.lane.items.filter(item => item.type === 'user').length, 2,
    'control: without a persisted ghost bubble the repeat still trails');
});

test('P4-3 done-less fetched candidate refuses an older-text repeat; the newest-start escape still absorbs', () => {
  const t0 = Date.now() - 30_000;
  // The candidate T_old has NO terminal yet and is not the newest start:
  // folding the repeat in unconditionally would swallow its real terminal.
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'older prompt');
  hydrateNativeLane(lane, { messages: [userMsg('older prompt'), userMsg('newer prompt')] }, [
    { turn_id: 'T_old', event: 'user_start', timestamp: t0 },
    { turn_id: 'T_new', event: 'user_start', timestamp: t0 + 1000 },
  ], { language: 'en', busy: true });
  assert.deepEqual(lane.items.filter(item => item.type === 'user').map(item => item.text),
    ['older prompt', 'newer prompt', 'older prompt'], 'done-less older candidate keeps the repeat trailing');

  // Escape control: matching the newest start still absorbs (the pinned
  // running-turn behavior).
  const escape = createNativeLane();
  appendLocalUserMessage(escape, 'newer prompt');
  hydrateNativeLane(escape, { messages: [userMsg('older prompt'), userMsg('newer prompt')] }, [
    { turn_id: 'T_old', event: 'user_start', timestamp: t0 },
    { turn_id: 'T_new', event: 'user_start', timestamp: t0 + 1000 },
  ], { language: 'en', busy: true });
  assert.equal(escape.items.filter(item => item.type === 'user').length, 2,
    'escape control: the newest-start repeat still absorbs');
  assert.equal(escape.timeline.filter(event => event.event === 'user_start').length, 2,
    'escape control: the in-flight local start folds into the newest fetched start');
});

test('P4-4 failed timeline fetch falls back to the anchorless prior-terminal refusal', async () => {
  // Live lane: turn 1 sent and completed locally; the same prompt also landed
  // from another window (never observed here); the user repeats it. The
  // timeline fetch fails (the .catch(() => []) shape) so the per-row
  // calibrated comparison is unavailable and the prior lane terminals decide.
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'continue');
  applyNativeChatEvent(lane, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
  await new Promise(resolve => { setTimeout(resolve, 5); });
  appendLocalUserMessage(lane, 'continue');
  hydrateNativeLane(lane, { messages: [userMsg('continue'), userMsg('continue')] }, [], { language: 'en', busy: true });
  assert.deepEqual(lane.items.filter(item => item.type === 'user').map(item => item.text),
    ['continue', 'continue', 'continue'],
    'misaligned fetched side: the in-flight repeat trails instead of folding into turn 2');

  // Round-5 flip (P2-3): without ANY prior terminal evidence the misaligned
  // arm used to fail open and absorb — exactly the zero-evidence lane cold
  // remounts produce (every prior done is a hydration clone). Conservative
  // refusal is the only sound evidence rule for a misaligned lane, so a
  // zero-evidence in-flight echo now trails too (the locally-terminated
  // pure-dedupe absorb stays — see the round-5 P2-3 pin).
  const control = createNativeLane();
  appendLocalUserMessage(control, 'continue');
  hydrateNativeLane(control, { messages: [userMsg('continue')] }, [], { language: 'en', busy: true });
  assert.deepEqual(control.items.filter(item => item.type === 'user').map(item => item.text),
    ['continue', 'continue'],
    'control: zero-evidence in-flight echo refuses on the misaligned arm (round-5 flip)');
});

test('P2-4 persisted ghost bubble never wears an older fetched turn terminal (pure cold open)', () => {
  // Round-5 P2-4 (F2-1d): a session that ever had a rejected send whose
  // bubble persisted misattributed every fetched turn's terminal on EVERY
  // open — no live tail required. The ghost is an admitted turn (its
  // user_start persists and its bubble is in the transcript) but send_error
  // records are filtered from the projection, so the tail-biased trailing
  // fallback shifted the records forward: turn 0 went generic (its
  // Interrupted card lost) and the ghost row wore T1's error card. Stamping
  // aligned fetched starts with their ui_turn_index lets primary pairing
  // attach each record to its own row.
  const lane = createNativeLane();
  hydrateNativeLane(lane, { messages: [userMsg('first prompt'), userMsg('rejected send'), userMsg('second prompt')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: 1100, status: 'Interrupted', error: 'Rate limit exceeded: old' },
    { turn_id: 'T_ghost', event: 'user_start', timestamp: 1200 },
    { turn_id: 'T_ghost', event: 'assistant_done', timestamp: 1210, status: 'send_error' },
    { turn_id: 'T2', event: 'user_start', timestamp: 2000 },
    { turn_id: 'T2', event: 'assistant_done', timestamp: 2100, status: 'Completed' },
  ], { language: 'en', busy: false });
  const turns = projectNativeLane(lane, 'ghost-cold', { language: 'en' }).turns;
  assert.deepEqual(turns.map(turn => turn.userText), ['first prompt', 'rejected send', 'second prompt'],
    'all three admitted turns project in transcript order');
  assert.equal(turns[0].status, 'Interrupted', 'turn 0 keeps its own Interrupted terminal (card not lost)');
  assert.ok(String(turns[0].error || '').includes('Rate limit exceeded: old'), 'turn 0 keeps its own error card');
  assert.equal(turns[1].status, 'completed', 'the ghost row stays generic (the emptyTurn default, no record of its own)');
  assert.equal(turns[1].error, null, 'the ghost row never wears T1\'s error card');
  assert.equal(turns[1].lifecycleKnown, false, 'the ghost row carries no lifecycle at all');
  assert.equal(turns[2].status, 'Completed', 'turn 2 keeps its own Completed terminal');
});

test('P2-3 misaligned refusal covers zero-evidence lanes, completed rows, and anchored lanes', async () => {
  // Round-5 P2-3 (F1 probe A2): the misaligned-arm refusal used to require
  // priorDoneTsList.length > 0 AND no clock anchors, failing open exactly
  // when local terminal evidence was provably absent (canonical remounts —
  // every prior done is a hydration clone) and on anchored+misaligned lanes
  // (the anchor conjunct short-circuited the whole refusal). An in-flight
  // optimistic repeat was absorbed into a provably completed older saved
  // turn with its echo ts grafted onto that row.
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'continue');
  // The timeline fetch fails (the anchored `.catch(() => [])` shape): the
  // fetched side is empty, the saved transcript holds the older completed
  // "continue" turn (its assistant reply is in the transcript — provably
  // completed, not ambiguous).
  hydrateNativeLane(lane, { messages: [userMsg('continue'), asstMsg('older reply')] }, [], { language: 'en', busy: true });
  const users = lane.items.filter(item => item.type === 'user');
  assert.deepEqual(users.map(item => item.text), ['continue', 'continue'],
    'failed-fetch remount: the in-flight echo trails instead of merging into the completed saved turn');
  assert.ok(users[1].localEchoTs != null, 'the trailing echo keeps its own echo marker');
  assert.equal(users[0].localEchoTs == null, true, 'the completed row does not inherit the in-flight echo ts');

  // Anchored + misaligned lane (round-5 P3 upgrade): an op-mapped clock
  // anchor exists, but the fetched side is misaligned (2 fetched starts, 1
  // hydrated user). The anchor conjunct used to skip the terminal comparison
  // entirely and absorb the in-flight echo into the older completed row.
  const now = Date.now();
  const skew = 60_000;
  const anchored = createNativeLane();
  anchored.items.push({ id: 1, type: 'user', text: 'anchor prompt', localEchoTs: now - 60_000 });
  anchored.timeline.push(
    { turn_id: 'ui_native_anchor', event: 'user_start', timestamp: now - 60_000 },
    { turn_id: 'ui_native_anchor', event: 'model_recovery', timestamp: now - 59_000,
      model_recovery: { operation_id: 'op-anchor', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: now + 60_000 } },
  );
  appendLocalUserMessage(anchored, 'continue');
  hydrateNativeLane(anchored, { messages: [userMsg('continue')] }, [
    { turn_id: 'turn_anchor', event: 'user_start', timestamp: now - 60_000 + skew },
    { turn_id: 'turn_anchor', event: 'model_recovery', timestamp: now - 59_000 + skew,
      model_recovery: { operation_id: 'op-anchor', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: now + 120_000 } },
    { turn_id: 'T_old', event: 'user_start', timestamp: now - 16_000 + skew },
    { turn_id: 'T_old', event: 'assistant_done', timestamp: now - 11_000 + skew, status: 'Interrupted', error: 'Rate limit exceeded: old' },
  ], { language: 'en', busy: true });
  assert.deepEqual(anchored.items.filter(item => item.type === 'user').map(item => item.text),
    ['continue', 'anchor prompt', 'continue'],
    'anchored+misaligned: the in-flight echo trails instead of absorbing into the completed row'
    + ' (the saved older row leads; the unmatched anchor bubble and the refused echo trail)');

  // Narrowness control: a locally terminated echo still absorbs (the pure
  // dedupe direction must not flip to over-strict refusal).
  const closed = createNativeLane();
  appendLocalUserMessage(closed, 'continue');
  applyNativeChatEvent(closed, 'chat:done', { session_id: 'V1', status: 'Completed' }, { language: 'en' });
  hydrateNativeLane(closed, { messages: [userMsg('continue')] }, [], { language: 'en', busy: false });
  assert.equal(closed.items.filter(item => item.type === 'user').length, 1,
    'locally-terminated pure-dedupe absorb stays green');
});

test('P3-2 recovery-failed echo counts as locally terminated on the misaligned arm', () => {
  // F1 P3-2 asymmetry: fetchedUserTurnTerminalTs counts a non-waiting
  // model_recovery row as terminal evidence, but the local terminal list only
  // ever collected assistant_done rows. A turn whose ONLY local terminal is a
  // recovery failure therefore looked in-flight forever: the misaligned arm
  // refused the pure-dedupe absorb and the already-closed echo trailed as a
  // transient duplicate next to its own saved row.
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'continue');
  const echo = lane.items.find(item => item.type === 'user');
  lane.timeline.push({
    turn_id: 'ui_native_rec', event: 'model_recovery', timestamp: echo.localEchoTs + 500,
    model_recovery: { state: 'failed', attempt: 3, max_attempts: 5 },
  });
  hydrateNativeLane(lane, { messages: [userMsg('continue')] }, [], { language: 'en', busy: true });
  assert.equal(lane.items.filter(item => item.type === 'user').length, 1,
    'recovery-failed echo absorbs into its saved row (pure dedupe), no transient duplicate trails');

  // A still-waiting recovery row is NOT terminal evidence: the in-flight echo
  // keeps trailing (refusal unchanged for genuinely open turns).
  const openLane = createNativeLane();
  appendLocalUserMessage(openLane, 'continue');
  const openEcho = openLane.items.find(item => item.type === 'user');
  openLane.timeline.push({
    turn_id: 'ui_native_open', event: 'model_recovery', timestamp: openEcho.localEchoTs + 500,
    model_recovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: deadline },
  });
  hydrateNativeLane(openLane, { messages: [userMsg('continue')] }, [], { language: 'en', busy: true });
  assert.deepEqual(openLane.items.filter(item => item.type === 'user').map(item => item.text),
    ['continue', 'continue'],
    'waiting-only recovery evidence keeps the in-flight echo trailing');
});

test('P3 count-skew non-empty partial transcript keeps the in-flight echo trailing', () => {
  // The P2-3/P4-4 refusals were pinned on a FAILED (empty) fetch; this shape
  // keeps the timeline fetch healthy but count-skewed: three fetched starts
  // against two saved user bubbles (a partial transcript — one start's
  // messages have not landed). The lane stays misaligned, so the in-flight
  // echo must still refuse the fold into the older same-text row instead of
  // being swallowed by a row the per-row calibrated comparison cannot vouch
  // for.
  const now = Date.now();
  const lane = createNativeLane();
  appendLocalUserMessage(lane, 'continue');
  hydrateNativeLane(lane, { messages: [userMsg('continue'), asstMsg('older reply'), userMsg('continue')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: now - 30_000 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: now - 29_000, status: 'Completed' },
    { turn_id: 'T2', event: 'user_start', timestamp: now - 20_000 },
    { turn_id: 'T3', event: 'user_start', timestamp: now - 10_000 },
  ], { language: 'en', busy: true });
  assert.deepEqual(lane.items.filter(item => item.type === 'user').map(item => item.text),
    ['continue', 'continue', 'continue'],
    'count-skew misalignment: the in-flight repeat trails instead of folding into an older saved row');
});

test('P3 same-millisecond timeline rows sort in causal order', () => {
  // timelineSortRank orders equal-timestamp rows user_start (0) <
  // model_recovery rows (1) < assistant_done (2), so the analyzer's
  // turn-supersede and terminal scans see the causal order regardless of
  // producer arrival order.
  const lane = createNativeLane();
  hydrateNativeLane(lane, { messages: [userMsg('q'), asstMsg('a')] }, [
    // Deliberately scrambled arrival order within ONE millisecond.
    { turn_id: 'T1', event: 'assistant_done', timestamp: 5000, status: 'Completed' },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 5000, model_recovery: { operation_id: 'op-rank', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline } },
    { turn_id: 'T1', event: 'user_start', timestamp: 5000 },
    { turn_id: 'T0', event: 'user_start', timestamp: 4000 },
  ], { language: 'en', busy: true });
  const sameMs = lane.timeline
    .filter(event => Number(event.timestamp) === 5000)
    .map(event => event.event);
  assert.deepEqual(sameMs, ['user_start', 'model_recovery', 'assistant_done'],
    'equal-timestamp rows come out in the user_start -> model_recovery -> assistant_done causal order');
});

test('P4-5 workspace-reference prefix turns match their optimistic bubbles', () => {
  // CodexAcpView prepends the reference mentions to the wire message while the
  // optimistic bubble carries the bare display text, and chat.rs persists the
  // prefixed text verbatim, so every reload used to re-append the bubble.
  const refsAttach = hydrateOptimisticAgainstSaved('@p1 @p2\n\nmsg\n\n📎 ["a.png"]', 'msg\n📎 a.png');
  assert.equal(refsAttach.length, 1, 'refs+attachments turn does not duplicate its optimistic bubble');
  assert.equal(refsAttach[0].text, '@p1 @p2\n\nmsg\n\n📎 ["a.png"]');
  assert.ok(refsAttach[0].localEchoTs, 'matched saved user keeps the local echo marker');

  const refsOnly = hydrateOptimisticAgainstSaved('@docs/a.md @docs/b.md\n\nsummarize this', 'summarize this');
  assert.equal(refsOnly.length, 1, 'refs-only turn does not duplicate its optimistic bubble');

  // R4-4 shape: the persisted message carries ONLY reference mentions (the
  // body is empty) plus the attachment lines. The strip must still match the
  // attachment-only optimistic bubble and never re-append it.
  const refsEmptyBody = hydrateOptimisticAgainstSaved('@p1\n\n📎 ["a.png"]', '📎 a.png');
  assert.equal(refsEmptyBody.length, 1, 'refs-only body + attachments matches the attachment-only bubble');
  assert.equal(refsEmptyBody[0].text, '@p1\n\n📎 ["a.png"]', 'the persisted refs+attachments text is kept');
  const refsMultiLineEmpty = hydrateOptimisticAgainstSaved('@p1\n\n@p2\n\n📎 ["a.png"]', '📎 a.png');
  assert.equal(refsMultiLineEmpty.length, 1, 'multi-line mention-only body + attachments stays matched');

  // Control: the no-reference shape stays matched (the pinned P2-2 direction).
  const noRefs = hydrateOptimisticAgainstSaved('see a.png\n\n📎 ["file.png"]', 'see a.png\n📎 file.png');
  assert.equal(noRefs.length, 1, 'control: no-reference shape stays matched');

  const basenameList = hydrateOptimisticAgainstSaved('msg\n\n📎 ["a.png", "b.png"]', 'msg\n📎 a.png, b.png');
  assert.equal(basenameList.length, 1, 'plain-basename optimistic list still strips');

  // CRLF variant: the mention-prefix strip is CRLF-safe end to end.
  const crlf = hydrateOptimisticAgainstSaved('@p1 @p2\r\n\r\nmsg\n\n📎 ["a.png"]', 'msg\n📎 a.png');
  assert.equal(crlf.length, 1, 'CRLF mention form matches the optimistic bubble');
});

test('P2-5 run-based mention parsing strips space-path refs and the double-@ shape', () => {
  // Round-5 P2-5: the all-whitespace-token-@ gate missed two producer
  // shapes (CodexAcpView joins bare unquoted @${path} mentions with spaces;
  // workspace.rs does not sanitize paths). Run-based parsing treats
  // space-before-@ as the mention separator and every space otherwise as
  // part of the preceding mention's path, then strips mention lines
  // greedily from the head (the double-@ shape carries TWO of them).

  // Shape A: a space inside a reference path used to leave the prefix line
  // in place and re-append the optimistic bubble on every reload.
  const shapeA = hydrateOptimisticAgainstSaved('@my notes.md\n\nplease summarize', 'please summarize');
  assert.equal(shapeA.length, 1, 'space-in-path reference line strips (Shape A)');
  assert.equal(shapeA[0].text, '@my notes.md\n\nplease summarize', 'Shape A row keeps the persisted text');

  // Shape B: refs prefix + a message whose own first line is all-@ mentions.
  // The persisted form carries two mention lines, the optimistic form one;
  // the old single pass consumed different lines on the two sides and the
  // comparison never met.
  const shapeB = hydrateOptimisticAgainstSaved('@p1\n\n@alice @bob\nplease review', '@alice @bob\nplease review');
  assert.equal(shapeB.length, 1, 'double-@ shape strips greedily (Shape B)');

  // Negative: a non-mention first line stays untouched (position-0
  // anchoring), even with an @ token inside the body — and it must not
  // collapse into a distinct plain-text turn.
  const lane = createNativeLane();
  const echoTs = Date.now();
  lane.items.push({ id: 1, type: 'user', text: 'meet @alice at noon', localEchoTs: echoTs });
  lane.timeline.push({ turn_id: 'ui_native_mention', event: 'assistant_done', timestamp: echoTs + 500, status: 'Completed' });
  hydrateNativeLane(lane, { messages: [userMsg('see the plan'), userMsg('meet @alice at noon')] }, [], { language: 'en', busy: true });
  const mentionUsers = lane.items.filter(item => item.type === 'user');
  assert.equal(mentionUsers.length, 2, 'mid-line @ prose rows stay matched row for row');
  assert.equal(mentionUsers.find(item => item.localEchoTs != null)?.text, 'meet @alice at noon',
    'the echo marker lands on its own mid-line-@ row');
});

test('P4-7 attachment marker edge matrix keeps the strip narrow', () => {
  // Marker at string index 0: an attachment-only message still matches.
  assert.equal(hydrateOptimisticAgainstSaved('📎 ["a.png"]', '📎 a.png').length, 1,
    'marker at string index 0 matches');

  // Marker after three newlines: separator runs never leak into the compare.
  assert.equal(hydrateOptimisticAgainstSaved('msg\n\n\n📎 ["a.png"]', 'msg\n📎 a.png').length, 1,
    'marker after three newlines matches');

  // Negative branch: a mid-line marker is body text, not a decoration — the
  // bubble must match its own row instead of collapsing into the plain row.
  // The locally terminated echo keeps these normalization pins on the pure
  // dedupe absorb path (round-5 P2-3: an in-flight zero-evidence echo would
  // now refuse on the misaligned arm).
  const midLine = createNativeLane();
  const midEchoTs = Date.now();
  midLine.items.push({ id: 1, type: 'user', text: 'report 📎 draft one', localEchoTs: midEchoTs });
  midLine.timeline.push({ turn_id: 'ui_native_mid', event: 'assistant_done', timestamp: midEchoTs + 500, status: 'Completed' });
  hydrateNativeLane(midLine, { messages: [userMsg('report'), userMsg('report 📎 draft one')] }, [], { language: 'en', busy: true });
  const midUsers = midLine.items.filter(item => item.type === 'user');
  assert.equal(midUsers.length, 2, 'mid-line marker rows stay matched row for row');
  assert.equal(midUsers.find(item => item.localEchoTs != null)?.text, 'report 📎 draft one',
    'the echo marker lands on the marker-bearing row');

  // Canonical producer guard: a comma-only tail is not a producer form and
  // must not collapse a distinct turn into its plain sibling row.
  // (Locally terminated echo — same pure-dedupe absorb path as above.)
  const guard = createNativeLane();
  const guardEchoTs = Date.now();
  guard.items.push({ id: 1, type: 'user', text: 'msg\n📎 ,', localEchoTs: guardEchoTs });
  guard.timeline.push({ turn_id: 'ui_native_guard', event: 'assistant_done', timestamp: guardEchoTs + 500, status: 'Completed' });
  hydrateNativeLane(guard, { messages: [userMsg('msg'), userMsg('msg\n📎 ,')] }, [], { language: 'en', busy: true });
  const guardUsers = guard.items.filter(item => item.type === 'user');
  assert.equal(guardUsers.length, 2, 'comma-only tail matched its own row');
  assert.equal(guardUsers.find(item => item.localEchoTs != null)?.text, 'msg\n📎 ,',
    'the echo marker lands on the comma-tail row');
});

// ── Round-4 fix-wave pins: dedupe continuity and bridge directions ───────────

test('P4-6 retry-deadline continuity gates the op-less cached-wins dedupe', () => {
  const context = vm.createContext({
    PinvouModelRecovery: modelRecovery, window: {}, console, setTimeout, clearTimeout, structuredClone,
  });
  vm.runInContext(readSrc('src/shared/bridge-shared-helpers.js'), context);
  const dedupe = context.window.PinvouBridgeShared.dedupeCachedAndPersistedRecoveryNotices;
  const notice = (receipt, turnId, text) => ({
    type: 'system', turnErrorNotice: true, modelRecovery: receipt, recoveryTurnId: turnId, text,
  });
  const wait = (attempt, retryAt) => {
    const receipt = { state: 'waiting', attempt, max_attempts: 5 };
    return retryAt == null ? receipt : { ...receipt, next_retry_at_ms: retryAt };
  };
  const now = Date.now();

  // (a) NEW distinct wait: a stale cached ceiling card (attempt 5, expired
  // deadline) must not absorb the new wait's attempt-1 row (future deadline);
  // the attempt ordering is only a freshness proxy WITHIN one wait.
  const newWait = dedupe(
    [notice(wait(5, now - 1000), 'ui_local_new_wait', 'cached 5/5 old deadline')],
    [notice(wait(1, now + 60_000), 'turn_new_wait', 'persisted 1/5 new deadline')],
    modelRecovery,
  );
  assert.equal(newWait.length, 2, 'the new wait renders beside the stale ceiling card');
  assert.equal(newWait[0].recoveryTurnId, 'ui_local_new_wait', 'cached ceiling card stays un-grafted');
  assert.equal(newWait[1].recoveryTurnId, 'turn_new_wait', 'the new wait keeps its own card');

  // (b) Continuity boundary: an equal persisted deadline still collapses
  // (only a strictly later persisted deadline breaks continuity).
  const boundary = dedupe(
    [notice(wait(2, now + 60_000), 'ui_local_boundary', 'cached 2/5')],
    [notice(wait(1, now + 60_000), 'turn_boundary', 'persisted 1/5')],
    modelRecovery,
  );
  assert.equal(boundary.length, 1, 'equal deadlines stay inside one wait: collapse');
  assert.equal(boundary[0].modelRecovery.attempt, 2, 'newer cached attempt wins the boundary collapse');
  assert.equal(boundary[0].recoveryTurnId, 'turn_boundary', 'cached-wins collapse grafts the persisted turn id');

  // (c) Missing deadlines on either side carry no ordering evidence for a
  // cross-wait decision and the ceiling-only op-less identity cannot prove
  // the same lineage by itself: render both un-grafted (round-5 flip — the
  // old fail-open let a stale card absorb a NEW wait whose receipt lacked
  // next_retry_at_ms; observe() genuinely produces those and legacy
  // persisted rows may lack the field entirely).
  const missing = dedupe(
    [notice(wait(2), 'ui_local_missing', 'cached 2/5')],
    [notice(wait(1), 'turn_missing', 'persisted 1/5')],
    modelRecovery,
  );
  assert.equal(missing.length, 2, 'missing deadlines render both instead of guessing one wait');
  assert.equal(missing[0].recoveryTurnId, 'ui_local_missing', 'cached card stays un-grafted');
  assert.equal(missing[1].recoveryTurnId, 'turn_missing', 'the persisted row keeps its own card');

  // (d) Strict-pair exemption: the same explicit operation_id proves the same
  // lineage outright, so the collapse stays allowed with graft even when the
  // persisted deadline is strictly later than the cached one.
  const strict = dedupe(
    [notice({ ...wait(3, now - 1000), operation_id: 'op-strict-exempt' }, 'ui_op_exempt', 'cached 3/5')],
    [notice({ ...wait(2, now + 60_000), operation_id: 'op-strict-exempt' }, 'turn_op_exempt', 'persisted 2/5')],
    modelRecovery,
  );
  assert.equal(strict.length, 1, 'strict identity pair still collapses');
  assert.equal(strict[0].modelRecovery.attempt, 3, 'newer cached attempt wins on the strict pair');
  assert.equal(strict[0].recoveryTurnId, 'turn_op_exempt', 'strict cached-wins grafts the persisted turn id');

  // (e) Same-wait lag with a strictly older persisted deadline collapses (the
  // pinned P2-1 same-wait shape, strictly-older variant).
  const lag = dedupe(
    [notice(wait(2, now + 120_000), 'ui_local_lag', 'cached 2/5')],
    [notice(wait(1, now + 60_000), 'turn_lag', 'persisted 1/5')],
    modelRecovery,
  );
  assert.equal(lag.length, 1, 'same-wait lag with an older persisted deadline collapses');
  assert.equal(lag[0].modelRecovery.attempt, 2);
  assert.equal(lag[0].recoveryTurnId, 'turn_lag');
});

test('P2-1 dedupe deadline gate is direction-aware on both arms (round-5)', () => {
  // Round-5 P2-1: the round-4 continuity gate bound only the op-less
  // cached-wins arm and fail-opened on degenerate deadlines, so a NEW
  // distinct wait could still be absorbed + frozen at a stale ceiling —
  // both in a deadline-inverted timing window (cached-wins) and mirrored on
  // the persisted-wins arm (stale crashed OPEN row replacing the live wait
  // card). The gate is now direction-aware: each arm admits only the
  // deadline shape consistent with its winner, degenerate deadlines render
  // both, and a large cached-attempt gap proves distinct waits.
  const context = vm.createContext({
    PinvouModelRecovery: modelRecovery, window: {}, console, setTimeout, clearTimeout, structuredClone,
  });
  vm.runInContext(readSrc('src/shared/bridge-shared-helpers.js'), context);
  const dedupe = context.window.PinvouBridgeShared.dedupeCachedAndPersistedRecoveryNotices;
  const notice = (receipt, turnId, text) => ({
    type: 'system', turnErrorNotice: true, modelRecovery: receipt, recoveryTurnId: turnId, text,
  });
  const wait = (attempt, retryAt) => {
    const receipt = { state: 'waiting', attempt, max_attempts: 5 };
    return retryAt == null ? receipt : { ...receipt, next_retry_at_ms: retryAt };
  };
  const now = Date.now();

  // (a) Cached-wins, deadline-inverted residual (round-5 probe R1): the
  // stale ceiling card's deadline is still far in the future (force-quit
  // mid-backoff, immediate re-send) so the persisted attempt-1 deadline is
  // EARLIER — the old continuity check passed and absorbed + grafted +
  // froze. The 4-attempt gap proves distinct waits: render both.
  const farFuture = dedupe(
    [notice(wait(5, now + 100_000), 'ui_local_far_future', 'cached 5/5 far-future deadline')],
    [notice(wait(1, now + 5_000), 'turn_far_future', 'persisted 1/5 near deadline')],
    modelRecovery,
  );
  assert.equal(farFuture.length, 2, 'a deadline-inverted stale ceiling cannot absorb the new wait');
  assert.equal(farFuture[0].recoveryTurnId, 'ui_local_far_future', 'stale ceiling card stays un-grafted');
  assert.equal(farFuture[1].recoveryTurnId, 'turn_far_future', 'the new wait keeps its own card');
  // Freeze amplification is gone with the graft: the new wait's attempt-2
  // upsert must progress its own card instead of being rejected as
  // regressive against the absorbed 5/5 ceiling.
  const r1Items = farFuture.map(x => ({ ...x, modelRecovery: { ...x.modelRecovery } }));
  upsertRecoveryNotice({ ...wait(2, now + 200_000) }, r1Items, () => {}, 'en', 'turn_far_future');
  assert.equal(r1Items.find(i => i.recoveryTurnId === 'turn_far_future')?.modelRecovery?.attempt, 2,
    'the new wait still progresses its own card (no freeze at the stale ceiling)');
  assert.equal(r1Items.find(i => i.recoveryTurnId === 'ui_local_far_future')?.modelRecovery?.attempt, 5,
    'the stale ceiling card stays untouched at 5/5');

  // (b) Isolates the attempt-gap rule from the deadline direction: deadlines
  // here are continuity-compatible (persisted not later than cached), but a
  // genuine same-wait reconstruction lags the card by at most the in-flight
  // attempt under monotone backoff — 2+ attempts apart is a fresh re-send
  // (which restarts at attempt 1), not a lag.
  const gap = dedupe(
    [notice(wait(3, now + 120_000), 'ui_local_gap', 'cached 3/5')],
    [notice(wait(1, now + 60_000), 'turn_gap', 'persisted 1/5')],
    modelRecovery,
  );
  assert.equal(gap.length, 2, 'a 2-attempt gap is a distinct wait even with continuity-compatible deadlines');
  assert.equal(gap[0].recoveryTurnId, 'ui_local_gap', 'cached card stays un-grafted');
  assert.equal(gap[1].recoveryTurnId, 'turn_gap', 'the new wait keeps its own card');

  // (c) Persisted-wins stale-crashed shape (round-5 F3, mirrored arm): a
  // stale OPEN persisted row (crashed wait at ceiling, expired deadline)
  // must not replace the new wait's live cached attempt-1 card — the old
  // arm collapsed on attempt ordering alone with zero deadline evidence.
  const staleCrashed = dedupe(
    [notice(wait(1, now + 60_000), 'ui_local_live_wait', 'cached 1/5 live new wait')],
    [notice(wait(5, now - 1000), 'turn_crashed_ceiling', 'persisted 5/5 stale crashed row')],
    modelRecovery,
  );
  assert.equal(staleCrashed.length, 2, 'the dead ceiling row cannot replace the live wait card');
  assert.equal(staleCrashed[0].recoveryTurnId, 'ui_local_live_wait', 'live wait card survives');
  assert.equal(staleCrashed[1].recoveryTurnId, 'turn_crashed_ceiling', 'the stale row keeps its own card');

  // (d) Canonical same-wait progression stays collapsing: monotone backoff
  // moves the persisted attempt-2 deadline strictly forward.
  const progression = dedupe(
    [notice(wait(1, now + 60_000), 'ui_local_progress', 'cached 1/5')],
    [notice(wait(2, now + 120_000), 'turn_progress', 'persisted 2/5')],
    modelRecovery,
  );
  assert.equal(progression.length, 1, 'monotone same-wait progression still collapses');
  assert.equal(progression[0].modelRecovery.attempt, 2, 'the newer persisted attempt wins');
  assert.equal(progression[0].recoveryTurnId, 'turn_progress', 'the surviving row keeps the backend turn id');

  // (e) Degenerate deadlines on either side render both on BOTH arms — the
  // old gate fail-opened any missing-deadline shape into an absorb+graft.
  const cachedMissing = dedupe(
    [notice(wait(2), 'ui_local_r6', 'cached no deadline')],
    [notice(wait(1, now + 60_000), 'turn_r6', 'persisted future')],
    modelRecovery,
  );
  assert.equal(cachedMissing.length, 2, 'cached-side missing deadline renders both');
  const persistedMissing = dedupe(
    [notice(wait(2, now + 60_000), 'ui_local_r9', 'cached future')],
    [notice(wait(1), 'turn_r9', 'persisted no deadline')],
    modelRecovery,
  );
  assert.equal(persistedMissing.length, 2, 'persisted-side missing deadline renders both');
  const persistedArmMissing = dedupe(
    [notice(wait(1), 'ui_local_r10', 'cached no deadline')],
    [notice(wait(2, now + 60_000), 'turn_r10', 'persisted future, newer attempt')],
    modelRecovery,
  );
  assert.equal(persistedArmMissing.length, 2, 'the persisted-wins arm refuses degenerate deadlines too');

  // (f) Equal-deadline NON-tie on the persisted-wins arm is not provable
  // progression (a quota-window clamp can pin both attempts to one deadline,
  // but so can an unrelated stale row): render both, healing at closure.
  const clamped = dedupe(
    [notice(wait(1, now + 60_000), 'ui_local_clamp', 'cached 1/5')],
    [notice(wait(2, now + 60_000), 'turn_clamp', 'persisted 2/5, equal deadline')],
    modelRecovery,
  );
  assert.equal(clamped.length, 2, 'equal-deadline persisted-newer renders both instead of guessing');

  // (g) Equal attempts with differing deadlines is likewise not a true tie
  // (a true tie replays the same receipt content); only equal deadlines
  // keep the persisted-wins tie policy (pinned in the symmetric fallback
  // test above). The persisted inner turn_id defeats the strict identity
  // predicate so the op-less fallback decides (same idiom as the tie
  // fixture in the symmetric-fallback pin).
  const tieMismatch = dedupe(
    [notice(wait(2, now + 60_000), 'ui_local_tie_shift', 'cached 2/5')],
    [notice({ ...wait(2, now + 120_000), turn_id: 'turn_inner_shift' }, 'turn_tie_shift', 'persisted 2/5, later deadline')],
    modelRecovery,
  );
  assert.equal(tieMismatch.length, 2, 'equal-attempt tie with differing deadlines renders both');
});

test('P2-2 localOnly projection preference attaches the hydrated record, not the stale local one', () => {
  // Round-5 P2-2: the localOnly stamp on surviving local-only timeline rows
  // (their turn is absent from the fetched snapshot) is what lets the
  // projection's trailing fallback prefer hydrated records for hydrated
  // turns. The stamp is non-enumerable and was mutation-neutral across the
  // whole suite before this pin. Shape: a snapshot truncated before the
  // newest local turn (rows persisted locally, but the turn never became an
  // admitted bubble in the truncated transcript), so a pre-reload local
  // Interrupted record exists beside the authoritative fetched record.
  // Without the filter the tail-biased fallback picks the NEWEST record —
  // the stale local one — and stamps its Interrupted/error onto the
  // hydrated turn.
  const base = Date.now();
  const lane = createNativeLane();
  lane.items.push({ id: 1, type: 'user', text: 'first', localEchoTs: base });
  lane.timeline.push(
    { turn_id: 'T1', event: 'user_start', timestamp: base - 2000, ui_turn_index: 0 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: base + 100, status: 'Completed' },
    { turn_id: 'T2', event: 'user_start', timestamp: base + 500, ui_turn_index: 1 },
    { turn_id: 'T2', event: 'assistant_done', timestamp: base + 800, status: 'Interrupted', error: 'Rate limit exceeded: stale' },
  );
  // The disk snapshot caught up for turn 1 but is truncated before turn 2,
  // which has no admitted user bubble in the restored transcript.
  hydrateNativeLane(lane, { messages: [userMsg('first')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: base - 2000 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: base + 100, status: 'Completed' },
  ], { language: 'en', busy: false });
  assert.equal(lane.items.filter(item => item.type === 'user').length, 1,
    'the echo absorbs its own fetched row (pure dedupe control)');
  const records = pairDeepSeekTimeline(lane.timeline, { language: 'en' });
  assert.equal(records.find(record => record.id === 'T2')?.localOnly, true,
    'the surviving local-only turn is stamped for the projection filter');
  assert.equal(records.find(record => record.id === 'T1')?.status, 'Completed',
    'the fetched turn-1 record carries the hydrated terminal');
  const projection = projectNativeLane(lane, 'localonly-pin', { language: 'en' });
  assert.deepEqual(projection.turns.map(turn => turn.status), ['Completed'],
    'the trailing fallback attaches the hydrated record status, not the stale local Interrupted');
  assert.equal(projection.turns[0].error, null, 'no stale local error card lands on the hydrated turn');
});

test('P2-3 same-text transient warnings from different turns both survive a switch-back', () => {
  // The re-append channel's dedupe must mirror the creation-time turn scoping
  // (currentTurnStart): a lane legitimately holds two byte-identical bare
  // ⚠️ bubbles from two different turns, and the re-append loop used to dedupe
  // by GLOBAL exact text — so copy B matched copy A pushed earlier in the same
  // batch and the earlier turn's warning evidence silently vanished on every
  // switch-back (2 → 1).
  const now = Date.now();
  const lane = createNativeLane();
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 's', content: 't1' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:transient_error', { error: 'gateway 502' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 's', content: 't2' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:transient_error', { error: 'gateway 502' }, { language: 'en' });
  const sameTextWarnings = item => item.type === 'system' && typeof item.text === 'string'
    && item.text.startsWith('⚠️') && item.text.includes('gateway 502');
  assert.equal(lane.items.filter(sameTextWarnings).length, 2, 'pre: turn-scoped creation dedup keeps both');
  hydrateNativeLane(lane, { messages: [userMsg('t1'), userMsg('t2')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: now },
    { turn_id: 'T2', event: 'user_start', timestamp: now + 1000 },
  ], { language: 'en', busy: false });
  assert.equal(lane.items.filter(sameTextWarnings).length, 2,
    'both warnings survive the switch-back — batch siblings never dedupe each other');
  // Stability: a second switch-back must not grow or shrink the pair.
  hydrateNativeLane(lane, { messages: [userMsg('t1'), userMsg('t2')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: now },
    { turn_id: 'T2', event: 'user_start', timestamp: now + 1000 },
  ], { language: 'en', busy: false });
  assert.equal(lane.items.filter(sameTextWarnings).length, 2, 'stable across a second switch-back');
});

test('P2-1 a transient card created during the load await renders exactly once after hydration', async () => {
  // The two P1-1 fix-wave preservation channels overlap when the live item is
  // created AFTER the loader baseline capture but BEFORE the hydrate runs:
  // priorTransientItems re-appends a fresh-id copy AND the changed-since-
  // baseline arm re-appends the original id (the id-match can never find the
  // re-appended copy; careful_blocked falls through to the catch-all), so the
  // card renders twice. The channels must stay disjoint.
  const loadDone = deferred();
  const timelineDone = deferred();
  const lane = createNativeLane();
  const invoke = cmd => {
    if (cmd === 'load_session') return loadDone.promise;
    if (cmd === 'get_session_timeline') return timelineDone.promise;
    if (cmd === 'get_pending_user_inputs') return Promise.resolve({ busy: false, pending: [] });
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 's1', language: 'en', invoke });
  // Baseline captured; now the transient bubbles land live, before the disk
  // snapshot resolves — the exact race window of a switch-back load.
  applyNativeChatEvent(lane, 'chat:transient_error', { error: 'gateway 500' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:tool_end', {
    id: 'tool-race', output: 'denied', success: false,
    metadata: { safety_level: 'dangerous', blocked: true, reason: 'destructive' },
  }, { language: 'en' });
  loadDone.resolve({ messages: [userMsg('hi')] });
  timelineDone.resolve([]);
  const result = await run;
  const warnings = result.lane.items.filter(item => item.type === 'system'
    && typeof item.text === 'string' && item.text.startsWith('⚠️') && item.text.includes('gateway 500'));
  assert.equal(warnings.length, 1, `during-await warning renders exactly once, got ${warnings.length}`);
  const blocked = result.lane.items.filter(item => item.type === 'careful_blocked');
  assert.equal(blocked.length, 1, `during-await careful_blocked renders exactly once, got ${blocked.length}`);

  // Direct-hydrate variant of the same overlap (baseline Map without the
  // items, both shapes): a warning that predates the baseline is untouched,
  // a during-await one must not double up either.
  const direct = createNativeLane();
  direct.items.push({ id: 1, type: 'system', text: '⚠️ gateway 500' });
  hydrateNativeLane(direct, { messages: [userMsg('hi')] }, [], { language: 'en', busy: false, liveBaseline: new Map() });
  assert.equal(direct.items.filter(item => item.type === 'system' && item.text === '⚠️ gateway 500').length, 1,
    'direct hydrate keeps a single warning copy');
  const directBlocked = createNativeLane();
  directBlocked.items.push({ id: 1, type: 'careful_blocked', metadata: { tool: 'shell' } });
  hydrateNativeLane(directBlocked, { messages: [userMsg('hi')] }, [], { language: 'en', busy: false, liveBaseline: new Map() });
  assert.equal(directBlocked.items.filter(item => item.type === 'careful_blocked').length, 1,
    'direct hydrate keeps a single careful_blocked copy');
});

test('P2-5 benign broadcasts (chat:usage + resolution broadcasts) during a failed pending fetch keep the conservative busy', async () => {
  // The conservative pending-fetch-failure arm fires only when the lane looks
  // quiet, but eventEpoch used to bump on EVERY event: one non-visual
  // broadcast (chat:usage / chat:mode_changed / chat:memory) landing in the
  // await window set liveChanged=true while the lane had no real activity,
  // so busyOption became false and the persisted open foreground wait was
  // dropped (idle + no card) even though the registry read failed twice.
  // Only liveness-relevant events may count as lane activity. The resolution
  // broadcasts below (chat:shell_task_status / chat:plan_resolved /
  // chat:approval_resolved) are the same shape of bug: they settle one id
  // (a background task outliving its turn, a cross-surface/timeout echo) and
  // carry no evidence that THIS lane is live, so one of them inside the
  // failed-registry window must not flip the conservative arm either.
  // Ghost-id payloads: each dispatch branch is a no-op for these ids, so a
  // failing leg isolates the epoch bump, not a visual side effect.
  const EVENT_PROBES = {
    'chat:usage': { input_tokens: 42, context_window: 1000 },
    'chat:shell_task_status': { session_id: 's1', tool_id: 'p2-5-ghost-tool', task_id: 't1', status: 'Completed' },
    'chat:plan_resolved': { session_id: 's1', plan_id: 'p2-5-ghost-plan', action: 'discard_plan' },
    'chat:approval_resolved': { session_id: 's1', approval_id: 'p2-5-ghost-approval', decision: 'deny' },
  };
  const loadOnce = async eventName => {
    const lane = createNativeLane();
    const timeline = [
      { event: 'user_start', turn_id: 't1', timestamp: 1000 },
      { event: 'assistant_done', turn_id: 't1', timestamp: 2000, status: 'Completed' },
      { event: 'user_start', turn_id: 't2', timestamp: 3000 },
      { event: 'model_recovery', turn_id: 't2', timestamp: 3100, model_recovery: { state: 'waiting', attempt: 1, max_attempts: 3 } },
    ];
    const saved = { messages: [userMsg('q1'), asstMsg('a1'), userMsg('q2')] };
    let pendingCalls = 0;
    const invoke = cmd => {
      if (cmd === 'load_session') return Promise.resolve(saved);
      if (cmd === 'get_session_timeline') return Promise.resolve(timeline);
      if (cmd === 'get_pending_user_inputs') {
        pendingCalls += 1;
        if (eventName && pendingCalls === 1) {
          applyNativeChatEvent(lane, eventName, EVENT_PROBES[eventName] || {});
        }
        return Promise.reject(new Error('registry down'));
      }
      return Promise.resolve([]);
    };
    const result = await loadNativeSessionLaneSnapshot({ lane, sessionId: 's1', language: 'en', invoke });
    return {
      busy: result.lane.busy,
      waits: result.lane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly).length,
      thinking: Boolean(result.lane.thinking && result.lane.thinking.active),
    };
  };
  assert.deepEqual(await loadOnce(false), { busy: true, waits: 1, thinking: true },
    'control (no event): conservative materialization unchanged');
  assert.deepEqual(await loadOnce('chat:usage'), { busy: true, waits: 1, thinking: true },
    'one benign usage broadcast during the await must not defeat the conservative busy');
  for (const eventName of ['chat:shell_task_status', 'chat:plan_resolved', 'chat:approval_resolved']) {
    assert.deepEqual(await loadOnce(eventName), { busy: true, waits: 1, thinking: true },
      `one ${eventName} broadcast during the await must not defeat the conservative busy either`);
  }
});

test('round-36 P2-1: a detached child wait during a doubly-failed pending fetch keeps the conservative busy', async () => {
  // Event-order model (zhuowp review 2027-01-01, P2-1 scenario B): a cold lane
  // with a persisted open foreground wait in the timing log; both
  // get_pending_user_inputs reads fail; the detached child agent's waiting
  // receipt lands in the first window and materializes its card. The child
  // card is excluded from nativeLaneLiveStateActive (round-35 P2-1), but its
  // epoch bump still tripped liveChanged, so the failed-pending conservative
  // arm returned an explicit false on the quiet empty lane — overriding the
  // persisted open foreground wait (isTurnLive false, no materialization) and
  // the retry notice disappeared. The child card is not foreground activity:
  // its updates must stay outside the foreground signal, and the conservative
  // failed-registry materialization must survive it.
  const loadWithChildReceipt = async receipt => {
    const lane = createNativeLane();
    let pendingCalls = 0;
    const invoke = cmd => {
      if (cmd === 'load_session') return Promise.resolve({ messages: openWaitHydrationSaved });
      if (cmd === 'get_session_timeline') return Promise.resolve(openWaitHydrationTimeline);
      if (cmd === 'get_pending_user_inputs') {
        pendingCalls += 1;
        if (receipt && pendingCalls === 1) {
          applyNativeChatEvent(lane, 'chat:transient_error', { session_id: 's1', model_recovery: receipt }, { language: 'en' });
        }
        return Promise.reject(new Error('registry down'));
      }
      return Promise.resolve([]);
    };
    const result = await loadNativeSessionLaneSnapshot({ lane, sessionId: 's1', language: 'en', invoke });
    const visible = visibleWaits(result.lane.items);
    return {
      busy: result.lane.busy,
      thinking: Boolean(result.lane.thinking && result.lane.thinking.active),
      foregroundWaits: visible.filter(item => item.modelRecovery.agent_id == null || item.modelRecovery.agent_id === '').length,
      childWaits: visible.filter(item => item.modelRecovery.agent_id != null && item.modelRecovery.agent_id !== '').length,
    };
  };
  assert.deepEqual(await loadWithChildReceipt(null), { busy: true, thinking: true, foregroundWaits: 1, childWaits: 0 },
    'control: the doubly-failed registry keeps the conservative materialization');
  assert.deepEqual(await loadWithChildReceipt({
    agent_id: 'child-r36b', operation_id: 'op-child-r36b', state: 'waiting',
    attempt: 1, max_attempts: 10, next_retry_at_ms: deadline,
  }), { busy: true, thinking: true, foregroundWaits: 1, childWaits: 1 },
    'a child wait in the failed-pending window keeps its card AND the persisted open foreground wait (P2-1 scenario B)');
});

// The A1 round-8 sweep shape: one persisted open wait (user_start t2 + a
// model_recovery waiting attempt 1), both get_pending_user_inputs attempts
// reject, one broadcast injected at the first attempt. Control (no event) =
// {busy:true, waits:1, thinking:true}.
const openWaitHydrationTimeline = [
  { event: 'user_start', turn_id: 't1', timestamp: 1000 },
  { event: 'assistant_done', turn_id: 't1', timestamp: 2000, status: 'Completed' },
  { event: 'user_start', turn_id: 't2', timestamp: 3000 },
  { event: 'model_recovery', turn_id: 't2', timestamp: 3100, model_recovery: { state: 'waiting', attempt: 1, max_attempts: 3 } },
];
const openWaitHydrationSaved = [userMsg('q1'), asstMsg('a1'), userMsg('q2')];
const INTERNAL_ENVELOPE_TEXT = '<codewhale:runtime_event kind="shell_completion" visibility="internal">\nBackground task done\n</codewhale:runtime_event>';

async function loadOpenWaitWithBroadcast(eventName, payload) {
  const h = await pendingHydrationLane({
    saved: openWaitHydrationSaved,
    timeline: openWaitHydrationTimeline,
  });
  applyNativeChatEvent(h.lane, eventName, { session_id: 'V1', ...payload }, { language: 'en' });
  h.resolvePending(Promise.reject(new Error('registry down')));
  const result = await h.run;
  return {
    busy: result.lane.busy,
    waits: result.lane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly).length,
    thinking: Boolean(result.lane.thinking && result.lane.thinking.active),
  };
}

test('P2-1 fix wave: state-free chat:* broadcasts can no longer drop the persisted open wait', async () => {
  // The allowlist fix removed the sealed no-liveness events, but the epoch
  // bump still fired for broadcasts that change nothing the liveness detector
  // can see (A1 round-8 sweep): a finalize no-op, ghost tool ids, null/false
  // snapshots, informational pills, and the chat:user_message early returns
  // set liveChanged=true inside the failed get_pending_user_inputs window
  // while nativeLaneLiveStateActive stayed false, so busyOption flipped false
  // and the persisted open wait was dropped (idle + waits 0). The bump now
  // lives inside each dispatch branch and fires only on detector-visible
  // state; every state-free leg must leave the conservative arm intact.
  const GATED_PROBES = [
    ['chat:reasoning_done finalize no-op', 'chat:reasoning_done', {}],
    ['ghost chat:tool_delta', 'chat:tool_delta', { id: 'fix1-ghost-tool', content: 'x' }],
    ['ghost chat:tool_end', 'chat:tool_end', { id: 'fix1-ghost-tool', name: 'shell' }],
    ['chat:plan_snapshot null both legs', 'chat:plan_snapshot', {}],
    ['chat:plan_snapshot plan only', 'chat:plan_snapshot', { plan_snapshot: { content: 'plan' } }],
    ['chat:plan_ready historical (no plan_id)', 'chat:plan_ready', {}],
    ['chat:tool_gate_decision', 'chat:tool_gate_decision', { tool_id: 'g1', tool_name: 'shell', decision: 'allow', reason: '', risk: 'low' }],
    ['chat:guardrail_denied', 'chat:guardrail_denied', { tool_name: 'shell', reason: 'secrets' }],
    ['bare chat:transient_error', 'chat:transient_error', { error: 'gateway 500' }],
    ['chat:compaction done', 'chat:compaction', { phase: 'done', post_tokens: 1200 }],
    ['chat:user_message internal envelope', 'chat:user_message', { content: INTERNAL_ENVELOPE_TEXT }],
  ];
  for (const [label, eventName, payload] of GATED_PROBES) {
    assert.deepEqual(await loadOpenWaitWithBroadcast(eventName, payload),
      { busy: true, waits: 1, thinking: true },
      `one ${label} broadcast during the failed-pending window must not drop the persisted open wait`);
  }
  // The "terminal chat:transient_error receipt" probe used to sit in the list
  // above as a state-free broadcast: pre-round-36 the settlement receipt was
  // dropped wholesale in the no-open-turn window, so it mutated nothing.
  // Round-36 P2-2 records the settlement row instead — a non-waiting receipt
  // is lineage evidence, not a state-free broadcast — so the persisted
  // op-less wait of the same turn lineage converges to the settlement, the
  // same outcome the open-turn window always had (the row was recorded
  // there). The epoch stays untouched (no new waiting card); the convergence
  // is closure evidence, not a liveness flip.
  assert.deepEqual(await loadOpenWaitWithBroadcast('chat:transient_error', { model_recovery: { state: 'failed', attempt: 3, max_attempts: 3 } }),
    { busy: false, waits: 0, thinking: false },
    'a terminal settlement receipt in the failed-pending window is lineage evidence: the same-lineage persisted wait converges to it');
  // Unit guard: the same state-free dispatches must not move the liveness
  // epoch at all — that epoch move was the drop trigger itself.
  const quietLane = createNativeLane();
  const epochBefore = quietLane.eventEpoch;
  for (const [, eventName, payload] of GATED_PROBES) {
    applyNativeChatEvent(quietLane, eventName, { session_id: 'V1', ...payload }, { language: 'en' });
  }
  assert.equal(quietLane.eventEpoch, epochBefore,
    'state-free dispatches must leave the liveness epoch untouched');
});

test('P2-1 fix wave: the liveness detector counts streaming reasoning, compacting, and active plan cards', async () => {
  // Detector blind spots (A1 round-8 sub-mechanism A): chat:reasoning_start /
  // chat:reasoning_delta push a streaming reasoning item, chat:compaction
  // phase=start arms lane.compacting, chat:plan_ready with a plan_id pushes an
  // active plan card — genuine in-window live state the detector ignored, so
  // these events' (legitimate) epoch bumps still flipped busyOption false on a
  // fresh post-switch lane. The detector now counts all three shapes, so a
  // state-creating broadcast keeps the wait instead of dropping it.
  const DETECTOR_PROBES = [
    ['streaming reasoning item (chat:reasoning_start)', 'chat:reasoning_start', {}],
    ['streaming reasoning item (chat:reasoning_delta)', 'chat:reasoning_delta', { text: 'thinking...' }],
    ['compaction window (chat:compaction start)', 'chat:compaction', { phase: 'start', message: 'compacting' }],
    ['active plan card (chat:plan_ready)', 'chat:plan_ready', { plan_id: 'fix1-plan', plan_snapshot: { content: 'plan' } }],
  ];
  for (const [label, eventName, payload] of DETECTOR_PROBES) {
    assert.deepEqual(await loadOpenWaitWithBroadcast(eventName, payload),
      { busy: true, waits: 1, thinking: true },
      `one ${label} broadcast during the failed-pending window must keep the lane busy via the detector`);
  }
  // Dedicated detector-extension leg: a streaming reasoning item on a fresh
  // (otherwise quiet) lane plus failed pending reads — busy stays true through
  // nativeLaneLiveStateActive's streaming-reasoning arm, and hydrate preserves
  // the in-window reasoning item.
  const h = await pendingHydrationLane({
    saved: openWaitHydrationSaved,
    timeline: openWaitHydrationTimeline,
  });
  applyNativeChatEvent(h.lane, 'chat:reasoning_start', { session_id: 'V1' }, { language: 'en' });
  h.resolvePending(Promise.reject(new Error('registry down')));
  const result = await h.run;
  assert.equal(result.lane.busy, true, 'busy stays true via the streaming-reasoning detector arm');
  assert.equal(result.lane.items.some(item => item.type === 'reasoning' && item.streaming), true,
    'the in-window streaming reasoning item survives hydration');
  assert.equal(result.lane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly).length, 1,
    'the persisted open wait still materializes once');
});

test('P2-1 fix wave: an optimistic send rolled back inside the failed-pending window keeps the open wait', async () => {
  // removeLocalUserMessage used to bump eventEpoch on top of the append's own
  // bump: a send accepted then synchronously rejected inside the load-await
  // window left liveChanged=true on an exactly-as-quiet-as-before lane, and
  // the conservative pending-failure arm dropped the persisted open wait. The
  // rollback now restores the pre-append liveness counters instead of
  // bumping — a rollback must not extend liveness.
  const h = await pendingHydrationLane({
    saved: openWaitHydrationSaved,
    timeline: openWaitHydrationTimeline,
  });
  const epochBefore = h.lane.eventEpoch;
  const turnSeqBefore = h.lane.turnSeq;
  const optimisticId = appendLocalUserMessage(h.lane, 'hello');
  assert.equal(h.lane.eventEpoch, epochBefore + 1, 'pre: the optimistic append bumps the liveness epoch');
  removeLocalUserMessage(h.lane, optimisticId);
  assert.equal(h.lane.eventEpoch, epochBefore, 'the rollback restores the liveness epoch (no extension)');
  assert.equal(h.lane.turnSeq, turnSeqBefore, 'the rollback restores the turn sequence');
  h.resolvePending(Promise.reject(new Error('registry down')));
  const result = await h.run;
  assert.deepEqual({
    busy: result.lane.busy,
    waits: result.lane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly).length,
    thinking: Boolean(result.lane.thinking && result.lane.thinking.active),
  }, { busy: true, waits: 1, thinking: true },
  'a rolled-back optimistic send must not drop the persisted open wait');
  assert.equal(result.lane.items.some(item => item.type === 'user' && item.text === 'hello'), false,
    'the rolled-back optimistic bubble stays gone');
});

test('P2-4 prior-hydration clones never count as local termination evidence on an empty refetch', () => {
  // The clone exclusion for the absorb gate used to be built ONLY from the
  // current fetch (fetchedCloneEventKeySet). A prior non-authoritative
  // hydration writes its fetched rows back into lane.timeline; when a LATER
  // hydration's timeline fetch fails or omits those rows, a server-stamped
  // non-waiting model_recovery clone from the earlier fetch sat in
  // priorDoneTsList — under server-ahead skew its timestamp is at/after the
  // in-flight echo's local time, so the misaligned arm treated the in-flight
  // repeat as "locally terminated" and folded it into the older same-text
  // saved row (3 users -> 2). Clones are now tagged at merge time and excluded
  // from local-termination evidence regardless of the current fetch; only
  // genuinely locally recorded terminals count.
  const skew = 60_000;
  const now = Date.now();
  const lane = createNativeLane();
  // Hydration #1 (cold open): the server-stamped rows land verbatim in
  // lane.timeline, stamped on the server clock which runs 60s ahead.
  hydrateNativeLane(lane, { messages: [] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: now - 16_000 + skew },
    { turn_id: 'T1', event: 'model_recovery', timestamp: now - 11_000 + skew,
      model_recovery: { state: 'failed', attempt: 3, max_attempts: 5 } },
  ], { language: 'en', busy: false });
  // In-flight repeated prompt on the client clock (optimistic send).
  appendLocalUserMessage(lane, 'continue');
  // Hydration #2: switch-back whose timeline fetch fails (empty timeline —
  // valid non-authoritative empty semantics), saved transcript already holds
  // the older 'continue' turns.
  hydrateNativeLane(lane, { messages: [userMsg('continue'), userMsg('continue')] }, [],
    { language: 'en', busy: true });
  assert.deepEqual(lane.items.filter(item => item.type === 'user').map(item => item.text),
    ['continue', 'continue', 'continue'],
    'the in-flight repeat stays a separate trailing turn — stale fetch clones are not local evidence');
});

test('P2-2 native op-less collapse refuses a stale expired ceiling over a fresh lower-attempt wait', () => {
  // The native placements channel grouped ALL op-less foreground candidates on
  // one owning turn under turn:<turnId> and collapsed them by attempt ceiling
  // alone, while the bridge dedupe gate (hasOpLessDeadlineContinuity,
  // 970b6dbc0) refuses exactly this pair: a stale crashed OPEN wait (attempt 5,
  // expired deadline) absorbed a NEW wait's attempt-1 row (live future
  // deadline) and froze the card at the stale ceiling. Mirror the bridge's
  // direction-aware contract: collapse only deadline-consistent same-wait
  // shapes, render both when the directions disagree.
  const stale = Date.now() - 60_000;
  const fresh = Date.now() + 60_000;
  const staleReceipt = { state: 'waiting', attempt: 5, max_attempts: 5, next_retry_at_ms: stale };
  const freshReceipt = { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: fresh };
  const lane = createNativeLane();
  lane.items = [
    { id: 1, type: 'user', text: 'q' },
    { id: 2, type: 'system', turnErrorNotice: true, recoveryTurnId: 'ui_1',
      modelRecovery: { ...freshReceipt, turn_id: 'ui_inner' }, text: 'waiting (1/5) fresh' },
  ];
  lane.timeline = [
    { turn_id: 'ui_1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'ui_1', event: 'model_recovery', timestamp: 2000, model_recovery: { ...staleReceipt, turn_id: 'ui_inner' } },
    { turn_id: 'ui_1', event: 'model_recovery', timestamp: 9000, model_recovery: { ...freshReceipt, turn_id: 'ui_inner2' } },
  ];
  const fetched = [
    { turn_id: 'turn_1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn_1', event: 'model_recovery', timestamp: 2000, model_recovery: { ...staleReceipt, turn_id: 'turn_inner' } },
    { turn_id: 'turn_1', event: 'model_recovery', timestamp: 9000, model_recovery: { ...freshReceipt, turn_id: 'turn_inner2' } },
  ];
  hydrateNativeLane(lane, { messages: [userMsg('q')] }, fetched, { busy: true, language: 'zh' });
  const cards = visibleWaits(lane.items);
  assert.equal(cards.length, 2, 'stale expired ceiling and fresh wait render both (bridge parity)');
  assert.ok(cards.some(card => card.modelRecovery.next_retry_at_ms === fresh && card.modelRecovery.attempt === 1),
    'the fresh attempt-1 wait survives with its live deadline');
  assert.ok(cards.some(card => card.modelRecovery.next_retry_at_ms === stale && card.modelRecovery.attempt === 5),
    'the stale ceiling card stays beside it until closure');

  // Control: a deadline-consistent same-wait progression still collapses to
  // one card (the gate must not over-refuse the ordinary retry heartbeat).
  const d1 = Date.now() + 30_000;
  const d2 = Date.now() + 120_000;
  const lane2 = createNativeLane();
  lane2.items = [
    { id: 1, type: 'user', text: 'q' },
    { id: 2, type: 'system', turnErrorNotice: true, recoveryTurnId: 'ui_1',
      modelRecovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: d1 }, text: 'waiting (1/5)' },
  ];
  lane2.timeline = [
    { turn_id: 'ui_1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'ui_1', event: 'model_recovery', timestamp: 2000, model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: d1 } },
  ];
  hydrateNativeLane(lane2, { messages: [userMsg('q')] }, [
    { turn_id: 'turn_1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn_1', event: 'model_recovery', timestamp: 2000, model_recovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: d2 } },
  ], { busy: true, language: 'en' });
  const progression = visibleWaits(lane2.items);
  assert.equal(progression.length, 1, 'deadline-consistent attempt progression still renders one card');
  assert.equal(progression[0].modelRecovery.attempt, 2, 'the newer persisted attempt wins the collapse');
});

test('P2 fix: the mixed-form merge heals the stale op receipt with the newest state', () => {
  // mergeReducedForegroundGroups used to overwrite the recency winner with the
  // op candidate's receipt unconditionally: a mixed-form retry loop whose
  // op-less twin adoption was refused (>5s deadline gap) rendered the STALE op
  // receipt ("attempt 3 ... Next attempt: unknown") while the true state was
  // attempt 4 with a future deadline (round-8 A2 machine probes A1/A2/A4).
  // Heal like adoptReceiptEntry: keep the lineage identity, carry the newest
  // observed state. The sealed merge contract (model_recovery.test.mjs merge
  // op-displacement pin) keeps operation_id on the merged card, and the live
  // upsert is XOR-form-strict by the bridge contract, so the heartbeat
  // stability leg below drives the lineage's OP form — an op-less heartbeat
  // beside an op-bearing card renders both (the same deliberate trade-off the
  // <=5s adoption gate encodes; unchanged by this fix).
  const staleDeadline = Date.now() - 60_000;
  const freshDeadline = Date.now() + 240_000;
  const lane = createNativeLane();
  hydrateNativeLane(lane, { messages: [userMsg('q')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1100,
      model_recovery: { state: 'waiting', attempt: 3, max_attempts: 8, operation_id: 'op-9', next_retry_at_ms: staleDeadline } },
    { turn_id: 'T1', event: 'model_recovery', timestamp: 1200,
      model_recovery: { state: 'waiting', attempt: 4, max_attempts: 8, next_retry_at_ms: freshDeadline } },
  ], { language: 'en', busy: true });
  const cards = visibleWaits(lane.items);
  assert.equal(cards.length, 1, `one card for the single retry lineage, got ${cards.length}`);
  assert.equal(cards[0].modelRecovery.attempt, 4, 'the newest attempt wins the merge');
  assert.equal(cards[0].modelRecovery.next_retry_at_ms, freshDeadline, 'the newest retry deadline survives');
  assert.equal(cards[0].modelRecovery.operation_id, 'op-9', 'the op lineage identity is kept');
  assert.ok(cards[0].text.includes('4/8'), 'the rendered copy carries the newest attempt');
  assert.ok(!cards[0].text.includes('unknown'), 'the rendered copy carries the fresh deadline, not "Next attempt: unknown"');

  // The next live heartbeat of the same lineage (op wire form) must update the
  // ONE card in place — the healed identity keeps the card upsert-addressable.
  applyNativeChatEvent(lane, 'chat:transient_error', { session_id: 'V1',
    model_recovery: { state: 'waiting', attempt: 5, max_attempts: 8, operation_id: 'op-9', next_retry_at_ms: Date.now() + 300_000 } },
  { language: 'en' });
  const afterHeartbeat = visibleWaits(lane.items);
  assert.equal(afterHeartbeat.length, 1,
    `the live heartbeat updates the one card in place, got ${afterHeartbeat.length}`);
  assert.equal(afterHeartbeat[0].modelRecovery.attempt, 5, 'the heartbeat receipt wins in place');
});

test('P3 placements Set-dedupe keeps a duplicate prior local start from shifting child slices', () => {
  // d80acdb55's second half: priorOuterTurnIds is an insertion-ordered SET.
  // A duplicated prior start row (same turn id — the verbatim write-back a
  // previous non-authoritative hydration leaves behind) must collapse to ONE
  // prior slice entry; without the dedupe the slice list gains an extra entry
  // and every later prior user's child placement shifts onto the earlier
  // turn's slice.
  const t0 = Date.now() - 60_000;
  const lane = createNativeLane();
  lane.items.push(
    { id: 1, type: 'user', text: 'turn 1' },
    { id: 2, type: 'user', text: 'turn 2' },
    { id: 3, type: 'system', turnErrorNotice: true, recoveryTurnId: 'agent:child-set',
      modelRecovery: { agent_id: 'child-set', operation_id: 'child-set-op', state: 'waiting', attempt: 1, max_attempts: 10, next_retry_at_ms: deadline },
      text: 'child waiting' },
  );
  lane.timeline.push(
    { turn_id: 'turn_1', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_1', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 1000 },
  );
  hydrateNativeLane(lane, { messages: [userMsg('turn 1'), userMsg('turn 2')] }, [
    { turn_id: 'turn_1', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_1', event: 'assistant_done', timestamp: t0 + 500, status: 'Completed' },
    { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 1000 },
    { turn_id: 'turn_2', event: 'assistant_done', timestamp: t0 + 1500, status: 'Completed' },
  ], { language: 'en', busy: true });
  const order = lane.items.map(item => (
    item.type === 'user' ? `user:${item.text}` : (item.modelRecovery ? 'child' : item.type)));
  assert.deepEqual(order, ['user:turn 1', 'user:turn 2', 'child'],
    'the child card stays in the second turn slice — the duplicate prior start row must not shift priorUserSlices');
});

test('P3-4 round-35: pending questions replay even when only the timeline read fails', async () => {
  // 159eb62a4 prefixed shouldReplayPending with !timelineFetchFailed; the
  // commit message documents only the authoritative arm, but the skip also
  // applied to non-authoritative loads: a switch-back whose
  // get_session_timeline failed lost the question-card restoration until the
  // next successful load, while busy resynthesis stayed unaffected. The
  // question was broadcast exactly once and the user could not answer it
  // (round-35 P2-6): the pending-input response succeeded, so the current
  // questions must replay independently of timeline availability. The failed
  // fetch still skips only the timeline reconstruction and the authoritative
  // arming consume (see hydrateNativeLane's early return).
  const loadOnce = async timelineOk => {
    const lane = createNativeLane();
    const invoke = cmd => {
      if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('q')] });
      if (cmd === 'get_session_timeline') {
        return timelineOk
          ? Promise.resolve([{ turn_id: 'T1', event: 'user_start', timestamp: Date.now() - 1000 }])
          : Promise.reject(new Error('timeline down'));
      }
      if (cmd === 'get_pending_user_inputs') {
        return Promise.resolve({ busy: true, pending: [{ id: 'req-replay-skip', questions: [{ id: 'q1', label: 'Proceed?', options: [] }] }] });
      }
      return Promise.resolve([]);
    };
    const result = await loadNativeSessionLaneSnapshot({ lane, sessionId: 'replay-skip-pin', language: 'en', invoke });
    return {
      busy: result.lane.busy,
      timelineFetchFailed: result.timelineFetchFailed === true,
      cards: result.lane.items.filter(item => item.type === 'user_input' && item.toolCallId === 'req-replay-skip').length,
    };
  };
  const control = await loadOnce(true);
  assert.equal(control.busy, true, 'control: healthy load resynthesizes busy');
  assert.equal(control.cards, 1, 'control: a healthy timeline load replays the pending question card');
  const skipped = await loadOnce(false);
  assert.equal(skipped.busy, true, 'busy resynthesis still runs on the failed-timeline load');
  assert.equal(skipped.timelineFetchFailed, true, 'the failed timeline fetch is surfaced on the result');
  assert.equal(skipped.cards, 1, 'the successful pending-input response replays the question card despite the timeline failure');
});

test('P4-2b control: the unaligned deficit branch consciously keeps the ghost-landed Interrupted card', () => {
  // 6889bb865 fixed only the ALIGNED ghost-stamp branch; the unaligned/deficit
  // branch (saved bubble count disagrees with the merged start count) keeps
  // the existing trailing-slot fallback, so a recordless later turn's
  // Interrupted record still lands on the send_error ghost bubble. Pre-
  // existing residual, consciously kept by the fix commit (review round-6
  // lane A11 F3); this pin documents the current behavior so a future fix
  // flips it deliberately.
  const t0 = Date.now() - 60_000;
  const lane = createNativeLane();
  hydrateNativeLane(lane, { messages: [userMsg('A'), userMsg('ghost-send')] }, [
    { turn_id: 'T1', event: 'user_start', timestamp: t0 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: t0 + 100, status: 'Completed' },
    { turn_id: 'G1', event: 'user_start', timestamp: t0 + 200 },
    { turn_id: 'G1', event: 'assistant_done', timestamp: t0 + 210, status: 'send_error' },
    { turn_id: 'T3', event: 'user_start', timestamp: t0 + 300 },
    { turn_id: 'T3', event: 'assistant_done', timestamp: t0 + 400, status: 'Interrupted', error: 'Rate limit exceeded: later' },
  ], { language: 'en', busy: false });
  const projection = projectNativeLane(lane, 'ghost-deficit-pin', { language: 'en' });
  assert.deepEqual(projection.turns.map(turn => turn.status), ['Completed', 'Interrupted'],
    'conscious residual: the recordless T3 Interrupted record lands on the ghost bubble (A11 F3)');
  assert.equal(projection.turns[0].error, null, 'turn A keeps its clean Completed record');
});

// ── Round-35 P2 wave (zhuowp 2027-01-01): native send state, scheduled
// conversations, reload and retry. Each test pins the reviewer's event-order
// model against the exact await windows of loadNativeSessionLaneSnapshot and
// the classic hydrate branches. ─────────────────────────────────────────────

test('round-35 P2-1: a detached child wait during an idle refresh keeps the lane sendable', async () => {
  // Event-order model: the parent lane is idle (a finished turn, no open
  // turn); a refresh load is in flight; the child agent's waiting receipt
  // arrives mid-load and materializes its card. The card must stay visible
  // WITHOUT flipping the lane busy: the child's settlement never completes a
  // parent turn, so a busy flip here disabled sending permanently (the pre-fix
  // reconcile counted the child card as foreground activity and overrode the
  // idle pending result). A foreground (agent-less) wait keeps the existing
  // conservative activity contract — that arm is the discriminator.
  const loadWithMidAwaitReceipt = async receipt => {
    const lane = createNativeLane();
    const timelineReached = deferred();
    const timelineReply = deferred();
    const pendingReached = deferred();
    const pendingReply = deferred();
    const invoke = cmd => {
      if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('settled parent turn')] });
      if (cmd === 'get_session_timeline') {
        timelineReached.resolve();
        return timelineReply.promise.then(() => [
          { turn_id: 'T1', event: 'user_start', timestamp: Date.now() - 8000 },
          { turn_id: 'T1', event: 'assistant_done', timestamp: Date.now() - 7000, status: 'Completed' },
        ]);
      }
      if (cmd === 'get_pending_user_inputs') {
        pendingReached.resolve();
        return pendingReply.promise;
      }
      return Promise.resolve([]);
    };
    const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'r35-child-idle', language: 'en', invoke });
    await timelineReached.promise;
    applyNativeChatEvent(lane, 'chat:transient_error', { session_id: 'r35-child-idle', model_recovery: receipt }, { language: 'en' });
    timelineReply.resolve();
    await pendingReached.promise;
    pendingReply.resolve({ busy: false, pending: [] });
    const result = await run;
    return {
      busy: result.lane.busy,
      thinkingActive: Boolean(result.lane.thinking && result.lane.thinking.active),
      cards: visibleWaits(result.lane.items).length,
    };
  };
  const child = await loadWithMidAwaitReceipt({
    agent_id: 'child-r35', operation_id: 'op-child-r35', state: 'waiting',
    attempt: 1, max_attempts: 10, next_retry_at_ms: deadline,
  });
  assert.equal(child.cards, 1, 'the detached child wait still materializes its card');
  assert.equal(child.busy, false, 'the child wait must not flip the idle parent lane busy');
  assert.equal(child.thinkingActive, false, 'no thinking face without a parent turn');

  const foreground = await loadWithMidAwaitReceipt({
    operation_id: 'op-fg-r35', state: 'waiting', attempt: 1, max_attempts: 10, next_retry_at_ms: deadline,
  });
  assert.equal(foreground.cards, 1, 'a foreground wait still materializes its card');
  assert.equal(foreground.busy, true, 'control: a foreground wait keeps the conservative activity contract');
});

test('round-35 P2-2: a send rejected after a racing refresh restores the pre-send idle state', async () => {
  // Event-order model: a loaded idle lane starts a refresh; the user sends
  // during the timeline await (optimistic busy + pre-send snapshot busy=false);
  // hydration finishes (the live reconcile legitimately sees the optimistic
  // open start and restores busy); then the send rejects. The rollback must
  // restore the PRE-SEND snapshot, not the hydrated optimistic busy: nothing
  // accepted the turn, so no later event would ever clear the restored busy.
  const lane = createNativeLane();
  const timelineReached = deferred();
  const timelineReply = deferred();
  const pendingReached = deferred();
  const pendingReply = deferred();
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('settled turn')] });
    if (cmd === 'get_session_timeline') {
      timelineReached.resolve();
      return timelineReply.promise.then(() => []);
    }
    if (cmd === 'get_pending_user_inputs') {
      pendingReached.resolve();
      return pendingReply.promise;
    }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'r35-send-refresh', language: 'en', invoke });
  await timelineReached.promise;
  const bubbleId = appendLocalUserMessage(lane, 'queued send');
  assert.equal(lane.busy, true, 'the optimistic send is busy in flight');
  timelineReply.resolve();
  await pendingReached.promise;
  pendingReply.resolve({ busy: false, pending: [] });
  await run;
  assert.equal(lane.busy, true, 'hydration keeps the optimistic send busy (live reconcile)');
  assert.equal(lane.optimisticRecoveryUndo.busy, false,
    'hydration re-keys the rollback baseline without overwriting the pre-send busy (round-35 P2-2)');
  removeLocalUserMessage(lane, bubbleId);
  assert.equal(lane.busy, false, 'the rejected send restores the pre-send idle state');
  assert.ok(!lane.thinking || !lane.thinking.active, 'no thinking face survives the rollback');
  assert.equal(lane.timeline.some(event => event && event.event === 'user_start'), false,
    'the optimistic start is rolled back with no accepted turn');
});

test('round-35 P2-3: terminal state is resampled after the fence re-read await', async () => {
  // Event-order model: turn 1 is open when the load starts; turn 1 finishes
  // and turn 2 starts during the first pending query (fence change + live open
  // turn trigger the fresh re-read); turn 2 finishes DURING the second
  // pending query and the registry returns an idle result. The pre-await
  // activity sample (turn 2 open) must not survive the last await: the lane
  // would be restored busy with no turn left to clear it.
  const lane = createNativeLane();
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'r35-resample', content: 'turn one' }, { language: 'en' });
  const firstPendingReached = deferred();
  const firstPendingReply = deferred();
  const secondPendingReached = deferred();
  const secondPendingReply = deferred();
  let pendingReads = 0;
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('turn one')] });
    if (cmd === 'get_session_timeline') return Promise.resolve([]);
    if (cmd === 'get_pending_user_inputs') {
      pendingReads += 1;
      if (pendingReads === 1) {
        firstPendingReached.resolve();
        return firstPendingReply.promise;
      }
      secondPendingReached.resolve();
      return secondPendingReply.promise;
    }
    return Promise.resolve([]);
  };
  const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'r35-resample', language: 'en', invoke });
  await firstPendingReached.promise;
  applyNativeChatEvent(lane, 'chat:done', { session_id: 'r35-resample', status: 'Completed' }, { language: 'en' });
  applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'r35-resample', content: 'turn two' }, { language: 'en' });
  firstPendingReply.resolve({ busy: true, pending: [] });
  await secondPendingReached.promise;
  applyNativeChatEvent(lane, 'chat:done', { session_id: 'r35-resample', status: 'Completed' }, { language: 'en' });
  secondPendingReply.resolve({ busy: false, pending: [] });
  const result = await run;
  assert.equal(pendingReads, 2, 'the fence change + live open turn triggered the fresh re-read');
  assert.equal(result.lane.busy, false, 'the lane resamples idle after the turn finished inside the re-read window');
  assert.ok(!result.lane.thinking || !result.lane.thinking.active, 'no thinking face on the resampled idle lane');
});

test('round-35 P2-8: the closure consult respects attempt and closure kind for reopens', () => {
  // Forwarder contract (forwarder.rs cancelled_and_stopped_receipts_allow_
  // same_operation_reopen): a cancelled/stopped settle does NOT tombstone the
  // operation — the forwarder admits a new wait at a strictly newer attempt.
  // The analyzer's APPLY path already reopens such lineages; the QUERY path
  // (isReceiptClosed, consumed by the hydration/upsert closure consult) used
  // to report the saved closure as final, so a reload suppressed the new
  // attempt-3 card. The query must mirror the apply rule: cancelled/stopped
  // reopen on a strictly newer attempt, recovered/interrupted stay episode
  // final, stale replays stay rejected. agent_terminal keeps its pinned
  // stricter query rule (an equal-attempt replay of the consumed receipt
  // stays closed — gaps Finding 7).
  for (const terminalState of ['stopped', 'cancelled']) {
    const rows = () => [
      { turn_id: 'agent:c8', event: 'model_recovery', timestamp: 1, model_recovery: { agent_id: 'c8', operation_id: 'op-r35', state: 'waiting', attempt: 2, max_attempts: 10, next_retry_at_ms: deadline } },
      { turn_id: 'agent:c8', event: 'model_recovery', timestamp: 2, model_recovery: { agent_id: 'c8', operation_id: 'op-r35', state: terminalState, attempt: 2, max_attempts: 10, next_retry_at_ms: null } },
    ];
    const analysis = analyzeRecoveryTimeline(rows());
    const attempt3 = { agent_id: 'c8', operation_id: 'op-r35', state: 'waiting', attempt: 3, max_attempts: 10, next_retry_at_ms: deadline };
    const attempt2Replay = { agent_id: 'c8', operation_id: 'op-r35', state: 'waiting', attempt: 2, max_attempts: 10, next_retry_at_ms: deadline };
    assert.equal(analysis.isReceiptClosed(attempt3, null), false,
      `${terminalState}: the strictly newer attempt is not closed for the closure consult`);
    assert.equal(isRecoveryNoticeClosedInTimeline(attempt3, rows(), 'agent:c8'), false,
      `${terminalState}: the timeline-array consult agrees`);
    assert.equal(analysis.isReceiptClosed(attempt2Replay, null), true,
      `${terminalState}: the same-attempt replay stays rejected`);
    assert.equal(analysis.isReceiptClosed({ ...attempt2Replay, attempt: 1 }, null), true,
      `${terminalState}: a lower attempt stays rejected`);

    // Live native lane: the child receipt is never pushed to the lane
    // timeline by the transient_error handler, so the consult analyzes the
    // saved closure without the new row — the new attempt-3 wait must still
    // materialize its card.
    const lane = createNativeLane();
    hydrateNativeLane(lane, { messages: [] }, rows(), { language: 'en', busy: false });
    applyNativeChatEvent(lane, 'chat:transient_error', { session_id: 'r35-reopen', model_recovery: attempt3 }, { language: 'en' });
    assert.equal(visibleWaits(lane.items).filter(item => item.modelRecovery.operation_id === 'op-r35').length, 1,
      `${terminalState}: the reopened attempt-3 wait shows its card after reload`);
  }
  for (const finalState of ['recovered', 'interrupted']) {
    const rows = () => [
      { turn_id: 'agent:c8', event: 'model_recovery', timestamp: 1, model_recovery: { agent_id: 'c8', operation_id: 'op-r35-final', state: 'waiting', attempt: 2, max_attempts: 10, next_retry_at_ms: deadline } },
      { turn_id: 'agent:c8', event: 'model_recovery', timestamp: 2, model_recovery: { agent_id: 'c8', operation_id: 'op-r35-final', state: finalState, attempt: 2, max_attempts: 10, next_retry_at_ms: null } },
    ];
    const analysis = analyzeRecoveryTimeline(rows());
    assert.equal(analysis.isReceiptClosed({ agent_id: 'c8', operation_id: 'op-r35-final', state: 'waiting', attempt: 3, max_attempts: 10, next_retry_at_ms: deadline }, null), true,
      `${finalState}: an episode-final lineage stays closed even for a newer attempt`);
    const lane = createNativeLane();
    hydrateNativeLane(lane, { messages: [] }, rows(), { language: 'en', busy: false });
    applyNativeChatEvent(lane, 'chat:transient_error', { session_id: 'r35-final', model_recovery: { agent_id: 'c8', operation_id: 'op-r35-final', state: 'waiting', attempt: 3, max_attempts: 10, next_retry_at_ms: deadline } }, { language: 'en' });
    assert.equal(visibleWaits(lane.items).length, 0,
      `${finalState}: the suppressed stale replay does not create a card`);
  }
});

test('round-35 P2-7: the loader surfaces an incomplete authoritative reload', async () => {
  // After a committed rewind/undo, a failed timeline read keeps the prior
  // content and the retry arming (hydrateNativeLane's early return) but the
  // loader used to return normally, so CodexAcpView closed the recovery UI
  // while the screen still displayed pre-rewind content. The result must
  // carry the failure so the reload-only retry is retained.
  const lane = createNativeLane();
  lane.items.push({ id: 1, type: 'user', text: 'pre-rewind content' });
  markNativeLaneAuthoritativeReload(lane);
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('rewound transcript')] });
    if (cmd === 'get_session_timeline') return Promise.reject(new Error('timeline down'));
    if (cmd === 'get_pending_user_inputs') return Promise.resolve({ busy: false, pending: [] });
    return Promise.resolve([]);
  };
  const result = await loadNativeSessionLaneSnapshot({
    lane, sessionId: 'r35-incomplete', language: 'en', invoke, authoritative: true,
  });
  assert.equal(result.timelineFetchFailed, true, 'the failed timeline read is surfaced on the result');
  assert.equal(lane.needsAuthoritativeReload, true, 'the authoritative retry stays armed');
  assert.equal(lane.items.some(item => item.type === 'user' && item.text === 'pre-rewind content'), true,
    'prior content stays untouched (no reconstruction)');

  // reloadSessionAfterRewind maps the loader result to the incomplete flag
  // next to its error surface (same dependency-injected orchestration).
  const bump = () => {};
  const incomplete = await reloadSessionAfterRewind({ reload: async () => ({ reloadIncomplete: true }), bumpTick: bump });
  assert.deepEqual(incomplete, { error: null, incomplete: true }, 'an incomplete reload surfaces without an error');
  const healthy = await reloadSessionAfterRewind({ reload: async () => ({}), bumpTick: bump });
  assert.deepEqual(healthy, { error: null, incomplete: false }, 'a complete reload reports not-incomplete');
  const failed = await reloadSessionAfterRewind({ reload: async () => { throw new Error('boom'); }, bumpTick: bump });
  assert.equal(failed.error, 'boom', 'a thrown reload keeps its error surface');
  assert.equal(failed.incomplete, false, 'a thrown reload is not the incomplete arm');
});

test('round-35 P2-4: a busy activation with an empty buffer rebuilds the persisted foreground wait (web)', async () => {
  // Event-order model: a fresh client's background activation (a remote user
  // message for the running task) marks the buffer busy before the durable
  // history loads; opening the session then takes the live-presentation
  // branch with ZERO cached cards, and the persisted foreground wait in the
  // timing log was never rebuilt. The live branch must merge the unclosed
  // persisted notices by identity, deduped against live counterparts.
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  const waitReceipt = { state: 'waiting', attempt: 2, max_attempts: 10, operation_id: 'op-r35-persist', next_retry_at_ms: t0 + 120_000 };
  const timelineRows = () => [
    { turn_id: 'T-persist', event: 'user_start', timestamp: t0 },
    { turn_id: 'T-persist', event: 'model_recovery', timestamp: t0 + 10, model_recovery: waitReceipt },
  ];
  rt.setHandler('get_session_timeline', async () => timelineRows());
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id));
  // Background activation: the running task's remote user message marks the
  // fresh buffer busy with no cards.
  rt.emit('chat:user_message', { session_id: 'S-persist', content: 'run turn' });
  assert.equal(await rt.sessions.switchToSession('S-persist'), true);
  assert.equal(rt.view().busy, true, 'the activated run keeps the busy face');
  assert.equal(visibleWaits(rt.view().chatItems).length, 1,
    'the persisted foreground wait is rebuilt on the live-branch hydrate');

  // Identity dedupe: when the live buffer already carries the same lineage's
  // card, the reconstruction must not duplicate it.
  const rt2 = bootWebBridge();
  rt2.setHandler('get_session_timeline', async () => timelineRows());
  rt2.setHandler('web_access_load_session_chunk', ({ id }) => savedChunk(id, 'rev-persist-2'));
  rt2.emit('chat:user_message', { session_id: 'S-persist-2', content: 'run turn' });
  rt2.emit('chat:transient_error', { session_id: 'S-persist-2', error: 'Rate limit exceeded: dedupe', model_recovery: waitReceipt });
  assert.equal(await rt2.sessions.switchToSession('S-persist-2'), true);
  assert.equal(visibleWaits(rt2.view().chatItems).length, 1,
    'the live card and the persisted reconstruction dedupe to one card');
});

test('round-35 P2-5: a chat:done racing the timeline fetch stops the stale wait from being published (web)', async () => {
  // Event-order model (scheduled run): the timeline read returns the wait
  // row; completion (chat:done) arrives while the transcript load is still in
  // flight; the switch then installs the OLDER timeline and reconstructs the
  // wait. Scheduled runs skip the ordinary post-done reconciliation, so the
  // stale card would stick. The publish path must check for a newer terminal
  // event before reconstructing foreground waits from the stale log.
  const buildBridge = () => {
    const instance = bootWebBridge();
    const t0 = Date.now() - 60_000;
    instance.setHandler('get_session_timeline', async () => [
      { turn_id: 'T-sched', event: 'user_start', timestamp: t0 },
      { turn_id: 'T-sched', event: 'model_recovery', timestamp: t0 + 10, model_recovery: { state: 'waiting', attempt: 1, max_attempts: 10, operation_id: 'op-r35-sched', next_retry_at_ms: t0 + 120_000 } },
    ]);
    return instance;
  };
  const saved = savedChunk('sched-r35', 'rev-sched-1');

  // Control: without the racing terminal, the persisted wait is reconstructed
  // (cold open of the same scheduled session — no activation, no terminal).
  const control = buildBridge();
  control.setHandler('web_access_load_session_chunk', async () => saved);
  assert.equal(await control.sessions.switchToSession('sched-r35'), true);
  assert.equal(visibleWaits(control.view().chatItems).length, 1,
    'control: an unclosed persisted wait is reconstructed on a scheduled session open');

  // Race: chat:done lands while the transcript load is in flight.
  const rt = buildBridge();
  let releaseLoad;
  rt.setHandler('web_access_load_session_chunk', () => new Promise(resolve => { releaseLoad = () => { resolve(saved); }; }));
  rt.emit('chat:user_message', { session_id: 'sched-r35', content: 'run turn' });
  const switchPromise = rt.sessions.switchToSession('sched-r35');
  await new Promise(resolve => { setTimeout(resolve, 0); });
  rt.emit('chat:done', { session_id: 'sched-r35', status: 'Completed' });
  releaseLoad();
  assert.equal(await switchPromise, true);
  assert.equal(rt.view().busy, false, 'the racing terminal released the busy face');
  assert.equal(visibleWaits(rt.view().chatItems).length, 0,
    'the stale wait reconstruction is not published after the newer terminal');
});

test('round-36 P2-2: a live recovery settlement after the timeline read stops the cold wait rebuild (native)', async () => {
  // Event-order model (zhuowp review 2027-01-01, P2-2, native cold-load
  // equivalent): the timing log still shows an open foreground wait (op X,
  // attempt 1); the timeline read returns it; while get_pending_user_inputs
  // is pending (the turn still busy), a recovered receipt for the same
  // operation and attempt arrives live. The lane is empty: no open turn
  // records the settlement row and no existing card is updated, so the
  // settlement vanished, the registry's busy kept isTurnLive true, and
  // hydration rebuilt the saved wait from the stale log with nothing left to
  // converge it away. The newer operation-level settlement must survive the
  // load merge; a cold load with NO matching live settlement keeps rebuilding
  // the persisted wait (control).
  const loadWithMidPendingSettlement = async deliverSettlement => {
    const lane = createNativeLane();
    const t0 = Date.now() - 60_000;
    const waitReceipt = { state: 'waiting', attempt: 1, max_attempts: 10, operation_id: 'op-r36-native', next_retry_at_ms: t0 + 120_000, turn_id: 'T-r36n' };
    const timeline = [
      { turn_id: 'T-r36n', event: 'user_start', timestamp: t0 },
      { turn_id: 'T-r36n', event: 'model_recovery', timestamp: t0 + 10, model_recovery: waitReceipt },
    ];
    let pendingCalls = 0;
    const invoke = cmd => {
      if (cmd === 'load_session') return Promise.resolve({ messages: [userMsg('durable turn')] });
      if (cmd === 'get_session_timeline') return Promise.resolve(timeline);
      if (cmd === 'get_pending_user_inputs') {
        pendingCalls += 1;
        if (deliverSettlement && pendingCalls === 1) {
          applyNativeChatEvent(lane, 'chat:transient_error', {
            session_id: 's-r36n',
            model_recovery: { ...waitReceipt, state: 'recovered', next_retry_at_ms: null },
          }, { language: 'en' });
        }
        return Promise.resolve({ busy: true, pending: [] });
      }
      return Promise.resolve([]);
    };
    const result = await loadNativeSessionLaneSnapshot({ lane, sessionId: 's-r36n', language: 'en', invoke });
    const visible = visibleWaits(result.lane.items);
    return {
      busy: result.lane.busy,
      foregroundWaits: visible.filter(item => item.modelRecovery.agent_id == null || item.modelRecovery.agent_id === '').length,
      childWaits: visible.filter(item => item.modelRecovery.agent_id != null && item.modelRecovery.agent_id !== '').length,
    };
  };
  assert.deepEqual(await loadWithMidPendingSettlement(false), { busy: true, foregroundWaits: 1, childWaits: 0 },
    'control: without a matching live settlement the cold load keeps rebuilding the persisted wait');
  assert.deepEqual(await loadWithMidPendingSettlement(true), { busy: true, foregroundWaits: 0, childWaits: 0 },
    'a settlement recovered live during the pending window must stop the stale wait rebuild (P2-2 native)');
});

test('round-36 P2-2: a live recovery settlement during the load stops the stale wait from being restored (web)', async () => {
  // Event-order model (zhuowp review 2027-01-01, P2-2, web): a running
  // scheduled session is opened; the timeline read returns its still-open
  // waiting row first; while the transcript load is in flight, a recovered
  // receipt for the same operation and attempt arrives live and the turn
  // keeps running (no chat:done, so the round-35 P2-5 terminal fence never
  // advances). Committing the fetched log as-is dropped the live settlement
  // and the stale open row was reconstructed — even replacing a live card the
  // settlement had just hidden in place (equal-attempt persisted-wins dedupe).
  // The control leg keeps the cold reconstruction without a live settlement.
  const waitReceipt = {
    state: 'waiting', attempt: 1, max_attempts: 10,
    operation_id: 'op-r36-web', next_retry_at_ms: Date.now() + 120_000, turn_id: 'T-r36web',
  };
  const recoveredReceipt = { ...waitReceipt, state: 'recovered', next_retry_at_ms: null };
  const buildBridge = () => {
    const instance = bootWebBridge();
    const t0 = Date.now() - 60_000;
    instance.setHandler('get_session_timeline', async () => [
      { turn_id: 'T-r36web', event: 'user_start', timestamp: t0 },
      { turn_id: 'T-r36web', event: 'model_recovery', timestamp: t0 + 10, model_recovery: waitReceipt },
    ]);
    return instance;
  };

  const control = buildBridge();
  control.setHandler('web_access_load_session_chunk', async () => savedChunk('sched-r36'));
  assert.equal(await control.sessions.switchToSession('sched-r36'), true);
  assert.equal(visibleWaits(control.view().chatItems).length, 1,
    'control: the persisted wait is reconstructed on a plain scheduled session open');

  // Race: the recovered receipt lands while the transcript load is in flight.
  const rt = buildBridge();
  let releaseLoad;
  rt.setHandler('web_access_load_session_chunk', () => new Promise(resolve => { releaseLoad = () => resolve(savedChunk('sched-r36', 'rev-r36-1')); }));
  rt.emit('chat:user_message', { session_id: 'sched-r36', content: 'run turn' });
  const switchPromise = rt.sessions.switchToSession('sched-r36');
  await new Promise(resolve => { setTimeout(resolve, 0); });
  rt.emit('chat:transient_error', { session_id: 'sched-r36', model_recovery: recoveredReceipt });
  releaseLoad();
  assert.equal(await switchPromise, true);
  assert.equal(rt.view().busy, true, 'the turn keeps running (no terminal arrived)');
  assert.equal(visibleWaits(rt.view().chatItems).length, 0,
    'the settled wait is not restored from the stale log while the turn keeps running');

  // Hidden-live-card leg: a live waiting card created during the same load
  // window and then hidden in place by the settlement must not come back as
  // the stale reconstruction — pre-fix the equal-attempt persisted-wins dedupe
  // replaced the hidden recovered card with the stale waiting copy. (The
  // emits run while the session is still a background buffer, so the visible
  // surface is asserted only after the switch commits the working set.)
  const rt2 = buildBridge();
  let releaseLoad2;
  rt2.setHandler('web_access_load_session_chunk', () => new Promise(resolve => { releaseLoad2 = () => resolve(savedChunk('sched-r36', 'rev-r36-2')); }));
  rt2.emit('chat:user_message', { session_id: 'sched-r36', content: 'run turn' });
  const switchPromise2 = rt2.sessions.switchToSession('sched-r36');
  await new Promise(resolve => { setTimeout(resolve, 0); });
  rt2.emit('chat:transient_error', {
    session_id: 'sched-r36',
    error: 'Rate limit exceeded: model recovery state changed',
    model_recovery: waitReceipt,
  });
  rt2.emit('chat:transient_error', { session_id: 'sched-r36', model_recovery: recoveredReceipt });
  releaseLoad2();
  assert.equal(await switchPromise2, true);
  assert.equal(visibleWaits(rt2.view().chatItems).length, 0,
    'the hidden settled card is not replaced by the stale persisted reconstruction');
});

test('round-36 P2-2: web re-open of active running session merges working-state settlement after failed first timeline', async (t) => {
  // Event-order model (review 6586208839, web active re-open):
  // 1. Open Web after the original wait broadcast; first get_session_timeline
  //    fails (web/bridge.js:2296 falls back to []) while the rest loads fine.
  // 2. Select the same running scheduled session again via openScheduledRunChat
  //    (web/bridge.js:2609-2612).
  // 3. This time get_session_timeline returns the saved wait (op X, attempt 1),
  //    then live recovery for X (attempt 2) arrives while the session chunk is
  //    pending. Because id === state.activeSessionId, runSyncOnSession runs
  //    directly on working `state` (web/bridge.js:1421) and assigns a new
  //    timeline array to `state.turnTimeline` (bridge-shared-helpers.js:6956 /
  //    6979) without flushing to sessionStates[id]. Reading sessionStates[id]
  //    before saveWorkingSetTo dropped that settlement, installed the stale
  //    fetched timeline, and reconstructed the attempt-1 wait with no local
  //    card to counter it.
  const t0 = Date.now() - 60_000;
  const waitReceipt = {
    state: 'waiting', attempt: 1, max_attempts: 10,
    operation_id: 'op-r46-web', next_retry_at_ms: Date.now() + 120_000, turn_id: 'T-r46web',
  };
  const recoveredAttempt2 = {
    ...waitReceipt, state: 'recovered', attempt: 2, next_retry_at_ms: null,
  };
  const staleTimeline = [
    { turn_id: 'T-r46web', event: 'user_start', timestamp: t0 },
    { turn_id: 'T-r46web', event: 'model_recovery', timestamp: t0 + 10, model_recovery: waitReceipt },
  ];
  const openAfterFailedTimeline = () => {
    const instance = bootWebBridge();
    let timelineCalls = 0;
    instance.setHandler('get_session_timeline', () => {
      timelineCalls += 1;
      if (timelineCalls === 1) return Promise.reject(new Error('timeline fetch failed'));
      return Promise.resolve(staleTimeline);
    });
    instance.setHandler('web_access_load_session_chunk', async () => savedChunk('sched-r46-web', 'rev-r46-1'));
    return instance;
  };

  await t.test('control: without a matching settlement, re-open reconstructs the saved attempt-1 wait', async () => {
    const control = openAfterFailedTimeline();
    assert.equal(await control.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-ctrl-1',
    }, { id: 'task' }), true);
    assert.equal(control.view().activeSessionId, 'sched-r46-web', 'precondition: session is now active');
    assert.equal(control.view().busy, true, 'precondition: running scheduled session is busy');
    assert.equal(control.view().turnTimeline.length, 0, 'precondition: failed first timeline fell back to []');
    assert.equal(visibleWaits(control.view().chatItems).length, 0, 'precondition: no local recovery card');

    assert.equal(await control.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-ctrl-2',
    }, { id: 'task' }), true);
    assert.equal(control.view().busy, true, 'control: turn keeps running after re-open');
    const waits = visibleWaits(control.view().chatItems);
    assert.equal(waits.length, 1, 'control: saved attempt-1 wait is reconstructed when unsettled');
    assert.equal(waits[0].modelRecovery.operation_id, 'op-r46-web');
    assert.equal(waits[0].modelRecovery.attempt, 1);
  });

  await t.test('with matching attempt-2 live recovery on active state (turn-less path), stale attempt-1 wait is not shown', async () => {
    const rt = openAfterFailedTimeline();
    assert.equal(await rt.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-race1-1',
    }, { id: 'task' }), true);
    assert.equal(rt.view().activeSessionId, 'sched-r46-web');
    assert.equal(rt.view().turnTimeline.length, 0, 'precondition: failed first timeline left empty timeline');

    let releaseLoad;
    rt.setHandler('web_access_load_session_chunk', () => new Promise(resolve => {
      releaseLoad = () => resolve(savedChunk('sched-r46-web', 'rev-r46-2'));
    }));
    const beforeTimelineRef = rt.view().turnTimeline;
    const reopenPromise = rt.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-race1-2',
    }, { id: 'task' });
    await new Promise(resolve => { setTimeout(resolve, 0); });
    assert.equal(typeof releaseLoad, 'function', 'precondition: parked inside web_access_load_session_chunk');

    // Active event runs directly at web/bridge.js:1421 and replaces
    // state.turnTimeline via bridge-shared-helpers.js:6956 (no open local turn).
    rt.emit('chat:transient_error', {
      session_id: 'sched-r46-web',
      error: 'Rate limit exceeded: model recovery state changed',
      model_recovery: recoveredAttempt2,
    });
    assert.notEqual(
      rt.view().turnTimeline,
      beforeTimelineRef,
      'precondition: active recovery assigned a new timeline array on working state',
    );
    assert.equal(
      rt.view().chatItems.filter(item => item?.modelRecovery).length,
      0,
      'precondition: no local recovery card exists after recovery with no prior card',
    );

    releaseLoad();
    assert.equal(await reopenPromise, true);
    assert.equal(rt.view().busy, true, 'the turn keeps running (no terminal arrived)');
    assert.equal(
      visibleWaits(rt.view().chatItems).length,
      0,
      'active-session working-state settlement must stop stale attempt-1 wait reconstruction on web re-open',
    );
    assert.equal(
      rt.view().turnTimeline.some(
        row => row?.event === 'model_recovery'
          && row.model_recovery?.operation_id === 'op-r46-web'
          && row.model_recovery?.attempt === 2
          && row.model_recovery?.state === 'recovered',
      ),
      true,
      'committed web timeline retains the re-attached attempt-2 settlement from working state',
    );
  });

  await t.test('with matching attempt-2 live recovery on active state (open-turn path), stale attempt-1 wait is not shown', async () => {
    const rtOpen = openAfterFailedTimeline();
    assert.equal(await rtOpen.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-race2-1',
    }, { id: 'task' }), true);
    // Establish an open local turn on working state while sessionStates[id]
    // still holds its stale empty timeline.
    rtOpen.emit('chat:turn_started', { session_id: 'sched-r46-web' });
    const beforeTimelineRef = rtOpen.view().turnTimeline;
    assert.equal(beforeTimelineRef.length, 1, 'precondition: open local user_start sits on working state');
    assert.equal(beforeTimelineRef[0].event, 'user_start');

    let releaseLoad;
    rtOpen.setHandler('web_access_load_session_chunk', () => new Promise(resolve => {
      releaseLoad = () => resolve(savedChunk('sched-r46-web', 'rev-r46-3'));
    }));
    const reopenPromise = rtOpen.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-race2-2',
    }, { id: 'task' });
    await new Promise(resolve => { setTimeout(resolve, 0); });
    assert.equal(typeof releaseLoad, 'function', 'precondition: parked inside web_access_load_session_chunk');

    // Active event assigns a new timeline array via bridge-shared-helpers.js:6979.
    rtOpen.emit('chat:transient_error', {
      session_id: 'sched-r46-web',
      model_recovery: recoveredAttempt2,
    });
    assert.notEqual(rtOpen.view().turnTimeline, beforeTimelineRef);
    assert.equal(rtOpen.view().chatItems.filter(item => item?.modelRecovery).length, 0);

    releaseLoad();
    assert.equal(await reopenPromise, true);
    assert.equal(rtOpen.view().busy, true);
    assert.equal(
      visibleWaits(rtOpen.view().chatItems).length,
      0,
      'open-turn active recovery settlement on working state must suppress stale attempt-1 wait',
    );
  });

  await t.test('control: active settlement for an unrelated operation keeps the saved wait for X', async () => {
    const rtOther = openAfterFailedTimeline();
    assert.equal(await rtOther.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-other-1',
    }, { id: 'task' }), true);

    let releaseLoad;
    rtOther.setHandler('web_access_load_session_chunk', () => new Promise(resolve => {
      releaseLoad = () => resolve(savedChunk('sched-r46-web', 'rev-r46-4'));
    }));
    const reopenPromise = rtOther.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-other-2',
    }, { id: 'task' });
    await new Promise(resolve => { setTimeout(resolve, 0); });
    rtOther.emit('chat:transient_error', {
      session_id: 'sched-r46-web',
      model_recovery: {
        state: 'recovered', attempt: 2, max_attempts: 10,
        operation_id: 'op-r46-unrelated', next_retry_at_ms: null, turn_id: 'T-r46web',
      },
    });
    releaseLoad();
    assert.equal(await reopenPromise, true);
    const waits = visibleWaits(rtOther.view().chatItems);
    assert.equal(waits.length, 1, 'unrelated active settlement must not suppress operation X');
    assert.equal(waits[0].modelRecovery.operation_id, 'op-r46-web');
    assert.equal(waits[0].modelRecovery.attempt, 1);
  });

  await t.test('empty/failed timeline fetch on web active re-open preserves the full working timeline', async () => {
    const rtEmpty = bootWebBridge();
    rtEmpty.setHandler('get_session_timeline', () => Promise.reject(new Error('timeline unavailable')));
    rtEmpty.setHandler('web_access_load_session_chunk', async () => savedChunk('sched-r46-web', 'rev-r46-empty'));
    assert.equal(await rtEmpty.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-empty-1',
    }, { id: 'task' }), true);
    rtEmpty.emit('chat:turn_started', { session_id: 'sched-r46-web' });
    const opAWait = {
      state: 'waiting', attempt: 1, max_attempts: 10,
      operation_id: 'op-r46-web-A', next_retry_at_ms: Date.now() + 120_000, turn_id: 'T-r46webA',
    };
    const opARec = { ...opAWait, state: 'recovered', attempt: 2, next_retry_at_ms: null };
    const opBWait = {
      state: 'waiting', attempt: 1, max_attempts: 10,
      operation_id: 'op-r46-web-B', next_retry_at_ms: Date.now() + 120_000, turn_id: 'T-r46webB',
    };
    rtEmpty.emit('chat:transient_error', { session_id: 'sched-r46-web', model_recovery: opAWait });
    rtEmpty.emit('chat:transient_error', { session_id: 'sched-r46-web', model_recovery: opARec });
    rtEmpty.emit('chat:transient_error', { session_id: 'sched-r46-web', model_recovery: opBWait });

    assert.equal(await rtEmpty.flat.openScheduledRunChat({
      sessionId: 'sched-r46-web', status: 'running', automationId: 'task', runId: 'run-web-empty-2',
    }, { id: 'task' }), true);
    assert.equal(
      rtEmpty.view().turnTimeline.some(row => row?.event === 'user_start'),
      true,
      'failed timeline fetch on web active re-open must keep live user_start row',
    );
    const waits = visibleWaits(rtEmpty.view().chatItems);
    assert.equal(waits.length, 1, 'failed timeline fetch on web active re-open must keep op-B wait');
    assert.equal(waits[0].modelRecovery.operation_id, 'op-r46-web-B');
  });
});
