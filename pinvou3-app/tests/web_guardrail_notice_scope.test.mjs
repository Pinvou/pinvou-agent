// Guardrail-denied notice dedup scope + deletion sweep of the web-side
// per-sid closure tables (round-32 review m7/m8).
//
// m7: the web chat:guardrail_denied dedup key (sid\0tool\0reason) carries no
// per-call id — before the fix it lived for the whole tab lifetime, so two
// genuinely distinct denials of the same session+tool+reason in DIFFERENT
// turns showed only the first notice (the desktop twin does not dedup at
// all; the two lanes diverged). The dedup exists for reconnect replays /
// remount re-feeds, which only echo denials of the turn still in flight, so
// the keys are filed per sid and cleared at that sid's turn terminal: a
// within-turn replay still dedups, a later turn's same-shaped denial
// notifies again.
//
// m8: the five per-sid Maps in the web bridge's closure (webAutoSendNoticeSids
// / webApprovalNoticeIds / the two guardrail key tables /
// webApprovalReplayTerminalSeq) are closure state the shared
// applyDeletedSession cannot reach — this suite drives the session:deleted
// event through the applyDeletedSession wrapper and verifies the guardrail
// keys are actually swept (re-feeding the same id string is no longer
// suppressed by the stale key; ids are never reused in practice, so the
// re-feed pins the sweep contract observably — the desktop lane keeps the
// same hygiene).
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const webBridgeRoot = path.resolve(here, '..', 'src', 'platform', 'web');
const read = relativePath => fs.readFileSync(path.join(webBridgeRoot, relativePath), 'utf8');
const readSharedHelpers = () => fs.readFileSync(path.join(webBridgeRoot, '..', '..', 'shared', 'bridge-shared-helpers.js'), 'utf8');

function bootWebBridge() {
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
  const handlers = {
    web_access_list_sessions: () => Promise.resolve([{ id: 'chat-a', title: '新对话', updated_at: 1 }]),
  };
  const listeners = {};
  const windowObject = {
    PinvouPlatform: { kind: 'web', isWeb: true, capabilities: {}, can: () => false, canInvoke: () => false },
    // Round-24 review perf fix (L09-9.1): without a capabilities-ready
    // marker, every invoke behind waitForWebInvokeCapabilities burns the
    // full 10s WEB_CAPABILITIES_WAIT_TIMEOUT_MS per attempt and the suite
    // measured ~61s wall for ~50ms of assertions. Mark the desktop
    // capability snapshot ready so waits resolve immediately — the suite
    // tests notice scoping/sweeps, not capability-wait behavior.
    PinvouWebClient: { desktopCapabilitiesReady: true },
    __TAURI__: {
      core: { invoke: (name, args) => {
        if (handlers[name]) return handlers[name](args);
        return Promise.resolve(null);
      } },
      event: { listen: async (name, fn) => { (listeners[name] = listeners[name] || []).push(fn); return function () {}; } },
      dialog: { open: async () => null },
    },
    location: { search: '', href: 'https://example.test/pinvou3/remote/' },
    localStorage,
    crypto: { randomUUID: () => '00000000-0000-4000-8000-000000000000' },
    performance: { now: () => 0 },
    addEventListener() {},
    removeEventListener() {},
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
    structuredClone,
    URL,
    URLSearchParams,
    Blob,
    Uint8Array,
    ArrayBuffer,
    TextEncoder,
    TextDecoder,
  });
  vm.runInContext(readSharedHelpers(), context, { filename: 'shared/bridge-shared-helpers.js' });
  vm.runInContext(read('bridge.js'), context, { filename: 'platform/web/bridge.js' });
  const flat = windowObject.TauriBridge;
  vm.runInContext(read('bridge/domain-adapter.js'), context, { filename: 'platform/web/bridge/domain-adapter.js' });
  return {
    flat,
    view() { return flat.getState(); },
    setHandler(name, fn) { handlers[name] = fn; },
    emit(name, payload) { (listeners[name] || []).forEach(fn => fn({ payload })); },
  };
}

async function primeSessionA(rt) {
  rt.setHandler('web_access_create_session', () => Promise.resolve({ id: 'chat-a', transcript_revision: 1 }));
  rt.setHandler('equip_persona', () => Promise.resolve({ id: 'persona-prime', name: '引导卡' }));
  rt.setHandler('rename_session', () => Promise.resolve({}));
  const p = rt.flat.equipPersona
    ? rt.flat.equipPersona('persona-prime')
    : rt.interaction.equipPersona('persona-prime');
  await new Promise(r => { setTimeout(r, 0); });
  await new Promise(r => { setTimeout(r, 0); });
  await p;
  const view = rt.view();
  assert.equal(view.activeSessionId, 'chat-a', 'precondition: chat-a must be active');
}

const tick = () => new Promise(r => { setTimeout(r, 0); });

const denialPayload = (reason = 'plan_mode') => ({
  session_id: 'chat-a', tool_name: 'write_file', reason,
});

function guardrailNoticeCount(rt) {
  return (rt.view().chatItems || []).filter(item => item && item.guardrailDenied).length;
}

test('web 守卫拒绝通告：turn 内重放去重保留，跨 turn 同形拒绝重新通告（round-32 m7）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // 同一 turn 内两次同形拒绝 → 只通告一次（round-13 重放去重契约保留）。
  rt.emit('chat:guardrail_denied', denialPayload());
  rt.emit('chat:guardrail_denied', denialPayload());
  await tick();
  assert.equal(guardrailNoticeCount(rt), 1, 'turn 内重放仍去重（恰好一条）');

  // turn 终态清除该 sid 的键 → 后续 turn 的同形拒绝必须重新通告
  // （修复前：平坦键存活整个 tab 生命周期，第二条被吞）。
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1401 });
  await tick(); await tick();
  rt.emit('chat:guardrail_denied', denialPayload());
  await tick();
  assert.equal(guardrailNoticeCount(rt), 2,
    'turn 终态后同形拒绝必须重新通告（修复前被生命周期键吞掉）');
});

test('web 守卫拒绝通告：session 删除清扫本地 per-sid 键表（round-32 m8）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  rt.emit('chat:guardrail_denied', denialPayload());
  await tick();
  assert.equal(guardrailNoticeCount(rt), 1, 'precondition: 首条拒绝已通告');

  // 删除会话（session:deleted → applyDeletedSession 包装 → web 本地表清扫）。
  rt.emit('session:deleted', { id: 'chat-a' });
  await tick();

  // 重新物化同 id 会话（id 永不复用是产品事实；此处以同 id 字符串重喂的可观察
  // 性钉清扫契约）。注意 applyDeletedSession 会重置缓冲——计数从头开始：
  // 修复后重喂拒绝照常通告（=1）；修复前残留键压制首条拒绝（=0），这正是判别面。
  await primeSessionA(rt);
  assert.equal(guardrailNoticeCount(rt), 0, 'precondition: 重建缓冲的通告计数归零');
  rt.emit('chat:guardrail_denied', denialPayload());
  await tick();
  assert.equal(guardrailNoticeCount(rt), 1,
    '删除清扫后同形拒绝必须重新通告（修复前被残留键压制，计数为 0）');
});
