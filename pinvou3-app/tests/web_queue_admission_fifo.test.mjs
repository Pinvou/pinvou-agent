// Web queued-admission FIFO (review JensenChen28 5804488461 P2): during the
// get_mode_state posture-gate round trip inside doSendFor, busy is still
// false, so async triggers such as mode_changed can re-enter within that
// window and shift away the next message; if the second message's posture
// query settles first, it is admitted ahead of the queue head — FIFO order is
// broken and the backend occupancy fence cannot restore it. Fix = hold the
// admission owner per sid across awaits and release it once the admission
// settles (admitted, or refused back into the queue). This test reproduces
// overlapping triggers + out-of-order posture completion with per-command
// deferreds (the shape requested in review), asserting that within the
// window: the queue stays put and only one posture query runs; after the
// queue head is admitted, the remaining messages are still dispatched one by
// one in queue order.
// Second round (review JensenChen28 5810381950 P2): new input arriving inside
// the in-flight admission window must not take the direct-send path — once
// the queue head has been shifted out by the admission owner,
// queued.length===0 and busy===false, so if the direct-send checks do not
// consult the admission owner, new input bypasses the queue head and starts a
// second posture query (D,A out of order). The runtime regression reuses the
// same vm harness as web_send_gate_consumed_state_restore.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const webBridgeRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', 'src', 'platform', 'web');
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
  assert.equal(typeof flat.getState, 'function', 'Web transport must expose its private flat state');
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

test('web explicitly rejects desktop mode-bound shared operations without sending or cancelling', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);
  let rpcCalls = 0;
  for (const command of ['get_mode_state', 'web_access_chat', 'exit_plan_to_yolo', 'cancel_generation']) {
    rt.setHandler(command, () => { rpcCalls++; return Promise.resolve({}); });
  }
  await assert.rejects(rt.flat.sendMessageToSession('chat-a', 'bound reply', null, 'plan'), /web_mode_binding_unsupported/);
  await assert.rejects(rt.flat.resolvePinvouReview({}, [], 'plan'), /web_mode_binding_unsupported/);
  await assert.rejects(rt.flat.exitPlanToYolo('chat-a', { resumeQueued: true }), /web_mode_binding_unsupported/);
  assert.equal(rpcCalls, 0);
  assert.equal(rt.view().queued.length, 0);
});

test('web keeps an unrecognized authoritative mode unconfirmed and fails admission closed', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);
  rt.emit('chat:mode_changed', { session_id: 'chat-a', mode: 'future-mode' });
  await tick();
  assert.equal(rt.view().modeState.mode, null);
  let lookups = 0;
  let sendCalls = 0;
  rt.setHandler('get_mode_state', () => {
    lookups++;
    return Promise.resolve({ mode: 'future-mode' });
  });
  rt.setHandler('web_access_chat', () => { sendCalls++; return Promise.resolve({}); });
  const result = await rt.flat.sendMessageToSession('chat-a', 'retry after mode is known');
  assert.equal((await result.completion).ok, false);
  assert.equal(lookups, 2);
  assert.equal(sendCalls, 0);
});

test('web 排队受理 FIFO：姿态门在途窗口内的重入触发不得越过队首', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // Round 1: A is direct-sent and admitted (web_access_chat pending keeps the
  // busy surface up). Posture gate: A's query is released immediately; after
  // that (B's query) it stays pending until gateRelease.
  let gateCalls = 0;
  let gateRelease = null;
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    if (gateCalls === 1) return Promise.resolve({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
    return new Promise(resolve => { gateRelease = resolve; });
  });
  rt.setHandler('web_access_chat', () => Promise.resolve({}));
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  await sendA;
  assert.equal(rt.view().busy, true, 'precondition: A 已受理，busy 面');
  assert.equal(gateCalls, 1, 'precondition: A 的姿态门查询恰一次');

  // B and C queue up.
  await rt.flat.sendMessage('B');
  await rt.flat.sendMessage('C');
  assert.equal(rt.view().queued.length, 2, 'precondition: B、C 入队');

  // Turn reaches its terminal state → flush takes queue head B; its
  // posture-gate query stays pending (the in-flight admission window).
  const doneSeq = 100 + 1; // the payload only needs a terminal-order-comparable shape; see the chat:done consumer
  rt.emit('chat:done', { session_id: 'chat-a', seq: doneSeq });
  await tick(); await tick();
  assert.equal(rt.view().busy, false, 'A 轮终态后 busy 落下');
  assert.equal(gateCalls, 2, 'B 的姿态门查询已起');
  assert.equal(rt.view().queued.length, 1, '仅队首 B 出队（C 仍在队）');

  // Re-entrant trigger inside the window (mode_changed, non-Auto →
  // flushQueued): before the fix this would shift away C and start a second
  // posture query; after the fix it yields.
  rt.emit('chat:mode_changed', { session_id: 'chat-a', mode: 'plan' });
  await tick(); await tick();
  assert.equal(gateCalls, 2, '受理在途时重入触发不得再起姿态查询');
  assert.equal(rt.view().queued.length, 1, '重入触发不得 shift 走 C');
  assert.equal(rt.view().busy, false, '重入触发不得伪造 busy 面');

  // B's query (non-Auto) is released → B is admitted.
  gateRelease({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(rt.view().busy, true, 'B 受理后 busy 顶上');
  const bPosition = JSON.stringify(rt.view().messages).indexOf('"B"');
  assert.ok(bPosition >= 0, 'B 的乐观提交已入 transcript');

  // B's turn reaches its terminal state → flush C; C's query is released → C
  // is admitted. The order must be B before C.
  rt.emit('chat:done', { session_id: 'chat-a', seq: doneSeq + 1 });
  await tick(); await tick();
  assert.equal(gateCalls, 3, 'C 的姿态门查询在 B 终态后才起（受理拥有者已释放）');
  gateRelease({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(rt.view().queued.length, 0, '队列清空');
  const orderText = JSON.stringify(rt.view().messages);
  assert.ok(orderText.includes('"B"') && orderText.indexOf('"C"') > orderText.indexOf('"B"'),
    'B 必须先于 C 入 transcript（FIFO）');
});

test('web 排队受理 FIFO：队首被 Auto 门拒绝回队后仍保持队首（对照）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // Controllable posture gate: A's direct send is released; B's flush hits
  // Auto; once out of Auto, it is released again.
  let autoNow = false;
  rt.setHandler('get_mode_state', () => Promise.resolve({ mode: autoNow ? 'auto' : 'plan', post_accept_mode: autoNow ? 'auto' : 'plan', multi_agent: false }));
  rt.setHandler('web_access_chat', () => Promise.resolve({}));
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  await sendA;
  assert.equal(rt.view().busy, true, 'precondition: A 已受理');
  await rt.flat.sendMessage('B');
  assert.equal(rt.view().queued.length, 1, 'precondition: B 入队');

  autoNow = true; // queue-head B's retry hits the Auto posture gate
  rt.emit('chat:done', { session_id: 'chat-a', seq: 201 });
  await tick(); await tick();
  // B is refused by the Auto gate: web_access_chat is not called, B is
  // requeued in place, and the admission owner is released.
  assert.equal(rt.view().queued.length, 1, 'Auto 拒绝后队首回队（原行为不变）');
  assert.equal(rt.view().busy, false, '拒绝不开 turn');
  // A mode_changed leaving Auto triggers the retry: this time the query is
  // released → B is admitted.
  autoNow = false;
  rt.emit('chat:mode_changed', { session_id: 'chat-a', mode: 'plan' });
  await tick(); await tick();
  assert.equal(rt.view().busy, true, '离开 Auto 后重试受理由 mode_changed 触发照常完成');
  assert.equal(rt.view().queued.length, 0, '重试消费队首');
});

test('web 排队受理 FIFO：受理在途窗口的新输入必须入队，不得直发绕过队首', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // A is direct-sent and admitted (query 1 is released immediately); later
  // queries stay pending until gateRelease.
  let gateCalls = 0;
  let gateRelease = null;
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    if (gateCalls === 1) return Promise.resolve({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
    return new Promise(resolve => { gateRelease = resolve; });
  });
  rt.setHandler('web_access_chat', () => Promise.resolve({}));
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  await sendA;
  assert.equal(rt.view().busy, true, 'precondition: A 已受理');

  // B queues up; the turn reaches its terminal state → flush takes B; its
  // posture-gate query stays pending (the in-flight admission window).
  await rt.flat.sendMessage('B');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 301 });
  await tick(); await tick();
  assert.equal(rt.view().busy, false, 'B 在姿态门窗口：busy 未顶上');
  assert.equal(rt.view().queued.length, 0, 'B 已被受理 owner shift 出队');
  assert.equal(gateCalls, 2, 'B 的姿态门查询在途');

  // New input D inside the window: before the fix, neither direct-send check
  // consulted the admission owner, so D was direct-sent and started a second
  // query that hung (D settling first means D,A out of order); after the fix,
  // D is queued behind B and no new query starts.
  const sendD = rt.flat.sendMessage('D');
  await tick(); await tick();
  // Round-24 review R-3 deflake: the 50ms race bound was the suite's only
  // flake candidate (a loaded CI runner can legitimately take longer than
  // 50ms to settle D's enqueue microtasks, failing a correct
  // implementation). The bound only guards against a REGRESSION hang (D
  // stuck on a second posture query), so 2s keeps the hang-detection
  // semantics with 40x scheduling headroom.
  const dLanded = await Promise.race([
    sendD.then(() => true, () => false),
    new Promise(resolve => { setTimeout(() => resolve(false), 2000); }),
  ]);
  assert.equal(dLanded, true, 'D 必须走入队路径即时落定，而非挂在新姿态查询上');
  assert.equal(gateCalls, 2, '受理在途时新输入不得起第二条姿态查询');
  assert.equal(rt.view().queued.length, 1, 'D 必须入队排在 B 后');
  assert.equal(rt.view().busy, false, 'D 不得在 B 受理前开 turn');

  // B is released and admitted → B's turn reaches its terminal state → flush
  // D, released → D is admitted. The order must be B before D.
  gateRelease({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(rt.view().busy, true, 'B 受理后 busy 顶上');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 302 });
  await tick(); await tick();
  assert.equal(gateCalls, 3, 'D 的姿态门查询在 B 终态后才起（受理拥有者已释放）');
  gateRelease({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  const orderText = JSON.stringify(rt.view().messages);
  assert.ok(orderText.includes('"B"') && orderText.indexOf('"D"') > orderText.indexOf('"B"'),
    'B 必须先于 D 入 transcript（FIFO）');
  assert.equal(rt.view().queued.length, 0, '队列清空');
});

test('web 排队受理 FIFO：终态先于回执时，受理释放后必须补排空队首', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // Both the posture gate and receipts are fully controllable: A is released
  // immediately with an immediate receipt; B's receipt stays pending after
  // release; C is released afterwards.
  let gateCalls = 0;
  const gateQueue = [];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    return new Promise(resolve => { gateQueue.push(resolve); });
  });
  let chatCalls = 0;
  const chatQueue = [];
  rt.setHandler('web_access_chat', () => {
    chatCalls += 1;
    return new Promise(resolve => { chatQueue.push(resolve); });
  });
  // Round 1 (A): direct send; the query and receipt are released in order.
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  chatQueue.shift()({});
  await tick(); await tick();
  await sendA;
  assert.equal(rt.view().busy, true, 'precondition: A 已受理');

  // B and C queue up → A reaches its terminal state → flush takes B; B's
  // query is released for admission and its receipt stays pending.
  await rt.flat.sendMessage('B');
  await rt.flat.sendMessage('C');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 401 });
  await tick(); await tick();
  assert.equal(rt.view().queued.length, 1, 'precondition: 仅队首 B 出队（C 在队）');
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(chatCalls, 2, 'precondition: B 的 web_access_chat 回执在途');

  // B's terminal state arrives before its receipt: busy drops, the
  // done-triggered flush is turned back by the in-flight owner, and C stays
  // put.
  rt.emit('chat:done', { session_id: 'chat-a', seq: 402 });
  await tick(); await tick();
  assert.equal(rt.view().queued.length, 1, '拥有者在途：终态触发的 flush 不得动 C');

  // B's receipt arrives: released where the successful admission settles, plus
  // a follow-up drain — C is picked up automatically (no external trigger at
  // all).
  chatQueue.shift()({});
  await tick(); await tick();
  assert.equal(gateCalls, 3, '补排空必须拉起 C 的姿态查询');
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(chatCalls, 3, '补排空必须发出 C');
  const orderText = JSON.stringify(rt.view().messages);
  assert.ok(
    orderText.includes('"B"') && orderText.indexOf('"C"') > orderText.indexOf('"B"'),
    'B 必须先于 C 入 transcript（FIFO）'
  );
  assert.equal(rt.view().queued.length, 0, '队列清空');
});

