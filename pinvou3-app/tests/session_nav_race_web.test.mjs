/**
 * web 桥（platform/web/bridge.js）会话导航竞态回归测试（PR #257 三审）：
 * ensureSession / archiveSession 的「null → null」导航窗口——再进草稿时
 * activeSessionId 保持 null 但 sessionSwitchRequestToken 已前移，仅判
 * activeSessionId 拦不住在途异步操作劫持新草稿。
 *
 * tauri 侧由 session_nav_race.test.mjs 覆盖；web 桥是独立文本镜像，单独
 * 锁定防止未来只同步一侧时漏改守卫。启动方式复用
 * memory_personas_race_web.test.mjs：vm 整体装载 web 桥 + domain-adapter，
 * invoke 注入 per-command deferred。ensureSession 不在公开 API 面，经
 * personas.equipPersona（草稿加卡 → lazy 物化链）驱动，与生产入口一致。
 *
 * window 必须提供真实配对的 add/removeEventListener：main #315 起
 * loadSessionForClient 先过 waitForWebInvokeCapabilities 门（等待期间注册
 * pinvou:web-capabilities / pinvou:web-connection 监听，落定时移除），空实现
 * 会在 finish 处炸出 removeEventListener is not a function。能力就绪默认
 * 开（对齐 scheduled_tasks_unit.test.js 的 webCapabilitiesReady 默认值），
 * 分块下载路径确定性直行、不进 10s 等待。
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import './helpers/i18n-all.js';
import * as modelRecovery from '../src/features/conversation/model-recovery.js';

const webBridgeRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..', 'src', 'platform', 'web');
const read = relativePath => fs.readFileSync(path.join(webBridgeRoot, relativePath), 'utf8');
// bridge.js delegates shared helpers to window.PinvouBridgeShared (index.html loads the
// shared payload before both bridges); VM harnesses must do the same first.
const readSharedHelpers = () => fs.readFileSync(path.join(webBridgeRoot, '..', '..', 'shared', 'bridge-shared-helpers.js'), 'utf8');
// rerenderFromMessages 的信封判定经 window.PinvouBridgeMessages（同样先于桥加载）。
const readSharedMessages = () => fs.readFileSync(path.join(webBridgeRoot, '..', '..', 'shared', 'bridge-messages.js'), 'utf8');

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
  const handlers = {};
  const listeners = {};
  const windowListeners = {};
  const deferreds = {};
  // main #159 起 web 桥按平台分流命令名（IS_WEB ? "web_access_xxx" : "xxx"）。
  // 测试用例以桌面命令名登记 deferred，这里归一两种名字，两侧语义等价。
  const commandAliases = {
    web_access_list_sessions: 'list_sessions',
    web_access_create_session: 'create_session',
    web_access_load_session_chunk: 'load_session_chunk',
  };
  const resolveCommand = name => commandAliases[name] || name;
  const windowObject = {
    PinvouPlatform: {
      kind: 'web',
      isWeb: true,
      capabilities: {},
      can: () => false,
      canInvoke: () => false,
      areInvokeCapabilitiesReady: () => true,
    },
    __TAURI__: {
      core: { invoke: (name, args) => {
        // 归一名与原始名都查：用例登记 deferred 时两种名字混用
        //（create 用 web_access_* 全名，list_sessions 用桌面短名）。
        const command = resolveCommand(name);
        if (handlers[command]) return handlers[command](args);
        if (handlers[name]) return handlers[name](args);
        const d = deferreds[command] || deferreds[name];
        if (d && d.promise) return d.promise;
        return Promise.resolve(null);
      } },
      event: { listen: async (name, fn) => { (listeners[name] = listeners[name] || []).push(fn); return function () {}; } },
      dialog: { open: async () => null },
    },
    location: { search: '', href: 'https://example.test/pinvou3/remote/' },
    localStorage,
    crypto: { randomUUID: () => '00000000-0000-4000-8000-000000000000' },
    performance: { now: () => 0 },
    // 分块 transcript 下载用（loadSessionForClient → window.atob）。
    atob: value => Buffer.from(String(value), 'base64').toString('binary'),
    btoa: value => Buffer.from(String(value), 'binary').toString('base64'),
    // 配对的真实监听器行为（非空实现）：#315 的能力等待门依赖
    // addEventListener 注册 / removeEventListener 成对移除。
    addEventListener(name, listener) {
      (windowListeners[name] = windowListeners[name] || []).push(listener);
    },
    removeEventListener(name, listener) {
      windowListeners[name] = (windowListeners[name] || [])
        .filter(candidate => candidate !== listener);
    },
    dispatchEvent(event) {
      [...(windowListeners[event.type] || [])].forEach(listener => listener(event));
      return true;
    },
    setTimeout,
    clearTimeout,
  };
  const context = vm.createContext({
    PinvouModelRecovery: modelRecovery,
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
  vm.runInContext(readSharedMessages(), context, { filename: 'shared/bridge-messages.js' });
  // A11-3: inject the test hooks into the LAST `window.TauriBridge = {` site
  // only. bridge.js also builds a minimal pet-window bridge (available:false)
  // on an early-return branch declared BEFORE `const state`, so the previous
  // blanket replaceAll armed a TDZ ReferenceError there for any future
  // pet-window boot through this harness; the pet branch must stay untouched.
  const rawBridgeSource = read('bridge.js');
  const exposeAnchor = 'window.TauriBridge = {';
  const exposeAt = rawBridgeSource.lastIndexOf(exposeAnchor);
  assert.ok(exposeAt !== -1, 'web bridge.js must expose window.TauriBridge');
  const bridgeSource = (rawBridgeSource.slice(0, exposeAt)
    + `${exposeAnchor} __testState: state,`
    + rawBridgeSource.slice(exposeAt + exposeAnchor.length))
    .replace('\n  window.TauriBridge = { __testState: state,', '\n  window.TauriBridge = { __testState: state, __testSessionStates: sessionStates, __testReconcileRemoteTurn: reconcileRemoteTurn,');
  vm.runInContext(bridgeSource, context, { filename: 'platform/web/bridge.js' });
  const flat = windowObject.TauriBridge;
  const rawTestState = flat.__testState;
  assert.equal(typeof flat.getState, 'function', 'Web transport must expose its private flat state');
  vm.runInContext(read('bridge/domain-adapter.js'), context, { filename: 'platform/web/bridge/domain-adapter.js' });
  const api = windowObject.TauriBridge;
  return {
    flat,
    testState: rawTestState,
    sessionStates: flat.__testSessionStates,
    reconcileRemoteTurn: flat.__testReconcileRemoteTurn,
    view() { return flat.getState(); },
    leave() { flat.createNewSession(); }, // enterDraft：activeSessionId → null，零 invoke
    defer(name) {
      const d = {};
      d.promise = new Promise((resolve, reject) => { d.resolve = resolve; d.reject = reject; });
      deferreds[name] = d;
      return d;
    },
    setHandler(name, fn) { handlers[name] = fn; },
    emit(name, payload) { (listeners[name] || []).forEach(fn => fn({ event: name, payload })); },
    fireWindow(type, detail) { windowObject.dispatchEvent({ type, detail }); },
    personas: api.personas,
    sessions: api.sessions,
    interaction: api.interaction,
  };
}

// 一次性回传完整 transcript JSON 的分块下载应答（web 权威加载的唯一通道）。
function chunkResponse(saved) {
  const encoded = Buffer.from(JSON.stringify(saved), 'utf8');
  return {
    offset: 0, total: encoded.length, download_id: 'dl-test',
    data_base64: encoded.toString('base64'), eof: true,
  };
}

function childRecoveryPayload(sessionId, state = 'waiting') {
  return {
    session_id: sessionId,
    error: 'Rate limit exceeded: model recovery state changed',
    model_recovery: { agent_id: 'child', operation_id: 'recovery-1', state, attempt: 1, max_attempts: 3 },
  };
}

function savedWithParentTurn(id) {
  return chunkResponse({
    metadata: { id, title: id }, artifacts: [], transcript_revision: 'fixture-revision',
    messages: [{ role: 'user', content: [{ type: 'text', text: 'Durable parent turn' }] }],
  });
}

test('Web navigation retains only the live child receipt during remote terminal reconciliation', { timeout: 3000 }, async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  assert.equal(await rt.sessions.switchToSession('parent'), true);
  assert.equal(await rt.sessions.switchToSession('other'), true);
  rt.emit('chat:transient_error', childRecoveryPayload('parent'));
  assert.equal(rt.view().chatItems.some(item => item.modelRecovery), false);
  let beginReconcile;
  const reconcileStarted = new Promise(resolve => { beginReconcile = resolve; });
  let releaseReconcile;
  const pendingReconcile = new Promise(resolve => { releaseReconcile = resolve; });
  let parentLoads = 0;
  rt.setHandler('web_access_load_session_chunk', ({ id }) => {
    if (id === 'parent' && ++parentLoads === 1) {
      beginReconcile();
      return pendingReconcile;
    }
    return savedWithParentTurn(id);
  });
  try {
    rt.emit('chat:done', { session_id: 'parent', status: 'completed' });
    await reconcileStarted;
    assert.equal(await rt.sessions.switchToSession('parent'), true);
    assert.equal(parentLoads, 2);
    assert.equal(rt.view().busy, false);
    assert.equal(rt.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting').length, 1);
  } finally {
    releaseReconcile(savedWithParentTurn('parent'));
  }
});

test('Web routes late child recovery to an unopened session without claiming a foreground turn', async () => {
  const rt = bootWebBridge();
  // sendMessage passes the posture admission gate: resolve a non-Auto posture
  // (this scenario exercises recovery routing, not the gate; fail-closed
  // refuses the turn when the lookup resolves null).
  rt.setHandler('get_mode_state', async () => ({ mode: 'plan' }));
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  assert.equal(await rt.sessions.switchToSession('other'), true);
  rt.emit('chat:transient_error', childRecoveryPayload('parent'));
  assert.equal(rt.view().chatItems.some(item => item.modelRecovery), false);
  assert.equal(await rt.sessions.switchToSession('parent'), true);
  assert.equal(rt.view().busy, false);
  assert.equal(rt.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting').length, 1);
  rt.emit('chat:transient_error', childRecoveryPayload('parent', 'recovered'));
  assert.equal(rt.view().busy, false);
  assert.equal(rt.view().chatItems.some(item => item.modelRecovery && !item.legacyConversationOnly), false);
  await rt.flat.sendMessage('New foreground turn');
  assert.equal(rt.view().queued.length, 0);
});

test('Web recovery terminal settles the foreground notice without settling a live child', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  await rt.sessions.switchToSession('parent');
  const foreground = childRecoveryPayload('parent');
  foreground.model_recovery = {
    state: 'waiting', operation_id: 'foreground', attempt: 1, max_attempts: 3,
  };
  rt.emit('chat:transient_error', foreground);
  rt.emit('chat:transient_error', childRecoveryPayload('parent'));
  const notice = rt.view().chatItems.find(item => item.modelRecovery?.operation_id === 'foreground');
  assert.equal(notice?.modelRecovery.state, 'waiting');

  rt.emit('chat:done', { session_id: 'parent', status: 'completed' });
  // Inspect the synchronous terminal before asynchronous authority hydration
  // replaces the view; hiding a generic error is not recovery settlement.
  const settled = rt.view().chatItems.find(item => item.modelRecovery?.operation_id === 'foreground');
  assert.equal(settled?.modelRecovery.state, 'recovered');
  assert.equal(settled.legacyConversationOnly, true);
  assert.equal(rt.view().chatItems.filter(modelRecovery.isActiveChildRecoveryNotice).length, 1);
});

test('Web recovery send retains a waiting child and removes a settled child notice', async () => {
  const rt = bootWebBridge();
  // Posture admission gate (see the late-child-recovery test above): a
  // resolvable non-Auto posture admits the turn; unhandled invokes resolve
  // null and the fail-closed gate would refuse it.
  rt.setHandler('get_mode_state', async () => ({ mode: 'plan' }));
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  await rt.sessions.switchToSession('parent');
  rt.emit('chat:transient_error', childRecoveryPayload('parent'));
  const settled = childRecoveryPayload('parent', 'stopped');
  settled.model_recovery = { ...settled.model_recovery, agent_id: 'settled', operation_id: 'old' };
  rt.emit('chat:transient_error', settled);
  assert.equal(rt.view().chatItems.filter(item => item.modelRecovery).length, 2);
  try {
    assert.equal(await rt.flat.sendMessage('New foreground turn'), true);
    assert.equal(rt.view().chatItems.filter(modelRecovery.isActiveChildRecoveryNotice).length, 1);
    assert.equal(rt.view().chatItems.some(item => item.modelRecovery?.agent_id === 'settled'), false);
  } finally {
    rt.emit('chat:done', { session_id: 'parent', status: 'completed' });
  }
});

for (const operation of ['append', 'edit_last']) {
  test(`Web recovery remote ${operation} retains a waiting child receipt`, async () => {
    const rt = bootWebBridge();
    rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
    await rt.sessions.switchToSession('parent');
    rt.emit('chat:transient_error', childRecoveryPayload('parent'));
    assert.ok(rt.view().chatItems.some(item => item.type === 'user' && item.text === 'Durable parent turn'));
    try {
      rt.emit('chat:user_message', {
        session_id: 'parent', content: 'Remote replacement', operation,
        base_transcript_revision: 'fixture-revision',
      });
      assert.equal(rt.view().chatItems.filter(modelRecovery.isActiveChildRecoveryNotice).length, 1);
      assert.ok(rt.view().chatItems.some(item =>
        item.type === 'user' && item.text === 'Remote replacement'));
      assert.equal(rt.view().chatItems.some(item =>
        item.type === 'user' && item.text === 'Durable parent turn'), operation === 'append');
    } finally {
      rt.emit('chat:done', { session_id: 'parent', status: 'completed' });
    }
  });
}

test('Web recovery rejected edit retains new child receipts without resurrecting a recovered one', async () => {
  const rt = bootWebBridge();
  // editLastTurn/sendMessage both pass the posture admission gate: resolve a
  // non-Auto posture (see the late-child-recovery test above).
  rt.setHandler('get_mode_state', async () => ({ mode: 'plan' }));
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  await rt.sessions.switchToSession('parent');
  rt.emit('chat:transient_error', childRecoveryPayload('parent'));
  const edit = rt.defer('edit_last_turn');
  const result = rt.interaction.editLastTurn('Replacement');
  // The posture gate resolves get_mode_state before admission raises busy;
  // let that async lookup settle before asserting the busy latch.
  await new Promise((resolve) => { setImmediate(resolve); });
  try {
    assert.equal(rt.view().busy, true);
    assert.equal(rt.view().chatItems.filter(modelRecovery.isActiveChildRecoveryNotice).length, 1);
    rt.emit('chat:transient_error', childRecoveryPayload('parent', 'recovered'));
    const next = childRecoveryPayload('parent');
    next.model_recovery = { ...next.model_recovery, agent_id: 'child-b', operation_id: 'new' };
    rt.emit('chat:transient_error', next);
  } finally {
    edit.reject(new Error('edit rejected'));
    await result;
  }
  const restored = rt.view();
  assert.equal(restored.busy, false);
  assert.equal(restored.thinking.active, false);
  assert.ok(restored.messages.some(message => message.role === 'user' &&
    message.content?.some(block => block.text === 'Durable parent turn')));
  assert.equal(restored.messages.some(message => message.role === 'user' &&
    message.content?.some(block => block.text === 'Replacement')), false);
  const waiting = rt.view().chatItems.filter(modelRecovery.isActiveChildRecoveryNotice);
  assert.equal(waiting.length, 1);
  assert.equal(waiting[0].modelRecovery.agent_id, 'child-b');
  assert.equal(rt.view().chatItems.find(item => item.modelRecovery?.agent_id === 'child')?.legacyConversationOnly, true);
  try {
    assert.equal(await rt.flat.sendMessage('Continue after the rejected edit'), true);
    const continued = rt.view().chatItems.filter(modelRecovery.isActiveChildRecoveryNotice);
    assert.equal(continued.length, 1);
    assert.equal(continued[0].modelRecovery.agent_id, 'child-b');
  } finally {
    rt.emit('chat:done', { session_id: 'parent', status: 'completed' });
  }
});

test('Web recovery slow disk hydration retains the cached child notice of a terminal run', async () => {
  const rt = bootWebBridge();
  let durableLoads = 0;
  rt.setHandler('web_access_load_session_chunk', ({ id }) => {
    durableLoads += 1;
    return savedWithParentTurn(id);
  });
  const childReceipt = childRecoveryPayload('scheduled-child').model_recovery;
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'agent:child', event: 'model_recovery', timestamp: Date.now() - 1000,
      ts: new Date(Date.now() - 1000).toISOString(), model_recovery: childReceipt },
  ]);
  await rt.sessions.switchToSession('scheduled-child');
  rt.emit('chat:transient_error', childRecoveryPayload('scheduled-child'));
  await rt.sessions.switchToSession('other');
  const before = durableLoads;
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'scheduled-child', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  assert.ok(durableLoads > before, 'terminal reopening must really take the disk path');
  assert.equal(rt.view().chatItems.filter(modelRecovery.isActiveChildRecoveryNotice).length, 1);
});

test('Web recovery bridge records foreground model_recovery rows with ts and skips child receipts', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  await rt.sessions.switchToSession('parent');
  rt.emit('chat:turn_started', { session_id: 'parent' });
  const receipt = {
    state: 'waiting', operation_id: 'web-fg-operation', attempt: 2, max_attempts: 20,
    next_retry_at_ms: 1900000000000,
  };
  rt.emit('chat:transient_error', {
    session_id: 'parent', error: 'Rate limit exceeded: fixture', model_recovery: receipt,
  });
  const recorded = rt.view().turnTimeline.find(event => event.event === 'model_recovery');
  assert.ok(recorded, 'foreground recovery event must be recorded on the turn timeline');
  assert.equal(recorded.model_recovery.operation_id, 'web-fg-operation');
  assert.equal(recorded.ts, new Date(recorded.timestamp).toISOString());
  const timelineLength = rt.view().turnTimeline.length;
  rt.emit('chat:transient_error', childRecoveryPayload('parent'));
  assert.equal(rt.view().turnTimeline.length, timelineLength,
    'child recovery must not be recorded on the foreground timeline');
  rt.emit('chat:done', { session_id: 'parent', status: 'completed' });
});

test('Web recovery slow disk hydration retains cached foreground waiting when disk timeline leaves it open', async () => {
  const rt = bootWebBridge();
  let durableLoads = 0;
  const t0 = Date.now() - 60_000;
  const receipt = {
    state: 'waiting', operation_id: 'fg-cached', attempt: 2, max_attempts: 20,
    next_retry_at_ms: t0 + 120_000,
  };
  rt.setHandler('web_access_load_session_chunk', ({ id }) => {
    durableLoads += 1;
    return savedWithParentTurn(id);
  });
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn-open-disk', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn-open-disk', event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
  ]);
  await rt.sessions.switchToSession('scheduled-foreground');
  rt.emit('chat:transient_error', {
    session_id: 'scheduled-foreground',
    error: 'Rate limit exceeded: fixture',
    model_recovery: receipt,
  });
  await rt.sessions.switchToSession('other');
  const before = durableLoads;
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'scheduled-foreground', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  assert.ok(durableLoads > before, 'reopening must take the slow disk path');
  const kept = rt.view().chatItems.filter(item => item.modelRecovery?.operation_id === 'fg-cached');
  assert.equal(kept.length, 1, 'cached restore keeps foreground waiting notice still open in disk timeline');
  assert.equal(kept[0].modelRecovery.state, 'waiting');
});

test('Web recovery slow disk hydration drops stale cached foreground waiting closed on disk', async () => {
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  const receipt = {
    state: 'waiting', operation_id: 'fg-cached-closed', attempt: 2, max_attempts: 20,
    next_retry_at_ms: t0 + 120_000,
  };
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn-closed-disk', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn-closed-disk', event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
    { turn_id: 'turn-closed-disk', event: 'model_recovery', timestamp: t0 + 20,
      model_recovery: { ...receipt, state: 'stopped', next_retry_at_ms: null } },
    { turn_id: 'turn-closed-disk', event: 'assistant_done', timestamp: t0 + 30, status: 'completed', error: null },
  ]);
  await rt.sessions.switchToSession('scheduled-foreground-closed');
  rt.emit('chat:transient_error', {
    session_id: 'scheduled-foreground-closed',
    error: 'Rate limit exceeded: fixture',
    model_recovery: receipt,
  });
  await rt.sessions.switchToSession('other');
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'scheduled-foreground-closed', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  assert.equal(rt.view().chatItems.filter(item => item.modelRecovery?.operation_id === 'fg-cached-closed').length, 0,
    'stale cached foreground waiting must not survive when disk timeline already closed it');
});

// Behavior-neutrality control (round-10 fix wave): the shared
// dedupeCachedAndPersistedRecoveryNotices gained a totality guard that skips
// null/non-object persisted entries before the scan and pushes truthy items
// only (they used to fall through the duplicateAt<0 push into the combined
// list). Today's callers cannot produce such entries, so no observable edge
// changed: the dedupe fixtures below keep their exact inputs and expectations
// and must stay green unchanged.
test('Web cold reopen dedupe keeps the newer persisted attempt of an op-less wait', async () => {
  // Attempt progression mirror of the tauri sessions fixture: the cached
  // attempt-1 card and the persisted attempt-2 reconstruction share no
  // operation_id and live in different turn-id namespaces; the shared
  // dedupe must keep exactly the newer persisted copy when the deadline
  // moved forward monotonically (retry backoff strictly advances the
  // absolute retry time), otherwise both render side by side.
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn-web-progress', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn-web-progress', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 180_000 } },
  ]);
  await rt.sessions.switchToSession('scheduled-web-progress');
  rt.emit('chat:transient_error', {
    session_id: 'scheduled-web-progress',
    error: 'Rate limit exceeded: fixture',
    model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 120_000 },
  });
  await rt.sessions.switchToSession('other');
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'scheduled-web-progress', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const waits = rt.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1, 'cached attempt-1 + persisted attempt-2 of the same op-less wait render once');
  assert.equal(waits[0].modelRecovery.attempt, 2, 'the newer persisted attempt wins');
  assert.ok(String(waits[0].text || '').includes('2/5'), 'attempt-2 text rendered');
});

test('Web cold reopen dedupe keeps a newer cached attempt of the same op-less wait', async () => {
  // Direction mirror of the fixture above, seeded like the tauri sessions
  // mirror: the cached attempt-2 card is continuity-compatible with the
  // persisted attempt-1 row (the persisted retry deadline is not later than
  // the cached one), so the op-less cached-wins collapse stays allowed and
  // grafts the backend turn id onto the cached copy for later closure checks.
  // An emit-then-switch shape would route the reopen through the live
  // presentation branch instead of the cached/persisted dedupe.
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn-web-cached-newer', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn-web-cached-newer', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 60_000 } },
  ]);
  await rt.sessions.switchToSession('other');
  rt.sessionStates['scheduled-web-cached-newer'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{
      id: 220, type: 'system', text: 'Model service rate limited, 2/5 attempts.', turnErrorNotice: true,
      modelRecovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 },
      recoveryTurnId: 'ui_local_cached_newer',
    }],
  };
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'scheduled-web-cached-newer', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const waits = rt.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1, 'cached attempt-2 + persisted attempt-1 of the same op-less wait render once');
  assert.equal(waits[0].modelRecovery.attempt, 2, 'the newer cached attempt wins');
  assert.equal(waits[0].recoveryTurnId, 'turn-web-cached-newer', 'surviving cached item grafts the backend recoveryTurnId');
  assert.ok(String(waits[0].text || '').includes('2/5'), 'cached attempt-2 text rendered');
});

test('Web cold reopen renders a deadline-inverted stale ceiling beside the new wait', async () => {
  // Round-5 P2-1 residual mirror of the tauri sessions fixture (probe R1)
  // through the real web cold-reopen call path: the cached 5/5 card's
  // deadline is still far in the future (force-quit mid-backoff, immediate
  // re-send) while the disk reconstruction holds the new wait's attempt-1
  // row with a near deadline. The op-less cached-wins collapse used to
  // absorb + graft + freeze the new wait at the stale ceiling; the
  // direction-aware deadline gate renders both un-grafted instead.
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn-web-new-wait', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn-web-new-wait', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 60_000 } },
  ]);
  await rt.sessions.switchToSession('other');
  rt.sessionStates['scheduled-web-stale-ceiling'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{
      id: 221, type: 'system', text: 'Model service rate limited, 5/5 attempts.', turnErrorNotice: true,
      modelRecovery: { state: 'waiting', attempt: 5, max_attempts: 5, next_retry_at_ms: t0 + 600_000 },
      recoveryTurnId: 'ui_local_stale_ceiling',
    }],
  };
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'scheduled-web-stale-ceiling', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const staleWaits = rt.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(staleWaits.length, 2, 'the stale ceiling card and the new wait render side by side');
  assert.equal(staleWaits[0].recoveryTurnId, 'ui_local_stale_ceiling', 'stale ceiling card stays un-grafted');
  assert.equal(staleWaits[1].recoveryTurnId, 'turn-web-new-wait', 'the new wait keeps its own card');
});

// ── ui_*/turn_* namespace-closure family mirrors (session_nav_race.test.mjs)
// The closure family (local ui_* recoveryTurnId resolving against a backend
// turn_* timeline) is pinned on the desktop lane only; one-sided web wiring
// drift in the args handed to the shared helpers would pass every web test.
// These mirrors exercise the same fixtures through the real web cold-reopen
// call path (chunk transcript + async timeline handler).

