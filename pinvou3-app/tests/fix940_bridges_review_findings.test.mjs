import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

import { isActiveChildRecoveryNotice } from '../src/features/conversation/model-recovery.js';
import { localizeRuntimeErrorMessage } from '../src/shared/runtime-error-messages.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const read = (...parts) => fs.readFileSync(path.join(root, ...parts), 'utf8');
const plain = value => JSON.parse(JSON.stringify(value));
const tick = () => new Promise(resolve => { setTimeout(resolve, 0); });

async function waitFor(predicate, label) {
  for (let i = 0; i < 200; i += 1) {
    if (predicate()) return;
    await tick();
  }
  assert.ok(predicate(), `timed out waiting for: ${label}`);
}

function draftResult(uploadId, basename = `${uploadId}.pdf`) {
  const result = {
    basename,
    path: `/draft-uploads/${uploadId}/${basename}`,
    size: 12,
  };
  Object.defineProperty(result, '__pinvouManagedDraftAttachmentId', {
    configurable: true,
    value: uploadId,
    enumerable: false,
  });
  return result;
}

// Mirrors artifacts.js adoptManagedAttachments (lines 193-213) and
// bridge.js discardManagedAttachment (lines 867-875) over the harness invoke.
function createTauriChatHarness(options = {}) {
  const sandbox = {
    window: { __PINVOU_TAURI_BRIDGE_FEATURES__: {} },
    PinvouModelRecovery: { isActiveChildRecoveryNotice },
    console,
    setTimeout,
    clearTimeout,
  };
  vm.runInNewContext(read('src', 'shared', 'bridge-shared-helpers.js'), sandbox, {
    filename: 'shared/bridge-shared-helpers.js',
  });
  vm.runInNewContext(read('src', 'platform', 'tauri', 'bridge', 'chat.js'), sandbox, {
    filename: 'src/platform/tauri/bridge/chat.js',
  });
  const factory = sandbox.window.__PINVOU_TAURI_BRIDGE_FEATURES__.chat;
  const state = {
    activeSessionId: 'sA',
    messages: [],
    chatItems: [],
    queued: [],
    attachments: [],
    sessions: [{ id: 'sA' }, { id: 'sB' }],
    busy: false,
    composerDraft: '',
    composerPrefill: { id: 0, text: '', append: false },
    draftEpoch: 0,
    activeSkill: 'pptx',
    scheduledTaskPendingGuide: null,
    settings: { language: options.language || 'zh-Hans' },
  };
  const sessionStates = {
    sA: { queued: state.queued, busy: false, remoteTurnActive: false, composerDraft: '' },
    sB: { queued: [], busy: false, remoteTurnActive: false, composerDraft: '' },
  };
  const invokes = [];
  let chatBehavior = options.chatBehavior || (async () => null);
  const context = {
    state,
    async invoke(command, args) {
      invokes.push({ command, args: plain(args) });
      if (command === 'chat') return chatBehavior(args);
      if (command === 'adopt_draft_attachment') {
        return {
          basename: args.uploadId + '.pdf',
          path: `/sessions/${args.sessionId}/attachments/${args.uploadId}.pdf`,
          size: 12,
        };
      }
      return null;
    },
    notify() {},
    TAURI: { event: { emit() {} } },
    sessionStates,
    turnUsageDirty: {},
    personaPlaceholderTitles: {},
    renderMarkdown: text => String(text || ''),
    safeConsoleInfo() {},
    bt(key) { return key; },
    isDefaultChatTitle() { return false; },
    runSyncOnSession(sid, fn) {
      if (sid === state.activeSessionId) { fn(); return; }
      const prev = state.activeSessionId;
      state.activeSessionId = sid;
      try { fn(); } finally { state.activeSessionId = prev; }
    },
    startThinking() {},
    stopThinking() {},
    ensureSessionBufferLoaded() { return Promise.resolve(); },
    ensureSession: () => Promise.resolve(state.activeSessionId || 'sA'),
    getBuffer(sid) { return sessionStates[sid]; },
    recordPinvouSceneForMessage() {},
    recordSteeredMessages() {},
    reconcileRemoteTurn: () => Promise.resolve(true),
    markRemoteTurn() {},
    isScheduledRunSession() { return false; },
    adoptManagedAttachments: options.adoptManagedAttachments || (async (chips, sessionId) => {
      for (const chip of chips) {
        const uploadId = chip.result && chip.result.__pinvouManagedDraftAttachmentId;
        if (!uploadId) continue;
        const adopted = await context.invoke('adopt_draft_attachment', { sessionId, uploadId });
        Object.defineProperty(adopted, '__pinvouManagedAttachmentSessionId', {
          configurable: true,
          value: sessionId,
          enumerable: false,
        });
        chip.result = adopted;
      }
      return chips;
    }),
    discardManagedAttachment(result) {
      const draftUploadId = result && result.__pinvouManagedDraftAttachmentId;
      if (draftUploadId) {
        return context.invoke('cancel_draft_file_upload', { uploadId: draftUploadId });
      }
      const sessionId = result && result.__pinvouManagedAttachmentSessionId;
      if (!sessionId || !result.path) return Promise.resolve();
      return context.invoke('discard_dropped_attachment', { sessionId, path: result.path });
    },
    userMessageDisplayText(blocks) {
      return (Array.isArray(blocks) ? blocks : [])
        .filter(block => block && block.type === 'text')
        .map(block => String(block.text || ''))
        .join('');
    },
    parseScheduledTaskDraftFromText() { return null; },
    autoCreateScheduledTaskDraft() { return null; },
    currentStreamText: '',
    currentStreamId: 0,
    pendingAssistantText: '',
    pendingAssistantBlocks: [],
    itemIdSeq: 0,
  };
  const feature = factory(context);
  return {
    feature,
    state,
    sessionStates,
    invokes,
    setChatBehavior(fn) { chatBehavior = fn; },
  };
}

