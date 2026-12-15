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
  const src = readApp('src', 'platform', 'tauri', 'bridge', 'interaction.js');
  vm.runInNewContext(
    readApp('src', 'shared', 'bridge-shared-helpers.js') + '\n' + src,
    { window: root, globalThis: root, localStorage, setTimeout, clearTimeout },
  );
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__.interaction;
  const state = {
    activeSessionId: null,
    messages: [], chatItems: [], artifacts: [], queued: [],
    sessions: [], archivedSessions: [],
    scheduledTaskRecentRuns: [], scheduledTaskRuns: [],
    modeState: { mode: 'yolo', multiAgent: false },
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
  const api = factory({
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
  });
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
    /for \(let attempt = 0; attempt < 3; attempt \+= 1\) \{\s*\n\s*const reconcileSeqAtRead = \+\+modeDefaultsReconcileSeq;\s*\n\s*const epochAtReconcile = modeDefaultsEpoch;\s*\n\s*const receiptsAtRead = modeDefaultsReceiptsLanded;\s*\n\s*try \{\s*\n\s*const defaults = await invoke\("get_mode_defaults"\);\s*\n\s*if \(reconcileSeqAtRead !== modeDefaultsReconcileSeq \|\|\s*\n\s*epochAtReconcile !== modeDefaultsEpoch\) \{\s*\n\s*return;[\s\S]*?if \(receiptsAtRead !== modeDefaultsReceiptsLanded\) \{\s*\n\s*continue;/,
    'web bridge: 对账 helper 必须带 settle 重试（三捕获+窗内落地重读不弃读）',
  );
  // 读权威纪律（web 孪生）：响应载荷不得直订镜像。
  const directBookingWeb = (web.match(/if \(defaults\) state\.modeDefaults = defaults;/g) || []).length;
  assert.equal(directBookingWeb, 0,
    `web bridge: 成功臂不得直订响应载荷（读权威纪律；实得 ${directBookingWeb}）`);
  const landingsWeb = (web.match(/modeDefaultsReceiptsLanded \+= 1;/g) || []).length;
  assert.ok(landingsWeb >= 3,
    `web bridge: 写收据落定计数器必须至少在三处着陆点 bump（实得 ${landingsWeb}）`);
}
{
  const tauri = readApp('src', 'platform', 'tauri', 'bridge', 'interaction.js');
  assert.match(
    tauri,
    /for \(let attempt = 0; attempt < 3; attempt \+= 1\) \{\s*\n\s*const reconcileSeqAtRead = \+\+modeDefaultsReconcileSeq;\s*\n\s*const epochAtReconcile = modeDefaultsEpoch;\s*\n\s*const receiptsAtRead = modeDefaultsReceiptsLanded;\s*\n\s*try \{\s*\n\s*const defaults = await invoke\("get_mode_defaults"\);\s*\n\s*if \(reconcileSeqAtRead !== modeDefaultsReconcileSeq \|\|\s*\n\s*epochAtReconcile !== modeDefaultsEpoch\) \{\s*\n\s*return;[\s\S]*?if \(receiptsAtRead !== modeDefaultsReceiptsLanded\) \{\s*\n\s*continue;/,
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
  rt.state.draftWorkspacePath = '/tmp/pinvou-ws-a';
  const first = rt.api.setDraftMode('yolo');
  const second = rt.api.setDraftMode('plan');
  // 对账读在途窗口内：替代草稿开始（New Chat 等价——draftEpoch 自增），
  // 并换绑新工作区。
  await new Promise(resolve => { setTimeout(resolve, 60); });
  rt.state.draftEpoch = (Number(rt.state.draftEpoch || 0) + 1);
  rt.state.draftWorkspacePath = '/tmp/pinvou-ws-b';
  await Promise.allSettled([first, second]);
  await new Promise(resolve => { setTimeout(resolve, 120); });
  assert.equal(rt.state.pendingDraftMode, null,
    '替代草稿不得继承原草稿的对账暂存（物化消费暂存，跨代写入=脱节）');
  assert.equal(rt.state.modeDefaults.code, 'plan',
    '展示面与存储照常收敛（该断言钉住「只门暂存、不门收敛」）');
});

// 源码 pin（仅 tauri 车道）：两个对账臂（陈旧回执/失败）落镜时都必须同步
// 绑定草稿的暂存选择；web 车道无暂存态（物化直接消费 modeDefaults），无
// 对应物。
{
  const tauriSource = readApp('src', 'platform', 'tauri', 'bridge', 'interaction.js');
  // 对账读已抽取为共享 helper（复杂度门）：暂存同步必须恰在 helper 内一处
  // 且带草稿归属门；三个臂（陈旧回执/失败/快照门失败的成功臂）都必须经
  // helper 对账。
  const syncs = (tauriSource.match(/if \(boundDraft && Number\(state\.draftEpoch \|\| 0\) === draftEpochAtWrite\) \{\s*\n\s*state\.pendingDraftMode = currentDraftModeState\(\)\.mode;/g) || []).length;
  assert.equal(syncs, 1,
    `tauri interaction: 暂存同步必须恰在共享 helper 内一处且带草稿归属门（实得 ${syncs}）`);
  const calls = (tauriSource.match(/await reconcileModeDefaultsFromStorage\(boundDraft, draftEpochAtWrite\);/g) || []).length;
  assert.equal(calls, 3,
    `tauri interaction: 三个臂（陈旧回执/失败/快照门成功的回包）都必须经共享 helper 对账（实得 ${calls}）`);
  // 读权威纪律：成功臂不得直订响应载荷（到达顺序≠提交顺序）——入口后
  // 只允许暂存门控与 bump，镜像一律经 helper 的权威读落定。
  const directBooking = (tauriSource.match(/if \(defaults\) state\.modeDefaults = defaults;/g) || []).length;
  assert.equal(directBooking, 0,
    `tauri interaction: 成功臂不得直订响应载荷（读权威纪律；实得 ${directBooking}）`);
  const stageGate = (tauriSource.match(/if \(boundDraft && Number\(state\.draftEpoch \|\| 0\) === draftEpochAtWrite\) \{\s*\n\s*state\.pendingDraftMode = target;/g) || []).length;
  assert.equal(stageGate, 1,
    `tauri interaction: 成功臂的立即暂存必须带草稿归属门（实得 ${stageGate}）`);
}