// Round-31 (review zhuowp 5854578975 P2, the direct-entry twins of the
// flush-chain top-up above): a DIRECT send that is accepted after its own
// terminal event must resume the missed idle drain from the direct path
// itself. While A's web_access_chat receipt is pending, the direct admission
// owner is still held, so A's done-triggered flush stands down with B still
// queued; when the receipt then releases the owner, neither the composer
// success path nor sendMessageToSession starts another drain — B sits queued
// with busy=false until an unrelated action/event. Both direct entries are
// pinned separately (composer sendMessage / explicit sendMessageToSession).
test('web 排队受理 FIFO：终态先于回执时，直发受理释放后必须补排空队首（composer 直发）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  let gateCalls = 0;
  const gateQueue = [];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    return new Promise(resolve => { gateQueue.push(resolve); });
  });
  let chatCalls = 0;
  const chatQueue = [];
  rt.setHandler('web_access_chat', () => {
    chatCalls += 1;
    return new Promise(resolve => { chatQueue.push(resolve); });
  });

  // A is direct-sent: its posture query is released immediately, its receipt
  // stays pending (the direct admission owner is held for the whole window).
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(chatCalls, 1, 'precondition: A 已直发，回执在途');
  assert.equal(rt.view().busy, true, 'precondition: A 已受理，busy 面');

  // B queues while A's receipt is pending; A's terminal state arrives first:
  // the done-triggered flush must stand down against the in-flight owner.
  await rt.flat.sendMessage('B');
  assert.equal(rt.view().queued.length, 1, 'precondition: B 入队');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 601 });
  await tick(); await tick();
  assert.equal(gateCalls, 1, '拥有者在途：终态触发的 flush 不得起 B 的查询');
  assert.equal(rt.view().queued.length, 1, 'B 仍在队');

  // A's receipt arrives and the direct owner releases here: the missed drain
  // must resume from the direct success path itself (no external trigger).
  chatQueue.shift()({});
  await tick(); await tick();
  assert.equal(gateCalls, 2, '直发受理释放后必须补排空队首（拉起 B 的姿态查询）');
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(chatCalls, 2, '补排空必须发出 B');
  const orderText = JSON.stringify(rt.view().messages);
  assert.ok(
    orderText.includes('"A"') && orderText.indexOf('"B"') > orderText.indexOf('"A"'),
    'A 必须先于 B 入 transcript（FIFO）'
  );
  assert.equal(rt.view().queued.length, 0, '队列清空');
  await sendA;
});

test('web 排队受理 FIFO：终态先于回执时，直发受理释放后必须补排空队首（显式会话直发）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  let gateCalls = 0;
  const gateQueue = [];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    return new Promise(resolve => { gateQueue.push(resolve); });
  });
  let chatCalls = 0;
  const chatQueue = [];
  rt.setHandler('web_access_chat', () => {
    chatCalls += 1;
    return new Promise(resolve => { chatQueue.push(resolve); });
  });

  // A goes through the explicit-session surface's direct arm; its receipt
  // stays pending past its terminal state.
  const toA = rt.flat.sendMessageToSession('chat-a', 'A');
  await tick(); await tick();
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(chatCalls, 1, 'precondition: A 已直发，回执在途');
  assert.equal(rt.view().busy, true, 'precondition: A 已受理，busy 面');

  await rt.flat.sendMessageToSession('chat-a', 'B');
  assert.equal(rt.view().queued.length, 1, 'precondition: B 入队');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 611 });
  await tick(); await tick();
  assert.equal(gateCalls, 1, '拥有者在途：终态触发的 flush 不得起 B 的查询');
  assert.equal(rt.view().queued.length, 1, 'B 仍在队');

  chatQueue.shift()({});
  await tick(); await tick();
  assert.equal(gateCalls, 2, '直发受理释放后必须补排空队首（拉起 B 的姿态查询）');
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(chatCalls, 2, '补排空必须发出 B');
  const orderText = JSON.stringify(rt.view().messages);
  assert.ok(
    orderText.includes('"A"') && orderText.indexOf('"B"') > orderText.indexOf('"A"'),
    'A 必须先于 B 入 transcript（FIFO）'
  );
  assert.equal(rt.view().queued.length, 0, '队列清空');
  const settledA = await toA;
  assert.equal(settledA.accepted, true, '显式会话直发面返回受理形状');
});

