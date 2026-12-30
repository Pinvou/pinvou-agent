import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dictEn } from '../src/shared/i18n/en.js';
import { dictJa } from '../src/shared/i18n/ja.js';
import { dictZh } from '../src/shared/i18n/zh.js';
import { runSessionBatch, sessionRoute } from '../src/shared/session-management.js';

assert.equal(sessionRoute({ id: 'chat-1' }), 'chat');
assert.equal(sessionRoute({ id: 'sched-1', scheduledRun: { id: 'run-1' } }), 'scheduled');
assert.equal(sessionRoute({ id: 'codex-1', taskKind: 'codex' }), 'codex');

const calls = [];
const archiveResult = await runSessionBatch([
  { id: 'chat-1', taskKind: 'regular' },
  { id: 'codex-1', taskKind: 'codex' },
], 'archive', {
  archive: async id => {
    await Promise.resolve();
    calls.push(`archive:${id}`);
    return true;
  },
  archiveCodex: async id => {
    await Promise.resolve();
    calls.push(`archiveCodex:${id}`);
    return true;
  },
});
assert.deepEqual(calls.sort(), ['archive:chat-1', 'archiveCodex:codex-1']); // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic string order is the assertion's expectation
assert.deepEqual(archiveResult, { total: 2, succeeded: 2, failed: 0, evicted: 0 });

// PR #1025 评审 P2：bridge 以 'evicted'（保留策略淘汰）收场的归档既不算失败
// 也不算可还原成功，单独计数供调用方决定是否点亮指向已收纳列表的 toast。
const evictedResult = await runSessionBatch([
  { id: 'chat-kept' },
  { id: 'chat-evicted' },
  { id: 'chat-failed' },
], 'archive', {
  archive: async id => {
    if (id === 'chat-evicted') return 'evicted';
    if (id === 'chat-failed') return false;
    return true;
  },
});
assert.deepEqual(evictedResult, { total: 3, succeeded: 1, failed: 1, evicted: 1 });

// PR #1025 review P2 round 6: a mixed batch (retained success + eviction)
// must expose BOTH counters so the summary can report the eviction notice
// next to the Archived toast instead of collapsing into one of them; a pure
// eviction batch (zero successes, several evictions) is the shape that feeds
// the count-aware pill copy in the UI.
const mixedResult = await runSessionBatch([
  { id: 'chat-kept-1' },
  { id: 'chat-kept-2' },
  { id: 'chat-evicted-1' },
  { id: 'chat-evicted-2' },
], 'archive', {
  archive: async id => (id.includes('evicted') ? 'evicted' : true),
});
assert.deepEqual(mixedResult, { total: 4, succeeded: 2, failed: 0, evicted: 2 });

const evictedOnlyResult = await runSessionBatch([
  { id: 'chat-evicted-1' },
  { id: 'chat-evicted-2' },
], 'archive', {
  archive: async () => 'evicted',
});
assert.deepEqual(evictedOnlyResult, { total: 2, succeeded: 0, failed: 0, evicted: 2 });

// PR #1025 review P2 round 6: the batch summary lives in main.jsx's
// handleBatchArchiveSessions (component state, not directly unit-testable),
// so per repo convention the wiring is pinned at source level. Pins run on
// comment-stripped text: a branch commented out in the source must not
// satisfy them (same strip as ui_language_coverage).
const stripComments = text => text
  .replace(/\/\*[\s\S]*?\*\//g, comment => comment.replace(/[^\n]/g, ''))
  .split('\n')
  .map(line => line.replace(/\/\/.*$/, ''))
  .join('\n');
const strippedMain = stripComments(
  readFileSync(new URL('../src/app/main.jsx', import.meta.url), 'utf8'),
);
const batchArchiveHandler = strippedMain.slice(
  strippedMain.indexOf('async function handleBatchArchiveSessions'),
  strippedMain.indexOf('async function handleBatchDeleteSessions'),
);
assert.ok(batchArchiveHandler.includes('runSessionBatch'), 'the sliced batch handler must be the archive one');

// Archived/View stays scoped to retained archives.
assert.match(batchArchiveHandler, /if \(result\.succeeded > 0\) setArchiveToast\(true\);/);
// The eviction notice is an independent branch: a mixed batch must not lose
// it to the success arm. One eviction keeps the round-1 singular copy; two
// or more report the count through the batch key.
assert.match(
  batchArchiveHandler,
  /if \(result\.evicted > 0\) \{\s*setSettingsToast\(result\.evicted === 1\s*\?\s*t\.archiveRetentionRemoved\s*:\s*t\.archiveRetentionBatchRemoved\(result\.evicted\)\);\s*\}/,
);
// The collapsed else-if shape must not come back: it hid the eviction notice
// whenever the success branch applied (the exact round-6 P2).
assert.doesNotMatch(batchArchiveHandler, /else if \(result\.evicted/);

// The batch copy must exist in all three locales as a function (zh is the
// parity baseline; ui_language_coverage catches a missing en/ja key, this
// pins the shape and the rendered count anchors), and the round-1 singular
// notice must keep its own non-empty copy in every locale.
for (const [locale, dict, anchor] of [
  ['en', dictEn, '2 sessions were removed by retention'],
  ['zh', dictZh, '2 个会话已被保留策略清理'],
  ['ja', dictJa, '2 件のセッションが保持ポリシーにより削除'],
]) {
  assert.equal(typeof dict.archiveRetentionBatchRemoved, 'function', `${locale}.archiveRetentionBatchRemoved must be a function`);
  assert.ok(
    dict.archiveRetentionBatchRemoved(2).includes(anchor),
    `${locale}.archiveRetentionBatchRemoved(2) must carry its count anchor "${anchor}"`,
  );
  assert.ok(
    typeof dict.archiveRetentionRemoved === 'string' && dict.archiveRetentionRemoved.trim().length > 0,
    `${locale}.archiveRetentionRemoved must keep its non-empty singular copy`,
  );
}

const partialResult = await runSessionBatch([
  { id: 'chat-ok' },
  { id: 'chat-false' },
  { id: 'chat-rejected' },
], 'delete', {
  delete: async id => {
    if (id === 'chat-false') return false;
    if (id === 'chat-rejected') throw new Error('backend failed');
    return true;
  },
});
assert.deepEqual(partialResult, { total: 3, succeeded: 1, failed: 2, evicted: 0 });

const missingHandlerResult = await runSessionBatch([{ id: 'chat-1' }], 'restore', {});
assert.deepEqual(missingHandlerResult, { total: 1, succeeded: 0, failed: 1, evicted: 0 });

console.log('session management logic tests passed');