test('F10a: send failure while still on session A restores pre-adoption chip results and UI turn state', async () => {
  const h = createTauriChatHarness({
    chatBehavior: () => Promise.reject(new Error('backend send failed')),
  });
  const pre1 = draftResult('u1');
  const pre2 = draftResult('u2');
  const c1 = { status: 'ready', result: pre1, basename: 'u1.pdf' };
  const c2 = { status: 'ready', result: pre2, basename: 'u2.pdf' };
  h.state.attachments.push(c1, c2);

  await assert.rejects(
    h.feature.sendMessage('写报告', null),
    err => String(err && err.message || err).includes('backend send failed'),
  );

  assert.equal(h.state.attachments.length, 2, 'same-session failure keeps draft chips');
  assert.equal(c1.result, pre1, 'chip 1 result restored to pre-adoption object');
  assert.equal(c2.result, pre2, 'chip 2 result restored to pre-adoption object');
  assert.equal(c1.result.__pinvouManagedDraftAttachmentId, 'u1');
  assert.equal(c1.result.__pinvouManagedAttachmentSessionId, undefined);
  assert.equal(h.state.activeSkill, 'pptx', 'consumed activeSkill restored with UI snapshot');
  assert.equal(
    h.invokes.some(entry => entry.command === 'discard_dropped_attachment'),
    false,
    'still on session A must not discard session attachments',
  );
});

test('F10b: send failure after navigating to session B discards adopted session-A copies on backend and leaves no session-adopted chips in global strip', async () => {
  let rejectChat;
  const h = createTauriChatHarness({
    chatBehavior: () => new Promise((resolve, reject) => { rejectChat = reject; void resolve; }),
  });
  const pre = draftResult('u1');
  const chip = { status: 'ready', result: pre, basename: 'u1.pdf' };
  h.state.attachments.push(chip);

  const sendPromise = h.feature.sendMessage('跨会话附件测试', null);
  await waitFor(() => typeof rejectChat === 'function', 'web/chat dispatch reached');
  assert.equal(h.state.attachments.length, 1, 'chip still held by send');
  assert.ok(chip.result.__pinvouManagedAttachmentSessionId === 'sA', 'chip adopted to session A');

  h.state.activeSessionId = 'sB';
  rejectChat(new Error('backend send failed after navigation'));
  await assert.rejects(sendPromise, () => true);

  assert.equal(h.state.activeSessionId, 'sB');
  assert.deepEqual(plain(h.state.attachments), [], 'no adopted chip leaks into session B global strip');
  assert.equal(chip.result, pre, 'chip result reset back to pre-adoption draft record');
  assert.equal(chip.result.__pinvouManagedDraftAttachmentId, 'u1');

  const discards = h.invokes.filter(entry => entry.command === 'discard_dropped_attachment');
  assert.equal(discards.length, 1, 'exactly one adopted session copy discarded');
  assert.equal(discards[0].args.sessionId, 'sA', 'discard targets adopted session A, not current session B');
  assert.equal(discards[0].args.path, '/sessions/sA/attachments/u1.pdf');
  assert.equal(
    h.invokes.some(entry => entry.command === 'cancel_draft_file_upload'),
    false,
    'must discard the adopted session copy rather than only cancelling draft upload',
  );
});

