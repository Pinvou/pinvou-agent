// Block-prefix + mid-payload mark recognition for queued envelopes (provenanceAwarePayloadEnvelope).
//
// The legacy implementation gated the block-aware path behind `bare === requested`,
// but stripSceneProvenanceMark removes the first mark anywhere in the string, so
// `bare === requested` implied "no mark at all" and the inner `strippedRest !== rest`
// branch was dead code. Queued text shaped as block prefix + mid-payload mark
// (scheduled-task guide prefix + mention block + scene mark) was therefore refused.
// The current implementation detects the block prefix independently of the strip result.
//
// Sandbox loading mirrors queued_scene_edit_provenance.test.mjs (stacked in #941):
// load the shared base first, then attach the features surface on the window global
// that classic bridges cannot import directly.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';

import { buildSessionMentionBlock, splitSessionMentionBlock } from '../src/features/chat/session-mention.js';
import {
  stripSceneProvenanceMark,
  splitScenePayload,
  sceneDisplayBody,
  rebuildAutomaticPromptBody,
} from '../src/features/chat/scene-payload.js';
import {
  SCENE_ATTACHMENT_PROMPT_COPY,
  SCENE_COMPOSER_MARK,
  markSceneComposerBody,
} from '../src/shared/scene-attachment-prompt-copy.js';
import {
  SUFFIX_SCENE_ROUTES,
  createDocumentWritingMessageMeta,
  scenePayloadSuffix,
} from '../src/features/chat/work-scene-routes.js';
import {
  DEFAULT_PERSONAL_WORKBENCH_PROMPT,
  PERSONAL_WORKBENCH_REQUEST_MARK,
  createPersonalWorkbenchMessageMeta,
} from '../src/features/chat/personal-workbench-scene.js';

function loadSharedHelpers() {
  const ctx = { window: {}, console };
  vm.createContext(ctx);
  vm.runInContext(
    readFileSync(new URL('../src/shared/bridge-shared-helpers.js', import.meta.url), 'utf8').replace(/\r\n/g, '\n'),
    ctx,
  );
  ctx.window.__PINVOU_SESSION_MENTION__ = { splitSessionMentionBlock, buildSessionMentionBlock };
  ctx.window.__PINVOU_SCENE_PAYLOAD__ = { stripSceneProvenanceMark, sceneDisplayBody, rebuildAutomaticPromptBody };
  return { ctx, shared: ctx.window.PinvouBridgeShared.create('tauriChat', {}) };
}