test('web 排队受理 FIFO：前驱的尾清理不得抹掉后继的受理所有权', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // Fully controllable: A/B/C are admitted in turn; B's receipt is held past
  // its terminal state (to force a follow-up drain), and C's query is started
  // inside B's success arm (the successor takes ownership synchronously).
  let gateCalls = 0;
  const gateQueue = [];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    return new Promise(resolve => { gateQueue.push(resolve); });
  });
  let chatCalls = 0;
  const chatQueue = [];
  rt.setHandler('web_access_chat', () => {
    chatCalls += 1;
    return new Promise(resolve => { chatQueue.push(resolve); });
  });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  chatQueue.shift()({});
  await tick(); await tick();
  await sendA;
  assert.equal(rt.view().busy, true, 'precondition: A 已受理');

  // B and C queue up → A reaches its terminal state → flush B → B is admitted
  // but its receipt stays pending.
  await rt.flat.sendMessage('B');
  await rt.flat.sendMessage('C');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 501 });
  await tick(); await tick();
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(chatCalls, 2, 'precondition: B 的回执在途');

  // B's terminal state arrives before its receipt: busy drops and C stays put
  // (B's ownership is in flight).
  rt.emit('chat:done', { session_id: 'chat-a', seq: 502 });
  await tick(); await tick();
  assert.equal(rt.view().queued.length, 1, 'precondition: C 在队');

  // B's receipt arrives: the success arm releases B's token and runs the
  // follow-up drain — C leaves the queue synchronously and takes a new token,
  // its posture query pending. B's tail cleanup then runs and must not delete
  // C's token.
  chatQueue.shift()({});
  await tick(); await tick();
  await tick(); await tick();
  assert.equal(gateCalls, 3, '补排空拉起 C 的姿态查询');
  assert.equal(rt.view().queued.length, 0, 'precondition: C 已出队（受理在途）');

  // Fix point: C's ownership is still held (B's tail cleanup did not
  // overstep) → new input D must be queued behind C, not direct-sent past it.
  // Before the fix, D was direct-sent here and admitted ahead of C (wire
  // A,B,D,C).
  // Bounded wait: the reverted mutation of the admission token (release does
  // not check the token) would make this send never settle — a race timeout
  // turns it into a deterministically failing assertion instead of a hung CI.
  await Promise.race([
    rt.flat.sendMessage('D'),
    new Promise((resolve, reject) => { setTimeout(() => reject(new Error('D admission timed out')), 2000); }),
  ]);
  await tick(); await tick();
  assert.equal(gateCalls, 3, 'C 的所有权仍被持有：D 不得另起姿态查询');
  assert.equal(rt.view().queued.length, 1, 'D 必须入队排在 C 后');

  // C is released and admitted → C reaches its terminal state → flush D → D
  // is admitted. Order B,C,D.
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(chatCalls, 3, 'C 受理发出');
  chatQueue.shift()({});
  await tick(); await tick();
  assert.equal(rt.view().busy, true, 'precondition: C 已受理（busy 顶上）');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 503 });
  await tick(); await tick();
  assert.equal(gateCalls, 4, 'D 的姿态查询在 C 终态后才起');
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  const orderText = JSON.stringify(rt.view().messages);
  const ib = orderText.indexOf('"B"');
  const ic = orderText.indexOf('"C"');
  const id = orderText.indexOf('"D"');
  assert.ok(ib >= 0 && ic > ib && id > ic, 'wire 顺序必须 B,C,D');
  assert.equal(rt.view().queued.length, 0, '队列清空');
});

test('web 排队受理 FIFO：acceptPlan / editLastTurn 不得越过在途受理拥有者', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // A direct-sent and admitted (query and receipt released in order) → B
  // queues up → A reaches its terminal state → flush takes B: owner held,
  // busy not yet raised, B's posture query pending = the admission window.
  let gateCalls = 0;
  const gateQueue = [];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    return new Promise(resolve => { gateQueue.push(resolve); });
  });
  let chatCalls = 0;
  const chatQueue = [];
  rt.setHandler('web_access_chat', () => {
    chatCalls += 1;
    return new Promise(resolve => { chatQueue.push(resolve); });
  });
  let acceptCalls = 0;
  rt.setHandler('accept_plan', () => { acceptCalls += 1; return Promise.resolve({ mode: 'plan' }); });
  let editCalls = 0;
  rt.setHandler('edit_last_turn', () => { editCalls += 1; return Promise.resolve({ mode: 'plan' }); });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  chatQueue.shift()({});
  await tick(); await tick();
  await sendA;
  assert.equal(rt.view().busy, true, 'precondition: A 已受理');

  await rt.flat.sendMessage('B');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 601 });
  await tick(); await tick();
  assert.equal(gateCalls, 2, 'precondition: B 的姿态查询在途（owner held）');
  assert.equal(rt.view().busy, false, 'precondition: 受理窗口 busy 未顶上');

  // Accepting the plan card + edit-rerun inside the admission window: both are
  // admission surfaces and must wait for the owner to settle — no new posture
  // query, and certainly no admission ahead of queue-head B. Before the fix,
  // gateCalls jumped by 2 here (two out-of-order posture queries; whichever
  // settled first was admitted ahead of B).
  const accept = rt.flat.acceptPlan(77, '# plan', 'go', 'plan-1');
  const edit = rt.flat.editLastTurn('edited');
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 2, '在途拥有者未落定：acceptPlan/editLastTurn 不得另起姿态查询');
  assert.equal(acceptCalls, 0, '拥有者在途：accept_plan 不得先受理');
  assert.equal(editCalls, 0, '拥有者在途：edit_last_turn 不得先受理');

  // B is released and admitted → its receipt settles → the success arm
  // releases the owner and wakes both waiting surfaces. busy is already held
  // up by B, so both admitted rechecks silently yield: accept_plan /
  // edit_last_turn are still not called. Round-20 M2: once woken, each claims
  // the admission owner and holds it across the gate — this serializes the
  // queries (edit starts its own query only after accept's hold settles,
  // closing the concurrent-query seam on the same terms as the direct-send
  // surface).
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  chatQueue.shift()({});
  await tick(); await tick(); await tick();
  assert.equal(chatCalls, 2, 'precondition: B 已受理');
  assert.equal(rt.view().busy, true, 'precondition: B 已受理（busy 顶上）');
  // accept wakes first: it claims the owner and starts its own query; edit can
  // only wait while accept's hold is in flight.
  await tick(); await tick();
  assert.equal(gateCalls, 3, 'accept 的查询先行;edit 在 accept 的持有期间不得另起查询');
  assert.equal(acceptCalls, 0, 'accept 查询在途：accept_plan 不得先受理');
  assert.equal(editCalls, 0, 'accept 持有在途：editLastTurn 等待,不起 edit_last_turn');
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false }); // accept's query → busy recheck yields + release
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 4, 'accept 释放后 edit 才起自己的查询（串行,不并发）');
  assert.equal(acceptCalls, 0, '队首已受理：acceptPlan 静默让位,不起 accept_plan');
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false }); // edit's query → busy recheck yields
  await tick(); await tick(); await tick();
  await accept; await edit;
  assert.equal(editCalls, 0, '队首已受理：editLastTurn 静默让位,不起 edit_last_turn');
});

// ── Round-18 (review JensenChen28 5816589125 P2: direct-send reservation and queue-head yield)────────
test('web 排队受理 FIFO：并发双直发必须由直发预留串行化（后到者不得另起姿态查询）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // A direct-sends: its query is pending → the admission owner is held by
  // doSendFor's direct-send reservation. Before the fix, direct sends did not
  // claim the owner, B's fence was all green, a second query started in
  // parallel, and with receipts settling out of order the later input was
  // admitted first (B,A out of order). After the fix, B is queued at the
  // fence (the owner is already claimed by A), and once A settles the queue
  // drains in order.
  let gateCalls = 0;
  const gateQueue = [];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    return new Promise(resolve => { gateQueue.push(resolve); });
  });
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', (args) => {
    dispatchOrder.push(args.message);
    return Promise.resolve({});
  });
  const sendA = rt.flat.sendMessage('A');
  await tick();
  const sendB = rt.flat.sendMessage('B');
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 1, 'A 的姿态查询在途时 B 不得另起查询（直发预留/入队）');
  assert.equal(rt.view().busy, false, 'A 未受理前 busy 未顶上');
  assert.equal(rt.view().queued.length, 1, 'B 入队等待拥有者落定');

  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick(); await tick();
  assert.equal(dispatchOrder.length, 1, 'A 先受理');
  assert.equal(rt.view().busy, true, 'A 受理后 busy 顶上');

  rt.emit('chat:done', { session_id: 'chat-a', seq: 701 });
  await tick(); await tick();
  assert.equal(gateCalls, 2, 'B 在 A 终态后才起自己的查询');
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B'], '派发顺序必须 A 先 B 后（逆序回执不改序）');
  await sendA; await sendB;
});