test('F10c: partial adoption throw restores pre-adoption results on session A and abandons cleanly after navigation', async () => {
  const preA = draftResult('a1', 'a1.pdf');
  const preB = draftResult('a2', 'a2.pdf');
  const h1Custom = createTauriChatHarness({
    adoptManagedAttachments: async (chips, sessionId) => {
      const first = chips[0];
      first.result = Object.defineProperty({
        basename: first.basename,
        path: `/sessions/${sessionId}/attachments/${first.basename}`,
      }, '__pinvouManagedAttachmentSessionId', { value: sessionId, enumerable: false });
      throw new Error('second adopt failed');
    },
  });
  const chip1 = { status: 'ready', result: preA, basename: 'a1.pdf' };
  const chip2 = { status: 'ready', result: preB, basename: 'a2.pdf' };
  h1Custom.state.attachments.push(chip1, chip2);
  const r1 = await h1Custom.feature.sendMessage('部分采纳失败', null);
  assert.equal(r1, false, 'same-session partial adopt failure resolves false');
  assert.equal(chip1.result, preA, 'partially adopted chip restored to draft record');
  assert.equal(chip2.result, preB);
  assert.equal(h1Custom.state.attachments.length, 2);
  assert.ok(h1Custom.state.chatItems.some(item => item && item.type === 'system'
    && String(item.text).startsWith('deviceUploadFailed')));

  // (2) Partial adoption + navigation away during adopt: abandon adopted session copy
  // and reset chip results to pre-adoption records after abandon.
  const preB1 = draftResult('b1', 'b1.pdf');
  const preB2 = draftResult('b2', 'b2.pdf');
  const h2 = createTauriChatHarness({
    adoptManagedAttachments: async (chips, sessionId) => {
      const first = chips[0];
      first.result = Object.defineProperty({
        basename: first.basename,
        path: `/sessions/${sessionId}/attachments/${first.basename}`,
      }, '__pinvouManagedAttachmentSessionId', { value: sessionId, enumerable: false });
      h2.state.activeSessionId = 'sB';
      throw new Error('partial adopt then navigate');
    },
  });
  const chipB1 = { status: 'ready', result: preB1, basename: 'b1.pdf' };
  const chipB2 = { status: 'ready', result: preB2, basename: 'b2.pdf' };
  h2.state.attachments.push(chipB1, chipB2);
  const r2 = await h2.feature.sendMessage('部分采纳后切走', null);
  assert.equal(r2, 'restored', 'abandoned send restores text to session A draft');
  assert.deepEqual(plain(h2.state.attachments), [], 'global strip cleared of abandoned chips');
  assert.equal(chipB1.result, preB1, 'abandoned chip reset to draft record after discard');
  assert.equal(chipB2.result, preB2);
  const discards = h2.invokes.filter(entry => entry.command === 'discard_dropped_attachment');
  assert.equal(discards.length, 1, 'partially adopted session copy discarded on session A');
  assert.equal(discards[0].args.sessionId, 'sA');
  assert.equal(discards[0].args.path, `/sessions/sA/attachments/b1.pdf`);
  const cancels = h2.invokes.filter(entry => entry.command === 'cancel_draft_file_upload');
  assert.equal(cancels.length, 1, 'unadopted second draft upload still cancelled');
  assert.equal(cancels[0].args.uploadId, 'b2');
});

