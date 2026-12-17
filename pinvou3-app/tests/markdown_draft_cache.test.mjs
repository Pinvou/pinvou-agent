#!/usr/bin/env node
// 未投影 DOM 编辑缓存(pendingHtml)的单元测试(审阅 P2 @3c0a43d01 跟进):
// 懒转换器超时/不可用时 saveNow 登记原始 DOM 状态,重挂实例按同一条基线
// 对账纪律还原。覆盖登记/读取往返、普通草稿覆盖升级、基线失效与迁移。
import assert from 'node:assert/strict';
import test from 'node:test';
import {
  rememberMarkdownDraft,
  rememberPendingHtmlDraft,
  discardMarkdownDraft,
  peekRestorableMarkdownDraft,
  peekRestorableMarkdownDraftHtml,
  migrateMarkdownDraftKey,
} from '../src/features/artifacts/markdown-draft-cache.mjs';

test('a pending-html record restores through both peek halves', () => {
  const disk = 'saved body';
  rememberPendingHtmlDraft('/tmp/a.md', '<p>saved body</p><p>typed more</p>', disk);
  assert.equal(
    peekRestorableMarkdownDraft('/tmp/a.md', disk),
    disk,
    'the text half restores the disk baseline so the editor mounts idle-then-dirty',
  );
  assert.equal(
    peekRestorableMarkdownDraftHtml('/tmp/a.md', disk),
    '<p>saved body</p><p>typed more</p>',
    'the html half restores the raw contenteditable state',
  );
});

test('a plain markdown record has no pending-html half', () => {
  rememberMarkdownDraft('/tmp/b.md', 'typed draft', 'saved body');
  assert.equal(peekRestorableMarkdownDraft('/tmp/b.md', 'saved body'), 'typed draft');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/b.md', 'saved body'), undefined);
});

test('a stale baseline invalidates both halves and deletes the record', () => {
  rememberPendingHtmlDraft('/tmp/c.md', '<p>stale</p>', 'old disk');
  assert.equal(peekRestorableMarkdownDraft('/tmp/c.md', 'new disk'), undefined);
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/c.md', 'old disk'), undefined);
});

test('a later plain remember upgrades the record and drops the pending html', () => {
  const disk = 'saved body';
  rememberPendingHtmlDraft('/tmp/d.md', '<p>unprojected</p>', disk);
  // 转换器就绪后投影回调登记普通草稿:pendingHtml 半边必须随之消失。
  rememberMarkdownDraft('/tmp/d.md', 'projected draft', disk);
  assert.equal(peekRestorableMarkdownDraft('/tmp/d.md', disk), 'projected draft');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/d.md', disk), undefined);
});

test('discard clears both halves', () => {
  const disk = 'saved body';
  rememberPendingHtmlDraft('/tmp/e.md', '<p>x</p>', disk);
  discardMarkdownDraft('/tmp/e.md');
  assert.equal(peekRestorableMarkdownDraft('/tmp/e.md', disk), undefined);
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/e.md', disk), undefined);
});

test('migration carries the pending-html half to the new key', () => {
  const disk = 'saved body';
  rememberPendingHtmlDraft('/tmp/old.md', '<p>kept</p>', disk);
  migrateMarkdownDraftKey('/tmp/old.md', '/tmp/new.md');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/new.md', disk), '<p>kept</p>');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/old.md', disk), undefined);
});

test('missing path or non-string html is ignored', () => {
  rememberPendingHtmlDraft('', '<p>x</p>', 'disk');
  rememberPendingHtmlDraft('/tmp/f.md', null, 'disk');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/f.md', 'disk'), undefined);
});