test('web recovery slow disk hydration resolves cached local ui_* recoveryTurnId against backend turn_* timeline', async () => {
  // Closure mirror of the desktop pin: the cached op-less card carries a
  // local ui_* recoveryTurnId while the fetched turn_* timeline already
  // closed that lineage (interrupted + assistant_done). Namespace resolution
  // must bind the local id to the backend turn so the closure consult sees
  // the settled episode and drops the stale cached card.
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  const receipt = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 };
  rt.sessionStates['scheduled-web-local-ns'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{ id: 222, type: 'system', text: 'Waiting foreground', turnErrorNotice: true,
      recoveryTurnId: 'ui_scheduled_web_1_0', modelRecovery: receipt }],
  };
  rt.setHandler('web_access_load_session_chunk', ({ id }) => emptyTranscript(id));
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn_be_namespace_web', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_be_namespace_web', event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
    { turn_id: 'turn_be_namespace_web', event: 'model_recovery', timestamp: t0 + 20,
      model_recovery: { ...receipt, state: 'interrupted', next_retry_at_ms: null } },
    { turn_id: 'turn_be_namespace_web', event: 'assistant_done', timestamp: t0 + 30, status: 'Interrupted' },
  ]);
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'scheduled-web-local-ns', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  assert.equal(rt.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting').length, 0,
    'web cached restore closure matches backend turn id despite local ui_* recoveryTurnId');
});

