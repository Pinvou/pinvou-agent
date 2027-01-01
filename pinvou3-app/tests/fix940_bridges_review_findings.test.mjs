import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

import { isActiveChildRecoveryNotice } from '../src/features/conversation/model-recovery.js';
import { localizeRuntimeErrorMessage, RUNTIME_ERROR_MESSAGES } from '../src/shared/runtime-error-messages.mjs';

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

function draftResult(uploadId, basename, filePath) {
  const result = {
    basename,
    path: filePath,
    size: 12,
  };
  Object.defineProperty(result, '__pinvouManagedDraftAttachmentId', {
    configurable: true,
    value: uploadId,
    enumerable: false,
  });
  return result;
}

// Mirrors artifacts.js adoptManagedAttachments (lines 193-213), bridge.js
// discardManagedAttachment (lines 867-875) and attachment_upload.rs adopt_upload
// (lines 400-435: copy draft -> target attachments/<uploadId>/, then DELETE the
// draft source dir; target_dir idempotent branch also deletes draft source;
// ingest failure cleans target_dir only, leaving source draft intact).
function createTauriChatHarness(options = {}) {
  const sandbox = {
    window: { __PINVOU_TAURI_BRIDGE_FEATURES__: {} },
    PinvouModelRecovery: { isActiveChildRecoveryNotice },
    console,
    setTimeout,
    clearTimeout,
  };
  // Mirror production wiring: the app bundle (ESM) publishes the shared
  // runtime-marker table that bridge-messages.js consumes.
  sandbox.window.PinvouRuntimeErrorMessages = {
    messages: RUNTIME_ERROR_MESSAGES,
    localize: localizeRuntimeErrorMessage,
  };
  vm.runInNewContext(read('src', 'shared', 'bridge-messages.js'), sandbox, {
    filename: 'shared/bridge-messages.js',
  });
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
  const diskPaths = new Set();
  const draftMeta = new Map();
  const failAdoptUploadIds = new Set(options.failAdoptUploadIds || []);
  let chatBehavior = options.chatBehavior || (async () => null);

  function removeDraftDir(uploadId) {
    for (const filePath of [...diskPaths]) {
      if (filePath.startsWith(`/draft-uploads/${uploadId}/`)) diskPaths.delete(filePath);
    }
  }

  const context = {
    state,
    async invoke(command, args) {
      invokes.push({ command, args: plain(args) });
      if (command === 'chat') return chatBehavior(args);
      if (command === 'adopt_draft_attachment') {
        const meta = draftMeta.get(args.uploadId);
        const basename = meta ? meta.basename : `${args.uploadId}.pdf`;
        const draftPath = meta ? meta.path : `/draft-uploads/${args.uploadId}/${basename}`;
        const targetDir = `/sessions/${args.sessionId}/attachments/${args.uploadId}`;
        const targetPath = `${targetDir}/${basename}`;
        if (diskPaths.has(targetPath)) {
          // target_dir idempotent branch also removes leftover draft source.
          removeDraftDir(args.uploadId);
          return { basename, path: targetPath, size: 12 };
        }
        if (!diskPaths.has(draftPath)) {
          throw new Error('附件草稿不存在');
        }
        if (failAdoptUploadIds.has(args.uploadId)) {
          throw new Error(`simulated adopt failure for ${args.uploadId}`);
        }
        diskPaths.add(targetPath);
        removeDraftDir(args.uploadId);
        return { basename, path: targetPath, size: 12 };
      }
      if (command === 'discard_dropped_attachment') {
        if (args.path.startsWith(`/sessions/${args.sessionId}/`)) diskPaths.delete(args.path);
        return null;
      }
      if (command === 'cancel_draft_file_upload') {
        removeDraftDir(args.uploadId);
        return null;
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
    // Desktop bridge.js BT_TABLE has no runtime-marker keys, so real bt() returns
    // undefined for them; chat.js's bt wrapper falls back to PinvouBridgeMessages.
    bt(key) {
      if (key === 'pptxSessionProfileUnavailable' || key === 'gongwenSessionProfileUnavailable' || key === 'checkpointBusy') {
        return;
      }
      return key;
    },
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
        chip.basename = adopted.basename || chip.basename;
        if (options.afterAdopt) options.afterAdopt(chip, chips);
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

  function addDraftChip(uploadId, basename = `${uploadId}.pdf`) {
    const filePath = `/draft-uploads/${uploadId}/${basename}`;
    diskPaths.add(filePath);
    draftMeta.set(uploadId, { path: filePath, basename });
    const pre = draftResult(uploadId, basename, filePath);
    const chip = { status: 'ready', result: pre, basename };
    state.attachments.push(chip);
    return { chip, pre, draftPath: filePath };
  }

  async function removeChip(chip) {
    await context.discardManagedAttachment(chip.result);
    const index = state.attachments.indexOf(chip);
    if (index >= 0) state.attachments.splice(index, 1);
  }

  return {
    feature,
    state,
    sessionStates,
    invokes,
    diskPaths,
    addDraftChip,
    removeChip,
    setChatBehavior(fn) { chatBehavior = fn; },
  };
}

test('F10a: same-session send failure keeps adopted results; chip removal discards session files with zero leaks', async () => {
  const h = createTauriChatHarness({
    chatBehavior: () => Promise.reject(new Error('backend send failed')),
  });
  const { chip: c1, pre: pre1, draftPath: draftPath1 } = h.addDraftChip('u1');
  const { chip: c2, draftPath: draftPath2 } = h.addDraftChip('u2');

  await assert.rejects(
    h.feature.sendMessage('写报告', null),
    err => String(err && err.message || err).includes('backend send failed'),
  );

  assert.equal(h.state.attachments.length, 2, 'same-session failure keeps chips on the composer');
  assert.notEqual(c1.result, pre1, 'adopted chip must NOT be reset to deleted draft record');
  assert.equal(c1.result.__pinvouManagedAttachmentSessionId, 'sA');
  assert.equal(c2.result.__pinvouManagedAttachmentSessionId, 'sA');
  assert.ok(h.diskPaths.has(c1.result.path), 'chip 1 path exists on disk');
  assert.ok(h.diskPaths.has(c2.result.path), 'chip 2 path exists on disk');
  assert.equal(h.diskPaths.has(draftPath1), false, 'adopt deleted chip 1 draft source');
  assert.equal(h.diskPaths.has(draftPath2), false, 'adopt deleted chip 2 draft source');
  assert.equal(h.state.activeSkill, 'pptx', 'consumed activeSkill restored with UI snapshot');

  await h.removeChip(c1);
  await h.removeChip(c2);
  assert.deepEqual(h.state.attachments, []);
  assert.equal(h.diskPaths.size, 0, 'removing adopted chips leaves zero files on disk (no session-A leak)');

  const discards = h.invokes.filter(entry => entry.command === 'discard_dropped_attachment');
  assert.deepEqual(discards.map(entry => entry.args.sessionId), ['sA', 'sA']);
  const cancels = h.invokes.filter(entry => entry.command === 'cancel_draft_file_upload');
  assert.equal(cancels.length, 0, 'removal must NOT route through cancel_draft_file_upload');
});

test('F10b-switch: after same-session failure on A, switching to B and sending succeeds without deleted-draft re-adoption', async () => {
  const h = createTauriChatHarness();
  const { chip: c1 } = h.addDraftChip('u1');
  const { chip: c2 } = h.addDraftChip('u2');
  const adoptedPaths = [];

  h.setChatBehavior(async (args) => {
    if (args.message === '第一次发送') throw new Error('backend send failed');
    for (const att of args.attachments || []) {
      assert.ok(h.diskPaths.has(att.path), `chat attachment path must exist on disk: ${att.path}`);
    }
    return null;
  });

  await assert.rejects(h.feature.sendMessage('第一次发送', null), () => true);
  adoptedPaths.push(c1.result.path, c2.result.path);
  assert.equal(h.state.busy, false, 'failed turn resets busy');

  // Add a fresh unadopted draft chip before sending on B as well.
  const fresh = h.addDraftChip('u3');
  h.state.activeSessionId = 'sB';
  const chatBefore = h.invokes.filter(entry => entry.command === 'chat').length;
  const result = await h.feature.sendMessage('切到B重试', null);
  assert.equal(result, true, 'send on session B succeeds (no 附件草稿不存在)');
  assert.equal(h.invokes.filter(entry => entry.command === 'chat').length, chatBefore + 1, 'chat invoked on B');
  assert.equal(
    h.state.chatItems.some(item => item && String(item.text || '').includes('附件草稿不存在')),
    false,
    'no stale draft-missing error shown',
  );

  // adoptManagedAttachments skips results already adopted (no draft uploadId)
  // and adopts only the fresh draft chip to B from its intact draft source.
  const bAdopts = h.invokes.filter(entry => entry.command === 'adopt_draft_attachment' && entry.args.sessionId === 'sB');
  assert.deepEqual(bAdopts.map(entry => entry.args.uploadId), ['u3'], 'only unadopted draft chip is adopted to B');
  assert.ok(h.diskPaths.has(c1.result.path) && h.diskPaths.has(c2.result.path), 'session-A adopted files still exist');
  assert.ok(h.diskPaths.has(fresh.chip.result.path), 'fresh chip adopted into session B exists on disk');
  assert.ok(adoptedPaths.every(p => p.startsWith('/sessions/sA/')));
});

test('F10b: send failure after navigating to session B discards adopted session-A copies on backend and leaves no session-adopted chips in global strip', async () => {
  let rejectChat;
  const h = createTauriChatHarness({
    chatBehavior: () => new Promise((resolve, reject) => { rejectChat = reject; void resolve; }),
  });
  const { chip, pre, draftPath } = h.addDraftChip('u1');

  const sendPromise = h.feature.sendMessage('跨会话附件测试', null);
  await waitFor(() => typeof rejectChat === 'function', 'chat dispatch reached');
  assert.equal(h.state.attachments.length, 1);
  assert.equal(chip.result.__pinvouManagedAttachmentSessionId, 'sA');
  assert.equal(h.diskPaths.has(draftPath), false, 'draft source deleted by adoption');

  h.state.activeSessionId = 'sB';
  rejectChat(new Error('backend send failed after navigation'));
  await assert.rejects(sendPromise, () => true);

  assert.equal(h.state.activeSessionId, 'sB');
  assert.deepEqual(plain(h.state.attachments), [], 'no adopted chip leaks into session B global strip');
  assert.equal(chip.result, pre, 'detached chip object reset after discard');
  assert.equal(h.diskPaths.size, 0, 'adopted session copy discarded from disk, draft already gone');

  const discards = h.invokes.filter(entry => entry.command === 'discard_dropped_attachment');
  assert.equal(discards.length, 1);
  assert.equal(discards[0].args.sessionId, 'sA');
  assert.equal(discards[0].args.path, `/sessions/sA/attachments/u1/${pre.basename}`);
  assert.equal(h.invokes.some(entry => entry.command === 'cancel_draft_file_upload'), false);
});

test('F10c: partial adoption on session A keeps adopted chip results and intact unadopted draft results; cleanup leaves zero files', async () => {
  // (1) Partial adoption, still on session A: chip 1 adopted, chip 2 fails adopt.
  const h1 = createTauriChatHarness({ failAdoptUploadIds: ['a2'] });
  const { chip: chip1, pre: preA, draftPath: draft1 } = h1.addDraftChip('a1', 'a1.pdf');
  const { chip: chip2, pre: preB, draftPath: draft2 } = h1.addDraftChip('a2', 'a2.pdf');
  const r1 = await h1.feature.sendMessage('部分采纳失败', null);
  assert.equal(r1, false, 'same-session partial adopt failure resolves false');
  assert.notEqual(chip1.result, preA, 'chip 1 keeps valid adopted session-A result');
  assert.equal(chip1.result.__pinvouManagedAttachmentSessionId, 'sA');
  assert.ok(h1.diskPaths.has(chip1.result.path), 'chip 1 session-A file exists on disk');
  assert.equal(h1.diskPaths.has(draft1), false, 'chip 1 draft source was deleted by adopt');
  assert.equal(chip2.result, preB, 'chip 2 still holds its unadopted draft record');
  assert.ok(h1.diskPaths.has(draft2), 'chip 2 draft source is still intact after failed adopt');
  assert.equal(h1.state.attachments.length, 2);
  assert.ok(h1.state.chatItems.some(item => item && item.type === 'system'
    && String(item.text).startsWith('deviceUploadFailed')));
  assert.equal(h1.invokes.some(entry => entry.command === 'chat'), false, 'no chat dispatched');

  await h1.removeChip(chip1);
  await h1.removeChip(chip2);
  assert.equal(h1.diskPaths.size, 0, 'removing both chips deletes session-A copy and draft, zero orphans');
  assert.equal(h1.invokes.filter(entry => entry.command === 'discard_dropped_attachment').length, 1);
  assert.equal(h1.invokes.filter(entry => entry.command === 'cancel_draft_file_upload').length, 1);

  // (2) Partial adoption + navigation away during adopt: abandon adopted session copy
  // and reset detached chip objects after discard.
  const h2 = createTauriChatHarness({
    afterAdopt() {
      h2.state.activeSessionId = 'sB';
      throw new Error('partial adopt then navigate');
    },
  });
  const { chip: chipB1, pre: preB1 } = h2.addDraftChip('b1', 'b1.pdf');
  const { chip: chipB2, pre: preB2 } = h2.addDraftChip('b2', 'b2.pdf');
  const r2 = await h2.feature.sendMessage('部分采纳后切走', null);
  assert.equal(r2, 'restored');
  assert.deepEqual(plain(h2.state.attachments), []);
  assert.equal(chipB1.result, preB1);
  assert.equal(chipB2.result, preB2);
  assert.equal(h2.diskPaths.size, 0, 'abandon removed both adopted session copy and unadopted draft from disk');
  const discards = h2.invokes.filter(entry => entry.command === 'discard_dropped_attachment');
  assert.equal(discards.length, 1);
  assert.equal(discards[0].args.sessionId, 'sA');
  assert.equal(discards[0].args.path, `/sessions/sA/attachments/b1/b1.pdf`);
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
  vm.runInContext(read('src', 'shared', 'bridge-messages.js'), context, { filename: 'shared/bridge-messages.js' });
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
  rt.setHandler('web_access_create_session', () => Promise.resolve({ id: 'web-scene-1', transcript_revision: 1 }));
  const firstResult = await rt.flat.sendMessage('写一份季度预算说明', sceneMeta);
  assert.equal(firstResult, true, 'scene first send accepted');
  assert.equal(chatCalls.length, 1);
  assert.equal(chatCalls[0].message, sceneMeta.pinvouPayloadText, 'engine receives wrapped scene payload');
  assert.equal(chatCalls[0].titleText, '写一份季度预算说明', 'web_access_chat titleText is unwrapped user text');
  assert.equal(chatCalls[0].sessionId, 'web-scene-1');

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

  rt.emit('chat:done', { session_id: 'chat-a', seq: 102 });
  await waitFor(() => rt.view().busy === false, 'queued turn settles and busy clears');
  const source = read('src', 'platform', 'web', 'bridge.js');
  assert.match(source, /async function doSendFor\(sid, text, displayText, attachmentsPayload, meta, restrictTools, surfaceFailure, admission, titleText\)/);
  assert.match(source, /doSendForAdmitted\(sid, text, displayText, attachmentsPayload, meta, restrictTools, surfaceFailure, titleText\)/);
});

test('bridge-messages.js runtime error copy is owned by runtime-error-messages.mjs with zh/en/ja parity', () => {
  const sandbox = { window: {} };
  sandbox.window.PinvouRuntimeErrorMessages = {
    messages: RUNTIME_ERROR_MESSAGES,
    localize: localizeRuntimeErrorMessage,
  };
  vm.runInNewContext(read('src', 'shared', 'bridge-messages.js'), sandbox, { filename: 'shared/bridge-messages.js' });
  const api = sandbox.window.PinvouBridgeMessages;
  assert.ok(api && api.runtimeErrorMessages && typeof api.runtimeErrorMessage === 'function');
  const table = api.runtimeErrorMessages;
  const expectedKeys = ['checkpointBusy', 'gongwenSessionProfileUnavailable', 'pptxSessionProfileUnavailable'];
  for (const locale of ['zh', 'en', 'ja']) {
    assert.deepEqual([...Object.keys(table[locale])].sort((a, b) => a.localeCompare(b)), expectedKeys, `${locale} key parity`);
  }
  const keyToToken = {
    checkpointBusy: 'CHECKPOINT_BUSY',
    pptxSessionProfileUnavailable: 'pptx_session_profile_unavailable',
    gongwenSessionProfileUnavailable: 'gongwen_session_profile_unavailable',
  };
  for (const [key, token] of Object.entries(keyToToken)) {
    assert.equal(api.runtimeErrorMessage(key, 'zh-Hans'), localizeRuntimeErrorMessage(token, 'zh-Hans'));
    assert.equal(api.runtimeErrorMessage(key, 'en'), localizeRuntimeErrorMessage(token, 'en'));
    assert.equal(api.runtimeErrorMessage(key, 'ja'), localizeRuntimeErrorMessage(token, 'ja'));
    assert.equal(table.zh[key], localizeRuntimeErrorMessage(token, 'zh-Hans'));
    assert.equal(table.en[key], localizeRuntimeErrorMessage(token, 'en'));
    assert.equal(table.ja[key], localizeRuntimeErrorMessage(token, 'ja'));
  }
  // Without the published shared table the classic lookup degrades to
  // undefined instead of resurrecting a local copy: the ESM owner is the only
  // place this copy may live.
  const bare = { window: {} };
  vm.runInNewContext(read('src', 'shared', 'bridge-messages.js'), bare, { filename: 'shared/bridge-messages.js' });
  assert.equal(bare.window.PinvouBridgeMessages.runtimeErrorMessage('checkpointBusy', 'en'), undefined);
  const bareTable = bare.window.PinvouBridgeMessages.runtimeErrorMessages;
  assert.deepEqual(Object.keys(bareTable).sort((a, b) => a.localeCompare(b)), ['en', 'ja', 'zh']);
  for (const locale of ['zh', 'en', 'ja']) {
    assert.deepEqual(
      [...Object.keys(bareTable[locale])].sort((a, b) => a.localeCompare(b)),
      expectedKeys,
      `${locale} still exposes the camelCase key surface without the shared table`,
    );
    for (const key of expectedKeys) {
      assert.equal(bareTable[locale][key], undefined, `${locale}/${key} must not resurrect a local copy`);
    }
  }
});

test('P3: writer profile and checkpoint markers localize via bt() in zh/en/ja on desktop and web bridges; unmapped errors unchanged', async () => {
  const languages = ['zh-Hans', 'en', 'ja'];
  const cases = [
    { token: 'pptx_session_profile_unavailable', input: 'send_user_message failed: pptx_session_profile_unavailable' },
    { token: 'gongwen_session_profile_unavailable', input: new Error('send_user_message failed: gongwen_session_profile_unavailable') },
    { token: 'CHECKPOINT_BUSY', input: new Error('rewind: CHECKPOINT_BUSY') },
  ];

  for (const language of languages) {
    for (const { token, input } of cases) {
      const expected = localizeRuntimeErrorMessage(input, language);
      const rawMessage = typeof input === 'string' ? input : input.message;
      assert.notEqual(expected, rawMessage);
      assert.ok(!expected.includes(token), `localized copy must not leak token ${token}`);

      const h = createTauriChatHarness({
        language,
        chatBehavior: () => Promise.reject(typeof input === 'string' ? new Error(input) : input),
      });
      await assert.rejects(h.feature.sendMessage('触发错误', null), () => true);
      const desktopNotice = h.state.chatItems.find(item => item && item.turnErrorNotice);
      assert.ok(desktopNotice, `${language}/${token}: desktop turn error notice emitted`);
      assert.equal(desktopNotice.text, '⚠️ ' + expected);

      const rt = createWebBridgeHarness();
      await rt.api.settings.saveSettings({ language });
      rt.setHandler('web_access_chat', () => Promise.reject(new Error(rawMessage)));
      await primeWebSessionA(rt, `web-${language}-${token}`);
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

test('classic bridges do not dynamic-import runtime-error-messages.mjs', () => {
  const tauriChat = read('src', 'platform', 'tauri', 'bridge', 'chat.js');
  const webBridge = read('src', 'platform', 'web', 'bridge.js');
  assert.equal(tauriChat.includes('runtime-error-messages'), false);
  assert.equal(webBridge.includes('runtime-error-messages'), false);
  assert.equal(/\bimport\s*\(/.test(tauriChat), false);
  assert.equal(/\bimport\s*\(/.test(webBridge), false);
});
