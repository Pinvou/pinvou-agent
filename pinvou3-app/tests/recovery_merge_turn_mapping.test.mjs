import assert from 'node:assert/strict';
import test from 'node:test';
import './helpers/i18n-all.js';
import {
  createNativeLane,
  applyNativeChatEvent,
  hydrateNativeLane,
} from '../src/features/codex/code-native-lane.js';

const userRow = text => ({ role: 'user', content: [{ type: 'text', text }] });
const asstRow = text => ({ role: 'assistant', content: [{ type: 'text', text }] });
const waitingNotices = (lane, operationId) => lane.items.filter(item => (
  item.modelRecovery?.operation_id === operationId && item.modelRecovery.state === 'waiting'
));

for (const persistFetchedReceipt of [false, true]) {
  test(`partial background local lane binds recovery to open turn 3, not turn 1 (persisted=${persistFetchedReceipt})`, () => {
    const lane = createNativeLane();
    applyNativeChatEvent(lane, 'chat:user_message', {
      session_id: 'bg-session', content: 'background turn three prompt',
    }, { language: 'en' });
    const localStart = lane.timeline.find(event => event.event === 'user_start');
    const t3 = localStart.timestamp;
    const receipt = {
      operation_id: 'bg-partial-op', state: 'waiting', attempt: 2, max_attempts: 20,
      next_retry_at_ms: Date.now() + 120_000,
    };
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: receipt }, { language: 'en' });
    const fetched = [
      { turn_id: 'turn_be_1', event: 'user_start', timestamp: t3 - 100_000, ui_turn_index: 0 },
      { turn_id: 'turn_be_1', event: 'assistant_done', timestamp: t3 - 90_000, status: 'Completed' },
      { turn_id: 'turn_be_2', event: 'user_start', timestamp: t3 - 60_000, ui_turn_index: 1 },
      { turn_id: 'turn_be_2', event: 'assistant_done', timestamp: t3 - 50_000, status: 'Completed' },
      { turn_id: 'turn_be_3', event: 'user_start', timestamp: t3 - 10, ui_turn_index: 2 },
    ];
    if (persistFetchedReceipt) {
      fetched.push({
        turn_id: 'turn_be_3', event: 'model_recovery', timestamp: t3 - 5,
        model_recovery: { ...receipt, attempt: 1 },
      });
    }
    hydrateNativeLane(lane, {
      messages: [
        userRow('turn one prompt'), asstRow('one answer'),
        userRow('turn two prompt'), asstRow('two answer'),
        userRow('background turn three prompt'),
      ],
    }, fetched, { language: 'en', busy: true });

    const recoveryRows = lane.timeline.filter(event => (
      event.event === 'model_recovery' && event.model_recovery?.operation_id === 'bg-partial-op'
    ));
    assert.ok(recoveryRows.length > 0, 'local recovery row survives merge');
    assert.ok(recoveryRows.every(row => row.turn_id === 'turn_be_3'),
      `partial lane recovery rows bind to turn_be_3, never turn 1 (persisted=${persistFetchedReceipt})`);
    assert.deepEqual(lane.timeline.filter(event => event.event === 'user_start').map(event => event.turn_id),
      ['turn_be_1', 'turn_be_2', 'turn_be_3'], 'backend user_start sequence is not duplicated or shifted');
    const notices = waitingNotices(lane, 'bg-partial-op');
    assert.equal(notices.length, 1, 'partial lane produces one waiting bubble');
    const thirdUserIdx = lane.items.findIndex(item => item.type === 'user' && item.text === 'background turn three prompt');
    const secondUserIdx = lane.items.findIndex(item => item.type === 'user' && item.text === 'turn two prompt');
    assert.ok(lane.items.indexOf(notices[0]) > thirdUserIdx, 'waiting bubble sits after turn 3 user bubble');
    assert.ok(lane.items.slice(0, thirdUserIdx).every(item => !item.modelRecovery),
      'earlier completed turns have no leaked recovery bubble');
    assert.ok(secondUserIdx < thirdUserIdx);
  });
}

