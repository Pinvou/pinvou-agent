// Markdown race-decoupled modules: direct unit tests (round-7 review M-2).
//
// The five React-decoupled modules under src/features/artifacts/
// (markdown-reload-controller, markdown-reload-result,
// markdown-save-confirmation, markdown-draft-cache,
// markdown-callback-ownership) carry the whole reload/save race policy for
// the artifacts editor, but until now their invalidation predicates were
// exercised only end-to-end by the browser smoke and the navigation gate
// test — a regression in any single predicate passed CI. These tests pin
// each documented predicate directly.
//
// The controller tests drive `createMarkdownReload` with deferred promises,
// mirroring the interleavings its header documents: reload-during-save,
// save-during-reload, navigation-during-reload, external flush, notify-seq,
// generation supersession, and the read-failure mapping.

import { test } from 'node:test';
import assert from 'node:assert/strict';

import { createMarkdownReload } from '../src/features/artifacts/markdown-reload-controller.mjs';
import { mapMarkdownReloadResult } from '../src/features/artifacts/markdown-reload-result.mjs';
import {
  planMarkdownSaveConfirmation,
  isMarkdownFlushSettled,
  mayDiscardMarkdownDraft,
  settleMarkdownSaveOutcome,
} from '../src/features/artifacts/markdown-save-confirmation.mjs';
import {
  rememberMarkdownDraft,
  discardMarkdownDraft,
  peekRestorableMarkdownDraft,
  migrateMarkdownDraftKey,
} from '../src/features/artifacts/markdown-draft-cache.mjs';
import { isOwnedByCurrentEditor } from '../src/features/artifacts/markdown-callback-ownership.mjs';

const deferred = () => {
  let resolve;
  let reject;
  const promise = new Promise((resolveFn, rejectFn) => { resolve = resolveFn; reject = rejectFn; });
  return { promise, resolve, reject };
};

const cleanSnapshot = (overrides = {}) => ({
  path: '/doc.md',
  canRead: true,
  domPending: false,
  dirty: false,
  savedVersion: 1,
  writeInFlight: false,
  ...overrides,
});

// ===================== markdown-reload-result =====================

test('mapMarkdownReloadResult maps every contract value by strict equality', () => {
  // `true` → clear, `false` → conflict banner, 'read_failed' → retry banner,
  // everything else (stale/undefined/unknown truthy strings) → keep. The
  // mapping must not short-circuit on truthiness: 'read_failed' is truthy
  // and must not clear the banner.
  assert.equal(mapMarkdownReloadResult(true), 'clear');
  assert.equal(mapMarkdownReloadResult(false), 'modified');
  assert.equal(mapMarkdownReloadResult('read_failed'), 'read_failed');
  assert.equal(mapMarkdownReloadResult('stale'), 'keep');
  const absent = void 0;
  assert.equal(mapMarkdownReloadResult(absent), 'keep');
  assert.equal(mapMarkdownReloadResult('some-other-truthy'), 'keep');
});

// ===================== markdown-callback-ownership =====================

test('isOwnedByCurrentEditor requires both keys and rejects cleared selections', () => {
  const base = { callbackSession: 7, liveSession: 7, callbackPath: '/doc.md', livePath: '/doc.md' };
  assert.equal(isOwnedByCurrentEditor(base), true);
  assert.equal(isOwnedByCurrentEditor({ ...base, liveSession: 8 }), false, 'session mismatch voids');
  assert.equal(isOwnedByCurrentEditor({ ...base, livePath: '/other.md' }), false, 'path mismatch voids');
  // Cleared selection: sel emptied mid-await → livePath absent (undefined)
  // → never owned.
  const cleared = { ...base };
  delete cleared.livePath; // sel emptied mid-await → livePath absent
  assert.equal(isOwnedByCurrentEditor(cleared), false);
  // Case-sensitivity is deliberate: two case-variant names are two artifacts.
  assert.equal(isOwnedByCurrentEditor({ ...base, livePath: '/DOC.md' }), false);
});

// ===================== markdown-draft-cache =====================

