import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';

import { sceneTitleSource } from '../src/features/chat/scene-payload.js';
import { buildSessionMentionBlock, splitSessionMentionBlock } from '../src/features/chat/session-mention.js';
import { createDocumentWritingMessageMeta } from '../src/features/chat/work-scene-routes.js';
import { markSceneComposerBody } from '../src/shared/scene-attachment-prompt-copy.js';

const appRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = (...parts) => fs.readFileSync(path.join(appRoot, ...parts), 'utf8').replace(/\r\n/g, '\n');
const plain = value => JSON.parse(JSON.stringify(value));

function functionSlice(source, name) {
  const file = ts.createSourceFile('source.js', source, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
  const found = [];
  const visit = (node) => {
    if (ts.isFunctionDeclaration(node) && node.name && node.name.text === name) {
      found.push(source.slice(node.getStart(file), node.getEnd()));
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  assert.ok(found.length > 0, `${name} must exist`);
  return found[0];
}

const sharedHelpersSource = read('src', 'shared', 'bridge-shared-helpers.js');
const webBridgeSource = read('src', 'platform', 'web', 'bridge.js');

// Builds a real shared-module VM context (`web` cluster supplies loadWorkingSetFrom,
// saveWorkingSetTo, freshBuffer, preserveInterruptedAssistantPresentation, etc.).
function createSharedVm(extraGlobals = {}) {
  const context = vm.createContext(Object.assign({
    console,
    setTimeout,
    clearTimeout,
    Promise,
    JSON,
    Date,
    Math,
    Object,
    Array,
    Number,
    String,
    Boolean,
    Error,
    Map,
    Set,
  }, extraGlobals));
  context.window = context;
  vm.runInContext(read('src', 'shared', 'bridge-messages.js'), context, { filename: 'shared/bridge-messages.js' });
  vm.runInContext(sharedHelpersSource, context, { filename: 'shared/bridge-shared-helpers.js' });
  return context;
}

function publisherObject() {
  // Mirror scene-payload.js's production window global shape (including the
  // non-enumerable stripScheduledTaskGuidePrefix bridge helper).
  return {
    splitScenePayload: sceneApi.splitScenePayload,
    sceneTitleSource: sceneApi.sceneTitleSource,
    stripSceneProvenanceMark: sceneApi.stripSceneProvenanceMark,
    stripScheduledTaskGuidePrefix: sceneApi.stripScheduledTaskGuidePrefix,
  };
}

const sceneApi = await import('../src/features/chat/scene-payload.js');

function createInterruptedTailRunner() {
  const switchFnSource = functionSlice(webBridgeSource, 'switchToSessionInternal');
  const mergeFnSource = functionSlice(webBridgeSource, 'mergeHydratedChatItems');
  const savedMessages = [
    { role: 'user', content: [{ type: 'text', text: 'first question' }] },
    { role: 'assistant', content: [{ type: 'text', text: 'first answer' }] },
    { role: 'user', content: [{ type: 'text', text: 'second question' }] },
  ];
  const saved = {
    metadata: { id: 's1' },
    messages: savedMessages,
    artifacts: [],
    transcript_revision: 'rev-1',
  };

  return async (mode) => {
    const state = {
      activeSessionId: 's-old',
      busy: false,
      tokens: { input: 0, max: 0 },
      messages: [],
      chatItems: [],
      artifacts: [],
      composerDraft: '',
      personaEvents: [],
      pinvouReviews: [],
      pinvouSceneEvents: [],
      turnTimeline: [],
      pendingAssistantText: '',
      pendingAssistantBlocks: [],
    };
    const context = createSharedVm({ state });
    let idCounter = 100;
    context.itemIdSeq = 500;
    const pendingAssistantTextCell = { value: '' };
    const pendingAssistantBlocksCell = { value: [] };
    const sharedWeb = context.PinvouBridgeShared.create('web', {
      state,
      currentStreamText: { value: '' },
      currentStreamId: { value: 0 },
      pendingAssistantText: pendingAssistantTextCell,
      pendingAssistantBlocks: pendingAssistantBlocksCell,
      itemIdSeq: { value: 500 },
      toolMeta: { value: {} },
    });
    context.loadWorkingSetFrom = sharedWeb.loadWorkingSetFrom;
    context.saveWorkingSetTo = sharedWeb.saveWorkingSetTo;
    context.freshBuffer = () => ({
      loadedFromDisk: false, busy: false, tokens: { input: 0, max: 0 },
      messages: [], chatItems: [], artifacts: [], composerDraft: '',
      personaEvents: [], pinvouReviews: [], pinvouSceneEvents: [],
      turnTimeline: [], activeTurnTimelineId: null,
    });
    context.hydratedChatItemKey = sharedWeb.hydratedChatItemKey;
    context.mergeHydratedMessages = sharedWeb.mergeHydratedMessages;

    const sessionStates = {};
    if (mode === 'live-merge') {
      // Partial live buffer for a session with remote/live activity not yet confirmed from disk.
      const partial = context.freshBuffer();
      partial.loadedFromDisk = false;
      partial.messages = [];
      partial.chatItems = [{ type: 'user', text: 'second question', messageIndex: 2, id: 88 }];
      sessionStates.s1 = partial;
    }

    function renderFromMessages() {
      state.chatItems = [];
      state.messages.forEach((m, index) => {
        const text = m.content[0].text;
        if (m.role === 'user') {
          state.chatItems.push({ type: 'user', text, messageIndex: index, id: ++idCounter });
        } else if (m.role === 'assistant') {
          state.chatItems.push({ type: 'assistant', text, html: `<p>${text}</p>`, messageIndex: index, id: ++idCounter });
        }
      });
    }

    Object.assign(context, {
      sessionStates,
      sessionSwitchRequestToken: 0,
      state,
      currentStreamId: 0,
      currentStreamText: '',
      pendingAssistantText: '',
      pendingAssistantBlocks: [],
      context: { currentStreamId: 0, currentStreamText: '', pendingAssistantText: '', pendingAssistantBlocks: [] },
      IS_WEB: true,
      settlePendingCapabilitySessionSwitch() {},
      reportSessionSwitchFailure(error) { throw error; },
      bt: key => key,
      restoreEvictedSessionDraft() {},
      switchActiveTo() {},
      beginSessionPresentationSync: () => Promise.resolve(),
      publishSessionTranscriptReady() {},
      reconcileArtifacts() {},
      syncPinvouSceneEventsForSession: () => Promise.resolve([]),
      loadSessionForClient: async () => saved,
      loadPersonaEventsForSession: async () => [],
      loadPinvouReviewsForSession: async () => [],
      invoke: async () => [],
      reportSidecarReadFailure() {},
      getBuffer: sid => sessionStates[sid] || null,
      raisePinvouSummonHighwater() {},
      isScheduledRunSession: () => false,
      mergeHydratedArtifacts: (a, b) => [...(a || []), ...(b || [])],
      filterSessionArtifacts: arts => arts || [],
      rerenderFromMessages: renderFromMessages,
      resetPendingAssistant() {},
      mergeHydratedChatItems: null, // set below
      scheduleShellPoll() {},
      webReplayPendingApprovals() {},
    });
    context.mergeHydratedChatItems = vm.runInContext(`(${mergeFnSource})`, context);
    const switchToSessionInternal = vm.runInContext(`(${switchFnSource})`, context);

    const switched = await switchToSessionInternal('s1', false, 'test', mode === 'live-merge' ? { hydrateLiveSession: true } : undefined);
    assert.equal(switched, true, `${mode}: switch completed`);
    assert.equal(state.activeSessionId, 's1');

    // An assistant tail streams after the last user bubble, then chat:done(interrupted) fires.
    const tailItem = { type: 'assistant', id: 999, text: 'partial interrupted answer', html: '<p>partial interrupted answer</p>', streaming: true };
    state.chatItems.push(tailItem);
    sharedWeb.preserveInterruptedAssistantPresentation();

    const preservedTail = state.chatItems.find(item => item && item.interruptedDisplayOnly);
    const recordedOrdinal = preservedTail ? preservedTail.afterUserOrdinal : null;
    const workingSetFromDisk = state.workingSetFromDisk;

    // Authoritative reload rebuilds chatItems without the unpersisted tail; bridge merges live items back.
    // An engine-inserted non-user record shifts persisted messageIndex values so numeric
    // anchor lookup alone cannot find the bubble — ordinal + text cross-check is the deciding leg.
    state.messages = [{ role: 'assistant', content: [{ type: 'text', text: 'interleaved runtime record' }] }, ...savedMessages];
    renderFromMessages();
    const userTwoIndex = state.chatItems.findIndex(item => item.type === 'user' && item.text === 'second question');
    context.mergeHydratedChatItems([preservedTail], 999);
    const tailAfterMerge = state.chatItems.find(item => item && item.text === 'partial interrupted answer');
    const tailKept = Boolean(tailAfterMerge) && state.chatItems.indexOf(tailAfterMerge) > userTwoIndex;

    assert.deepEqual(
      { workingSetFromDisk, recordedOrdinal, tailKept },
      { workingSetFromDisk: true, recordedOrdinal: 1, tailKept: true },
      `${mode}: Web order must match Tauri reference (workingSetFromDisk=true, recordedOrdinal=1, tailKept=true)`,
    );
    assert.equal(workingSetFromDisk, state.workingSetFromDisk, 'mirror stays stable');
  };
}

for (const mode of ['cold-load', 'live-merge']) {
  test(`P2-1: Web switchToSessionInternal ${mode} order preserves interrupted assistant tail`, async () => {
    await createInterruptedTailRunner()(mode);
  });
}

test('P2-1: shared loadWorkingSetFrom mirrors buf.loadedFromDisk both ways', () => {
  const state = { activeSessionId: 's1', chatItems: [] };
  const context = createSharedVm({ state });
  const sharedWeb = context.PinvouBridgeShared.create('web', {
    state,
    currentStreamText: { value: '' },
    currentStreamId: { value: 0 },
    pendingAssistantText: { value: '' },
    pendingAssistantBlocks: { value: [] },
    itemIdSeq: { value: 0 },
    toolMeta: { value: {} },
  });
  const buf = { loadedFromDisk: false, messages: [], chatItems: [], artifacts: [] };
  buf.loadedFromDisk = false;
  sharedWeb.loadWorkingSetFrom(buf);
  assert.equal(state.workingSetFromDisk, false);
  buf.loadedFromDisk = true;
  sharedWeb.loadWorkingSetFrom(buf);
  assert.equal(state.workingSetFromDisk, true);
});

test('P2-4: history replay bubbles strip scheduled-task guide for scene and non-scene payloads', () => {
  const guide = sceneApi.SCHEDULED_TASK_CHAT_GUIDE;
  const docMeta = createDocumentWritingMessageMeta('写一份通知');
  const markedBody = docMeta.pinvouPayloadText.replace('写一份通知', () => markSceneComposerBody('写一份通知', '(附件)'));
  const sceneWithGuide = `${guide}\n\n${markedBody}`;
  const plainWithGuide = `${guide}\n\n写一份通知`;
  const mentionBlock = buildSessionMentionBlock([{ sessionId: 's-7', title: '参考' }]);
  const guideMentionScene = `${guide}\n\n${mentionBlock}${markedBody}`;

  const state = {
    activeSessionId: 's1',
    messages: [
      { role: 'user', content: [{ type: 'text', text: sceneWithGuide }] },
      { role: 'user', content: [{ type: 'text', text: plainWithGuide }] },
      { role: 'user', content: [{ type: 'text', text: '普通用户正文' }] },
      { role: 'user', content: [{ type: 'text', text: guideMentionScene }] },
    ],
    chatItems: [],
    artifacts: [],
    pinvouSceneEvents: [],
    busy: false,
  };
  const context = createSharedVm({ state });
  context.window.__PINVOU_SCENE_PAYLOAD__ = publisherObject();
  context.window.__PINVOU_SESSION_MENTION__ = { splitSessionMentionBlock };
  context.PinvouBridgeMessages = { isGeneratedCompactionCheckpointBlocks: () => false };

  const userMessageDisplayText = (blocks) => blocks.map(b => b.text || '').join('');
  let nextId = 1;
  const addChatItem = item => { state.chatItems.push(Object.assign({ id: nextId++ }, item)); };
  const lane = {
    itemIdSeq: { value: 0 },
    toolMeta: { value: {} },
    emitPersonaAt() {},
    userMessageDisplayText,
    markSteered() {},
    sweepUnsettledTools() {},
    setRuntimeContextUpdatesPending() {},
    PLAN_TOOLS: new Set(),
    renderMarkdown: text => `<p>${text}</p>`,
  };
  const sharedWeb = context.PinvouBridgeShared.create('web', {
    state,
    addChatItem,
    notify() {},
    bt: key => key,
    BT_TABLE: { value: { zh: { reviewFillHeader: '复盘填写' }, en: { reviewFillHeader: 'Review fill' }, ja: { reviewFillHeader: 'レビュー入力' } } },
  });
  sharedWeb.rerenderFromMessagesCore(lane, {});

  const userBubbles = state.chatItems.filter(item => item.type === 'user');
  assert.deepEqual(plain(userBubbles.map(item => item.text)), [
    '写一份通知', '写一份通知', '普通用户正文', `${mentionBlock}写一份通知`,
  ]);
  assert.ok(!state.chatItems.some(item => typeof item.text === 'string' && item.text.includes('请通过提问帮我确定方案')),
    'internal scheduled-task guide text never appears in replay user bubbles');
});

test('P3: looksLikeUnresolvedSceneWrapper requires "- " bullet after the last anchor', () => {
  const prose = 'Report\n\n---\nPinvou 公文写作场景路由：\nDraft notes here without the exact route tail';
  const proseTitle = sceneTitleSource(prose);
  assert.ok(proseTitle && proseTitle.text === prose, 'header-only prose must not be treated as unresolved scene wrapper');

  // Simulate the real auto-title loop (`tauri/bridge.js`: null → titleText='' and stop;
  // non-empty text → title adopted). Prose is ordinary body text, so it now titles the
  // session directly instead of halting the scan with an empty title.
  const messages = [prose, 'Follow-up real topic here'];
  let titleText = '';
  for (const content of messages) {
    const sceneTitle = sceneTitleSource(content);
    if (!sceneTitle) { titleText = ''; break; }
    titleText = sceneTitle.text.trim();
    if (titleText) break;
  }
  assert.equal(titleText, prose, 'auto-title loop gets a real title from prose instead of stalling on null');

  // A real bullet-anchored unparseable old wrapper still returns null (conservative title keep).
  const unresolved = `Report\n\n---\nPinvou 公文写作场景路由：\n- 旧版路由正文\n\n旧版自检残段（无完整后缀）`;
  assert.equal(sceneTitleSource(unresolved), null, 'bullet-anchored unresolved wrapper still aborts naming on this message');

  // Last-anchor semantics: '- ' after first anchor but not after the last one must NOT classify.
  const lastAnchorNonBullet = `正文\n\n---\nPinvou 公文写作场景路由：\n- 第一处\n\n---\nPinvou 公文写作场景路由：\n手敲的非 bullet 行`;
  const lastTitle = sceneTitleSource(lastAnchorNonBullet);
  assert.ok(lastTitle && lastTitle.text === lastAnchorNonBullet);
});

test('P3: non-scene title fallback matches Rust first_send_title_source on paperclip tails', () => {
  // Rust first_send_title_source equivalent for plain bodies without session-message block:
  // strip leading session mention block, trim, keep non-empty body verbatim (never strips 📎 paragraphs).
  const rustFirstSendTitle = (message) => splitSessionMentionBlock(message).text.trim();

  const nonSceneCases = [
    'My notes\n\n📎 budget · draft',
    'My notes\n\n📎 single-line reminder',
    'My notes\n\n📎 ["budget.pdf"]',
    '📎 预算 · 草稿',
    '手打正文带 ⟦pinvu:composer⟧ 标记样式但非场景',
  ];
  for (const text of nonSceneCases) {
    const source = sceneTitleSource(text);
    assert.ok(source, `non-scene case must not return null: ${text}`);
    assert.equal(source.text, rustFirstSendTitle(text), `non-scene title matches Rust verbatim body: ${text}`);
    assert.deepEqual(source.attachmentNames, [], 'hand-typed / non-scene 📎 tail is not reported as attachment names');
  }

  // Pure-attachment production JSON line still yields empty body + first attachment fallback name.
  const pureAttachment = sceneTitleSource('📎 ["report.pdf"]');
  assert.equal(pureAttachment.text, '');
  assert.deepEqual(pureAttachment.attachmentNames, ['report.pdf']);

  // Real scene payload with real legacy trailing attachment tail still unpacks and carries names.
  const sceneMeta = createDocumentWritingMessageMeta('写一份通知');
  const legacyTailScene = sceneTitleSource(`${sceneMeta.pinvouPayloadText}\n\n📎 报告.pdf · 附表.xlsx`);
  assert.ok(legacyTailScene, 'scene wrapper with legacy attachment tail must still parse');
  assert.equal(legacyTailScene.text, '写一份通知');
  assert.deepEqual(legacyTailScene.attachmentNames, ['报告.pdf', '附表.xlsx']);

  const jsonTailScene = sceneTitleSource(`${sceneMeta.pinvouPayloadText}\n\n📎 ["报告.pdf"]`);
  assert.equal(jsonTailScene.text, '写一份通知');
  assert.deepEqual(jsonTailScene.attachmentNames, ['报告.pdf']);
});

test('stale comments & directives: compactNow cluster tag and composer-controls eslint-enable scope', () => {
  const shared = read('src', 'shared', 'bridge-shared-helpers.js');
  const compactIdx = shared.indexOf('async function compactNow() {');
  assert.ok(compactIdx > 0);
  const before = shared.slice(compactIdx - 120, compactIdx);
  assert.match(before, /\/\/ web\+tauriInteraction 共享\s*$/u, 'compactNow tag names its real clusters');

  // Verify actual runtime cluster membership rather than trusting tags alone.
  const context = createSharedVm();
  const tauriInteraction = context.PinvouBridgeShared.create('tauriInteraction', { state: {} });
  const tauriArtifacts = context.PinvouBridgeShared.create('tauriArtifacts', { state: {} });
  assert.equal(typeof tauriInteraction.compactNow, 'function', 'compactNow lives in tauriInteraction');
  assert.equal(tauriArtifacts.compactNow, undefined, 'compactNow is not in tauriArtifacts');

  const controls = read('src', 'features', 'chat', 'composer-controls.jsx');
  const disableIdx = controls.indexOf('/* eslint-disable sonarjs/cognitive-complexity');
  const kbIdx = controls.indexOf('const ComposerKbSelector = (');
  const enableIdx = controls.indexOf('/* eslint-enable sonarjs/cognitive-complexity');
  const modeChipIdx = controls.indexOf('const ComposerModeChip = (');
  assert.ok(disableIdx >= 0 && disableIdx < kbIdx, 'disable precedes ComposerKbSelector');
  assert.ok(enableIdx > kbIdx && enableIdx < modeChipIdx, 'eslint-enable restored after ComposerKbSelector, before ComposerModeChip');
  assert.equal((controls.match(/eslint-(?:disable|enable) sonarjs\/cognitive-complexity/g) || []).length, 2,
    'sonarjs/cognitive-complexity has exactly one balanced disable/enable pair');
});
