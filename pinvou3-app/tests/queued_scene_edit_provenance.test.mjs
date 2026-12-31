// 排队编辑 × 场景来源标记回归。
//
// 会话忙时在场景排队发送（正文带 markSceneComposerBody 写入的机器来源标记，
// ChatView 发送路径单一生产点），随后点击编辑保存新文本：标记位于场景包装与
// 正文之间，queuedPayloadEnvelope 的 legacy 首部（requested.startsWith）与
// 唯一子串锚定随之失配——正文又与路由文案撞词时（如「标题」撞「文种、标题、
// 主送机关」）信封直接拒建，editQueued 保存失败，旧文本留在队列、轮次结束后
// 按旧文发出。
//
// 修复以标记为可靠正文边界（bridge-shared-helpers 的
// provenanceAwarePayloadEnvelope / blockAware 标记锚定）：信封把标记保留在
// before（引用块形态另带 head 承载块前机器前缀），重建载荷必须与「重跑生产
// 入口 markSceneComposerBody(新正文) 再包装」逐字节一致——场景包装、顺序与
// 「编辑→发送→回放」链路的标记语义都不变。
//
// 沙箱按 index.html 顺序先载共享基座，再以 window 全局接上两个 classic 桥
// 无法 import 的 features 发布面（session-mention 切分器 + scene-payload 的
// stripSceneProvenanceMark，与 session_mention.test.mjs 同一装载形态）。
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';

import { buildSessionMentionBlock, splitSessionMentionBlock } from '../src/features/chat/session-mention.js';
import { sceneTitleSource, splitScenePayload, stripSceneProvenanceMark } from '../src/features/chat/scene-payload.js';
import {
  SCENE_ATTACHMENT_PROMPT_COPY,
  SCENE_ATTACHMENT_PROMPT_MARK,
  SCENE_COMPOSER_MARK,
  markSceneComposerBody,
} from '../src/shared/scene-attachment-prompt-copy.js';
import {
  SUFFIX_SCENE_ROUTES,
  createDataVisualizationMessageMeta,
  createDocumentWritingMessageMeta,
  createPptDesignMessageMeta,
  scenePayloadSuffix,
} from '../src/features/chat/work-scene-routes.js';
import { VISUAL_POSTER_AUDIT, VISUAL_POSTER_CONTEXT, createVisualPosterMessageMeta } from '../src/features/chat/visual-poster-scene.js';
import {
  DEFAULT_PERSONAL_WORKBENCH_PROMPT,
  PERSONAL_WORKBENCH_REQUEST_MARK,
  createPersonalWorkbenchMessageMeta,
} from '../src/features/chat/personal-workbench-scene.js';

const readSrc = (relative) => readFileSync(new URL(`../src/${relative}`, import.meta.url), 'utf8').replace(/\r\n/g, '\n');

function loadSharedHelpers() {
  const ctx = { window: {}, console };
  vm.createContext(ctx);
  vm.runInContext(readSrc('shared/bridge-shared-helpers.js'), ctx);
  ctx.window.__PINVOU_SESSION_MENTION__ = { splitSessionMentionBlock, buildSessionMentionBlock };
  ctx.window.__PINVOU_SCENE_PAYLOAD__ = { splitScenePayload, stripSceneProvenanceMark };
  return { ctx, shared: ctx.window.PinvouBridgeShared.create('tauriChat', {}) };
}