test('guide prefix + mention block + mid mark envelope rebuilds in send order', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const sceneMeta = createDocumentWritingMessageMeta(markSceneComposerBody('标题', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const requested = block + String(sceneMeta.pinvouPayloadText).trim();
  const meta = { pinvouScene: sceneMeta.pinvouScene, pinvouPayloadText: requested };
  const payloadText = guide + '\n\n' + requested;
  const item = shared.makeQueuedMessage(1, block + '标题', payloadText, '标题', [], meta, true);

  const route = SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing');
  const suffix = scenePayloadSuffix(route.context, route.audit);

  assert.ok(item.payloadEnvelope, 'guide + block + mark envelope must be built');
  assert.equal(item.payloadEnvelope.blockAware, true, 'block shape stays block-aware');
  assert.equal(item.payloadEnvelope.head, guide + '\n\n', 'payload segment ahead of the block rides as head');
  assert.equal(item.payloadEnvelope.before, SCENE_COMPOSER_MARK, 'the provenance mark stays in before');
  assert.equal(item.payloadEnvelope.after, suffix, 'scene wrap suffix stays in after');

  assert.ok(item.metaPayloadEnvelope, 'meta envelope is required by editQueued alongside payloadEnvelope');
  assert.equal(item.metaPayloadEnvelope.blockAware, true, 'meta envelope stays block-aware');
  assert.equal(item.metaPayloadEnvelope.head, '', 'meta pinvouPayloadText starts at the block without guide');
  assert.equal(item.metaPayloadEnvelope.before, SCENE_COMPOSER_MARK, 'meta envelope keeps mark in before');
  assert.equal(item.metaPayloadEnvelope.after, suffix, 'meta envelope keeps suffix in after');

  const newBlock = buildSessionMentionBlock([{ sessionId: 'sess-b', title: '销量简报' }]);
  const edited = '把标题改成季度回顾';
  const rebuilt = shared.rebuiltQueuedPayload(item, newBlock + edited);
  assert.equal(
    rebuilt,
    guide + '\n\n' + newBlock + SCENE_COMPOSER_MARK + edited + suffix,
    'rebuild keeps the send-time shape: guide, new block, mark, new body, wrap',
  );
  assert.equal(
    shared.rebuiltQueuedMetaPayload(item, newBlock + edited),
    newBlock + SCENE_COMPOSER_MARK + edited + suffix,
    'meta rebuild keeps mark/body/wrap and never re-embeds the guide head',
  );
  assert.equal(
    (rebuilt.match(/## Referenced chats/g) || []).length,
    1,
    'exactly one injection block after the rebuild',
  );
});

test('unmarked plain queued text does not enter the block-aware envelope (legacy behavior kept)', () => {
  const { shared } = loadSharedHelpers();
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const requested = block + '普通正文';
  const item = shared.makeQueuedMessage(1, block + '普通正文', requested, '普通正文', [], { pinvouPayloadText: requested }, false);
  // Without a mark the legacy head envelope still applies, unaffected by the earlier block-prefix check.
  assert.ok(item.payloadEnvelope, 'unmarked queued text still gets an envelope');
  assert.notEqual(item.payloadEnvelope.blockAware, true, 'unmarked text does not claim the block-aware shape');
  assert.equal(item.payloadEnvelope.before, '');
  assert.equal(item.payloadEnvelope.after, '');
  assert.equal(shared.rebuiltQueuedPayload(item, block + '改后正文'), block + '改后正文');
});

test('unmarked guide-prefixed block text rebuild preserves guide and original bytes (non-blockAware)', () => {
  const { shared } = loadSharedHelpers();
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const guide = '【定时任务创建指南】请确认以下参数。';
  const requested = block + '普通正文';
  const item = shared.makeQueuedMessage(1, requested, guide + '\n\n' + requested, '普通正文', [], { pinvouPayloadText: requested }, false);

  assert.ok(item.payloadEnvelope, 'guide-prefixed unmarked text gets legacy envelope');
  assert.notEqual(item.payloadEnvelope.blockAware, true);
  assert.equal(item.payloadEnvelope.before, guide + '\n\n', 'guide prefix stays in before');
  assert.equal(item.payloadEnvelope.after, '', 'body sits at the tail of stored payload');

  const newBlock = buildSessionMentionBlock([{ sessionId: 'sess-b', title: '销量简报' }]);
  const outgoing = newBlock + '改后正文';
  assert.equal(shared.rebuiltQueuedPayload(item, outgoing), guide + '\n\n' + outgoing, 'payload rebuild preserves guide bytes');
  assert.equal(shared.rebuiltQueuedMetaPayload(item, outgoing), outgoing, 'meta rebuild has no guide affix');
});

test('personal workbench mid-rest mark (mark after prompt and 用户需求) rebuilds via block-aware envelope', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const workbenchMeta = createPersonalWorkbenchMessageMeta(markSceneComposerBody('理财', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const requested = block + String(workbenchMeta.pinvouPayloadText).trim();
  const item = shared.makeQueuedMessage(
    1, block + '理财', guide + '\n\n' + requested, '理财', [],
    { ...workbenchMeta, pinvouPayloadText: requested }, true,
  );

  const scaffoldAndMark = DEFAULT_PERSONAL_WORKBENCH_PROMPT + PERSONAL_WORKBENCH_REQUEST_MARK + SCENE_COMPOSER_MARK;
  assert.ok(item.payloadEnvelope, 'workbench mid-rest mark envelope must be built');
  assert.equal(item.payloadEnvelope.blockAware, true);
  assert.equal(item.payloadEnvelope.head, guide + '\n\n');
  assert.equal(item.payloadEnvelope.blockPrefix, block);
  assert.equal(item.payloadEnvelope.before, scaffoldAndMark, 'before spans scaffold plus machine mark, not markLength bytes');
  assert.equal(item.payloadEnvelope.after, '', 'body sits at tail of workbench payload');

  const newBlock = buildSessionMentionBlock([{ sessionId: 'sess-b', title: '销量简报' }]);
  assert.equal(
    shared.rebuiltQueuedPayload(item, newBlock + '基金'),
    guide + '\n\n' + newBlock + scaffoldAndMark + '基金',
  );
  assert.equal(
    shared.rebuiltQueuedMetaPayload(item, newBlock + '基金'),
    newBlock + scaffoldAndMark + '基金',
  );
});

test('body carrying a second literal composer mark only strips the first machine mark', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const route = SUFFIX_SCENE_ROUTES.find(r => r.key === 'document-writing');
  const suffix = scenePayloadSuffix(route.context, route.audit);
  const bodyWithMark = '标题 ' + SCENE_COMPOSER_MARK + ' 保留';
  assert.equal(stripSceneProvenanceMark(SCENE_COMPOSER_MARK + bodyWithMark), bodyWithMark, 'strip removes first mark only');

  const sceneMeta = createDocumentWritingMessageMeta(markSceneComposerBody(bodyWithMark, SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const requested = block + String(sceneMeta.pinvouPayloadText).trim();
  const meta = { pinvouScene: sceneMeta.pinvouScene, pinvouPayloadText: requested };
  const item = shared.makeQueuedMessage(1, block + bodyWithMark, guide + '\n\n' + requested, bodyWithMark, [], meta, true);

  assert.ok(item.payloadEnvelope, 'envelope built despite second literal mark in body');
  assert.equal(item.payloadEnvelope.blockAware, true);
  assert.equal(item.payloadEnvelope.head, guide + '\n\n');
  assert.equal(item.payloadEnvelope.before, SCENE_COMPOSER_MARK, 'only first machine mark sits in before');
  assert.equal(item.payloadEnvelope.after, suffix, 'body including second literal mark is inside anchor');

  const newBlock = buildSessionMentionBlock([{ sessionId: 'sess-b', title: '销量简报' }]);
  assert.equal(
    shared.rebuiltQueuedPayload(item, newBlock + '新正文'),
    guide + '\n\n' + newBlock + SCENE_COMPOSER_MARK + '新正文' + suffix,
  );
  assert.equal(
    shared.rebuiltQueuedMetaPayload(item, newBlock + '新正文'),
    newBlock + SCENE_COMPOSER_MARK + '新正文' + suffix,
  );
});

test('refuses block-aware envelope and falls back when inner candidate offsets fail byte-verify', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  // rest = 'ab' + mark + 'cd': after stripping the mark both ends read 'abcd',
  // but the offsets land inside the mark; only payload.startsWith(innerBody, bodyStart)
  // rejects the wrong anchor.
  const requested = block + 'ab' + SCENE_COMPOSER_MARK + 'cd';
  const item = shared.makeQueuedMessage(1, block + 'abcd', guide + '\n\n' + requested, 'abcd', [], { pinvouPayloadText: requested }, false);

  assert.equal(item.payloadEnvelope, null, 'misaligned inner candidate fails byte-verify and has no safe fallback');
  assert.equal(shared.rebuiltQueuedPayload(item, block + '新正文'), null);
});

test('hasBlockPrefix only accepts a mention block at the head of requested (mid-string block is not sliced by block length)', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const requested = 'WRAPPER:\n' + block + SCENE_COMPOSER_MARK + '标题';
  const item = shared.makeQueuedMessage(1, block + '标题', guide + '\n\n' + requested, '标题', [], { pinvouPayloadText: requested }, false);

  assert.equal(item.payloadEnvelope, null, 'block embedded mid-requested is refused rather than sliced at blockText.length');
  assert.equal(shared.rebuiltQueuedPayload(item, block + '新正文'), null);
});

test('bare marked path never returns a mis-anchored envelope when byte-verify fails', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const requested = 'ab' + SCENE_COMPOSER_MARK + 'cdef';
  const item = shared.makeQueuedMessage(1, 'abcd', guide + '\n\n' + requested, 'abcd', [], { pinvouPayloadText: requested }, false);

  assert.equal(item.payloadEnvelope, null, 'bare candidate whose mark is not at head fails byte-verify');
  assert.equal(shared.rebuiltQueuedPayload(item, '新正文'), null);
});

test('zero valid mention refs (empty refs with body) do not enter the block-aware envelope path', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const zeroRefBlock = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]).replace('sess-a', '');
  assert.equal(splitSessionMentionBlock(zeroRefBlock + '标题').refs.length, 0, 'fixture has matched block syntax but zero valid refs');
  const sceneMeta = createDocumentWritingMessageMeta(markSceneComposerBody('标题', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const requested = zeroRefBlock + String(sceneMeta.pinvouPayloadText).trim();
  const item = shared.makeQueuedMessage(1, zeroRefBlock + '标题', guide + '\n\n' + requested, '标题', [], { pinvouPayloadText: requested }, false);

  assert.equal(item.payloadEnvelope, null, 'zero-ref prefix must not be stripped/swapped as a mention block');
  assert.equal(shared.rebuiltQueuedPayload(item, '新正文'), null);
});

test('empty post-block text after trim (innerBody empty) does not generate an empty-body block-aware envelope', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const requested = block + SCENE_COMPOSER_MARK + 'abc';
  const item = shared.makeQueuedMessage(1, block + '   ', guide + '\n\n' + requested, '', [], { pinvouPayloadText: requested }, false);

  assert.equal(item.payloadEnvelope, null, 'empty trimmed innerBody must not match empty anchors');
  assert.equal(shared.rebuiltQueuedPayload(item, block + '新正文'), null);
});