test('send_error ghost turn is never a turn-mapping target and never swallows local recovery', () => {
  const base = Date.now() - 60_000;
  const lane = createNativeLane();
  lane.items.push(
    { id: 1, type: 'user', text: 'first prompt' },
    { id: 2, type: 'assistant', text: 'first answer' },
    { id: 3, type: 'user', text: 'second prompt' },
  );
  lane.timeline.push(
    { turn_id: 'ui_native_g_l1', event: 'user_start', timestamp: base + 100, ui_turn_index: 0 },
    { turn_id: 'ui_native_g_l1', event: 'assistant_done', timestamp: base + 300, status: 'Completed', ui_turn_index: 0 },
    { turn_id: 'ui_native_g_l2', event: 'user_start', timestamp: base + 400, ui_turn_index: 1 },
  );
  lane.busy = true;
  applyNativeChatEvent(lane, 'chat:transient_error', {
    model_recovery: {
      operation_id: 'ghost-l2-op', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: base + 120_000,
    },
  }, { language: 'en' });
  lane.timeline.find(event => event.event === 'model_recovery').timestamp = base + 450;

  hydrateNativeLane(lane, {
    messages: [userRow('first prompt'), asstRow('first answer'), userRow('second prompt')],
  }, [
    { turn_id: 'turn_be_1', event: 'user_start', timestamp: base + 95 },
    { turn_id: 'turn_be_1', event: 'assistant_done', timestamp: base + 290, status: 'Completed' },
    { turn_id: 'turn_ghost', event: 'user_start', timestamp: base + 200, ui_turn_index: 1 },
    { turn_id: 'turn_ghost', event: 'assistant_done', timestamp: base + 205, status: 'send_error' },
    { turn_id: 'turn_be_2', event: 'user_start', timestamp: base + 395 },
  ], { language: 'en', busy: true });

  const recoveryRows = lane.timeline.filter(event => (
    event.event === 'model_recovery' && event.model_recovery?.operation_id === 'ghost-l2-op'
  ));
  assert.ok(recoveryRows.length > 0 && recoveryRows.every(row => row.turn_id === 'turn_be_2'),
    'local turn 2 recovery binds to turn_be_2, never the send_error ghost turn');
  assert.deepEqual(lane.timeline.filter(event => event.event === 'user_start').map(event => event.turn_id),
    ['turn_be_1', 'turn_ghost', 'turn_be_2'], 'no duplicate local user_start records remain');
  assert.deepEqual(lane.timeline.filter(event => event.event === 'assistant_done')
    .map(event => event.turn_id).sort((left, right) => left.localeCompare(right)), ['turn_be_1', 'turn_ghost'],
  'local assistant_done is neither remapped onto the ghost turn nor dropped');
  const notices = waitingNotices(lane, 'ghost-l2-op');
  assert.equal(notices.length, 1, 'one waiting bubble for turn 2');
  const secondUserIdx = lane.items.findIndex(item => item.type === 'user' && item.text === 'second prompt');
  assert.ok(lane.items.indexOf(notices[0]) > secondUserIdx, 'waiting bubble sits inside turn 2 slice');
});

test('post-rebind dedupe removes duplicate no-op model_recovery rows after turn_id rebind', () => {
  const lane = createNativeLane();
  lane.timeline.push({
    turn_id: 'ui_native_orphan_turn', event: 'model_recovery', timestamp: 1050,
    model_recovery: { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: 1900000000000 },
  });
  hydrateNativeLane(lane, { messages: [userRow('p3 turn')] }, [
    { turn_id: 'turn_p3', event: 'user_start', timestamp: 1000 },
    {
      turn_id: 'turn_p3', event: 'model_recovery', timestamp: 1010,
      model_recovery: { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: 1900000000000 },
    },
  ], { language: 'en', busy: true });
  const rows = lane.timeline.filter(event => event.event === 'model_recovery');
  assert.equal(rows.length, 1, 'rebind-then-dedupe leaves one model_recovery row on the owning turn');
  assert.equal(rows[0].turn_id, 'turn_p3');
});

test('exact-matched local turn_id never remaps onto a neighbouring fetched start in fallback passes', () => {
  const lane = createNativeLane();
  lane.timeline.push(
    { turn_id: 'turn-shared', event: 'user_start', timestamp: 1990 },
    { turn_id: 'ui_native_extra', event: 'user_start', timestamp: 2005 },
    {
      turn_id: 'turn-shared', event: 'model_recovery', timestamp: 1995,
      model_recovery: { operation_id: 'shared-exact-op', state: 'interrupted', attempt: 2, next_retry_at_ms: null },
    },
  );
  hydrateNativeLane(lane, { messages: [userRow('one'), userRow('two')] }, [
    { turn_id: 'turn-shared', event: 'user_start', timestamp: 2000 },
    { turn_id: 'turn-later', event: 'user_start', timestamp: 2010 },
  ], { language: 'en', busy: false });
  const sharedRow = lane.timeline.find(event => event.event === 'model_recovery'
    && event.model_recovery?.operation_id === 'shared-exact-op');
  assert.ok(sharedRow && sharedRow.turn_id === 'turn-shared',
    'exact-matched local turn_id stays on its own turn');
});