test('web recovery slow disk hydration keeps a cached ui_* wait while its backend turn_* lineage stays open', async () => {
  // Keep-side mirror of the desktop pin: the same namespace resolution must
  // NOT close a cached ui_* card whose backend turn_* lineage is still open
  // (a waiting receipt, no terminal) — a false closure here silently drops an
  // open wait (fail-dangerous direction). The persisted attempt-1 row dedupes
  // into the cached attempt-2 card (same op-less wait), so the survivor's
  // attempt proves the cached ui_* card itself survived, and the grafted
  // recoveryTurnId proves the binding onto the backend turn id.
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  rt.sessionStates['scheduled-web-local-ns-open'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{
      id: 223, type: 'system', text: 'Model service rate limited, 2/5 attempts.', turnErrorNotice: true,
      modelRecovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 },
      recoveryTurnId: 'ui_scheduled_web_2_0',
    }],
  };
  rt.setHandler('web_access_load_session_chunk', ({ id }) => emptyTranscript(id));
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn_be_keep_open_web', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_be_keep_open_web', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 60_000 } },
  ]);
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'scheduled-web-local-ns-open', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const waits = rt.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1, 'web cached restore keeps the op-less ui_* wait left open by the timeline');
  assert.equal(waits[0].modelRecovery.attempt, 2, 'the cached ui_* card itself survives (not just the persisted copy)');
  assert.ok(String(waits[0].text || '').includes('2/5'), 'cached attempt-2 text rendered');
  assert.equal(waits[0].recoveryTurnId, 'turn_be_keep_open_web', 'survivor resolves onto the backend turn id');
});

test('web cold reopen materializes unclosed persisted foreground waiting row', async () => {
  // Cold-materialization mirror of the desktop pin: a persisted row with NO
  // cached card at all must be rebuilt by the classic-restore branch, with
  // the backend turn id as the owning recoveryTurnId for later closure checks.
  const rt = bootWebBridge();
  const t0 = Date.now() - 60_000;
  rt.setHandler('web_access_load_session_chunk', ({ id }) => emptyTranscript(id));
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn_web_cold', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_web_cold', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 } },
  ]);
  assert.equal(await rt.flat.openScheduledRunChat({
    sessionId: 'cold-web-foreground', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const waits = rt.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1, 'web cold reopen reconstructs persisted foreground waiting');
  assert.equal(waits[0].recoveryTurnId, 'turn_web_cold');
});