// Loads the real tauri chat.js feature factory on top of bridge-shared-helpers.js
// (same harness pattern as session_mention_restore.test.mjs) so queued edits run
// production mutateQueued / detach-requeue / write-back and flushQueued → doSendFor.
function loadChatQueueHarness(initialQueue) {
  const root = {
    __PINVOU_SESSION_MENTION__: { splitSessionMentionBlock, buildSessionMentionBlock },
    __PINVOU_SCENE_PAYLOAD__: { splitScenePayload, stripSceneProvenanceMark },
  };
  const context = vm.createContext({
    window: root,
    globalThis: root,
    setTimeout,
    clearTimeout,
    console: { log() {}, warn() {}, error() {} },
  });
  vm.runInContext(readSrc('shared/bridge-shared-helpers.js'), context, { filename: 'bridge-shared-helpers.js' });
  vm.runInContext(readSrc('platform/tauri/bridge/chat.js'), context, { filename: 'chat.js' });
  const state = {
    activeSessionId: 'A',
    composerDraft: '',
    draftEpoch: 0,
    queued: initialQueue,
    busy: true,
    messages: [],
    chatItems: [],
    settings: { language: 'en' },
  };
  const sessionStates = {};
  const sentChats = [];
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__.chat;
  const api = factory({
    state,
    sessionStates,
    invoke(command, args) {
      if (command === 'chat') {
        sentChats.push(args);
        return Promise.resolve();
      }
      return Promise.resolve({});
    },
    ensureSession: async () => 'A',
    notify() {},
    bt(key) { return key; },
    runSyncOnSession(_sid, fn) { fn(); },
    TAURI: null,
    turnUsageDirty: {},
    safeConsoleInfo() {},
    startThinking() {},
    stopThinking() {},
    getBuffer() { return null; },
    ensureSessionBufferLoaded: async () => {},
    reconcileRemoteTurn: async () => true,
    itemIdSeq: 10,
    pendingAssistantText: '',
    pendingAssistantBlocks: [],
    currentStreamText: '',
    currentStreamId: 0,
  });
  return { api, state, sentChats };
}

const { shared } = loadSharedHelpers();

// 四类后缀场景（CR 点名）与其正文撞路由文案的常见短输入。
const suffixScenes = [
  {
    name: 'document-writing',
    build: createDocumentWritingMessageMeta,
    context: SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').context,
    audit: SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').audit,
    colliding: '标题',
  },
  {
    name: 'data-visualization',
    build: createDataVisualizationMessageMeta,
    context: SUFFIX_SCENE_ROUTES.find(route => route.key === 'data-visualization').context,
    audit: SUFFIX_SCENE_ROUTES.find(route => route.key === 'data-visualization').audit,
    colliding: '图表',
  },
  {
    name: 'ppt',
    build: createPptDesignMessageMeta,
    context: SUFFIX_SCENE_ROUTES.find(route => route.key === 'ppt').context,
    audit: SUFFIX_SCENE_ROUTES.find(route => route.key === 'ppt').audit,
    colliding: 'PPT',
  },
  {
    name: 'poster',
    build: createVisualPosterMessageMeta,
    context: VISUAL_POSTER_CONTEXT,
    audit: VISUAL_POSTER_AUDIT,
    colliding: '海报',
  },
];

// Scene-send queue items are built by production makeQueuedMessage: payloadText = meta.pinvouPayloadText.trim().
function queueSceneSend(build, composerText, attachmentPrompt) {
  const scenePrompt = markSceneComposerBody(composerText, attachmentPrompt);
  const meta = build(scenePrompt);
  const payloadText = String(meta.pinvouPayloadText).trim();
  return shared.makeQueuedMessage(1, composerText, payloadText, composerText, [], meta, false);
}

