// 远程准入（chat:user_message）只把用户亲口说的话上屏为用户气泡。
// 另一台设备在场景模式下发送时，准入事件携带的是送模全文（原文 + 路由提示词），
// 接收端若原样上屏，气泡里就带着整段「系统提示词」——与历史重放同一类泄漏，
// 走同一个解析（features/chat/scene-payload.js 的 splitScenePayload，发布在
// window 全局供 classic-script 桥惰性读取）。两条 lane 各有一份处理函数，逐个驱动。
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

import {
  SCHEDULED_TASK_CHAT_GUIDE,
  sceneTitleSource,
  splitScenePayload,
  sceneDisplayBody,
  stripSceneProvenanceMark,
  stripScheduledTaskGuidePrefix,
} from '../src/features/chat/scene-payload.js';
import { SCENE_ATTACHMENT_PROMPT_COPY, markSceneComposerBody } from '../src/shared/scene-attachment-prompt-copy.js';
import {
  SUFFIX_SCENE_ROUTES,
  createDataVisualizationMessageMeta,
  createDocumentWritingMessageMeta,
  createPptDesignMessageMeta,
} from '../src/features/chat/work-scene-routes.js';
import { createVisualPosterMessageMeta } from '../src/features/chat/visual-poster-scene.js';
import { createPersonalWorkbenchMessageMeta } from '../src/features/chat/personal-workbench-scene.js';
import { buildSessionMentionBlock, splitSessionMentionBlock } from '../src/features/chat/session-mention.js';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (...parts) => fs.readFileSync(path.join(appRoot, ...parts), 'utf8').replace(/\r\n/g, '\n');
const plain = value => JSON.parse(JSON.stringify(value));