test('web foreground wait resolves through a mixed numeric/string turn_id log', async () => {
  // foregroundRecoveryTurnId (bridge-shared-helpers) and its line-for-line
  // fallback in bridge-messages key the completed-turn map with
  // String(event.turn_id) — the same id convention the analyzer applies
  // (model-recovery.js applyEvent): a writer that emits one turn's user_start
  // with a string id and its assistant_done with a numeric id (hand-edited
  // session JSON, backend writer bug) must still read as ONE settled turn, so
  // the scan owns a new wait on the genuinely open turn only. The plain-object
  // map already coerces numeric keys to the same string property, so these
  // legs hold whether the keys are wrapped in String() or not; they discriminate
  // the regression class the normalization exists to keep impossible — a
  // type-sensitive map (e.g. a Map() refactor, whose get() does not coerce)
  // would misread the mixed-type settled turn as open and steal the ownership
  // (the card would bind to the settled turn, where closure consults later
  // drop it: the fail-closed silent-wait-drop direction).
  const t0 = Date.now() - 60_000;
  const foregroundPayload = (operationId) => ({
    session_id: 'mixed-turn-ids',
    error: 'Rate limit exceeded: model recovery state changed',
    model_recovery: { state: 'waiting', operation_id: operationId, attempt: 1, max_attempts: 5 },
  });
  const boot = async (timeline) => {
    const rt = bootWebBridge();
    rt.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
    rt.setHandler('get_session_timeline', async () => timeline);
    assert.equal(await rt.sessions.switchToSession('mixed-turn-ids'), true);
    return rt;
  };

  // Leg 1 — open identification: a settled numeric turn must not shadow the
  // later open turn whose id arrives as a string.
  const open = await boot([
    { turn_id: 51, event: 'user_start', timestamp: t0 },
    { turn_id: 51, event: 'assistant_done', timestamp: t0 + 10, status: 'Completed' },
    { turn_id: '52', event: 'user_start', timestamp: t0 + 20 },
  ]);
  open.emit('chat:transient_error', foregroundPayload('mixed-open'));
  const openCard = open.view().chatItems.find(item => item.modelRecovery?.operation_id === 'mixed-open');
  assert.ok(openCard, 'the open wait is not dropped');
  assert.equal(openCard.modelRecovery.state, 'waiting');
  assert.equal(openCard.recoveryTurnId, '52',
    'the wait resolves to the open string id, not the settled numeric turn');
  const openRows = open.testState.turnTimeline.filter(row => row && row.event === 'model_recovery');
  assert.equal(openRows.length, 1, 'exactly one timeline row is recorded');
  assert.equal(openRows[0].turn_id, '52', 'the recorded row carries the open turn id');

  // Leg 2 — mixed-type settlement: one turn whose user_start carries the
  // string id and whose assistant_done carries the numeric id is ONE settled
  // turn. The scan must find NO open start (a settled turn never owns a new
  // wait), so a late foreground waiting receipt is dropped without a timeline
  // row ("no owning turn, no trace to poison"). A type-sensitive map would
  // misread the string start as open and record the wait onto the settled
  // turn — the mis-ownership that reads as open lineage evidence and binds
  // later reconstruction to a turn whose closure consults drop it.
  const collision = await boot([
    { turn_id: '41', event: 'user_start', timestamp: t0 },
    { turn_id: 41, event: 'assistant_done', timestamp: t0 + 10, status: 'Completed' },
  ]);
  collision.emit('chat:transient_error', {
    session_id: 'mixed-turn-ids',
    model_recovery: { state: 'waiting', operation_id: 'mixed-collision', attempt: 1, max_attempts: 5 },
  });
  const collisionRows = collision.testState.turnTimeline.filter(row => row && row.event === 'model_recovery');
  assert.equal(collisionRows.length, 0,
    'a mixed-type settled turn reads as settled: the wait is not recorded onto it');
});

test('web session-terminal fence keeps comparing early-captured sessions past 512 entries', async () => {
  // Session-terminal fence capacity (round-35 P2-5 follow-up): the fence map
  // must stay unbounded per session. The tauri twin cleans
  // state.sessionTerminalFenceSeq on buffer capacity eviction (5efd5ce99);
  // this map deliberately does NOT mirror that cleanup: the switch compare
  // reads a missing entry as "a chat:done arrived during the load" (0 !==
  // the captured seq), and this flood removes buffers through the real
  // chat:done -> getBuffer -> touchSessionBuffer path while the target's
  // switch is parked — so any deletion of the captured session's entry (a
  // capacity cap here, or an eviction-cleanup mirror of the desktop loops)
  // silently suppresses the reconstruction of a wait no new terminal
  // settled, and scheduled runs have no later reconciliation to converge
  // the lost wait card.
  // Flood technique mirrors the web fence pins (chat:done is the only fence
  // bumper, driven through the real listener like the P2-5 race pin).
  const t0 = Date.now() - 60_000;
  const timeline = () => [
    { turn_id: 'turn_web_fence_cap', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_web_fence_cap', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 } },
  ];
  const target = 'sched-fence-cap-target';
  const open = async (rt) => {
    let releaseLoad;
    rt.setHandler('web_access_load_session_chunk', ({ id }) =>
      new Promise(resolve => { releaseLoad = () => resolve(emptyTranscript(id)); }));
    rt.setHandler('get_session_timeline', async () => timeline());
    const opening = rt.flat.openScheduledRunChat({
      sessionId: target, status: 'completed', automationId: 'task', runId: 'run',
    }, { id: 'task' });
    // Park inside the chunk download: the fence was captured before the fetch;
    // the compare happens after the release below.
    await new Promise(resolve => { setTimeout(resolve, 0); });
    return { opening, release: () => releaseLoad() };
  };

  // Control: the same parked load WITHOUT the flood reconstructs the wait —
  // isolates the eviction (not the parking or the pre-terminal) as the cause.
  const control = bootWebBridge();
  rt_emitTerminal(control, target); // captured seq is 1, no eviction follows
  const controlRun = await open(control);
  controlRun.release();
  assert.equal(await controlRun.opening, true);
  assert.equal(control.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting').length, 1,
    'control: a captured fence with no intervening terminal still reconstructs the wait');

  // Race-by-eviction: bump 513 OTHER sessions past the 512 cap while the
  // target switch is parked. The target holds the oldest entry, so the cap
  // evicts exactly the captured session.
  const rt = bootWebBridge();
  rt_emitTerminal(rt, target);
  const fenced = await open(rt);
  for (let i = 0; i < 513; i++) rt_emitTerminal(rt, `sched-fence-cap-flood-${i}`);
  fenced.release();
  assert.equal(await fenced.opening, true);
  const waits = rt.view().chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1,
    'a fence entry evicted by unrelated sessions must not read as a terminal arrival: the persisted wait still reconstructs');
  assert.equal(waits[0].recoveryTurnId, 'turn_web_fence_cap');
});

// One real chat:done terminal through the mounted listener (the only fence
// bumper) — sid prefixed "sched-" passes the unknown-session gate without a
// registered buffer or history entry. The harness boots without a history
// list; production state always carries the sessions array the gate reads.
function rt_emitTerminal(rt, sid) {
  rt.testState.sessions = rt.testState.sessions || [];
  rt.emit('chat:done', { session_id: sid, status: 'Completed' });
}

// ── Round-10 orphan activeTurnTimelineId window (fetch-wins switch-back) ──

test('web fetch-wins switch-back clears an orphan activeTurnTimelineId before the recovery consult', async () => {
  // Round-10 P5b mirror of the desktop session_nav_race fixture: switching
  // back to a live session whose cached buffer holds a local ui_* user_start
  // row replaces the timeline fetch-wins with the backend log, which does not
  // carry the ui_* row. loadWorkingSetFrom restored the ui_* id into
  // state.activeTurnTimelineId, and foregroundRecoveryTurnId prefers that
  // stale id over the fetched open start — a post-switch-back foreground
  // transient_error was recorded under an orphan id the timeline cannot
  // resolve. The switch must clear the id when the committed fetched timeline
  // does not carry it, so the consult falls to the fetched open start. The
  // web switch escalates hydrateLiveSession from the live buffer's
  // remoteTurnActive flag (the desktop lane passes the option explicitly).
  const t0 = Date.now() - 60_000;
  const uiId = 'ui_switch_target_1_0';
  const localTurnTimeline = [
    { turn_id: uiId, event: 'user_start', timestamp: t0, ts: new Date(t0).toISOString(), ui_turn_index: 0 },
  ];
  const receipt = {
    state: 'waiting', operation_id: 'orphan-consult', attempt: 1, max_attempts: 5,
    next_retry_at_ms: t0 + 120_000,
  };
  const rt = bootWebBridge();
  rt.testState.activeSessionId = 'other';
  rt.sessionStates['switch-target'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false }, chatItems: [],
    // Live-buffer flag: the web switch escalates hydrateLiveSession from it.
    remoteTurnActive: true,
    turnTimeline: localTurnTimeline,
    activeTurnTimelineId: uiId,
  };
  rt.setHandler('web_access_load_session_chunk', ({ id }) => emptyTranscript(id));
  // Backend timing log rebuilt in the turn_* namespace: the local ui_* row is
  // gone. (Web harness invoke does not wrap sync handler returns; keep the
  // handler async like the existing fixtures.)
  rt.setHandler('get_session_timeline', async () => [
    { turn_id: 'turn_be_switch', event: 'user_start', timestamp: t0 + 5, ts: new Date(t0 + 5).toISOString() },
  ]);
  assert.equal(await rt.sessions.switchToSession('switch-target'), true);
  assert.equal(rt.testState.turnTimeline.length, 1, 'precondition: fetch-wins committed the backend timeline');
  assert.equal(rt.testState.turnTimeline[0].turn_id, 'turn_be_switch');
  assert.equal(rt.testState.activeTurnTimelineId, null,
    'a fetched timeline that lacks the restored id must clear it before any recovery consult');
  rt.emit('chat:transient_error', {
    session_id: 'switch-target', error: 'Provider timeout: orphan consult', model_recovery: receipt,
  });
  const recorded = rt.testState.turnTimeline.filter(row => row && row.event === 'model_recovery');
  assert.equal(recorded.length, 1, 'the post-switch-back foreground receipt is recorded once');
  assert.equal(recorded[0].turn_id, 'turn_be_switch',
    'the owning turn id must be a fetched turn id, never the orphaned ui_* id');
});

