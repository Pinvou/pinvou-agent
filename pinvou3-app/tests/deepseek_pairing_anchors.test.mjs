#!/usr/bin/env node
// Behavior assertions for the DeepSeek timeline pairing/projection machinery
// in src/features/conversation/deepseek-conversation.js: pairDeepSeekTimeline's
// record plumbing, assignDeepSeekTimelines' primary pairing (pairedTurnIndex),
// the claimedTurns guard, the provablyUnplaceable bounds gate, the surplusAtTail
// orientation and its omission guards (anchoredClaimMaxTurn /
// anchoredClosedClaimMaxTurn), restoredBusy live-only running marking, the
// anchorPendingReplacement gate, and per-projection turn/item id uniqueness.
//
// Unlike deepseek_conversation_timeline.test.mjs's source-string re-pins, these
// cases drive the PUBLIC entries (projectDeepSeekConversation /
// pairDeepSeekTimeline) with concrete event + chatItems fixtures and assert
// exact projected values. They are TOP-LEVEL assertion blocks (0 test()
// registrations), not node:test subtests: `node --test` reports this file as
// one test, and a failed assertion fails the whole file at its stack line
// instead of naming an individual subtest.
//
// Harness mirrors deepseek_conversation_timeline.test.mjs: copy the module
// graph into a temp dir, mark it ESM, import via pathToFileURL, and load the
// model-service error helper into the shared realm via vm (same as prod).
import assert from 'node:assert/strict';
import { cpSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import vm from 'node:vm';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-deepseek-pairing-'));
const conversationDir = path.join(temp, 'features', 'conversation');
const sharedDir = path.join(temp, 'shared');
mkdirSync(conversationDir, { recursive: true });
mkdirSync(sharedDir, { recursive: true });
mkdirSync(path.join(temp, 'features', 'chat'), { recursive: true });
copyFileSync(
  path.join(root, 'src', 'features', 'chat', 'forkTurnEntries.js'),
  path.join(temp, 'features', 'chat', 'forkTurnEntries.js'),
);
writeFileSync(path.join(temp, 'package.json'), '{"type":"module"}\n');
for (const file of ['conversation-model.js', 'deepseek-conversation.js', 'model-recovery.js']) {
  copyFileSync(
    path.join(root, 'src', 'features', 'conversation', file),
    path.join(conversationDir, file),
  );
}
copyFileSync(
  path.join(root, 'src', 'shared', 'shell-tools.mjs'),
  path.join(sharedDir, 'shell-tools.mjs'),
);
copyFileSync(
  path.join(root, 'src', 'shared', 'path-utils.js'),
  path.join(sharedDir, 'path-utils.js'),
);
vm.runInThisContext(
  readFileSync(path.join(root, 'src', 'shared', 'model-service-errors.js'), 'utf8'),
  { filename: 'model-service-errors.js' },
);

copyFileSync(path.join(root, 'src', 'shared', 'i18n.js'), path.join(temp, 'shared', 'i18n.js'));
cpSync(path.join(root, 'src', 'shared', 'i18n'), path.join(temp, 'shared', 'i18n'), { recursive: true });

try {
  const { pairDeepSeekTimeline, projectDeepSeekConversation } = await import(
    `${pathToFileURL(path.join(conversationDir, 'deepseek-conversation.js')).href}?t=${Date.now()}`
  );
  const { forkEntriesByTurnId } = await import(
    `${pathToFileURL(path.join(temp, 'features', 'chat', 'forkTurnEntries.js')).href}?t=${Date.now()}`
  );

  // ---- fixture helpers -------------------------------------------------
  const userStart = (turnId, timestamp, extra = {}) => ({
    turn_id: turnId, event: 'user_start', timestamp, ...extra,
  });
  const assistantDone = (turnId, timestamp, status, extra = {}) => ({
    turn_id: turnId, event: 'assistant_done', timestamp, status, ...extra,
  });
  // One admitted user bubble + one assistant reply per entry. `mi` is the
  // transcript messageIndex the user bubbles carry (the anchor key space);
  // steered injections carry steeredMidTurn and are excluded from userTurns.
  const bubbles = specs => {
    let id = 0;
    return specs.flatMap(spec => {
      id += 1;
      const user = { id, type: 'user', text: spec.text || `Q${id}` };
      if (spec.mi != null) user.messageIndex = spec.mi;
      if (spec.steered) user.steeredMidTurn = true;
      return [
        user,
        {
          id: 1000 + id, type: 'assistant', text: `A${id}`,
          html: `<p>A${id}</p>`, streaming: spec.streaming === true,
        },
      ];
    });
  };
  const project = ({ chatItems, busy = false, restoredBusy = false, events, sessionId = 'pairing' }) =>
    projectDeepSeekConversation({
      chatItems, busy, restoredBusy, thinking: null, language: 'en',
      sessionId, timelineEvents: events,
    });

  // ---- 0. record-level plumbing (pairDeepSeekTimeline output fields) ----
  // ui_turn_index lands on turnIndex; assistant_done's persisted message_index
  // (anchor capture at close) and user_start's live-row anchor both land on
  // messageIndex; anchor_pending_replacement is sticky across both rows.
  const records = pairDeepSeekTimeline([
    userStart('ix', 10, { ui_turn_index: 2 }),
    assistantDone('ix', 15, 'Completed'),
    userStart('an', 20),
    assistantDone('an', 25, 'Failed', { error: 'stream failed', message_index: 4, anchor_pending_replacement: true }),
    userStart('lv', 30, { message_index: 1, live: true }),
  ]);
  assert.deepEqual(records.map(record => ({
    id: record.id,
    turnIndex: record.turnIndex,
    messageIndex: record.messageIndex,
    status: record.status,
    liveTurn: record.liveTurn,
    anchorPendingReplacement: record.anchorPendingReplacement,
  })), [
    { id: 'ix', turnIndex: 2, messageIndex: null, status: 'Completed', liveTurn: false, anchorPendingReplacement: false },
    { id: 'an', turnIndex: null, messageIndex: 4, status: 'Failed', liveTurn: false, anchorPendingReplacement: true },
    { id: 'lv', turnIndex: null, messageIndex: 1, status: 'incomplete', liveTurn: true, anchorPendingReplacement: false },
  ], 'record plumbing: indexed slot, closed-row anchor, live-row anchor, sticky pending-replacement flag');

  // ---- a1. exact indexed pairing: ui_turn_index names its own slot ----
  {
    const chatItems = bubbles([{ mi: 0 }, { mi: 1 }, { mi: 2 }]);
    const events = [
      userStart('r0', 10, { ui_turn_index: 0 }),
      assistantDone('r0', 15, 'Completed'),
      userStart('r2', 20, { ui_turn_index: 2 }),
      assistantDone('r2', 25, 'Failed', { error: 'engine exploded' }),
    ];
    const { turns } = project({ chatItems, events });
    assert.equal(turns.length, 3);
    assert.deepEqual(turns.map(turn => turn.status), ['Completed', 'completed', 'Failed'],
      'each indexed record lands on its own turn; the record-less middle turn stays default');
    assert.equal(turns[0].completedAt, 15);
    assert.equal(turns[0].startedAt, 10);
    assert.equal(turns[0].lifecycleKnown, true);
    assert.equal(turns[1].lifecycleKnown, false, 'no record: no badge, not even a shifted one');
    assert.equal(turns[1].completedAt, null);
    assert.equal(turns[2].completedAt, 25);
    assert.equal(turns[2].error, 'engine exploded');
    assert.equal(turns[2].lifecycleKnown, true);
  }

  // ---- a2. message-index anchor pairing is a lower bound, not a guess ----
  // The engine may append runtime-owned user-role messages ahead of the user
  // bubble, so a bubble sits at anchor + k: the FIRST bubble at or past the
  // anchor is the record's own. An anchor past every loaded bubble pairs
  // nothing (the live message is not in the transcript snapshot yet).
  {
    const chatItems = bubbles([{ mi: 0 }, { mi: 3 }, { mi: 5 }]);
    const events = [
      userStart('rA', 10),
      assistantDone('rA', 15, 'Completed', { message_index: 0 }),
      userStart('rB', 20),
      assistantDone('rB', 25, 'Completed', { message_index: 3 }),
      userStart('rC', 30),
      assistantDone('rC', 35, 'Failed', { error: 'lower bound hit', message_index: 4 }),
      userStart('rD', 40),
      assistantDone('rD', 45, 'Completed', { message_index: 6 }),
    ];
    const { turns } = project({ chatItems, events });
    assert.equal(turns[0].status, 'Completed');
    assert.equal(turns[0].completedAt, 15, 'anchor 0 matches the bubble at slot 0 exactly');
    assert.equal(turns[1].status, 'Completed');
    assert.equal(turns[1].completedAt, 25, 'anchor 3 matches the bubble at slot 3 exactly');
    assert.equal(turns[2].status, 'Failed');
    assert.equal(turns[2].completedAt, 35, 'anchor 4 has no exact bubble: first bubble at-or-past (slot 5) wins');
    assert.equal(turns[2].lifecycleKnown, true);
    // rD (anchor 6, beyond the last slot 5) must pair nowhere — its 45 must
    // not overwrite turn 2 and must not land on any earlier bubble either.
    assert.equal(turns[0].completedAt, 15, 'an out-of-range anchor must not steal the first bubble');
    assert.equal(turns[1].completedAt, 25, 'an out-of-range anchor must not steal a middle bubble');
    assert.equal(turns[2].completedAt, 35, 'an out-of-range anchor must not overwrite the last bubble');
  }

  // ---- b. bounds/exclusion gate: anchors outside the visible bubbles ----
  {
    // Closed record anchored past the last slot: primary pairing finds no
    // turn AND provablyUnplaceable keeps it out of the positional pool, so
    // the still-poolable last turn absorbs nothing (no steal, no badge).
    let chatItems = bubbles([{ mi: 0 }, { mi: 2 }]);
    let events = [
      userStart('r0', 10),
      assistantDone('r0', 15, 'Completed', { message_index: 0 }),
      userStart('beyond', 40),
      assistantDone('beyond', 99, 'Completed', { message_index: 50 }),
    ];
    let { turns } = project({ chatItems, events });
    assert.equal(turns[0].status, 'Completed');
    assert.equal(turns[0].completedAt, 15);
    assert.equal(turns[1].lifecycleKnown, false, 'out-of-range closed anchor must not badge the last poolable turn');
    assert.equal(turns[1].status, 'completed');
    assert.equal(turns[1].completedAt, null);

    // Live record anchored past the last slot: proximity must not badge the
    // previous turn running nor push that turn's own closed record one slot
    // up (the documented reload-mid-turn repro).
    chatItems = bubbles([{ mi: 0 }, { mi: 2 }]);
    events = [
      userStart('r0', 10),
      assistantDone('r0', 15, 'Completed', { message_index: 0 }),
      userStart('liveBeyond', 20, { message_index: 50, live: true }),
    ];
    ({ turns } = project({ chatItems, events }));
    assert.equal(turns[0].status, 'Completed');
    assert.equal(turns[0].completedAt, 15, 'the earlier turn keeps its own closed record');
    assert.equal(turns[1].status, 'completed', 'out-of-range live anchor must not badge any turn running');
    assert.equal(turns[1].lifecycleKnown, false);

    // Escape hatch: when a bubble hides its transcript slot (the engine's
    // chat:user_message echo), slotsKnown is false and the record keeps the
    // positional rules it always had — tail alignment puts the live row on
    // the last poolable turn as running.
    chatItems = bubbles([{ mi: 0 }, {}]);
    events = [
      userStart('r0', 10),
      assistantDone('r0', 15, 'Completed', { message_index: 0 }),
      userStart('liveBeyond', 20, { message_index: 50, live: true }),
    ];
    ({ turns } = project({ chatItems, events }));
    assert.equal(turns[1].status, 'running', 'without slot knowledge the live row falls through to positional rules');
    assert.equal(turns[1].startedAt, 20);
    assert.equal(turns[0].status, 'Completed', 'the earlier turn keeps its own closed record');
    assert.equal(turns[0].completedAt, 15);
    assert.equal(turns[0].lifecycleKnown, true);
  }

  // ---- c. claimedTurns: an anchor-claimed live slot leaves the pool ----
  // Shape: a viewer reloaded mid-turn and turned busy. The admitted live turn
  // (anchor message_index=1) claims its slot; a LATE unindexed closed record
  // must fall to the tail pool FIFO-head, never onto the claimed slot.
  {
    const chatItems = bubbles([{ mi: 0 }, { mi: 1 }, { steered: true, text: '排队追问', streaming: true }]);
    const events = [
      userStart('live', 20, { message_index: 1, live: true }),
      userStart('late', 40),
      assistantDone('late', 45, 'Completed'),
    ];
    const { turns } = project({ chatItems, busy: true, events });
    assert.equal(turns[0].status, 'Completed', 'the unclaimed history turn takes the pool-head record (FIFO surplus)');
    assert.equal(turns[0].completedAt, 45);
    assert.equal(turns[0].lifecycleKnown, true);
    assert.equal(turns[1].lifecycleKnown, false, 'the claimed slot is not offered to the positional fallback');
    assert.equal(turns[1].status, 'completed', 'busy owns the claimed slot; the late closed record must not shift onto it');
    assert.equal(turns[1].completedAt, null, 'no double-claim: the late closed record never lands on the claimed anchor');
    assert.equal(turns[1].error, null);
    assert.equal(turns[1].startedAt, null);
    assert.equal(turns[2].status, 'running', 'the trailing steered injection stays the active turn');
  }

  // ---- d. surplusAtTail FIFO: surplus records exit at the pool tail ----
  {
    // With an anchored claim beyond the pool (claimed slot 1, pool holds
    // only turn 0), two closed leftovers pair FIFO from the pool head: the
    // OLDER record goes to turn 0, the newer surplus exits at the tail.
    let chatItems = bubbles([{ mi: 0 }, { mi: 1 }, { steered: true, text: '排队追问', streaming: true }]);
    let events = [
      userStart('rOld', 10),
      assistantDone('rOld', 15, 'Completed'),
      userStart('rNewer', 20),
      assistantDone('rNewer', 25, 'Completed'),
      userStart('live', 30, { message_index: 1, live: true }),
    ];
    let { turns } = project({ chatItems, busy: true, events });
    assert.equal(turns[0].status, 'Completed');
    assert.equal(turns[0].completedAt, 15, 'FIFO: the pool head takes the OLDEST leftover (15), not the newest (25)');
    assert.equal(turns[0].lifecycleKnown, true);
    assert.equal(turns[1].completedAt, null, 'the claimed slot absorbs neither leftover');
    assert.equal(turns[2].status, 'running');

    // Default orientation (no anchored claim beyond the pool): tail-aligned.
    // One history turn without a record drops out at the pool HEAD.
    chatItems = bubbles([{ mi: 0 }, { mi: 1 }, { mi: 2 }]);
    events = [
      userStart('rA', 10),
      assistantDone('rA', 15, 'Completed'),
      userStart('rB', 20),
      assistantDone('rB', 25, 'Completed'),
    ];
    ({ turns } = project({ chatItems, events }));
    assert.equal(turns[0].lifecycleKnown, false, 'tail alignment: the record-less head turn stays unbadged');
    assert.equal(turns[1].status, 'Completed');
    assert.equal(turns[1].completedAt, 15);
    assert.equal(turns[2].status, 'Completed');
    assert.equal(turns[2].completedAt, 25);
  }

  // ---- e. anchorPendingReplacement disables pairing until replacement ----
  {
    const gatedEvents = [
      userStart('r0', 10),
      assistantDone('r0', 15, 'Completed', { message_index: 0 }),
      userStart('resend', 20, { message_index: 1, anchor_pending_replacement: true }),
      assistantDone('resend', 25, 'Failed', { error: 'stream failed', message_index: 1, anchor_pending_replacement: true }),
    ];
    // The steered tail keeps the busy override off the paired turns so the
    // terminal assignment stays observable (steered injections are excluded
    // from userTurns, so the pairing math below is unaffected).
    const chatItems = bubbles([{ mi: 0 }, { mi: 1 }, { steered: true, text: '排队追问', streaming: true }]);

    // Cold load (not busy): the pending-replacement record skips primary
    // pairing AND the positional pool; the OTHER record still pairs, so the
    // gate is per-record, not a global pause.
    let { turns } = project({ chatItems, events: gatedEvents });
    assert.equal(turns[0].status, 'Completed', 'unaffected records keep pairing while the gate is on');
    assert.equal(turns[0].completedAt, 15);
    assert.equal(turns[1].status, 'completed', 'pending-replacement: the old Q&A must not wear the new attempt');
    assert.equal(turns[1].lifecycleKnown, false);
    assert.equal(turns[1].completedAt, null);
    assert.equal(turns[1].error, null);
    assert.equal(turns[2].status, 'completed',
      'no leaked badge either: an unpaired pending record must not reach the run tail transfer');

    // Sender channel (busy, not restored): the optimistic bubble already
    // replaced the slot content, so pairing stays on for that record.
    ({ turns } = project({ chatItems, busy: true, events: gatedEvents, sessionId: 'pairing-sender' }));
    assert.equal(turns[0].status, 'Completed');
    assert.equal(turns[1].status, 'Failed', 'the sender busy channel is not gated');
    assert.equal(turns[1].completedAt, 25);
    assert.equal(turns[2].status, 'running', 'the steered tail is the active turn');

    // Restored busy (backend pending state, not the sender's lane): gated
    // again, same as the cold load.
    ({ turns } = project({ chatItems, busy: true, restoredBusy: true, events: gatedEvents, sessionId: 'pairing-restored' }));
    assert.equal(turns[1].status, 'completed', 'restored busy must not route the pending record through the busy lane');
    assert.equal(turns[1].lifecycleKnown, false);
    assert.equal(turns[1].completedAt, null);

    // Replacement landed: the flag is gone, pairing resumes normally. Plain
    // bubbles (no steered tail) so the terminal stays observable at busy=false
    // (with a steered tail the run transfer would honestly move it to the run
    // tail — a different feature, covered by the timeline suite).
    const landedEvents = [
      userStart('r0', 10),
      assistantDone('r0', 15, 'Completed', { message_index: 0 }),
      userStart('resend', 20, { message_index: 1 }),
      assistantDone('resend', 25, 'Failed', { error: 'stream failed', message_index: 1 }),
    ];
    ({ turns } = project({
      chatItems: bubbles([{ mi: 0 }, { mi: 1 }]),
      events: landedEvents,
      sessionId: 'pairing-landed',
    }));
    assert.equal(turns[1].status, 'Failed', 'once the replacement lands (flag cleared), the record pairs again');
    assert.equal(turns[1].completedAt, 25);
    assert.equal(turns[1].error, 'stream failed');
    assert.equal(turns[1].lifecycleKnown, true);
  }

  // ---- f. a stale unindexed closed record cannot overwrite a live ----
  // indexed record's pairing: markTurnRunning makes the indexed live slot
  // lifecycleKnown, which keeps it out of the tail-aligned pool entirely.
  {
    const chatItems = bubbles([{ mi: 0 }, { mi: 1 }]);
    const events = [
      userStart('stale', 10),
      assistantDone('stale', 15, 'Completed'),
      userStart('live', 20, { ui_turn_index: 1, live: true }),
    ];
    const { turns } = project({ chatItems, events });
    assert.equal(turns[1].status, 'running', 'the fresh viewer renders the live indexed turn running');
    assert.equal(turns[1].startedAt, 20);
    assert.equal(turns[1].completedAt, null, "the stale attempt's terminal must not overwrite the live pairing");
    assert.equal(turns[1].lifecycleKnown, true);
    assert.equal(turns[0].status, 'Completed', 'the stale closed record falls to the tail pool and pairs the earlier turn');
    assert.equal(turns[0].completedAt, 15);
  }

  // ---- g. closed anchored claim above poolMaxTurn still arms omission guard ----
  // anchoredClaimMaxTurn rises to 5 from a later live claim; the closed anchored
  // claim at turn 4 (4 > 5 false) must still update anchoredClosedClaimMaxTurn
  // to 4 so the surplus pool (3 unindexed closed records over pool [0, 3]) is
  // omitted instead of stamping Failed("surplusA"/"surplusB") onto turns 0 and 3.
  {
    const chatItems = bubbles([{ mi: 0 }, { mi: 2 }, { mi: 4 }, { mi: 6 }, { mi: 8 }, { mi: 10 }]);
    const events = [
      userStart('live-turn-5', 100, { live: true, message_index: 10 }),
      userStart('fail-turn-4', 200, { message_index: 8 }),
      assistantDone('fail-turn-4', 210, 'Failed', { error: 'fail-turn-4', message_index: 8 }),
      userStart('idx-turn-1', 300, { ui_turn_index: 1 }),
      assistantDone('idx-turn-1', 310, 'Completed'),
      userStart('idx-turn-2', 320, { ui_turn_index: 2 }),
      assistantDone('idx-turn-2', 330, 'Completed'),
      userStart('pool-a', 400),
      assistantDone('pool-a', 410, 'Failed', { error: 'surplusA' }),
      userStart('pool-b', 420),
      assistantDone('pool-b', 430, 'Failed', { error: 'surplusB' }),
      userStart('pool-c', 440),
      assistantDone('pool-c', 450, 'Interrupted', { error: 'surplusC' }),
    ];
    const { turns } = project({ chatItems, events, busy: false, sessionId: 'pool-omit' });
    assert.equal(turns.length, 6);
    for (const idx of [0, 3]) {
      assert.equal(turns[idx].status, 'completed', `pool turn ${idx} must not absorb an unprovable surplus failure`);
      assert.equal(turns[idx].lifecycleKnown, false, `pool turn ${idx} keeps lifecycleKnown:false (no badge)`);
      assert.equal(turns[idx].error, null);
      assert.equal(turns[idx].completedAt, null);
    }
    assert.equal(turns[1].status, 'Completed');
    assert.equal(turns[2].status, 'Completed');
    assert.equal(turns[4].status, 'Failed');
    assert.equal(turns[4].error, 'fail-turn-4');
    assert.equal(turns[4].lifecycleKnown, true);
    assert.equal(turns[5].status, 'running', 'live anchored turn 5 still renders running');
  }

  // ---- h. restoredBusy marks only live open rows running --------------------
  // A restored-busy viewer (busy=true, restoredBusy=true) has no sender busy
  // override. A non-live open user_start (crashed/interrupted attempt without a
  // terminal) must NOT be stamped running forever; a live open row still spins.
  {
    const chatItems = bubbles([{ mi: 0 }, { mi: 2 }]);
    const events = [
      userStart('crashed-turn0', 100, { ui_turn_index: 0 }),
      userStart('live-turn1', 200, { live: true, message_index: 2 }),
    ];
    const { turns } = project({ chatItems, events, busy: true, restoredBusy: true, sessionId: 'restored' });
    assert.notEqual(turns[0].status, 'running', 'non-live incomplete open row under restoredBusy must not spin');
    assert.equal(turns[0].lifecycleKnown, false, 'non-live unclosed row carries no terminal badge');
    assert.equal(turns[0].startedAt, null);
    assert.equal(turns[1].status, 'running', 'live open row under restoredBusy self-certifies running');
    assert.equal(turns[1].startedAt, 200);
    assert.equal(turns[1].lifecycleKnown, true);
  }

  // ---- i. duplicate chatItems ids stay collision-safe per projection --------
  {
    const chatItems = [
      { id: 'dup', type: 'user', text: 'first', messageIndex: 0 },
      { id: 'dup', type: 'assistant', text: 'reply-1' },
      { id: 'dup', type: 'user', text: 'second', messageIndex: 2 },
      { id: 'dup', type: 'assistant', text: 'reply-2' },
    ];
    const { turns } = project({ chatItems, events: [], sessionId: 's1' });
    assert.equal(turns.length, 2);
    assert.equal(turns[0].id, 'deepseek-s1-turn-dup', 'first occurrence keeps the canonical turn id format');
    assert.notEqual(turns[0].id, turns[1].id, 'duplicate user ids must yield unique turn ids');
    assert.equal(new Set(turns.map(turn => turn.id)).size, 2);
    const itemIds = turns.flatMap(turn => turn.items.map(item => item.id));
    assert.equal(new Set(itemIds).size, itemIds.length, 'duplicate item ids must yield unique projected item ids');
    const forkEntries = forkEntriesByTurnId(turns);
    assert.equal(forkEntries.size, 2, 'distinct turn ids do not overwrite forkEntriesByTurnId ordinals');
    assert.equal(forkEntries.get(turns[0].id), 1);
    assert.equal(forkEntries.get(turns[1].id), 2);
  }

  console.log('deepseek_pairing_anchors: ok');
} finally {
  rmSync(temp, { recursive: true, force: true });
}