// The handler is a self-contained function inside each lane's bridge; lift its
// exact source out of the real file and run it against the real classic
// classifier with the lane closures stubbed.
function loadAdmission(runtime, { publisher = false } = {}) {
  const window = {};
  const context = vm.createContext({ window, console });
  vm.runInContext(read('src', 'shared', 'bridge-messages.js'), context, { filename: 'bridge-messages.js' });
  // Mirror the real publishers (features/chat/scene-payload.js and
  // features/chat/session-mention.js) key-for-key, so the lane's own
  // provenance-mark stripping and mention split run against the shipped
  // implementations instead of a partial stub.
  if (publisher) {
    window.__PINVOU_SCENE_PAYLOAD__ = {
      splitScenePayload,
      sceneTitleSource,
      stripSceneProvenanceMark,
      sceneDisplayBody,
      stripScheduledTaskGuidePrefix,
    };
    window.__PINVOU_SESSION_MENTION__ = { buildSessionMentionBlock, splitSessionMentionBlock };
  }
  const source = read(...(runtime === 'web'
    ? ['src', 'platform', 'web', 'bridge.js']
    : ['src', 'platform', 'tauri', 'bridge', 'chat-events.js']));
  const signature = '  function applyRemoteUserMessageEvent(e, force) {';
  const start = source.indexOf(signature);
  // Extraction end marker (rebase review P2): the old web marker was the
  // planCardHydrationKey definition, but that helper now lives in the shared
  // base (Debtsweep L4 moved it to shared/bridge-shared-helpers.js and the
  // bridge consumes the shorthand), so the marker no longer existed in
  // web/bridge.js and every web case died at extraction time. The next
  // standalone function in the same lane file is the stable boundary now.
  const endMarker = runtime === 'web'
    ? '\n  function applyDeferredRemoteUserMessage(_sid, buf)'
    : '\n  listen("chat:user_message", async function (e) {';
  const end = source.indexOf(endMarker, start);
  assert.ok(start > 0 && end > start, `${runtime}: applyRemoteUserMessageEvent must stay a standalone function`);
  const state = { activeSessionId: 's1', chatItems: [], busy: false, thinking: { active: false } };
  const buffer = { messages: [], remoteAdmissionKeys: [], loadedFromDisk: false, runtimeContextUpdatesPending: 0 };
  Object.assign(context, {
    state,
    context: { currentStreamText: '', currentStreamId: 7 },
    getBuffer: () => buffer,
    isInternalRuntimeUserMessage: window.PinvouBridgeMessages.isInternalRuntimeUserMessage,
    userMessageDisplayText: () => '',
    markRemoteTurn() {},
    applyAuthoritativeModeState() {},
    runSyncOnSession(_sid, callback) { callback(); },
    bt: key => key,
    flushPendingStreamRender() {},
    resetPendingAssistant() {},
    startThinking() { state.thinking.active = true; },
    notify() {},
    timeStr: () => '12:00',
    addChatItem(item) { item.id = state.chatItems.length + 1; state.chatItems.push(item); },
  });
  // The provenance-mark stripper is a standalone function right above the
  // admission handler; lift its real source too — it is part of the shipped
  // admission path (the bubble text must never carry the machine mark). The
  // second parameter is the peeled attachment tail (PR #940 round-6 review:
  // the live projection re-appends it exactly like the replay).
  const helperSignature = '  function remoteSceneBubbleText(sceneText, attachmentTail) {';
  const helperStart = source.indexOf(helperSignature);
  const helperEnd = source.indexOf('\n  function ', helperStart + helperSignature.length);
  assert.ok(
    helperStart > 0 && helperEnd > helperStart,
    `${runtime}: remoteSceneBubbleText must stay a standalone function above applyRemoteUserMessageEvent`,
  );
  context.remoteSceneBubbleText = vm.runInContext(
    `(${source.slice(helperStart, helperEnd).trim()})`,
    context,
  );
  const apply = vm.runInContext(`(${source.slice(start, end).trim()})`, context);
  const eventOf = content => ({ id: 'event-1', payload: { session_id: 's1', content, operation: 'append', base_transcript_revision: 'rev-1' } });
  return {
    // Each admission resets the lane, so none is dropped as a duplicate.
    admit(content) {
      state.chatItems.length = 0;
      buffer.remoteAdmissionKeys.length = 0;
      return apply(eventOf(content), false);
    },
    // Dedup probes: keys and items stay in place between deliveries.
    admitRaw(content) {
      return apply(eventOf(content), false);
    },
    lastBubble: () => {
      const users = state.chatItems.filter(item => item.type === 'user');
      return users.length ? plain(users.at(-1)) : null;
    },
    userBubbleCount: () => state.chatItems.filter(item => item.type === 'user').length,
  };
}

// [scene, message meta, the words the user typed]
const sceneSends = [
  ['公文写作', createDocumentWritingMessageMeta('写一份通知'), '写一份通知'],
  ['数据可视化', createDataVisualizationMessageMeta('画一张销量折线图'), '画一张销量折线图'],
  ['PPT 设计', createPptDesignMessageMeta('做一份年度总结'), '做一份年度总结'],
  ['视觉海报', createVisualPosterMessageMeta('做一张发布会海报'), '做一张发布会海报'],
  ['个人工作台', createPersonalWorkbenchMessageMeta('运动'), '运动'],
];

// 桥侧发送把 scheduled-task 引导文案（真实 scheduled_task_chat_prompt 全文）拼在
// 场景包装/提及块之外（chat.js / web bridge: guide + "\n\n" + payload）——气泡与题名
// 必须与本地发送一致只显示用户原文，机器引导、路由残段与 provenance 标记都不露面。
const guidePrefix = SCHEDULED_TASK_CHAT_GUIDE;
const guideMarkedPayload = createDocumentWritingMessageMeta('写一份通知')
  .pinvouPayloadText.replace('写一份通知', () => markSceneComposerBody('写一份通知', '(附件)'));