test('web fetch-wins keeps a restored activeTurnTimelineId the fetched timeline still carries, and cached restore keeps it entirely', async () => {
  // Keep-side controls for the orphan-id pin above: the clear must fire ONLY
  // when the committed fetched timeline lacks the id. A fetched log that
  // still carries the ui_* row keeps the pointer, and an empty fetched log
  // is a cached restore where the pointer must survive untouched.
  const t0 = Date.now() - 60_000;
  const uiId = 'ui_switch_target_1_0';
  const localTurnTimeline = [
    { turn_id: uiId, event: 'user_start', timestamp: t0, ts: new Date(t0).toISOString(), ui_turn_index: 0 },
  ];
  const makeBuffer = () => ({
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false }, chatItems: [],
    remoteTurnActive: true,
    turnTimeline: localTurnTimeline,
    activeTurnTimelineId: uiId,
  });

  // Fetched timeline still carries the ui_* row: the pointer is kept.
  const kept = bootWebBridge();
  kept.testState.activeSessionId = 'other';
  kept.sessionStates['switch-target'] = makeBuffer();
  kept.setHandler('web_access_load_session_chunk', ({ id }) => emptyTranscript(id));
  kept.setHandler('get_session_timeline', async () => [
    localTurnTimeline[0],
    { turn_id: 'turn_be_switch', event: 'user_start', timestamp: t0 + 5, ts: new Date(t0 + 5).toISOString() },
  ]);
  assert.equal(await kept.sessions.switchToSession('switch-target'), true);
  assert.equal(kept.testState.activeTurnTimelineId, uiId,
    'a fetched timeline that carries the restored id keeps the pointer');

  // Fetched timeline empty: cached restore keeps pointer and local rows.
  const cached = bootWebBridge();
  cached.testState.activeSessionId = 'other';
  cached.sessionStates['switch-target'] = makeBuffer();
  cached.setHandler('web_access_load_session_chunk', ({ id }) => emptyTranscript(id));
  cached.setHandler('get_session_timeline', async () => []);
  assert.equal(await cached.sessions.switchToSession('switch-target'), true);
  assert.equal(cached.testState.activeTurnTimelineId, uiId,
    'an empty fetched log is a cached restore; the pointer must survive untouched');
  assert.equal(cached.testState.turnTimeline, cached.sessionStates['switch-target'].turnTimeline,
    'cached restore commits the local timeline rows');
});

test('Web editLastTurn accepted edit drops old foreground waiting and rejected edit restores it', async () => {
  const fgReceipt = {
    state: 'waiting', operation_id: 'web-fg-edit-op', attempt: 1, max_attempts: 20,
    next_retry_at_ms: Date.now() + 60_000,
  };
  const fgItem = () => ({ id: 9001, type: 'system', turnErrorNotice: true, modelRecovery: { ...fgReceipt }, text: 'foreground waiting' });
  // agent_id 0 is a real child (String(0)) — the exact truthiness trap the
  // tauri twin documents in interaction_write_routing.test.mjs; it must stay
  // routed as a child through accepted edits, optimistic drops, and rollback.
  const childZeroItem = () => ({ id: 9002, type: 'system', turnErrorNotice: true,
    modelRecovery: { ...fgReceipt, agent_id: 0, operation_id: 'web-child-zero-op' },
    text: 'child zero waiting' });
  const activeFg = items => items.filter(item => item.modelRecovery
    && modelRecovery.recoveryAgentId(item.modelRecovery) === null
    && item.modelRecovery.state === 'waiting' && !item.legacyConversationOnly);
  const childZeroWaiting = view => view.chatItems.some(item => item.modelRecovery
    && item.modelRecovery.operation_id === 'web-child-zero-op'
    && item.modelRecovery.state === 'waiting');

  // Accepted edit: superseded foreground wait is not carried into the new turn.
  const accepted = bootWebBridge();
  let editCalls = 0;
  accepted.setHandler('get_mode_state', async () => ({ mode: 'plan' }));
  accepted.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  accepted.setHandler('edit_last_turn', async () => { editCalls += 1; return { ok: true }; });
  await accepted.sessions.switchToSession('parent');
  accepted.testState.chatItems.push(fgItem(), childZeroItem());
  assert.equal(activeFg(accepted.view().chatItems).length, 1,
    'precondition: only the foreground wait counts — agent_id 0 is a child');
  assert.ok(childZeroWaiting(accepted.view()), 'precondition: agent_id 0 child receipt present');
  await accepted.interaction.editLastTurn('Accepted replacement');
  assert.equal(editCalls, 1, 'accepted edit really invokes edit_last_turn');
  assert.equal(activeFg(accepted.view().chatItems).length, 0,
    'accepted Web editLastTurn must not carry old foreground waiting into new turn');
  assert.ok(childZeroWaiting(accepted.view()),
    'accepted edit keeps the agent_id 0 child waiting (child routing, not foreground)');

  // Rejected edit: optimistic filter drops it, rollback restores prior foreground wait.
  const rejected = bootWebBridge();
  rejected.setHandler('get_mode_state', async () => ({ mode: 'plan' }));
  rejected.setHandler('web_access_load_session_chunk', ({ id }) => savedWithParentTurn(id));
  await rejected.sessions.switchToSession('parent');
  rejected.testState.chatItems.push(fgItem(), childZeroItem());
  const edit = rejected.defer('edit_last_turn');
  const pending = rejected.interaction.editLastTurn('Rejected replacement');
  await new Promise(resolve => { setImmediate(resolve); });
  assert.equal(activeFg(rejected.view().chatItems).length, 0,
    'optimistic Web edit drops foreground wait like regular sends');
  assert.ok(childZeroWaiting(rejected.view()),
    'the optimistic drop must not eat the agent_id 0 child receipt');
  edit.reject(new Error('edit rejected'));
  await pending;
  const restored = activeFg(rejected.view().chatItems);
  assert.equal(restored.length, 1, 'rejected Web edit rollback restores prior foreground waiting');
  assert.equal(restored[0].modelRecovery.operation_id, 'web-fg-edit-op');
  assert.ok(childZeroWaiting(rejected.view()),
    'rollback keeps the agent_id 0 child waiting beside the restored foreground notice');
});

test('web cold replay preserves first duplicate tool matching and cached session navigation', async () => {
  const rt = bootWebBridge();
  const loaded = [];
  rt.setHandler('web_access_load_session_chunk', ({ id }) => {
    loaded.push(id);
    return chunkResponse({
      metadata: { id, title: id }, artifacts: [], transcript_revision: 'fixture-revision',
      messages: id === 'replay-A' ? [
        { role: 'user', content: [{ type: 'text', text: 'Restore tool history' }] },
        { role: 'assistant', content: [
          { type: 'tool_use', id: 'duplicate', name: 'Bash', input: { command: 'first' } },
          { type: 'tool_use', id: 'duplicate', name: 'Bash', input: { command: 'second' } },
          { type: 'tool_use', id: 'failure', name: 'Bash', input: { command: 'fail' } },
          { type: 'tool_use', id: 'pending', name: 'Bash', input: { command: 'pending' } },
        ] },
        { role: 'user', content: [
          { type: 'tool_result', tool_use_id: 'duplicate', content: 'complete' },
          { type: 'tool_result', tool_use_id: 'failure', content: 'failed', is_error: true },
        ] },
        { role: 'assistant', content: [{ type: 'text', text: 'Restored' }] },
      ] : [{ role: 'user', content: [{ type: 'text', text: 'Other session' }] }],
    });
  });
  assert.equal(await rt.sessions.switchToSession('replay-A'), true);
  const rows = () => Array.from(rt.view().chatItems.filter(item => item.type === 'tool'), item => ({
    command: item.args.command, output: item.output, state: item.state, success: item.success,
  }));
  const expected = [
    { command: 'first', output: 'complete', state: 'done', success: true },
    { command: 'second', output: null, state: 'pending', success: null },
    { command: 'fail', output: 'failed', state: 'failed', success: false },
    // Web's existing replay hook leaves an unresolved historical tool pending.
    { command: 'pending', output: null, state: 'pending', success: null },
  ];
  assert.deepEqual(rows(), expected);
  assert.equal(await rt.sessions.switchToSession('replay-B'), true);
  assert.equal(await rt.sessions.switchToSession('replay-A'), true);
  assert.deepEqual(rows(), expected);
  assert.deepEqual(loaded, ['replay-A', 'replay-B'], 'returning to A must use its cached buffer');
});

// 轮询至条件成立或超时（对账/物化链跨多个宏任务，不能单次 tick 断言）。
async function waitFor(predicate, label) {
  const deadline = Date.now() + 2000;
  while (Date.now() < deadline) {
    if (predicate()) return;
    await new Promise(resolve => { setTimeout(resolve, 10); });
  }
  assert.ok(predicate(), label);
}

// ── ensureSession（经 equipPersona 物化链驱动）：再进草稿不劫持 ──

test('web ensureSession：create_session 等待期间再进草稿 → 不物化、equip 放弃', async () => {
  const rt = bootWebBridge();
  const create = rt.defer('web_access_create_session');
  const equip = rt.defer('equip_persona');
  const p = rt.personas.equipPersona('persona-x'); // 草稿加卡 → ensureSession → create
  rt.leave(); // 慢 create_session 期间用户点了「新建对话」（再进草稿）
  create.resolve({ id: 'chat-new', transcript_revision: 1 });
  await new Promise(r => { setTimeout(r, 0); }); // ensureSession 返回 null → equipPersona 放弃
  const view = rt.view();
  assert.equal(view.activeSessionId, null, '不得劫持用户的新草稿');
  assert.equal(view.activePersona, null, '卡不得挂进新草稿');
  equip.resolve({ id: 'persona-x', name: 'X' }); // 后台不该有人消费；防御性 resolve 防挂起
  await p;
});

test('web ensureSession：无导航 → 正常物化（既有行为保持）', async () => {
  const rt = bootWebBridge();
  const create = rt.defer('web_access_create_session');
  const equip = rt.defer('equip_persona');
  const list = rt.defer('list_sessions');
  const rename = rt.defer('rename_session');
  const p = rt.personas.equipPersona('persona-x');
  create.resolve({ id: 'chat-ok', transcript_revision: 1 });
  await new Promise(r => { setTimeout(r, 0); });
  equip.resolve({ id: 'persona-x', name: 'X' });
  list.resolve([]);
  rename.resolve({});
  await p;
  const view = rt.view();
  assert.equal(view.activeSessionId, 'chat-ok');
  assert.equal(view.activePersona && view.activePersona.id, 'persona-x');
});

