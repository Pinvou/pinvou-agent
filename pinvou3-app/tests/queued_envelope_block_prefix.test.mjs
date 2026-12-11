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

  assert.ok(item.payloadEnvelope, 'guide + block + mark envelope must be built');
  assert.equal(item.payloadEnvelope.blockAware, true, 'block shape stays block-aware');
  assert.equal(item.payloadEnvelope.head, guide + '\n\n', 'payload segment ahead of the block rides as head');
  assert.equal(item.payloadEnvelope.before, SCENE_COMPOSER_MARK, 'the provenance mark stays in before');

  const newBlock = buildSessionMentionBlock([{ sessionId: 'sess-b', title: '销量简报' }]);
  const edited = '把标题改成季度回顾';
  const rebuilt = shared.rebuiltQueuedPayload(item, newBlock + edited);
  const route = SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing');
  const suffix = scenePayloadSuffix(route.context, route.audit);
  assert.equal(
    rebuilt,
    guide + '\n\n' + newBlock + SCENE_COMPOSER_MARK + edited + suffix,
    'rebuild keeps the send-time shape: guide, new block, mark, new body, wrap',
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
});
