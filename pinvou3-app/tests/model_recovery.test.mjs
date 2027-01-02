import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import './helpers/i18n-all.js';
import * as modelRecovery from '../src/features/conversation/model-recovery.js';
import {
  isActiveChildRecoveryNotice,
  recoveryNotice,
  restoreChildRecoveryNotices,
  upsertRecoveryNotice,
  settleRecoveryNotices,
  sameRecoveryReceiptIdentity,
  analyzeRecoveryTimeline,
  filterUnclosedRecoveryItems,
  isRecoveryNoticeClosedInTimeline,
  recoveryAgentId,
} from '../src/features/conversation/model-recovery.js';
import { conversationItemsForMode } from '../src/features/conversation/deepseek-conversation.js';
import * as nativeLaneModule from '../src/features/codex/code-native-lane.js';
import {
  appendLocalUserMessage,
  applyNativeChatEvent,
  createNativeLane,
  hydrateNativeLane,
  loadNativeSessionLaneSnapshot,
  removeLocalUserMessage,
} from '../src/features/codex/code-native-lane.js';

const userRow = text => ({ role: 'user', content: [{ type: 'text', text }] });

const now = Date.now();
const nextRetry = new Date(now + 60_000);
const base = { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: nextRetry.getTime(), operation_id: 'operation-1' };
for (const [language, locale, word, unknown, interruptedText] of [
  ['zh-Hans', 'zh-CN', '限流', '未知', '自动限流恢复已结束（已尝试 2/20 次）。记录的重试时间为 未知。'],
  ['en', 'en-US', 'rate limited', 'unknown', 'Automatic rate-limit recovery ended after 2/20 attempts. Reported retry time is unknown.'],
  ['ja', 'ja-JP', 'レート制限', '不明', 'レート制限からの自動復旧は終了しました（2/20 回試行）。通知された再試行時刻は 不明 です。'],
]) {
  const notice = recoveryNotice(base, language);
  assert.ok(notice.includes(word), notice);
  assert.ok(notice.includes('2/20'), notice);
  assert.ok(notice.includes(nextRetry.toLocaleString(locale)), notice);
  for (const next_retry_at_ms of [null, now - 60_000, now, 'invalid', Number.MAX_VALUE]) {
    const unavailable = recoveryNotice({ ...base, next_retry_at_ms }, language);
    assert.ok(unavailable.includes(unknown), unavailable);
  }
  const interrupted = { ...base, state: 'interrupted', next_retry_at_ms: null };
  // The transport receipt comes before the application knows whether it could
  // save a checkpoint. The same receipt can precede a failed terminal.
  const notices = [];
  upsertRecoveryNotice(interrupted, notices, (text, meta) => notices.push({ text, ...meta }), language);
  assert.equal(notices[0].text, interruptedText);
  settleRecoveryNotices(notices, 'Failed', 'checkpoint write failed', language);
  assert.equal(notices[0].text, interruptedText);
  assert.equal(recoveryNotice({ ...base, state: 'recovered' }, language), '');
  assert.ok(recoveryNotice({ ...base, agent_id: 'detached-child' }, language).includes(word));
  assert.ok(!/Use Stop|可点击停止|「停止」/.test(recoveryNotice({ ...base, agent_id: 'detached-child' }, language)));
}
const items = [];
const add = (text, extra) => items.push({ text, ...extra });
upsertRecoveryNotice(base, items, add, 'en');
upsertRecoveryNotice({ ...base, attempt: 3 }, items, add, 'en');
assert.equal(items.length, 1);
assert.ok(items[0].text.includes('3/20'));
upsertRecoveryNotice({ ...base, agent_id: 'child-1' }, items, add, 'en');
assert.equal(items.length, 2);
upsertRecoveryNotice({ ...base, state: 'recovered' }, items, add, 'en');
assert.equal(items[0].legacyConversationOnly, true);
assert.notEqual(items[1].legacyConversationOnly, true);
assert.equal(upsertRecoveryNotice({ ...base, state: 'unexpected' }, items, add, 'en'), false);
console.log('model recovery UI: ok');

// Supported Safari 14 has no Array.findLast; recovery must still render.
const legacy = [];
Object.defineProperty(legacy, 'findLast', { value: undefined });
upsertRecoveryNotice(base, legacy, (text, extra) => { legacy.push({ text, ...extra }); }, 'en');
settleRecoveryNotices(legacy, 'Interrupted', null, 'en');
assert.equal(legacy[0].modelRecovery.state, 'cancelled');
assert.ok(!legacy[0].text.includes('Next attempt'));
assert.ok(recoveryNotice({ ...base, agent_id: '$&' }, 'en').includes('Subtask $&:'));

const children = [];
const addChild = (text, extra) => children.push({ text, ...extra });
upsertRecoveryNotice({ ...base, agent_id: 'child-a' }, children, addChild, 'en');
upsertRecoveryNotice({ ...base, agent_id: 'child-b' }, children, addChild, 'en');
upsertRecoveryNotice({ ...base, agent_id: 'child-a', state: 'cancelled', next_retry_at_ms: null }, children, addChild, 'en');
assert.equal(children[0].modelRecovery.state, 'cancelled');
assert.equal(children[1].modelRecovery.state, 'waiting');
assert.ok(!children[0].text.includes('Next attempt'));

// A detached child may have no new event throughout a long Retry-After.
// Finishing the root must retain that child's last truthful live observation.
settleRecoveryNotices(children, 'Completed', null, 'en');
assert.equal(children[1].modelRecovery.state, 'waiting');
assert.ok(conversationItemsForMode(children).includes(children[1]));
assert.deepEqual(children.filter(isActiveChildRecoveryNotice), [children[1]]);
assert.equal(isActiveChildRecoveryNotice({ turnErrorNotice: true, modelRecovery: base }), false);
assert.equal(isActiveChildRecoveryNotice({ turnErrorNotice: true }), false);
upsertRecoveryNotice({ ...base, agent_id: 'child-b', state: 'recovered' }, children, addChild, 'en');
assert.ok(!conversationItemsForMode(children).includes(children[1]));
assert.deepEqual(children.filter(isActiveChildRecoveryNotice), []);