test('web ensureSession：尾部 await 期间再进草稿 → 物化中止不漂移', async () => {
  const rt = bootWebBridge();
  const create = rt.defer('web_access_create_session');
  const list = rt.defer('list_sessions'); // 挂住尾部链，制造真实 await 窗口
  const p = rt.personas.equipPersona('persona-x');
  create.resolve({ id: 'chat-tail', transcript_revision: 1 });
  await new Promise(r => { setTimeout(r, 0); }); // 物化推进到尾部 refreshHistoryList 并挂起
  rt.leave(); // 尾部 await 期间再进草稿
  list.resolve([]);
  const equip = rt.defer('equip_persona');
  await new Promise(r => { setTimeout(r, 0); }); // ensureSession 收尾返回 null → equip 放弃
  const view = rt.view();
  assert.equal(view.activeSessionId, null, '尾部窗口的再进草稿同样必须中止物化');
  equip.resolve({ id: 'persona-x', name: 'X' });
  await p;
});

// ── archiveSession：失败回滚不劫持新草稿 ──────────────────────────

// Build the scheduled-run scenario: register the task via loadScheduledTasks
// first (a prerequisite of the merge), then write sched-run-1 into recentRuns
// via loadScheduledTaskRecentRuns (a prerequisite of the scheduled branch;
// loadScheduledTaskRuns was retired from the flat facade, and the two paths
// merge identically into recentRuns), and finally activate through the
// load_session fast path.
async function primeScheduledRun(rt, sessionId) {
  const tasks = rt.defer('list_scheduled_tasks');
  const loadingTasks = rt.flat.loadScheduledTasks();
  tasks.resolve([{ id: 'task-1', name: 'T' }]);
  await loadingTasks;

  const runs = rt.defer('list_scheduled_runs');
  const loading = rt.flat.loadScheduledTaskRecentRuns();
  runs.resolve([{ id: 'run-1', automationId: 'task-1', sessionId, status: 'completed', archived: false }]);
  await loading;
  assert.ok(
    (rt.view().scheduledTaskRecentRuns || []).some(run => run && run.sessionId === sessionId),
    'precondition: sched run recorded in recent runs',
  );
  // web 版切换走分块下载：一次性回传完整 transcript JSON（eof=true）。
  const chunk = rt.defer('web_access_load_session_chunk');
  const switching = rt.flat.switchToSession(sessionId);
  const saved = { metadata: { id: sessionId, title: 'R' }, messages: [], artifacts: [], transcript_revision: 1 };
  const encoded = Buffer.from(JSON.stringify(saved), 'utf8');
  chunk.resolve({
    offset: 0, total: encoded.length, download_id: 'dl-1',
    data_base64: encoded.toString('base64'), eof: true,
  });
  await switching;
  assert.equal(rt.view().activeSessionId, sessionId, 'precondition: sched run active');
}

test('web archiveSession（普通会话）：归档失败但等待期间再进草稿 → 不回滚 active', async () => {
  const rt = bootWebBridge();
  const create = rt.defer('web_access_create_session');
  const equip = rt.defer('equip_persona');
  const list1 = rt.defer('list_sessions');
  const rename = rt.defer('rename_session');
  const priming = rt.personas.equipPersona('persona-x'); // 物化并激活 chat-a
  create.resolve({ id: 'chat-a', transcript_revision: 1 });
  await new Promise(r => { setTimeout(r, 0); });
  equip.resolve({ id: 'persona-x', name: 'X' });
  list1.resolve([{ id: 'chat-a', title: 'A', updated_at: 1 }]);
  rename.resolve({});
  await priming;
  assert.equal(rt.view().activeSessionId, 'chat-a', 'precondition: chat-a active');

  const list2 = rt.defer('list_sessions');
  const set = rt.defer('set_session_archived');
  const p = rt.sessions.archiveSession('chat-a');
  await new Promise(r => { setTimeout(r, 0); }); // 推进到 leaveSessionView 已执行
  assert.equal(rt.view().activeSessionId, null);
  rt.leave(); // 归档等待期间用户再进草稿：token 前移、active 仍为 null
  set.reject(new Error('backend down'));
  list2.resolve([]);
  assert.equal(await p, false);
  assert.equal(rt.view().activeSessionId, null, '失败回滚不得把用户拽回归档会话（劫持新草稿）');
  assert.equal(rt.view().sessions.length, 1, '会话列表仍按失败语义回滚恢复');
});

test('web archiveSession（普通会话）：归档失败且无导航 → 回滚 active（既有行为保持）', async () => {
  const rt = bootWebBridge();
  const create = rt.defer('web_access_create_session');
  const equip = rt.defer('equip_persona');
  const list1 = rt.defer('list_sessions');
  const rename = rt.defer('rename_session');
  const priming = rt.personas.equipPersona('persona-x');
  create.resolve({ id: 'chat-a', transcript_revision: 1 });
  await new Promise(r => { setTimeout(r, 0); });
  equip.resolve({ id: 'persona-x', name: 'X' });
  list1.resolve([{ id: 'chat-a', title: 'A', updated_at: 1 }]);
  rename.resolve({});
  await priming;

  const list2 = rt.defer('list_sessions');
  const set = rt.defer('set_session_archived');
  const p = rt.sessions.archiveSession('chat-a');
  await new Promise(r => { setTimeout(r, 0); });
  set.reject(new Error('backend down'));
  list2.resolve([]);
  assert.equal(await p, false);
  assert.equal(rt.view().activeSessionId, 'chat-a', '无新导航时仍应回滚恢复 active');
});

test('web archiveSession（scheduled run）：归档失败但等待期间再进草稿 → 不回滚 active/context', async () => {
  const rt = bootWebBridge();
  await primeScheduledRun(rt, 'sched-run-1');

  const list = rt.defer('list_sessions');
  const set = rt.defer('set_session_archived');
  const p = rt.sessions.archiveSession('sched-run-1');
  await new Promise(r => { setTimeout(r, 0); });
  assert.equal(rt.view().activeSessionId, null);
  rt.leave(); // 等待期间再进草稿
  set.reject(new Error('backend down'));
  list.resolve([]);
  assert.equal(await p, false);
  assert.equal(rt.view().activeSessionId, null, '失败回滚不得劫持新草稿');
});

test('web archiveSession（scheduled run）：归档失败且无导航 → active/context 成对回滚（既有行为保持）', async () => {
  const rt = bootWebBridge();
  await primeScheduledRun(rt, 'sched-run-1');

  const list = rt.defer('list_sessions');
  const set = rt.defer('set_session_archived');
  const p = rt.sessions.archiveSession('sched-run-1');
  await new Promise(r => { setTimeout(r, 0); });
  set.reject(new Error('backend down'));
  list.resolve([]);
  assert.equal(await p, false);
  assert.equal(rt.view().activeSessionId, 'sched-run-1', '无新导航时成对回滚');
});

// ── 权威重载/对账的 tauri 对齐回归（FE14 分歧修复）──────────────────

test('web 权威重载：旧 steered 消息携带的 <turn_meta> 信封必须在用户气泡中剥除', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', () => chunkResponse({
    metadata: { id: 'chat-meta', title: 'M' },
    messages: [
      { role: 'user', content: [
        { type: 'text', text: '接着刚才的方案继续' },
        // 持久化对齐前保存的会话在 steered 消息上带引擎烘焙的 turn_meta 块。
        { type: 'text', text: '<turn_meta>\n{"steer":"mid-turn"}\n</turn_meta>' },
      ] },
    ],
    artifacts: [],
    transcript_revision: 1,
  }));
  await rt.sessions.switchToSession('chat-meta');
  const bubble = rt.view().chatItems.find(item => item.type === 'user');
  assert.ok(bubble, 'precondition: hydrated user bubble');
  assert.ok(!String(bubble.text).includes('<turn_meta>'),
    `rehydrated bubble must strip engine envelopes, got: ${bubble.text}`);
  assert.ok(String(bubble.text).includes('接着刚才的方案继续'),
    'the visible text must survive the envelope strip');
});

test('web 权威对账：运行中的后台 shell 卡必须在 reconcile 后保留（tauri 对齐）', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', () => chunkResponse({
    metadata: { id: 'chat-bg', title: 'B' },
    messages: [],
    artifacts: [],
    transcript_revision: 'rev-0',
  }));
  await rt.sessions.switchToSession('chat-bg');
  // shell 轮询空转快速耗尽等待预算，避免测试尾部悬挂真实定时器。
  rt.setHandler('list_shell_tasks', () => []);
  rt.emit('chat:tool_start', {
    session_id: 'chat-bg', id: 't-1', name: 'exec_shell', args: { command: 'npm run dev' },
  });
  rt.emit('chat:tool_end', {
    session_id: 'chat-bg', id: 't-1', success: true, output: 'running',
    metadata: { task_id: 'job-1', backgrounded: true, status: 'running' },
  });
  const live = rt.view().chatItems.find(item => item.type === 'tool' && item.toolId === 't-1');
  assert.ok(live && live.background === true && live.state === 'running',
    'precondition: live running background shell card');
  // 远端回合终点 → 权威屏障；重连事件触发 reconcileRemoteTurn 权威重载。
  rt.emit('chat:done', { session_id: 'chat-bg' });
  const durableMessages = [
    { role: 'user', content: [{ type: 'text', text: '起一个 dev 服务' }] },
    { role: 'assistant', content: [
      { type: 'tool_use', id: 't-1', name: 'exec_shell', input: { command: 'npm run dev' } },
    ] },
    { role: 'user', content: [
      { type: 'tool_result', tool_use_id: 't-1', content: 'running' },
    ] },
  ];
  rt.setHandler('web_access_load_session_chunk', () => chunkResponse({
    metadata: { id: 'chat-bg', title: 'B' },
    messages: durableMessages,
    artifacts: [],
    transcript_revision: 'rev-1',
  }));
  rt.fireWindow('pinvou:web-connection', { status: 'connected' });
  // 权威重载完成的判据：messages 换成持久化终稿（含用户文本气泡）。
  // 没有它，对账失败/未运行时旧卡原样保留会让断言空转通过。
  await waitFor(() => rt.view().messages.length === 3,
    'precondition: authoritative reconcile completed (durable transcript loaded)');
  const survivor = rt.view().chatItems.find(item => item.type === 'tool' &&
    item.background === true && item.state === 'running' && item.toolId === 't-1');
  assert.ok(survivor,
    '权威重载不得丢弃仍在运行的后台 shell 卡（transcript 无 taskId/background，无法重建）');
});