test('web 排队受理 FIFO：受理窗口内 sendMessageToSession 不得绕过队首直发', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // A admitted → B queued → A reaches its terminal state → flush takes B, its
  // query pending = the admission window (busy not yet raised, queue empty).
  // Inside the window, sendMessageToSession (same path as plan-stuck follow-up
  // instructions) must not start another query past the queue head; after the
  // fix it waits at the direct-send reservation. B settles and is admitted
  // (busy raised) → owner released → D is woken: since the round-19 review
  // minor-2, the post-wake recheck consults busy and requeues D instead of
  // direct-sending into web_session_turn_in_progress (the old pinned
  // assertion "D direct-sends immediately after B settles" is a message-loss
  // surface on the production backend, masked by the harness's web_access_chat
  // always returning ok); D waits for B's terminal-state flush to be carried
  // out in FIFO order.
  let gateCalls = 0;
  const gateQueue = [];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    return new Promise(resolve => { gateQueue.push(resolve); });
  });
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', (args) => {
    dispatchOrder.push(args.message);
    return Promise.resolve({});
  });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick();
  assert.equal(dispatchOrder.length, 1, 'precondition: A 已受理');
  await rt.flat.sendMessage('B');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 801 });
  await tick(); await tick();
  assert.equal(gateCalls, 2, 'precondition: B 的查询在途（owner held）');

  const toSession = rt.flat.sendMessageToSession('chat-a', 'D');
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 2, '受理窗口内不得另起第二条查询（等待拥有者）');
  assert.equal(dispatchOrder.length, 1, '队首 B 未落定前不得派发 D');

  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick(); await tick();
  assert.equal(dispatchOrder.length, 2, 'precondition: B 已受理（busy 顶上）');
  assert.equal(gateCalls, 2, '唤醒撞 busy 的 D 不得另起查询（改入队）');
  const viewAfterWake = rt.view();
  assert.equal(viewAfterWake.queued.length, 1, '唤醒撞 busy 的 D 必须改入队（不丢消息）');
  assert.equal(viewAfterWake.queued[0].text, 'D', '入队的是 D 本身');

  // B reaches its terminal state → the flush carries D out in FIFO order.
  rt.emit('chat:done', { session_id: 'chat-a', seq: 802 });
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 3, 'B 落定释放后 D 的 flush 才起自己的查询');
  gateQueue.shift()({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false });
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B', 'D'], '派发顺序必须 A、B、D（队首优先）');
  await sendA;
  const completion = await toSession;
  assert.equal(completion.accepted, true, 'D 走直发面返回受理形状');
  if (completion.completion) {
    const inner = await completion.completion;
    assert.equal(inner.ok, true, '改入队路径对调用方等同成功受理');
  }
});

test('web 排队受理 FIFO：Auto 拒绝回队后 acceptPlan 必须让位队首（唤醒与新增点击一致）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // Seed an acceptable plan card through the chat:plan_ready producer (the
  // fixture uses the production shape — the round-16 lesson).
  rt.emit('chat:plan_ready', { session_id: 'chat-a', plan_id: 'plan-1', plan_snapshot: { steps: [] } });
  await tick(); await tick();
  const planCard = rt.view().chatItems.find(item => item.type === 'plan_card');
  assert.ok(planCard && planCard.cardState === 'active', 'precondition: 计划卡已种');

  // A admitted → B queued → A reaches its terminal state → flush takes B →
  // the query lands on Auto → B is requeued, owner released → the
  // already-waiting acceptPlan is woken: its admitted recheck must yield to
  // the requeued queue head (triggering a re-send of the head under the new
  // mode and yielding to it), and must not admit accept_plan first.
  let gateCalls = 0;
  const gateQueue = [];
  const gateModes = ['plan', 'auto', 'plan', 'plan'];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    const mode = gateModes[gateCalls - 1] || 'plan';
    return new Promise(resolve => { gateQueue.push(() => resolve({ mode, post_accept_mode: mode, multi_agent: false })); });
  });
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', (args) => {
    dispatchOrder.push(args.message);
    return Promise.resolve({});
  });
  let acceptCalls = 0;
  rt.setHandler('accept_plan', () => { acceptCalls += 1; return Promise.resolve({ mode: 'plan' }); });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  gateQueue.shift()();
  await tick(); await tick();
  assert.equal(dispatchOrder.length, 1, 'precondition: A 已受理');
  await rt.flat.sendMessage('B');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 901 });
  await tick(); await tick();
  assert.equal(gateCalls, 2, 'precondition: B 的查询在途');
  const accept = rt.flat.acceptPlan(planCard.id, '# plan', 'go', 'plan-1');
  await tick(); await tick();
  assert.equal(acceptCalls, 0, 'owner 在途：acceptPlan 等待');

  gateQueue.shift()(); // B's query → auto → refused and requeued
  await tick(); await tick(); await tick();
  assert.equal(rt.view().queued.length, 1, 'precondition: B 回队');
  assert.equal(dispatchOrder.length, 1, 'B 被拒不开轮');

  // acceptPlan is woken: its query lands on the new plan mode, and the
  // admitted recheck finds the queue head still present → it triggers a
  // re-send of the queue head (admissible under the new mode) and yields.
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 3, 'acceptPlan 的姿态查询先落（新档 plan）');
  assert.equal(acceptCalls, 0, '队首回队期间 accept_plan 不得先受理');
  gateQueue.shift()(); // acceptPlan's query is released → the admitted recheck yields and triggers the queue head
  await tick(); await tick();
  assert.equal(gateCalls, 4, '队首 B 重发的新查询（新档 plan）');
  assert.equal(acceptCalls, 0, '队首未落定前 accept_plan 不得受理');
  gateQueue.shift()(); // B's re-send is released → admitted
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B'], '队首 B 先于 accept_plan 落轮');
  assert.equal(rt.view().queued.length, 0, '队首已受理，队清空');
  assert.equal(rt.view().busy, true, 'B 的 turn 在途：acceptPlan 下一击由 busy 复查让位');
  assert.equal(acceptCalls, 0, 'accept_plan 全程未被调用（优先级让位）');
  await accept; await sendA;
});


test('web 排队受理 FIFO：队首被拒回队后 sendMessageToSession 唤醒必须尾随入队（round-20 P2）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // A admitted → B queued → A reaches its terminal state → flush takes B,
  // query pending (owner held, busy not yet raised, queue empty). Inside the
  // window, sendMessageToSession('D') can only wait. B's query lands on Auto
  // → B is refused and requeued (unshift happens before the owner is
  // released, review 5812242993) → D is woken: round-20 review P2 — a
  // post-wake recheck of busy alone would bypass the queue head and
  // direct-send inside the "busy false, queue head already requeued" window
  // (D's query settling first means dispatch, changing the order to A,D).
  // After the fix, the recheck also consults the session queue, so D trails
  // into the queue (the queue head keeps priority) and is carried out in FIFO
  // order by the next trigger.
  let gateCalls = 0;
  const gateQueue = [];
  const gateModes = ['plan', 'auto', 'plan', 'plan', 'plan'];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    const mode = gateModes[gateCalls - 1] || 'plan';
    return new Promise(resolve => { gateQueue.push(() => resolve({ mode, post_accept_mode: mode, multi_agent: false })); });
  });
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', (args) => {
    dispatchOrder.push(args.message);
    return Promise.resolve({});
  });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  gateQueue.shift()(); // A → plan
  await tick(); await tick();
  assert.equal(dispatchOrder.length, 1, 'precondition: A 已受理');
  await rt.flat.sendMessage('B');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1001 });
  await tick(); await tick();
  assert.equal(gateCalls, 2, 'precondition: B 的查询在途（owner held）');

  const toSession = rt.flat.sendMessageToSession('chat-a', 'D');
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 2, '受理窗口内不得另起第二条查询');
  assert.equal(dispatchOrder.length, 1, '队首 B 未落定前不得派发 D');

  gateQueue.shift()(); // B → auto → refused and requeued + owner released
  await tick(); await tick(); await tick();
  assert.equal(rt.view().busy, false, 'precondition: B 被拒，busy 落下');
  const viewAfterWake = rt.view();
  assert.equal(viewAfterWake.queued.length, 2, 'B 回队 + D 尾随入队（不得越过队首直发）');
  assert.equal(viewAfterWake.queued[0].text, 'B', '被拒回队的 B 仍是队首');
  assert.equal(viewAfterWake.queued[1].text, 'D', '唤醒的 D 排在队尾');
  assert.equal(gateCalls, 2, 'D 尾随入队不得另起姿态查询');
  assert.equal(dispatchOrder.length, 1, 'D 不得先于队首派发');

  // Next trigger (E goes through the explicit surface's enqueue arm, which
  // flushes on the way): the queue head B is re-sent under the new mode.
  await rt.flat.sendMessageToSession('chat-a', 'E');
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 3, '队首 B 重发的新查询');
  gateQueue.shift()(); // B → plan → admitted
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B'], '队首 B 先于 D、E 派发');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1002 });
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 4, 'D 的 flush 查询');
  gateQueue.shift()(); // D → plan
  await tick(); await tick(); await tick();
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1003 });
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 5, 'E 的 flush 查询');
  gateQueue.shift()(); // E → plan
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B', 'D', 'E'], '最终派发序必须严格 FIFO');
  assert.equal(rt.view().queued.length, 0, '队列清空');
  await sendA;
  const completion = await toSession;
  assert.equal(completion.accepted, true, 'D 的直发面返回受理形状');
});

