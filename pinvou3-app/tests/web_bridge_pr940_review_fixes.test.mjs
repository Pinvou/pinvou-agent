import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
// Normalize CRLF at the read boundary so Windows checkouts with core.autocrlf=true
// never break delimiter/regex pins or byte comparisons.
const readSource = (...parts) => fs.readFileSync(path.join(root, ...parts), 'utf8').replace(/\r\n/g, '\n');

const webSource = readSource('src', 'platform', 'web', 'bridge.js');
const tauriChatEventsSource = readSource('src', 'platform', 'tauri', 'bridge', 'chat-events.js');
const sharedHelpersSource = readSource('src', 'shared', 'bridge-shared-helpers.js');
const tauriChatSource = readSource('src', 'platform', 'tauri', 'bridge', 'chat.js');

// TypeScript AST gives exact function bounds (start of declaration → matching close
// brace) without counting braces inside strings, template literals, regexes or
// comments, and never over-slices into the next function.
function functionSlice(source, headerOrName) {
  const match = headerOrName.match(/function\s+([A-Za-z0-9_$]+)/u);
  const name = match ? match[1] : headerOrName;
  const file = ts.createSourceFile('lane.js', source, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
  const found = [];
  const visit = (node) => {
    if (ts.isFunctionDeclaration(node) && node.name && node.name.text === name) {
      found.push(source.slice(node.getStart(file), node.getEnd()));
    }
    ts.forEachChild(node, visit);
  };
  visit(file);
  assert.ok(found.length > 0, `${headerOrName} must exist in source`);
  return found[0];
}

// Strip // and /* */ comments (preserving string/template literals) before source
// pins so a gate wrapped in a comment cannot keep a pin green.
function stripSourceComments(source) {
  let out = '';
  let i = 0;
  while (i < source.length) {
    const ch = source[i];
    const next = source[i + 1];
    if (ch === '/' && next === '/') {
      while (i < source.length && source[i] !== '\n') i += 1;
      continue;
    }
    if (ch === '/' && next === '*') {
      i += 2;
      while (i < source.length && !(source[i] === '*' && source[i + 1] === '/')) i += 1;
      i += 2;
      continue;
    }
    if (ch === '"' || ch === "'" || ch === '`') {
      const quote = ch;
      out += ch;
      i += 1;
      while (i < source.length) {
        out += source[i];
        if (source[i] === '\\') {
          i += 1;
          out += source[i];
        } else if (source[i] === quote) {
          i += 1;
          break;
        }
        i += 1;
      }
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

function scenePublisher() {
  // Built from the real ESM module exports (imported dynamically once below).
  const publisher = {
    splitScenePayload: sceneApi.splitScenePayload,
    sceneTitleSource: sceneApi.sceneTitleSource,
    stripSceneProvenanceMark: sceneApi.stripSceneProvenanceMark,
  };
  Object.defineProperty(publisher, 'stripScheduledTaskGuidePrefix', {
    value: sceneApi.stripScheduledTaskGuidePrefix,
    enumerable: false,
  });
  Object.defineProperty(publisher, 'sceneDisplayBody', {
    value: sceneApi.sceneDisplayBody,
    enumerable: false,
  });
  return publisher;
}

const sceneApi = await import('../src/features/chat/scene-payload.js');
const mentionApi = await import('../src/features/chat/session-mention.js');
const {
  createDataVisualizationMessageMeta,
  createDocumentWritingMessageMeta,
  createPptDesignMessageMeta,
} = await import('../src/features/chat/work-scene-routes.js');
const { createVisualPosterMessageMeta } = await import('../src/features/chat/visual-poster-scene.js');
const { createPersonalWorkbenchMessageMeta } = await import('../src/features/chat/personal-workbench-scene.js');
const { SCENE_ATTACHMENT_PROMPT_COPY, markSceneComposerBody } = await import('../src/shared/scene-attachment-prompt-copy.js');

test('functionSlice bounds functions exactly and tolerates strings/comments/CRLF', () => {
  const fixture = [
    'function sample() {',
    '  const a = "} \\" "; // } \n',
    '  const b = `x ${ { deep: 1 } }`;',
    '  /* \n  }\n */',
    '  return { ok: true };',
    '}',
    'function afterTarget() { return 1; }',
  ].join('\n');
  const sliced = functionSlice(fixture, 'function sample()');
  assert.ok(sliced.includes('return { ok: true };'));
  assert.ok(!sliced.includes('afterTarget'), 'slice must stop at the target function close brace');

  const mergeSlice = functionSlice(webSource, 'mergeHydratedChatItems');
  assert.ok(!mergeSlice.includes('async function switchToSessionInternal'),
    'mergeHydratedChatItems slice must not bleed into switchToSessionInternal');
  const bubbleSlice = functionSlice(webSource, 'remoteSceneBubbleText');
  assert.ok(!bubbleSlice.includes('function applyRemoteUserMessageEvent'),
    'remoteSceneBubbleText slice must not bleed into applyRemoteUserMessageEvent');
  const modelConfigSlice = functionSlice(sharedHelpersSource, 'loadEffectiveModelConfig');
  assert.ok(!modelConfigSlice.includes('function toggleSuperPerm'),
    'loadEffectiveModelConfig slice must not bleed into toggleSuperPerm');
  const crlfSlice = functionSlice(fixture.replace(/\n/g, '\r\n'), 'function sample()');
  assert.ok(crlfSlice.includes('return { ok: true };') && !crlfSlice.includes('afterTarget'),
    'CRLF source must slice identically');
});

test('mergeHydratedChatItems drops start=-1 interrupted sentinel behaviorally (web)', () => {
  for (const source of [webSource, webSource.replace(/\n/g, '\r\n')]) {
    const state = {
      activeSessionId: 's1',
      chatItems: [{ id: 1, type: 'user', text: 'q1', messageIndex: 0 }],
      messages: [],
    };
    const context = vm.createContext({
      window: null,
      state,
      console,
      setTimeout,
      clearTimeout,
      hydratedChatItemKey: null,
      itemIdSeq: 10,
    });
    context.window = context;
    vm.runInContext(sharedHelpersSource, context, { filename: 'shared/bridge-shared-helpers.js' });
    const sharedWeb = context.PinvouBridgeShared.create('web', { state });
    context.hydratedChatItemKey = sharedWeb.hydratedChatItemKey;
    const merge = vm.runInContext(
      `(${functionSlice(source, 'mergeHydratedChatItems')})`,
      context,
    );

    const sentinel = {
      id: 55,
      type: 'assistant',
      text: 'orphan tail',
      html: '<p>orphan tail</p>',
      interruptedDisplayOnly: true,
      afterMessageIndex: 999,
      afterUserOrdinal: -1,
      afterUserText: 'question that is no longer in the transcript',
    };
    // Confirm precondition via the real shared range helper: this item's range is the sentinel.
    const rangeCluster = context.PinvouBridgeShared.create('web:158313', { state });
    assert.deepEqual(
      JSON.parse(JSON.stringify(rangeCluster.interruptedDisplayRange(sentinel))),
      { start: -1, end: -1 },
    );
    const surviving = { id: 56, type: 'assistant', text: 'still here', html: '<p>still here</p>' };
    merge([sentinel, surviving], 55);
    assert.deepEqual(
      state.chatItems.map(item => item.text),
      ['q1', 'still here'],
      'start=-1 sentinel item is dropped rather than appended; normal live item survives',
    );
  }
});

function createSceneAttachmentReplay(sharedSource, { sceneMeta, attachments, composerBody, mentionBlock = '', withSidecar = true, shiftNumericAnchor = false, unmarkedLegacyPrompt = false }) {
  const state = {
    activeSessionId: 's1',
    chatItems: [],
    messages: [],
    busy: false,
    workingSetFromDisk: true,
    pinvouSceneEvents: [],
    personaEvents: [],
  };
  const pendingAssistantText = { value: '' };
  const pendingAssistantBlocks = { value: [] };
  const context = vm.createContext({
    window: null,
    state,
    console,
    setTimeout,
    clearTimeout,
    TextEncoder,
    itemIdSeq: 10,
  });
  context.window = context;
  vm.runInContext(readSource('src', 'shared', 'bridge-messages.js'), context, { filename: 'shared/bridge-messages.js' });
  vm.runInContext(sharedSource, context, { filename: 'shared/bridge-shared-helpers.js' });
  context.window.__PINVOU_SCENE_PAYLOAD__ = scenePublisher();
  context.window.__PINVOU_SESSION_MENTION__ = {
    splitSessionMentionBlock: mentionApi.splitSessionMentionBlock,
    buildSessionMentionBlock: mentionApi.buildSessionMentionBlock,
  };
  let nextId = 100;
  const deps = {
    state,
    pendingAssistantText,
    pendingAssistantBlocks,
    toolMeta: { value: {} },
    itemIdSeq: { value: 500 },
    addChatItem(item) { item.id = ++nextId; state.chatItems.push(item); },
    bt: key => key,
    BT_TABLE: { zh: {}, en: {}, ja: {} },
    DELIVERABLE_EXTS: ['.md'],
  };
  const sharedWeb = context.PinvouBridgeShared.create('web', deps);
  const rangeCluster = context.PinvouBridgeShared.create('web:158313', { state });

  // 1. Live send: bubble shows formatAttachmentDisplayText(visibleOutgoing, atts) while the
  // backend persists display_chat_message(scenePayload, atts) with 📎 after the scene suffix.
  // ChatView: outgoing = String(text || '').trim(); visibleOutgoing = outgoing.
  const visibleOutgoing = (mentionBlock + composerBody).trim();
  const liveDisplayText = sharedWeb.formatAttachmentDisplayText(visibleOutgoing, attachments);
  const attachmentLine = '\n\n📎 ' + JSON.stringify(attachments.map(a => a.basename));
  const modelBody = unmarkedLegacyPrompt
    ? String(sceneMeta.pinvouPayloadText).replace(/^⟦pinvu:auto-attachment-prompt⟧/, '')
    : sceneMeta.pinvouPayloadText;
  const persistedPayload = mentionBlock + modelBody + attachmentLine;
  state.messages = [{ role: 'user', content: [{ type: 'text', text: persistedPayload }] }];
  state.chatItems = [
    { id: 1, type: 'user', text: liveDisplayText, messageIndex: 0 },
    { id: 2, type: 'assistant', text: 'partial interrupted answer', html: '<p>partial interrupted answer</p>', streaming: true },
  ];
  sharedWeb.preserveInterruptedAssistantPresentation();
  const preservedTail = state.chatItems.find(item => item && item.interruptedDisplayOnly);
  assert.ok(preservedTail, 'live interrupted assistant item was marked for preservation');
  assert.equal(preservedTail.afterUserText, liveDisplayText);

  // 2. Authoritative reload from disk (interrupted tail was never persisted).
  const sceneEvents = withSidecar ? [{ pos: 0, scene: sceneMeta.pinvouScene }] : [];
  state.pinvouSceneEvents = sceneEvents;
  state.chatItems = [];
  state.messages = shiftNumericAnchor
    ? [{ role: 'assistant', content: [{ type: 'text', text: 'interleaved runtime note' }] },
       { role: 'user', content: [{ type: 'text', text: persistedPayload }] }]
    : [{ role: 'user', content: [{ type: 'text', text: persistedPayload }] }];
  sharedWeb.rerenderFromMessagesCore({
    itemIdSeq: deps.itemIdSeq,
    toolMeta: deps.toolMeta,
    emitPersonaAt: () => {},
    userMessageDisplayText: sharedWeb.userMessageDisplayText,
    updateToolItem: () => {},
    PLAN_TOOLS: new Set(),
    renderMarkdown: text => `<p>${text}</p>`,
    markSteered: () => {},
    carefulBlockedItem: () => ({}),
    afterToolResultBackfill: () => {},
    rebuildToolMeta: () => {},
    sweepUnsettledTools: () => {},
  }, {});

  const contextMerge = vm.createContext({
    window: null,
    state,
    console,
    setTimeout,
    clearTimeout,
    hydratedChatItemKey: sharedWeb.hydratedChatItemKey,
    itemIdSeq: 500,
  });
  contextMerge.window = contextMerge;
  contextMerge.PinvouBridgeShared = context.PinvouBridgeShared;
  const merge = vm.runInContext(
    `(${functionSlice(webSource, 'mergeHydratedChatItems')})`,
    contextMerge,
  );
  return { state, rangeCluster, merge, preservedTail, liveDisplayText };
}

test('scene + attachment interrupted partial answer survives replay anchor equality and merge (web)', () => {
  const attachments = [{ basename: '季度数据.xlsx' }, { basename: '补充说明.txt' }];
  const body = '帮我写季度总结';
  const sceneMetas = [
    createDocumentWritingMessageMeta(markSceneComposerBody(body, SCENE_ATTACHMENT_PROMPT_COPY.zh)),
    createDataVisualizationMessageMeta(markSceneComposerBody(body, SCENE_ATTACHMENT_PROMPT_COPY.zh)),
    createPptDesignMessageMeta(markSceneComposerBody(body, SCENE_ATTACHMENT_PROMPT_COPY.zh)),
    createVisualPosterMessageMeta(markSceneComposerBody(body, SCENE_ATTACHMENT_PROMPT_COPY.zh)),
  ];
  const mentionBlock = mentionApi.buildSessionMentionBlock([{ sessionId: 'sess-1', title: '上次纪要' }]);

  for (const sceneMeta of sceneMetas) {
    for (const variant of [
      { withSidecar: true, shiftNumericAnchor: false, mentionBlock: '' },
      { withSidecar: true, shiftNumericAnchor: true, mentionBlock: '' },
      { withSidecar: false, shiftNumericAnchor: false, mentionBlock: '' },
      { withSidecar: true, shiftNumericAnchor: false, mentionBlock },
    ]) {
      const h = createSceneAttachmentReplay(sharedHelpersSource, { sceneMeta, attachments, composerBody: body, ...variant });
      const label = `${sceneMeta.pinvouScene} sidecar=${variant.withSidecar} shift=${variant.shiftNumericAnchor} mention=${!!variant.mentionBlock}`;
      const userBubble = h.state.chatItems.find(item => item.type === 'user');
      assert.equal(userBubble.text, h.liveDisplayText, `replay bubble keeps 📎 display line byte-exact: ${label}`);
      const range = h.rangeCluster.interruptedDisplayRange(h.preservedTail);
      assert.notEqual(range && range.start, -1, `interrupted range is not the -1 sentinel: ${label}`);
      h.merge([h.preservedTail], 999);
      const kept = h.state.chatItems.find(item => item && item.text === 'partial interrupted answer');
      assert.ok(kept, `web mergeHydratedChatItems preserves interrupted tail: ${label}`);
      assert.ok(h.state.chatItems.indexOf(kept) > h.state.chatItems.indexOf(userBubble), `tail sits after its anchor bubble: ${label}`);

      // Same scene body but a different attachment display line must STILL be a genuine mismatch.
      const mismatchTail = Object.assign({}, h.preservedTail, {
        id: 777,
        text: 'different tail',
        afterUserText: '帮我写季度总结\n\n📎 ["别的附件.xlsx"]',
      });
      assert.deepEqual(
        JSON.parse(JSON.stringify(h.rangeCluster.interruptedDisplayRange(mismatchTail))),
        { start: -1, end: -1 },
        `genuinely different anchor text still yields -1 sentinel: ${label}`,
      );
      h.merge([mismatchTail], 777);
      assert.ok(!h.state.chatItems.some(item => item && item.text === 'different tail'),
        `merge drops genuinely mismatched sentinel item: ${label}`);
    }
  }
});

test('empty-composer scene attachment interrupted tail survives replay and web merge across all 5 scenes', () => {
  const attachments = [
    { basename: '季度"]\n明细.xlsx' },
    { basename: '汇报 "终版" [v2].pdf' },
  ];
  const mentionBlock = mentionApi.buildSessionMentionBlock([{ sessionId: 'sess-empty', title: '参考会话' }]);
  const promptCopy = SCENE_ATTACHMENT_PROMPT_COPY.zh;
  const sceneMetaBuilders = [
    (body) => createDocumentWritingMessageMeta(markSceneComposerBody(body, promptCopy)),
    (body) => createDataVisualizationMessageMeta(markSceneComposerBody(body, promptCopy)),
    (body) => createPptDesignMessageMeta(markSceneComposerBody(body, promptCopy)),
    (body) => createVisualPosterMessageMeta(markSceneComposerBody(body, promptCopy)),
    (body) => createPersonalWorkbenchMessageMeta(markSceneComposerBody(body, promptCopy)),
  ];

  for (const buildMeta of sceneMetaBuilders) {
    const sceneMeta = buildMeta('');
    for (const variant of [
      { mentionBlock: '', withSidecar: true, shiftNumericAnchor: false },
      { mentionBlock, withSidecar: true, shiftNumericAnchor: false },
      { mentionBlock: '', withSidecar: false, shiftNumericAnchor: false },
      { mentionBlock, withSidecar: false, shiftNumericAnchor: true },
    ]) {
      const h = createSceneAttachmentReplay(sharedHelpersSource, {
        sceneMeta, attachments, composerBody: '', ...variant,
      });
      const label = `${sceneMeta.pinvouScene} mention=${!!variant.mentionBlock} sidecar=${variant.withSidecar} shift=${variant.shiftNumericAnchor}`;
      const userBubble = h.state.chatItems.find(item => item.type === 'user');
      assert.ok(userBubble, `empty-composer replay still emits the user bubble: ${label}`);
      assert.equal(userBubble.text, h.liveDisplayText, `replay bubble is exactly 📎 line (+ block): ${label}`);
      assert.equal(h.preservedTail.afterUserText, h.liveDisplayText);
      const range = h.rangeCluster.interruptedDisplayRange(h.preservedTail);
      assert.notEqual(range && range.start, -1, `range.start !== -1 for empty-composer scene: ${label}`);
      h.merge([h.preservedTail], 999);
      const kept = h.state.chatItems.find(item => item && item.text === 'partial interrupted answer');
      assert.ok(kept, `mergeHydratedChatItems preserves partial answer for empty-composer scene: ${label}`);
      assert.ok(h.state.chatItems.indexOf(kept) > h.state.chatItems.indexOf(userBubble), `tail anchored after bubble: ${label}`);

      // Negative control: different attachment list must still return the -1 sentinel and drop.
      const wrongAttsTail = Object.assign({}, h.preservedTail, {
        id: 778,
        text: 'wrong attachments tail',
        afterUserText: variant.mentionBlock
          ? `${variant.mentionBlock.trim()}\n\n📎 ["别的文件.txt"]`
          : '📎 ["别的文件.txt"]',
      });
      assert.deepEqual(
        JSON.parse(JSON.stringify(h.rangeCluster.interruptedDisplayRange(wrongAttsTail))),
        { start: -1, end: -1 },
        `different attachment list still yields -1 sentinel: ${label}`,
      );
      h.merge([wrongAttsTail], 778);
      assert.ok(!h.state.chatItems.some(item => item && item.text === 'wrong attachments tail'),
        `merge drops different-attachment sentinel item: ${label}`);
    }

    // Legacy unmarked transcript: body is the bare localized prompt sentence (no provenance mark).
    const legacy = createSceneAttachmentReplay(sharedHelpersSource, {
      sceneMeta, attachments, composerBody: '', unmarkedLegacyPrompt: true,
    });
    const legacyBubble = legacy.state.chatItems.find(item => item.type === 'user');
    assert.ok(legacyBubble, `legacy unmarked ${sceneMeta.pinvouScene}: bubble emitted`);
    assert.equal(legacyBubble.text, legacy.liveDisplayText, `legacy unmarked ${sceneMeta.pinvouScene}: prompt sentence mapped to empty body`);
    assert.notEqual(legacy.rangeCluster.interruptedDisplayRange(legacy.preservedTail).start, -1);
    legacy.merge([legacy.preservedTail], 999);
    assert.ok(legacy.state.chatItems.some(item => item && item.text === 'partial interrupted answer'),
      `legacy unmarked ${sceneMeta.pinvouScene}: merge preserves tail`);
  }

  // Negative control: genuinely different composer body against an empty-composer bubble still drops.
  const docEmpty = createDocumentWritingMessageMeta(markSceneComposerBody('', promptCopy));
  const hNeg = createSceneAttachmentReplay(sharedHelpersSource, {
    sceneMeta: docEmpty, attachments, composerBody: '',
  });
  const differentBodyTail = Object.assign({}, hNeg.preservedTail, {
    id: 779, text: 'other body tail', afterUserText: '帮我写总结\n\n📎 ' + JSON.stringify(attachments.map(a => a.basename)),
  });
  assert.deepEqual(
    JSON.parse(JSON.stringify(hNeg.rangeCluster.interruptedDisplayRange(differentBodyTail))),
    { start: -1, end: -1 },
  );
  hNeg.merge([differentBodyTail], 779);
  assert.ok(!hNeg.state.chatItems.some(item => item && item.text === 'other body tail'));

  // Composer-marked hand-typed body equal to the prompt sentence is user text, never blanked.
  const typedPromptBody = SCENE_ATTACHMENT_PROMPT_COPY.zh;
  const typedMeta = createDocumentWritingMessageMeta(markSceneComposerBody(typedPromptBody, promptCopy));
  const hTyped = createSceneAttachmentReplay(sharedHelpersSource, {
    sceneMeta: typedMeta, attachments, composerBody: typedPromptBody,
  });
  const typedBubble = hTyped.state.chatItems.find(item => item.type === 'user');
  assert.equal(typedBubble.text, hTyped.liveDisplayText);
  assert.equal(typedBubble.text, typedPromptBody + '\n\n📎 ' + JSON.stringify(attachments.map(a => a.basename)));
  assert.notEqual(hTyped.rangeCluster.interruptedDisplayRange(hTyped.preservedTail).start, -1);
});

test('ensureSessionBufferLoaded rejects stale batch commits and foreground-switch commits behaviorally', async () => {
  function makeHarness({ deferAux = false } = {}) {
    const state = { activeSessionId: 's-other', sessions: [{ id: 's1', message_count: 5 }] };
    const buf = { messages: [], chatItems: [], loadedFromDisk: false, busy: false };
    const sessionLoads = [];
    const auxLoads = [];
    let hydrateCalls = 0;
    let rerenderCalls = 0;
    const context = vm.createContext({
      console,
      setTimeout,
      clearTimeout,
      Promise,
      state,
      getBuffer: sid => (sid === 's1' ? buf : null),
      loadSessionForClient: () => new Promise((resolve) => { sessionLoads.push(resolve); }),
      loadPersonaEventsForSession: () => (deferAux
        ? new Promise((resolve) => { auxLoads.push({ kind: 'persona', resolve }); })
        : Promise.resolve([])),
      loadPinvouReviewsForSession: () => Promise.resolve([]),
      syncPinvouSceneEventsForSession: () => Promise.resolve([]),
      invoke: () => Promise.resolve([]),
      reportSidecarReadFailure() {},
      hydrateWorkingSetFromSaved(target, saved) {
        hydrateCalls += 1;
        target.messages = [...saved.messages];
      },
      raisePinvouSummonHighwater() {},
      runSyncOnSession(_sid, fn) { fn(); },
      resetPendingAssistant() {},
      rerenderFromMessages() { rerenderCalls += 1; },
      webReplayPendingApprovals() {},
    });
    const fn = vm.runInContext(`(${functionSlice(webSource, 'ensureSessionBufferLoaded')})`, context);
    return {
      state, buf, sessionLoads, auxLoads,
      counts: () => ({ hydrateCalls, rerenderCalls }),
      run: () => fn('s1'),
    };
  }

  // (a) Older overlapping load with MORE messages resolves last: only the batch-seq
  // gate (not the message-count early return) can reject its stale snapshot.
  {
    const h = makeHarness();
    const older = h.run();
    const newer = h.run();
    assert.equal(h.sessionLoads.length, 2, 'both calls reached loadSessionForClient');
    h.sessionLoads[1]({ messages: [1, 2, 3, 4, 5].map(n => ({ role: 'user', n })), metadata: { message_count: 5 } });
    await newer;
    assert.equal(h.buf.messages.length, 5);
    assert.equal(h.buf.loadedFromDisk, true);
    assert.equal(h.counts().rerenderCalls, 1);
    h.sessionLoads[0]({ messages: [1, 2, 3, 4, 5, 6, 7, 8].map(n => ({ role: 'user', n })), metadata: { message_count: 8 } });
    await older;
    assert.equal(h.buf.messages.length, 5, 'stale older batch must not overwrite the newer committed snapshot');
    assert.equal(h.counts().hydrateCalls, 1, 'stale older batch must not re-run hydration');
    assert.equal(h.counts().rerenderCalls, 1, 'stale older batch must not re-render');
  }

  // (b) Session becomes foreground during an auxiliary read: background commit aborts.
  {
    const h = makeHarness({ deferAux: true });
    const pending = h.run();
    h.sessionLoads[0]({ messages: [{ role: 'user', n: 1 }], metadata: { message_count: 5 } });
    for (let i = 0; i < 20 && h.auxLoads.length === 0; i += 1) {
      await new Promise(resolve => { setImmediate(resolve); });
    }
    assert.equal(h.auxLoads.length, 1, 'load reached auxiliary reads');
    h.state.activeSessionId = 's1';
    h.auxLoads[0].resolve([]);
    await pending;
    assert.equal(h.counts().hydrateCalls, 0, 'load that became foreground mid-aux-read must not commit');
    assert.equal(h.buf.loadedFromDisk, false, 'stale background load must not set loadedFromDisk');
  }
});

test('scheduleStreamNotify routes suppressed first deltas through the coalesced frame', () => {
  for (const [suppressNotify, startupNotificationBatching, expectImmediate] of [
    [false, false, true],
    [false, true, false],
    [true, false, false],
    [true, true, false],
  ]) {
    const timers = [];
    const pendingStreamNotifications = {};
    let immediateCalls = 0;
    const state = { activeSessionId: 's1' };
    const context = vm.createContext({
      window: {}, // no requestAnimationFrame → timer path
      setTimeout: fn => { timers.push(fn); return timers.length; },
      clearTimeout() {},
      console,
      state,
      suppressNotify,
      startupNotificationBatching,
      pendingStreamNotifications,
      STREAM_NOTIFY_MAX_WAIT_MS: 25,
      notify() { immediateCalls += 1; },
      immediateNotify() { immediateCalls += 1; },
      cancelPendingStreamNotify(sid) { delete pendingStreamNotifications[sid]; },
      runSyncOnSession(_sid, fn) { fn(); },
    });
    const program = [
      functionSlice(webSource, 'isNotifySuppressed'),
      functionSlice(webSource, 'scheduleStreamNotify'),
      'this.__schedule = scheduleStreamNotify;',
    ].join('\n');
    vm.runInContext(program, context);
    context.__schedule('s1', true);
    assert.equal(immediateCalls, expectImmediate ? 1 : 0,
      `first delta immediate publish for suppress=${suppressNotify}, batch=${startupNotificationBatching}`);
    if (expectImmediate) {
      assert.equal(timers.length, 0, 'immediate first-delta path schedules no coalesced timer');
    } else {
      assert.equal(timers.length, 1, 'suppressed first delta must schedule the coalesced timer');
      assert.ok(pendingStreamNotifications.s1, 'coalesced pending entry registered');
      timers[0]();
      assert.equal(immediateCalls, 1, 'coalesced frame publishes after working-set sync');
    }
  }
});

test('saveSettings and saveSearchSettings call publishSettings (comment-stripped slices)', () => {
  for (const name of ['saveSettings', 'saveSearchSettings']) {
    const clean = stripSourceComments(functionSlice(webSource, name));
    assert.match(clean, /window\.PinvouBridgeShared\.publishSettings\(state, settings\);/u,
      `${name} must publish through publishSettings`);
    assert.doesNotMatch(clean, /state\.settings\s*=\s*await invoke\(/u,
      `${name} must not assign state.settings directly`);
  }
});

test('remoteSceneBubbleText strips guide and mark after mention block behaviorally (both lanes)', () => {
  const guide = sceneApi.SCHEDULED_TASK_CHAT_GUIDE;
  for (const [label, source] of [['web', webSource], ['tauri chat-events', tauriChatEventsSource]]) {
    const context = vm.createContext({
      window: {
        __PINVOU_SCENE_PAYLOAD__: scenePublisher(),
        __PINVOU_SESSION_MENTION__: { splitSessionMentionBlock: mentionApi.splitSessionMentionBlock },
      },
    });
    const remoteSceneBubbleText = vm.runInContext(`(${functionSlice(source, 'remoteSceneBubbleText')})`, context);
    const mentionBlock = mentionApi.buildSessionMentionBlock([{ sessionId: 's-9', title: '参考会话' }]);
    const marked = mentionApi ? `${mentionBlock}${'⟦pinvu:composer⟧写一份通知'}` : '';
    assert.equal(remoteSceneBubbleText(marked), `${mentionBlock}写一份通知`, `${label}: mark stripped after mention block`);
    assert.equal(remoteSceneBubbleText(`${guide}\n\n${marked}`), `${mentionBlock}写一份通知`, `${label}: guide stripped before mention block`);
    assert.equal(remoteSceneBubbleText(`${guide}\n\n⟦pinvu:composer⟧写一份通知`), '写一份通知', `${label}: guide + mark without mention`);
    assert.equal(remoteSceneBubbleText('普通手打正文'), '普通手打正文', `${label}: plain text unchanged`);
  }
});

test('real web bridge: in-flight get_settings cannot overwrite saveSettings or saveSearchSettings', async () => {
  const storage = new Map();
  const localStorage = {
    getItem(key) { return storage.has(key) ? storage.get(key) : null; },
    setItem(key, value) { storage.set(key, String(value)); },
    removeItem(key) { storage.delete(key); },
  };
  const documentObject = {
    readyState: 'loading',
    addEventListener() {},
    createElement() { return { click() {}, remove() {}, style: {}, setAttribute() {} }; },
    body: { appendChild() {} },
  };
  let invokeResponse = async () => null;
  const windowObject = {
    PinvouPlatform: { kind: 'web', isWeb: true, capabilities: {}, can: () => false, canInvoke: () => false },
    __TAURI__: {
      core: { invoke: (...args) => invokeResponse(...args) },
      event: { listen: async () => function () {} },
      dialog: { open: async () => null },
    },
    location: { search: '', href: 'https://example.test/pinvou3/remote/' },
    localStorage,
    crypto: { randomUUID: () => '00000000-0000-4000-8000-000000000000' },
    performance: { now: () => 0 },
    btoa,
    atob,
    addEventListener() {},
    setTimeout,
    clearTimeout,
  };
  const context = vm.createContext({
    window: windowObject,
    document: documentObject,
    navigator: { mediaDevices: null },
    localStorage,
    console,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    btoa,
    atob,
    structuredClone,
    URL,
    URLSearchParams,
    Blob,
    Uint8Array,
    ArrayBuffer,
    TextEncoder,
    TextDecoder,
  });
  vm.runInContext(sharedHelpersSource, context, { filename: 'shared/bridge-shared-helpers.js' });
  vm.runInContext(webSource, context, { filename: 'platform/web/bridge.js' });
  const flat = windowObject.TauriBridge;

  // saveSettings
  let getSettingsIssued = false;
  let releaseGetSettings;
  const inFlightGetSettings = new Promise((resolve) => { releaseGetSettings = resolve; });
  invokeResponse = async (command) => {
    if (command === 'get_settings') { getSettingsIssued = true; return inFlightGetSettings; }
    if (command === 'web_access_update_settings') return { language: 'en', marker: 'saved' };
    return null;
  };
  const switching = flat.setActiveModel('model-1');
  for (let guard = 0; !getSettingsIssued && guard < 200; guard += 1) {
    await new Promise((resolve) => { setImmediate(resolve); });
  }
  assert.equal(getSettingsIssued, true, 'setActiveModel must reach the in-flight get_settings read');
  assert.equal(await flat.saveSettings({ language: 'en' }), true);
  releaseGetSettings({ language: 'zh-Hans', marker: 'stale' });
  await switching;
  assert.equal(flat.getState().settings.marker, 'saved',
    'an in-flight get_settings must not overwrite settings the user just saved');

  // saveSearchSettings (IS_WEB branch)
  getSettingsIssued = false;
  let releaseSecondRead;
  const secondRead = new Promise((resolve) => { releaseSecondRead = resolve; });
  invokeResponse = async (command) => {
    if (command === 'get_settings') { getSettingsIssued = true; return secondRead; }
    if (command === 'web_access_update_settings') return { language: 'en', marker: 'saved-search' };
    return null;
  };
  const backgroundRead = flat.setActiveModel('model-2');
  for (let guard = 0; !getSettingsIssued && guard < 200; guard += 1) {
    await new Promise((resolve) => { setImmediate(resolve); });
  }
  assert.equal(getSettingsIssued, true);
  assert.equal(await flat.saveSearchSettings({ safeSearch: 'off' }), true);
  releaseSecondRead({ language: 'en', marker: 'stale-search' });
  await backgroundRead;
  assert.equal(flat.getState().settings.marker, 'saved-search',
    'in-flight get_settings must not overwrite saved search settings');
});

test('loadEffectiveModelConfig clears snapshot only on model_selection_unavailable (real shared module)', async () => {
  for (const [mode, initial, expectedNext, expectedReturn, expectedNotifies] of [
    ['model_selection_unavailable: model record gone', { model_id: 'deleted' }, null, false, 1],
    ['transport socket closed', { model_id: 'kept' }, { model_id: 'kept' }, false, 0],
    [null, { model_id: 'old' }, { model_id: 'fresh' }, true, 1],
  ]) {
    const state = { activeSessionId: 's1', effectiveModelConfig: initial };
    const context = vm.createContext({ window: null, console });
    context.window = context;
    vm.runInContext(sharedHelpersSource, context);
    let notifies = 0;
    const cluster = context.PinvouBridgeShared.create('web', {
      state,
      notify: () => { notifies += 1; },
      invoke: async () => {
        if (mode) throw new Error(mode);
        return { model_id: 'fresh' };
      },
    });
    const result = await cluster.loadEffectiveModelConfig('s1');
    assert.equal(result, expectedReturn, `mode=${mode}: return value`);
    assert.deepEqual(state.effectiveModelConfig ? JSON.parse(JSON.stringify(state.effectiveModelConfig)) : null, expectedNext,
      `mode=${mode}: snapshot state`);
    assert.equal(notifies, expectedNotifies, `mode=${mode}: notify count`);
  }
});

test('visibleUserTurnIndex excludes steered bubbles and timeline refresh yields to fresh local starts', async () => {
  {
    const state = { chatItems: [] };
    const context = vm.createContext({ window: null });
    context.window = context;
    vm.runInContext(sharedHelpersSource, context);
    const cluster = context.PinvouBridgeShared.create('tauriChatEvents', { state });
    state.chatItems = [
      { type: 'user', text: 'q0' },
      { type: 'user', text: 'steered mid-turn', steeredMidTurn: true },
      { type: 'assistant', text: 'a' },
    ];
    assert.equal(cluster.visibleUserTurnIndex(), 0,
      'one plain user bubble gives ordinal index 0 (steered bubble must not count)');
    state.chatItems.push({ type: 'user', text: 'q1' });
    assert.equal(cluster.visibleUserTurnIndex(), 1,
      'steered bubble between q0 and q1 must not shift the user turn index to 2');
  }

  const cleanTimelineSource = stripSourceComments(tauriChatEventsSource);
  const timelineSlice = functionSlice(cleanTimelineSource, 'refreshAuthoritativeTurnTimeline');
  for (const localTimestampOffset of [60_000, -60_000]) {
    const authoritative = [{ turn_id: 't-authoritative', event: 'user_start', timestamp: Date.now() - 120_000 }];
    const localStart = { turn_id: 't-local-new', event: 'user_start', timestamp: Date.now() + localTimestampOffset };
    const state = { turnTimeline: [localStart] };
    let notifies = 0;
    const context = vm.createContext({
      Date,
      Promise,
      Object,
      Array,
      Number,
      state,
      invoke: () => Promise.resolve(authoritative),
      runSyncOnSession(_sid, fn) { fn(); },
      authoritativeTimelineMissesKnownCompletion: () => false,
      latestTimelineCompletion: () => 0,
      notify: () => { notifies += 1; },
      safeConsoleInfo() {},
    });
    const refresh = vm.runInContext(`(${timelineSlice})`, context);
    const changed = await refresh('s1');
    if (localTimestampOffset > 0) {
      assert.equal(changed, false, 'a local user_start newer than the read start defers wholesale replace');
      assert.equal(state.turnTimeline[0], localStart, 'local anchor timeline left intact');
      assert.equal(notifies, 0);
    } else {
      assert.equal(changed, true, 'an older local start present/outdated does not block authoritative refresh');
      assert.equal(state.turnTimeline, authoritative);
      assert.equal(notifies, 1);
    }
  }

  const cleanChat = stripSourceComments(tauriChatSource);
  const doSendSlice = functionSlice(cleanChat, 'doSendFor');
  assert.match(
    doSendSlice,
    /ui_turn_index:\s*Math\.max\(0,\s*state\.chatItems\.filter\(function \(item\) \{\s*return item && item\.type === "user" && !item\.steeredMidTurn;\s*\}\)\.length - 1\)/u,
    'the local send anchor must count only non-steered user bubbles',
  );
});