test('Web reconcileRemoteTurn idle commit drops stale foreground waiting even with open local turnTimeline', async () => {
  for (const runInBackground of [false, true]) {
    const rt = bootWebBridge();
    const sid = runInBackground ? 'chat-fg-bg-reconcile' : 'chat-fg-fg-reconcile';
    const t0 = Date.now() - 60_000;
    const receipt = {
      state: 'waiting', operation_id: `fg-reconcile-${runInBackground ? 'bg' : 'fg'}`,
      attempt: 2, max_attempts: 20, next_retry_at_ms: t0 + 120_000,
    };
    rt.setHandler('web_access_load_session_chunk', () => chunkResponse({
      metadata: { id: sid, title: sid },
      messages: [
        { role: 'user', content: [{ type: 'text', text: 'Durable prompt' }] },
        { role: 'assistant', content: [{ type: 'text', text: 'Durable answer' }] },
      ],
      artifacts: [],
      transcript_revision: 'rev-closed',
    }));
    rt.setHandler('get_session_timeline', async () => []);
    assert.equal(await rt.sessions.switchToSession(sid), true);
    rt.emit('chat:turn_started', { session_id: sid });
    rt.emit('chat:transient_error', {
      session_id: sid, error: 'Rate limit exceeded: fixture', model_recovery: receipt,
    });
    assert.ok(rt.view().chatItems.some(item => item.modelRecovery?.operation_id === receipt.operation_id
      && item.modelRecovery.state === 'waiting'), 'precondition: active foreground waiting bubble');
    assert.ok(rt.view().turnTimeline.some(event => event.event === 'model_recovery'
      && event.model_recovery?.operation_id === receipt.operation_id), 'precondition: local turnTimeline holds open wait row');
    if (runInBackground) {
      assert.equal(await rt.sessions.switchToSession('chat-other'), true);
    }

    const buf = rt.sessionStates[sid];
    assert.ok(buf, 'session buffer tracked');
    // Simulate a remote-turn authority reconcile armed on a buffer whose local
    // turnTimeline still lacks the closing assistant_done row.
    buf.localTurnOwned = false;
    buf.busy = false;
    buf.remoteTurnActive = true;
    buf.remoteTerminalSeen = true;
    buf.remoteExpectedAssistantKey = '';
    buf.remoteCommittedRevision = '';

    assert.equal(await rt.reconcileRemoteTurn(sid), true, 'authoritative reconcile succeeded');
    assert.equal(buf.busy, false, 'buffer committed idle busy=false');
    assert.equal(buf.chatItems.some(item => item.modelRecovery?.operation_id === receipt.operation_id), false,
      `stale foreground waiting must not survive idle reconcile (background=${runInBackground})`);
    if (!runInBackground) {
      assert.equal(rt.view().busy, false);
      assert.equal(rt.view().chatItems.some(item => item.modelRecovery?.operation_id === receipt.operation_id), false,
        'visible active working set has no stale foreground waiting bubble');
      assert.equal(rt.view().messages.length, 2, 'durable closed transcript installed in active view');
    }
  }
});

test('web discardPlan：成功路径必须回写 planResolutionConfirmed（tauri 对齐）', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', () => chunkResponse({
    metadata: { id: 'chat-plan', title: 'P' },
    messages: [],
    artifacts: [],
    transcript_revision: 1,
  }));
  await rt.sessions.switchToSession('chat-plan');
  rt.setHandler('get_mode_state', () => ({ mode: 'plan' }));
  rt.setHandler('discard_plan', () => ({ mode: 'plan' }));
  rt.emit('chat:plan_ready', {
    session_id: 'chat-plan',
    plan_id: 'plan-ticket-1',
    mode_state: { mode: 'plan' },
    plan_snapshot: { items: [{ step: 'do it', status: 'pending' }] },
  });
  const plan = rt.view().chatItems.find(item => item.type === 'plan_card');
  assert.ok(plan && plan.cardState === 'active', 'precondition: actionable plan card');
  assert.equal(plan.planResolutionConfirmed, false, 'precondition: not yet confirmed');
  await rt.interaction.discardPlan(plan.id, plan.planId);
  await waitFor(() => {
    const card = rt.view().chatItems.find(item => item.type === 'plan_card');
    return card && card.planResolutionConfirmed === true;
  }, '成功放弃方案后必须确认卡片已决议；否则 catch 复位守卫会把已放弃卡复活为 active');
});

// ── 审批补读重放 vs turn 终态（tri-mode，评审 5768948485 P2）──────────
// bootstrap 补读快照（get_pending_approvals）与 chat:done 分属两条异步
// 通道：快照 promise 晚于终态解决时，迟到回程不得把等待通告/busy 面插回
// 已结束的会话（终态已清空后端登记表，快照只是终态前的旧状态回声，且此
// 后可能没有下一个终态来清除）。webReplayPendingApprovals 在快照发出前
// 取该会话的终态栅栏序号，回程序号已推进即整批作废（桌面
// sessions.js approvalReplayTerminalSeq 同形先例）。

function emptyTranscript(id) {
  return chunkResponse({
    metadata: { id, title: id }, messages: [], artifacts: [], transcript_revision: 1,
  });
}

test('web approval replay：终态先到、快照后到 → 整批作废（不落通告、不拉 busy）', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', () => emptyTranscript('chat-fence'));
  // 挂住补读快照，制造真实「快照在途」窗口（defer 前无 handler 注册）。
  const pendingSnapshot = rt.defer('get_pending_approvals');
  assert.equal(await rt.sessions.switchToSession('chat-fence'), true);
  // 终态先到：受理的 turn 终态推进该会话的栅栏序号（此刻快照仍在途）。
  rt.emit('chat:done', { session_id: 'chat-fence', status: 'Completed' });
  // 快照迟到回程：携带终态前登记的审批 → 必须整批作废。
  pendingSnapshot.resolve([
    { approvalId: 'ap-late', toolName: 'shell_exec', description: 'rm -rf build/' },
  ]);
  // 快照回程链是纯微任务；数个 tick 后断言稳定终态（busy 不得被拉起）。
  for (let tick = 0; tick < 4; tick++) await new Promise(r => { setTimeout(r, 0); });
  const view = rt.view();
  assert.equal(view.busy, false,
    '迟到回程的终态前快照不得把已结束的会话拉回 busy（停止键无依据复活）');
  assert.ok(!view.chatItems.some(item => item && item.webApprovalUnsupported),
    '迟到回程的终态前快照不得落等待通告（引擎登记表已被终态清空）');
});

test('web approval：chat:approval_resolved 清除等待通告并阻止晚到快照复活', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', () => emptyTranscript('chat-resolve'));
  const pendingSnapshot = rt.defer('get_pending_approvals');
  assert.equal(await rt.sessions.switchToSession('chat-resolve'), true);
  rt.emit('chat:approval_required', {
    session_id: 'chat-resolve', approval_id: 'ap-resolved', tool_name: 'shell_exec',
  });
  await waitFor(() => rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-resolved'),
    'precondition: live waiting notice landed');
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-resolve', approval_id: 'ap-resolved', decision: 'deny',
  });
  await waitFor(() => !rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-resolved'),
    'resolved event must clear the waiting notice');
  // A malformed decision after resolution is a no-op; the tombstone remains.
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-resolve', approval_id: 'ap-resolved', decision: 'not-a-decision',
  });
  pendingSnapshot.resolve([
    { approvalId: 'ap-resolved', toolName: 'shell_exec', description: 'd' },
  ]);
  for (let tick = 0; tick < 5; tick++) await new Promise(r => { setTimeout(r, 0); });
  const view = rt.view();
  assert.ok(!view.chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-resolved'),
    'a late snapshot carrying a resolved approval must not resurrect the waiting notice');
  assert.equal(view.busy, false,
    'a snapshot whose only entries are tombstoned must not re-raise busy');
  // A late live required replay for the resolved id is also tombstoned.
  rt.emit('chat:approval_required', {
    session_id: 'chat-resolve', approval_id: 'ap-resolved', tool_name: 'shell_exec',
  });
  await new Promise(r => { setTimeout(r, 0); });
  assert.ok(!rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-resolved'),
    'a late live approval_required for a resolved id must be ignored');
});

test('web approval：无效 decision/缺失 session_id 不落 tombstone 也不清除通告', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', () => emptyTranscript('chat-malformed'));
  rt.setHandler('get_pending_approvals', () => Promise.resolve([]));
  assert.equal(await rt.sessions.switchToSession('chat-malformed'), true);
  rt.emit('chat:approval_required', {
    session_id: 'chat-malformed', approval_id: 'ap-stay', tool_name: 'write_file',
  });
  await waitFor(() => rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-stay'),
    'precondition: waiting notice landed');
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-malformed', approval_id: 'ap-stay', decision: 'bogus',
  });
  rt.emit('chat:approval_resolved', {
    approval_id: 'ap-stay', decision: 'deny',
  });
  // 观察「未落 tombstone」：未公告过的新 id 经畸形/缺 session_id 决议后，
  // 后续 required 必须照常通告（若错误落了 tombstone 会被压制）。
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-malformed', approval_id: 'ap-bogus-id', decision: 'bogus',
  });
  rt.emit('chat:approval_resolved', {
    approval_id: 'ap-missing-sid', decision: 'deny',
  });
  await new Promise(r => { setTimeout(r, 0); });
  assert.ok(rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-stay'),
    'malformed/decisionless resolution must leave the waiting notice intact');
  rt.emit('chat:approval_required', {
    session_id: 'chat-malformed', approval_id: 'ap-stay', tool_name: 'write_file',
  });
  rt.emit('chat:approval_required', {
    session_id: 'chat-malformed', approval_id: 'ap-bogus-id', tool_name: 'shell_exec',
  });
  rt.emit('chat:approval_required', {
    session_id: 'chat-malformed', approval_id: 'ap-missing-sid', tool_name: 'shell_exec',
  });
  await new Promise(r => { setTimeout(r, 0); });
  assert.equal(rt.view().chatItems.filter(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-stay').length, 1,
    'the still-pending approval remains deduped after ignored malformed resolutions');
  assert.ok(rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-bogus-id'),
    'malformed decision must not tombstone the id (required still lands)');
  assert.ok(rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-missing-sid'),
    'resolution without session_id must not tombstone the id');
});

