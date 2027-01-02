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

// Loads the classic-script pair in src/index.html order (bridge-messages
// before bridge-shared-helpers) into one fresh window; PinvouModelRecovery is
// the same ES module surface the production bundle exposes to the classic
// scripts.
function bootClassicWindow() {
  const win = { PinvouModelRecovery: modelRecovery };
  const sandbox = { window: win, globalThis: win };
  vm.runInNewContext([
    readSrc('src/shared/bridge-messages.js'),
    readSrc('src/shared/bridge-shared-helpers.js'),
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
  // Deps the chat-events factory reads that this recovery-parity harness
  // intentionally leaves unwired. Each name is registered (as undefined) so
  // the factory's own inline fallbacks apply; any access OUTSIDE this list
  // fails loud below instead of silently resolving to a no-op (the old
  // Proxy fallback hid renamed and newly added deps behind a () => {}).
  for (const prop of [
    'addAuthoritySyncNotice', 'addOrMergePruneCompaction', 'appendToolItemOutput',
    'applyAuthoritativeModeState', 'artifactPathFromToolOutput', 'autoCreateScheduledTaskDraft',
    'authoritySyncBufferSnapshot', 'basename', 'captureSteerPositions',
    'ensureSessionBufferLoaded', 'extractArtifactPaths', 'fileMutationAction',
    'findPresentedArtifact', 'finishBackgroundToolItem', 'flushAssistantMessageToHistory',
    'flushPendingTextBlock', 'flushQueued', 'getBuffer',
    'handleMemoryWrite', 'hasChatItemForTool', 'hasUnresolvedItem',
    'hydratedMessageKey', 'isAbsPath', 'isBusyFor',
    'isDeliverable', 'isInternalRuntimeUserMessage', 'isNotifySuppressed',
    'isPresentArtifactTool', 'isScheduledRunSession', 'isShellExecutionTool',
    'markBackgroundToolItem', 'markRemoteTurn', 'markScheduledInitialTurnTerminal',
    'markTurnDirtyArtifact', 'mentionsShellTool', 'normalizedPath',
    'noteArtifactChange', 'patchLastItem', 'persistMessagesFor',
    'presentArtifactAbsPath', 'reconcileRemoteTurn', 'recordAuthoritySyncDiagnostic',
    'recordSteeredMessages', 'refreshHistoryList', 'renderMarkdown',
    'resetPendingAssistant', 'safeConsoleInfo', 'saveWorkingSetTo',
    'scheduleScheduledRunRefresh', 'scheduleShellNotify', 'scheduleShellPoll',
    'settleSteerCommitted', 'settleSteerDropped', 'shouldUseToolOutputAsArtifact',
    'startThinking', 'stopThinking', 'thinkingIdle',
    'thinkingTool', 'toolCallAlreadyFinished', 'toolCallAlreadyStarted',
    'toolResultDisplayContent', 'trackArtifact', 'untrackArtifact',
    'updatePresentedArtifact', 'updateToolItem', 'userMessageDisplayText',
  ]) {
    defaults[prop] = undefined;
  }
  const context = new Proxy(defaults, {
    get(target, prop) {
      if (typeof prop === 'symbol') return;
      if (prop in target) return target[prop];
      throw new Error('chat-events parity harness: missing context dep "' + String(prop) + '" — add it to the explicit harness surface');
    },
  });
  const sandbox = {
    window: root, globalThis: root, PinvouModelRecovery: modelRecovery,
    setTimeout, clearTimeout, console,
  };
  vm.runInNewContext([
    readSrc('src/shared/bridge-messages.js'),
    readSrc('src/shared/bridge-shared-helpers.js'),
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

test('consult-only suppression: a waiting replay of an assistant_done-settled lineage creates no classic card', () => {
  // A9 F-1 / A17 M1 gap-fill pin. The lineage is settled ONLY by the
  // analyzer's turn-terminated path (assistant_done Completed; NO terminal
  // model_recovery row), so isRegressiveForegroundWaitingRow sees only prev
  // `waiting` and fires neither direction — the ONLY refusing mechanism left
  // is the 6-arg closure consult wired at bridge-messages.js (state.turnTimeline
  // forwarded as the upsertRecoveryNotice closure timeline). Consult
  // suppression consumes the replay like the native lane: upsertRecoveryNotice
  // refuses the no-match create and returns true WITHOUT adding a card
  // (model-recovery.js closed-lineage reopen guard), so the load-bearing
  // discriminator here is the card count, not the return value — the
  // return-false path belongs to the regressive guard, pinned by the tests
  // above. RED under the consult-only revert (drop the `, timeline` argument
  // at the upsert call): the fail-open create resurrects a phantom retrying
  // card on both layers.
  const tConsult = Date.now() - 90_000;
  const consultReceipt = (state, attempt) => ({
    state, attempt, max_attempts: 10, next_retry_at_ms: tConsult + 120_000, operation_id: 'consult-op',
  });
  const assistantDoneSettledRows = () => [
    { event: 'user_start', turn_id: 'turn-consult', timestamp: tConsult },
    { event: 'model_recovery', turn_id: 'turn-consult', timestamp: tConsult + 1, model_recovery: consultReceipt('waiting', 2) },
    { event: 'assistant_done', turn_id: 'turn-consult', timestamp: tConsult + 2, status: 'Completed' },
  ];

  // Notice layer (direct): the consult refuses the create in place — no card,
  // and the return is true so the listener's generic error-notice fallback
  // stays silent on this path (display parity with the native lane).
  const win = bootClassicWindow();
  const state = {
    settings: { language: 'en' },
    chatItems: [],
    activeTurnTimelineId: 'turn-consult',
    turnTimeline: assistantDoneSettledRows(),
  };
  const added = win.PinvouBridgeMessages.addModelServiceErrorNotice(
    { model_recovery: consultReceipt('waiting', 3) }, state,
    (text, meta) => state.chatItems.push({ type: 'system', text, ...meta }), false,
  );
  assert.equal(added, true,
    'the closure-consult suppression consumes the replay like the native lane (no generic fallback)');
  assert.equal(recoveryCards(state.chatItems).length, 0,
    'the 6-arg closure consult must refuse the re-open: no retrying card');

  // End-to-end through the real tauri listener (push-then-consult): the
  // non-regressive replay is still recorded — the just-pushed self-row cannot
  // flip the analyzer's closed verdict open — and the consult alone refuses
  // the card.
  const listenerState = {
    settings: { language: 'en' },
    chatItems: [],
    messages: [],
    modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
    sessions: [{ id: 's1' }],
    activeSessionId: 's1',
    activeTurnTimelineId: 'turn-consult',
    turnTimeline: assistantDoneSettledRows(),
    artifacts: [],
    turnUsageDirty: {},
    tokens: { input: 0, max: 0 },
  };
  const listeners = bootTauriChatEventsListener(listenerState);
  const rowsBefore = listenerState.turnTimeline.length;
  listeners['chat:transient_error']({
    event: 'chat:transient_error',
    payload: {
      session_id: 's1',
      error: 'Provider timeout: consult replay',
      model_recovery: consultReceipt('waiting', 3),
    },
  });
  assert.equal(listenerState.turnTimeline.length, rowsBefore + 1,
    'the non-regressive replay is still recorded (push-then-consult ordering intact)');
  assert.equal(listenerState.turnTimeline.at(-1)?.model_recovery?.attempt, 3,
    'the recorded row is the replay receipt itself, nothing else changed');
  assert.equal(recoveryCards(listenerState.chatItems).length, 0,
    'no phantom retrying card through the listener: only the closure consult can refuse this shape');
  const fallback = listenerState.chatItems.filter(item => item.turnErrorNotice
    && String(item.text).includes('Provider timeout: consult replay'));
  assert.equal(fallback.length, 0,
    'the consult suppression stays silent like the native lane (no generic error notice)');
});

test('a numeric-turn_id settled prior is still seen by the regressive-wait guard on classic lanes', () => {
  // A16 P3-1 gap-fill pin. The guard compared row.turn_id !== turnId with an
  // already-String()-normalized owning id, so a persisted row whose turn_id
  // is a NUMBER equal to the owning string (hand-edited session JSON /
  // backend writer bug) failed the strict compare, was skipped, and a late
  // regressive waiting replay of that hidden settled lineage passed the
  // guard. The analyzer normalizes ids with String() (model-recovery.js
  // applyEvent), so the consult still contained the blast radius — but the
  // regressive row entered the timeline and the generic fallback was
  // silently swallowed. The guard must normalize the row id the same way.
  // RED before the normalize fix on every discriminating assert below.
  const tNum = Date.now() - 150_000;
  const numericReceipt = (state, attempt) => ({
    state, attempt, max_attempts: 10, next_retry_at_ms: tNum + 120_000, operation_id: 'numeric-op',
  });
  const numericTurnRows = () => [
    { event: 'user_start', turn_id: 42, timestamp: tNum },
    { event: 'model_recovery', turn_id: 42, timestamp: tNum + 1, model_recovery: numericReceipt('interrupted', 4) },
    { event: 'assistant_done', turn_id: 42, timestamp: tNum + 2, status: 'Completed' },
  ];

  // Recorder on the shared static surface: the numeric prior must still
  // classify the replay as regressive and refuse the push.
  const win = bootClassicWindow();
  const recState = { activeTurnTimelineId: '42', turnTimeline: numericTurnRows() };
  const rowsBefore = recState.turnTimeline.length;
  const recorded = win.PinvouBridgeShared.recordModelRecoveryTimeline(
    recState, null, numericReceipt('waiting', 4),
  );
  assert.equal(recorded, null,
    'a regressive waiting replay must be refused even when the settled prior carries a numeric turn_id');
  assert.equal(recState.turnTimeline.length, rowsBefore,
    'the poisoned replay row must not enter the turn timeline');

  // Notice layer: the guard (not the analyzer consult) must return false so
  // the listener generic error-notice fallback runs.
  const state = {
    settings: { language: 'en' },
    chatItems: [],
    activeTurnTimelineId: '42',
    turnTimeline: numericTurnRows(),
  };
  const added = win.PinvouBridgeMessages.addModelServiceErrorNotice(
    { model_recovery: numericReceipt('waiting', 4) }, state,
    (text, meta) => state.chatItems.push({ type: 'system', text, ...meta }), false,
  );
  assert.equal(added, false,
    'the numeric-prior replay must fall through to the generic fallback via the regressive guard');
  assert.equal(recoveryCards(state.chatItems).length, 0,
    'the settled lineage must not re-open a retrying card regardless of turn_id type');

  // End-to-end through the real tauri listener: timeline unchanged, no card,
  // and the generic fallback surfaces the error (guard verdict, not the
  // silent consult verdict).
  const listenerState = {
    settings: { language: 'en' },
    chatItems: [],
    messages: [],
    modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
    sessions: [{ id: 's1' }],
    activeSessionId: 's1',
    activeTurnTimelineId: '42',
    turnTimeline: numericTurnRows(),
    artifacts: [],
    turnUsageDirty: {},
    tokens: { input: 0, max: 0 },
  };
  const listeners = bootTauriChatEventsListener(listenerState);
  listeners['chat:transient_error']({
    event: 'chat:transient_error',
    payload: {
      session_id: 's1',
      error: 'Provider timeout: numeric prior',
      model_recovery: numericReceipt('waiting', 4),
    },
  });
  assert.equal(listenerState.turnTimeline.length, rowsBefore,
    'the regressive replay must not enter the turn timeline through the listener');
  assert.equal(recoveryCards(listenerState.chatItems).length, 0,
    'no phantom retrying card through the listener');
  const fallback = listenerState.chatItems.filter(item => item.turnErrorNotice
    && String(item.text).includes('Provider timeout: numeric prior'));
  assert.equal(fallback.length, 1,
    'the generic error-notice fallback still surfaces the error (guard path, not the silent consult path)');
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
  // hasOpLessDeadlineContinuity rides the same guard: the native op-less
  // collapse gate is a documented byte-faithful port of the bridge twin
  // (code-native-lane.js), so deadline-parsing drift between the two must
  // fail this test exactly like the regressive-wait port would.
  for (const name of ['isRegressiveForegroundWaitingRow', 'stringOrNull', 'numberOrNull', 'hasOpLessDeadlineContinuity']) {
    assert.equal(
      normalize(extract(sharedSrc, name, '  ')),
      normalize(extract(nativeSrc, name, '')),
      name + ' must stay byte-faithful to code-native-lane.js (indentation aside)',
    );
  }
});

test('round-35 P2-8 classic parity: a strictly newer attempt consult reopens a cancelled/stopped child lineage', () => {
  // Classic twin of the round-35 native P2-8 fix: the shared closure consult
  // (bridge-messages.js 6-arg upsert → model-recovery.js isReceiptClosed)
  // used to treat the saved cancelled/stopped closure as final, suppressing
  // the forwarder's legitimate attempt-3 rewait of the same operation after a
  // reload. The child receipt is never recorded by the frontend recorder
  // (foreground rows only), so the consult analyzes the saved closure without
  // the new row — exactly the query-path shape. Stale replays (same/lower
  // attempt) and episode-final lineages (recovered/interrupted) stay
  // rejected, and the agent_terminal query rule keeps its pinned stricter
  // behavior (recovery_review_gaps Finding 7).
  const tReopen35 = Date.now() - 90_000;
  const childReceipt = (attempt, state) => ({
    agent_id: 'child-parity-35', operation_id: 'op-parity-35', state,
    attempt, max_attempts: 10,
    next_retry_at_ms: state === 'waiting' ? tReopen35 + 120_000 : null,
  });
  const childRows = terminalState => [
    { turn_id: 'agent:child-parity-35', event: 'model_recovery', timestamp: tReopen35, model_recovery: childReceipt(2, 'waiting') },
    { turn_id: 'agent:child-parity-35', event: 'model_recovery', timestamp: tReopen35 + 1, model_recovery: childReceipt(2, terminalState) },
  ];
  for (const terminalState of ['stopped', 'cancelled']) {
    const listenerState = {
      settings: { language: 'en' },
      chatItems: [],
      messages: [],
      modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
      sessions: [{ id: 's1' }],
      activeSessionId: 's1',
      activeTurnTimelineId: 'agent:child-parity-35',
      turnTimeline: childRows(terminalState),
      artifacts: [],
      turnUsageDirty: {},
      tokens: { input: 0, max: 0 },
    };
    const listeners = bootTauriChatEventsListener(listenerState);
    listeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 's1',
        error: 'Provider timeout: reopen',
        model_recovery: childReceipt(3, 'waiting'),
      },
    });
    assert.equal(recoveryCards(listenerState.chatItems).length, 1,
      `${terminalState}: the forwarder's attempt-3 rewait shows its card through the classic listener`);
    assert.equal(recoveryCards(listenerState.chatItems)[0].modelRecovery.attempt, 3,
      `${terminalState}: the card carries the newer attempt`);

    // Stale control: the same-attempt replay stays suppressed on the classic
    // lane (no card; the consult consumes the replay silently like the
    // native lane).
    const staleState = {
      settings: { language: 'en' },
      chatItems: [],
      messages: [],
      modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
      sessions: [{ id: 's1' }],
      activeSessionId: 's1',
      activeTurnTimelineId: 'agent:child-parity-35',
      turnTimeline: childRows(terminalState),
      artifacts: [],
      turnUsageDirty: {},
      tokens: { input: 0, max: 0 },
    };
    const staleListeners = bootTauriChatEventsListener(staleState);
    staleListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 's1',
        error: 'Provider timeout: stale replay',
        model_recovery: childReceipt(2, 'waiting'),
      },
    });
    assert.equal(recoveryCards(staleState.chatItems).length, 0,
      `${terminalState}: the same-attempt replay stays rejected on the classic lane`);
  }
  for (const finalState of ['recovered', 'interrupted']) {
    const finalListenerState = {
      settings: { language: 'en' },
      chatItems: [],
      messages: [],
      modeState: { mode: 'auto', multiAgent: false, askOnGuardrail: true },
      sessions: [{ id: 's1' }],
      activeSessionId: 's1',
      activeTurnTimelineId: 'agent:child-parity-35',
      turnTimeline: childRows(finalState),
      artifacts: [],
      turnUsageDirty: {},
      tokens: { input: 0, max: 0 },
    };
    const finalListeners = bootTauriChatEventsListener(finalListenerState);
    finalListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 's1',
        error: 'Provider timeout: final lineage',
        model_recovery: childReceipt(3, 'waiting'),
      },
    });
    assert.equal(recoveryCards(finalListenerState.chatItems).length, 0,
      `${finalState}: an episode-final lineage stays closed on the classic lane`);
  }
});