test('web 排队受理 FIFO：owner 释放按注册序唤醒等待者（LIFO 即红）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // Two tokenless waiters (W1 registered first, W2 second) are woken in turn
  // when the owner is released: forward iteration lets the earliest registrant
  // win the recheck window — W1 claims first, hits busy (H already admitted)
  // and is requeued; W2 then claims and is requeued on the same terms, so the
  // queue order [W1, W2] reflects registration order. If wakeups were
  // reversed (LIFO), W2 would claim and enqueue first, the queue order would
  // become [W2, W1], and the final dispatch order would be out of order —
  // this assertion goes red (behavior pin for the round-19 wakeup-order fix,
  // review round-20 minor).
  let gateCalls = 0;
  const gateQueue = [];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    return new Promise(resolve => { gateQueue.push(() => resolve({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false })); });
  });
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', (args) => {
    dispatchOrder.push(args.message);
    return Promise.resolve({});
  });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  gateQueue.shift()(); // A → plan
  await tick(); await tick();
  assert.equal(dispatchOrder.length, 1, 'precondition: A 已受理');
  await rt.flat.sendMessage('H');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1101 });
  await tick(); await tick();
  assert.equal(gateCalls, 2, 'precondition: H 的查询在途（owner held）');

  const w1 = rt.flat.sendMessageToSession('chat-a', 'W1');
  const w2 = rt.flat.sendMessageToSession('chat-a', 'W2');
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 2, '两个等待者都不得另起查询');

  gateQueue.shift()(); // H → plan → admitted (busy raised) + owner released
  await tick(); await tick(); await tick();
  const viewAfterWake = rt.view();
  assert.equal(viewAfterWake.busy, true, 'precondition: H 已受理');
  assert.equal(viewAfterWake.queued.length, 2, '两个等待者都撞 busy 改入队');
  assert.equal(viewAfterWake.queued[0].text, 'W1', '先注册的 W1 先被唤醒认领 → 先入队');
  assert.equal(viewAfterWake.queued[1].text, 'W2', '后注册的 W2 后入队（LIFO 唤醒则此序反转）');

  rt.emit('chat:done', { session_id: 'chat-a', seq: 1102 });
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 3, 'W1 的 flush 查询');
  gateQueue.shift()(); // W1 → plan
  await tick(); await tick(); await tick();
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1103 });
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 4, 'W2 的 flush 查询');
  gateQueue.shift()(); // W2 → plan
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'H', 'W1', 'W2'], '最终派发序必须反映注册唤醒序');
  assert.equal(rt.view().queued.length, 0, '队列清空');
  await sendA; await w1; await w2;
});


test('web 排队受理 FIFO：直发面改入队臂的 notify 抛出不得泄漏受理拥有者（round-20 M3）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // After being woken, D hits "busy false + queue head in queue" and is
  // requeued: the notify() at the tail of the enqueue arm deliberately
  // rethrows the subscriber exception. Before the fix, this branch sat
  // outside the try/finally — the exception rejected doSendFor as a whole,
  // nobody released the admission owner, and later flushes yielded forever at
  // the owner guard (queue frozen, posture-query count no longer growing).
  // After the fix, the branch moved inside the try: finally releases the
  // owner, and trigger surfaces drain as usual. The core assertion = after
  // the exception settles, the next flush can still start the queue head's
  // posture query.
  let gateCalls = 0;
  const gateQueue = [];
  const gateModes = ['plan', 'auto', 'plan', 'plan', 'plan'];
  rt.setHandler('get_mode_state', () => {
    gateCalls += 1;
    const mode = gateModes[gateCalls - 1] || 'plan';
    return new Promise(resolve => { gateQueue.push(() => resolve({ mode, post_accept_mode: mode, multi_agent: false })); });
  });
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', (args) => {
    dispatchOrder.push(args.message);
    return Promise.resolve({});
  });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  gateQueue.shift()(); // A → plan
  await tick(); await tick();
  assert.equal(dispatchOrder.length, 1, 'precondition: A 已受理');
  await rt.flat.sendMessage('B');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1201 });
  await tick(); await tick();
  assert.equal(gateCalls, 2, 'precondition: B 的查询在途（owner held）');

  const toSession = rt.flat.sendMessageToSession('chat-a', 'D');
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 2, 'precondition: D 在受理窗口内等待');

  // The subscriber throws exactly once, on the notification where D has just
  // been enqueued (at B's refusal notification the queue is still empty and
  // unaffected; after throwing, the subscriber unsubscribes, and later drain
  // surfaces proceed as usual).
  let armed = true;
  const unsubscribe = rt.flat.subscribe(function (snapshot) {
    const queued = (snapshot && snapshot.queued) || [];
    if (armed && queued.some(item => item && item.text === 'D')) {
      armed = false;
      throw new Error('subscriber boom on the requeue notify');
    }
  });

  gateQueue.shift()(); // B → auto → refused and requeued + D requeued + notify throws
  await tick(); await tick(); await tick();
  assert.equal(dispatchOrder.length, 1, '异常路径不得产生任何派发（无双重派发）');
  const viewAfterThrow = rt.view();
  assert.equal(viewAfterThrow.queued.length, 2, 'B 回队 + D 改入队均在');
  assert.equal(viewAfterThrow.queued[1].text, 'D', '改入队的是 D 本身');
  const completion = await toSession;
  assert.equal(completion.accepted, true, '直发面返回受理形状');
  // Round-33 review M1: D 已经改入队（queued[1] === D 断言在上方）——回执
  // 必须按受理收尾（ok:true）。修复前的 ok:false 是同一谎言的直发面变体：
  // 消息在队列里等待派发，回执却声称失败，调用方据此重试会造成 D 双入队。
  assert.equal(completion.completion && (await completion.completion).ok, true, '已改入队的发送按受理收尾，不得谎报失败（round-33 M1）');

  // The owner has been released by finally: the next trigger starts the queue
  // head's posture query as usual (before the fix, flushQueued yielded
  // forever at the owner guard and gateCalls froze at 2).
  await rt.flat.sendMessageToSession('chat-a', 'E');
  await tick(); await tick(); await tick();
  assert.equal(gateCalls, 3, '异常落定后 owner 必须已释放——队首 B 的新查询照常在途');
  gateQueue.shift()(); // B → plan
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B'], '队首照常按 FIFO 排水');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1202 });
  await tick(); await tick(); await tick();
  gateQueue.shift()(); // D → plan
  await tick(); await tick(); await tick();
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1203 });
  await tick(); await tick(); await tick();
  gateQueue.shift()(); // E → plan
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B', 'D', 'E'], '最终派发序严格 FIFO,队列不冻结');
  unsubscribe();
  await sendA;
});

// ── Round-32 P2: flush 入队臂 notify 抛出不得丢失队首（与 M3 入队臂对称）──
// flushQueued 入队臂次序为 shift → notify → claim，而消息回退 catch 只存在
// 于 doSendFor 链（claim 之后才创建）；notify() 刻意重抛订阅者异常
// （immediateNotify "Preserve synchronous callback error propagation"），
// 修复前异常从 flushQueued 逃逸时队首已 shift 且无任何引用——消息静默丢失
// （不派发、不回队、无通告）。修复 = shift+notify 包 try，异常时 unshift
// 回队再重抛（此点尚无受理拥有者，无需释放；fail-loud 语义不变）。触发面
// 选用 chat:mode_changed 监听（同步体直呼 flushQueued）：异常同步传播出
// rt.emit，测试用 try/catch 确定性接住，无 unhandled rejection 时序噪声。
test('web 排队受理 FIFO：flush 入队臂 notify 抛出必须把队首放回队列（round-32 P2）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  // A 直发受理（plan）；B 排队后其 flush 撞 Auto 被拒回队（对照场景），
  // 落定后 busy=false、B 在队首、无受理拥有者——mode_changed 的补排空即
  // 入队臂的确定性触发点。
  let autoNow = false;
  rt.setHandler('get_mode_state', () => Promise.resolve({ mode: autoNow ? 'auto' : 'plan', post_accept_mode: autoNow ? 'auto' : 'plan', multi_agent: false }));
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', (args) => { dispatchOrder.push(args.message); return Promise.resolve({}); });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  await sendA;
  assert.equal(rt.view().busy, true, 'precondition: A 已受理');
  await rt.flat.sendMessage('B');
  assert.equal(rt.view().queued.length, 1, 'precondition: B 排队');

  autoNow = true; // B 的 flush 撞 Auto → 拒绝回队
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1301 });
  await tick(); await tick();
  assert.equal(rt.view().queued.length, 1, 'precondition: B 被拒回队');
  assert.equal(rt.view().busy, false, 'precondition: busy 已落');
  assert.equal(dispatchOrder.length, 1, 'precondition: B 未被派发');

  let armed = true;
  const unsubscribe = rt.flat.subscribe(function (snapshot) {
    const queued = (snapshot && snapshot.queued) || [];
    // 拒绝回队通知里 B 在队列（不命中）；mode_changed 触发的 flush 入队臂
    // notify 在 shift 之后——busy=false 且 B 已离队，命中并抛出。
    if (armed && snapshot && snapshot.busy === false &&
        !queued.some(item => item && item.text === 'B')) {
      armed = false;
      throw new Error('subscriber boom on the flush-entry notify');
    }
  });

  autoNow = false; // 让位后若重排，B 可正常受理（恢复阶段用）
  // Round-33 review M1 (family): the mode_changed arm is a background
  // auto-unlock drain with no receipt of its own — its rethrow is contained
  // at the call site (the entry arm still parks B first), so the emit no
  // longer escapes and the handler's trailing notify still converges the
  // render. The direct flushQueued contract (park, then rethrow) is pinned
  // separately and unchanged.
  let caught = null;
  try {
    rt.emit('chat:mode_changed', { session_id: 'chat-a', mode: 'plan' });
  } catch (error) {
    caught = error;
  }
  await tick(); await tick();
  unsubscribe();

  assert.equal(caught, null, 'mode_changed 臂的补排空重抛就地收容（入队臂 park 后重抛的 fail-loud 契约由直接 flushQueued 调用钉单独持有）');
  const viewAfterThrow = rt.view();
  assert.equal(viewAfterThrow.queued.length, 1,
    '队首 B 必须被 flush 入队臂放回队列（修复前：已 shift 且无引用，静默丢失）');
  assert.equal(viewAfterThrow.queued[0].text, 'B', '回队的是 B 本身');
  assert.equal(dispatchOrder.length, 1, '异常路径不得产生任何派发');

  // 机器未冻结：再次 mode_changed 触发补排空，B 照常起姿态查询并 FIFO 派发
  // （受理拥有者未泄漏——异常点在 claim 之前）。
  rt.emit('chat:mode_changed', { session_id: 'chat-a', mode: 'plan' });
  await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B'], 'B 照常 FIFO 派发');
  assert.equal(rt.view().queued.length, 0, '队列不冻结');
  await tick(); await tick();
});