test('queued scene edit regression: provenance mark + route-copy collision — real editQueued and flushQueued send rebuilt scene payload', async () => {
  const item = queueSceneSend(createDocumentWritingMessageMeta, '标题', SCENE_ATTACHMENT_PROMPT_COPY.zh);
  // 标记前缀让正文失去首部定位；「标题」又撞路由文案——修复前信封为 null，
  // 保存被拒（rebuild 返回 null），旧文本按旧载荷发出。
  assert.ok(item.payloadEnvelope, 'payload envelope must be built despite the mark + collision');
  assert.ok(item.metaPayloadEnvelope, 'meta envelope must be built despite the mark + collision');
  item.unconfirmed = true;
  const sibling = shared.makeQueuedMessage(2, '下一条', '下一条', '下一条', [], null, false);
  const { api, state, sentChats } = loadChatQueueHarness([item, sibling]);

  const editedRaw = '  改成季度营收对比\n';
  const edited = editedRaw.trim();
  const expected = SCENE_COMPOSER_MARK + edited + scenePayloadSuffix(
    SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').context,
    SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').audit,
  );
  assert.equal(shared.rebuiltQueuedPayload(item, edited), expected);
  assert.equal(shared.rebuiltQueuedMetaPayload(item, edited), expected);

  assert.equal(await api.editQueued('A', item.id, editedRaw), true, 'real editQueued must accept the rebuilt envelope');
  assert.equal(state.queued.length, 2, 'mutateQueued requeues the detached item without dropping siblings');
  const updated = state.queued[0];
  assert.equal(updated, item, 'requeued entry is the edited queue item');
  assert.equal(state.queued[1], sibling, 'sibling queue order is preserved');
  assert.equal(updated.text, edited, 'mutateQueued stores the trimmed text');
  assert.equal(updated.payloadText, expected, 'write-back stores the rebuilt scene payload');
  assert.equal(updated.displayText, edited, 'displayText is formatAttachmentDisplayText(trimmed text)');
  assert.equal(updated.meta.pinvouPayloadText, expected, 'meta.pinvouPayloadText is rebuilt inside its own envelope');
  assert.equal('unconfirmed' in updated, false, 'validated edit clears the unconfirmed transport hold');
  assert.equal(sentChats.length, 0, 'busy session holds the edited item until turn end');

  state.busy = false;
  api.flushQueued('A');
  await new Promise(resolve => { setImmediate(resolve); });
  assert.equal(sentChats.length, 1, 'flushQueued dispatches the edited item via real doSendFor');
  assert.equal(sentChats[0].message, expected, 'sent chat payload is the rebuilt scene envelope, not stale text');
  assert.equal(sentChats[0].titleText, edited, 'flush passes the edited composer text as titleText');
  assert.equal(sentChats[0].sessionId, 'A');
  assert.deepEqual(state.queued.map(entry => entry.id), [sibling.id], 'flushed item leaves the queue; sibling stays');
  const userBubbles = state.chatItems.filter(entry => entry && entry.type === 'user');
  assert.equal(userBubbles.length, 1);
  assert.equal(userBubbles[0].text, edited, 'sent bubble uses the edited display text');
});

test('real editQueued formats attachment displayText and honors the hasMetaPayload gate', async () => {
  const attachments = [{ basename: 'q3.docx' }];
  const scenePrompt = markSceneComposerBody('标题', SCENE_ATTACHMENT_PROMPT_COPY.zh);
  const sceneMeta = createDocumentWritingMessageMeta(scenePrompt);
  const payloadText = String(sceneMeta.pinvouPayloadText).trim();
  const withMetaPayload = shared.makeQueuedMessage(
    11, '标题', payloadText, '标题\n\n📎 ["q3.docx"]', attachments, sceneMeta, false,
  );
  const metaWithoutPayload = { pinvouScene: sceneMeta.pinvouScene };
  const unmarkedPayload = String(createDocumentWritingMessageMeta('季度总结').pinvouPayloadText);
  const unmarkedSuffix = unmarkedPayload.slice('季度总结'.length);
  const withoutMetaPayload = shared.makeQueuedMessage(
    12, '季度总结', unmarkedPayload, '季度总结\n\n📎 ["q3.docx"]', attachments, metaWithoutPayload, false,
  );
  const { api, state } = loadChatQueueHarness([withMetaPayload, withoutMetaPayload]);

  assert.equal(await api.editQueued('A', withMetaPayload.id, '  附件正文已改  '), true);
  const firstUpdated = state.queued[0];
  const expectedPayload = SCENE_COMPOSER_MARK + '附件正文已改' + scenePayloadSuffix(
    SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').context,
    SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').audit,
  );
  assert.equal(firstUpdated.payloadText, expectedPayload);
  assert.equal(firstUpdated.displayText, '附件正文已改\n\n📎 ["q3.docx"]', 'displayText keeps the attachment line');

  assert.equal(await api.editQueued('A', withoutMetaPayload.id, '  只改正文  '), true);
  const secondUpdated = state.queued.find(entry => entry.id === withoutMetaPayload.id);
  assert.ok(secondUpdated, 'edited item is requeued');
  assert.equal(secondUpdated.text, '只改正文');
  assert.equal(secondUpdated.payloadText, '只改正文' + unmarkedSuffix, 'payload envelope still rebuilds');
  assert.equal(secondUpdated.displayText, '只改正文\n\n📎 ["q3.docx"]');
  assert.equal(secondUpdated.meta, metaWithoutPayload, 'meta without pinvouPayloadText is not rewritten');
  assert.equal('pinvouPayloadText' in secondUpdated.meta, false, 'hasMetaPayload=false never injects pinvouPayloadText');
});