test('rejected rewind/undo invoke disarms the authoritative-reload mark (source tripwire)', () => {
  // A16 P3-5 structural pin (same disclosed source-text tripwire class as the
  // CodexAcpView pin in recovery_review_gaps.test.mjs — the React component
  // closure is not reachable from this classic-script vm harness). The
  // arm-before-mutation ordering is the correct fail-safe for a switch-away
  // mid-rewind, but a REJECTED invoke leaves the flag armed: nothing was
  // truncated, so the next loadSession must not hydrate authoritatively and
  // drop live-only lane extras. Each mutation invoke must disarm exactly on
  // its rejection path and rethrow so the error still surfaces.
  const source = readSrc('src/features/codex/CodexAcpView.jsx');
  const helperStart = source.indexOf('function disarmNativeLaneAuthoritativeReload(sessionId)');
  assert.ok(helperStart >= 0, 'the disarm helper exists next to guardedReload');
  const helperGuard = source.indexOf('if (!nativeSessionIdsRef.current.has(sessionId)) return;', helperStart);
  const helperClear = source.indexOf('lane.needsAuthoritativeReload = false;', helperStart);
  assert.ok(helperGuard > helperStart && helperClear > helperGuard,
    'the disarm helper mirrors the arm contract: native lanes only, clears the flag field');
  // A4 P3-1 ownership plumbing: the disarm may only clear an arming this
  // flow created, so the helper must read the captured record, select its
  // token only on a sessionId match, and clear through that token — replacing
  // the selection with a null pass-through would silently disarm a foreign
  // flow's arming. Text-scanned like the rest of this tripwire (no VM
  // function extraction, so there is no extraction set to keep in sync).
  const helperBody = source.slice(helperStart, source.indexOf('function guardedReload', helperStart));
  const recordAt = helperBody.indexOf('const record = rewindArmTokenRef.current;');
  const tokenAt = helperBody.indexOf('const token = record && record.sessionId === sessionId ? record.token : null;');
  const tokenClearAt = helperBody.indexOf('if (!clearNativeLaneAuthoritativeReload(lane, token)) return;');
  assert.ok(recordAt >= 0 && tokenAt > recordAt && tokenClearAt > tokenAt,
    'the disarm helper reads the captured arming record, selects the token only on a sessionId match, and clears through it');
  const captureCount = source.split('rewindArmTokenRef.current = { sessionId, token: armToken };').length - 1;
  assert.equal(captureCount, 2,
    'both mutation flows capture the arm call\'s returned token (rewind + undo)');
  const disarmCount = source.split('disarmNativeLaneAuthoritativeReload(sessionId);').length - 1;
  assert.equal(disarmCount, 2,
    'the disarm runs exactly on the two invoke rejection paths (rewind + undo)');

  const rewindStart = source.indexOf('async function confirmRewind()');
  const undoStart = source.indexOf('async function confirmRewindUndo()');
  const nextFn = source.indexOf('async function resyncAcpSessionAfterGap(');
  assert.ok(rewindStart >= 0 && undoStart > rewindStart && nextFn > undoStart,
    'both mutation functions stay sliceable for this tripwire');
  const rewindBody = source.slice(rewindStart, undoStart);
  const undoBody = source.slice(undoStart, nextFn);
  for (const [name, body, invokeMarker] of [
    ['confirmRewind', rewindBody, "await invoke('rewind_to_turn'"],
    ['confirmRewindUndo', undoBody, "await invoke('undo_last_rewind'"],
  ]) {
    const armAt = body.indexOf('const armToken = markNativeLaneAuthoritativeReload(getNativeLane(sessionId));');
    const captureAt = body.indexOf('rewindArmTokenRef.current = { sessionId, token: armToken };');
    const invokeAt = body.indexOf(invokeMarker);
    const disarmAt = body.indexOf('disarmNativeLaneAuthoritativeReload(sessionId);');
    const rethrowAt = body.indexOf('throw invokeError;');
    assert.ok(armAt >= 0 && captureAt > armAt,
      name + ' captures the arm call\'s returned token after arming (A4 P3-1 ownership)');
    assert.ok(invokeAt > captureAt,
      name + ' keeps the arm-before-mutation ordering (fail-safe for a mid-flight switch-away)');
    assert.ok(disarmAt > invokeAt && rethrowAt > disarmAt,
      name + ' disarms only after the rejected invoke and rethrows so the error still surfaces');
    assert.equal(body.split('disarmNativeLaneAuthoritativeReload(sessionId);').length - 1, 1,
      name + ' never disarms on the success path');
  }
});