test('bare marked body with a guide prefix anchors via stripMark(requested), not stripMark(payload)', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const route = SUFFIX_SCENE_ROUTES.find(r => r.key === 'document-writing');
  const suffix = scenePayloadSuffix(route.context, route.audit);
  const body = '标题';
  const sceneMeta = createDocumentWritingMessageMeta(markSceneComposerBody(body, SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const requested = String(sceneMeta.pinvouPayloadText).trim();
  const item = shared.makeQueuedMessage(1, body, guide + '\n\n' + requested, body, [], { pinvouPayloadText: requested }, true);

  assert.ok(item.payloadEnvelope, 'non-block bare marked envelope with guide prefix must be built');
  assert.notEqual(item.payloadEnvelope.blockAware, true, 'bare body without a mention block stays on the bare branch');
  assert.equal(item.payloadEnvelope.before, guide + '\n\n' + SCENE_COMPOSER_MARK, 'guide and machine mark stay in before');
  assert.equal(item.payloadEnvelope.after, suffix, 'scene suffix stays in after');

  const edited = '改成季度简报';
  assert.equal(
    shared.rebuiltQueuedPayload(item, edited),
    guide + '\n\n' + SCENE_COMPOSER_MARK + edited + suffix,
    'payload rebuild replaces only the bare body and keeps guide, mark and suffix',
  );
  assert.equal(
    shared.rebuiltQueuedMetaPayload(item, edited),
    SCENE_COMPOSER_MARK + edited + suffix,
    'meta rebuild keeps mark + new body + suffix without guide',
  );
});

test('leading-space body after a mention block anchors on the trimmed inner body', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const route = SUFFIX_SCENE_ROUTES.find(r => r.key === 'document-writing');
  const suffix = scenePayloadSuffix(route.context, route.audit);
  const sceneMeta = createDocumentWritingMessageMeta(markSceneComposerBody('标题', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const requested = block + String(sceneMeta.pinvouPayloadText).trim();
  const userText = block + '  标题';
  const item = shared.makeQueuedMessage(1, userText, guide + '\n\n' + requested, '标题', [], { pinvouPayloadText: requested }, true);

  assert.ok(item.payloadEnvelope, 'innerBody must be trimmed before matching the stored body');
  assert.equal(item.payloadEnvelope.blockAware, true);
  assert.equal(item.payloadEnvelope.head, guide + '\n\n');
  assert.equal(item.payloadEnvelope.blockPrefix, block);
  assert.equal(item.payloadEnvelope.before, SCENE_COMPOSER_MARK);
  assert.equal(item.payloadEnvelope.after, suffix);

  const newBlock = buildSessionMentionBlock([{ sessionId: 'sess-b', title: '销量简报' }]);
  assert.equal(
    shared.rebuiltQueuedPayload(item, newBlock + '改后标题'),
    guide + '\n\n' + newBlock + SCENE_COMPOSER_MARK + '改后标题' + suffix,
  );
  assert.equal(
    shared.rebuiltQueuedMetaPayload(item, newBlock + '改后标题'),
    newBlock + SCENE_COMPOSER_MARK + '改后标题' + suffix,
  );
});

test('body that also matches the suffix tail prefers the mark-first offset', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const route = SUFFIX_SCENE_ROUTES.find(r => r.key === 'document-writing');
  const suffix = scenePayloadSuffix(route.context, route.audit);
  const body = '说明结果。';
  assert.ok(suffix.endsWith(body), 'document-writing suffix tail ends with 说明结果。 so both offsets match byte-wise');
  const sceneMeta = createDocumentWritingMessageMeta(markSceneComposerBody(body, SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const requested = block + String(sceneMeta.pinvouPayloadText).trim();
  const item = shared.makeQueuedMessage(1, block + body, guide + '\n\n' + requested, body, [], { pinvouPayloadText: requested }, true);

  assert.ok(item.payloadEnvelope, 'ambiguous body/suffix-tail body still gets a block-aware envelope');
  assert.equal(item.payloadEnvelope.blockAware, true);
  assert.equal(item.payloadEnvelope.head, guide + '\n\n');
  assert.equal(item.payloadEnvelope.blockPrefix, block);
  assert.equal(item.payloadEnvelope.before, SCENE_COMPOSER_MARK, 'markLength offset must win over the suffix-tail offset');
  assert.equal(item.payloadEnvelope.after, suffix);

  const newBlock = buildSessionMentionBlock([{ sessionId: 'sess-b', title: '销量简报' }]);
  assert.equal(
    shared.rebuiltQueuedPayload(item, newBlock + '新正文'),
    guide + '\n\n' + newBlock + SCENE_COMPOSER_MARK + '新正文' + suffix,
  );
  assert.equal(
    shared.rebuiltQueuedMetaPayload(item, newBlock + '新正文'),
    newBlock + SCENE_COMPOSER_MARK + '新正文' + suffix,
  );
});

// PR #940 round-6 review (P2): an attachment-only queued scene send stores the
// whole automatic prompt as the payload with an empty composer body, so its
// envelope retains the payload verbatim as the rebuild prefix. Rebuilding a
// typed edit by concatenation kept the auto-attachment-prompt mark at the head,
// and replay (sceneDisplayBody) mapped the body to '' — the typed instruction
// never showed after the queued message sent. The switch must rebuild the
// message and metadata envelopes around a composer-marked typed body.
test('F4: editing an attachment-only queued scene entry rebuilds as a typed composer payload', () => {
  const { shared } = loadSharedHelpers();
  const autoMeta = createPersonalWorkbenchMessageMeta(markSceneComposerBody('', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const payloadText = String(autoMeta.pinvouPayloadText).trim();
  const item = shared.makeQueuedMessage(1, '', payloadText, '📎 报告.md', ['报告.md'], { ...autoMeta }, false);

  // Precondition: the automatic entry's envelope is the whole payload.
  assert.equal(item.text, '');
  assert.equal(item.payloadEnvelope.before, payloadText);
  assert.equal(item.payloadEnvelope.after, '');
  assert.equal(item.metaPayloadEnvelope.before, payloadText);
  assert.equal(item.metaPayloadEnvelope.after, '');

  // Boss adds typed text to the queued entry and lets it send.
  const typed = '请按附件整理成周报';
  const rebuilt = shared.rebuiltQueuedPayload(item, typed);
  assert.ok(rebuilt && rebuilt.includes(SCENE_COMPOSER_MARK + typed), 'the typed text becomes the composer-marked body');
  assert.ok(!rebuilt.includes('⟦pinvu:auto-attachment-prompt⟧'), 'the automatic prompt mark must not survive the switch');
  const split = splitScenePayload(rebuilt, '');
  assert.ok(split, 'the rebuilt payload still parses as a scene payload');
  assert.equal(sceneDisplayBody(split.text), typed, 'the typed instruction must be visible on replay');

  const rebuiltMeta = shared.rebuiltQueuedMetaPayload(item, typed);
  assert.ok(rebuiltMeta && rebuiltMeta.includes(SCENE_COMPOSER_MARK + typed), 'the meta payload rebuilds the same way');
  assert.equal(sceneDisplayBody(splitScenePayload(rebuiltMeta, '').text), typed, 'the meta payload keeps the typed body visible on replay');

  // Second edit after the switch, with the envelopes recomputed the way
  // editQueued persists them: the rebuild must anchor on the composer mark
  // (new shape) instead of the stale whole-payload automatic envelope.
  const typed2 = '改成日报格式';
  item.text = typed;
  item.payloadText = rebuilt;
  item.meta = { ...item.meta, pinvouPayloadText: rebuiltMeta };
  item.payloadEnvelope = shared.queuedPayloadEnvelope(typed, rebuilt, item.meta);
  item.metaPayloadEnvelope = shared.queuedPayloadEnvelope(typed, rebuiltMeta, item.meta);
  assert.ok(item.payloadEnvelope, 'the switched shape still gets an envelope');
  const rebuilt2 = shared.rebuiltQueuedPayload(item, typed2);
  assert.ok(rebuilt2 && rebuilt2.includes(SCENE_COMPOSER_MARK + typed2), 'second edit keeps the typed composer shape');
  assert.ok(!rebuilt2.includes(typed + typed2), 'the previous text is replaced, not concatenated');
  assert.equal(sceneDisplayBody(splitScenePayload(rebuilt2, '').text), typed2);
});

test('F4: without the features publisher the legacy concat fallback stays available', () => {
  const { ctx, shared } = loadSharedHelpers();
  delete ctx.window.__PINVOU_SCENE_PAYLOAD__.rebuildAutomaticPromptBody;
  const autoMeta = createPersonalWorkbenchMessageMeta(markSceneComposerBody('', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const payloadText = String(autoMeta.pinvouPayloadText).trim();
  const item = shared.makeQueuedMessage(1, '', payloadText, '📎 报告.md', ['报告.md'], { ...autoMeta }, false);
  const typed = '请按附件整理成周报';
  assert.equal(
    shared.rebuiltQueuedPayload(item, typed),
    payloadText + typed,
    'no publisher means the legacy whole-prefix concat (documented fallback)',
  );
});

// Round-16 review P2 (F6): a queued SCENE send can carry a session-mention
// block with an EMPTY body (refs-only queue). The block is machine contract,
// not body text — the envelope choice and the automatic→typed switch must
// split the mention FIRST and read the actual body. Treating the block as
// nonempty text kept the whole automatic-prompt payload and appended the
// typed edit outside the body slot; replay then mapped the body to '' and the
// typed instruction never showed.
test('round-16 F6: refs-only queued scene entry (block, empty body) switches to a typed body on edit', () => {
  const { shared } = loadSharedHelpers();
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const autoMeta = createPersonalWorkbenchMessageMeta(markSceneComposerBody('', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const wrappedBody = String(autoMeta.pinvouPayloadText).trim();
  const payloadText = block + wrappedBody;
  const meta = { ...autoMeta, pinvouPayloadText: payloadText };
  const item = shared.makeQueuedMessage(1, block, payloadText, block, [], meta, false);

  // Precondition: the refs-only queue takes the empty-body envelope (the
  // whole payload as prefix), like the attachment-only queue does.
  assert.equal(item.text, block);
  assert.ok(item.payloadEnvelope, 'the refs-only queue must still get an envelope');
  assert.equal(item.payloadEnvelope.before, payloadText);
  assert.equal(item.payloadEnvelope.after, '');

  // Boss keeps the reference and adds typed text.
  const typed = '请把纪要整理成周报';
  const rebuilt = shared.rebuiltQueuedPayload(item, block + typed);
  assert.ok(rebuilt, 'the edit must rebuild a payload instead of the concat fallback');
  assert.equal((rebuilt.match(/## Referenced chats/g) || []).length, 1, 'exactly one injection block');
  assert.ok(rebuilt.startsWith(block), 'the block stays at the payload head');
  assert.ok(rebuilt.includes(SCENE_COMPOSER_MARK + typed), 'the typed text becomes the composer-marked body');
  assert.ok(!rebuilt.includes('⟦pinvu:auto-attachment-prompt⟧'), 'the automatic prompt must not survive the switch');
  const split = splitScenePayload(rebuilt, '');
  assert.ok(split, 'the rebuilt payload still parses as a scene payload');
  const postBlock = splitSessionMentionBlock(split.text.trim()).text.trim();
  assert.equal(sceneDisplayBody(postBlock), typed, 'the typed instruction must be visible on replay');

  assert.equal(
    (shared.rebuiltQueuedMetaPayload(item, block + typed) || '').includes(SCENE_COMPOSER_MARK + typed),
    true,
    'the metadata payload rebuilds the same way',
  );
});

// Round-16 review P2 (F6, reverse edit): editing a typed block+body queue
// down to refs-only keeps the wrapper scaffold (request mark + composer mark)
// — the rebuild must not lose the separator between the block and the body
// slot, and replay must read the body as empty.
test('round-16 F6: reverse edit to refs-only keeps the wrapper separator', () => {
  const { shared } = loadSharedHelpers();
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const body = '请把纪要整理成周报';
  const typedMeta = createPersonalWorkbenchMessageMeta(markSceneComposerBody(body, ''));
  const payloadText = block + String(typedMeta.pinvouPayloadText).trim();
  const meta = { ...typedMeta, pinvouPayloadText: payloadText };
  const item = shared.makeQueuedMessage(1, block + body, payloadText, body, [], meta, false);
  assert.ok(item.payloadEnvelope, 'precondition: the typed block+body queue gets an envelope');
  assert.equal(item.payloadEnvelope.blockAware, true, 'precondition: block-aware envelope');

  const edited = shared.rebuiltQueuedPayload(item, block);
  assert.ok(edited, 'the refs-only edit still rebuilds');
  assert.ok(edited.startsWith(block), 'the block stays at the payload head');
  assert.ok(edited.includes(PERSONAL_WORKBENCH_REQUEST_MARK), 'the wrapper separator survives the reverse edit');
  assert.ok(edited.includes(SCENE_COMPOSER_MARK), 'the composer mark survives the reverse edit');
  assert.ok(!edited.includes(body), 'the removed body is gone');
  const split = splitScenePayload(edited, '');
  assert.ok(split, 'the rebuilt payload parses as a scene payload');
  const postBlock = splitSessionMentionBlock(split.text.trim()).text.trim();
  assert.equal(sceneDisplayBody(postBlock), '', 'the body reads as empty after the reverse edit');
});
