/**
 * Steer-failure verdict classification (follow-up to the #847 review).
 *
 * Two different timeouts can reject one `steer_chat` invoke, and they carry
 * OPPOSITE delivery guarantees:
 *
 * - the frontend's own 25s transport timer (`STEER_INVOKE_TIMEOUT_MS`): the
 *   invoke never settled, so delivery is UNPROVEN — the degraded chip must
 *   not auto-resend (round-26 asto m3);
 * - the backend's 20s bound (`chat.rs` `STEER_CHAT_TIMEOUT`): the timeout
 *   cancels the future at the foundation's `reserve_owned()` await, before
 *   any permit or registration exists, so nothing was enqueued — PROVEN
 *   non-delivery, and the chip may degrade and auto-resend.
 *
 * The frontend used to classify by `err.message === "steer_chat timed out"`,
 * which a Tauri command `Err(String)` can never satisfy (it arrives as the raw
 * string, and the backend's text carries its own machine prefix), so the
 * specific diagnosis the backend bound exists to deliver was invisible: the
 * user was told "session unavailable or engine not running" for a timeout.
 *
 * Loaded with the REAL bridge-shared-helpers.js and the REAL tauri chat.js
 * feature factory in a vm context, stubbing only lane-level deps.
 */
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';
import { splitSessionMentionBlock, buildSessionMentionBlock } from '../src/features/chat/session-mention.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.join(here, '..');
const readNormalized = (...segments) => fs.readFileSync(path.join(appRoot, ...segments), 'utf8').replace(/\r\n/g, '\n');

const BT = {
  steerFailed: 'steerFailed',
  steerFailedQueued: 'steerFailedQueued',
  steerFailedTimedOut: 'steerFailedTimedOut',
  steerFailedQueuedTimedOut: 'steerFailedQueuedTimedOut',
  steerFailedQueuedUnconfirmed: 'steerFailedQueuedUnconfirmed',
};

function loadChatFeature(root) {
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
  return root.__PINVOU_TAURI_BRIDGE_FEATURES__.chat;
}

