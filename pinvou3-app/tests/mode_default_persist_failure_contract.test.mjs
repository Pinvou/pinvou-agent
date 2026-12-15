// 草稿档位默认保存失败传播（评审 JensenChen28 5780647695 + zhuowp 5780927743
// 第二条）的双桥域契约：后端 set_mode_default 持久化失败现在经 IPC 以 Err
// 返回，两座桥（tauri interaction / web bridge）的 catch 必须**保持权威态**
// （不把芯片画成 target、不把旧默认当新值收下）并落显式错误通告；成功保存
// 的对照臂维持现行为（modeDefaults 更新 + 草稿芯片画 target）。后端 Err
// 语义由 Rust 侧 set_mode_default_persist_failure_propagates_and_keeps_mirror
// 与 set_mode_default_command_propagates_persist_failure 钉住。
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const testsRoot = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.resolve(testsRoot, '..');
const readApp = (...parts) => fs.readFileSync(path.join(appRoot, ...parts), 'utf8');

// ── tauri interaction 特征运行时（chat_bound_workspace_logic 同款 vm harness）──
function loadTauriInteraction(invokeResponder) {
  const storage = new Map();
  const localStorage = {
    getItem(key) { return storage.has(key) ? storage.get(key) : null; },
    setItem(key, value) { storage.set(key, String(value)); },
    removeItem(key) { storage.delete(key); },
  };
  const root = {};
  const src = readApp('src', 'platform', 'tauri', 'bridge', 'sessions.js') + '\n' +
    readApp('src', 'platform', 'tauri', 'bridge', 'interaction.js');
  vm.runInNewContext(
    readApp('src', 'shared', 'bridge-shared-helpers.js') + '\n' + src,
    { window: root, globalThis: root, localStorage, setTimeout, clearTimeout },
  );
  // sessions 与 interaction 同 realm 同一份 state（生产 bridge.js 的组装
  // 形状）：归属契约测试必须经真实的 sessions 生命周期 setter 驱动，不得
  // 手动推进 draftEpoch 假设生命周期（JensenChen28 07:02Z spec）。
  const registry = root.__PINVOU_TAURI_BRIDGE_FEATURES__;
  const state = {
    activeSessionId: null,
    messages: [], chatItems: [], artifacts: [], queued: [],
    sessions: [], archivedSessions: [],
    scheduledTaskRecentRuns: [], scheduledTaskRuns: [],
    modeState: { mode: 'yolo', multiAgent: false },
    tokens: { input: 0, max: 32000 },
    modeDefaults: { work: 'yolo', design: 'yolo', code: null },
    modeLane: 'work',
    draftEpoch: 0,
    composerDraft: '',
    pendingDraftMultiAgent: false,
    pendingDraftMode: null,
    draftWorkspacePath: null,
    busy: false,
  };
  const calls = { invoke: [], notify: 0 };
  const api = Object.assign(registry.interaction({
    state,
    sessionStates: {},
    notify() { calls.notify += 1; },
    listen: null,
    bt(key) { return key; },
    addSystemItem(text) { state.chatItems.push({ type: 'system', text, id: 'sys-' + (state.chatItems.length + 1) }); },
    addChatItem(item) { item.id = item.id || ('item-' + (state.chatItems.length + 1)); state.chatItems.push(item); },
    addAuthoritySyncNotice() {},
    timeStr() { return ''; },
    invoke(name, args) {
      calls.invoke.push([name, args]);
      if (invokeResponder) return invokeResponder(name, args);
      if (name === 'set_mode_default') return Promise.resolve(state.modeDefaults);
      // 失败对账（评审 item 2）的权威重读：后端事实 = 当前存储的默认镜像。
      if (name === 'get_mode_defaults') return Promise.resolve(state.modeDefaults);
      return Promise.resolve({ mode: 'yolo', multi_agent: false });
    },
    runSyncOnSession(sid, fn) { fn(); },
    persistMessagesFor() {},
    resetPendingAssistant() {},
    stopThinking() {},
    rerenderFromMessages() {},
    syncModeState() { return Promise.resolve(); },
    currentDraftModeState() {
      const boundDraft = !!state.draftWorkspacePath;
      const lane = boundDraft || state.modeLane === 'code' ? 'code' : 'work';
      const d = state.modeDefaults && state.modeDefaults[lane];
      // 与两座生产桥同构（tauri bridge.js / web bridge.js）：未绑定草稿缺省
      // auto——yolo 兜底会把失败臂的显示面钉在不安全的档上。
      return { mode: d || (boundDraft ? 'plan' : 'auto'), multiAgent: false };
    },
    applyAuthoritativeModeState(sid, st) {
      state.modeState = { mode: st.mode || 'auto', multiAgent: !!st.multi_agent };
    },
    modeStateEpochs: {},
    bumpModeStateEpoch() {},
    syncActivePersona() { return Promise.resolve(); },
    syncMountedCollection() { return Promise.resolve(); },
    reconcileArtifacts() {},
    loadSessionModel() { return Promise.resolve(); },
    turnUsageDirty: {},
    basename(p) { return String(p || '').split('/').pop(); },
    isAbsPath() { return false; },
    filterSessionArtifacts(list) { return list; },
    scheduleShellPoll() {},
    userMessageDisplayText(t) { return t; },
    loadMemoryOverview() { return Promise.resolve(); },
    isScheduledRunSession(id) { return String(id || '').indexOf('sched-') === 0; },
    getBuffer() { return null; },
    flushAssistantMessageToHistory() {},
    ensureSession: async () => (state.activeSessionId || 'chat-a'),
    sendMessage: async () => {},
    reconcileRemoteTurn: async () => true,
    isBusyFor() { return false; },
    markRemoteTurn() {},
  }), { sessions: registry.sessions({
    state,
    sessionStates: {},
    notify() { calls.notify += 1; },
    listen: null,
    bt(key) { return key; },
    addSystemItem(text) { state.chatItems.push({ type: 'system', text, id: 'sys-' + (state.chatItems.length + 1) }); },
    invoke(name, args) {
      calls.invoke.push([name, args]);
      if (invokeResponder) return invokeResponder(name, args);
      if (name === 'set_mode_default') return Promise.resolve(state.modeDefaults);
      if (name === 'get_mode_defaults') return Promise.resolve(state.modeDefaults);
      return Promise.resolve({ mode: 'yolo', multi_agent: false });
    },
    currentDraftModeState() {
      const boundDraft = !!state.draftWorkspacePath;
      const lane = boundDraft || state.modeLane === 'code' ? 'code' : 'work';
      const d = state.modeDefaults && state.modeDefaults[lane];
      return { mode: d || (boundDraft ? 'plan' : 'auto'), multiAgent: false };
    },
    runSyncOnSession(sid, fn) { fn(); },
    basename(p) { return String(p || '').split('/').pop(); },
    refreshHistoryList: async () => {},
    syncModeState: async () => {},
    syncActivePersona: async () => {},
    syncMountedCollection: async () => {},
    getBuffer() { return null; },
    addChatItem(item) { item.id = item.id || ('item-' + (state.chatItems.length + 1)); state.chatItems.push(item); },
    rerenderFromMessages() {},
    scheduleShellPoll() {},
    loadSessionModel: async () => null,
    addAuthoritySyncNotice() {},
    filterSessionArtifacts(list) { return list; },
    isScheduledRunSession(id) { return String(id || '').indexOf('sched-') === 0; },
  }) });
  return {
    api, state, calls,
    invokeNames() { return calls.invoke.map(call => call[0]); },
  };
}

