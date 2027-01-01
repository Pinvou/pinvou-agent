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

function loadChatFeature(root, clock) {
  const context = vm.createContext({
    window: root,
    globalThis: root,
    setTimeout: clock ? clock.setTimeout : setTimeout,
    clearTimeout: clock ? clock.clearTimeout : clearTimeout,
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

function createFakeClock() {
  let now = 0;
  let seq = 0;
  const timers = new Map();
  return {
    setTimeout(fn, ms) {
      const id = ++seq;
      timers.set(id, { fn, at: now + (ms || 0) });
      return id;
    },
    clearTimeout(id) { timers.delete(id); },
    advance(ms) {
      now += ms;
      while (true) {
        let due = null;
        for (const [id, timer] of timers) {
          if (timer.at <= now && (!due || timer.at < due.timer.at || (timer.at === due.timer.at && id < due.id))) {
            due = { id, timer };
          }
        }
        if (!due) break;
        timers.delete(due.id);
        due.timer.fn();
      }
    },
  };
}

// The send path needs the lane deps bridge.js injects in production; without
// them flushQueued throws right after it has taken the queue head, which would
// hide the very gate decision these tests read.
function makeHarness(options = {}) {
  const state = {
    activeSessionId: 'A',
    composerDraft: '',
    draftEpoch: 0,
    queued: [],
    attachments: [],
    busy: false,
    messages: [],
    chatItems: [],
    settings: { language: 'en' },
  };
  const sessionStates = {};
  const root = { __PINVOU_SESSION_MENTION__: { splitSessionMentionBlock } };
  const factory = loadChatFeature(root, options.clock);
  const invocations = [];
  const calls = [];
  const api = factory({
    state,
    sessionStates,
    invoke: (cmd, args) => {
      invocations.push(String(cmd));
      calls.push({ cmd: String(cmd), args });
      return options.invoke ? options.invoke(cmd, args) : Promise.resolve({});
    },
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
  return { state, sessionStates, notices, chats, invocations, calls, api };
}

const REFS = [{ sessionId: 'abc123', title: '设计稿' }];
const REFS_ONLY_BLOCK = buildSessionMentionBlock(REFS);
const BLOCK_AND_BODY = REFS_ONLY_BLOCK + '把配色用到 PPT 里';
const BACKEND_TIMEOUT =
  'steer_chat_not_enqueued: timed out after 20s waiting for steer admission; nothing was enqueued';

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
    /format!\("\{STEER_NOT_ENQUEUED\} timed out after \{secs\}s waiting for steer admission; nothing was enqueued"\)/,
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

const tick = () => new Promise((resolve) => { setTimeout(resolve, 0); });

function heldBodyChip(text, id = 'q-held') {
  return {
    id,
    text,
    payloadText: null,
    displayText: text,
    attachments: [],
    meta: null,
    restrictTools: false,
    payloadEnvelope: { before: '', after: '', blockAware: false },
    metaPayloadEnvelope: null,
    steered: false,
    steerId: null,
    cancelled: false,
    unconfirmed: true,
  };
}

function plainChip(text, id = 'q-plain') {
  return {
    id,
    text,
    payloadText: null,
    displayText: text,
    attachments: [],
    meta: null,
    restrictTools: false,
    payloadEnvelope: { before: '', after: '', blockAware: false },
    metaPayloadEnvelope: null,
    steered: false,
    steerId: null,
    cancelled: false,
  };
}

test('the occupied-composer branch also marks a transport timeout chip unconfirmed', async () => {
  const harness = makeHarness();
  const item = steerItem(BLOCK_AND_BODY);
  harness.state.queued = [item];
  harness.state.composerDraft = '用户正在输入';
  harness.state.busy = false;
  harness.api.onSteerFailure(item, 'A', { snapshot: null }, BLOCK_AND_BODY, new Error('steer_chat timed out'));
  await tick();
  assert.equal(item.steered, false);
  assert.equal(item.steerId, null);
  assert.equal(item.unconfirmed, true, 'the occupied-composer degrade must hold the chip');
  assert.equal(harness.state.composerDraft, '用户正在输入', 'an occupied composer is never clobbered');
  assert.ok(harness.notices().includes('⚠️ steerFailedQueuedUnconfirmed'), `got: ${JSON.stringify(harness.notices())}`);
  harness.api.flushQueued('A');
  await tick();
  assert.equal(harness.chats(), 0, 'the held chip must not auto-send');
});

test('editing a held chip clears the hold and sends the edited text', async () => {
  const harness = makeHarness();
  const item = heldBodyChip('hello');
  harness.state.queued = [item];
  const ok = await harness.api.editQueued('A', item.id, 'hello edited');
  await tick();
  assert.equal(ok, true);
  assert.equal(item.unconfirmed, undefined, 'successful edit clears the hold');
  assert.equal(item.text, 'hello edited');
  assert.equal(harness.chats(), 1, 'the edited held chip is released to flushQueued');
  const chatCall = harness.calls.find((call) => call.cmd === 'chat');
  assert.equal(chatCall.args.message, 'hello edited');
});

test('a no-op edit also clears the hold consistently', async () => {
  const harness = makeHarness();
  const item = heldBodyChip('hello');
  harness.state.queued = [item];
  const ok = await harness.api.editQueued('A', item.id, 'hello');
  await tick();
  assert.equal(ok, true);
  assert.equal(item.unconfirmed, undefined, 'a no-op save still resolves the hold');
  assert.equal(harness.chats(), 1);
});

test('a rejected edit keeps the hold and never auto-sends the unconfirmed chip', async () => {
  const harness = makeHarness();
  const item = heldBodyChip('hello');
  harness.state.queued = [item];
  const ok = await harness.api.editQueued('A', item.id, '   ');
  await tick();
  assert.equal(ok, false);
  assert.equal(harness.state.queued[0], item, 'the rejected edit restores the original chip');
  assert.equal(item.text, 'hello');
  assert.equal(item.unconfirmed, true, 'validation failure must not clear the hold');
  assert.equal(harness.chats(), 0, 'a rejected edit must not release the held chip to flushQueued');
});

test('prioritizing a held chip clears the hold', async () => {
  const harness = makeHarness();
  const held = heldBodyChip('held');
  const other = plainChip('other', 'q-other');
  harness.state.queued = [other, held];
  harness.state.busy = true; // inspect queue state without flushing
  const ok = await harness.api.prioritizeQueued('A', held.id);
  assert.equal(ok, true);
  assert.equal(harness.state.queued[0], held);
  assert.equal(held.unconfirmed, undefined, 'explicit prioritize resolves the hold');
  assert.equal(harness.chats(), 0);
});

test('removing a held chip flushes the followers when idle', async () => {
  const harness = makeHarness();
  const held = heldBodyChip('held');
  const follower = plainChip('follower', 'q-follower');
  harness.state.queued = [held, follower];
  harness.state.busy = false;
  harness.api.removeQueued(held.id);
  await tick();
  assert.equal(harness.chats(), 1, 'removing the held head drains the follower');
  assert.equal(harness.state.queued.length, 0);
  const chatCall = harness.calls.find((call) => call.cmd === 'chat');
  assert.equal(chatCall.args.message, 'follower');
});

test('a held head does not starve queued followers', async () => {
  const harness = makeHarness();
  const held = heldBodyChip('held');
  const follower = plainChip('follower', 'q-follower');
  harness.state.queued = [held, follower];
  harness.state.busy = false;
  harness.api.flushQueued('A');
  await tick();
  assert.equal(harness.chats(), 1, 'the follower drains past the held chip');
  assert.equal(harness.state.queued.length, 1);
  assert.equal(harness.state.queued[0], held, 'the held chip keeps its queue place');
  assert.equal(held.unconfirmed, true);
  const chatCall = harness.calls.find((call) => call.cmd === 'chat');
  assert.equal(chatCall.args.message, 'follower');
});

test('a fresh user send while idle is not blocked behind a held chip', async () => {
  const harness = makeHarness();
  const held = heldBodyChip('held');
  harness.state.queued = [held];
  harness.state.busy = false;
  harness.state.composerDraft = 'fresh';
  const accepted = await harness.api.sendMessage('fresh');
  await tick();
  assert.equal(accepted, true);
  assert.equal(harness.chats(), 1, 'the fresh send drains while the held chip stays queued');
  assert.equal(harness.state.queued.length, 1);
  assert.equal(harness.state.queued[0], held);
  const chatCall = harness.calls.find((call) => call.cmd === 'chat');
  assert.equal(chatCall.args.message, 'fresh');
});

test('a late commit for a held chip links and removes it without a duplicate bubble', async () => {
  const clock = createFakeClock();
  let resolveSteer;
  const harness = makeHarness({
    clock,
    invoke: (cmd) => {
      if (cmd === 'steer_chat') return new Promise((resolve) => { resolveSteer = resolve; });
      return Promise.resolve({});
    },
  });
  harness.state.busy = true;
  const accepted = await harness.api.sendMessage(REFS_ONLY_BLOCK);
  assert.equal(accepted, true);
  const call = harness.calls.find(({ cmd }) => cmd === 'steer_chat');
  assert.ok(call);
  assert.deepEqual(new Set(Object.keys(call.args)), new Set(['content', 'sessionId']));
  assert.equal(call.args.sessionId, 'A');
  assert.equal(call.args.content, REFS_ONLY_BLOCK.trim());
  assert.equal(harness.state.queued.length, 1);
  const chip = harness.state.queued[0];
  assert.equal(chip.steered, true);
  clock.advance(25000);
  await tick();
  assert.equal(chip.steered, false);
  assert.equal(chip.unconfirmed, true);
  assert.equal(harness.chats(), 0);
  resolveSteer('late-steer-1');
  await tick();
  assert.equal(chip.steered, true, 'the late steer id links back to the held chip');
  assert.equal(chip.steerId, 'late-steer-1');
  assert.equal(chip.unconfirmed, undefined);
  assert.ok(harness.invocations.includes('withdraw_steer'));
  harness.api.settleSteerCommitted('A', 'late-steer-1');
  await tick();
  assert.equal(harness.state.queued.length, 0, 'the late commit removes the held chip');
  const users = harness.state.chatItems.filter((item) => item && item.type === 'user');
  assert.equal(users.length, 1, 'exactly one bubble renders for the late commit');
  assert.equal(users[0].text, REFS_ONLY_BLOCK.trim());
  assert.equal(harness.chats(), 0);
});

test('a late drop releases the hold and degrades the held chip', async () => {
  const clock = createFakeClock();
  let resolveSteer;
  const harness = makeHarness({
    clock,
    invoke: (cmd) => {
      if (cmd === 'steer_chat') return new Promise((resolve) => { resolveSteer = resolve; });
      return Promise.resolve({});
    },
  });
  harness.state.busy = true;
  const accepted = await harness.api.sendMessage(REFS_ONLY_BLOCK);
  assert.equal(accepted, true);
  const chip = harness.state.queued[0];
  clock.advance(25000);
  await tick();
  assert.equal(chip.unconfirmed, true);
  resolveSteer('late-steer-2');
  await tick();
  assert.equal(chip.steerId, 'late-steer-2');
  assert.equal(chip.steered, true);
  harness.api.settleSteerDropped('A', 'late-steer-2');
  await tick();
  assert.equal(chip.steered, false, 'late drop degrades the chip to a local queue entry');
  assert.equal(chip.steerId, null);
  assert.equal(chip.unconfirmed, undefined, 'late drop releases the hold');
  assert.ok(harness.notices().includes('⚠️ steerDroppedQueued'), `got: ${JSON.stringify(harness.notices())}`);
  harness.state.busy = false;
  harness.api.flushQueued('A');
  await tick();
  assert.equal(harness.chats(), 1, 'the released chip is sent once non-delivery is proven');
  assert.equal(harness.state.queued.length, 0);
});

test('held chips expose a visible unconfirmed marker in all three locales', () => {
  for (const locale of ['en', 'zh', 'ja']) {
    const source = readNormalized('src', 'shared', 'i18n', `${locale}.js`);
    assert.match(source, /queuedUnconfirmed:/, `${locale} must provide the held-chip marker copy`);
    assert.match(source, /queuedUnconfirmedHint:/, `${locale} must provide the held-chip hint copy`);
  }
  const chatView = readNormalized('src', 'features', 'chat', 'ChatView.jsx');
  assert.match(chatView, /q\.unconfirmed &&/, 'the queued chip must render a held marker');
  assert.match(chatView, /queued-message-unconfirmed-/, 'the held marker must be addressable for tests/a11y');
});