test('draft cache restores only when the recorded baseline still matches disk', () => {
  rememberMarkdownDraft('/cache-a.md', 'draft text', 'baseline-1');
  assert.equal(peekRestorableMarkdownDraft('/cache-a.md', 'baseline-1'), 'draft text');
  // Disk moved on while the panel was closed → record invalidated and cleared.
  assert.equal(peekRestorableMarkdownDraft('/cache-a.md', 'external-update'), undefined);
  assert.equal(
    peekRestorableMarkdownDraft('/cache-a.md', 'baseline-1'),
    undefined,
    'the invalidated record must not resurrect on the next peek',
  );
});

test('draft cache distinguishes an empty draft from an absent record', () => {
  rememberMarkdownDraft('/cache-empty.md', '', 'baseline-e');
  assert.equal(peekRestorableMarkdownDraft('/cache-empty.md', 'baseline-e'), '');
  assert.ok(peekRestorableMarkdownDraft('/cache-missing.md', 'anything') === undefined);
});

test('draft cache discards explicitly and ignores malformed registrations', () => {
  rememberMarkdownDraft('/cache-d.md', 'keep me', 'b');
  discardMarkdownDraft('/cache-d.md');
  const absent = void 0;
  assert.ok(peekRestorableMarkdownDraft('/cache-d.md', 'b') === absent);
  discardMarkdownDraft(absent); // no-op, must not throw
  rememberMarkdownDraft('', 'text', 'b'); // no path → ignored
  rememberMarkdownDraft('/cache-bad.md', null, 'b'); // non-string text → ignored
  assert.equal(peekRestorableMarkdownDraft('/cache-bad.md', 'b'), undefined);
});

test('draft cache evicts the oldest record beyond the cap of 8', () => {
  const paths = Array.from({ length: 9 }, (_, index) => `/cache-lru-${index}.md`);
  paths.forEach((path, index) => rememberMarkdownDraft(path, `text-${index}`, `base-${index}`));
  assert.equal(peekRestorableMarkdownDraft(paths[0], 'base-0'), undefined, 'oldest evicted');
  assert.equal(peekRestorableMarkdownDraft(paths[8], 'base-8'), 'text-8', 'newest kept');
});

test('draft cache migrates the record at the path-form swap point', () => {
  // round-13 F-12：查找回归逐字等值；rel→abs 换形由换形发生点
  // （artifact-tracker trackArtifact / mergeHydratedArtifacts）经
  // migrateMarkdownDraftKey 显式迁移——归属由换形点的「同名同一文件」
  // 语义天然保证，跨文件误绑从根上消失（round-12 的后缀关系回退会把
  // `notes.md` 相对键命中任意会话以 `/notes.md` 结尾的绝对键，基线巧合
  // 时把别人的草稿写进错误文件、基线不符时把别人的救援草稿作废）。
  rememberMarkdownDraft('artifacts/notes.md', 'unsaved draft', 'baseline-swap');
  migrateMarkdownDraftKey('artifacts/notes.md', '/home/u/proj/artifacts/notes.md');
  assert.equal(
    peekRestorableMarkdownDraft('/home/u/proj/artifacts/notes.md', 'baseline-swap'),
    'unsaved draft',
    'the migrated record must be found under the new-form key',
  );
  assert.equal(
    peekRestorableMarkdownDraft('artifacts/notes.md', 'baseline-swap'),
    undefined,
    'the old-form key must be gone after the migration',
  );
  // 新形键已有记录时以新形为准（重挂后的编辑器在新形下登记的是当前
  // 会话的最新草稿——迁移不得覆盖它）。
  rememberMarkdownDraft('/home/u/proj/artifacts/other.md', 'new-form draft', 'base-2');
  rememberMarkdownDraft('artifacts/other.md', 'old-form draft', 'base-2');
  migrateMarkdownDraftKey('artifacts/other.md', '/home/u/proj/artifacts/other.md');
  assert.equal(
    peekRestorableMarkdownDraft('/home/u/proj/artifacts/other.md', 'base-2'),
    'new-form draft',
    'an existing new-form record wins over the migrated one',
  );
  assert.equal(
    peekRestorableMarkdownDraft('artifacts/other.md', 'base-2'),
    undefined,
    'the stale old-form record must be dropped',
  );
  // 迁移之后 remember/discard/peek 回到同一逐字键：净零撤销的
  // discard（旧形幽灵键场景，F-43/C1）可以真正删掉记录。
  discardMarkdownDraft('/home/u/proj/artifacts/other.md');
  assert.equal(
    peekRestorableMarkdownDraft('/home/u/proj/artifacts/other.md', 'base-2'),
    undefined,
    'an explicit discard after migration must kill the record (no ghost resurrection)',
  );
  // 换形发生在不同文件之间不得产生任何可见性（跨文件误绑的反向钉）。
  rememberMarkdownDraft('artifacts/solo.md', 'solo draft', 'base-3');
  migrateMarkdownDraftKey('artifacts/other.md', '/home/u/proj/artifacts/other.md');
  assert.equal(
    peekRestorableMarkdownDraft('/home/u/proj/artifacts/solo.md', 'base-3'),
    undefined,
    'a swap of another file must never expose this file’s draft under a different key',
  );
  assert.equal(
    peekRestorableMarkdownDraft('artifacts/solo.md', 'base-3'),
    'solo draft',
    'the unrelated record stays under its own exact key',
  );
  // 自注册钩子：换形发生点经 window.__PINVOU_MARKDOWN_DRAFT_REKEY__ 调
  // 用——同一入口（防止实现分叉）。
  if (typeof window !== 'undefined') {
    assert.equal(
      typeof window.__PINVOU_MARKDOWN_DRAFT_REKEY__,
      'function',
      'the swap sites call the self-registered rekey hook',
    );
    rememberMarkdownDraft('artifacts/hook.md', 'hook draft', 'base-4');
    window.__PINVOU_MARKDOWN_DRAFT_REKEY__('artifacts/hook.md', '/abs/hook.md');
    assert.equal(
      peekRestorableMarkdownDraft('/abs/hook.md', 'base-4'),
      'hook draft',
      'the hook must migrate exactly like the direct call',
    );
  }
});