function createWebBridgeHarness() {
  const storage = new Map();
  const localStorage = {
    getItem(key) { return storage.has(key) ? storage.get(key) : null; },
    setItem(key, value) { storage.set(key, String(value)); },
    removeItem(key) { storage.delete(key); },
  };
  const handlers = {
    get_mode_state: () => Promise.resolve({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false }),
    web_access_list_sessions: () => Promise.resolve([]),
    web_access_update_settings: args => Promise.resolve({
      theme: 'genesis',
      color_scheme: 'system',
      language: (args && args.patch && args.patch.language) || 'zh-Hans',
    }),
  };
  const listeners = {};
  const windowObject = {
    PinvouPlatform: { kind: 'web', isWeb: true, capabilities: {}, can: () => false, canInvoke: () => false },
    __TAURI__: {
      core: {
        invoke: (name, args) => (handlers[name] ? handlers[name](args) : Promise.resolve(null)),
      },
      event: { listen: async (name, fn) => { (listeners[name] = listeners[name] || []).push(fn); return function () {}; } },
      dialog: { open: async () => null },
    },
    location: { search: '', href: 'https://example.test/pinvou3/remote/' },
    localStorage,
    crypto: { randomUUID: () => '00000000-0000-4000-8000-000000000000' },
    performance: { now: () => 0 },
    addEventListener() {},
    setTimeout,
    clearTimeout,
  };
  const context = vm.createContext({
    window: windowObject,
    document: {
      readyState: 'loading',
      addEventListener() {},
      createElement() { return { click() {}, remove() {}, style: {}, setAttribute() {} }; },
      body: { appendChild() {} },
    },
    navigator: { mediaDevices: null },
    localStorage,
    console,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    structuredClone,
    URL,
    URLSearchParams,
    Blob,
    Uint8Array,
    ArrayBuffer,
    TextEncoder,
    TextDecoder,
  });
  vm.runInContext(read('src', 'shared', 'bridge-shared-helpers.js'), context, { filename: 'shared/bridge-shared-helpers.js' });
  vm.runInContext(read('src', 'platform', 'web', 'bridge.js'), context, { filename: 'platform/web/bridge.js' });
  const flat = windowObject.TauriBridge;
  vm.runInContext(read('src', 'platform', 'web', 'bridge', 'domain-adapter.js'), context, { filename: 'platform/web/bridge/domain-adapter.js' });
  return {
    flat,
    api: windowObject.TauriBridge,
    view: () => flat.getState(),
    setHandler: (name, fn) => { handlers[name] = fn; },
    emit: (name, payload) => { (listeners[name] || []).forEach(fn => fn({ payload })); },
  };
}

async function primeWebSessionA(rt, sid = 'chat-a') {
  rt.setHandler('web_access_create_session', () => Promise.resolve({ id: sid, transcript_revision: 1 }));
  rt.setHandler('equip_persona', () => Promise.resolve({ id: 'persona-prime', name: '引导卡' }));
  rt.setHandler('rename_session', () => Promise.resolve({}));
  await rt.flat.equipPersona('persona-prime');
  await tick();
  assert.equal(rt.view().activeSessionId, sid, 'precondition: session A active');
}

test('F11: web scene first send and non-scene send pass titleText to web_access_chat like desktop', async () => {
  const rt = createWebBridgeHarness();
  const chatCalls = [];
  rt.setHandler('web_access_chat', (args) => {
    chatCalls.push(plain(args));
    return Promise.resolve({});
  });

  const sceneMeta = {
    pinvouPayloadText: '<scene-wrapper>\n写一份季度预算说明\n</scene-wrapper>',
  };
  // First send from draft materializes via web_access_create_session.
  rt.setHandler('web_access_create_session', () => Promise.resolve({ id: 'web-scene-1', transcript_revision: 1 }));
  const firstResult = await rt.flat.sendMessage('写一份季度预算说明', sceneMeta);
  assert.equal(firstResult, true, 'scene first send accepted');
  assert.equal(chatCalls.length, 1);
  assert.equal(chatCalls[0].message, sceneMeta.pinvouPayloadText, 'engine receives wrapped scene payload');
  assert.equal(chatCalls[0].titleText, '写一份季度预算说明', 'web_access_chat titleText is unwrapped user text');
  assert.equal(chatCalls[0].sessionId, 'web-scene-1');

  // Plain non-scene follow-up: titleText undefined (matches desktop doSendFor).
  rt.emit('chat:done', { session_id: 'web-scene-1', seq: 101 });
  await tick();
  const secondResult = await rt.flat.sendMessage('普通追问', null);
  assert.equal(secondResult, true);
  assert.equal(chatCalls.length, 2);
  assert.equal(chatCalls[1].message, '普通追问');
  assert.equal(chatCalls[1].titleText, undefined, 'non-scene send leaves titleText undefined');
  assert.equal(JSON.stringify(chatCalls[1]).includes('titleText'), false, 'undefined titleText omitted on wire JSON');
});