// ── Round-33 review M1: 队列臂在订阅者异常下必须把已入队发送按受理收尾 ──
// sendMessage 队列臂先 queuePrepared（chip 已入队）再补排空。修复前，订阅者
// 异常从 queuePrepared 的 notify 或补排空的入队臂逃出，把已入队发送谎报为
// 失败——composer 的 catch 会还原刚入队的文本，而队列中的副本照常在后续触发
// 派发，必然重复用户回合（VM 在修复前源上复现：rejection + 双项在队）。
// 修复 = queuePrepared 的 notify 与两处队列臂补排空就地收容。
test('web 排队受理 FIFO：队列臂在订阅者异常下必须把已入队发送按受理收尾（round-33 M1）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);
  rt.setHandler('get_mode_state', () => Promise.resolve({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false }));
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', (args) => { dispatchOrder.push(args.message); return Promise.resolve({}); });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  await sendA;
  assert.equal(rt.view().busy, true, 'precondition: A 已受理');
  await rt.flat.sendMessage('B');
  assert.equal(rt.view().queued.length, 1, 'precondition: B 排队');

  // 订阅者在 busy 期间的任何 notify 上抛错（C 的入队 chip 渲染订阅）。
  const unsubscribe = rt.flat.subscribe(function (snapshot) {
    if (snapshot && snapshot.busy === true) {
      throw new Error('subscriber boom on the queue-arm notify');
    }
  });

  let rejected = null;
  let resolved = null;
  try { resolved = await rt.flat.sendMessage('C'); } catch (error) { rejected = error; }
  unsubscribe();
  await tick(); await tick();

  assert.equal(rejected, null, '已入队发送不得拒绝（queuePrepared 与队列臂补排空均收容订阅者异常）');
  assert.equal(resolved, true, '队列臂按受理收尾返回 true');
  const viewAfter = rt.view();
  assert.deepEqual(viewAfter.queued.map(item => item.text), ['B', 'C'],
    '队列按 FIFO 同时持有 B 与 C（C 未丢失、未派发）');
  assert.equal(dispatchOrder.length, 1, 'busy 期间异常路径不得产生任何派发');

  // 订阅者恢复：A 终态排水 B，B 终态后下一触发派发 C——入队文本确实会被
  // 派出，这正是「受理不得谎报失败」的原因（composer 若还原文本会重复发送）。
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1401 });
  await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B'], 'B 在 A 终态后照常 FIFO 派发');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1402 });
  await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'B', 'C'], 'C 在下一终态后派出（入队文本必然派发）');
  assert.equal(rt.view().queued.length, 0, '队列不冻结');
  await tick(); await tick();
});

// ── Round-34 review M2: 共享体 sendMessageToSession 的两个 queued 臂是受理面 ──
// sendMessage 队列臂的收容（上一用例）只覆盖 composer 车道；共享体自己的
// sendMessageToSession（plan_stuck 补充指令 / pet 回路 / 远程控制走它）在
// 2e32c9c6c8 仍是裸 notify + 裸补排空——VM 在修复前源上复现：订阅者异常把
// 已入队发送变成失败回执（调用方按失败处理/重试 → 重复回合），或补排空
// park-and-rethrow 直接拒绝已受理发送。修复 = notify 与补排空就地收容
// （notifyContained / flushQueuedContainingThrow，与两条 lane 同族）。
// 两相位分别命中：①busy 期间 arm notify 抛出；②终态后 !isBusyFor 的就地
// 补排空在入队臂 park 后重抛（Auto 拒绝先让 M2-q 稳定在队首，触发形状与
// round-32 用例一致）。
test('web 排队受理 FIFO：sendMessageToSession 入队臂与补排空的订阅者异常不得拒绝已受理发送（round-34 M2）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  let autoNow = false;
  rt.setHandler('get_mode_state', () => Promise.resolve({ mode: autoNow ? 'auto' : 'plan', post_accept_mode: autoNow ? 'auto' : 'plan', multi_agent: false }));
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', (args) => { dispatchOrder.push(args.message); return Promise.resolve({}); });
  const sendA = rt.flat.sendMessage('A');
  await tick(); await tick();
  await sendA;
  assert.equal(rt.view().busy, true, 'precondition: A 已受理（busy 面）');

  // 相位①：busy 期间排队——arm notify（M2-q 刚入队）抛出，异常必须就地
  // 收容，调用方拿到 accepted 回执。
  const unsubscribeArm = rt.flat.subscribe(function (snapshot) {
    const queued = (snapshot && snapshot.queued) || [];
    if (snapshot && snapshot.busy === true &&
        queued.some(item => item && item.text === 'M2-q')) {
      throw new Error('subscriber boom on the sendMessageToSession arm notify');
    }
  });
  let resolved1 = null; let rejected1 = null;
  try { resolved1 = await rt.flat.sendMessageToSession('chat-a', 'M2-q'); }
  catch (error) { rejected1 = error; }
  unsubscribeArm();
  await tick(); await tick();
  assert.equal(rejected1, null, 'arm notify 抛出不得拒绝已入队发送（round-34 M2）');
  assert.equal(resolved1 && resolved1.accepted, true, '回执是受理形状（accepted）');
  assert.equal(resolved1 && resolved1.queued, true, '回执是受理形状（queued）');
  assert.deepEqual(rt.view().queued.map(item => item.text), ['M2-q'], '排队副本保留');

  // 相位②：A 终态（auto=true → M2-q 的 flush 撞 Auto 被拒回队，稳定在队首，
  // busy 落）→ !isBusyFor 时 sendMessageToSession 的就地补排空把 M2-q shift
  // 出队，入队臂 notify 抛出 → park M2-q 后重抛——重抛必须就地收容，不得
  // 把第二次已受理发送变成失败回执。
  autoNow = true;
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1501 });
  await tick(); await tick();
  assert.equal(rt.view().busy, false, 'precondition: 终态后 busy 落下');
  assert.deepEqual(rt.view().queued.map(item => item.text), ['M2-q'], 'precondition: M2-q 被 Auto 拒后回到队首');

  const unsubscribeDrain = rt.flat.subscribe(function (snapshot) {
    const queued = (snapshot && snapshot.queued) || [];
    // 仅命中补排空入队臂的 notify（shift 之后：busy=false 且 M2-q 已离队）；
    // 第二次 sendMessageToSession 的 arm notify（M2-q 仍在队）不命中。
    if (snapshot && snapshot.busy === false &&
        !queued.some(item => item && item.text === 'M2-q')) {
      throw new Error('subscriber boom on the sendMessageToSession re-drain');
    }
  });
  let resolved2 = null; let rejected2 = null;
  try { resolved2 = await rt.flat.sendMessageToSession('chat-a', 'M2-r'); }
  catch (error) { rejected2 = error; }
  unsubscribeDrain();
  await tick(); await tick();
  assert.equal(rejected2, null, '补排空的 park-and-rethrow 不得拒绝已入队发送（round-34 M2）');
  assert.equal(resolved2 && resolved2.accepted, true, '回执是受理形状（accepted）');
  assert.equal(resolved2 && resolved2.queued, true, '回执是受理形状（queued）');
  assert.deepEqual(rt.view().queued.map(item => item.text), ['M2-q', 'M2-r'],
    'M2-q 被 park 放回队首，M2-r 尾随入队（FIFO 不变）');

  // 订阅者痊愈 + Auto 恢复：两份入队文本各派发一次（这正是「受理不得谎报
  // 失败」的原因——调用方按失败重试会重复回合）。M2-q 从未开过回合（Auto
  // 拒绝），补排空用 mode_changed 直触（与 round-32 用例的恢复触发一致）；
  // M2-q 受理后的回合终态再排水 M2-r。
  autoNow = false;
  rt.emit('chat:mode_changed', { session_id: 'chat-a', mode: 'plan' });
  await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'M2-q'], 'M2-q 在痊愈后照常 FIFO 派发');
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1503 });
  await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['A', 'M2-q', 'M2-r'], 'M2-r 在下一终态后派出，各恰一次');
  assert.equal(rt.view().queued.length, 0, '队列不冻结');
  await tick(); await tick();
});