// ===================== markdown-save-confirmation =====================

test('planMarkdownSaveConfirmation truth table splits the three outcomes', () => {
  // Settled: save covered the current draft, no unprojected input.
  assert.deepEqual(
    planMarkdownSaveConfirmation({ draftAdvanced: false, domPending: false }),
    { draftSettled: true, rebaseDraft: false, redraw: true, saveState: 'saved' },
  );
  // Draft advanced: keep the newer typing, rebase the cache baseline.
  assert.deepEqual(
    planMarkdownSaveConfirmation({ draftAdvanced: true, domPending: false }),
    { draftSettled: false, rebaseDraft: true, redraw: false, saveState: 'dirty' },
  );
  // Unprojected DOM input only: stay dirty, never redraw, no rebase.
  assert.deepEqual(
    planMarkdownSaveConfirmation({ draftAdvanced: false, domPending: true }),
    { draftSettled: false, rebaseDraft: false, redraw: false, saveState: 'dirty' },
  );
  assert.deepEqual(
    planMarkdownSaveConfirmation({ draftAdvanced: true, domPending: true }),
    { draftSettled: false, rebaseDraft: true, redraw: false, saveState: 'dirty' },
  );
});

test('flush reports success only when the write landed and the draft is settled', () => {
  assert.equal(isMarkdownFlushSettled({ saveOk: true, draftAdvanced: false, domPending: false }), true);
  assert.equal(isMarkdownFlushSettled({ saveOk: false, draftAdvanced: false, domPending: false }), false);
  assert.equal(isMarkdownFlushSettled({ saveOk: true, draftAdvanced: true, domPending: false }), false);
  assert.equal(isMarkdownFlushSettled({ saveOk: true, draftAdvanced: false, domPending: true }), false);
});

test('draft discard requires both settled write and a mounted editor', () => {
  assert.equal(mayDiscardMarkdownDraft({ draftSettled: true, editorMounted: true }), true);
  assert.equal(mayDiscardMarkdownDraft({ draftSettled: true, editorMounted: false }), false);
  assert.equal(mayDiscardMarkdownDraft({ draftSettled: false, editorMounted: true }), false);
});

