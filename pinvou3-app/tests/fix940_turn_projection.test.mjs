// Round-16 review P2 (F7): one shared display projection for user-turn
// identity. Scene sends persist the TRIMMED post-block body while the live
// bubble kept the raw interior spacing after the mention block, so the replay
// projection and the saved interrupted-reply anchor text disagreed on the
// SAME user turn ("block\n\n   body" vs "block\n\nbody") and the turn-identity
// comparison dropped an interrupted reply that existed only in the UI. Both
// sides of interruptedDisplayRange's anchor comparison now read the same
// projection; the different-attachment check keeps discriminating turns.
//
// Sandbox loading mirrors queued_envelope_block_prefix.test.mjs.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';

import { buildSessionMentionBlock, splitSessionMentionBlock } from '../src/features/chat/session-mention.js';

function loadSharedHelpers() {
  const ctx = { window: {}, console };
  vm.createContext(ctx);
  vm.runInContext(
    readFileSync(new URL('../src/shared/bridge-shared-helpers.js', import.meta.url), 'utf8').replace(/\r\n/g, '\n'),
    ctx,
  );
  ctx.window.__PINVOU_SESSION_MENTION__ = { splitSessionMentionBlock };
  const state = { chatItems: [] };
  const shared = ctx.window.PinvouBridgeShared.create('web:158313', { state });
  return { shared, state };
}

const BLOCK = buildSessionMentionBlock([{ sessionId: "sess-a", title: "项目纪要" }]);

function anchorItem(liveText) {
  return {
    interruptedDisplayOnly: true,
    afterMessageIndex: 0,
    afterUserText: liveText,
    afterUserOrdinal: 0,
  };
}

test('round-16 F7: interior spacing after the mention block no longer breaks the same-turn identity', () => {
  const { shared, state } = loadSharedHelpers();
  // Live bubble text (sent with raw interior spacing) vs the replay bubble
  // text (rebuilt from the payload, whose body was trimmed at send time).
  state.chatItems = [
    { type: 'user', text: `${BLOCK}整理纪要`, messageIndex: 0 },
    { type: 'assistant', text: 'interrupted reply kept only in the UI', messageIndex: 1, interruptedDisplayOnly: true },
  ];
  const kept = shared.interruptedDisplayRange(anchorItem(`${BLOCK}   整理纪要`));
  assert.ok(kept && kept.start >= 0, `the same turn with differing interior spacing must be kept, got ${JSON.stringify(kept)}`);
});

test('round-16 F7: the different-attachment check still discards a different turn', () => {
  const { shared, state } = loadSharedHelpers();
  state.chatItems = [
    { type: 'user', text: `${BLOCK}整理纪要\n\n📎 b.md`, messageIndex: 0 },
  ];
  const discarded = shared.interruptedDisplayRange(anchorItem(`${BLOCK}   整理纪要\n\n📎 a.md`));
  assert.ok(discarded && discarded.start === -1 && discarded.end === -1, 'a different attachment is a different turn and must be discarded');
});

test('round-16 F7: exact-equality turns keep matching (projection is a superset of the old trim)', () => {
  const { shared, state } = loadSharedHelpers();
  state.chatItems = [
    { type: 'user', text: `${BLOCK}整理纪要`, messageIndex: 0 },
  ];
  const kept = shared.interruptedDisplayRange(anchorItem(`${BLOCK}整理纪要`));
  assert.ok(kept && kept.start >= 0, 'identical texts keep matching');
  const plain = shared.interruptedDisplayRange({
    interruptedDisplayOnly: true,
    afterMessageIndex: 5,
    afterUserText: 'plain message',
    afterUserOrdinal: -1,
  });
  assert.ok(plain && plain.start === -1 && plain.end === -1, 'a text-only mismatch still discards (no blind text matching)');
});