test('F11: web queued scene send flushes with unwrapped titleText and keeps admission in slot 8', async () => {
  const rt = createWebBridgeHarness();
  const chatCalls = [];
  rt.setHandler('web_access_chat', (args) => {
    chatCalls.push(plain(args));
    return Promise.resolve({});
  });
  await primeWebSessionA(rt, 'chat-a');

  const first = await rt.flat.sendMessage('第一条普通消息');
  assert.equal(first, true);
  assert.equal(rt.view().busy, true, 'first turn holds busy');

  const queuedOriginal = '帮我排一个发布计划';
  const queuedMeta = { pinvouPayloadText: `<guide-prefix>\n${queuedOriginal}` };
  const queuedResult = await rt.flat.sendMessage(queuedOriginal, queuedMeta);
  assert.equal(queuedResult, true);
  assert.equal(rt.view().queued.length, 1, 'scene send queued while busy');

  rt.emit('chat:done', { session_id: 'chat-a', seq: 101 });
  await waitFor(() => chatCalls.length === 2, 'queued head flushed to web_access_chat');
  await tick();
  assert.equal(chatCalls[1].message, queuedMeta.pinvouPayloadText);
  assert.equal(chatCalls[1].titleText, queuedOriginal, 'queued flush passes original text as titleText');
  assert.equal(rt.view().queued.length, 0, 'flushed head removed from queue');

  // Slot 8 admission token survived flush (admission owner released on settle so a
  // subsequent turn after chat:done can flush normally without deadlock).
  rt.emit('chat:done', { session_id: 'chat-a', seq: 102 });
  await waitFor(() => rt.view().busy === false, 'queued turn settles and busy clears');
  const source = read('src', 'platform', 'web', 'bridge.js');
  assert.match(source, /async function doSendFor\(sid, text, displayText, attachmentsPayload, meta, restrictTools, surfaceFailure, admission, titleText\)/);
  assert.match(source, /doSendForAdmitted\(sid, text, displayText, attachmentsPayload, meta, restrictTools, surfaceFailure, titleText\)/);
});

test('P3: writer profile error markers localize in zh/en/ja on desktop and web bridges; unmapped errors unchanged', async () => {
  const languages = ['zh-Hans', 'en', 'ja'];
  const cases = [
    { token: 'pptx_session_profile_unavailable', input: 'send_user_message failed: pptx_session_profile_unavailable' },
    { token: 'gongwen_session_profile_unavailable', input: new Error('send_user_message failed: gongwen_session_profile_unavailable') },
  ];

  for (const language of languages) {
    for (const { token, input } of cases) {
      const expected = localizeRuntimeErrorMessage(input, language);
      const rawMessage = typeof input === 'string' ? input : input.message;
      assert.notEqual(expected, rawMessage);
      assert.ok(!expected.includes(token), `localized copy must not leak token ${token}`);

      // Desktop bridge: invoke('chat') rejection -> errorText -> ⚠️ notice.
      const h = createTauriChatHarness({
        language,
        chatBehavior: () => Promise.reject(typeof input === 'string' ? new Error(input) : input),
      });
      await assert.rejects(h.feature.sendMessage('触发错误', null), () => true);
      const desktopNotice = h.state.chatItems.find(item => item && item.turnErrorNotice);
      assert.ok(desktopNotice, `${language}/${token}: desktop turn error notice emitted`);
      assert.equal(desktopNotice.text, '⚠️ ' + expected);

      // Web bridge: web_access_chat rejection -> displayTurnError -> ⚠️ notice.
      const rt = createWebBridgeHarness();
      await rt.api.settings.saveSettings({ language });
      rt.setHandler('web_access_chat', () => Promise.reject(new Error(rawMessage)));
      await primeWebSessionA(rt, `web-${language}`);
      const webResult = await rt.flat.sendMessage('触发错误');
      assert.equal(webResult, false, 'web dispatch rejection resolves false (surfaceFailure unset)');
      const webNotice = rt.view().chatItems.find(item => item && item.turnErrorNotice);
      assert.ok(webNotice, `${language}/${token}: web turn error notice emitted`);
      assert.equal(webNotice.text, '⚠️ ' + expected);
    }

    const unmapped = 'send_user_message failed: disk full';
    const hd = createTauriChatHarness({
      language,
      chatBehavior: () => Promise.reject(new Error(unmapped)),
    });
    await assert.rejects(hd.feature.sendMessage('触发未映射错误', null), () => true);
    const desktopNotice = hd.state.chatItems.find(item => item && item.turnErrorNotice);
    assert.equal(desktopNotice.text, '⚠️ ' + unmapped, `${language}: unmapped desktop error unchanged`);

    const rt = createWebBridgeHarness();
    await rt.api.settings.saveSettings({ language });
    rt.setHandler('web_access_chat', () => Promise.reject(new Error(unmapped)));
    await primeWebSessionA(rt, `web-unmapped-${language}`);
    await rt.flat.sendMessage('触发未映射错误');
    const webNotice = rt.view().chatItems.find(item => item && item.turnErrorNotice);
    assert.equal(webNotice.text, '⚠️ ' + unmapped, `${language}: unmapped web error unchanged`);
  }
});
