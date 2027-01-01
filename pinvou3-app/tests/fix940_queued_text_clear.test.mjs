// PR #940 round-36 review P2 (finding 3): two remaining breaks in the queued
// scene send flow.
//
// (a) Clearing a queued scene entry's text while keeping its session
//     reference. Both bridges trim the edited text on save
//     (tauri/bridge/chat.js mutateQueued, web/bridge.js editQueued), and the
//     trim eats the block's trailing blank-line separator for the refs-only
//     form. The block-aware rebuild (rebuiltQueuedFromEnvelope) then splices
//     the trimmed block into the payload slot: the meta payload's scene
//     scaffold follows the block immediately, so the scaffold joins the
//     reference JSON line directly and the outgoing payload no longer parses
//     as a mention block (the parser requires a blank line after the JSON
//     line whenever any line follows) — the reference silently drops off the
//     sent message and replay.
//
// (b) On Web, saving an UNCHANGED reference-only automatic prompt goes
//     through the rebuild anyway: the empty typed body cannot rebuild the
//     automatic prompt (rebuildAutomaticPromptBody returns null without a
//     typed body), so the legacy whole-payload concat appends the stored
//     block after the payload that already carries it — the reference ships
//     twice. The desktop bridge short-circuits unchanged saves in
//     mutateQueued; the web lane must match.
//
// Loaded with the REAL tauri chat bridge and the REAL shared helpers in a vm
// context (harness shape from fix940_queued_scene_ref_edit.test.mjs); the web
// lane exercises the exact editQueued body extracted from the production
// bridge (same pattern as the round-31 trackArtifact extraction). Both
// payloads (payloadText and meta.pinvouPayloadText) are asserted on edit,
// send and replay.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

import { buildSessionMentionBlock, splitSessionMentionBlock } from '../src/features/chat/session-mention.js';
import {
  stripSceneProvenanceMark,
  splitScenePayload,
  sceneDisplayBody,
  rebuildAutomaticPromptBody,
} from '../src/features/chat/scene-payload.js';
import { SCENE_ATTACHMENT_PROMPT_COPY, markSceneComposerBody } from '../src/shared/scene-attachment-prompt-copy.js';
import { createPersonalWorkbenchMessageMeta } from '../src/features/chat/personal-workbench-scene.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.join(here, '..');
const readNormalized = (...segments) =>
  fs.readFileSync(path.join(appRoot, ...segments), 'utf8').replace(/\r\n/g, '\n');

function makeTauriHarness() {
  const state = {
    activeSessionId: 'A',
    composerDraft: '',
    draftEpoch: 0,
    queued: [],
    attachments: [],
    busy: true, // edits must not auto-drain the queue; the test sends explicitly
    messages: [],
    chatItems: [],
    settings: { language: 'en' },
  };
  const sessionStates = {};
  const root = {
    __PINVOU_SESSION_MENTION__: { splitSessionMentionBlock, buildSessionMentionBlock },
    __PINVOU_SCENE_PAYLOAD__: { stripSceneProvenanceMark, sceneDisplayBody, rebuildAutomaticPromptBody },
  };
  const context = vm.createContext({
    window: root,
    globalThis: root,
    setTimeout,
    clearTimeout,
    console,
  });
  vm.runInContext(readNormalized('src', 'shared', 'bridge-shared-helpers.js'), context, {
    filename: 'src/shared/bridge-shared-helpers.js',
  });
  vm.runInContext(readNormalized('src', 'platform', 'tauri', 'bridge', 'chat.js'), context, {
    filename: 'src/platform/tauri/bridge/chat.js',
  });
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__.chat;
  const calls = [];
  const api = factory({
    state,
    sessionStates,
    invoke: (cmd, args) => {
      calls.push({ cmd: String(cmd), args });
      return Promise.resolve({});
    },
    ensureSession: async () => 'A',
    notify() {},
    bt(key) { return key; },
    runSyncOnSession(sid, fn) { fn(); },
    TAURI: true,
    turnUsageDirty: {},
    safeConsoleInfo() {},
    getBuffer() { return null; },
    timeStr() { return ''; },
    startThinking() {},
    stopThinking() {},
    ensureSessionBufferLoaded: async () => {},
    touchSessionBuffer() {},
    reconcileRemoteTurn: async () => true,
    markRemoteTurn() {},
    userMessageDisplayText: (text) => text,
    autoCreateScheduledTaskDraft() {},
  });
  return { state, api, calls, root };
}