test('settle defers panel delivery and cache rebase to an interleaved reload', () => {
  // No reload since write: normal settlement.
  assert.deepEqual(
    settleMarkdownSaveOutcome({ draftAdvanced: false, domPending: false, reloadedSinceWrite: false }),
    {
      draftSettled: true, rebaseDraft: false, redraw: true, saveState: 'saved',
      deliverToPanel: true,
    },
  );
  // A reload started after the write confirm: the reload side owns the disk
  // truth — the stale save snapshot must not reach the panel or the cache.
  assert.deepEqual(
    settleMarkdownSaveOutcome({ draftAdvanced: true, domPending: false, reloadedSinceWrite: true }),
    {
      draftSettled: false, rebaseDraft: false, redraw: false, saveState: 'dirty',
      deliverToPanel: false,
    },
  );
  assert.deepEqual(
    settleMarkdownSaveOutcome({ draftAdvanced: false, domPending: false, reloadedSinceWrite: true }),
    {
      draftSettled: true, rebaseDraft: false, redraw: true, saveState: 'saved',
      deliverToPanel: false,
    },
  );
});

// ===================== markdown-reload-controller =====================

test('reload adopts text plus info on a clean editor', async () => {
  let adopted = null;
  const reload = createMarkdownReload({
    readText: async () => 'disk text',
    fetchInfo: async () => ({ language: 'md' }),
    snapshot: () => cleanSnapshot(),
    adopt: (text, info) => { adopted = { text, info }; },
  });
  assert.equal(await reload(), true);
  assert.deepEqual(adopted, { text: 'disk text', info: { language: 'md' } });
});

test('reload refuses a dirty editor without force and never reads', async () => {
  let reads = 0;
  const reload = createMarkdownReload({
    readText: async () => { reads += 1; return 'x'; },
    fetchInfo: async () => null,
    snapshot: () => cleanSnapshot({ dirty: true }),
    adopt: () => {},
  });
  assert.equal(await reload(), false);
  assert.equal(reads, 0);
  // force bypasses the ENTRY gate only: the commit still refuses a draft
  // that is dirty at adopt time (the conflict banner is the honest outcome).
  assert.equal(await reload({ force: true }), false);
  assert.equal(reads, 1, 'force must have issued the read');
  assert.equal(reads, 1);
  // domPending counts as dirty.
  const domReload = createMarkdownReload({
    readText: async () => 'x',
    fetchInfo: async () => null,
    snapshot: () => cleanSnapshot({ domPending: true }),
    adopt: () => {},
  });
  assert.equal(await domReload(), false);
  // No path or unreadable → false.
  const noPath = createMarkdownReload({
    readText: async () => 'x',
    fetchInfo: async () => null,
    snapshot: () => cleanSnapshot({ path: null }),
    adopt: () => {},
  });
  assert.equal(await noPath(), false);
});

test('a newer reload supersedes an older in-flight one (generation)', async () => {
  const first = deferred();
  const adopted = [];
  const generation = { current: 0 };
  const reload = createMarkdownReload({
    readText: (path) => (path === '/first.md' ? first.promise : Promise.resolve('second text')),
    fetchInfo: async () => null,
    snapshot: () => cleanSnapshot({ path: '/first.md' }),
    adopt: (text) => { adopted.push(text); },
    generationRef: generation,
  });
  const firstRun = reload({ force: true });
  // A newer read for the same file starts: generation advances.
  generation.current += 1;
  first.resolve('stale first text');
  assert.equal(await firstRun, 'stale', 'the superseded read must void, not adopt');
  assert.deepEqual(adopted, []);
});

test('file switch, save commit, write-in-flight, and notify advance each void the read', async () => {
  const readGate = deferred();
  // The world must be clean at ENTRY and only flip while the read is in
  // flight — the commit-time snapshot is what the predicate inspects.
  const cases = [
    {
      name: 'file switched mid-await',
      flip: { path: '/switched.md' },
    },
    {
      name: 'save committed mid-await (savedVersion advanced)',
      flip: { savedVersion: 2 },
    },
    {
      name: 'write in flight at commit',
      flip: { writeInFlight: true },
    },
  ];
  for (const { name, flip } of cases) {
    let committed = false;
    const reload = createMarkdownReload({
      readText: async () => { await readGate.promise; committed = true; return 'disk text'; },
      fetchInfo: async () => null,
      snapshot: () => cleanSnapshot(committed ? flip : {}),
      adopt: () => {},
    });
    const run = reload({ force: true });
    readGate.resolve('disk text');
    assert.equal(await run, 'stale', name);
  }
  // notifySeq advanced while waiting (even without a new read) → stale.
  {
    const notifySeq = { current: 0 };
    const gate = deferred();
    const reload = createMarkdownReload({
      readText: () => gate.promise,
      fetchInfo: async () => null,
      snapshot: () => cleanSnapshot(),
      adopt: () => {},
      notifySeqRef: notifySeq,
    });
    const run = reload({ force: true });
    notifySeq.current = 5;
    gate.resolve('disk text');
    assert.equal(await run, 'stale', 'notify advanced mid-await');
  }
  // Same notify seq → not stale; adoption proceeds.
  {
    const notifySeq = { current: 3 };
    let adoptedText = null;
    const gate = deferred();
    const reload = createMarkdownReload({
      readText: () => gate.promise,
      fetchInfo: async () => null,
      snapshot: () => cleanSnapshot(),
      adopt: (text) => { adoptedText = text; },
      notifySeqRef: notifySeq,
    });
    const run = reload({ force: true });
    gate.resolve('disk text');
    assert.equal(await run, true);
    assert.equal(adoptedText, 'disk text');
  }
});