test('all four suffix scenes keep queued edits editable on boilerplate-colliding inputs', () => {
  for (const scene of suffixScenes) {
    const item = queueSceneSend(scene.build, scene.colliding, SCENE_ATTACHMENT_PROMPT_COPY.zh);
    const edited = `${scene.colliding}-编辑后正文`;
    const rebuiltPayload = shared.rebuiltQueuedPayload(item, edited);
    const rebuiltMeta = shared.rebuiltQueuedMetaPayload(item, edited);
    const expected = SCENE_COMPOSER_MARK + edited + scenePayloadSuffix(scene.context, scene.audit);
    assert.equal(rebuiltPayload, expected, `${scene.name}: rebuilt payload keeps wrapper, order and composer mark`);
    assert.equal(rebuiltMeta, expected, `${scene.name}: rebuilt meta payload keeps wrapper, order and composer mark`);

    // 回放链路（splitScenePayload / sceneTitleSource，批 6 的消费端）认编辑后
    // 正文：解包文本带标记与构造对称，题名源剥标记后是新正文（不判空、不吞）。
    const split = splitScenePayload(rebuiltPayload);
    assert.equal(split.text, SCENE_COMPOSER_MARK + edited, `${scene.name}: replay unwraps the marked edited body`);
    assert.equal(sceneTitleSource(rebuiltPayload).text, edited, `${scene.name}: title source is the edited text`);
  }
});

test('document and ppt queued edits hold across zh/en/ja prompts and edited bodies', () => {
  const languages = [
    ['zh', '请根据附件内容继续处理。', '改成季度营收对比'],
    ['en', SCENE_ATTACHMENT_PROMPT_COPY.en, 'Switch the topic to onboarding'],
    ['ja', SCENE_ATTACHMENT_PROMPT_COPY.ja, '四半期の売上に差し替え'],
  ];
  for (const [lang, prompt, edited] of languages) {
    for (const scene of suffixScenes.filter(candidate => ['document-writing', 'ppt'].includes(candidate.name))) {
      const item = queueSceneSend(scene.build, scene.colliding, prompt);
      const rebuiltPayload = shared.rebuiltQueuedPayload(item, edited);
      const rebuiltMeta = shared.rebuiltQueuedMetaPayload(item, edited);
      const expected = SCENE_COMPOSER_MARK + edited + scenePayloadSuffix(scene.context, scene.audit);
      assert.equal(rebuiltPayload, expected, `${scene.name}/${lang}: rebuild is byte-symmetric with the production entry`);
      assert.equal(rebuiltMeta, expected, `${scene.name}/${lang}: meta rebuild is byte-symmetric`);
    }
  }
});

test('scheduled-task guide prefix keeps guide, block, mark and body in the send-time order', () => {
  const guide = '【定时任务创建指南】请确认以下参数。';
  const refs = [{ sessionId: 'sess-a', title: '项目纪要' }];
  const block = buildSessionMentionBlock(refs);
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
  const suffix = scenePayloadSuffix(
    SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').context,
    SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').audit,
  );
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

  // payloadText carries the guide head but meta.pinvouPayloadText does not, so
  // this is the one leg where the two envelope sources genuinely differ. Pin
  // that the meta side anchors on meta.pinvouPayloadText and never re-adds the
  // guide head.
  const rebuiltMeta = shared.rebuiltQueuedMetaPayload(item, newBlock + edited);
  assert.equal(
    rebuiltMeta,
    newBlock + SCENE_COMPOSER_MARK + edited + suffix,
    'the meta envelope must anchor on meta.pinvouPayloadText, not on the guide-prefixed payloadText',
  );
});