test('web approval：allow/unknown 决议同样清除等待通告并 tombstone', async () => {
  for (const decision of ['allow', 'unknown']) {
    const rt = bootWebBridge();
    rt.setHandler('web_access_load_session_chunk', () => emptyTranscript(`chat-${decision}`));
    rt.setHandler('get_pending_approvals', () => Promise.resolve([]));
    assert.equal(await rt.sessions.switchToSession(`chat-${decision}`), true);
    const approvalId = `ap-${decision}`;
    rt.emit('chat:approval_required', {
      session_id: `chat-${decision}`, approval_id: approvalId, tool_name: 'shell_exec',
    });
    await waitFor(() => rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === approvalId),
      'precondition: waiting notice landed');
    rt.emit('chat:approval_resolved', {
      session_id: `chat-${decision}`, approval_id: approvalId, decision,
    });
    await waitFor(() => !rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === approvalId),
      `${decision} resolution must clear the waiting notice`);
    rt.emit('chat:approval_required', {
      session_id: `chat-${decision}`, approval_id: approvalId, tool_name: 'shell_exec',
    });
    await new Promise(r => { setTimeout(r, 0); });
    assert.ok(!rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === approvalId),
      `${decision} resolution must tombstone the id so a late required replay is ignored`);
  }
});

test('web approval：chat:done 终态清扫移除等待通告并 tombstone', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', () => emptyTranscript('chat-term'));
  rt.setHandler('get_pending_approvals', () => Promise.resolve([]));
  assert.equal(await rt.sessions.switchToSession('chat-term'), true);
  rt.emit('chat:approval_required', {
    session_id: 'chat-term', approval_id: 'ap-term', tool_name: 'shell_exec',
  });
  await waitFor(() => rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-term'),
    'precondition: waiting notice landed');
  rt.emit('chat:done', { session_id: 'chat-term', status: 'Completed' });
  await waitFor(() => !rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-term'),
    'chat:done terminal sweep must remove the waiting approval notice');
  rt.emit('chat:approval_required', {
    session_id: 'chat-term', approval_id: 'ap-term', tool_name: 'shell_exec',
  });
  await new Promise(r => { setTimeout(r, 0); });
  assert.ok(!rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-term'),
    'terminal-swept approval id must be tombstoned against late replays');
});

test('web approval：tombstone 512 硬上界（在途窗口内全钉也截断，受影响重放窗口整体作废）', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', () => emptyTranscript('chat-cap'));
  const pending = rt.defer('get_pending_approvals');
  assert.equal(await rt.sessions.switchToSession('chat-cap'), true);
  for (let i = 0; i < 600; i++) {
    rt.emit('chat:approval_resolved', {
      session_id: 'chat-cap', approval_id: `ap-cap-${i}`, decision: 'allow',
    });
  }
  pending.resolve([
    { approvalId: 'ap-cap-0', toolName: 'shell_exec', description: 'd' },
    { approvalId: 'ap-cap-599', toolName: 'write_file', description: 'd' },
  ]);
  for (let tick = 0; tick < 5; tick++) await new Promise(r => { setTimeout(r, 0); });
  const view = rt.view();
  assert.ok(!view.chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-cap-0'),
    'evicting a pinned tombstone must invalidate the in-flight replay window: the resolved entry stays suppressed');
  assert.ok(!view.chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-cap-599'),
    'newest 512 tombstones survive the in-flight flood');
  assert.equal(view.busy, false, 'an invalidated snapshot must not restore busy');
  rt.emit('chat:approval_required', {
    session_id: 'chat-cap', approval_id: 'ap-cap-599', tool_name: 'write_file',
  });
  await new Promise(r => { setTimeout(r, 0); });
  assert.ok(!rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-cap-599'),
    'a surviving tombstone still suppresses a late live required replay');
});

test('web approval：在途快照窗口 pin 最老墓碑，关窗释放后可淘汰（trim/release）', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', ({ id }) => emptyTranscript(id));
  // 窗口外先落 511 条：ap-pin-old 最老，ap-pre-* 未钉。
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-pin', approval_id: 'ap-pin-old', decision: 'deny',
  });
  for (let i = 0; i < 510; i++) {
    rt.emit('chat:approval_resolved', {
      session_id: 'chat-pin', approval_id: `ap-pre-${i}`, decision: 'allow',
    });
  }
  const pending = rt.defer('get_pending_approvals');
  assert.equal(await rt.sessions.switchToSession('chat-pin'), true);
  // 在途窗口内重决议 old 将其转钉；填满 512 后下一条淘汰必须跳过 pinned old。
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-pin', approval_id: 'ap-pin-old', decision: 'allow',
  });
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-pin', approval_id: 'ap-window-1', decision: 'allow',
  });
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-pin', approval_id: 'ap-window-2', decision: 'allow',
  });
  pending.resolve([
    { approvalId: 'ap-pin-old', toolName: 'shell_exec', description: 'd' },
    { approvalId: 'ap-live', toolName: 'write_file', description: 'd' },
  ]);
  for (let tick = 0; tick < 5; tick++) await new Promise(r => { setTimeout(r, 0); });
  const view = rt.view();
  assert.ok(!view.chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-pin-old'),
    'pinned oldest tombstone survives the cap eviction and filters the in-flight snapshot');
  assert.ok(view.chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-live'),
    'the non-tombstoned snapshot entry still lands its waiting notice');
  assert.equal(view.busy, true, 'the live snapshot entry restores busy');
  // 窗口关闭已释放 pin；下一次插入按最老淘汰 ap-pin-old。
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-pin', approval_id: 'ap-post-window', decision: 'allow',
  });
  rt.emit('chat:approval_required', {
    session_id: 'chat-pin', approval_id: 'ap-pin-old', tool_name: 'shell_exec',
  });
  await waitFor(() => rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-pin-old'),
    'after window close releases pins, the oldest tombstone becomes evictable and re-notifies');
});

test('web approval：tombstone 按会话隔离，删除清扫只清该会话', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', ({ id }) => emptyTranscript(id));
  rt.setHandler('get_pending_approvals', () => Promise.resolve([]));
  rt.setHandler('delete_session', () => Promise.resolve({}));
  assert.equal(await rt.sessions.switchToSession('chat-a'), true);
  rt.emit('chat:approval_required', {
    session_id: 'chat-a', approval_id: 'ap-shared', tool_name: 'shell_exec',
  });
  await waitFor(() => rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-shared'),
    'precondition: chat-a notice landed');
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-a', approval_id: 'ap-shared', decision: 'deny',
  });
  await waitFor(() => !rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-shared'),
    'precondition: chat-a notice cleared');
  assert.equal(await rt.sessions.switchToSession('chat-b'), true);
  rt.emit('chat:approval_required', {
    session_id: 'chat-b', approval_id: 'ap-shared', tool_name: 'write_file',
  });
  await waitFor(() => rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-shared'),
    'same approval id in another session is not suppressed by chat-a tombstone');
  rt.emit('chat:approval_resolved', {
    session_id: 'chat-b', approval_id: 'ap-shared', decision: 'allow',
  });
  await waitFor(() => !rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-shared'),
    'precondition: chat-b resolution cleared');
  assert.equal(await rt.sessions.switchToSession('chat-a'), true);
  rt.emit('chat:approval_required', {
    session_id: 'chat-a', approval_id: 'ap-shared', tool_name: 'shell_exec',
  });
  await new Promise(r => { setTimeout(r, 0); });
  assert.ok(!rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-shared'),
    'chat-a tombstone suppresses a late replay in chat-a');
  // session:deleted sweeps only chat-a's tombstone; chat-b's stays effective.
  rt.emit('session:deleted', { id: 'chat-a' });
  await new Promise(r => { setTimeout(r, 0); });
  assert.equal(await rt.sessions.switchToSession('chat-a'), true);
  rt.emit('chat:approval_required', {
    session_id: 'chat-a', approval_id: 'ap-shared', tool_name: 'shell_exec',
  });
  await waitFor(() => rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-shared'),
    'deleting chat-a sweeps its tombstone so a fresh chat-a can notice again');
  assert.equal(await rt.sessions.switchToSession('chat-b'), true);
  rt.emit('chat:approval_required', {
    session_id: 'chat-b', approval_id: 'ap-shared', tool_name: 'write_file',
  });
  await new Promise(r => { setTimeout(r, 0); });
  assert.ok(!rt.view().chatItems.some(item => item && item.webApprovalUnsupported && item.approvalId === 'ap-shared'),
    'chat-a delete sweep must not remove chat-b tombstone');
});

test('web approval replay：正常顺序（无终态介入）保持既有补读行为', async () => {
  const rt = bootWebBridge();
  rt.setHandler('web_access_load_session_chunk', () => emptyTranscript('chat-live'));
  rt.setHandler('get_pending_approvals', () => Promise.resolve([
    { approvalId: 'ap-live', toolName: 'write_file', description: 'd' },
  ]));
  assert.equal(await rt.sessions.switchToSession('chat-live'), true);
  await waitFor(() => rt.view().chatItems.some(item => item && item.webApprovalUnsupported),
    '正常顺序的补读必须落等待通告（栅栏只拦终态后的迟到快照）');
  assert.equal(rt.view().busy, true,
    '在途审批补读必须复原 busy/remoteTurnActive 面（停止键可见）');
});
