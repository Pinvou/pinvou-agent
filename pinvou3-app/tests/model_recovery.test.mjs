import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';
import './helpers/i18n-all.js';
import { isActiveRecoveryNotice, isActiveChildRecoveryNotice, recoveryNotice, restoreChildRecoveryNotices, upsertRecoveryNotice, settleRecoveryNotices } from '../src/features/conversation/model-recovery.js';
import { conversationItemsForMode } from '../src/features/conversation/deepseek-conversation.js';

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
const hydrationWindow = { PinvouModelRecovery: { isActiveRecoveryNotice, isActiveChildRecoveryNotice } };
vm.runInNewContext(sharedSource, { window: hydrationWindow, globalThis: hydrationWindow });
const waitingSystemNotice = { type: 'system', turnErrorNotice: true, modelRecovery: { ...base, agent_id: 'child-c' } };
for (const lane of ['web', 'tauriMain']) {
  const shared = hydrationWindow.PinvouBridgeShared.create(lane, { state: { messages: [], chatItems: [] } });
  assert.equal(shared.liveChatItemKeptForHydration(waitingSystemNotice), true, lane);
  assert.equal(shared.liveChatItemKeptForHydration({ type: 'system', turnErrorNotice: true, modelRecovery: base }), true, lane);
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
    assert.ok(source.includes('recordModelRecoveryTimeline('), `${relative} must use the shared recorder`);
    assert.ok(!source.includes('event: "model_recovery"'), `${relative} must not carry an inline recorder`);
  }
  for (const relative of ['src/platform/tauri/bridge/sessions.js', 'src/platform/web/bridge.js']) {
    const source = fs.readFileSync(new URL(`../${relative}`, import.meta.url), 'utf8');
    assert.ok(source.includes('isActiveRecoveryNotice'), `${relative} cached restore preserves foreground waits`);
  }
}
