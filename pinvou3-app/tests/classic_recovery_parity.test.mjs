// Classic-lane recovery parity pins (review P2-2, round-6 P2-7 closure).
//
// The native lane (features/codex/code-native-lane.js) refuses regressive
// foreground waiting receipts and consults the shared closure analyzer in
// upsertRecoveryNotice; the classic lanes (tauri chat-events / web bridge)
// get the same semantics only through the shared helpers + bridge-messages
// surface pinned here. Fixture shapes mirror the analyzer fixtures in
// model_recovery.test.mjs (waiting op a1 -> Completed -> interrupted a4 ->
// late replayed waiting a4).
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import './helpers/i18n-all.js';
import * as modelRecovery from '../src/features/conversation/model-recovery.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.join(here, '..');
const readSrc = relative => fs.readFileSync(path.join(appRoot, relative), 'utf8');

const recoveryCards = items => items.filter(item => item && item.modelRecovery);

// Loads the classic-script pair in index.html order (shared helpers before
// bridge messages) into one fresh window; PinvouModelRecovery is the same ES
// module surface the production bundle exposes to the classic scripts.
function bootClassicWindow() {
  const win = { PinvouModelRecovery: modelRecovery };
  const sandbox = { window: win, globalThis: win };
  vm.runInNewContext([
    readSrc('src/shared/bridge-shared-helpers.js'),
    readSrc('src/shared/bridge-messages.js'),
  ].join('\n'), sandbox, { filename: 'classic-recovery-parity-window.js' });
  return win;
}

// Real tauri chat-events listener harness (vm factory pattern from
// recovery_review_followup.test.mjs): the listener records the timeline row
// first, then calls addModelServiceErrorNotice, then falls back to the
// generic ⚠️ notice when the helper returns false. The web bridge listener is
// wired identically (src/platform/web/bridge.js chat:transient_error).
function bootTauriChatEventsListener(state) {
  const root = { PinvouModelRecovery: modelRecovery };
  const listeners = {};
  const defaults = {
    state,
    listen: (event, handler) => { listeners[event] = handler; },
    notify: () => {},
    onSessionEvent: (_e, fn) => { fn(); },
    runSyncOnSession: (_sid, fn) => fn(),
    addChatItem: item => { state.chatItems.push(item); },
    addSystemItem: (text, meta) => { state.chatItems.push({ type: 'system', text, ...meta }); },
    bt: key => key,
    timeStr: () => '',
    invoke: () => Promise.resolve({}),
    turnUsageDirty: state.turnUsageDirty || {},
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
  ].join('\n'), sandbox, { filename: 'classic-recovery-parity-harness.js' });
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__['chat-events'];
  factory(context);
  return listeners;
}

// Round-6 shape (the model_recovery.test.mjs analyzer fixture): waiting op a1
// -> Completed -> interrupted a4 recorded on the timeline; a late replayed
// waiting a4 for the same operation arrives afterwards.
const tReopen = Date.now() - 120_000;
const reopenReceipt = (state, attempt) => ({
  state, attempt, max_attempts: 10, next_retry_at_ms: tReopen + 120_000, operation_id: 'reopen-op',
});
const settledLineageRows = () => [
  { event: 'user_start', turn_id: 'turn-reopen', timestamp: tReopen },
  { event: 'model_recovery', turn_id: 'turn-reopen', timestamp: tReopen + 1, model_recovery: reopenReceipt('waiting', 1) },
  { event: 'assistant_done', turn_id: 'turn-reopen', timestamp: tReopen + 2, status: 'Completed' },
  { event: 'model_recovery', turn_id: 'turn-reopen', timestamp: tReopen + 3, model_recovery: reopenReceipt('interrupted', 4) },
];

