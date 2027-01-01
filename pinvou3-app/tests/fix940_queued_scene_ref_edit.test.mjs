// PR #940 round-31 review P2 (finding 4): repeated edits of a queued scene
// send that carries a session reference submit stale content. Start with a
// reference and no body (refs-only queue: the stored composer text is TRIMMED,
// so the block's trailing separator lives only in the payload), add typed
// text, then edit it again:
// - the bridges gate the envelope refresh on the WHOLE old text being empty
//   (tauri/bridge/chat.js mutateQueued, web/bridge.js editQueued) — the
//   refs-only block makes it nonempty, so after the first edit the payload is
//   rebuilt but both envelopes keep the queue-time whole-payload automatic
//   shape;
// - the second edit's rebuild then falls back to the stale envelope:
//   original payload + edited text — the original prompt and a duplicate
//   reference ride along and the first typed body disappears;
// - the body classifier must read the block-stripped BODY (the block is
//   machine contract, not body text), the rebuilt block must come from the
//   payload (which retains the separator the trimmed stored text lost), and
//   both envelopes must refresh.
// Loaded with the REAL tauri chat bridge and the REAL shared helpers in a vm
// context (harness shape from steer_failure_verdict.test.mjs): the test
// exercises actual bridge trimming, two edits, send and replay.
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
import { SCENE_COMPOSER_MARK, SCENE_ATTACHMENT_PROMPT_COPY, markSceneComposerBody } from '../src/shared/scene-attachment-prompt-copy.js';
import {
  createPersonalWorkbenchMessageMeta,
} from '../src/features/chat/personal-workbench-scene.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.join(here, '..');
const readNormalized = (...segments) =>
  fs.readFileSync(path.join(appRoot, ...segments), 'utf8').replace(/\r\n/g, '\n');

function makeHarness() {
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
  const invocations = [];
  const calls = [];
  const api = factory({
    state,
    sessionStates,
    invoke: (cmd, args) => {
      invocations.push(String(cmd));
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
  return { state, api, invocations, calls, root };
}

const REFS = [{ sessionId: 'abc123', title: '设计稿' }];
const BLOCK = buildSessionMentionBlock(REFS); // carries the trailing blank-line separator

function refsOnlySceneItem(harness) {
  const autoMeta = createPersonalWorkbenchMessageMeta(markSceneComposerBody('', SCENE_ATTACHMENT_PROMPT_COPY.zh));
  const wrappedBody = String(autoMeta.pinvouPayloadText).trim();
  const payloadText = BLOCK + wrappedBody;
  const meta = { ...autoMeta, pinvouPayloadText: payloadText };
  // The queued composer text is stored TRIMMED (both lanes trim on send), so
  // the refs-only form loses the block's trailing separator — exactly the
  // asymmetry the finding describes. Envelopes are built through the same
  // shared factory the send path uses (the harness VM's window holds it).
  const shared = harness.root.PinvouBridgeShared.create('tauriChat', { state: harness.state });
  return shared.makeQueuedMessage('q1', BLOCK.trim(), payloadText, BLOCK.trim(), [], meta, false);
}

test('round-31 finding 4: two edits of a refs-only queued scene entry keep one reference and the latest body on send', async () => {
  const harness = makeHarness();
  const item = refsOnlySceneItem(harness);
  harness.state.queued = [item];

  const typed1 = '请把纪要整理成周报';
  const typed2 = '改成日报格式';

  // First edit: add typed text (ChatView rebuilds the block, so the outgoing
  // text carries the block WITH its separator; the bridge trims it).
  assert.equal(await harness.api.editQueued('A', item.id, BLOCK + typed1), true, 'the first edit lands');
  const p1 = item.payloadText;
  assert.equal((p1.match(/## Referenced chats/g) || []).length, 1, 'exactly one injection block after the first edit');
  assert.ok(!p1.includes('⟦pinvu:auto-attachment-prompt⟧'), 'the automatic prompt must not survive the switch');
  assert.ok(p1.includes(SCENE_COMPOSER_MARK + typed1), 'the typed body becomes the composer-marked body');
  const split1 = splitScenePayload(p1, '');
  assert.ok(split1, 'the rebuilt payload still parses as a scene payload');
  assert.equal(
    sceneDisplayBody(splitSessionMentionBlock(split1.text.trim()).text),
    typed1,
    'the first edit is visible on replay',
  );

  // Second edit: change the body. The stale whole-payload envelope from the
  // queue must not come back.
  assert.equal(await harness.api.editQueued('A', item.id, BLOCK + typed2), true, 'the second edit lands');
  const p2 = item.payloadText;
  assert.ok(p2, 'the second edit rebuilds a payload');
  assert.equal(
    (p2.match(/## Referenced chats/g) || []).length,
    1,
    'the second edit must not duplicate the reference',
  );
  assert.ok(!p2.includes('⟦pinvu:auto-attachment-prompt⟧'), 'the original automatic prompt must not ride along');
  assert.ok(!p2.includes(typed1), 'the stale first body must not ride along');
  assert.ok(p2.includes(SCENE_COMPOSER_MARK + typed2), 'the second body becomes the composer-marked body');
  const split2 = splitScenePayload(p2, '');
  assert.ok(split2, 'the second rebuild still parses as a scene payload');
  assert.equal(
    sceneDisplayBody(splitSessionMentionBlock(split2.text.trim()).text),
    typed2,
    'the second edit is visible on replay',
  );

  // Send: flushQueued submits the stored payload text as the chat message.
  harness.state.busy = false;
  harness.api.flushQueued('A');
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  const sent = harness.calls.filter((c) => c.cmd === 'chat').map((c) => c.args.message);
  assert.equal(sent.length, 1, 'the queued entry sends exactly once');
  assert.equal(sent[0], p2, 'the sent payload is the second edit\'s rebuild');
});
