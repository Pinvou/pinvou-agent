#!/usr/bin/env node
// sendMessageToSession 的存在性「双尺子」此前只有浏览器 smoke 覆盖（无 Chrome
// 即 SKIP）：把放宽的第二把尺子还原掉，node 套件照绿，而医生排查直达发送在
// 真实机器上会撞"目标会话不存在"（医生排查直达发送场景）。本文件把两把尺子与配套的
// 回收纪律钉进 node 套件：
//   1) 后端列表命中（常规路径：pet 回复等，目标来自列表）；
//   2) 本地已有 buffer——**本端刚物化**的会话由 switchActiveTo 直接建 buffer，
//      state.sessions 只在 list_sessions 刷新时更新，物化完立刻发送（设备管理
//      排查直达）靠它放行；
//   3) 真删除必须清 buffer（purgeSessionBuffer）：否则第 2 把尺子会给已删除
//      会话放行（后端仍会拒，但前端失去快失败语义）。
// Exercise sendMessageToSession's two checks and aux exclusion behaviorally via the shared function;
// keep source-shape pins for purgeSessionBuffer / applyDeletedSession cleanup order at the end of the file.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const here = path.dirname(fileURLToPath(import.meta.url));
const chatBridge = readFileSync(
  path.join(here, '..', 'src', 'shared', 'bridge-shared-helpers.js'),
  'utf8',
);
const sessionsBridge = readFileSync(
  path.join(here, '..', 'src', 'platform', 'tauri', 'bridge', 'sessions.js'),
  'utf8',
);

// The function body lives in shared/bridge-shared-helpers.js (shared by web and tauriChat).
// Run shared sendMessageToSession and real auxChatIsAuxSession via PinvouBridgeShared.create
// to behaviorally cover both checks and aux exclusion: `false &&` / `true ||` short-circuit mutations
// change actual accept/reject outcomes and cannot pass by merely preserving source text.
function makeSendHarness({ sessions = [], sessionStates = {} } = {}) {
  const sandbox = { console };
  sandbox.window = sandbox;
  vm.runInNewContext(chatBridge, sandbox, { filename: 'bridge-shared-helpers.js' });
  const state = { sessions, chatItems: [], queued: [] };
  const sent = [];
  const ensured = [];
  const shared = sandbox.PinvouBridgeShared.create('tauriChat', {
    state,
    sessionStates,
    bt: key => key,
    notify() {},
    async ensureSessionBufferLoaded(sid) {
      ensured.push(sid);
      if (!Object.prototype.hasOwnProperty.call(sessionStates, sid)) {
        sessionStates[sid] = { queued: [], busy: false, remoteTurnActive: false };
      }
    },
    getBuffer: sid => sessionStates[sid],
    isBusyFor: () => false,
    runSyncOnSession(_sid, fn) { fn(); },
    async doSendFor(sid, content) { sent.push({ sid, content }); },
    flushQueued() {},
    itemIdSeq: { value: 0 },
  });
  return { send: shared.sendMessageToSession, sent, ensured };
}

test('sendMessageToSession: backend-listed session without a local buffer is accepted (ruler 1)', async () => {
  const h = makeSendHarness({ sessions: [{ id: 's-listed' }], sessionStates: {} });
  const result = await h.send('s-listed', 'hello');
  assert.deepEqual(
    { accepted: result.accepted, queued: result.queued },
    { accepted: true, queued: false },
  );
  assert.equal((await result.completion).ok, true);
  assert.deepEqual(h.sent, [{ sid: 's-listed', content: 'hello' }]);
  assert.deepEqual(h.ensured, ['s-listed']);
});

test('sendMessageToSession: local buffer for an aux session is excluded from the normal channel', async () => {
  const h = makeSendHarness({
    sessions: [{ id: 's-normal' }],
    sessionStates: { 'aux-7': { queued: [], busy: false } },
  });
  await assert.rejects(h.send('aux-7', 'bypass restrictTools'), /targetSessionMissing/);
  assert.deepEqual(h.sent, [], 'aux session must never reach doSendFor via the normal channel');
  assert.deepEqual(h.ensured, [], 'aux session must be rejected before buffer load');
});

test('sendMessageToSession: locally materialized non-aux buffer missing from the list is accepted (ruler 2)', async () => {
  const h = makeSendHarness({
    sessions: [],
    sessionStates: { 's-local': { queued: [], busy: false, remoteTurnActive: false } },
  });
  const result = await h.send('s-local', 'direct diagnosis send');
  assert.equal(result.accepted, true);
  assert.equal((await result.completion).ok, true);
  assert.deepEqual(h.sent, [{ sid: 's-local', content: 'direct diagnosis send' }]);
});

test('sendMessageToSession: sessions in neither ruler are rejected without side effects', async () => {
  const h = makeSendHarness({
    sessions: [{ id: 's-other' }],
    sessionStates: { 's-other': { queued: [] } },
  });
  await assert.rejects(h.send('s-missing', 'nobody'), /targetSessionMissing/);
  // Inherited Object.prototype properties are not local buffers (own-property check).
  await assert.rejects(h.send('toString', 'proto'), /targetSessionMissing/);
  await assert.rejects(h.send('', 'empty sid'), /targetSessionMissing/);
  assert.deepEqual(h.sent, []);
  assert.deepEqual(h.ensured, []);
});

const purgeStart = sessionsBridge.indexOf('function purgeSessionBuffer');
assert.ok(purgeStart >= 0, 'purgeSessionBuffer not found in sessions.js');
// Bounded by the next sibling declaration instead of a fixed char count: a
// fixed slice silently grows to whole-file semantics if the function grows
// past the bound before the pinned statement.
const purgeEnd = sessionsBridge.indexOf('\nfunction ', purgeStart);
assert.ok(purgeEnd > purgeStart, 'purgeSessionBuffer sibling declaration anchor must resolve (an unresolved end anchor would silently widen the slice)');
const purgeBody = sessionsBridge.slice(purgeStart, purgeEnd);
assert.match(purgeBody, /delete sessionStates\[/, 'real deletion must drop the buffer');

// 真删除路径的 purge 调用点：上一版只钉了
// purgeSessionBuffer 的函数体——把 applyDeletedSession 里的调用删掉、
// "已删除会话不得被第 2 把尺子放行"的快失败语义就只剩后端拒绝兜底，本文件
// 照绿。函数体形状钉：purge 必须先于 sessions 过滤（先清 buffer 再摘列表，
// 否则中途读取会看到"列表已删、buffer 还在"的放行窗口）。
const applyStart = chatBridge.indexOf('function applyDeletedSession');
assert.ok(applyStart >= 0, 'applyDeletedSession not found in shared/bridge-shared-helpers.js');
const applyNext = chatBridge.indexOf('\n  function ', applyStart + 10);
assert.ok(
  applyNext > applyStart,
  'the sibling-function anchor after applyDeletedSession must resolve (a whole-file fallback would let an unrelated occurrence satisfy the purge-ordering pins below)',
);
const applyBody = chatBridge.slice(applyStart, applyNext);
const purgeCallAt = applyBody.indexOf('purgeSessionBuffer(id)');
const listFilterAt = applyBody.indexOf('state.sessions = state.sessions.filter');
assert.ok(purgeCallAt !== -1, 'applyDeletedSession must purge the deleted session buffer');
assert.ok(listFilterAt !== -1, 'applyDeletedSession must filter the session list');
assert.ok(
  purgeCallAt < listFilterAt,
  'the buffer purge must run before the session list is filtered',
);