const REFS = [{ sessionId: 'abc123', title: '设计稿' }];
const BLOCK = buildSessionMentionBlock(REFS); // carries the trailing blank-line separator
const TYPED = '请把会议纪要整理成周报文档';

// Production shape (ChatView send path): the composer text is block + typed
// body; the scene meta wraps the STRIPPED body and the block is re-prepended
// onto pinvouPayloadText (ChatView.jsx keeps the read_session contract at the
// payload head). sendMessageToSession queues content as both text and
// payloadText with the meta riding along.
function refsAndTextSceneItem(harness) {
  const scenePrompt = markSceneComposerBody(TYPED, SCENE_ATTACHMENT_PROMPT_COPY.zh);
  const baseMeta = createPersonalWorkbenchMessageMeta(scenePrompt);
  const meta = { ...baseMeta, pinvouPayloadText: BLOCK + baseMeta.pinvouPayloadText };
  const content = (BLOCK + TYPED).trim();
  const shared = harness.root.PinvouBridgeShared.create('tauriChat', { state: harness.state });
  return shared.makeQueuedMessage('q1', content, content, content, [], meta, false);
}

function assertExactlyOneReference(payload, label) {
  assert.equal(
    (payload.match(/## Referenced chats/g) || []).length,
    1,
    `${label}: exactly one injection block`,
  );
}

test('round-36 finding 3a: clearing a queued scene text keeps the reference parseable on both payloads', async () => {
  const harness = makeTauriHarness();
  const item = refsAndTextSceneItem(harness);
  harness.state.queued = [item];

  // Precondition: the queue-time payloads parse with exactly one reference.
  const split0 = splitScenePayload(item.meta.pinvouPayloadText, '');
  assert.ok(split0, 'precondition: the meta payload parses as a scene payload');
  const block0 = splitSessionMentionBlock(split0.text.trim());
  assert.ok(block0.matched && block0.refs.length === 1, 'precondition: the queue-time reference parses');

  // Edit: delete ONLY the typed text. The composer still holds the block with
  // its trailing separator; the bridge trims it away on save (the finding's
  // root cause).
  assert.equal(await harness.api.editQueued('A', item.id, BLOCK), true, 'the edit lands');

  // payloadText (the wire message on flush) must still parse as a mention
  // block with the reference intact.
  assertExactlyOneReference(item.payloadText, 'payloadText');
  const payloadBlock = splitSessionMentionBlock(item.payloadText.trim());
  assert.ok(payloadBlock.matched, 'payloadText must still parse after the cleared-text edit');
  assert.equal(payloadBlock.refs.length, 1, 'payloadText keeps the reference');

  // meta payload (the model-facing scene payload): the scene scaffold follows
  // the block slot, so the trimmed block must not glue the scaffold onto the
  // JSON line.
  assertExactlyOneReference(item.meta.pinvouPayloadText, 'meta payload');
  const splitMeta = splitScenePayload(item.meta.pinvouPayloadText, '');
  assert.ok(splitMeta, 'the rebuilt meta payload still parses as a scene payload');
  const blockMeta = splitSessionMentionBlock(splitMeta.text.trim());
  assert.ok(
    blockMeta.matched,
    'the meta payload must still parse as a mention block after the cleared-text edit',
  );
  assert.equal(blockMeta.refs.length, 1, 'the meta payload keeps the reference');
  // Replay: the cleared body displays as empty (refs-only entry), and the
  // composer mark survives so the scene provenance is intact.
  assert.equal(
    sceneDisplayBody(blockMeta.text),
    '',
    'the cleared body stays empty on replay',
  );

  // Send: flushQueued submits the stored payloadText.
  harness.state.busy = false;
  harness.api.flushQueued('A');
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  const sent = harness.calls.filter((c) => c.cmd === 'chat').map((c) => c.args.message);
  assert.equal(sent.length, 1, 'the queued entry sends exactly once');
  assert.equal(splitSessionMentionBlock(sent[0].trim()).refs.length, 1, 'the sent message carries the reference');
});

test('round-36 finding 3 control: an unchanged scene edit on desktop stays a no-op', async () => {
  const harness = makeTauriHarness();
  const item = refsAndTextSceneItem(harness);
  harness.state.queued = [item];
  const beforePayload = item.payloadText;
  const beforeMeta = item.meta.pinvouPayloadText;

  assert.equal(await harness.api.editQueued('A', item.id, BLOCK + TYPED), true, 'the unchanged save resolves');
  assert.equal(item.payloadText, beforePayload, 'the payload must not be rebuilt');
  assert.equal(item.meta.pinvouPayloadText, beforeMeta, 'the meta payload must not be rebuilt');
});

// ── (b) Web lane: unchanged refs-only automatic prompt save ─────────────────

function extractWebEditQueued() {
  const source = readNormalized('src', 'platform', 'web', 'bridge.js');
  const marker = 'function editQueued(sid, queuedId, nextText) {';
  const start = source.indexOf(marker);
  assert.notEqual(start, -1, 'web bridge must define editQueued');
  const open = source.indexOf('{', start);
  let depth = 0;
  for (let i = open; i < source.length; i += 1) {
    if (source[i] === '{') depth += 1;
    else if (source[i] === '}') {
      depth -= 1;
      if (depth === 0) return source.slice(start, i + 1);
    }
  }
  assert.fail('unbalanced braces extracting editQueued');
}

function loadWebEditQueued(queue) {
  const state = { activeSessionId: 'A' };
  const root = {
    __PINVOU_SESSION_MENTION__: { splitSessionMentionBlock, buildSessionMentionBlock },
    __PINVOU_SCENE_PAYLOAD__: { stripSceneProvenanceMark, sceneDisplayBody, rebuildAutomaticPromptBody },
  };
  const ctx = { window: root, console };
  vm.createContext(ctx);
  vm.runInContext(readNormalized('src', 'shared', 'bridge-shared-helpers.js'), ctx, {
    filename: 'src/shared/bridge-shared-helpers.js',
  });
  const shared = ctx.window.PinvouBridgeShared.create('web', { state, notify: () => {} });
  const calls = { rebuilt: 0, flush: 0 };
  const editQueued = new Function(
    'queueForSession',
    'queuedBodyIsEmpty',
    'rebuiltQueuedPayload',
    'rebuiltQueuedMetaPayload',
    'formatAttachmentDisplayText',
    'queuedPayloadEnvelope',
    'notify',
    'isBusyFor',
    'flushQueued',
    `${extractWebEditQueued()}\nreturn editQueued;`,
  )(
    () => queue,
    (t) => shared.queuedBodyIsEmpty(t),
    (item, t) => { calls.rebuilt += 1; return shared.rebuiltQueuedPayload(item, t); },
    (item, t) => shared.rebuiltQueuedMetaPayload(item, t),
    (t) => t,
    (u, p, m) => shared.queuedPayloadEnvelope(u, p, m),
    () => {},
    () => true, // busy: the mutation itself must never trigger a drain
    () => { calls.flush += 1; },
  );
  return { editQueued, calls, shared };
}

test('round-36 finding 3b: web editQueued treats an unchanged refs-only automatic prompt save as a no-op', () => {
  // Production shape (fix940_queued_scene_ref_edit refsOnlySceneItem): the
  // queued composer text is TRIMMED, so the block loses its separator; the
  // payload is the whole marked automatic prompt with the block at its head.
  const baseMeta = createPersonalWorkbenchMessageMeta(markSceneComposerBody('', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const wrappedBody = String(baseMeta.pinvouPayloadText).trim();
  const payloadText = BLOCK + wrappedBody;
  const meta = { ...baseMeta, pinvouPayloadText: payloadText };
  const queue = [];
  const { editQueued, calls, shared } = loadWebEditQueued(queue);
  const item = shared.makeQueuedMessage('q1', BLOCK.trim(), payloadText, BLOCK.trim(), [], meta, false);
  queue.push(item);

  // Saving the SAME text back must not rebuild: the empty typed body cannot
  // rebuild the automatic prompt, so the legacy concat would append the
  // stored block after the payload that already carries it.
  assert.equal(editQueued('A', item.id, BLOCK.trim()), true, 'the unchanged save resolves');
  assert.equal(item.payloadText, payloadText, 'the payload must stay byte-identical on an unchanged save');
  assert.equal(item.meta.pinvouPayloadText, payloadText, 'the meta payload must stay byte-identical');
  assertExactlyOneReference(item.payloadText, 'unchanged save');
  assert.equal(calls.rebuilt, 0, 'the rebuild must not run for an unchanged save');
});

test('round-36 finding 3b control: web editQueued still rebuilds a genuinely changed edit', () => {
  const baseMeta = createPersonalWorkbenchMessageMeta(markSceneComposerBody('', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const wrappedBody = String(baseMeta.pinvouPayloadText).trim();
  const payloadText = BLOCK + wrappedBody;
  const meta = { ...baseMeta, pinvouPayloadText: payloadText };
  const queue = [];
  const { editQueued, calls, shared } = loadWebEditQueued(queue);
  const item = shared.makeQueuedMessage('q1', BLOCK.trim(), payloadText, BLOCK.trim(), [], meta, false);
  queue.push(item);

  // A real edit (typed body added) must still go through the rebuild.
  assert.equal(editQueued('A', item.id, BLOCK + '请附件归档'), true, 'the changed edit lands');
  assert.equal(calls.rebuilt, 1, 'the rebuild runs for a genuine edit');
  assert.ok(item.payloadText.includes('请附件归档'), 'the typed body reaches the rebuilt payload');
  assert.ok(
    !item.payloadText.includes(SCENE_ATTACHMENT_PROMPT_COPY.zh),
    'the automatic prompt copy must not ride along a typed edit',
  );
});

// ── (c) Swapping the reference of a refs-only automatic prompt ──────────────
// The same "empty typed body cannot rebuild the prompt" fallthrough also
// fires when the edit genuinely changes the reference while the body stays
// empty: the desktop no-op short-circuit does not fire (the text changed) and
// the legacy whole-payload concat appended the edited block after the payload
// that already carried the original one — two reference blocks, the stale
// reference riding along.

test('round-36 finding 3c: swapping the reference of a refs-only automatic prompt keeps one reference', async () => {
  const harness = makeTauriHarness();
  const BLOCK2 = buildSessionMentionBlock([{ sessionId: 'def456', title: '另一会话' }]);
  const baseMeta = createPersonalWorkbenchMessageMeta(markSceneComposerBody('', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const wrappedBody = String(baseMeta.pinvouPayloadText).trim();
  const meta = { ...baseMeta, pinvouPayloadText: BLOCK + wrappedBody };
  const shared = harness.root.PinvouBridgeShared.create('tauriChat', { state: harness.state });
  const item = shared.makeQueuedMessage('q1', BLOCK.trim(), BLOCK + wrappedBody, BLOCK.trim(), [], meta, false);
  harness.state.queued = [item];

  assert.equal(await harness.api.editQueued('A', item.id, BLOCK2), true, 'the reference swap lands');

  for (const [label, payload] of [['payloadText', item.payloadText], ['meta payload', item.meta.pinvouPayloadText]]) {
    assertExactlyOneReference(payload, label);
    assert.ok(payload.includes('def456'), `${label}: the new reference reaches the payload`);
    assert.ok(!payload.includes('abc123'), `${label}: the stale reference must not ride along`);
    assert.ok(
      payload.includes(SCENE_ATTACHMENT_PROMPT_COPY.zh),
      `${label}: the entry stays an automatic attachment prompt`,
    );
    const split = splitScenePayload(payload, '');
    assert.ok(split, `${label}: still parses as a scene payload`);
    const parsed = splitSessionMentionBlock(split.text.trim());
    assert.ok(parsed.matched && parsed.refs.length === 1 && parsed.refs[0].sessionId === 'def456',
      `${label}: exactly the swapped reference parses`);
    assert.equal(sceneDisplayBody(parsed.text), '', `${label}: the body stays empty on replay`);
  }

  // Send: the swapped reference ships.
  harness.state.busy = false;
  harness.api.flushQueued('A');
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  const sent = harness.calls.filter((c) => c.cmd === 'chat').map((c) => c.args.message);
  assert.equal(sent.length, 1, 'the queued entry sends exactly once');
  assert.equal((sent[0].match(/## Referenced chats/g) || []).length, 1, 'the sent payload keeps one reference');
});