// ── Round-24 review M1: 补排空臂的重抛不得回队已终态的外层消息 ──
// flush 链 success 臂的补排空是递归 flushQueued：后继队首的入队臂在 notify
// 抛出时 park 自己再重抛（round-32 P2）。该重抛若落进外层链的 .catch，
// catch 会把外层 item——已受理且已终态——unshift 回队，下一触发重复派发
// 已完成回合（修复前队列 = [A(重派), B]）。修复 = 递归调用点就地收容重抛。
// 触发序：X 占位抬 busy → A、B 排队 → X 终态排水 A（回执在途、busy 再起）
// → A 终态（busy 落、done 触发的 flush 被在途拥有者挡回）→ A 回执落定为
// true → success 臂释放 + 补排空 → B 入队臂 notify 抛出。
test('web 排队受理 FIFO：补排空臂 notify 抛出不得回队已终态的外层消息（round-24 M1）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  let receiptResolve = null;
  let chatCalls = 0;
  rt.setHandler('get_mode_state', () => Promise.resolve({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false }));
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', () => {
    chatCalls += 1;
    dispatchOrder.push(chatCalls === 1 ? 'X' : chatCalls === 2 ? 'A' : 'B');
    if (chatCalls === 2) return new Promise(resolve => { receiptResolve = resolve; }); // A 的回执挂起
    if (chatCalls === 1) return Promise.resolve({}); // X：composer 直发，{} 回执（对齐 935 用例）
    return Promise.resolve(true); // B 的回执立即落定
  });
  const sendX = rt.flat.sendMessage('X');
  await tick(); await tick();
  assert.equal(rt.view().busy, true, 'precondition: X 已受理抬 busy');
  await rt.flat.sendMessage('A');
  await rt.flat.sendMessage('B');
  assert.equal(rt.view().queued.length, 2, 'precondition: A、B 排队');

  // X 终态 → busy 落 → done 排水队首 A：A 的受理抬回 busy，回执保持挂起。
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1501 });
  await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['X', 'A'], 'precondition: A 已被 flush 链派发、回执在途');
  assert.equal(rt.view().busy, true, 'precondition: A 受理抬回 busy');
  assert.equal(rt.view().queued.length, 1, 'precondition: B 仍在队');

  // A 的终态事件先于回执到达：busy 落，done 触发的 flush 被在途拥有者挡回。
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1502 });
  await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['X', 'A'], 'precondition: 拥有者未释放，done 触发不排水');

  let armed = true;
  const unsubscribe = rt.flat.subscribe(function (snapshot) {
    // 补排空入队臂的 notify：B 已 shift（busy=false 且队列为空）——命中即抛。
    if (armed && snapshot && snapshot.busy === false && snapshot.queued.length === 0) {
      armed = false;
      throw new Error('subscriber boom on the top-up drain entry notify');
    }
  });

  receiptResolve(true); // A 回执落定 → success 臂释放 + 补排空 → 入队臂抛出
  await tick(); await tick();
  unsubscribe();

  const viewAfterThrow = rt.view();
  assert.equal(viewAfterThrow.queued.length, 1, '只有 B 在队（修复前 A 被回队 → 长度 2）');
  assert.equal(viewAfterThrow.queued[0].text, 'B', '队列头必须是 B 本身，而非已终态的 A');
  assert.deepEqual(dispatchOrder, ['X', 'A'], '异常路径不得重复派发 A');

  // 下一触发照常排水 B（chat:mode_changed 的直呼 flush，终态已过后的确定性
  // 触发点，同 1030 用例口径），最终派发序严格 X,A,B，队列清空。
  rt.emit('chat:mode_changed', { session_id: 'chat-a', mode: 'plan' });
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['X', 'A', 'B'], '后继队首照常 FIFO 排水');
  assert.equal(rt.view().queued.length, 0, '队列清空');
  unsubscribe();
  await sendX;
});

// ── Round-24 review M1（直发孪生）：composer 直发 finally 补排空的重抛不得拒绝已受理的直发 ──
// 后端已受理的 composer 直发（doSendFor callerToken==null 路径），其 finally
// 补排空里后继队首的入队臂重抛若外泄，会把整条直发 promise 打成
// rejection——已送达的消息被谎报为失败。修复 = 同一收容。
test('web 排队受理 FIFO：直发 finally 补排空 notify 抛出不得拒绝已受理的直发（round-24 M1）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  let receiptResolve = null;
  let chatCalls = 0;
  rt.setHandler('get_mode_state', () => Promise.resolve({ mode: 'plan', post_accept_mode: 'plan', multi_agent: false }));
  const dispatchOrder = [];
  rt.setHandler('web_access_chat', () => {
    chatCalls += 1;
    dispatchOrder.push(chatCalls === 1 ? 'D' : 'B');
    if (chatCalls === 1) return new Promise(resolve => { receiptResolve = resolve; }); // composer 直发 D 回执挂起
    return Promise.resolve(true);
  });

  const sendD = rt.flat.sendMessage('D');
  await tick(); await tick();
  assert.equal(rt.view().busy, true, 'precondition: composer 直发 D 已受理、回执在途');

  await rt.flat.sendMessage('B');
  assert.equal(rt.view().queued.length, 1, 'precondition: B 排队');

  // D 的终态事件先于回执到达：busy 落，done 触发的 flush 被直发持有的拥有者挡回。
  rt.emit('chat:done', { session_id: 'chat-a', seq: 1601 });
  await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['D'], 'precondition: 仅直发 D 派发过，拥有者在途 done 触发不排水');

  let armed = true;
  const unsubscribe = rt.flat.subscribe(function (snapshot) {
    if (armed && snapshot && snapshot.busy === false && snapshot.queued.length === 0) {
      armed = false;
      throw new Error('subscriber boom on the direct finally drain entry notify');
    }
  });

  receiptResolve(true); // D 回执落定 → finally 释放 + 补排空 → 入队臂抛出
  await sendD; // 修复前 finally 重抛外泄 → 直发 promise rejection（已受理消息被谎报失败）
  await tick(); await tick();
  unsubscribe();

  const viewAfterThrow = rt.view();
  assert.equal(viewAfterThrow.queued.length, 1, '只有 B 在队');
  assert.equal(viewAfterThrow.queued[0].text, 'B', '队列头必须是 B 本身');
  assert.deepEqual(dispatchOrder, ['D'], '异常路径不得额外派发（B 未派发）');

  // 下一触发照常排水 B（chat:mode_changed 直呼 flush，同 1030 用例口径）。
  rt.emit('chat:mode_changed', { session_id: 'chat-a', mode: 'plan' });
  await tick(); await tick(); await tick();
  assert.deepEqual(dispatchOrder, ['D', 'B'], '后继队首照常 FIFO 排水');
  assert.equal(rt.view().queued.length, 0, '队列清空');
});

// ── Round-24 review P3（L12 突变缺口）：guardrail 通告 dedup 键必须含工具维度 ──
// dedup 键拓宽（去掉 tool 成分）的突变全绿——现有钉的载荷从不变化 tool_name，
// 同回合两个不同工具以同理由被拒时第二个通告被静默吞掉（可见性回归）无钉可
// 抓。本钉用同理由 + 不同工具的载荷锁键的维度：两条各自可见，同键重放去重。
test('web 守卫拒绝通告：同回合不同工具的同理由拒绝各自可见（dedup 键含工具维度，round-24 P3）', async () => {
  const rt = bootWebBridge();
  await primeSessionA(rt);

  let lastItems = [];
  const unsubscribeNotice = rt.flat.subscribe(function (snapshot) {
    if (snapshot && Array.isArray(snapshot.chatItems)) lastItems = snapshot.chatItems;
  });

  rt.emit('chat:guardrail_denied', { session_id: 'chat-a', tool_name: 'exec_shell', reason: 'session_denied' });
  await tick();
  rt.emit('chat:guardrail_denied', { session_id: 'chat-a', tool_name: 'apply_patch', reason: 'session_denied' });
  await tick();
  // 同键重复（同会话同工具同理由）必须被去重，不得再落一条。
  rt.emit('chat:guardrail_denied', { session_id: 'chat-a', tool_name: 'exec_shell', reason: 'session_denied' });
  await tick(); await tick();

  const guardrailNotices = lastItems.filter(item => item && item.type === 'system' && item.guardrailDenied);
  const shellNotices = guardrailNotices.filter(item => item.toolName === 'exec_shell');
  const patchNotices = guardrailNotices.filter(item => item.toolName === 'apply_patch');
  assert.equal(shellNotices.length, 1, 'exec_shell 拒绝恰好一条（同键重放去重生效）');
  assert.equal(patchNotices.length, 1, 'apply_patch 拒绝通告必须可见（dedup 键去掉工具维度的突变吞掉第二条即红，round-24 P3）');
  unsubscribeNotice();
});