// The send path needs the lane deps bridge.js injects in production; without
// them flushQueued throws right after it has taken the queue head, which would
// hide the very gate decision these tests read.
function makeHarness() {
  const state = {
    activeSessionId: 'A',
    composerDraft: '',
    draftEpoch: 0,
    queued: [],
    busy: false,
    messages: [],
    chatItems: [],
    settings: { language: 'en' },
  };
  const sessionStates = {};
  const root = { __PINVOU_SESSION_MENTION__: { splitSessionMentionBlock } };
  const factory = loadChatFeature(root);
  const invocations = [];
  const api = factory({
    state,
    sessionStates,
    invoke: (cmd) => { invocations.push(String(cmd)); return Promise.resolve({}); },
    ensureSession: async () => 'A',
    notify() {},
    bt(key) { return BT[key] === undefined ? key : BT[key]; },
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
  const notices = () => state.chatItems.filter((i) => i && i.type === 'system').map((i) => i.text);
  const chats = () => invocations.filter((cmd) => cmd === 'chat').length;
  return { state, sessionStates, notices, chats, api };
}

const REFS = [{ sessionId: 'abc123', title: '设计稿' }];
const REFS_ONLY_BLOCK = buildSessionMentionBlock(REFS);
const BLOCK_AND_BODY = REFS_ONLY_BLOCK + '把配色用到 PPT 里';
const BACKEND_TIMEOUT =
  'steer_chat_not_enqueued: timed out after 20s waiting for engine channel capacity; nothing was enqueued';

function steerItem(text) {
  return { id: 'q1', text, payloadText: null, displayText: text, steered: true, steerId: 'st-1', attachments: [] };
}

// A refs-only chip with an empty composer restores nothing, so the chip
// degrades to a plain queued entry — the auto-resend candidate whose fate
// separates the two timeout verdicts.
function degradeRefsOnlyChip(harness) {
  const item = steerItem(REFS_ONLY_BLOCK);
  harness.state.queued = [item];
  harness.state.composerDraft = '';
  harness.state.busy = false;
  return item;
}

test('the backend nothing-enqueued timeout keeps the timed-out cause and the safe auto-resend', async () => {
  const harness = makeHarness();
  const item = degradeRefsOnlyChip(harness);
  harness.api.onSteerFailure(item, 'A', { snapshot: null }, REFS_ONLY_BLOCK, BACKEND_TIMEOUT);
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  assert.ok(
    harness.notices().includes('⚠️ steerFailedQueuedTimedOut'),
    `a timeout must not be misattributed to an unavailable engine: ${JSON.stringify(harness.notices())}`,
  );
  assert.equal(harness.chats(), 1, 'proven non-delivery: the degraded chip auto-resends');
});

test('the transport timeout stays unproven: no auto-resend, unconfirmed copy', async () => {
  const harness = makeHarness();
  const item = degradeRefsOnlyChip(harness);
  harness.api.onSteerFailure(item, 'A', { snapshot: null }, REFS_ONLY_BLOCK, new Error('steer_chat timed out'));
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  assert.ok(harness.notices().includes('⚠️ steerFailedQueuedUnconfirmed'), `got: ${JSON.stringify(harness.notices())}`);
  assert.equal(harness.chats(), 0, 'delivery unproven: the degraded chip must not auto-send');
  assert.equal(item.unconfirmed, true, 'the held chip carries its unconfirmed marker');
  assert.equal(harness.state.queued.length, 1);
  // A later turn end (chat:done) re-runs flushQueued: the held chip must stay
  // queued instead of auto-sending a potentially duplicate message.
  harness.api.flushQueued('A');
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  assert.equal(harness.chats(), 0, 'the unconfirmed chip must not be flushed by later triggers');
  assert.equal(harness.state.queued.length, 1);
});

test('a plain backend rejection keeps the generic cause and the auto-resend', async () => {
  const harness = makeHarness();
  const item = degradeRefsOnlyChip(harness);
  harness.api.onSteerFailure(item, 'A', { snapshot: null }, REFS_ONLY_BLOCK, 'steer_chat: engine not running');
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  assert.ok(harness.notices().includes('⚠️ steerFailedQueued'), `got: ${JSON.stringify(harness.notices())}`);
  assert.equal(harness.chats(), 1, 'a deterministic rejection may auto-resend');
});

test('the restored variant routes the timed-out cause for the backend verdict too', () => {
  const harness = makeHarness();
  const item = steerItem(BLOCK_AND_BODY);
  harness.state.queued = [item];
  harness.state.composerDraft = '';
  harness.state.busy = true; // no compensating flush; this test reads the notice only
  harness.api.onSteerFailure(item, 'A', { snapshot: null }, BLOCK_AND_BODY, BACKEND_TIMEOUT);
  assert.ok(harness.notices().includes('⚠️ steerFailedTimedOut'), `got: ${JSON.stringify(harness.notices())}`);
});

// The settlement handle feeds the ⚡/× paths, which branch on `timedOut`:
// only the transport verdict may take the unproven branch there.
test('the settlement verdict marks only the transport timeout as unproven', () => {
  const source = readNormalized('src', 'platform', 'tauri', 'bridge', 'chat.js');
  assert.match(
    source,
    /timedOut: classifySteerFailure\(err\) === "transport_timeout",/,
    'the settlement handle must classify through the shared helper, transport-only',
  );
  // Round-3 review: the flag above is only half of the settlement wiring.
  // The catch must also hand the RAW rejection value to onSteerFailure —
  // re-wrapping it (e.g. new Error(String(err))) would demote the raw-string
  // backend verdict to the generic rejected verdict in production while
  // every direct-call test stays green.
  assert.match(
    source,
    /function \(err\) \{\s*onSteerFailure\(queuedItem, sid, steerPreparation, steerInputText, err\);/,
    'the settlement catch must pass the raw err through to onSteerFailure (arg order and identity pinned)',
  );
  // The transport timer must keep rejecting with the exact literal the
  // classifier matches (added_time_bounds_source.test.mjs pins the same shape).
  assert.match(
    source,
    /const STEER_TRANSPORT_TIMEOUT = "steer_chat timed out";/,
    'the classifier constant must stay the transport timer\'s reject message',
  );
  assert.match(
    source,
    /reject\(new Error\("steer_chat timed out"\)\)/,
    'the transport timer must keep rejecting with that literal',
  );
});

// The classifier anchors the backend verdict with indexOf === 0 (startsWith),
// not includes: a message that merely CONTAINS the token (e.g. a proxy wrapping
// the backend text) must keep the generic `rejected` verdict, not inherit the
// proven non-delivery branch.
test('a message that merely contains the token is not the backend verdict', async () => {
  const harness = makeHarness();
  const item = degradeRefsOnlyChip(harness);
  harness.api.onSteerFailure(
    item,
    'A',
    { snapshot: null },
    REFS_ONLY_BLOCK,
    'wrapped context: steer_chat_not_enqueued: timed out after 20s (from a proxy)',
  );
  await new Promise((resolve) => { setTimeout(resolve, 0); });
  assert.ok(harness.notices().includes('⚠️ steerFailedQueued'), `got: ${JSON.stringify(harness.notices())}`);
  assert.equal(harness.chats(), 1, 'an unclassified rejection keeps the deterministic-resend path');
});

// STEER_TRANSPORT_TIMEOUT and the timer's reject literal are two copies of one
// string; nothing structural ties them. Drift would silently demote transport
// timeouts to the generic verdict (unproven-delivery suppression lost). This
// ties the constant to the literal AT THE STEER INVOKE SITE (anchored, not
// first-match — chat.js has five reject sites).
test('the transport constant is tied to the steer timer reject literal', () => {
  const source = readNormalized('src', 'platform', 'tauri', 'bridge', 'chat.js');
  const constMatch = source.match(/const STEER_TRANSPORT_TIMEOUT = "([^"]+)";/);
  assert.ok(constMatch, 'the classifier constant must exist');
  const anchor = source.indexOf('invoke("steer_chat"');
  assert.notEqual(anchor, -1, 'the steer invoke site must exist');
  const rejectMatch = source
    .slice(anchor, anchor + 600)
    .match(/reject\(new Error\("([^"]+)"\)\)/);
  assert.ok(rejectMatch, 'the steer transport timer must reject with an Error literal');
  assert.equal(
    constMatch[1],
    rejectMatch[1],
    'the classifier constant must stay the steer timer reject message — drift silently demotes transport timeouts to the generic verdict',
  );
});

// The backend token is the other half of the contract: a renamed prefix would
// silently restore the old misattribution.
test('the backend rejection keeps the machine token the frontend classifies on', () => {
  // rustfmt may reflow these constructions; match on the whitespace-squeezed
  // text (the added_time_bounds_source precedent) so a re-layout cannot
  // silence the contract pins with a false red.
  const chatRs = readNormalized('src-tauri', 'src', 'app', 'commands', 'chat.rs').replace(/\s+/g, ' ');
  assert.match(
    chatRs,
    /const STEER_NOT_ENQUEUED: &str = "steer_chat_not_enqueued:";/,
    'the backend token must stay in sync with the frontend classifier',
  );
  assert.match(
    chatRs,
    /format!\("\{STEER_NOT_ENQUEUED\} timed out after \{secs\}s waiting for engine channel capacity; nothing was enqueued"\)/,
    'the timeout rejection must carry the token',
  );
  const bridge = readNormalized('src', 'platform', 'tauri', 'bridge', 'chat.js');
  assert.match(
    bridge,
    /const STEER_NOT_ENQUEUED_PREFIX = "steer_chat_not_enqueued:";/,
    'the frontend classifier must consume the same token',
  );
  // Collision pin (review round-2): the transport verdict wins on an exact
  // literal match and the backend verdict on the token prefix. If the
  // transport literal ever grew the token prefix, a proven non-delivery
  // could classify as transport_timeout and suppress the safe auto-resend.
  // With the prefix kept off the transport literal, no backend rewording
  // that keeps the token can collide with it.
  const transport = bridge.match(/const STEER_TRANSPORT_TIMEOUT = "([^"]+)";/);
  assert.ok(transport, 'the transport timeout constant must exist');
  assert.ok(
    !transport[1].startsWith('steer_chat_not_enqueued:'),
    'the transport literal must never collide with the backend token prefix',
  );
});