const endedChild = { ...base, agent_id: 'child-c', state: 'stopped', next_retry_at_ms: null };
const childStopCopy = {
  en: 'Rate-limit waiting ended.',
  zh: '\u9650\u6d41\u7b49\u5f85\u5df2\u7ed3\u675f\u3002',
  ja: '\u30ec\u30fc\u30c8\u5236\u9650\u306e\u5f85\u6a5f\u304c\u7d42\u4e86\u3057\u307e\u3057\u305f\u3002',
};
for (const [language, copy] of Object.entries(childStopCopy)) {
  const live = [{ modelRecovery: { ...base, agent_id: endedChild.agent_id } }];
  const previous = live.map(item => ({ ...item }));
  upsertRecoveryNotice(endedChild, live, () => assert.fail('replace the matching live notice'), language);
  const [restored] = restoreChildRecoveryNotices(previous, live);
  assert.equal(restored.modelRecovery.state, 'stopped');
  assert.ok(restored.text.endsWith(copy), restored.text);
  assert.equal(isActiveChildRecoveryNotice(restored), false);
}
assert.ok(recoveryNotice({ ...endedChild, agent_id: null }, 'en').includes('See this turn'));

// Both classic hosts call the shared live-item filter during transcript hydration.
const sharedSource = fs.readFileSync(new URL('../src/shared/bridge-shared-helpers.js', import.meta.url), 'utf8');
const hydrationWindow = { PinvouModelRecovery: modelRecovery };
vm.runInNewContext(sharedSource, { window: hydrationWindow, globalThis: hydrationWindow });
const waitingSystemNotice = { type: 'system', turnErrorNotice: true, modelRecovery: { ...base, agent_id: 'child-c' } };
for (const lane of ['web', 'tauriMain']) {
  const shared = hydrationWindow.PinvouBridgeShared.create(lane, { state: { messages: [], chatItems: [] } });
  assert.equal(shared.liveChatItemKeptForHydration(waitingSystemNotice), true, lane);
  assert.equal(shared.liveChatItemKeptForHydration({ type: 'system', turnErrorNotice: true, modelRecovery: base }), false, lane);
  const replay = { itemIdSeq: { value: 12 }, toolMeta: { value: {} }, rebuildToolMeta() {}, sweepUnsettledTools() {}, emitPersonaAt() {} };
  shared.rerenderFromMessagesCore(replay, { keepItemIdSequence: true });
  assert.equal(replay.itemIdSeq.value, 12, lane);
  shared.rerenderFromMessagesCore(replay);
  assert.equal(replay.itemIdSeq.value, 0, lane);
}