const guidePromptPayload = createDocumentWritingMessageMeta('写一份通知')
  .pinvouPayloadText.replace('写一份通知', () => markSceneComposerBody('', '(附件)'));

test('stripScheduledTaskGuidePrefix constant matches Rust scheduled_task_chat_prompt byte-for-byte', () => {
  const rust = fs.readFileSync(
    path.join(appRoot, 'src-tauri', 'src', 'features', 'scheduled', 'tasks.rs'),
    'utf8',
  ).replace(/\r\n/g, '\n');
  const match = rust.match(/const SCHEDULED_TASK_CHAT_PROMPT: &str = r#"([\s\S]*?)"#;/);
  assert.ok(match, 'Rust SCHEDULED_TASK_CHAT_PROMPT raw literal must be readable');
  assert.equal(SCHEDULED_TASK_CHAT_GUIDE, match[1]);
});

for (const runtime of ['tauri', 'web']) {
  test(`${runtime}: a guide-prefixed scene send keeps guide and machine mark out of the bubble`, () => {
    const h = loadAdmission(runtime, { publisher: true });
    assert.equal(h.admit(`${guidePrefix}\n\n${guideMarkedPayload}`), true, 'the admission is accepted');
    const bubble = h.lastBubble();
    assert.equal(bubble && bubble.text, '写一份通知', 'only the user-visible words reach the bubble');
    assert.equal(bubble.pinvouScene, createDocumentWritingMessageMeta('写一份通知').pinvouScene);

    // Guide + mention block + marked scene wrapper（ChatView 先拼提及块、桥再外拼 guide）。
    const mentionBlock = buildSessionMentionBlock([{ sessionId: 's-1', title: '上次会话' }]);
    assert.equal(h.admit(`${guidePrefix}\n\n${mentionBlock}${guideMarkedPayload}`), true);
    assert.equal(h.lastBubble().text, `${mentionBlock}写一份通知`, 'mention chips survive, guide/mark/wrapper dropped');

    // Guide + workbench 前缀式包装（解包前必须先剥 guide 才能逐字节命中前缀）。
    const workbench = createPersonalWorkbenchMessageMeta('运动');
    assert.equal(h.admit(`${guidePrefix}\n\n${workbench.pinvouPayloadText}`), true);
    assert.equal(h.lastBubble().text, '运动');
    assert.equal(h.lastBubble().pinvouScene, workbench.pinvouScene);

    // Guide + 非场景普通正文：无场景包装可拆时也不能把内部引导上屏。
    assert.equal(h.admit(`${guidePrefix}\n\n写一份通知`), true);
    assert.equal(h.lastBubble().text, '写一份通知');
    assert.equal(h.lastBubble().pinvouScene, undefined);
  });

  test(`${runtime}: non-scheduled or hand-typed lookalike text never loses content to guide stripping`, () => {
    const firstLineOnly = guidePrefix.split('\n')[0];
    const notGuidePayloads = [
      `${firstLineOnly}\n\n写一份通知`,
      `${guidePrefix}写一份通知`, // 缺少精确 "\n\n" 分隔符
      `前情说明：\n\n${guidePrefix}\n\n写一份通知`, // 引导文案不在字符串起始
      `请补全下面任务所需的信息：\n\n写一份通知`, // 手打相似短句不是内部引导
    ];
    for (const content of notGuidePayloads) {
      const h = loadAdmission(runtime, { publisher: true });
      assert.equal(h.admit(content), true);
      assert.equal(h.lastBubble().text, content, `lookalike payload must stay verbatim: ${content.slice(0, 24)}`);
      assert.equal(stripScheduledTaskGuidePrefix(content), content);
    }
  });
}

test('sceneTitleSource strips guide prefix and machine marks and keeps clean user text', () => {
  const composer = sceneTitleSource(`${guidePrefix}\n\n${guideMarkedPayload}`);
  assert.deepEqual(composer, { text: '写一份通知', attachmentNames: [] });
  const prompt = sceneTitleSource(`${guidePrefix}\n\n${guidePromptPayload}`);
  assert.ok(prompt && prompt.text === '', 'the auto-attachment-prompt leg stays empty-body even with guide');
  assert.equal(stripScheduledTaskGuidePrefix(guidePrefix), guidePrefix, 'bare guide without separator is not a send envelope');

  const mentionBlock = buildSessionMentionBlock([{ sessionId: 's-1', title: '上次会话' }]);
  const withMentionAndAttachment = sceneTitleSource(
    `${guidePrefix}\n\n${mentionBlock}${guideMarkedPayload}\n\n📎 ["notes.pdf"]`,
  );
  assert.deepEqual(withMentionAndAttachment, { text: '写一份通知', attachmentNames: ['notes.pdf'] });
  const promptWithAttachment = sceneTitleSource(`${guidePrefix}\n\n${guidePromptPayload}\n\n📎 ["notes.pdf"]`);
  assert.deepEqual(promptWithAttachment, { text: '', attachmentNames: ['notes.pdf'] });
  const plainTitle = sceneTitleSource(`${guidePrefix}\n\n写一份通知`);
  assert.equal(plainTitle.text, '写一份通知');

  const lookalike = `前情说明：\n\n${guidePrefix}\n\n写一份通知`;
  assert.equal(sceneTitleSource(lookalike).text, lookalike, 'guide text mid-string stays part of user title source');
});

for (const runtime of ['tauri', 'web']) {
  test(`${runtime}: a scene payload admitted from another device renders as the user's own words`, () => {
    for (const [name, meta, typed] of sceneSends) {
      const h = loadAdmission(runtime, { publisher: true });
      assert.equal(h.admit(meta.pinvouPayloadText), true, `${name}: the admission is accepted`);
      const bubble = h.lastBubble();
      assert.equal(bubble.text, typed, `${name}: the routing copy is model-facing`);
      assert.equal(bubble.pinvouScene, meta.pinvouScene, `${name}: the wrapper carries the scene identity`);
      assert.equal(bubble.time, '12:00');
      if (runtime === 'tauri') {
        assert.equal(bubble.runtimeContextUpdatesBefore, 0, 'the desktop admission keeps its ordinal counter field');
      }
    }
  });

  test(`${runtime}: a workbench admission behind a canonical mention block keeps the block and drops the wrapper`, () => {
    // 另一台设备在个人工作台（默认提示词、带 @ 引用）发送时，准入事件携带
    // 「块 + 载荷」复合全文。逐字节精确那一级在复合形态下同样生效（无需
    // sidecar），块原样保留给气泡解析成引用卡片。
    const h = loadAdmission(runtime, { publisher: true });
    const mentionBlock = buildSessionMentionBlock([{ sessionId: 's-1', title: '上次会话' }]);
    const meta = createPersonalWorkbenchMessageMeta('运动');
    assert.equal(h.admit(mentionBlock + meta.pinvouPayloadText), true);
    const bubble = h.lastBubble();
    assert.equal(bubble.text, mentionBlock + '运动', 'the block survives byte-exact; only the routing wrapper is dropped');
    assert.equal(bubble.pinvouScene, meta.pinvouScene, 'the wrapper carries the scene identity');
    // 仅块无载荷（或块 + 手写文本）不是可识别载荷：原样上屏。
    const plain = loadAdmission(runtime, { publisher: true });
    plain.admit(mentionBlock + '我自己写的话');
    assert.equal(plain.lastBubble().text, mentionBlock + '我自己写的话');
    assert.equal(plain.lastBubble().pinvouScene, undefined);
  });

  test(`${runtime}: an ordinary admission is unchanged`, () => {
    const h = loadAdmission(runtime, { publisher: true });
    for (const content of ['继续', '第一段\n\n---\n第二段', 'Pinvou 公文写作场景路由：\n我手敲的标题']) {
      assert.equal(h.admit(content), true);
      assert.equal(h.lastBubble().text, content);
      assert.equal(h.lastBubble().pinvouScene, undefined, 'no wrapper recognized: nothing to tag');
    }
  });

  test(`${runtime}: the live path strips only byte-exact wrappers`, () => {
    // No scene sidecar exists for a remote admission, so the header-anchored
    // guess for older routing copy stays off.
    const documentRoute = SUFFIX_SCENE_ROUTES.find(route => route.key === 'document-writing');
    const stale = ['写一份通知', '', '---', documentRoute.context.split('\n')[0], '- 旧版本的路由正文。'].join('\n');
    const h = loadAdmission(runtime, { publisher: true });
    h.admit(stale);
    assert.equal(h.lastBubble().text, stale);
  });

  test(`${runtime}: without the features publisher the admission text stays as is`, () => {
    const meta = createDocumentWritingMessageMeta('写一份通知');
    const h = loadAdmission(runtime);
    h.admit(meta.pinvouPayloadText);
    assert.equal(h.lastBubble().text, meta.pinvouPayloadText);
  });

  test(`${runtime}: an internal runtime message still renders nothing`, () => {
    const h = loadAdmission(runtime, { publisher: true });
    h.admit([
      '<context_update>',
      'Session context changed since it was pinned; the pinned system prompt is unchanged. Delta (+ added, - removed):',
      '- stale line',
      '</context_update>',
    ].join('\n'));
    assert.equal(h.lastBubble(), null);
  });
}

// PR #940 round-6 review (P2): persisted scene sends append the attachment
// display line AFTER the scene suffix. The live admission fed the raw content
// to the byte-exact suffix matcher, the match failed, and the other view
// rendered the whole routing copy plus the internal marker. Apply the same
// projection the replay uses (peel the tail, unwrap, sceneDisplayBody,
// re-append the tail) while keeping the raw payload for deduplication.
for (const runtime of ['tauri', 'web']) {
  test(`${runtime}: an attachment trailer behind the scene suffix still unwraps like the replay`, () => {
    const meta = createDocumentWritingMessageMeta(markSceneComposerBody('写一份通知', SCENE_ATTACHMENT_PROMPT_COPY.zh));
    const content = meta.pinvouPayloadText + '\n\n📎 ["报告.pdf"]';
    const h = loadAdmission(runtime, { publisher: true });
    assert.equal(h.admitRaw(content), true, 'the admission is accepted');
    const bubble = h.lastBubble();
    assert.equal(
      bubble.text,
      '写一份通知\n\n📎 ["报告.pdf"]',
      'the trailer rides after the unwrapped body exactly like the replay projection',
    );
    assert.equal(bubble.pinvouScene, meta.pinvouScene, 'the wrapper still carries the scene identity');

    // Deduplication keeps comparing the RAW payload.
    assert.equal(h.admitRaw(content), false, 'a repeat delivery of the same raw payload is deduplicated');
    assert.equal(h.userBubbleCount(), 1, 'no duplicate bubble from the repeat delivery');

    // Empty-composer scene sends carry the auto-attachment-prompt body that
    // never appeared in the live bubble: replay maps it to '' and keeps only
    // the attachment line — the live admission must match byte-for-byte.
    const autoMeta = createDocumentWritingMessageMeta(markSceneComposerBody('', SCENE_ATTACHMENT_PROMPT_COPY.zh));
    const auto = loadAdmission(runtime, { publisher: true });
    assert.equal(auto.admitRaw(autoMeta.pinvouPayloadText + '\n\n📎 ["报告.pdf"]'), true);
    assert.equal(auto.lastBubble().text, '📎 ["报告.pdf"]', 'the auto prompt stays invisible; the attachment line is the bubble');
    assert.equal(auto.lastBubble().pinvouScene, autoMeta.pinvouScene);
  });
}