test('mention block plus colliding body anchors deterministically on the mark', () => {
  const block = buildSessionMentionBlock([{ sessionId: 'sess-a', title: '项目纪要' }]);
  const sceneMeta = createDocumentWritingMessageMeta(markSceneComposerBody('标题', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const requested = block + String(sceneMeta.pinvouPayloadText).trim();
  const item = shared.makeQueuedMessage(1, block + '标题', requested, '标题', [], { pinvouPayloadText: requested }, false);
  assert.ok(item.payloadEnvelope, 'block + collision envelope must be built');
  assert.equal(item.payloadEnvelope.blockAware, true, 'envelope is block-aware');

  const newBlock = buildSessionMentionBlock([{ sessionId: 'sess-b', title: '销量简报' }]);
  const rebuilt = shared.rebuiltQueuedPayload(item, newBlock + '改成深色主题');
  const suffix = scenePayloadSuffix(
    SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').context,
    SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing').audit,
  );
  assert.equal(rebuilt, newBlock + SCENE_COMPOSER_MARK + '改成深色主题' + suffix, 'rebuild swaps block and body, keeps mark and wrap');
});

test('workbench prefix shape keeps the request mark and composer mark around the edited body', () => {
  const item = queueSceneSend(text => createPersonalWorkbenchMessageMeta(text), '运动', SCENE_ATTACHMENT_PROMPT_COPY.zh);
  assert.ok(item.payloadEnvelope, 'workbench envelope must be built');
  const rebuilt = shared.rebuiltQueuedPayload(item, '理财工作台');
  assert.ok(rebuilt.startsWith(DEFAULT_PERSONAL_WORKBENCH_PROMPT), 'prompt prefix preserved');
  assert.ok(
    rebuilt.endsWith(PERSONAL_WORKBENCH_REQUEST_MARK + SCENE_COMPOSER_MARK + '理财工作台'),
    'request mark + composer mark + edited body preserved at the tail',
  );
  assert.equal(splitScenePayload(rebuilt).text, SCENE_COMPOSER_MARK + '理财工作台', 'replay unwraps the edited body');
});

test('unmarked bypass payloads and empty-composer queue items keep the legacy contract', () => {
  // 旁路组装（手工拼 meta builder、不经 markSceneComposerBody）退回无标记
  // 转写：legacy 首部锚定照旧工作，信封不携带 head/blockAware。
  const unmarkedMeta = createDocumentWritingMessageMeta('标题');
  const unmarkedPayload = String(unmarkedMeta.pinvouPayloadText);
  const unmarkedItem = shared.makeQueuedMessage(1, '标题', unmarkedPayload, '标题', [], unmarkedMeta, false);
  const suffix = unmarkedPayload.slice('标题'.length);
  assert.deepEqual(
    { before: unmarkedItem.payloadEnvelope.before, after: unmarkedItem.payloadEnvelope.after, head: unmarkedItem.payloadEnvelope.head, blockAware: unmarkedItem.payloadEnvelope.blockAware },
    { before: '', after: suffix, head: undefined, blockAware: undefined },
    'unmarked payload anchors on the legacy head boundary',
  );
  assert.equal(
    shared.rebuiltQueuedPayload(unmarkedItem, '新正文'),
    '新正文' + suffix,
    'unmarked rebuild keeps the legacy shape (fingerprint fallback still applies on replay)',
  );

  // 空 composer（auto-attachment-prompt 标记）+ 附件的排队编辑是既有形状
  // （信封 = 整条载荷前后包夹），非本回归修复目标——锁住不被悄悄改变。
  const promptMeta = createDocumentWritingMessageMeta(markSceneComposerBody('', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const promptPayload = String(promptMeta.pinvouPayloadText).trim();
  const promptItem = shared.makeQueuedMessage(1, '', promptPayload, '📎 ["a.docx"]', [{ name: 'a.docx' }], promptMeta, false);
  assert.equal(promptItem.payloadEnvelope.before, promptPayload, 'empty queued text keeps the legacy whole-payload before');
  assert.equal(promptItem.payloadEnvelope.after, '', 'empty queued text keeps the legacy empty after');
  assert.ok(promptPayload.startsWith(SCENE_ATTACHMENT_PROMPT_MARK), 'sanity: the queued payload carries the prompt mark');
});