// Shared bridge recorder (web/tauri chat-events parity) produces the persisted
// model_recovery row shape with ts and never records child receipts.
{
  const state = { activeTurnTimelineId: 'turn-bridge', turnTimeline: [] };
  const recorded = hydrationWindow.PinvouBridgeShared.recordModelRecoveryTimeline(state, null, base);
  assert.ok(recorded);
  assert.equal(recorded.turn_id, 'turn-bridge');
  assert.equal(recorded.event, 'model_recovery');
  assert.equal(recorded.model_recovery, base);
  assert.equal(recorded.ts, new Date(recorded.timestamp).toISOString());
  assert.equal(state.turnTimeline.length, 1);
  assert.equal(state.turnTimeline[0].turn_id, 'turn-bridge');
  assert.equal(
    hydrationWindow.PinvouBridgeShared.recordModelRecoveryTimeline(state, null, { ...base, agent_id: 'child-r' }),
    null,
  );
  assert.equal(state.turnTimeline.length, 1, 'child receipts stay off the foreground timeline');
  // Agent presence mirrors the analyzer's recoveryAgentId semantics:
  // agent_id 0 is a real id, so it routes as a child, not as a foreground
  // receipt (a truthy check would put it on the foreground timeline).
  assert.equal(
    hydrationWindow.PinvouBridgeShared.recordModelRecoveryTimeline(state, null, { ...base, agent_id: 0 }),
    null,
  );
  assert.equal(state.turnTimeline.length, 1, 'agent_id 0 routes as a child');
  const emptyAgentRecord = hydrationWindow.PinvouBridgeShared.recordModelRecoveryTimeline(
    { activeTurnTimelineId: 'turn-empty-agent', turnTimeline: [] }, null, { ...base, agent_id: '' },
  );
  assert.ok(emptyAgentRecord, 'an empty-string agent_id is no agent: the receipt routes as foreground');
  const openState = { activeTurnTimelineId: null, turnTimeline: [] };
  const fromOpen = hydrationWindow.PinvouBridgeShared.recordModelRecoveryTimeline(
    openState, { turn_id: 'turn-open', ui_turn_index: 2 }, base,
  );
  assert.equal(fromOpen.turn_id, 'turn-open');
  assert.equal(hydrationWindow.PinvouBridgeShared.recordModelRecoveryTimeline({ turnTimeline: [] }, null, base), null);
  for (const relative of ['src/platform/tauri/bridge/chat-events.js', 'src/platform/web/bridge.js']) {
    const source = fs.readFileSync(new URL(`../${relative}`, import.meta.url), 'utf8');
    assert.match(source, /recordModelRecoveryTimeline\s*\(/, `${relative} must use the shared recorder`);
    assert.doesNotMatch(source, /event\s*:\s*["']model_recovery["']/, `${relative} must not carry an inline recorder`);
  }
  for (const relative of ['src/platform/tauri/bridge/sessions.js', 'src/platform/web/bridge.js']) {
    const source = fs.readFileSync(new URL(`../${relative}`, import.meta.url), 'utf8');
    assert.match(source, /PinvouModelRecovery\?\.filterUnclosedRecoveryItems\?\.\(/,
      `${relative} cached restore must invoke filterUnclosedRecoveryItems (behavior covered by session_nav_race suites)`);
  }
}

// Receipt identity: operation_id never falls back to attempt when only one side
// has it; missing operation_id falls back to strict turn_id + agent (+ attempt for foreground).
{
  assert.equal(sameRecoveryReceiptIdentity(base, { ...base, attempt: 9 }), true);
  assert.equal(sameRecoveryReceiptIdentity(base, { ...base, operation_id: 'operation-2' }), false);
  assert.equal(sameRecoveryReceiptIdentity(base, { ...base, agent_id: 'other-agent' }), false);
  const noOp = { state: 'waiting', attempt: 2, max_attempts: 20 };
  assert.equal(sameRecoveryReceiptIdentity(base, noOp), false, 'one-sided operation_id must not match by attempt');
  assert.equal(sameRecoveryReceiptIdentity(noOp, base), false, 'symmetric one-sided operation_id rejection');
  assert.equal(sameRecoveryReceiptIdentity(noOp, { ...noOp }), true);
  assert.equal(sameRecoveryReceiptIdentity(noOp, { ...noOp, attempt: 3 }), false);
  assert.equal(sameRecoveryReceiptIdentity(noOp, { ...noOp, max_attempts: 30 }), false);
  assert.equal(sameRecoveryReceiptIdentity({ ...noOp, turn_id: 'turn-a' }, { ...noOp, turn_id: 'turn-b' }), false,
    'missing operation_id on different turns must not merge');
  assert.equal(sameRecoveryReceiptIdentity({ ...noOp, turn_id: 'turn-a' }, { ...noOp, turn_id: 'turn-a' }), true);
  assert.equal(sameRecoveryReceiptIdentity(noOp, { ...noOp, turn_id: 'turn-b' }), false,
    'turn_id mismatch fails even when one side omits turn_id so fallback identity stays transitive');

  // Timeline closure: foreground assistant_done closes foreground waits only;
  // child waits close via their own non-waiting receipt or model_recovery_terminal.
  const t0 = Date.now() - 60_000;
  const fgOpen = { ...noOp, operation_id: 'fg-open' };
  const fgDone = { ...noOp, operation_id: 'fg-done' };
  const childOpen = { ...noOp, agent_id: 'child-open', operation_id: 'child-open-op' };
  const childStop = { ...noOp, agent_id: 'child-stop', operation_id: 'child-stop-op' };
  const timeline = [
    { event: 'user_start', turn_id: 'turn-1', timestamp: t0 },
    { event: 'model_recovery', turn_id: 'turn-1', timestamp: t0 + 1, model_recovery: fgOpen },
    { event: 'model_recovery', turn_id: 'turn-1', timestamp: t0 + 2, model_recovery: fgDone },
    { event: 'model_recovery', turn_id: 'agent:child-open', timestamp: t0 + 3, model_recovery: childOpen },
    { event: 'model_recovery', turn_id: 'agent:child-stop', timestamp: t0 + 4, model_recovery: childStop },
    { event: 'assistant_done', turn_id: 'turn-1', timestamp: t0 + 5, status: 'Completed' },
    { event: 'model_recovery', turn_id: 'agent:child-stop', timestamp: t0 + 6, model_recovery: { ...childStop, state: 'stopped' } },
  ];
  const analysis = analyzeRecoveryTimeline(timeline);
  assert.equal(analysis.isReceiptClosed(fgOpen), true);
  assert.equal(analysis.isReceiptClosed(fgDone), true);
  assert.equal(analysis.isReceiptClosed(childOpen), false, 'root assistant_done never closes child waits');
  assert.equal(analysis.isReceiptClosed(childStop), true, 'child stopped receipt closes its own wait');
  assert.deepEqual(analysis.waitingForegroundEntries(), [], 'foreground waits closed by assistant_done are not reloadable');
  assert.deepEqual(analysis.waitingForegroundReceipts(), []);

  const openTimeline = [
    { event: 'user_start', turn_id: 'turn-live', timestamp: t0 },
    { event: 'model_recovery', turn_id: 'turn-live', timestamp: t0 + 1, model_recovery: fgOpen },
  ];
  const openAnalysis = analyzeRecoveryTimeline(openTimeline);
  const entries = openAnalysis.waitingForegroundEntries();
  assert.equal(entries.length, 1);
  assert.equal(entries[0].turnId, 'turn-live', 'unclosed foreground entries expose their timing turn_id');
  assert.equal(entries[0].receipt.operation_id, 'fg-open');
  assert.deepEqual(openAnalysis.waitingForegroundReceipts(), [fgOpen]);

  const items = [
    { type: 'system', turnErrorNotice: true, modelRecovery: fgOpen },
    { type: 'system', turnErrorNotice: true, modelRecovery: { ...fgDone, operation_id: 'fg-done' } },
    { type: 'system', turnErrorNotice: true, modelRecovery: childOpen },
    { type: 'system', turnErrorNotice: true, modelRecovery: childStop },
    { type: 'system', turnErrorNotice: true, modelRecovery: { ...fgOpen, operation_id: 'fg-cancelled', state: 'cancelled' } },
  ];
  const mixedTimeline = [
    { event: 'user_start', turn_id: 'turn-1', timestamp: t0 },
    { event: 'model_recovery', turn_id: 'turn-1', timestamp: t0 + 1, model_recovery: items[0].modelRecovery },
    { event: 'model_recovery', turn_id: 'turn-1', timestamp: t0 + 2, model_recovery: items[1].modelRecovery },
    { event: 'assistant_done', turn_id: 'turn-1', timestamp: t0 + 3, status: 'Completed' },
    { event: 'model_recovery', turn_id: 'agent:child-open', timestamp: t0 + 4, model_recovery: childOpen },
    { event: 'model_recovery', turn_id: 'agent:child-stop', timestamp: t0 + 5, model_recovery: childStop },
    { event: 'model_recovery_terminal', turn_id: 'agent:child-stop', timestamp: t0 + 6, agent_id: 'child-stop' },
  ];
  const filtered = filterUnclosedRecoveryItems(items, mixedTimeline);
  assert.deepEqual(filtered.map(item => item.modelRecovery.operation_id), ['child-open-op'],
    'shared filter keeps only active receipts still open in timeline (child closed by terminal dropped)');
  assert.equal(isRecoveryNoticeClosedInTimeline(childOpen, mixedTimeline), false);
  assert.equal(isRecoveryNoticeClosedInTimeline(childOpen, analyzeRecoveryTimeline(mixedTimeline)), false);
  assert.equal(isRecoveryNoticeClosedInTimeline(items[1].modelRecovery, mixedTimeline), true);

  // Authority reconcile commitReconciledWorkingSet uses the same closure filter.
  for (const cluster of ['web', 'tauriMain']) {
    const state = {
      messages: [],
      chatItems: [items[0], items[1], items[2], items[4]],
      artifacts: [],
      turnTimeline: mixedTimeline,
    };
    const shared = hydrationWindow.PinvouBridgeShared.create(cluster, {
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
    shared.commitReconciledWorkingSet('s-reconcile', {}, { messages: [], artifacts: [] });
    assert.equal(state.chatItems.some(item => item.modelRecovery?.operation_id === 'fg-open'), false,
      `${cluster} reconcile drops cached foreground wait closed by assistant_done`);
    assert.equal(state.chatItems.filter(item => item.modelRecovery?.operation_id === 'child-open-op').length, 1,
      `${cluster} reconcile retains child wait still open in timeline`);
  }
}

// Closed-notice reopen guard (live upsert no-match path): across hydration the
// item layer loses an episode's finality (hidden recovered/interrupted items are
// not preserved), so a stale/replayed op-bearing waiting receipt for a lineage
// the authoritative timeline already settled must not re-open as a visible card
// when the caller supplies the merged timeline (or a precomputed analysis).
// Mirrors the hydrate-boundary ordering probe: waiting op a1 -> Completed ->
// fetched interrupted a4 -> late live waiting a4.
{
  const tReopen = Date.now() - 120_000;
  const reopenReceipt = (state, attempt) => ({
    state, attempt, max_attempts: 10, next_retry_at_ms: tReopen + 120_000, operation_id: 'reopen-op',
  });
  const closedLineage = [
    { event: 'user_start', turn_id: 'turn-reopen', timestamp: tReopen },
    { event: 'model_recovery', turn_id: 'turn-reopen', timestamp: tReopen + 1, model_recovery: reopenReceipt('waiting', 1) },
    { event: 'assistant_done', turn_id: 'turn-reopen', timestamp: tReopen + 2, status: 'Completed' },
    { event: 'model_recovery', turn_id: 'turn-reopen', timestamp: tReopen + 3, model_recovery: reopenReceipt('interrupted', 4) },
  ];
  const lateWait = reopenReceipt('waiting', 4);
  assert.equal(isRecoveryNoticeClosedInTimeline(lateWait, closedLineage, null), true,
    'precondition: the analyzer already marks the late same-op wait closed');
  const upsert = (receipt, timeline) => {
    const created = [];
    upsertRecoveryNotice(receipt, [], (text, meta) => created.push({ text, ...meta }), 'en', null, timeline);
    return created;
  };
  const reopened = upsert(lateWait, closedLineage);
  assert.equal(reopened.length, 0, 'a closed lineage must not re-open as a visible card');

  // Fail-open controls: a brand-new lineage and a precomputed analysis must
  // keep creating; the historical 5-argument call shape (closure timeline not
  // supplied) stays byte-for-byte compatible with the current callers.
  const freshOp = { ...lateWait, operation_id: 'fresh-open-op' };
  assert.equal(upsert(freshOp, closedLineage).length, 1, 'new lineages stay fail-open under the closure consult');
  assert.equal(upsert(lateWait, analyzeRecoveryTimeline(closedLineage)).length, 0,
    'a precomputed analysis works the same as the raw timeline');
  const noClosureCreated = [];
  upsertRecoveryNotice(lateWait, [], (text, meta) => noClosureCreated.push({ text, ...meta }), 'en');
  assert.equal(noClosureCreated.length, 1,
    'without closure info the upsert keeps its legacy create behavior (current caller shape)');
}

// da46c1112 guard: the hydration clone-key builder stays ONE shared function
// feeding both call sites (mapLocalTurnIdsToFetched → estimateClockOffsetMs and
// the preserve-live echo gate), and its byte-match key format stays consistent
// with the consumer-side lookups — drift on either side would silently
// un-exclude hydration clones (fake clock anchors / poisoned termination
// evidence).
{
  const laneSource = fs.readFileSync(new URL('../src/features/codex/code-native-lane.js', import.meta.url), 'utf8');
  assert.equal((laneSource.match(/=\s*fetchedCloneEventKeySet\(/g) || []).length, 2,
    'both clone-key call sites must build through the one shared helper');
  assert.doesNotMatch(laneSource, /const fetchedCloneEventKeys = new Set\(\)/,
    'no inline duplicate builder may return (the drift da46c1112 removed)');
  const extractFunction = name => {
    const match = laneSource.match(new RegExp(`function ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n\\}`));
    assert.ok(match, `${name} must stay extractable for this guard pin`);
    return match[0];
  };
  const sandbox = {};
  vm.runInNewContext(`${extractFunction('fetchedCloneEventKeySet')}\n${extractFunction('estimateClockOffsetMs')}`, sandbox);
  // Key semantics of the shared builder: `event:turn_id:Number(timestamp) || 0`,
  // numeric-string and number timestamps share one key, rows without turn_id
  // are skipped.
  const keys = sandbox.fetchedCloneEventKeySet([
    { event: 'assistant_done', turn_id: 'T9', timestamp: 1700000000000 },
    { event: 'assistant_done', turn_id: 'T9', timestamp: '1700000000000' },
    { event: 'model_recovery', turn_id: 'T9' },
    { event: 'user_start', turn_id: null, timestamp: 5 },
    { event: 'user_start', turn_id: 'ui_1', timestamp: 'not-a-number' },
  ]);
  assert.equal(keys.size, 3);
  assert.equal(keys.has('assistant_done:T9:1700000000000'), true);
  assert.equal(keys.has('model_recovery:T9:0'), true);
  assert.equal(keys.has('user_start:ui_1:0'), true);
  // estimateClockOffsetMs consumer: a prior start byte-matching a fetched row
  // (keys built by the same shared helper) is a verbatim hydration clone and
  // must not anchor the clock offset; the same start carrying its own client
  // timestamp is a real anchor.
  const fetchedTimeline = [{ event: 'user_start', turn_id: 'T9', timestamp: 1700000000000 }];
  const cloneAnchors = sandbox.estimateClockOffsetMs(
    new Map(),
    [{ event: 'user_start', turn_id: 'T9', timestamp: 1700000000000 }],
    fetchedTimeline,
    sandbox.fetchedCloneEventKeySet(fetchedTimeline),
  );
  assert.equal(cloneAnchors.anchored, false,
    'a verbatim clone start must not pair with its fetched twin as a 0-delta anchor');
  const genuineAnchors = sandbox.estimateClockOffsetMs(
    new Map(),
    [{ event: 'user_start', turn_id: 'T9', timestamp: 1700000000000 - 3000 }],
    fetchedTimeline,
    sandbox.fetchedCloneEventKeySet(fetchedTimeline),
  );
  assert.equal(genuineAnchors.anchored, true, 'a re-keyed genuine local start stays a real clock anchor');
  assert.equal(genuineAnchors.offsetMs, 3000);
}

// Round-7 fix pins: the code-native hydration helpers stay extractable through
// the vm pattern so each pin below holds without importing lane module state;
// hydrate-level behavior uses the public lane API directly.
{
  const laneSource = fs.readFileSync(new URL('../src/features/codex/code-native-lane.js', import.meta.url), 'utf8');
  const extractFunction = name => {
    const match = laneSource.match(new RegExp(`function ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n\\}`));
    assert.ok(match, `${name} must stay extractable for this guard pin`);
    return match[0];
  };
  const slot = (receipt, turnId) => ({
    item: null,
    receipt,
    turnId,
    recoveryScopeTurnId: turnId,
    sliceIndex: 2,
    boundaryUserIndex: null,
    slotPriority: 0,
  });

  // Finding 1 (merge op-displacement): a turn group with exactly one
  // op-bearing candidate plus a strictly-newer op-less twin must keep the
  // op-bearing receipt on the merged card. operation_id is the lineage
  // identity (live upsert requires XOR-equal operation_id), and
  // recoveryNotice never reads operation_id so the rendered copy cannot
  // desync when the receipt keeps the op-bearing form.
  {
    const sandbox = {
      recoveryAgentId,
      numericRetryAt: modelRecovery.numericRetryAt,
      stringOrNull: value => (value == null || value === '' ? null : String(value)),
    };
    vm.runInNewContext([
      extractFunction('hasOpLessDeadlineContinuity'),
      extractFunction('hasEqualAttemptDeadlineTwin'),
      extractFunction('preferNewerRecoveryReceipt'),
      extractFunction('preferCandidateReceipt'),
      extractFunction('candidateSlotScore'),
      extractFunction('reduceCandidateGroup'),
      extractFunction('mergeReducedForegroundGroups'),
    ].join('\n'), sandbox);
    const opReceipt = { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: 5000, operation_id: 'merge-op-1' };
    const newerOpLess = { state: 'waiting', attempt: 3, max_attempts: 20, next_retry_at_ms: 6000 };
    const merged = sandbox.mergeReducedForegroundGroups([
      slot(opReceipt, 'turn-merge-1'),
      slot(newerOpLess, 'turn-merge-1'),
    ]);
    assert.equal(merged.length, 1);
    assert.equal(merged[0].receipt.operation_id, 'merge-op-1',
      'the merged card must keep the op-bearing receipt identity even when an op-less twin is strictly newer');
    assert.equal(merged[0].recoveryScopeTurnId, 'turn-merge-1');

    // r13 P2-2: an op-less arm the same-wait gate refuses (attempt ceiling
    // far above the op receipt, deadline in the past — a stale crashed wait)
    // must render BESIDE the op card instead of folding into it: the fold
    // used to let the stale ceiling win by attempt alone and graft the
    // lineage op id onto it, freezing the fresh wait against every live
    // heartbeat. The op card is pushed first, refused arms follow.
    const staleCeiling = { state: 'waiting', attempt: 5, max_attempts: 5, next_retry_at_ms: 1000 };
    const freshOp = { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: 9000, operation_id: 'merge-op-2' };
    const split = sandbox.mergeReducedForegroundGroups([
      slot(staleCeiling, 'turn-merge-2'),
      slot(freshOp, 'turn-merge-2'),
    ]);
    assert.equal(split.length, 2, 'a deadline-refused op-less arm renders beside the op card');
    assert.equal(split[0].receipt.operation_id, 'merge-op-2', 'the op card leads and keeps the lineage identity');
    assert.equal(split[0].receipt.attempt, 1, 'the op card keeps its live attempt');
    assert.equal(split[1].receipt.attempt, 5, 'the refused arm keeps the stale ceiling');
    assert.equal(split[1].receipt.operation_id ?? null, null,
      'the refused arm must not inherit the lineage op id');
    assert.equal(split[1].recoveryScopeTurnId, 'turn-merge-2');
  }

  // Finding 2 (localOnly stamp survives rebind): a surviving local
  // model_recovery row stamped localOnly by mergeRecoveryTimeline must lose
  // the marker when rebindForegroundRecoveryTurnIds re-keys it onto a fetched
  // turn id, so merged-timeline records treat it as hydrated-turn evidence;
  // rows without a fetched mapping keep the marker.
  {
    const sandbox = { recoveryAgentId };
    vm.runInNewContext(extractFunction('rebindForegroundRecoveryTurnIds'), sandbox);
    const reboundRow = {
      event: 'model_recovery', turn_id: 'ui_native_2', timestamp: 10,
      model_recovery: { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: 5000 },
    };
    const keptRow = {
      event: 'model_recovery', turn_id: 'ui_native_9', timestamp: 11,
      model_recovery: { state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: 4000 },
    };
    for (const row of [reboundRow, keptRow]) {
      Object.defineProperty(row, 'localOnly', { value: true, enumerable: false, configurable: true });
    }
    sandbox.rebindForegroundRecoveryTurnIds([
      { event: 'user_start', turn_id: 'turn-fetched-1', timestamp: 0 },
      { event: 'assistant_done', turn_id: 'turn-fetched-1', timestamp: 5 },
      { event: 'user_start', turn_id: 'ui_native_9', timestamp: 6 },
      reboundRow,
      keptRow,
    ], new Map([['ui_native_2', 'turn-fetched-1']]));
    assert.equal(reboundRow.turn_id, 'turn-fetched-1', 'the explicit local-to-fetched mapping re-keys the row');
    assert.equal(reboundRow.localOnly, undefined,
      'a row re-keyed onto a fetched turn id must drop its merge-time localOnly marker');
    assert.equal(keptRow.turn_id, 'ui_native_9', 'a row with its own surviving start keeps its turn id');
    assert.equal(keptRow.localOnly, true, 'rows without a fetched mapping keep the localOnly marker');
  }

  // Finding 3 (removeLocalUserMessage resurrect): the optimistic undo carries
  // notice snapshots only across non-authoritative hydrations. A rewind/undo
  // authoritative reload intentionally drops prior live state, so its re-key
  // must not keep stale notice snapshots around for a later rollback to
  // resurrect (mirror the transient preserve gating doctrine).
  {
    const lane = createNativeLane();
    const priorReceipt = {
      operation_id: 'prior-op', state: 'waiting', attempt: 2, max_attempts: 20,
      next_retry_at_ms: Date.now() + 120_000,
    };
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: priorReceipt }, { language: 'en' });
    const optimisticId = appendLocalUserMessage(lane, 'authoritative reload prompt');
    assert.equal(lane.optimisticRecoveryUndo.notices.length, 1,
      'precondition: the undo snapshots the prior running card');
    hydrateNativeLane(lane, { messages: [userRow('authoritative reload prompt')] }, [], { authoritative: true });
    assert.equal(lane.items.some(item => item?.modelRecovery?.operation_id === 'prior-op'), false,
      'precondition: the authoritative reload dropped the prior live card');
    assert.equal(lane.optimisticRecoveryUndo.notices.length, 0,
      'an authoritative reload must not carry stale notice snapshots');
    removeLocalUserMessage(lane, optimisticId);
    assert.equal(lane.items.some(item => item?.modelRecovery?.operation_id === 'prior-op'), false,
      'the rollback must not resurrect the dropped card after an authoritative reload');
  }

  // Finding 4a (numericRetryAt dedup): the helper lives once in
  // model-recovery.js and the native lane imports it instead of carrying a
  // drifting local copy (hasOpLessDeadlineContinuity stays a deliberate local
  // port of the bridge contract).
  {
    assert.doesNotMatch(laneSource, /function numericRetryAt\(/,
      'code-native-lane must not carry a local numericRetryAt copy');
    assert.match(laneSource, /import \{[^}]*numericRetryAt[^}]*\} from '\.\.\/conversation\/model-recovery\.js'/,
      'code-native-lane must import numericRetryAt from model-recovery.js');
    const recoverySource = fs.readFileSync(new URL('../src/features/conversation/model-recovery.js', import.meta.url), 'utf8');
    assert.match(recoverySource, /export function numericRetryAt\(/,
      'model-recovery.js must export numericRetryAt');
  }

  // Finding 4b (receiptFallbackScore inner-turn contract): the +4 inner-turn
  // score reads the snake_case RecoveryReceipt.turn_id wire field via
  // recoveryTurnId; a speculative camelCase turnId property is not part of
  // the wire contract (matching agent_id/operation_id/max_attempts and Rust
  // RecoveryReceipt) and does not score or match as turn_id.
  {
    const t4b = Date.now() - 90_000;
    const childReceipt = (innerKey, innerValue) => ({
      state: 'waiting', attempt: 2, max_attempts: 10, next_retry_at_ms: t4b + 120_000,
      [innerKey]: innerValue,
    });
    // Entry A (outer-a) is closed by the later user_start while entry B
    // (outer-b) stays open, so only the +4 inner-turn score can make A win.
    const timeline4b = innerKey => ([
      { event: 'user_start', turn_id: 'outer-a', timestamp: t4b },
      { event: 'model_recovery', turn_id: 'outer-a', timestamp: t4b + 1, model_recovery: childReceipt(innerKey, 'inner-9') },
      { event: 'user_start', turn_id: 'outer-b', timestamp: t4b + 2 },
      { event: 'model_recovery', turn_id: 'outer-b', timestamp: t4b + 3, model_recovery: childReceipt('turn_id', 'inner-8') },
    ]);
    const query4b = { state: 'waiting', attempt: 2, max_attempts: 10, next_retry_at_ms: t4b + 120_000, turn_id: 'inner-9' };
    assert.equal(analyzeRecoveryTimeline(timeline4b('turn_id')).matchEntry(query4b)?.turnId, 'outer-a',
      'a snake_case stored receipt scores the +4 inner-turn match');
    assert.equal(analyzeRecoveryTimeline(timeline4b('turnId')).matchEntry(query4b)?.turnId, 'outer-b',
      'a camelCase turnId key is not a wire alias and must not score as inner turn_id');
    assert.equal(
      sameRecoveryReceiptIdentity(
        { state: 'waiting', attempt: 2, max_attempts: 10, turn_id: 'inner-9' },
        { state: 'waiting', attempt: 2, max_attempts: 10, turnId: 'inner-9' },
      ),
      false,
      'sameRecoveryReceiptIdentity reads snake_case turn_id only',
    );
  }

  // Finding 4c (child-close latent): an open agent-scoped entry is not closed
  // by a terminated foreground turn — applyAssistantDone deliberately leaves
  // children open, so the next child receipt adopts in place (newer state
  // wins) instead of closing the entry and dropping the newer heartbeat.
  {
    const t4c = Date.now() - 60_000;
    const childWait = attempt => ({
      state: 'waiting', attempt, max_attempts: 10, next_retry_at_ms: t4c + 120_000, agent_id: 0,
    });
    const childTimeline = [
      { event: 'user_start', turn_id: 'turn-child-9', timestamp: t4c },
      { event: 'model_recovery', turn_id: 'turn-child-9', timestamp: t4c + 1, model_recovery: childWait(1) },
      { event: 'assistant_done', turn_id: 'turn-child-9', timestamp: t4c + 2, status: 'Completed' },
      { event: 'model_recovery', turn_id: 'turn-child-9', timestamp: t4c + 3, model_recovery: childWait(2) },
    ];
    const childAnalysis = analyzeRecoveryTimeline(childTimeline);
    assert.equal(childAnalysis.entries.length, 1, 'the newer child heartbeat adopts the existing entry');
    assert.equal(childAnalysis.entries[0].closed, false,
      'a terminated foreground turn does not close an open child entry');
    assert.equal(childAnalysis.entries[0].receipt.attempt, 2, 'the newer receipt wins');
    assert.equal(childAnalysis.isReceiptClosed(childWait(2), 'turn-child-9'), false,
      'the adopted child wait stays open for closure queries');
  }
}

// ── Round-10 A1 P3-4: the regressive phantom-suppression arm changes nothing ──
// A stale regressive waiting replay with no existing card of its lineage is
// suppressed: the receipt is not recorded into lane.timeline, no item is
// pushed, and the liveness epoch must not move. applyNativeChatEvent's
// contract (返回是否有可视变化) therefore demands false — the previous true
// made the React side re-render a byte-identical lane on every replayed
// receipt.
{
  const regressive = {
    operation_id: 'op-phantom', state: 'waiting', attempt: 1, max_attempts: 5,
    next_retry_at_ms: Date.now() + 120_000,
  };
  const lane = createNativeLane();
  lane.timeline.push(
    { turn_id: 'turn-phantom', event: 'user_start', timestamp: 1000 },
    // The settled prior row fires the regressive guard; its card is long
    // gone, so the suppression arm (not the upsert) handles the replay.
    { turn_id: 'turn-phantom', event: 'model_recovery', timestamp: 1010,
      model_recovery: { operation_id: 'op-phantom', state: 'recovered', attempt: 1, max_attempts: 5, next_retry_at_ms: null } },
  );
  const itemsBefore = lane.items.length;
  const epochBefore = lane.eventEpoch;
  const timelineBefore = lane.timeline.length;
  const changed = applyNativeChatEvent(lane, 'chat:transient_error',
    { session_id: 's', model_recovery: regressive }, { language: 'en' });
  assert.equal(changed, false, 'the suppressed regressive replay must report no visual change');
  assert.equal(lane.items.length, itemsBefore, 'no card is pushed by the suppression arm');
  assert.equal(lane.eventEpoch, epochBefore, 'the suppression arm must not move the liveness epoch');
  assert.equal(lane.timeline.length, timelineBefore, 'the regressive receipt stays out of the timeline');
}

// ── Round-10 A1 P3-5: an empty "@ " mention run is not a producer form ──
// isWorkspaceMentionLine's own comment declares every run must carry at
// least one path character, but the run-length-only check still classified
// whitespace-only paths as producer mentions ("@ " alone, the trailing run
// of "@a @ ", the middle run of "@  @x"), so the symmetric strip dropped
// those lines on both compared sides. The comment is normative: pin the
// classification it states.
{
  const laneSource = fs.readFileSync(new URL('../src/features/codex/code-native-lane.js', import.meta.url), 'utf8');
  const extractFunction = name => {
    const match = laneSource.match(new RegExp(`function ${name}\\([^)]*\\) \\{[\\s\\S]*?\\n\\}`));
    assert.ok(match, `${name} must stay extractable for this guard pin`);
    return match[0];
  };
  const sandbox = {};
  vm.runInNewContext(extractFunction('isWorkspaceMentionLine'), sandbox);
  assert.equal(sandbox.isWorkspaceMentionLine('@ '), false,
    'a bare "@ " line is not a producer mention line');
  assert.equal(sandbox.isWorkspaceMentionLine('@a @ '), false,
    'a trailing whitespace-only run is not a producer form');
  assert.equal(sandbox.isWorkspaceMentionLine('@  @x'), false,
    'a middle whitespace-only run is not a producer form');
  assert.equal(sandbox.isWorkspaceMentionLine('@ \r'), false,
    'a CRLF whitespace-only run is not a producer form');
  // Controls: real producer shapes keep stripping; prose keeps its row.
  assert.equal(sandbox.isWorkspaceMentionLine('@a'), true, 'a single short mention stays a producer line');
  assert.equal(sandbox.isWorkspaceMentionLine('@my notes.md'), true, 'the space-path shape stays a producer line');
  assert.equal(sandbox.isWorkspaceMentionLine('@p1 @p2'), true, 'joined mentions stay a producer line');
  assert.equal(sandbox.isWorkspaceMentionLine('@p1\r'), true, 'a CRLF mention line keeps its producer class');
  assert.equal(sandbox.isWorkspaceMentionLine('@alice please review'), true,
    'the disclosed space-path prose collision stays classified (symmetric strip)');
  assert.equal(sandbox.isWorkspaceMentionLine('plain prose'), false, 'prose without a leading @ stays untouched');
  assert.equal(sandbox.isWorkspaceMentionLine('@a @'), false, 'a trailing bare @ stays rejected');
}

// ── Round-10 A4 P3-1/P3-2: authoritative-reload arming ownership ──
// needsAuthoritativeReload was a bare boolean with a mark-side-only export:
// the view cleared it unconditionally on ANY rewind/undo rejection, so a
// rejected rewind-2 wiped authority armed by rewind-1 whose authoritative
// reload was still pending (timeline fetch failed, retry window) — the next
// load hydrated non-authoritatively and merged stale pre-rewind lane extras
// over the truncated disk. markNativeLaneAuthoritativeReload now mints an
// arming token (only the arm that CREATED the current arming owns it) and
// clearNativeLaneAuthoritativeReload compare-and-clears; the snapshot
// loader's clear-on-success stays an unconditional consume.
{
  // Unit pin: rejection-of-newer-token preserves the older arming.
  const lane = createNativeLane();
  const firstToken = nativeLaneModule.markNativeLaneAuthoritativeReload(lane);
  assert.equal(lane.needsAuthoritativeReload, true, 'rewind-1 arms the lane');
  assert.equal(lane.authoritativeReloadArming, firstToken, 'the creating arm owns the arming');
  const secondToken = nativeLaneModule.markNativeLaneAuthoritativeReload(lane);
  assert.notEqual(secondToken, firstToken, 'a re-arm while armed mints its own token');
  assert.equal(lane.authoritativeReloadArming, firstToken,
    'the re-arm must not take ownership of the existing arming');
  assert.equal(nativeLaneModule.clearNativeLaneAuthoritativeReload(lane, secondToken), false,
    'rewind-2 rejected: its token does not own the current arming');
  assert.equal(lane.needsAuthoritativeReload, true,
    'rewind-1 pending authority survives the rejection of rewind-2');
  assert.equal(nativeLaneModule.clearNativeLaneAuthoritativeReload(lane, firstToken), true,
    'the arming owner may clear its own authority');
  assert.equal(lane.needsAuthoritativeReload, false, 'the owner clear drops the flag');
  assert.equal(lane.authoritativeReloadArming, null, 'the owner clear drops the ownership marker');
  assert.equal(nativeLaneModule.clearNativeLaneAuthoritativeReload(lane, firstToken), false,
    'clearing an unarmed lane is a no-op');
  assert.equal(nativeLaneModule.markNativeLaneAuthoritativeReload(null), null,
    'arming a missing lane stays a no-op');

  // Loader pin: the failed-fetch authoritative reload keeps the arming, and
  // the successful load consumes it unconditionally (both fields reset).
  const lane2 = createNativeLane();
  let timelineReply = Promise.resolve([]);
  const invoke = cmd => {
    if (cmd === 'load_session') return Promise.resolve({ messages: [userRow('one')] });
    if (cmd === 'get_session_timeline') return timelineReply;
    if (cmd === 'get_pending_user_inputs') return Promise.resolve({ busy: false, pending: [] });
    return Promise.resolve([]);
  };
  const rewind1Token = nativeLaneModule.markNativeLaneAuthoritativeReload(lane2);
  timelineReply = Promise.reject(new Error('timeline backend down'));
  const failed = await loadNativeSessionLaneSnapshot({
    lane: lane2, sessionId: 'auth', language: 'en', invoke, authoritative: true,
  });
  assert.equal(failed.stale, false);
  assert.equal(lane2.needsAuthoritativeReload, true,
    'the failed-fetch authoritative reload keeps the authority armed');
  assert.equal(lane2.authoritativeReloadArming, rewind1Token,
    'the failed reload keeps rewind-1 ownership intact');
  const rewind2Token = nativeLaneModule.markNativeLaneAuthoritativeReload(lane2);
  assert.equal(nativeLaneModule.clearNativeLaneAuthoritativeReload(lane2, rewind2Token), false,
    'rejecting rewind-2 must not drop the still-pending rewind-1 authority');
  assert.equal(lane2.needsAuthoritativeReload, true);
  timelineReply = Promise.resolve([{ turn_id: 'T1', event: 'user_start', timestamp: Date.now() - 60_000 }]);
  const consumed = await loadNativeSessionLaneSnapshot({
    lane: lane2, sessionId: 'auth', language: 'en', invoke,
  });
  assert.equal(consumed.authoritative, true, 'the successful load consumes the pending authority');
  assert.equal(lane2.needsAuthoritativeReload, false,
    'the clear-on-success consume is unconditional');
  assert.equal(lane2.authoritativeReloadArming, null, 'the consume resets the ownership marker');
  assert.equal(nativeLaneModule.clearNativeLaneAuthoritativeReload(lane2, rewind1Token), false,
    'a stale token clears nothing after the consume');
}

// ── r14 L2 F4: applyAssistantDone preserves closedState on already-closed entries ──
// A subsequent assistant_done on a turn must close open foreground waits without
// eroding already-closed entries' closedState ('recovered'/'interrupted'/'cancelled').
// Already-closed entries still record turnClosed=true so reopenable terminal states
// ('cancelled'/'stopped') never reopen on a finished turn even when queried or
// replayed without an outer turn_id or under a mismatched local ui_* turn id.
{
  const tDone = Date.now() - 60_000;
  const rec = (op, state, attempt) => ({
    operation_id: op,
    state,
    attempt,
    max_attempts: 10,
    next_retry_at_ms: state === 'waiting' ? tDone + 120_000 : null,
  });

  const mixedDoneTimeline = [
    { event: 'user_start', turn_id: 'turn-final', timestamp: tDone },
    { event: 'model_recovery', turn_id: 'turn-final', timestamp: tDone + 1, model_recovery: rec('op-rec', 'waiting', 2) },
    { event: 'model_recovery', turn_id: 'turn-final', timestamp: tDone + 2, model_recovery: rec('op-rec', 'recovered', 2) },
    { event: 'model_recovery', turn_id: 'turn-final', timestamp: tDone + 3, model_recovery: rec('op-int', 'waiting', 3) },
    { event: 'model_recovery', turn_id: 'turn-final', timestamp: tDone + 4, model_recovery: rec('op-int', 'interrupted', 3) },
    { event: 'model_recovery', turn_id: 'turn-final', timestamp: tDone + 5, model_recovery: rec('op-open', 'waiting', 1) },
    { event: 'assistant_done', turn_id: 'turn-final', timestamp: tDone + 6, status: 'Completed' },
  ];
  const mixedAnalysis = analyzeRecoveryTimeline(mixedDoneTimeline);
  assert.equal(mixedAnalysis.entries.length, 3);
  assert.equal(mixedAnalysis.entries[0].closed, true);
  assert.equal(mixedAnalysis.entries[0].closedState, 'recovered',
    'assistant_done must preserve recovered closedState');
  assert.equal(mixedAnalysis.entries[1].closed, true);
  assert.equal(mixedAnalysis.entries[1].closedState, 'interrupted',
    'assistant_done must preserve interrupted closedState');
  assert.equal(mixedAnalysis.entries[2].closed, true);
  assert.equal(mixedAnalysis.entries[2].closedState, 'turn_closed',
    'control: an open foreground wait still closes as turn_closed on assistant_done');
  assert.equal(mixedAnalysis.entries[2].turnClosed, true);
  assert.deepEqual(mixedAnalysis.waitingForegroundEntries(), []);
  assert.equal(mixedAnalysis.isReceiptClosed(rec('op-rec', 'waiting', 9), null), true);
  assert.equal(mixedAnalysis.isReceiptClosed(rec('op-int', 'waiting', 9), null), true);

  // Preserving recovered closedState keeps episode-finality active after assistant_done:
  // a late equal-attempt stopped row must not overwrite recovered.
  const postDoneStopped = analyzeRecoveryTimeline([
    { event: 'user_start', turn_id: 'turn-final-stop', timestamp: tDone },
    { event: 'model_recovery', turn_id: 'turn-final-stop', timestamp: tDone + 1, model_recovery: rec('op-rec-2', 'waiting', 2) },
    { event: 'model_recovery', turn_id: 'turn-final-stop', timestamp: tDone + 2, model_recovery: rec('op-rec-2', 'recovered', 2) },
    { event: 'assistant_done', turn_id: 'turn-final-stop', timestamp: tDone + 3, status: 'Completed' },
    { event: 'model_recovery', turn_id: 'turn-final-stop', timestamp: tDone + 4, model_recovery: rec('op-rec-2', 'stopped', 2) },
  ]);
  assert.equal(postDoneStopped.entries[0].closedState, 'recovered',
    'equal-attempt stopped after assistant_done must not overwrite recovered finality');
  assert.equal(postDoneStopped.entries[0].receipt.state, 'recovered');

  // Already-closed reopenable terminal ('cancelled') preserves its closedState AND
  // records turnClosed=true so null-turn or local-namespace queries/replays stay closed.
  const cancelledBeforeDone = [
    { event: 'user_start', turn_id: 'turn-cancel', timestamp: tDone },
    { event: 'model_recovery', turn_id: 'turn-cancel', timestamp: tDone + 1, model_recovery: rec('op-cancel', 'waiting', 1) },
    { event: 'model_recovery', turn_id: 'turn-cancel', timestamp: tDone + 2, model_recovery: rec('op-cancel', 'cancelled', 1) },
    { event: 'assistant_done', turn_id: 'turn-cancel', timestamp: tDone + 3, status: 'Cancelled' },
  ];
  const cancelledAnalysis = analyzeRecoveryTimeline(cancelledBeforeDone);
  assert.equal(cancelledAnalysis.entries[0].closed, true);
  assert.equal(cancelledAnalysis.entries[0].closedState, 'cancelled',
    'assistant_done must preserve cancelled closedState');
  assert.equal(cancelledAnalysis.entries[0].turnClosed, true,
    'assistant_done must still mark already-closed foreground entries turnClosed');
  assert.equal(cancelledAnalysis.isReceiptClosed(rec('op-cancel', 'waiting', 2), null), true,
    'cancelled entry on a finished turn stays closed even when queried with null outerTurnId');
  assert.equal(cancelledAnalysis.isReceiptClosed(rec('op-cancel', 'waiting', 2), 'ui_local_1'), true,
    'cancelled entry on a finished turn stays closed under mismatched local ui_* outerTurnId');

  const lateNullTurnReplay = analyzeRecoveryTimeline([
    ...cancelledBeforeDone,
    { event: 'model_recovery', turn_id: null, timestamp: tDone + 4, model_recovery: rec('op-cancel', 'waiting', 2) },
  ]);
  assert.equal(lateNullTurnReplay.entries.length, 1);
  assert.equal(lateNullTurnReplay.entries[0].closed, true,
    'turnClosed blocks late higher-attempt waiting replay with null outer turn_id from reopening');
  assert.deepEqual(lateNullTurnReplay.waitingForegroundEntries(), []);
}