// ── Structural pins (review 5812242993: asymmetric red arms of the direct-send fence)────────────────────────
// The direct-send fence is defense in depth: deleting either of the two
// pre-/post-hydrate checks alone does not change observable behavior (the
// later one still intercepts); the behavior surface only goes red when the
// pair is deleted together. The source pins lock in that both fence sites,
// the admission release points, and the acceptPlan/editLastTurn waits each
// exist — deleting any one goes red, and a silent one-sided disappearance is
// no longer possible.
const bridgeSource = read('bridge.js');
assert.equal(
  (bridgeSource.match(/isBusyFor\(sid\) \|\| state\.queued\.length > 0 \|\| flushAdmissionSids\.has\(sid\)/g) || []).length,
  2,
  '直发栅栏必须在 hydrate 前后各咨询一次受理拥有者（两处,缺一即红）'
);
assert.equal(
  (bridgeSource.match(/releaseAdmission\(sid, admissionToken\)/g) || []).length,
  5,
  '受理释放点应为：flushQueued 链三处（成功臂 + 链尾兜底双臂,error 臂不得提前释放）+ acceptPlan/editLastTurn 的持有者 finally 各一处（round-20 M2）'
);
assert.equal(
  (bridgeSource.match(/await waitForAdmissionRelease\(sid\);/g) || []).length,
  4,
  '受理等待者应为：acceptPlan + editLastTurn + doSendFor 直发预留 + aux 派发（四处,缺一即红）'
);
// Round-18 (review JensenChen28 5816589125 P2): the direct-send surface
// (doSendFor) and the aux surface claim the same admission owner before the
// first await (claiming before the first await = later arrivals wait instead
// of querying in parallel), the admitted recheck yields to a requeued queue
// head, and finally releases once settled — drift at any one site goes red.
assert.equal(
  (bridgeSource.match(/ownerToken = claimAdmission\(sid\);/g) || []).length,
  2,
  '直发与 aux 面必须在首 await 前认领受理拥有者（两处,缺一即红）'
);
assert.equal(
  (bridgeSource.match(/const admissionToken = claimAdmission\(sid\);/g) || []).length,
  3,
  '受理持有者应为：flushQueued 队首派发 + acceptPlan + editLastTurn 跨门持有（round-20 M2,三处,缺一即红）'
);
assert.equal(
  (bridgeSource.match(/releaseAdmission\(sid, ownerToken\)/g) || []).length,
  2,
  '直发 finally 释放 + aux finally 释放（各一,缺一即红）'
);
assert.equal(
  (bridgeSource.match(/if \(parkedQueueHoldsPriority\(sid, admissionToken\)\) return;/g) || []).length,
  2,
  'acceptPlan 与 editLastTurn 的 admitted 复查必须各自让位被回队的队首,并携带持有 token 供触发队首前释放（round-20 M2,两处,缺一即红）'
);
// Round-20 (review JensenChen28 5821148893 P2): the post-wakeup recheck on
// the explicit surface must consult both busy and the session queue — after
// the queue head is refused and requeued, a waiter that only checks busy
// would bypass the queue head and direct-send.
assert.equal(
  (bridgeSource.match(/isBusyFor\(sid\) \|\| sidQueuedHeadHolds\(sid\)/g) || []).length,
  1,
  'doSendFor 唤醒后的复查必须覆盖 busy + 队列（缺队列臂即红）'
);
assert.equal(
  (bridgeSource.match(/releaseAdmission\(sid, admissionToken\);\s*(?:\/\/[^\n]*\n\s*)*try \{\s*flushQueued\(sid\);/g) || []).length,
  2,
  'acceptPlan/editLastTurn 的持有者 finally 必须先释放后补排空（持有窗口内的 turn 终态不再有别的触发点,缺补排空即红）;round-24 M1 起补排空必须就地收容入队臂重抛'
);
// Round-31 (review zhuowp 5854578975 P2): the direct-entry top-up — after a
// tokenless (composer / explicit-session) send settles accepted with the
// turn surface already down, doSendFor itself resumes the missed idle drain.
// The two behavior tests above pin the interleaving; this pin keeps the
// release-then-drain pair from silently disappearing (deleting the drain
// leaves the queued head parked forever on the terminal-before-receipt
// interleaving, deleting the accepted guard turns a refused/requeued settle
// into an Auto-refusal spin).
assert.equal(
  (bridgeSource.match(/directAccepted && !isBusyFor\(sid\)\) \{\s*try \{\s*flushQueued\(sid\);/g) || []).length,
  1,
  '直发受理成功落定后必须由 doSendFor 自身补排空（缺 drain 即红，终态先于回执的交错永不再触发）;round-24 M1 起 drain 重抛必须就地收容'
);
// Round-24 review M1: the flush chain's success-arm top-up drain is a
// recursive flushQueued call whose entry arm parks the head before
// rethrowing a subscriber exception. The rethrow must be contained at every
// call site. Round-24 covered the four recursive re-drain sites (flush-chain
// top-up + acceptPlan/editLastTurn finallys + the direct-send finally) — the
// flush chain's own re-queue catch unshifts the OUTER, already-terminal
// item, which would re-dispatch a completed turn (VM-reproduced). Round-33
// review M1 (VM-reproduced on the queue arms) extended containment to every
// remaining re-drain caller: both sendMessage queue arms, prioritizeQueued,
// editQueued, the chat:mode_changed Auto-unlock arm, the chat:done tail,
// parkedQueueHoldsPriority, the editLastTurnAdmitted catch arm, and the
// reconnect authority sweep — an escape there either rejects an
// already-accepted enqueue/mutation (the composer would restore the queued
// text and a re-send duplicates the turn) or aborts a multi-session sweep.
// Two further round-33 sites contain a notify (not a drain) and carry the
// "queued chip renders on the next notify" marker instead: queuePrepared
// and doSendFor's tokenless requeue arm — both push-then-notify accepted
// lanes where a subscriber exception must not reject the send.
// Round-34 review M3: 旧钉数的是收容 catch 块里的标记「注释」——突变把
// try/catch 拆掉、注释挪成尾注释后 19/19 全绿（注释计数对构造剥离免疫）。
// 改为在注释剥离后的源上按「构造」计数：catch 块直接包裹 flush 重排空 /
// 入队后 notify。共享体 sendMessageToSession 的收容（round-34 M2）在另一
// 个文件里，bridgeSource 够不到——同构造纪律单独钉 + 上方用例行为验证。
const bridgeStripped = bridgeSource
  .replace(/\/\*[\s\S]*?\*\//g, ' ')
  .replace(/\/\/[^\n]*/g, ' ');
assert.equal(
  (bridgeStripped.match(/try \{\s*flushQueued\([^;{}]{0,80}\);\s*\} catch \{/g) || []).length,
  13,
  '全部 13 处 re-drain 调用点（round-24 四处 + round-33 九处）的入队臂重抛都必须被就地 try/catch 收容——缺一即可能重派已完成回合、把已受理入队/改动谎报为失败、或中断跨会话扫描（round-24/33 M1；round-34 M3 起按构造计数，注释计数可被挪动注释伪造）'
);
assert.equal(
  (bridgeStripped.match(/try \{\s*notify\(\);\s*\} catch \{/g) || []).length,
  2,
  '两处入队后 notify（queuePrepared 与 tokenless requeue 臂）必须收容订阅者异常——已入队消息不得因渲染层异常被谎报为失败（round-33 M1；round-34 M3 起按构造计数）'
);
const sharedStripped = readSharedHelpers()
  .replace(/\/\*[\s\S]*?\*\//g, ' ')
  .replace(/\/\/[^\n]*/g, ' ');
assert.equal(
  (sharedStripped.match(/function notifyContained\(\) \{\s*try \{\s*notify\(\);\s*\} catch \{/g) || []).length,
  1,
  '共享体 notifyContained 必须以 try/catch 收容订阅者异常（round-34 M2）'
);
assert.equal(
  (sharedStripped.match(/try \{\s*flushQueued\([^;{}]{0,80}\);\s*\} catch \{/g) || []).length,
  1,
  '共享体 flushQueuedContainingThrow 必须以 try/catch 收容入队臂重抛（round-34 M2）'
);
assert.equal(
  (sharedStripped.match(/notifyContained\(\);\s*if \(!isBusyFor\(sid\)\) flushQueuedContainingThrow\(sid\);\s*return \{ accepted: true, queued: true \};/g) || []).length,
  2,
  'sendMessageToSession 的两个 queued 臂都必须是 notify 收容 + 补排空收容 + accepted 回执（round-34 M2，两臂缺一即红）'
);
assert.equal(
  (bridgeSource.match(/releaseAdmission\(sid, admissionToken\);\s*if \(accepted === true && !isBusyFor\(sid\)\) \{[\s\S]{0,900}?try \{\s*flushQueued\(sid\);/g) || []).length,
  1,
  'flush 链 success 臂的补排空必须保留 accepted + 非 busy 守卫且重抛被收容（改回裸调用即红，round-24 M1）'
);

console.log('web_queue_admission_fifo: ok');