test('a draft that turns dirty during the await is a conflict, not an adoption', async () => {
  let dirty = false;
  const gate = deferred();
  let adopted = 0;
  const reload = createMarkdownReload({
    readText: () => gate.promise,
    fetchInfo: async () => null,
    snapshot: () => cleanSnapshot({ dirty }),
    adopt: () => { adopted += 1; },
  });
  const run = reload({ force: true });
  dirty = true;
  gate.resolve('disk text');
  assert.equal(await run, false, 'unprotected user input must surface the conflict banner');
  assert.equal(adopted, 0);
});

test('read failure maps to read_failed and defers to staleness', async () => {
  // Clean failure → read_failed with the retry entry preserved.
  const failing = createMarkdownReload({
    readText: async () => { throw new Error('io'); },
    fetchInfo: async () => null,
    snapshot: () => cleanSnapshot({ dirty: true }),
    adopt: () => {},
  });
  assert.equal(await failing({ force: true }), 'read_failed');

  // Failure with a superseded generation → stale (banner untouched).
  const generation = { current: 0 };
  const gate = deferred();
  const superseded = createMarkdownReload({
    readText: () => gate.promise,
    fetchInfo: async () => null,
    snapshot: () => cleanSnapshot(),
    adopt: () => {},
    generationRef: generation,
  });
  const run = superseded({ force: true });
  generation.current += 1;
  gate.reject(new Error('io'));
  assert.equal(await run, 'stale');

  // Failure with a save commit mid-await → stale, never a false conflict.
  let savedVersion = 1;
  const gate2 = deferred();
  const afterSave = createMarkdownReload({
    readText: () => gate2.promise,
    fetchInfo: async () => null,
    snapshot: () => cleanSnapshot({ savedVersion }),
    adopt: () => {},
  });
  const run2 = afterSave({ force: true });
  savedVersion = 2;
  gate2.reject(new Error('io'));
  assert.equal(await run2, 'stale');

  // round-13 F-74d（B7 审）：L14-2 的 catch 路径 notify-seq 核验此前
  // 无钉——重试读取在飞时来了更新的磁盘通知，故障返回必须按 'stale'
  // 让位（面板刚呈现的「外部更新未应用」横幅不得被 read_failed 顶掉）；
  // 删除控制器 catch 中的 notify-seq 让位行本用例必须变红。
  const notifySeq = { current: 0 };
  const gate3 = deferred();
  const supersededNotify = createMarkdownReload({
    readText: () => gate3.promise,
    fetchInfo: async () => null,
    snapshot: () => cleanSnapshot(),
    adopt: () => {},
    notifySeqRef: notifySeq,
  });
  const run3 = supersededNotify({ force: true });
  notifySeq.current = 7;
  gate3.reject(new Error('io'));
  assert.equal(await run3, 'stale', 'notify advanced mid-await must make even a read failure stale');
});

test('fetchInfo failure falls back to the fallback info and still adopts', async () => {
  let adopted = null;
  const reload = createMarkdownReload({
    readText: async () => 'disk text',
    fetchInfo: async () => { throw new Error('metadata io'); },
    snapshot: () => cleanSnapshot(),
    adopt: (text, info) => { adopted = { text, info }; },
    fallbackInfo: { language: 'fallback' },
  });
  assert.equal(await reload(), true);
  assert.deepEqual(adopted, { text: 'disk text', info: { language: 'fallback' } });
});