test('round-6 repro: a late replayed waiting receipt for a settled lineage creates no classic card', () => {
  const win = bootClassicWindow();
  const state = {
    settings: { language: 'en' },
    chatItems: [],
    activeTurnTimelineId: 'turn-reopen',
    turnTimeline: settledLineageRows(),
  };
  const added = win.PinvouBridgeMessages.addModelServiceErrorNotice(
    { model_recovery: reopenReceipt('waiting', 4) }, state,
    (text, meta) => state.chatItems.push({ type: 'system', text, ...meta }), false,
  );
  assert.equal(added, false,
    'the suppressed receipt must return false so the generic error-notice fallback still runs');
  assert.equal(recoveryCards(state.chatItems).length, 0,
    'a settled lineage must not re-open a retrying card on the classic lanes');
});

test('round-6 repro through the real tauri listener keeps the generic error notice', () => {
  const state = {
    settings: { language: 'en' },
    chatItems: [],
    messages: [],
    modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
    sessions: [{ id: 's1' }],
    activeSessionId: 's1',
    activeTurnTimelineId: 'turn-reopen',
    turnTimeline: settledLineageRows(),
    artifacts: [],
    turnUsageDirty: {},
    tokens: { input: 0, max: 0 },
  };
  const listeners = bootTauriChatEventsListener(state);
  const rowsBefore = state.turnTimeline.length;
  listeners['chat:transient_error']({
    event: 'chat:transient_error',
    payload: {
      session_id: 's1',
      error: 'Provider timeout: replay',
      model_recovery: reopenReceipt('waiting', 4),
    },
  });
  assert.equal(state.turnTimeline.length, rowsBefore,
    'the regressive receipt must not enter the turn timeline');
  assert.equal(recoveryCards(state.chatItems).length, 0,
    'no phantom retrying card may appear through the listener');
  const fallback = state.chatItems.filter(item => item.turnErrorNotice
    && String(item.text).includes('Provider timeout: replay'));
  assert.equal(fallback.length, 1,
    'the pre-existing generic error-notice fallback still surfaces the error');
});

test('regressive lower-attempt waiting receipt is neither recorded nor carded on classic lanes', () => {
  const tReg = Date.now() - 60_000;
  const regressReceipt = (state, attempt) => ({
    state, attempt, max_attempts: 10, next_retry_at_ms: tReg + 120_000, operation_id: 'regress-op',
  });
  const retryCycleRows = () => [
    { event: 'user_start', turn_id: 'turn-reg', timestamp: tReg },
    { event: 'model_recovery', turn_id: 'turn-reg', timestamp: tReg + 1, model_recovery: regressReceipt('waiting', 1) },
    { event: 'model_recovery', turn_id: 'turn-reg', timestamp: tReg + 2, model_recovery: regressReceipt('cancelled', 1) },
    { event: 'model_recovery', turn_id: 'turn-reg', timestamp: tReg + 3, model_recovery: regressReceipt('waiting', 2) },
  ];
  const win = bootClassicWindow();

  // Recorder on the shared static surface refuses the push. Callers in
  // chat-events.js and web/bridge.js invoke the recorder as a bare statement
  // (the return value is ignored), so returning null is behaviorally
  // invisible to them.
  const recState = { activeTurnTimelineId: 'turn-reg', turnTimeline: retryCycleRows() };
  const rowsBefore = recState.turnTimeline.length;
  const recorded = win.PinvouBridgeShared.recordModelRecoveryTimeline(
    recState, null, regressReceipt('waiting', 1),
  );
  assert.equal(recorded, null, 'a regressive waiting receipt must not be recorded');
  assert.equal(recState.turnTimeline.length, rowsBefore, 'turnTimeline length stays unchanged');

  // Notice layer: no existing card of that lineage on screen -> skip creating
  // and let the listener generic fallback run (return false).
  const state = {
    settings: { language: 'en' },
    chatItems: [],
    activeTurnTimelineId: 'turn-reg',
    turnTimeline: retryCycleRows(),
  };
  const added = win.PinvouBridgeMessages.addModelServiceErrorNotice(
    { model_recovery: regressReceipt('waiting', 1) }, state,
    (text, meta) => state.chatItems.push({ type: 'system', text, ...meta }), false,
  );
  assert.equal(added, false,
    'the regressive receipt must fall through to the generic fallback');
  assert.equal(recoveryCards(state.chatItems).length, 0,
    'a lower-attempt replay of an open retry cycle must not create a card');
});

