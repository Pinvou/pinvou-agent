#!/usr/bin/env node
// Regression tests for review #9: anchor-less liveTurn rows survive the
// surplus pairing pool instead of being filtered out so an old orphan's
// terminal gets stamped onto the running turn.
import assert from 'node:assert/strict';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import vm from 'node:vm';
import { after, test } from 'node:test';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-fix940-ds-'));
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

after(() => {
  rmSync(temp, { recursive: true, force: true });
});

const { projectDeepSeekConversation } = await import(
  `${pathToFileURL(path.join(conversationDir, 'deepseek-conversation.js')).href}?t=${Date.now()}`
);

const userStart = (turnId, timestamp, extra = {}) => ({
  turn_id: turnId, event: 'user_start', timestamp, ...extra,
});
const assistantDone = (turnId, timestamp, status, extra = {}) => ({
  turn_id: turnId, event: 'assistant_done', timestamp, status, ...extra,
});
const bubbles = specs => {
  let id = 0;
  return specs.flatMap(spec => {
    id += 1;
    const user = { id, type: 'user', text: spec.text || `Q${id}` };
    if (spec.mi != null) user.messageIndex = spec.mi;
    if (spec.steered) user.steeredMidTurn = true;
    return [
      user,
      { id: 1000 + id, type: 'assistant', text: `A${id}`, html: `<p>A${id}</p>` },
    ];
  });
};
const project = ({ chatItems, events, busy = false, restoredBusy = false, sessionId = 'fix940-ds' }) =>
  projectDeepSeekConversation({
    chatItems, busy, restoredBusy, thinking: null, language: 'en',
    sessionId, timelineEvents: events,
  });

test('surplus pool: anchor-less live row beats an old Interrupted orphan on the running turn', () => {
  const chatItems = bubbles([{ mi: 0 }, { mi: 2 }]);
  const events = [
    userStart('history', 5, { ui_turn_index: 0 }),
    assistantDone('history', 8, 'Completed'),
    userStart('old-orphan', 10),
    assistantDone('old-orphan', 15, 'Interrupted', { error: 'interrupted old attempt' }),
    userStart('live-run', 20, { live: true }),
  ];
  const { turns } = project({ chatItems, events });
  assert.equal(turns[0].status, 'Completed');
  assert.equal(turns[1].status, 'running');
  assert.equal(turns[1].startedAt, 20);
  assert.equal(turns[1].completedAt, null);
  assert.equal(turns[1].error, null);
  assert.equal(turns[1].lifecycleKnown, true);
});

test('surplus pool: 1 live + multiple old closed and non-live open records never stamps stale terminals', () => {
  const chatItems = bubbles([{ mi: 0 }, { mi: 2 }, { mi: 4 }]);
  const events = [
    userStart('history', 5, { ui_turn_index: 0 }),
    assistantDone('history', 8, 'Completed'),
    userStart('old-fail', 10),
    assistantDone('old-fail', 12, 'Failed', { error: 'old failure' }),
    userStart('old-crash', 13),
    userStart('old-int', 14),
    assistantDone('old-int', 16, 'Interrupted', { error: 'old interrupt' }),
    userStart('live-run', 30, { live: true }),
  ];
  const { turns } = project({ chatItems, events });
  assert.equal(turns[0].status, 'Completed');
  assert.notEqual(turns[1].status, 'Interrupted');
  assert.notEqual(turns[1].status, 'Failed');
  assert.equal(turns[1].error, null);
  assert.equal(turns[2].status, 'running');
  assert.equal(turns[2].startedAt, 30);
  assert.equal(turns[2].completedAt, null);
});

test('surplus pool: multiple live rows pair running and ignore closed orphans', () => {
  const chatItems = bubbles([{ mi: 0 }, { mi: 2 }]);
  const events = [
    userStart('old-int', 10),
    assistantDone('old-int', 12, 'Interrupted', { error: 'old interrupt' }),
    userStart('live-a', 20, { live: true }),
    userStart('live-b', 30, { live: true }),
  ];
  const { turns } = project({ chatItems, events });
  assert.equal(turns.length, 2);
  assert.equal(turns[0].status, 'running');
  assert.equal(turns[0].startedAt, 20);
  assert.equal(turns[0].completedAt, null);
  assert.equal(turns[1].status, 'running');
  assert.equal(turns[1].startedAt, 30);
  assert.equal(turns[1].completedAt, null);
});

test('surplus pool: more live rows than unassigned turns still renders running, never an old terminal', () => {
  const chatItems = bubbles([{ mi: 0 }, { mi: 2 }]);
  const events = [
    userStart('history', 5, { ui_turn_index: 0 }),
    assistantDone('history', 8, 'Completed'),
    userStart('old-int', 10),
    assistantDone('old-int', 12, 'Interrupted', { error: 'old interrupt' }),
    userStart('live-a', 20, { live: true }),
    userStart('live-b', 30, { live: true }),
  ];
  const { turns } = project({ chatItems, events });
  assert.equal(turns[0].status, 'Completed');
  assert.equal(turns[1].status, 'running');
  assert.equal(turns[1].completedAt, null);
  assert.equal(turns[1].error, null);
  assert.ok(turns[1].startedAt === 20 || turns[1].startedAt === 30);
});

test('surplus pool: surplusAtTail FIFO orientation with an outside anchored live claim prefers live rows', () => {
  const chatItems = bubbles([{ mi: 0 }, { mi: 4 }, { steered: true, text: 'queued' }]);
  const events = [
    userStart('old-int', 10),
    assistantDone('old-int', 15, 'Interrupted', { error: 'old interrupt' }),
    userStart('pool-live', 20, { live: true }),
    userStart('anchored-live', 30, { live: true, message_index: 4 }),
  ];
  const { turns } = project({ chatItems, events, busy: true });
  assert.equal(turns[0].status, 'running');
  assert.equal(turns[0].startedAt, 20);
  assert.equal(turns[0].completedAt, null);
  assert.equal(turns[0].error, null);
  assert.equal(turns[1].completedAt, null);
  assert.notEqual(turns[1].status, 'Interrupted');
  assert.equal(turns[2].status, 'running');
});

test('non-surplus behavior unchanged: records <= unassigned turns pairs the pool as before', () => {
  const chatItems = bubbles([{ mi: 0 }, { mi: 2 }, { mi: 4 }]);
  const events = [
    userStart('old-int', 10),
    assistantDone('old-int', 15, 'Interrupted', { error: 'old interrupt' }),
    userStart('live-run', 20, { live: true }),
  ];
  const { turns } = project({ chatItems, events });
  assert.equal(turns[0].lifecycleKnown, false);
  assert.equal(turns[1].status, 'Interrupted');
  assert.equal(turns[1].completedAt, 15);
  assert.equal(turns[2].status, 'running');
  assert.equal(turns[2].startedAt, 20);
});

test('surplus without live rows unchanged: still filters non-terminal open rows out', () => {
  const chatItems = bubbles([{ mi: 0 }, { mi: 2 }]);
  const events = [
    userStart('history', 5, { ui_turn_index: 0 }),
    assistantDone('history', 8, 'Completed'),
    userStart('open-crash', 10),
    userStart('old-ok', 20),
    assistantDone('old-ok', 25, 'Completed'),
  ];
  const { turns } = project({ chatItems, events });
  assert.equal(turns[1].status, 'Completed');
  assert.equal(turns[1].completedAt, 25);
  assert.equal(turns[1].lifecycleKnown, true);
});