// ── web 桥运行时（web_accept_plan_post_accept_gate 同款 vm harness）───────
function bootWebBridge(invokeResponder) {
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
  const calls = { invoke: [] };
  const handlers = {
    web_access_list_sessions: () => Promise.resolve([{ id: 'chat-a', title: '新对话', updated_at: 1 }]),
  };
  const listeners = {};
  const windowObject = {
    PinvouPlatform: { kind: 'web', isWeb: true, capabilities: {}, can: () => false, canInvoke: () => false },
    __TAURI__: {
      core: { invoke: (name, args) => {
        calls.invoke.push(name);
        if (invokeResponder) return invokeResponder(name, args);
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
  vm.runInContext(readApp('src', 'shared', 'bridge-shared-helpers.js'), context, { filename: 'shared/bridge-shared-helpers.js' });
  vm.runInContext(readApp('src', 'platform', 'web', 'bridge.js'), context, { filename: 'platform/web/bridge.js' });
  const flat = windowObject.TauriBridge;
  assert.equal(typeof flat.getState, 'function', 'Web transport must expose its private flat state');
  vm.runInContext(readApp('src', 'platform', 'web', 'bridge', 'domain-adapter.js'), context, { filename: 'platform/web/bridge/domain-adapter.js' });
  return { flat, calls, view() { return flat.getState(); } };
}

const PERSIST_ERROR = new Error('save settings failed: settings.json is a directory');

test('tauri: set_mode_default 持久化失败 → setDraftMode 保持权威态并显式报错', async () => {
  const rt = loadTauriInteraction((name) => {
    if (name === 'set_mode_default') return Promise.reject(PERSIST_ERROR);
    // 失败对账（评审 item 2）的权威重读：单次失败时后端事实 = 旧默认，
    // 重读收敛到同一值（显示面不变——本用例的断言口径）。
    if (name === 'get_mode_defaults') return Promise.resolve(rt.state.modeDefaults);
    return Promise.resolve({ mode: 'yolo', multi_agent: false });
  });
  const beforeDefaults = JSON.stringify(rt.state.modeDefaults);
  await rt.api.setDraftMode('auto');
  assert.equal(JSON.stringify(rt.state.modeDefaults), beforeDefaults,
    '保存失败不得把（旧/空）默认当成功收下：modeDefaults 不变（失败对账读回同一权威值）');
  assert.equal(rt.state.modeState.mode, 'yolo',
    '草稿芯片不得画成 target：失败保持权威态（不切到 auto）');
  assert.equal(rt.state.pendingDraftMode, null, '失败不得暂存显式选择');
  const sys = rt.state.chatItems.filter(item => item.type === 'system');
  assert.ok(sys.some(item => String(item.text).includes('switchModeFailed')),
    '失败必须落显式错误通告');
  assert.ok(rt.invokeNames().includes('set_mode_default'));
});

test('tauri: set_mode_default 成功 → modeDefaults 更新且草稿芯片画 target（对照）', async () => {
  const rt = loadTauriInteraction((name) => {
    if (name === 'set_mode_default') return Promise.resolve({ work: 'auto', code: null });
    // 读权威纪律：成功臂经权威读落镜——读返回提交后的存储事实（=auto）。
    if (name === 'get_mode_defaults') return Promise.resolve({ work: 'auto', code: null });
    return Promise.resolve({ mode: 'yolo', multi_agent: false });
  });
  await rt.api.setDraftMode('auto');
  assert.deepEqual(rt.state.modeDefaults, { work: 'auto', code: null },
    '成功保存以持久化结果更新默认');
  assert.equal(rt.state.modeState.mode, 'auto', '成功切换草稿芯片画 target（现行为不变）');
});

test('web: set_mode_default 持久化失败 → setDraftMode 保持权威态并显式报错', async () => {
  const rt = bootWebBridge((name) => {
    if (name === 'set_mode_default') return Promise.reject(PERSIST_ERROR);
    // 失败对账（评审 item 2）的权威重读：单次失败时后端事实 = 旧默认。
    if (name === 'get_mode_defaults') return Promise.resolve(rt.view().modeDefaults);
    return Promise.resolve(null);
  });
  // 未绑定 work 草稿的启动基线是解析后的默认档（当前为 auto）；target 取
  // plan，失败与成功才能区分。
  const before = rt.view().modeState.mode;
  const beforeDefaults = JSON.stringify(rt.view().modeDefaults);
  await rt.flat.setDraftMode('plan');
  const view = rt.view();
  assert.equal(before, 'auto', 'precondition: boot draft baseline is the resolved default');
  assert.equal(view.modeState.mode, 'auto', '失败保持权威态：草稿芯片不画 target（plan）');
  // 镜像断言与 tauri 孪生对齐（round-16 评审）：失败不得把（旧/空）默认当
  // 成功收下——web 侧回归若在拒绝后仍提交 stale 默认，旧断言（chip + 通告）
  // 不会红。tauri 孪生的 pendingDraftMode 暂存断言在此无对应物：Web 车道
  // 没有 staged-draft 暂存态（物化直接消费 modeDefaults）。
  assert.equal(JSON.stringify(view.modeDefaults), beforeDefaults,
    '保存失败不得把（旧/空）默认当成功收下：modeDefaults 不变');
  const sys = view.chatItems.filter(item => item.type === 'system');
  assert.ok(sys.some(item => String(item.text).includes('切') || String(item.text).includes('Failed to switch')),
    '失败必须落显式错误通告（三语码表 switchModeFailed）');
});

test('web: set_mode_default 成功 → 草稿芯片画 target（对照）', async () => {
  const rt = bootWebBridge((name) => {
    if (name === 'set_mode_default') return Promise.resolve({ work: 'plan', code: null });
    // 读权威纪律：读返回提交后的存储事实（=plan）。
    if (name === 'get_mode_defaults') return Promise.resolve({ work: 'plan', code: null });
    return Promise.resolve(null);
  });
  await rt.flat.setDraftMode('plan');
  const view = rt.view();
  assert.deepEqual(view.modeDefaults, { work: 'plan', code: null });
  assert.equal(view.modeState.mode, 'plan', '成功切换草稿芯片画 target（现行为不变）');
});

// ── 评审 item 2：二次点击使首次已提交的成功失效（竞态对账）──────────────
// 时序：点击 Plan（后端提交成功、响应延迟）→ 响应到达前点击 Yolo（入口
// 先 bump epoch → 后端写失败）。旧代码：第一次请求的成功响应被陈旧 epoch
// 丢弃、失败路径无任何权威重读 → 选择器停在两次请求都没提交的 yolo 上，
// 而存储已是 plan。修复：失败路径发起 epoch 保护的 get_mode_defaults 对账，
// 收敛到后端已提交的值。变异判别：删掉 catch 内对账块 → modeDefaults 停
// 在 'yolo' → 下方两条用例红（tauri 与 web 双臂）。
const SECOND_REQUEST_FAILURE = new Error('acquire settings lock failed: keychain unavailable');

function raceResponder() {
  let setModeDefaultCalls = 0;
  const invokeNames = [];
  return {
    invokeNames,
    responder(name, args) {
      invokeNames.push(name);
      if (name === 'set_mode_default') {
        setModeDefaultCalls += 1;
        if (setModeDefaultCalls === 1) {
          // 首次请求（target plan）：后端已提交，响应延迟返回。
          return new Promise(resolve => {
            setTimeout(() => resolve({ work: 'plan', code: null }), 30);
          });
        }
        if (setModeDefaultCalls === 2) {
          // 二次请求（target yolo）：后端写失败（锁/keychain 类 Err）。
          return new Promise((_, reject) => {
            setTimeout(() => reject(SECOND_REQUEST_FAILURE), 20);
          });
        }
        return Promise.resolve({ work: args.mode, code: null });
      }
      if (name === 'get_mode_defaults') return Promise.resolve({ work: 'plan', code: null });
      return Promise.resolve({ mode: 'yolo', multi_agent: false });
    },
  };
}

test('tauri: 竞态——首写已提交、二次覆盖写失败 → 失败对账收敛到已提交值', async () => {
  const race = raceResponder();
  const rt = loadTauriInteraction(race.responder);
  // 点击 1（plan）在途时点击 2（yolo）：入口先 bump epoch，首写成功响应
  // 必被陈旧 epoch 丢弃——只有失败路径的对账能把显示拉回已提交值。
  const first = rt.api.setDraftMode('plan');
  const second = rt.api.setDraftMode('yolo');
  await Promise.allSettled([first, second]);
  assert.equal(rt.state.modeDefaults.work, 'plan',
    '失败对账必须把镜像收敛到后端已提交的值（首次写已提交 plan；旧代码停留在点击前的 yolo）');
  assert.equal(rt.state.modeState.mode, 'plan',
    '草稿芯片经 currentDraftModeState 重推，显示已提交值（不再与存储脱节）');
  const sys = rt.state.chatItems.filter(item => item.type === 'system');
  assert.ok(sys.some(item => String(item.text).includes('switchModeFailed')),
    '二次写失败的错误通告仍在（对账不吞错误）');
  assert.ok(race.invokeNames.includes('get_mode_defaults'),
    '失败路径必须发起一次权威重读（invoke 序列可观测）');
  // 本场景恰好两次，各归其臂、不发风暴：失败臂（二次写 reject）一次 + 陈旧回执臂
  // （首次写成功响应被陈旧 epoch 拦下，96fc807cbc 起同走权威重读）一次。
  // 每臂至多一次、不循环——次数随臂型走，不再钉死单次。
  assert.deepEqual(race.invokeNames.filter(name => name === 'get_mode_defaults'),
    ['get_mode_defaults', 'get_mode_defaults'],
    '失败臂 + 陈旧回执臂各重读恰好一次（不发风暴）');
});

test('web: 竞态——首写已提交、二次覆盖写失败 → 失败对账收敛到已提交值', async () => {
  const race = raceResponder();
  const rt = bootWebBridge(race.responder);
  const first = rt.flat.setDraftMode('plan');
  const second = rt.flat.setDraftMode('yolo');
  await Promise.allSettled([first, second]);
  const view = rt.view();
  assert.equal(view.modeDefaults.work, 'plan',
    'web 孪生同形：失败对账必须把镜像收敛到后端已提交的值');
  assert.equal(view.modeState.mode, 'plan',
    'web 草稿芯片经 currentDraftModeState 重推，显示已提交值');
  assert.ok(race.invokeNames.includes('get_mode_defaults'),
    'web 失败路径必须发起一次权威重读');
});


// ── JensenChen28 10:52Z P2：迟到成功丢弃 → 陈旧成功臂对账 ─────────────
// 时序：点击 auto（提交在途、响应延迟）→ 响应到达前点击 yolo（于锁获取处
// 失败，失败臂对账重读到旧默认 plan）→ 首写提交、其成功响应被陈旧 epoch
// 丢弃。旧代码直接丢弃该成功回执：镜像停在 plan，存储已是 auto——选择器
// 与存储脱节直到无关刷新。修复：stale-success 臂发起 epoch 保护的权威重
// 读（失败臂同款纪律）。变异判别：删掉 else 对账块 → 本组用例双桥全红。
function lateCommitResponder() {
  let setModeDefaultCalls = 0;
  const invokeNames = [];
  return {
    invokeNames,
    responder(name) {
      invokeNames.push(name);
      if (name === 'set_mode_default') {
        setModeDefaultCalls += 1;
        if (setModeDefaultCalls === 1) {
          // 首次请求（target auto）：提交在响应前完成，但响应延迟到二次
          // 失败臂的对账重读落地之后（受控传输 promise）。
          return new Promise(resolve => { setTimeout(() => resolve({ work: 'auto', code: null }), 60); });
        }
        // 二次请求（target yolo）：首写事务仍在途时于锁获取处失败。
        return new Promise((_, reject) => { setTimeout(() => reject(SECOND_REQUEST_FAILURE), 20); });
      }
      if (name === 'get_mode_defaults') {
        if (invokeNames.filter(n => n === 'get_mode_defaults').length === 1) {
          // 二次失败臂的对账重读：受控窗口内首写尚未落盘，后端事实仍是
          // 旧默认 plan。
          return Promise.resolve({ work: 'plan', code: null });
        }
        // 迟到成功臂的对账重读：首写已提交，后端事实 = auto。
        return Promise.resolve({ work: 'auto', code: null });
      }
      return Promise.resolve({ mode: 'yolo', multi_agent: false });
    },
  };
}

test('tauri: 迟到成功——旧写提交晚于失败臂对账 → 陈旧成功臂对账收敛到已提交值', async () => {
  const late = lateCommitResponder();
  const rt = loadTauriInteraction(late.responder);
  const first = rt.api.setDraftMode('auto');
  const second = rt.api.setDraftMode('yolo');
  await Promise.allSettled([first, second]);
  assert.equal(rt.state.modeDefaults.work, 'auto',
    '迟到成功臂的对账必须把镜像收敛到后端已提交的值（旧代码丢弃该回执后停在 plan）');
  assert.equal(rt.state.modeState.mode, 'auto',
    '草稿芯片经对账重推，显示已提交值（不再与存储脱节）');
});

test('web: 迟到成功——旧写提交晚于失败臂对账 → 陈旧成功臂对账收敛到已提交值', async () => {
  const late = lateCommitResponder();
  const rt = bootWebBridge(late.responder);
  const first = rt.flat.setDraftMode('auto');
  const second = rt.flat.setDraftMode('yolo');
  await Promise.allSettled([first, second]);
  const view = rt.view();
  assert.equal(view.modeDefaults.work, 'auto',
    'web 孪生同形：迟到成功臂的对账必须收敛到已提交值');
  assert.equal(view.modeState.mode, 'auto',
    'web 草稿芯片显示已提交值');
});

// ── JensenChen28 11:51Z P2：倒序对账响应 → 发起 bump 作废在途旧读 ──────
// 时序：二次失败臂的重读 R1 先发起、响应延迟（读到旧默认 plan）；首写提交、
// 陈旧成功臂的重读 R2 后发起、立即返回 auto 并落镜；延迟的 R1 后到——发起
// bump 使 R1 的 epoch 校验失败，plan 不得回写（存储与选择器保持 auto）。
// 变异判别：删掉发起 bump（退回 `const epochAtReconcile = modeDefaultsEpoch`
// 的无序捕获）→ 延迟 R1 过校验、镜像回写 plan → 本组用例双桥全红。
function reversedRereadsResponder() {
  let setModeDefaultCalls = 0;
  let getModeDefaultsCalls = 0;
  const invokeNames = [];
  return {
    invokeNames,
    responder(name) {
      invokeNames.push(name);
      if (name === 'set_mode_default') {
        setModeDefaultCalls += 1;
        if (setModeDefaultCalls === 1) {
          // 首次请求（target auto）：提交在响应前完成，响应延迟 40ms。
          return new Promise(resolve => { setTimeout(() => resolve({ work: 'auto', code: null }), 40); });
        }
        // 二次请求（target yolo）：20ms 失败，先于首写响应。
        return new Promise((_, reject) => { setTimeout(() => reject(SECOND_REQUEST_FAILURE), 20); });
      }
      if (name === 'get_mode_defaults') {
        getModeDefaultsCalls += 1;
        if (getModeDefaultsCalls === 1) {
          // R1（失败臂）：20ms 时发起，读到旧默认 plan，但响应延迟到 R2
          // 落镜之后（80ms）。
          return new Promise(resolve => { setTimeout(() => resolve({ work: 'plan', code: null }), 80); });
        }
        // R2（陈旧成功臂）：40ms 首写响应落地后发起，立即返回已提交 auto。
        return Promise.resolve({ work: 'auto', code: null });
      }
      return Promise.resolve({ mode: 'yolo', multi_agent: false });
    },
  };
}

test('tauri: 倒序对账响应——延迟的旧重读不得回写新读已落的镜像', async () => {
  const rev = reversedRereadsResponder();
  const rt = loadTauriInteraction(rev.responder);
  const first = rt.api.setDraftMode('auto');
  const second = rt.api.setDraftMode('yolo');
  await Promise.allSettled([first, second]);
  await new Promise((resolve) => { setTimeout(resolve, 120); });
  assert.equal(rt.state.modeDefaults.work, 'auto',
    'R1 后到不得回写 plan：发起 bump 已使其 epoch 校验失败（无序捕获会回写旧值）');
  assert.equal(rt.state.modeState.mode, 'auto',
    '草稿芯片保持已提交值 auto');
});

test('web: 倒序对账响应——延迟的旧重读不得回写新读已落的镜像', async () => {
  const rev = reversedRereadsResponder();
  const rt = bootWebBridge(rev.responder);
  const first = rt.flat.setDraftMode('auto');
  const second = rt.flat.setDraftMode('yolo');
  await Promise.allSettled([first, second]);
  await new Promise((resolve) => { setTimeout(resolve, 120); });
  const view = rt.view();
  assert.equal(view.modeDefaults.work, 'auto',
    'web 孪生同形：R1 后到不得回写 plan');
  assert.equal(view.modeState.mode, 'auto',
    'web 草稿芯片保持已提交值 auto');
});

// ── JensenChen28 13:24Z P2：旧失败读不得作废新成功写收据 ─────────────
// 时序：点击 auto（后端写失败）→ 点击 yolo（后端提交成功、响应延迟 60ms）。
// 旧失败臂的对账重读读到 plan；随后 yolo 的成功收据落镜——拆分后写所有权
// epoch 不被读触碰，成功直收成立（不强制补一发 GET）；对账读若在成功收据
// 之后返回，receipts 落定校验使其弃读。变异判别：退回共享 bump（读触写权
// 重计数器）→ yolo 收据被误判陈旧、强制补 GET（本断言第二发 GET + 若补读
// 返回 plan 则镜像回写）→ 双桥全红。
function olderFailureNewerSuccessResponder() {
  let setModeDefaultCalls = 0;
  let getModeDefaultsCalls = 0;
  const invokeNames = [];
  return {
    invokeNames,
    responder(name) {
      invokeNames.push(name);
      if (name === 'set_mode_default') {
        setModeDefaultCalls += 1;
        if (setModeDefaultCalls === 1) {
          // 旧写（target auto）：后端写失败，20ms 报错。
          return new Promise((_, reject) => { setTimeout(() => reject(SECOND_REQUEST_FAILURE), 20); });
        }
        // 新写（target yolo）：后端提交成功，响应延迟到旧失败臂对账之后。
        return new Promise(resolve => { setTimeout(() => resolve({ work: 'yolo', code: null }), 60); });
      }
      if (name === 'get_mode_defaults') {
        getModeDefaultsCalls += 1;
        if (getModeDefaultsCalls === 1) {
          // 旧失败臂的对账重读：此刻 yolo 尚未落盘，后端事实 = plan。
          return Promise.resolve({ work: 'plan', code: null });
        }
        // 新写成功臂的对账读（读权威纪律）：此刻新写已提交，后端事实=yolo。
        return Promise.resolve({ work: 'yolo', code: null });
      }
      return Promise.resolve({ mode: 'yolo', multi_agent: false });
    },
  };
}

for (const [label, boot] of [
  ['tauri', (responder) => { const rt = loadTauriInteraction(responder); return { rt, run: (t) => rt.api.setDraftMode(t) }; }],
  ['web', (responder) => { const rt = bootWebBridge(responder); return { rt, run: (t) => rt.flat.setDraftMode(t) }; }],
]) {
  test(`${label}: 旧失败读不得作废新成功写收据（直收无补读）`, async () => {
    const c = olderFailureNewerSuccessResponder();
    const h = boot(c.responder);
    const first = h.run('auto');
    const second = h.run('yolo');
    await Promise.allSettled([first, second]);
    await new Promise((resolve) => { setTimeout(resolve, 100); });
    const view = label === 'tauri' ? h.rt.state : h.rt.view();
    // 读权威纪律（zhuowp 6345648131 P1）：响应载荷不再直订镜像——到达顺序
    // 不等于提交顺序；每个回包只 bump 收据并发起权威读（settle 重试），镜像
    // 由读收敛到后端事实。新写提交后的权威读返回 yolo。
    assert.equal(view.modeDefaults.work, 'yolo',
      '镜像经权威读收敛到新写已提交值（响应载荷直订在重叠保存下不健全）');
    assert.equal(view.modeState.mode, 'yolo',
      '草稿芯片显示新写已提交值');
    assert.deepEqual(c.invokeNames.filter(n => n === 'get_mode_defaults'),
      ['get_mode_defaults', 'get_mode_defaults'],
      '旧失败臂与新成功臂各一发权威读（读权威纪律的固定成本）');
  });
}

// 对账纪律源码 pin：读序走独立 reconcileSeq 计数器、写收据落定走
// receiptsLanded 计数器、写所有权 epoch 不被读触碰——三捕获齐校验。tauri
// 车道的对账读已抽取为共享 helper 且带 settle 重试（zhuowp 6345648131 P1：
// 窗内落地改重读不弃读），web 车道保持内联单读原形。删掉任一捕获的变异
// 分别放行：倒序响应回写（无 seq 校验）、旧失败读作废新成功写收据（无
// receipts 校验，被迫多一发 GET）、在途权威写被陈旧读取覆盖（无 epoch 校
// 验）、回包在窗内落地即弃读终值（无重试，镜像停在非终值）。
{
  const web = readApp('src', 'platform', 'web', 'bridge.js');
  assert.match(
    web,
    /for \(let attempt = 0; attempt < 3; attempt \+= 1\) \{\s*\n\s*const reconcileSeqAtRead = \+\+modeDefaultsReconcileSeq;\s*\n\s*const epochAtReconcile = modeDefaultsEpoch;\s*\n\s*const receiptsAtRead = modeDefaultsReceiptsLanded;\s*\n\s*try \{\s*\n\s*const defaults = await invoke\("get_mode_defaults"\);\s*\n\s*if \(reconcileSeqAtRead !== modeDefaultsReconcileSeq \|\|\s*\n\s*epochAtReconcile !== modeDefaultsEpoch\) \{\s*\n\s*return false;[\s\S]*?if \(receiptsAtRead !== modeDefaultsReceiptsLanded\) \{\s*\n\s*continue;/,
    'web bridge: 对账 helper 必须带 settle 重试（三捕获+窗内落地重读不弃读）',
  );
  // 读权威纪律（web 孪生）：响应载荷不得直订镜像。
  const directBookingWeb = (web.match(/if \(defaults\) state\.modeDefaults = defaults;/g) || []).length;
  assert.equal(directBookingWeb, 0,
    `web bridge: 成功臂不得直订响应载荷（读权威纪律；实得 ${directBookingWeb}）`);
  // web 无草稿归属门/无暂存态，读权威重构后成功臂与陈旧回执臂的落镜
  // 行为完全相同（只 bump 收据 + 共享 settle 重试读）——两臂合并为单臂
  // （CI frontend-test 152328711230 sonarjs/no-all-duplicated-branches +
  // unicorn/no-duplicate-if-branches），只剩 try 臂与 catch 臂两处落地。
  const landingsWeb = (web.match(/modeDefaultsReceiptsLanded \+= 1;/g) || []).length;
  assert.equal(landingsWeb, 2,
    `web bridge: 写收据落定计数器在两处着陆点 bump（try 合并臂 + catch；实得 ${landingsWeb}）`);
  const dupArmsWeb = (web.match(/if \(epochAtWrite === modeDefaultsEpoch\) \{/g) || []).length;
  assert.equal(dupArmsWeb, 0,
    `web bridge: 重复臂已合并，不得回潮（实得 ${dupArmsWeb}）`);
}
{
  const tauri = readApp('src', 'platform', 'tauri', 'bridge', 'interaction.js');
  assert.match(
    tauri,
    /for \(let attempt = 0; attempt < 3; attempt \+= 1\) \{\s*\n\s*const reconcileSeqAtRead = \+\+modeDefaultsReconcileSeq;\s*\n\s*const epochAtReconcile = modeDefaultsEpoch;\s*\n\s*const receiptsAtRead = modeDefaultsReceiptsLanded;\s*\n\s*try \{\s*\n\s*const defaults = await invoke\("get_mode_defaults"\);\s*\n\s*if \(reconcileSeqAtRead !== modeDefaultsReconcileSeq \|\|\s*\n\s*epochAtReconcile !== modeDefaultsEpoch\) \{\s*\n\s*return false;[\s\S]*?if \(receiptsAtRead !== modeDefaultsReceiptsLanded\) \{\s*\n\s*continue;/,
    'tauri interaction: 对账 helper 必须带 settle 重试（三捕获+窗内落地重读不弃读）',
  );
  const landingsTauri = (tauri.match(/modeDefaultsReceiptsLanded \+= 1;/g) || []).length;
  assert.ok(landingsTauri >= 3,
    `tauri interaction: 写收据落定计数器必须至少在三处着陆点 bump（实得 ${landingsTauri}）`);
}


// ── zhuowp 6321027233 P2（第二条）：对账落镜必须同步绑定草稿的暂存选择 ──
// 时序（绑定草稿恒写 code 档）：点击 yolo（提交、响应延迟）→ 响应到达前
// 点击 plan（失败）。首写成功回执落陈旧臂、对账重读订正到已提交的
// code=yolo——暂存 pendingDraftMode 必须与展示一起更新；旧代码只刷展示面，
// 暂存停在旧值（或 null），物化新会话会消费陈旧暂存。变异判别：删掉对账
// 臂内的暂存同步 → pendingDraftMode 停留 null → 本用例红。
function boundStaleReceiptResponder() {
  let setModeDefaultCalls = 0;
  const invokeNames = [];
  return {
    invokeNames,
    responder(name) {
      invokeNames.push(name);
      if (name === 'set_mode_default') {
        setModeDefaultCalls += 1;
        if (setModeDefaultCalls === 1) {
          // 首写（code 档 yolo）：提交后响应延迟到二次失败臂结算完之后。
          return new Promise(resolve => { setTimeout(() => resolve({ work: 'auto', code: 'yolo' }), 60); });
        }
        // 二次写（target plan，仍走 code 档）：首写事务在途时失败。
        return new Promise((_, reject) => { setTimeout(() => reject(SECOND_REQUEST_FAILURE), 20); });
      }
      if (name === 'get_mode_defaults') {
        // 对账重读（两臂同口径）：首写已提交，后端事实 code=yolo。
        return Promise.resolve({ work: 'auto', code: 'yolo' });
      }
      return Promise.resolve({ mode: 'yolo', multi_agent: false });
    },
  };
}

test('tauri: 绑定草稿——对账落镜把已确认存储值同时落暂存与展示', async () => {
  const bound = boundStaleReceiptResponder();
  const rt = loadTauriInteraction(bound.responder);
  rt.state.draftWorkspacePath = '/tmp/pinvou-ws';
  const first = rt.api.setDraftMode('yolo');
  const second = rt.api.setDraftMode('plan');
  await Promise.allSettled([first, second]);
  await new Promise((resolve) => { setTimeout(resolve, 100); });
  assert.equal(rt.state.modeDefaults.code, 'yolo',
    '对账把已确认存储值落镜像');
  assert.equal(rt.state.modeState.mode, 'yolo',
    '展示（草稿芯片）与存储一致');
  assert.equal(rt.state.pendingDraftMode, 'yolo',
    '同一草稿仍拥有结果时暂存与展示一起更新（物化不再消费陈旧暂存）');
});

// ── zhuowp 6345648133 P1：两次成功保存、先点击者最后提交 → 收敛到终值 ──
// 时序：点击 plan（后端最后提交，60ms 返回 plan 视图）→ 点击 yolo（先提交，
// 80ms 返回 yolo 视图——迟到回包）。yolo 的成功直收预订的是它提交时刻的
// 存储视图；plan 提交在后，存储终值=plan。旧代码：yolo 直收盖镜像，plan
// 的陈旧回执臂对账读被 yolo 回包的窗内落地丢弃 → 全部落定后镜像停在 yolo，
// 存储是 plan。修复：成功臂按点击 receipts 快照门控（并发回包结算过则改走
// 权威读），helper 窗内落地改重读不弃读。变异判别：退回直收+单读弃读 →
// 镜像停 yolo → 本用例红。
function overlappingSuccessfulSavesResponder() {
  let setModeDefaultCalls = 0;
  return {
    responder(name) {
      if (name === 'set_mode_default') {
        setModeDefaultCalls += 1;
        if (setModeDefaultCalls === 1) {
          // 点击1（plan）：后端最后提交，响应 60ms 落地（plan 视图）。
          return new Promise(resolve => { setTimeout(() => resolve({ work: 'plan', code: null }), 60); });
        }
        // 点击2（yolo）：先提交，响应迟到 80ms 落地（yolo 提交时刻视图）。
        return new Promise(resolve => { setTimeout(() => resolve({ work: 'yolo', code: null }), 80); });
      }
      // 权威对账读：存储终值恒为 plan（点击1最后提交）。
      return Promise.resolve({ work: 'plan', code: null });
    },
  };
}

test('tauri: 两次成功保存且先点击者最后提交 → 镜像收敛到后端终值', async () => {
  const rt = loadTauriInteraction(overlappingSuccessfulSavesResponder().responder);
  const first = rt.api.setDraftMode('plan');
  const second = rt.api.setDraftMode('yolo');
  await Promise.allSettled([first, second]);
  await new Promise(resolve => { setTimeout(resolve, 200); });
  assert.equal(rt.state.modeDefaults.work, 'plan',
    '全部回包落定后镜像必须收敛到后端终值 plan（直收盖镜+窗内弃读会停在 yolo）');
  assert.equal(rt.state.modeState.mode, 'plan',
    '草稿芯片显示终值 plan');
});

// ── zhuowp 6345648133 P2：对账回包落进替代草稿不得暂存 ──
// 绑定草稿点击后、对账重读在途时 New Chat（draftEpoch 自增）再选新工作区
// ——替代草稿展示自己的选择；迟到回包 booking 的暂存必须止步于原草稿，
// 不得把原草稿的暂存值写进替代草稿（物化消费暂存，跨代暂存=显示与暂存
// 脱节）。展示面（modeDefaults/modeState）仍照常收敛。变异判别：去掉
// draftEpoch 门 → pendingDraftMode 被跨代改写 → 本用例红。
function replacementDraftResponder() {
  let setModeDefaultCalls = 0;
  return {
    responder(name) {
      if (name === 'set_mode_default') {
        setModeDefaultCalls += 1;
        if (setModeDefaultCalls === 1) {
          // 点击1（yolo）：提交成功，响应 60ms 落地——此时点击2已把 epoch
          // 顶掉，走陈旧回执臂的对账读路径。
          return new Promise(resolve => { setTimeout(() => resolve({ work: 'yolo', code: 'yolo' }), 60); });
        }
        // 点击2（plan）：后端拒绝（30ms），失败臂发起对账读。
        return new Promise((_, reject) => { setTimeout(() => reject(new Error('lock rejected')), 30); });
      }
      if (name === 'get_mode_defaults') {
        // 对账读延迟到 90ms 落地：跨越替代草稿的开始时刻（60ms 的 draftEpoch
        // 自增），booking 时的草稿代次 ≠ 点击时——门必须生效。
        return new Promise(resolve => { setTimeout(() => resolve({ work: 'auto', code: 'plan' }), 90); });
      }
      return Promise.resolve({ mode: 'plan', multi_agent: false });
    },
  };
}

test('tauri: 对账回包落进替代草稿——暂存不跨代，展示照常收敛', async () => {
  const rt = loadTauriInteraction(replacementDraftResponder().responder);
  await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-a');
  const first = rt.api.setDraftMode('yolo');
  const second = rt.api.setDraftMode('plan');
  // 对账读在途窗口内：替代草稿的开始经真实生命周期驱动（解绑+换绑，
  // setDraftWorkspace 每次受理都推进 draftEpoch——JensenChen28 07:02Z
  // spec：不得手动推进 token 假设生命周期）。
  await new Promise(resolve => { setTimeout(resolve, 60); });
  assert.equal(await rt.api.sessions.setDraftWorkspace(null), true);
  assert.equal(await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-b'), true);
  await Promise.allSettled([first, second]);
  await new Promise(resolve => { setTimeout(resolve, 120); });
  assert.equal(rt.state.pendingDraftMode, null,
    '替代草稿不得继承原草稿的对账暂存（物化消费暂存，跨代写入=脱节）');
  assert.equal(rt.state.modeDefaults.code, 'plan',
    '展示面与存储照常收敛（该断言钉住「只门暂存、不门收敛」）');
});

// 解绑过渡本身（JensenChen28 07:02Z P2 的主攻窗口）：绑定草稿点击在途时
// 经真实 setDraftWorkspace 解绑——解绑同步清掉暂存并把 draftEpoch 推进；
// 迟到的绑定草稿回包落在解绑之后，其暂存门必须失效，不得把已清掉的
// pendingDraftMode 复活进未绑定草稿。变异判别：去掉 setDraftWorkspace 的
// epoch 推进 → 回包把暂存重新填上 → 本用例红。
test('tauri: 解绑过渡走真实 setter——迟到回包不得复活已清暂存', async () => {
  const rt = loadTauriInteraction(function responder(name) {
    if (name === 'set_mode_default') {
      return new Promise(resolve => { setTimeout(() => resolve({ work: 'plan', code: 'yolo' }), 40); });
    }
    if (name === 'get_mode_defaults') return Promise.resolve({ work: 'auto', code: 'plan' });
    return Promise.resolve({ mode: 'yolo', multi_agent: false });
  });
  await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-a');
  const write = rt.api.setDraftMode('yolo');
  await new Promise(resolve => { setTimeout(resolve, 10); }); // 请求已发出
  assert.equal(await rt.api.sessions.setDraftWorkspace(null), true, '解绑受理');
  assert.equal(rt.state.pendingDraftMode, null, '解绑同步清暂存');
  await write;
  await new Promise(resolve => { setTimeout(resolve, 120); });
  assert.equal(rt.state.pendingDraftMode, null,
    '解绑后迟到的回包不得把已清掉的暂存复活进未绑定草稿');
  assert.equal(rt.state.modeDefaults.code, 'plan', '全局镜像照常收敛');
});

// 解绑再绑（「后绑定把旧暂存留到物化」主攻窗口）：点击在途时解绑并绑到
// 新目录 X2，迟到回包不得把原草稿的意图暂存进 X2 绑定——否则 X2 物化时
// 会消费一个不是在 X2 上做出的选择。变异判别：去掉 epoch 推进 → 暂存被
// 写进 X2 → 本用例红。
test('tauri: 解绑再绑新目录——迟到回包不得把暂存带进新绑定', async () => {
  const rt = loadTauriInteraction(function responder(name) {
    if (name === 'set_mode_default') {
      return new Promise(resolve => { setTimeout(() => resolve({ work: 'plan', code: 'yolo' }), 40); });
    }
    if (name === 'get_mode_defaults') return Promise.resolve({ work: 'auto', code: 'plan' });
    return Promise.resolve({ mode: 'yolo', multi_agent: false });
  });
  await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-a');
  const write = rt.api.setDraftMode('yolo');
  await new Promise(resolve => { setTimeout(resolve, 10); });
  assert.equal(await rt.api.sessions.setDraftWorkspace(null), true);
  assert.equal(await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-x2'), true);
  await write;
  await new Promise(resolve => { setTimeout(resolve, 120); });
  assert.equal(rt.state.pendingDraftMode, null,
    '迟到回包不得把原草稿的意图暂存进 X2 绑定（物化会消费到跨绑定选择）');
  assert.equal(rt.state.modeDefaults.code, 'plan', '全局镜像照常收敛');
});

// 物化过渡（JensenChen28 07:02Z P2 的消费窗口，真实 ensureSession 生命周期）：
// 绑定草稿点击在途时首条消息触发物化——create_session 提交并消费清空暂存
// 与草稿绑定；迟到回包落在物化之后，暂存不得复活进新会话/后续绑定。变异
// 判别：去掉归属门的 live-owner 校验（只留 boundDraft + epoch，且物化
// 不动 epoch）→ 回包把暂存重新填上 → 本用例红。
test('tauri: 物化消费走真实 ensureSession——迟到回包不得复活暂存', async () => {
  const rt = loadTauriInteraction(function responder(name) {
    if (name === 'create_session') return Promise.resolve({ id: 'chat-new' });
    if (name === 'set_mode_default') {
      return new Promise(resolve => { setTimeout(() => resolve({ work: 'plan', code: 'yolo' }), 40); });
    }
    if (name === 'get_mode_defaults') return Promise.resolve({ work: 'auto', code: 'plan' });
    return Promise.resolve({ mode: 'plan', multi_agent: false });
  });
  await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-a');
  const write = rt.api.setDraftMode('yolo');
  await new Promise(resolve => { setTimeout(resolve, 10); });
  const sid = await rt.api.sessions.ensureSession();
  assert.equal(sid, 'chat-new', 'precondition: 草稿物化提交');
  assert.equal(rt.state.activeSessionId, 'chat-new', 'precondition: 物化切到活动会话');
  assert.equal(rt.state.pendingDraftMode, null, 'precondition: 物化消费并清空暂存');
  await write;
  await new Promise(resolve => { setTimeout(resolve, 120); });
  assert.equal(rt.state.pendingDraftMode, null,
    '物化后迟到的绑定草稿回包不得把已消费清空的暂存复活（后续绑定/物化会消费它）');
  assert.equal(rt.state.modeDefaults.code, 'plan', '全局镜像照常收敛');
});

// 源码 pin（仅 tauri 车道）：两个对账臂（陈旧回执/失败）落镜时都必须同步
// 绑定草稿的暂存选择；web 车道无暂存态（物化直接消费 modeDefaults），无
// 对应物。
{
  const tauriSource = readApp('src', 'platform', 'tauri', 'bridge', 'interaction.js');
  // 对账读已抽取为共享 helper（复杂度门）：暂存同步必须恰在 helper 内一处
  // 且带草稿归属门；三个臂（陈旧回执/失败/快照门失败的成功臂）都必须经
  // helper 对账。
  const syncs = (tauriSource.match(/if \(ownsDraftStage\(boundDraft, draftEpochAtWrite, draftWorkspaceAtWrite\)\) \{\s*\n\s*state\.pendingDraftMode = currentDraftModeState\(\)\.mode;/g) || []).length;
  assert.equal(syncs, 1,
    `tauri interaction: 暂存同步必须恰在共享 helper 内一处且带草稿归属门（实得 ${syncs}）`);
  const calls = (tauriSource.match(/await reconcileModeDefaultsFromStorage\(boundDraft, draftEpochAtWrite, draftWorkspaceAtWrite\);/g) || []).length;
  assert.equal(calls, 3,
    `tauri interaction: 三个臂（陈旧回执/失败/快照门成功的回包）都必须经共享 helper 对账（实得 ${calls}）`);
  // 读权威纪律：成功臂不得直订响应载荷（到达顺序≠提交顺序）——入口后
  // 只允许暂存门控与 bump，镜像一律经 helper 的权威读落定。
  const directBooking = (tauriSource.match(/if \(defaults\) state\.modeDefaults = defaults;/g) || []).length;
  assert.equal(directBooking, 0,
    `tauri interaction: 成功臂不得直订响应载荷（读权威纪律；实得 ${directBooking}）`);
  const stageGate = (tauriSource.match(/if \(ownsDraftStage\(boundDraft, draftEpochAtWrite, draftWorkspaceAtWrite\)\) \{\s*\n\s*state\.pendingDraftMode = target;/g) || []).length;
  assert.equal(stageGate, 1,
    `tauri interaction: 成功臂的立即暂存必须带草稿归属门（实得 ${stageGate}）`);
  // 归属门必须校验当前 owner（代次 + 工作区身份 + 仍处草稿态），不得只凭
  // 请求时布尔 + 代次（JensenChen28 07:02Z P2：物化消费清空暂存/解绑后旧
  // 绑定操作不得回填暂存）。
  const gateBody = tauriSource.match(/function ownsDraftStage\(boundDraft, draftEpochAtWrite, draftWorkspaceAtWrite\) \{[\s\S]*?\n\s{2}\}/);
  assert.ok(gateBody, 'tauri interaction: 归属门 helper 必须存在');
  assert.ok(/Number\(state\.draftEpoch \|\| 0\) === draftEpochAtWrite/.test(gateBody[0]),
    '归属门必须校验草稿代次');
  assert.ok(/\(state\.draftWorkspacePath \|\| null\) === draftWorkspaceAtWrite/.test(gateBody[0]),
    '归属门必须校验当前工作区绑定身份（解绑/换绑后旧回包失效）');
  assert.ok(/!state\.activeSessionId/.test(gateBody[0]),
    '归属门必须要求仍在草稿态（物化后 activeSessionId 非空，旧回包失效）');
}

// 源码 pin（sessions 生命周期，JensenChen28 07:02Z P2 的契约修复）：归属
// 门只在真实生命周期在每个归属边界推进 draftEpoch 时才完整——绑定变更
// 受理点与物化消费点都必须推进。
{
  const sessionsSource = readApp('src', 'platform', 'tauri', 'bridge', 'sessions.js');
  const wsBump = (sessionsSource.match(/function setDraftWorkspace\(path, extras\) \{[\s\S]*?state\.draftEpoch \+= 1;/g) || []).length;
  assert.equal(wsBump, 1,
    `sessions: setDraftWorkspace 每次受理的绑定变更必须推进 draftEpoch（实得 ${wsBump}）`);
  // ensureSession 提交腿消费暂存后会清空 draftWorkspacePath 并切到活动
  // 会话——归属门的 live-owner 校验（工作区 + 草稿态）随之失效，不需要
  // 在物化处再动 draftEpoch（该代次被 voice rollback 的 +1 邻接契约钉住）。
  const committedClear = sessionsSource.match(/const stagedDraftMode = state\.pendingDraftMode;\s*\n\s*state\.pendingDraftMode = null;[\s\S]*?state\.draftWorkspacePath = null;\s*\n\s*state\.draftWorkspaceRoots = \[\];\s*\n\s*state\.draftProjectId = null;/);
  assert.ok(committedClear,
    'sessions: ensureSession 提交腿必须消费并清空暂存与草稿绑定（归属门 live-owner 校验失效）');
}

// ── zhuowp 6349551222 P2 #1：成功保存 + 对账读失败不得让展示滞留旧值 ──
// 单次成功保存后 get_mode_defaults 失败（如 Web 读超时）：读失败重试仍失败
// 时，无竞争的成功回包就是安全的确认值——镜像与草稿展示必须落到新保存值。
// 变异判别：退回「读失败直接 return、成功回包丢弃」→ 展示滞留旧 yolo、新
// plan 从未上屏 → 双桥用例红；去掉失败重试则瞬态失败用例红。
for (const [label, boot] of [
  ['tauri', (responder) => { const rt = loadTauriInteraction(responder); return { rt, state: () => rt.state, run: (t) => rt.api.setDraftMode(t), read: () => rt.state.modeDefaults.work, mode: () => rt.state.modeState.mode }; }],
  ['web', (responder) => { const rt = bootWebBridge(responder); return { rt, state: () => rt.view(), run: (t) => rt.flat.setDraftMode(t), read: () => rt.view().modeDefaults.work, mode: () => rt.view().modeState.mode }; }],
]) {
  test(`${label}: 单次成功保存且对账读持续失败 → 无竞争成功回包确认新值`, async () => {
    let getCalls = 0;
    const h = boot((name) => {
      if (name === 'set_mode_default') return Promise.resolve({ work: 'plan', code: null });
      if (name === 'get_mode_defaults') { getCalls += 1; return Promise.reject(new Error('read timed out')); }
      return Promise.resolve(label === 'tauri' ? { mode: 'yolo', multi_agent: false } : null);
    });
    await h.run('plan');
    assert.ok(getCalls >= 2, `${label}: 对账读失败必须重试（实得 ${getCalls} 次）`);
    assert.equal(h.read(), 'plan', `${label}: 无竞争成功回包必须确认镜像到新值`);
    assert.equal(h.mode(), 'plan', `${label}: 草稿芯片必须显示新保存值`);
  });

  test(`${label}: 单次成功保存且对账读瞬态失败 → 重试读订正展示`, async () => {
    let getCalls = 0;
    const h = boot((name) => {
      if (name === 'set_mode_default') return Promise.resolve({ work: 'plan', code: null });
      if (name === 'get_mode_defaults') {
        getCalls += 1;
        if (getCalls === 1) return Promise.reject(new Error('transient read failure'));
        return Promise.resolve({ work: 'plan', code: null });
      }
      return Promise.resolve(label === 'tauri' ? { mode: 'yolo', multi_agent: false } : null);
    });
    await h.run('plan');
    assert.equal(getCalls, 2, `${label}: 瞬态读失败后必须重试一次`);
    assert.equal(h.read(), 'plan', `${label}: 重试读把镜像订正到存储值`);
    assert.equal(h.mode(), 'plan', `${label}: 草稿芯片显示存储值`);
  });
}

// 竞争保存的回包不是可确认终值：两次保存重叠、对账读失败时不得直订回包
// （到达顺序≠提交顺序）。变异判别：删掉 in-flight/收据门 → 首个/迟到回包
// 被直订 → 镜像停在与存储不一致的值 → 本用例红。
test('tauri: 竞争保存且对账读失败 → 不得直订任一成功回包', async () => {
  let setCalls = 0;
  const rt = loadTauriInteraction((name) => {
    if (name === 'set_mode_default') {
      setCalls += 1;
      if (setCalls === 1) {
        return new Promise(resolve => { setTimeout(() => resolve({ work: 'plan', code: null }), 60); });
      }
      return new Promise(resolve => { setTimeout(() => resolve({ work: 'auto', code: null }), 20); });
    }
    if (name === 'get_mode_defaults') return Promise.reject(new Error('read timed out'));
    return Promise.resolve({ mode: 'yolo', multi_agent: false });
  });
  const first = rt.api.setDraftMode('plan');
  const second = rt.api.setDraftMode('auto');
  await Promise.allSettled([first, second]);
  await new Promise(resolve => { setTimeout(resolve, 120); });
  assert.equal(rt.state.modeDefaults.work, 'yolo',
    '竞争中的成功回包（auto/plan）都不得直订镜像：保持既有权威镜像 yolo');
});

// ── zhuowp 6349551222 P2 #2：直接换绑工作区不得把旧暂存带进新绑定 ──
// 绑定草稿点击 yolo 成功回包把暂存置 yolo、对账读在途时直接 A→B 换绑
// （不经解绑）：换绑必须清掉旧绑定的暂存，后续读落镜也不得把它复活；选择器
// 与暂存都收敛到存储值。变异判别：只在解绑清暂存（旧代码）→ pendingDraftMode
// 停留 yolo → 本用例红。
test('tauri: 直接工作区 A→B 换绑——旧绑定暂存不得带入新绑定', async () => {
  const pending = { set: [], get: [] };
  const rt = loadTauriInteraction((name) => {
    if (name === 'set_mode_default') return new Promise(resolve => { pending.set.push(resolve); });
    if (name === 'get_mode_defaults') return new Promise(resolve => { pending.get.push(resolve); });
    return Promise.resolve({ mode: 'plan', multi_agent: false });
  });
  assert.equal(await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-a'), true);
  const write = rt.api.setDraftMode('yolo');
  await new Promise(resolve => { setTimeout(resolve, 0); });
  assert.equal(pending.set.length, 1, 'precondition: 绑定草稿写已发起');
  pending.set[0]({ work: 'auto', code: 'yolo' });
  await new Promise(resolve => { setTimeout(resolve, 0); });
  assert.equal(rt.state.pendingDraftMode, 'yolo', 'precondition: 成功回包暂存 yolo，对账读在途');
  assert.equal(await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-b'), true, '直接换绑 B 受理');
  assert.equal(rt.state.pendingDraftMode, null, '直接换绑必须清掉旧绑定的暂存选择');
  assert.equal(pending.get.length, 1, 'precondition: 旧绑定对账读仍在途');
  pending.get[0]({ work: 'auto', code: 'yolo' });
  await write;
  assert.equal(rt.state.modeDefaults.code, 'yolo', '全局镜像照常收敛到存储值');
  assert.equal(rt.state.modeState.mode, 'yolo', '选择器显示存储值');
  assert.equal(rt.state.pendingDraftMode, null, '旧绑定暂存不得被迟到读回填进新绑定');
});

// 同路径重选不是新绑定：暂存保留且与读回收敛值一致（对照）。
test('tauri: 同路径重选工作区——暂存保留并与展示收敛（对照）', async () => {
  const pending = { set: [], get: [] };
  const rt = loadTauriInteraction((name) => {
    if (name === 'set_mode_default') return new Promise(resolve => { pending.set.push(resolve); });
    if (name === 'get_mode_defaults') return new Promise(resolve => { pending.get.push(resolve); });
    return Promise.resolve({ mode: 'plan', multi_agent: false });
  });
  assert.equal(await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-a'), true);
  const write = rt.api.setDraftMode('yolo');
  await new Promise(resolve => { setTimeout(resolve, 0); });
  pending.set[0]({ work: 'auto', code: 'yolo' });
  await new Promise(resolve => { setTimeout(resolve, 0); });
  assert.equal(rt.state.pendingDraftMode, 'yolo', 'precondition: 成功回包暂存 yolo');
  assert.equal(await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-a'), true, '同路径重选受理');
  assert.equal(rt.state.pendingDraftMode, 'yolo', '同路径重选保留本草稿的暂存选择');
  pending.get[0]({ work: 'auto', code: 'yolo' });
  await write;
  assert.equal(rt.state.modeState.mode, 'yolo', '选择器显示存储值 yolo');
  assert.equal(rt.state.pendingDraftMode, 'yolo', '暂存与展示一致');
});

// ── zhuowp 6349551222 P2 #2（New Chat 重放）：替代草稿已暂存自己的选择，
// 旧草稿的保存最后提交 → 全局存储/展示收敛到旧写终值，替代草稿的暂存必须
// 随展示一起重新校验，不得停在旧选择 plan。变异判别：去掉 revalidateDraftStage
// 的「非 owner 已有暂存」分支 → 展示 yolo、暂存 plan → 本用例红。
test('tauri: New Chat 替代草稿自有暂存——旧写最后提交时暂存随展示收敛', async () => {
  const pending = { set: [], get: [] };
  const rt = loadTauriInteraction((name) => {
    if (name === 'set_mode_default') return new Promise(resolve => { pending.set.push(resolve); });
    if (name === 'get_mode_defaults') return new Promise(resolve => { pending.get.push(resolve); });
    if (name === 'create_session') return Promise.resolve({ id: 'chat-new' });
    return Promise.resolve({ mode: 'plan', multi_agent: false });
  });
  assert.equal(await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-a'), true);
  const oldWrite = rt.api.setDraftMode('yolo');
  await new Promise(resolve => { setTimeout(resolve, 0); });
  assert.equal(pending.set.length, 1, 'precondition: 旧草稿写已发起');
  rt.api.sessions.enterDraft();
  assert.equal(await rt.api.sessions.setDraftWorkspace('/tmp/pinvou-ws-b'), true, '替代草稿绑定 B');
  const newWrite = rt.api.setDraftMode('plan');
  await new Promise(resolve => { setTimeout(resolve, 0); });
  assert.equal(pending.set.length, 2, 'precondition: 替代草稿写已发起');
  pending.set[1]({ work: 'auto', code: 'plan' });
  await new Promise(resolve => { setTimeout(resolve, 0); });
  assert.equal(pending.get.length, 1, 'precondition: 替代草稿对账读在途');
  pending.get[0]({ work: 'auto', code: 'plan' });
  await newWrite;
  assert.equal(rt.state.modeState.mode, 'plan', 'precondition: 替代草稿展示 plan');
  assert.equal(rt.state.pendingDraftMode, 'plan', 'precondition: 替代草稿暂存自己的选择 plan');
  // 旧草稿的写最后提交：存储终值 code=yolo
  pending.set[0]({ work: 'auto', code: 'yolo' });
  await new Promise(resolve => { setTimeout(resolve, 0); });
  assert.equal(pending.get.length, 2, 'precondition: 旧草稿对账读在途');
  pending.get[1]({ work: 'auto', code: 'yolo' });
  await oldWrite;
  assert.equal(rt.state.modeDefaults.code, 'yolo', '存储权威读落定终值 yolo');
  assert.equal(rt.state.modeState.mode, 'yolo', '选择器显示终值 yolo');
  assert.equal(rt.state.pendingDraftMode, 'yolo', '替代草稿的暂存随展示收敛，不留陈旧 plan');
});

// 源码 pin（zhuowp 6349551222 P2 #2）：绑定变更清理必须覆盖直接换绑，
// 不是仅解绑；成功回包/对账落镜必须带无竞争确认回退与读失败重试。
{
  const sessionsSource = readApp('src', 'platform', 'tauri', 'bridge', 'sessions.js');
  const directSwitchClear = sessionsSource.match(/if \(!state\.draftWorkspacePath \|\| previousWorkspacePath !== state\.draftWorkspacePath\) \{\s*\n\s*state\.pendingDraftMode = null;\s*\n\s*\}/);
  assert.ok(directSwitchClear,
    'sessions: setDraftWorkspace 必须在解绑或直接换绑时都清空 pendingDraftMode（同路径重选保留）');
  const tauri = readApp('src', 'platform', 'tauri', 'bridge', 'interaction.js');
  const web = readApp('src', 'platform', 'web', 'bridge.js');
  assert.ok(/function bookUncontestedResponse\(/.test(tauri) && /modeDefaultsWriteInFlight !== 1/.test(tauri),
    'tauri interaction: 必须有无竞争成功回包确认回退（in-flight 门）');
  assert.ok(/function bookUncontestedResponse\(/.test(web) && /modeDefaultsWriteInFlight !== 1/.test(web),
    'web bridge: 必须有无竞争成功回包确认回退（in-flight 门）');
  assert.ok(/if \(attempt < 2\) continue;/.test(tauri) && /if \(attempt < 2\) continue;/.test(web),
    '双桥对账读失败必须重试');
  assert.ok(/function revalidateDraftStage\(/.test(tauri) &&
    /revalidateDraftStage\(\);/.test(tauri),
    'tauri interaction: 非 owner 草稿已有暂存必须在权威落镜时重新校验');
}

// ── zhuowp 16:53Z P2 #1 / JensenChen28 16:23Z P2：迟到回包的「无竞争」必须
// 看整个生命周期，而不是回退时刻的 in-flight 计数。旧写与最新写重叠：旧写
// 最后提交并由成功对账刷新了展示后，延迟的最新写回包（其快照早于旧写提交）
// 对账读失败不得覆盖已确认的新值。变异判别：去掉 lifetime-overlap 门 →
// 回退时刻只剩最新写（in-flight=1）、epoch/收据都匹配 → 镜像被旧快照覆盖回
// auto → 双桥用例红。
for (const [label, boot] of [
  ['tauri', (responder) => { const rt = loadTauriInteraction(responder); return { rt, state: () => rt.state, run: (t) => rt.api.setDraftMode(t), read: () => rt.state.modeDefaults.work, mode: () => rt.state.modeState.mode }; }],
  ['web', (responder) => { const rt = bootWebBridge(responder); return { rt, state: () => rt.view(), run: (t) => rt.flat.setDraftMode(t), read: () => rt.view().modeDefaults.work, mode: () => rt.view().modeState.mode }; }],
]) {
  test(`${label}: 重叠旧写最后提交并由对账确认后，迟到回包读失败不得回退`, async () => {
    const pendingSets = [];
    const pendingGets = [];
    let failGets = false;
    const tick = () => new Promise(resolve => { setTimeout(resolve, 0); });
    const h = boot((name) => {
      if (name === 'set_mode_default') return new Promise(resolve => { pendingSets.push(resolve); });
      if (name === 'get_mode_defaults') {
        if (failGets) return Promise.reject(new Error('read timed out'));
        return new Promise(resolve => { pendingGets.push(resolve); });
      }
      return Promise.resolve(label === 'tauri' ? { mode: 'yolo', multi_agent: false } : null);
    });
    const first = h.run('plan');
    await tick();
    const second = h.run('auto');
    await tick();
    assert.equal(pendingSets.length, 2, 'precondition: 两次保存重叠在途');
    // 旧写（先发起）最后提交，其回包先到：epoch 过期臂走权威对账，存储终值 plan。
    pendingSets[0]({ work: 'plan', code: null });
    await tick();
    assert.equal(pendingGets.length, 1, 'precondition: 旧写对账读在途');
    pendingGets[0]({ work: 'plan', code: null });
    await first;
    assert.equal(h.read(), 'plan', 'precondition: 旧写最后提交经对账确认 plan');
    assert.equal(h.mode(), 'plan', 'precondition: 展示已确认 plan');
    // 最新写（后发起）的回包延迟到达，携带它较早提交时的快照 auto；其读失败。
    failGets = true;
    pendingSets[1]({ work: 'auto', code: null });
    await second;
    assert.equal(h.read(), 'plan', '重叠写回包不是可确认终值：不得覆盖已确认的 plan');
    assert.equal(h.mode(), 'plan', '展示必须保持已对账确认的 plan');
  });

  test(`${label}: 被新读取代的失败读重试不得丢弃新写的成功权威读`, async () => {
    const pendingSets = [];
    const pendingGets = [];
    const tick = () => new Promise(resolve => { setTimeout(resolve, 0); });
    const h = boot((name) => {
      if (name === 'set_mode_default') return new Promise(resolve => { pendingSets.push(resolve); });
      if (name === 'get_mode_defaults') {
        return new Promise((resolve, reject) => { pendingGets.push({ resolve, reject }); });
      }
      return Promise.resolve(label === 'tauri' ? { mode: 'yolo', multi_agent: false } : null);
    });
    const first = h.run('plan');
    await tick();
    assert.equal(pendingSets.length, 1, 'precondition: 首次保存在途');
    pendingSets[0]({ work: 'plan', code: null });
    await tick();
    assert.equal(pendingGets.length, 1, 'precondition: 首次对账读在途');
    const second = h.run('plan');
    await tick();
    assert.equal(pendingSets.length, 2, 'precondition: 第二次保存在途');
    pendingSets[1]({ work: 'plan', code: null });
    await tick();
    assert.equal(pendingGets.length, 2, 'precondition: 第二次对账读已接管');
    // 第一次读在第二次读接管之后失败。
    pendingGets[0].reject(new Error('read timed out'));
    await tick();
    // 第二次读仍持有所有权：其成功结果不得被旧读的重试作废。
    assert.equal(pendingGets.length, 2, '被取代的失败读不得再发起重试抢占序列');
    pendingGets[1].resolve({ work: 'plan', code: null });
    await Promise.allSettled([first, second]);
    await tick();
    assert.equal(h.read(), 'plan', '第二次成功保存的权威读必须落镜（不得滞留旧 yolo）');
    assert.equal(h.mode(), 'plan', '展示必须收敛到新保存值 plan');
    // 清理任何仍被旧实现发起的重试读，避免悬挂 promise。
    for (const pending of pendingGets.slice(2)) pending.resolve({ work: 'plan', code: null });
    await tick();
    await Promise.allSettled([first, second]);
  });
}