test('positive control: an honest new foreground waiting receipt still records and creates one card', () => {
  const tLive = Date.now() - 30_000;
  const freshReceipt = () => ({
    state: 'waiting', attempt: 1, max_attempts: 10, next_retry_at_ms: tLive + 120_000, operation_id: 'fresh-live-op',
  });
  const openTurnRows = () => [{ event: 'user_start', turn_id: 'turn-live', timestamp: tLive }];
  const win = bootClassicWindow();

  // Recorder: the honest receipt is still recorded (no over-suppression).
  const recState = { activeTurnTimelineId: 'turn-live', turnTimeline: openTurnRows() };
  const recorded = win.PinvouBridgeShared.recordModelRecoveryTimeline(recState, null, freshReceipt());
  assert.ok(recorded, 'an honest new wait is still recorded');
  assert.equal(recState.turnTimeline.length, 2);

  // Notice layer: exactly one card is created.
  const state = {
    settings: { language: 'en' },
    chatItems: [],
    activeTurnTimelineId: 'turn-live',
    turnTimeline: openTurnRows(),
  };
  const added = win.PinvouBridgeMessages.addModelServiceErrorNotice(
    { model_recovery: freshReceipt() }, state,
    (text, meta) => state.chatItems.push({ type: 'system', text, ...meta }), false,
  );
  assert.equal(added, true, 'an honest new wait keeps creating');
  assert.equal(recoveryCards(state.chatItems).length, 1, 'exactly one card');

  // End-to-end through the real listener (push-then-consult ordering): the
  // just-pushed self-row must not suppress an honest open-lineage wait.
  const listenerState = {
    settings: { language: 'en' },
    chatItems: [],
    messages: [],
    modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
    sessions: [{ id: 's1' }],
    activeSessionId: 's1',
    activeTurnTimelineId: 'turn-live',
    turnTimeline: openTurnRows(),
    artifacts: [],
    turnUsageDirty: {},
    tokens: { input: 0, max: 0 },
  };
  const listeners = bootTauriChatEventsListener(listenerState);
  listeners['chat:transient_error']({
    event: 'chat:transient_error',
    payload: {
      session_id: 's1',
      error: 'Provider timeout: fresh',
      model_recovery: freshReceipt(),
    },
  });
  assert.equal(listenerState.turnTimeline.length, 2, 'the honest receipt is recorded through the listener');
  assert.equal(recoveryCards(listenerState.chatItems).length, 1,
    'exactly one card through the listener (closure consult stays monotonic)');
});

test('the classic regressive-wait port stays byte-faithful to the native twin', () => {
  const nativeSrc = readSrc('src/features/codex/code-native-lane.js');
  const sharedSrc = readSrc('src/shared/bridge-shared-helpers.js');
  const extract = (source, name, closingIndent) => {
    const match = source.match(
      new RegExp('function ' + name + '\\([^)]*\\) \\{[\\s\\S]*?\\n' + closingIndent + '\\}'),
    );
    assert.ok(match, name + ' must stay extractable for the drift guard');
    return match[0];
  };
  const normalize = text => text.split('\n').map(line => line.trim()).join('\n');
  for (const name of ['isRegressiveForegroundWaitingRow', 'stringOrNull', 'numberOrNull']) {
    assert.equal(
      normalize(extract(sharedSrc, name, '  ')),
      normalize(extract(nativeSrc, name, '')),
      name + ' must stay byte-faithful to code-native-lane.js (indentation aside)',
    );
  }
});
