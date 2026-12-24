// 排队信封的 block 前缀 + 中位 mark 识别（provenanceAwarePayloadEnvelope）。
//
// 旧实现把 block 感知路径挂在 bare === requested 之后，而
// stripSceneProvenanceMark 会剥掉串内任意位置的第一个 mark，于是
// bare === requested 蕴含「无 mark」，内层 strippedRest !== rest 永假——整条
// block 感知路径是死代码。块前 + 中位 mark 的排队文本（定时任务指南前缀 +
// 引用块 + 场景 mark）因此走裸路径被拒建。现实现独立于剥除结果检测块前缀。
//
// 沙箱装载形态与 queued_scene_edit_provenance.test.mjs 一致：先载共享基座，
// 再以 window 全局接上 classic 桥无法 import 的 features 发布面。
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';

import { buildSessionMentionBlock, splitSessionMentionBlock } from '../src/features/chat/session-mention.js';
import { stripSceneProvenanceMark } from '../src/features/chat/scene-payload.js';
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
  ctx.window.__PINVOU_SCENE_PAYLOAD__ = { stripSceneProvenanceMark };
  return { ctx, shared: ctx.window.PinvouBridgeShared.create('tauriChat', {}) };
}

test('guide 前缀 + 引用块 + 中位 mark 的排队信封按发送序重建', () => {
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

test('无 mark 的普通排队文本不进入 block 感知信封（旧行为保持）', () => {
  const { shared } = loadSharedHelpers();
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const requested = block + '普通正文';
  const item = shared.makeQueuedMessage(1, block + '普通正文', requested, '普通正文', [], { pinvouPayloadText: requested }, false);
  // 无 mark 时裸信封（legacy 首部）仍然成立，不受块前缀检测前移影响。
  assert.ok(item.payloadEnvelope, 'unmarked queued text still gets an envelope');
  assert.notEqual(item.payloadEnvelope.blockAware, true, 'unmarked text does not claim the block-aware shape');
  assert.equal(item.payloadEnvelope.before, '');
  assert.equal(item.payloadEnvelope.after, '');
  assert.equal(shared.rebuiltQueuedPayload(item, block + '改后正文'), block + '改后正文');
});

test('无 mark 的 guide 前缀块文本重建保留 guide 与原始字节（非 blockAware）', () => {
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

test('个人工作台 mid-rest mark（mark 在提示词与「用户需求」之后）按块感知信封重建', () => {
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

test('正文自带第二个字面 composer mark 时只剥首个机器 mark', () => {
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

test('块内候选偏移 byte-verify 失败时拒绝块感知信封并回退', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  // rest = 'ab' + mark + 'cd'：剥 mark 后首尾均为 'abcd'，但偏移落在 mark 内部，
  // 只有 payload.startsWith(innerBody, bodyStart) 能拦下错误锚点。
  const requested = block + 'ab' + SCENE_COMPOSER_MARK + 'cd';
  const item = shared.makeQueuedMessage(1, block + 'abcd', guide + '\n\n' + requested, 'abcd', [], { pinvouPayloadText: requested }, false);

  assert.equal(item.payloadEnvelope, null, 'misaligned inner candidate fails byte-verify and has no safe fallback');
  assert.equal(shared.rebuiltQueuedPayload(item, block + '新正文'), null);
});

test('hasBlockPrefix 只认 requested 首部块（块在串中间时不按块长切片）', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const requested = 'WRAPPER:\n' + block + SCENE_COMPOSER_MARK + '标题';
  const item = shared.makeQueuedMessage(1, block + '标题', guide + '\n\n' + requested, '标题', [], { pinvouPayloadText: requested }, false);

  assert.equal(item.payloadEnvelope, null, 'block embedded mid-requested is refused rather than sliced at blockText.length');
  assert.equal(shared.rebuiltQueuedPayload(item, block + '新正文'), null);
});

test('裸 marked 路径 byte-verify 失败时不返回错锚信封', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const requested = 'ab' + SCENE_COMPOSER_MARK + 'cdef';
  const item = shared.makeQueuedMessage(1, 'abcd', guide + '\n\n' + requested, 'abcd', [], { pinvouPayloadText: requested }, false);

  assert.equal(item.payloadEnvelope, null, 'bare candidate whose mark is not at head fails byte-verify');
  assert.equal(shared.rebuiltQueuedPayload(item, '新正文'), null);
});

test('零有效引用块（refs 为空但带正文）不进入块感知信封路径', () => {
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

test('post-block 文本 trim 后为空（innerBody 为空）不生成空体块感知信封', () => {
  const { shared } = loadSharedHelpers();
  const guide = '【定时任务创建指南】请确认以下参数。';
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const requested = block + SCENE_COMPOSER_MARK + 'abc';
  const item = shared.makeQueuedMessage(1, block + '   ', guide + '\n\n' + requested, '', [], { pinvouPayloadText: requested }, false);

  assert.equal(item.payloadEnvelope, null, 'empty trimmed innerBody must not match empty anchors');
  assert.equal(shared.rebuiltQueuedPayload(item, block + '新正文'), null);
});
