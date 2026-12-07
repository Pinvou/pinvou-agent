/**
 * 会话管理导航竞态回归测试（PR #257 三审）：ensureSession / archiveSession
 * 的「null → null」导航窗口——用户再进草稿（enterDraft）时 activeSessionId
 * 保持 null 但 sessionSwitchRequestToken 已前移，仅判 activeSessionId 的
 * 守卫拦不住在途异步操作劫持新草稿。修复：请求开始时捕获导航 token，
 * 写入/回滚前连同 activeSessionId 一起校验。
 *
 * 覆盖 tauri 桥（platform/tauri/bridge/sessions.js，factory 注入依赖）；
 * web 桥镜像守卫由 session_nav_race_web.test.mjs 锁定。此前 sessions.js
 * 因「依赖太重」只靠代码审查（见 memory_personas_race.test.mjs 头注释），
 * 三审后注入面已验证可单测，补上可执行回归。
 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import { isActiveChildRecoveryNotice } from '../src/features/conversation/model-recovery.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const bridgeDir = path.join(here, '..', 'src', 'platform', 'tauri', 'bridge');

/** vm 装载 sessions.js factory，注入最小依赖面。 */
function loadSessionsFeature(overrides) {
  const root = { PinvouModelRecovery: { isActiveChildRecoveryNotice } };
  const src = fs.readFileSync(path.join(bridgeDir, 'sessions.js'), 'utf8');
  vm.runInNewContext(fs.readFileSync(path.join(bridgeDir, '..', '..', '..', 'shared', 'bridge-shared-helpers.js'), 'utf8') + '\n' + src, { window: root, globalThis: root, setTimeout, clearTimeout });
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__.sessions;
  const state = {
    activeSessionId: null,
    messages: [], chatItems: [], artifacts: [], queued: [],
    sessions: [], archivedSessions: [],
    scheduledTaskRecentRuns: [], scheduledTaskRuns: [],
    modeState: { mode: 'yolo', multiAgent: false },
    modeDefaults: { work: 'yolo', code: 'yolo' },
    modeLane: 'work',
    draftEpoch: 0,
    composerDraft: '',
    pendingDraftMultiAgent: false,
    scheduledRunContext: null,
    scheduledTaskPendingGuide: null,
    mountedCollections: [],
    mountedCollectionsRevision: 0,
    busy: false,
    thinking: false,
    tokens: { input: 0, max: 0 },
    turnTimeline: [],
    activeTurnTimelineId: null,
    personaEvents: [],
    pinvouReviews: [],
    pinvouSceneEvents: [],
  };
  const sessionStates = {};
  const deferreds = {};
  const calls = { invoke: [] };
  const api = factory(Object.assign({
    state,
    sessionStates,
    notify() { calls.notify = (calls.notify || 0) + 1; },
    listen: null,
    bt(key) { return key; },
    addSystemItem(text) { state.chatItems.push({ type: 'system', text, id: 'sys-' + (state.chatItems.length + 1) }); },
    addChatItem(item) { item.id = item.id || ('item-' + (state.chatItems.length + 1)); state.chatItems.push(item); },
    timeStr() { return ''; },
    invoke(name) {
      calls.invoke.push(name);
      if (deferreds[name] && deferreds[name].promise) return deferreds[name].promise;
      return Promise.resolve({});
    },
    runSyncOnSession(sid, fn) { fn(); },
    persistMessagesFor() {},
    resetPendingAssistant() {},
    stopThinking() {},
    rerenderFromMessages() {},
    syncModeState() { return Promise.resolve(); },
    applyAuthoritativeModeState() {},
    currentDraftModeState() { return { mode: 'yolo', multiAgent: false }; },
    syncActivePersona() { return Promise.resolve(); },
    syncMountedCollection() { return Promise.resolve(); },
    reconcileArtifacts() {},
    loadSessionModel() { return Promise.resolve(); },
    clearScheduledTaskSelection() {},
    invalidateScheduledRecentRunsForSession() {},
    refreshHistoryListForRun() { return Promise.resolve(); },
    turnUsageDirty: false,
    basename(p) { return String(p || '').split('/').pop(); },
    isAbsPath() { return false; },
    filterSessionArtifacts(list) { return list; },
    scheduleShellPoll() {},
    setScheduledTaskError() {},
    userMessageDisplayText(t) { return t; },
    loadMemoryOverview() { return Promise.resolve(); },
    isScheduledRunSession(id) { return String(id || '').indexOf('sched-') === 0; },
    invalidateScheduledTaskReads() {},
    applyScheduledRunViewed() {},
    loadScheduledTaskRecentRuns() { return Promise.resolve(); },
    scheduledRunSessionOwners: {},
    personaPlaceholderTitles: {},
  }, overrides || {}));
  return {
    api, state, sessionStates, calls, root,
    defer(name) {
      // 每次创建全新对象：同一 invoke 名的第二次 defer 不得覆盖第一次的 resolve。
      const d = {};
      d.promise = new Promise((resolve, reject) => { d.resolve = resolve; d.reject = reject; });
      deferreds[name] = d;
      return d;
    },
  };
}

// ── ensureSession：再进草稿不劫持 ──────────────────────────

test('desktop recovery slow disk hydration retains a cached child notice of a terminal run', async () => {
  let renders = 0;
  const rt = loadSessionsFeature({ rerenderFromMessages() { renders += 1; } });
  rt.state.activeSessionId = 'other';
  rt.sessionStates['scheduled-child'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{ id: 101, type: 'system', text: 'Waiting child', turnErrorNotice: true,
      modelRecovery: { agent_id: 'child', operation_id: 'recovery-1', state: 'waiting' } }],
  };
  const load = rt.defer('load_session');
  const result = rt.api.openScheduledRunChat({
    sessionId: 'scheduled-child', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' });
  load.resolve({ metadata: { id: 'scheduled-child' }, messages: [], artifacts: [] });
  assert.equal(await result, true);
  assert.equal(rt.calls.invoke.filter(name => name === 'load_session').length, 1);
  assert.equal(renders, 1, 'terminal reopening must really rebuild the durable presentation');
  assert.equal(rt.state.chatItems.filter(isActiveChildRecoveryNotice).length, 1);
});

test('new draft cannot revive an older coalesced draft creation', async () => {
  const rt = loadSessionsFeature();
  const creation = rt.defer('create_session');
  const first = rt.api.ensureSession();
  await rt.api.createNewSession();
  const second = rt.api.ensureSession();
  creation.resolve({ id: 'old-local' });
  assert.equal(await first, null);
  assert.equal(await second, null);
  assert.equal(rt.state.activeSessionId, null);
});

// ── materializeSession 草稿内容保护（round-38 review P2，诊断直达）──
// 设备页排查动作在 prompt 采样 resolve 后才物化；等待窗口里用户新建对话并
// 输入未发送文本 / 选了工作目录时，enterDraft 的工作集清空会把内容原地吞掉。
// protectUserDraft 见「未物化草稿 + 用户内容」必须拒答 null，内容原地保留。

test('protected materialization refuses a content-bearing draft and keeps text and workspace', async () => {
  const rt = loadSessionsFeature();
  rt.state.composerDraft = '采样窗口里新写的未发送草稿';
  rt.state.draftWorkspacePath = '/tmp/选中的工作目录';
  const refused = await rt.api.materializeSession({ protectUserDraft: true });
  assert.equal(refused, null);
  assert.equal(rt.calls.invoke.filter(name => name === 'create_session').length, 0);
  assert.equal(rt.state.composerDraft, '采样窗口里新写的未发送草稿');
  assert.equal(rt.state.draftWorkspacePath, '/tmp/选中的工作目录');
  assert.equal(rt.state.activeSessionId, null);
});

test('protected materialization refuses a workspace-only draft', async () => {
  const rt = loadSessionsFeature();
  rt.state.draftWorkspacePath = '/tmp/ws-only';
  const refused = await rt.api.materializeSession({ protectUserDraft: true });
  assert.equal(refused, null);
  assert.equal(rt.calls.invoke.filter(name => name === 'create_session').length, 0);
  assert.equal(rt.state.draftWorkspacePath, '/tmp/ws-only');
});

test('protected materialization still materializes an empty draft', async () => {
  const rt = loadSessionsFeature();
  const creation = rt.defer('create_session');
  const pending = rt.api.materializeSession({ protectUserDraft: true });
  creation.resolve({ id: 'created-local' });
  assert.equal(await pending, 'created-local');
  assert.equal(rt.state.activeSessionId, 'created-local');
});

test('protected materialization ignores content inside an active session', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = 'local-a';
  rt.state.composerDraft = '活动会话里的未发送文本';
  const creation = rt.defer('create_session');
  const pending = rt.api.materializeSession({ protectUserDraft: true });
  creation.resolve({ id: 'created-local' });
  assert.equal(await pending, 'created-local');
});

test('unprotected materialization keeps the explicit-entry semantics', async () => {
  const rt = loadSessionsFeature();
  rt.state.composerDraft = '显式入口前的旧草稿';
  rt.state.draftWorkspacePath = '/tmp/旧目录';
  const creation = rt.defer('create_session');
  const pending = rt.api.materializeSession();
  creation.resolve({ id: 'created-local' });
  assert.equal(await pending, 'created-local');
  assert.equal(rt.calls.invoke.filter(name => name === 'create_session').length, 1);
});

// ── materializeSession 后台物化（评审 P2 处置）──
// prompt 窗口决算发现用户已切到既有会话 B：B 非空使 protectUserDraft 拦不住，
// 前台物化的 enterDraft + switchActiveTo 会把活动工作集切到新诊断会话并
// notify——订阅快照携带诊断会话的正文，B 的视图在 ChatView 被顶掉。background
// 选项只创建 + 登记（sessionStates buffer + refreshHistoryList 侧栏注册），
// 不进草稿、不切工作集，返回真实 sid 供调用方后台钉定发送。

test('background materialization failure stays silent on the user session', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = 'local-b';
  rt.state.chatItems = [{ type: 'user', text: 'B 的正文', id: 'b-1' }];
  const creation = rt.defer('create_session');
  const pending = rt.api.materializeSession({ background: true });
  creation.reject(new Error('backend down'));
  assert.equal(await pending, null, '创建失败按 null 返回，调用方按发送失败契约处理');
  assert.equal(rt.state.activeSessionId, 'local-b', '失败不得改变活动会话');
  assert.equal(rt.state.chatItems.length, 1, '报错卡不得写进用户当前会话正文');
  assert.equal(rt.state.composerDraft, '');
});

// ── 后台物化不得抢占后端活动会话（评审 P2：setActive 契约）──
// 前端工作集停在 B 只是半边契约：create_session 的 set_active 后端缺省
// unwrap_or(true)（src-tauri app/commands/sessions.rs），缺省调用会静默把
// SessionStore.active 切到诊断会话——按活动会话键控的后端操作（定时记忆
// 压缩等）随之改道。桌面桥必须显式 setActive:false，与 Web 宿主
// web_access_create_session（Some(false)）同契；前台物化保持缺省激活不变。

test('background materialization invokes create_session with setActive false', async () => {
  const createCalls = [];
  const rt = loadSessionsFeature({ invoke(name, args) {
    if (name === 'create_session') {
      createCalls.push(args);
      return Promise.resolve({ id: 'created-bg' });
    }
    if (name === 'list_sessions') return Promise.resolve([{ id: 'local-b' }, { id: 'created-bg' }]);
    if (name === 'list_archived_sessions') return Promise.resolve([]);
    return Promise.resolve({});
  } });
  rt.state.activeSessionId = 'local-b';
  assert.equal(await rt.api.materializeSession({ background: true }), 'created-bg');
  assert.equal(createCalls.length, 1);
  assert.equal(createCalls[0].setActive, false,
    '后台创建必须显式 setActive:false（后端缺省 unwrap_or(true) 会抢占后端活动会话）');
  // 逐键断言（invoke 参数对象产自 vm realm，不能与测试字面量 deepStrictEqual）：
  // 与前台空草稿物化同参（无目录绑定），且键面无多余项。
  assert.equal(createCalls[0].workspacePath, null);
  assert.equal(createCalls[0].workspaceRoots, null);
  assert.equal(createCalls[0].projectId, null);
  assert.equal(Object.keys(createCalls[0]).length, 4, '参数面无多余键');
  assert.equal(rt.state.activeSessionId, 'local-b', '前端活动目标仍停在 B');
});

test('foreground materialization keeps the backend activation default', async () => {
  const createCalls = [];
  const rt = loadSessionsFeature({ invoke(name, args) {
    if (name === 'create_session') {
      createCalls.push(args);
      return Promise.resolve({ id: 'created-fg' });
    }
    if (name === 'list_sessions' || name === 'list_archived_sessions') return Promise.resolve([]);
    return Promise.resolve({});
  } });
  assert.equal(await rt.api.materializeSession(), 'created-fg');
  assert.equal(createCalls.length, 1);
  assert.notEqual(createCalls[0].setActive, false,
    '前台物化保持后端缺省激活，不得传 setActive:false（负向对照）');
});

test('ensureSession：create_session 等待期间再进草稿 → 不物化、返回 null', async () => {
  const rt = loadSessionsFeature();
  const create = rt.defer('create_session');
  const p = rt.api.ensureSession();
  rt.api.enterDraft(); // 用户在慢 create_session 期间点了「新建对话」（再进草稿）
  create.resolve({ id: 'chat-new' });
  assert.equal(await p, null, '导航 token 已前移，物化必须中止');
  assert.equal(rt.state.activeSessionId, null, '不得劫持用户的新草稿');
  assert.ok(rt.sessionStates['chat-new'], '新会话仍应登记为后台 buffer 等待下次切换');
  assert.equal(rt.sessionStates['chat-new'].loadedFromDisk, true);
});

test('ensureSession：无导航 → 正常物化返回 meta.id', async () => {
  const rt = loadSessionsFeature();
  const create = rt.defer('create_session');
  const p = rt.api.ensureSession();
  create.resolve({ id: 'chat-ok' });
  assert.equal(await p, 'chat-ok');
  assert.equal(rt.state.activeSessionId, 'chat-ok');
});

test('ensureSession：尾部 await 期间再进草稿 → 返回 null 不漂移', async () => {
  const rt = loadSessionsFeature();
  const create = rt.defer('create_session');
  const list = rt.defer('list_sessions'); // 挂住尾部链，制造真实 await 窗口
  const p = rt.api.ensureSession();
  create.resolve({ id: 'chat-tail' });
  await new Promise(r => { setTimeout(r, 0); }); // 物化推进到尾部 refreshHistoryList 并挂起
  rt.api.enterDraft(); // 尾部 await 期间再进草稿：activeSessionId 被 enterDraft 置 null、token 前移
  list.resolve([]);
  assert.equal(await p, null, '尾部窗口的再进草稿同样必须中止物化');
  assert.equal(rt.state.activeSessionId, null);
});

test('ensureSession：create_session 等待期间切到既有会话 → 返回 null（既有行为保持）', async () => {
  const rt = loadSessionsFeature();
  const create = rt.defer('create_session');
  const p = rt.api.ensureSession();
  rt.state.activeSessionId = 'chat-b'; // 用户直接切到既有会话 B
  create.resolve({ id: 'chat-new' });
  assert.equal(await p, null);
  assert.equal(rt.state.activeSessionId, 'chat-b', '不得改写已激活的会话 B');
  assert.ok(rt.sessionStates['chat-new'], '新会话登记为后台 buffer');
});

// ── archiveSession：失败回滚不劫持新草稿 ──────────────────────────

test('archiveSession（普通会话）：归档失败但等待期间再进草稿 → 不回滚 active', async () => {
  const rt = loadSessionsFeature();
  rt.state.sessions = [{ id: 'chat-a', title: 'A' }];
  rt.state.activeSessionId = 'chat-a';
  const set = rt.defer('set_session_archived');
  const p = rt.api.archiveSession('chat-a');
  await new Promise(r => { setTimeout(r, 0); }); // 推进到 leaveSessionView 已执行（active 已置 null）
  assert.equal(rt.state.activeSessionId, null);
  rt.api.enterDraft(); // 归档等待期间用户再进草稿：token 前移、active 仍为 null
  set.reject(new Error('backend down'));
  assert.equal(await p, false);
  assert.equal(rt.state.activeSessionId, null, '失败回滚不得把用户拽回归档会话（劫持新草稿）');
  assert.equal(rt.state.sessions.length, 1, '会话列表仍按失败语义回滚恢复');
});

test('archiveSession（普通会话）：归档失败且无导航 → 回滚 active（既有行为保持）', async () => {
  const rt = loadSessionsFeature();
  rt.state.sessions = [{ id: 'chat-a', title: 'A' }];
  rt.state.activeSessionId = 'chat-a';
  const set = rt.defer('set_session_archived');
  const p = rt.api.archiveSession('chat-a');
  await new Promise(r => { setTimeout(r, 0); });
  set.reject(new Error('backend down'));
  assert.equal(await p, false);
  assert.equal(rt.state.activeSessionId, 'chat-a', '无新导航时仍应回滚恢复 active');
});

test('archiveSession（scheduled run）：归档失败但等待期间再进草稿 → 不回滚 active/context', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = 'sched-run-1';
  rt.state.scheduledRunContext = { sessionId: 'sched-run-1' };
  rt.state.scheduledTaskRecentRuns = [{ sessionId: 'sched-run-1', runId: 'run-1' }];
  const set = rt.defer('set_session_archived');
  const p = rt.api.archiveSession('sched-run-1');
  await new Promise(r => { setTimeout(r, 0); });
  assert.equal(rt.state.activeSessionId, null);
  rt.api.enterDraft(); // 等待期间再进草稿
  set.reject(new Error('backend down'));
  assert.equal(await p, false);
  assert.equal(rt.state.activeSessionId, null, '失败回滚不得劫持新草稿');
  assert.equal(rt.state.scheduledRunContext, null, 'context 也不得成对回滚');
});

test('archiveSession（scheduled run）：归档失败且无导航 → active/context 成对回滚（既有行为保持）', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = 'sched-run-1';
  rt.state.scheduledRunContext = { sessionId: 'sched-run-1' };
  rt.state.scheduledTaskRecentRuns = [{ sessionId: 'sched-run-1', runId: 'run-1' }];
  const set = rt.defer('set_session_archived');
  const p = rt.api.archiveSession('sched-run-1');
  await new Promise(r => { setTimeout(r, 0); });
  set.reject(new Error('backend down'));
  assert.equal(await p, false);
  assert.equal(rt.state.activeSessionId, 'sched-run-1', '无新导航时成对回滚');
  assert.deepEqual(rt.state.scheduledRunContext, { sessionId: 'sched-run-1' });
});


// Coalesced callers still own the same draft token; a later user navigation
// owns a different one. One native command response shape is exercised here
// (`set_session_model` from LOCAL_CONFIG): this tree throws
// "unsupported model selection source" for any other source
// (bridge/sessions.js:666-672), so the loop holds a single entry and adding a
// second shape would fail rather than widen coverage.
for (const [source, command, modelRef] of [
  ['LOCAL_CONFIG', 'set_session_model', {
    source: 'LOCAL_CONFIG', saved_model_id: 'local-config',
  }],
]) {
  for (const rejectSelection of [false, true]) {
    for (const navigateAway of [false, true]) {
      test(`coalesced typed selection keeps its renewed navigation owner: ${source}/${rejectSelection ? 'reject' : 'resolve'}/${navigateAway ? 'new-draft' : 'current'}`, async () => {
        const rt = loadSessionsFeature();
        rt.state.pendingDraftModelRef = modelRef;
        rt.state.composerDraft = 'owned typed draft';
        const originalEpoch = rt.state.draftEpoch;
        const creation = rt.defer('create_session');
        const selection = rt.defer(command);
        const first = rt.api.ensureSession();
        const second = rt.api.ensureSession();
        assert.equal(rt.calls.invoke.filter(name => name === 'create_session').length, 1);
        creation.resolve({ id: 'typed-created' });
        await new Promise(resolve => { setImmediate(resolve); });
        assert.equal(rt.calls.invoke.filter(name => name === command).length, 1);
        assert.equal(rt.state.activeSessionId, null, 'model confirmation must precede active-session publication');
        assert.equal(rt.state.pendingDraftModelRef, modelRef, 'the uncommitted draft keeps its selection');
        const third = rt.api.ensureSession();
        assert.equal(rt.calls.invoke.filter(name => name === 'create_session').length, 1);
        if (navigateAway) {
          await rt.api.createNewSession();
          rt.state.composerDraft = 'later user draft';
        }
        const navigationEpoch = rt.state.draftEpoch;
        if (rejectSelection) selection.reject(new Error('controlled model selection rejection'));
        else selection.resolve(null);
        const ids = await Promise.all([first, second, third]);
        assert.deepEqual(ids, navigateAway || rejectSelection ? [null, null, null] : ['typed-created', 'typed-created', 'typed-created']);
        assert.equal(rt.calls.invoke.filter(name => name === 'delete_session').length, rejectSelection && !navigateAway ? 1 : 0);
        if (navigateAway) {
          assert.equal(rt.state.activeSessionId, null);
          assert.equal(rt.state.draftEpoch, navigationEpoch);
          assert.equal(rt.state.composerDraft, 'later user draft');
          assert.equal(rt.state.pendingDraftModelRef, null);
        } else if (rejectSelection) {
          assert.equal(rt.state.activeSessionId, null);
          assert.equal(rt.state.draftEpoch, originalEpoch, 'a rejected unpublished session never consumed the draft');
          assert.equal(rt.state.composerDraft, 'owned typed draft');
          assert.deepEqual(rt.state.pendingDraftModelRef, modelRef);
        } else {
          assert.equal(rt.state.activeSessionId, 'typed-created');
          assert.deepEqual(rt.state.currentSessionModelRef, modelRef);
        }
      });
    }
  }
}

for (const [source, command, modelRef] of [
  ['LOCAL_CONFIG', 'set_session_model', { source: 'LOCAL_CONFIG', saved_model_id: 'intended-local-model' }],
]) {
  for (const outcome of ['resolve', 'reject', 'new-choice-resolve', 'new-choice-reject', 'new-workspace-resolve', 'new-workspace-reject']) {
    const rejected = outcome.endsWith('reject');
    const newChoice = outcome.startsWith('new-choice');
    const newWorkspace = outcome.startsWith('new-workspace');
    test(`real chat sends wait for draft model confirmation: ${source}/${outcome}`, async () => {
      const rt = loadSessionsFeature();
      rt.state.attachments = [];
      rt.state.composerPrefill = { id: 0, text: '' };
      rt.state.pendingDraftModelRef = modelRef;
      if (newWorkspace) rt.api.setDraftWorkspace('/public/old', { projectId: 'old-project' });
      vm.runInNewContext(fs.readFileSync(path.join(bridgeDir, 'chat.js'), 'utf8'), {
        window: rt.root, console, setTimeout, clearTimeout,
      });
      const transportCalls = [];
      const chat = rt.root.__PINVOU_TAURI_BRIDGE_FEATURES__.chat({
        state: rt.state, sessionStates: rt.sessionStates,
        ensureSession: rt.api.ensureSession, getBuffer: rt.api.getBuffer,
        turnUsageDirty: {}, personaPlaceholderTitles: {}, itemIdSeq: 0,
        notify() {}, safeConsoleInfo() {}, bt: key => key,
        runSyncOnSession: (_id, fn) => fn(), startThinking() {}, touchSessionBuffer() {},
        async invoke(name, args) { transportCalls.push({ name, args }); return null; },
      });
      const creation = rt.defer('create_session');
      const selection = rt.defer(command);
      const first = chat.sendMessage('first user message', {});
      creation.resolve({ id: 'typed-pending' });
      await new Promise(resolve => { setImmediate(resolve); });
      const second = chat.sendMessage('second user message', {});
      await new Promise(resolve => { setImmediate(resolve); });
      assert.equal(rt.state.activeSessionId, null);
      assert.equal(transportCalls.length, 0, 'neither send reaches chat/steer IPC before confirmation');
      assert.equal(rt.calls.invoke.filter(name => name === 'create_session').length, 1);
      chat.setComposerDraft('third text not submitted');
      const nextRef = { source: 'LOCAL_CONFIG', saved_model_id: 'later-explicit-choice' };
      if (newChoice) rt.state.pendingDraftModelRef = nextRef;
      if (newWorkspace) rt.api.setDraftWorkspace('/public/new', {
        projectId: 'new-project', workspaceRoots: ['/public/new', '/public/extra'],
      });
      if (rejected) selection.reject(new Error('controlled model rejection'));
      else selection.resolve(null);
      const results = await Promise.all([first, second]);
      if (rejected || newChoice || newWorkspace) {
        assert.deepEqual(results, ['restored', 'restored']);
        assert.equal(transportCalls.length, 0);
        assert.equal(rt.state.activeSessionId, null);
        assert.ok(rt.state.composerPrefill.text.includes('first user message'));
        assert.ok(rt.state.composerPrefill.text.includes('second user message'));
        assert.ok(rt.state.composerPrefill.text.includes('third text not submitted'));
        if (newChoice) assert.equal(rt.state.pendingDraftModelRef, nextRef);
        if (newWorkspace) {
          assert.equal(rt.state.draftWorkspacePath, '/public/new');
          assert.equal(rt.state.draftProjectId, 'new-project');
          assert.deepEqual(rt.state.draftWorkspaceRoots, ['/public/new', '/public/extra']);
        }
      } else {
        assert.equal(results[0], true);
        assert.equal(rt.state.activeSessionId, 'typed-pending');
        assert.equal(rt.state.currentSessionModelRef, modelRef);
        assert.ok(transportCalls.some(call => call.name === 'chat' && call.args.sessionId === 'typed-pending'));
        assert.ok(transportCalls.some(call => call.name === 'steer_chat'
          && call.args.sessionId === 'typed-pending' && call.args.content === 'second user message'));
        assert.equal(chat.getComposerDraft(), 'third text not submitted');
        assert.equal(rt.sessionStates['typed-pending'].composerDraft, 'third text not submitted');
      }
    });
  }
}

// ── Late background reads (2026-11-28 review P2): batch sequence gates the
// write ──
// Two background reads of the same idle session can be in flight at once (the
// session-event path and the aux path trigger independently). Both are
// legitimate snapshots: the read pipeline DOES have a version check — the
// `transcript_revision` barrier in tauri/bridge.js (~1524) plus its
// message-count / assistant-identity fallback — but that check only compares
// each read against the expected committed revision. It does not order two
// concurrent reads of the same session against each other, which is exactly
// what bridge/sessions.js:263 states ("两次读取各自的三段读取都能通过版本核对").
// The batch sequence is therefore the only write-eligibility credential: the
// older read may return after the newer one has committed and would otherwise
// roll the cached body and timeline back. Each read takes its batch sequence
// when it starts and, before committing, confirms it is still the most
// recently started read; otherwise it is abandoned. If the session moves to
// the foreground while a read is in flight, write eligibility belongs to the
// foreground path and background reads never commit.
test('a late background read must not roll a newer committed buffer back', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = 'local-a';
  rt.state.sessions = [{ id: 'bg-edit', message_count: 2 }];
  const oldLoad = rt.defer('load_session');
  const first = rt.api.ensureSessionBufferLoaded('bg-edit');
  const newLoad = rt.defer('load_session');
  const second = rt.api.ensureSessionBufferLoaded('bg-edit');
  // 后发起的读取(新快照)先返回并提交。
  newLoad.resolve({ metadata: { id: 'bg-edit', message_count: 2 }, messages: [
    { role: 'user', content: [{ type: 'text', text: '编辑后的问题' }] },
    { role: 'assistant', content: [{ type: 'text', text: '新的回答' }] },
  ], transcript_revision: 'r2' });
  const newTimeline = rt.defer('get_session_timeline');
  await Promise.resolve();
  newTimeline.resolve([{ turn_id: 't-new', event: 'user_start', timestamp: 10, ts: '1970-01-01T00:00:10Z' }]);
  await second;
  const buf = rt.sessionStates['bg-edit'];
  assert.equal(buf.messages[0].content[0].text, '编辑后的问题',
    'the newer read commits its fresh body');
  assert.equal(buf.turnTimeline.length, 1,
    'the newer read keeps its validated timeline');
  // 先发起的读取(旧快照,内容更多以免命中计数早退)此后才返回:批次序已
  // 让位,不得把缓存退回旧正文和时间线。
  oldLoad.resolve({ metadata: { id: 'bg-edit', message_count: 3 }, messages: [
    { role: 'user', content: [{ type: 'text', text: '旧问题' }] },
    { role: 'assistant', content: [{ type: 'text', text: '旧回答' }] },
    { role: 'user', content: [{ type: 'text', text: '旧问题二' }] },
  ], transcript_revision: 'r1' });
  const oldTimeline = rt.defer('get_session_timeline');
  await Promise.resolve();
  oldTimeline.resolve([{ turn_id: 't-old', event: 'user_start', timestamp: 5, ts: '1970-01-01T00:00:05Z' }]);
  await first;
  assert.equal(buf.messages[0].content[0].text, '编辑后的问题',
    'a late read whose batch seq was superseded must not roll the cache back to the older body');
  assert.equal(buf.turnTimeline.length, 1,
    'the late read must not restore its older timeline either');
});

// 负向对照（round-941 review M2-3）：上面的「转前台必须放弃」是单向断言——
// 把提交资格写成 `if (loadSeq !== buf.backgroundLoadSeq || true) return;`
// （无条件拒绝一切后台读取）同样能通过。本腿锁定守卫的另一向：会话始终留在
// 后台、批次序也仍是最新一次读取时，读取必须真的提交正文并置 loadedFromDisk。
// 无条件拒绝会在这里变红，从而把「守卫」与「什么都拒绝」区分开。
test('a background read that still owns the write credential must commit', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = 'local-a'; // 目标会话全程留在后台
  rt.state.sessions = [{ id: 'bg-edit', message_count: 2 }];
  const load = rt.defer('load_session');
  const pending = rt.api.ensureSessionBufferLoaded('bg-edit');
  load.resolve({ metadata: { id: 'bg-edit', message_count: 2 }, messages: [
    { role: 'user', content: [{ type: 'text', text: '后台问题' }] },
    { role: 'assistant', content: [{ type: 'text', text: '后台回答' }] },
  ], transcript_revision: 'r1' });
  const timeline = rt.defer('get_session_timeline');
  await Promise.resolve();
  timeline.resolve([{ turn_id: 't-bg', event: 'user_start', timestamp: 7, ts: '1970-01-01T00:00:07Z' }]);
  await pending;
  const buf = rt.sessionStates['bg-edit'];
  assert.equal(buf.messages.length, 2,
    'a read whose batch seq still matches and whose session never went foreground must commit its body');
  assert.equal(buf.messages[0].content[0].text, '后台问题',
    'the committed body is the snapshot this read fetched');
  assert.equal(buf.turnTimeline.length, 1,
    'the committed timeline is the one this read validated');
  assert.equal(buf.loadedFromDisk, true,
    'a committed read must mark the buffer disk-loaded');
});

test('a background read that lost the session to the foreground must not commit', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = 'local-a';
  rt.state.sessions = [{ id: 'bg-edit', message_count: 2 }];
  const load = rt.defer('load_session');
  const pending = rt.api.ensureSessionBufferLoaded('bg-edit');
  // 读取在途期间用户切到该会话:写入资格归前台路径。
  rt.state.activeSessionId = 'bg-edit';
  load.resolve({ metadata: { id: 'bg-edit', message_count: 2 }, messages: [
    { role: 'user', content: [{ type: 'text', text: '旧问题' }] },
    { role: 'assistant', content: [{ type: 'text', text: '旧回答' }] },
  ], transcript_revision: 'r1' });
  const timeline = rt.defer('get_session_timeline');
  await Promise.resolve();
  timeline.resolve([]);
  await pending;
  const buf = rt.sessionStates['bg-edit'];
  assert.equal(buf.messages.length, 0,
    'a read that started in the background must not write a session now owned by the foreground path');
  assert.equal(buf.loadedFromDisk, false,
    'the abandoned read must not mark the buffer disk-loaded either');
});

// ── web 镜像已知缺陷台账（round-941 review X4-6）───────────────────────────
// 本文件只锁定 tauri lane（platform/tauri/bridge/sessions.js）。web 桥
// （platform/web/bridge.js）是独立文本镜像，以下四处 hydration 缺陷在本树
// 尚未修复，因此无法写成会红的断言——改成 test.todo 显式登记：缺陷修好或
// 回退时这里会变成需要处理的待办，而不是继续静默。test.todo 不计入 pass/fail。
// 修好后请把对应条目换成真正的 test(...)（并把本注释一并删掉）。

// 缺陷 1：start=-1 哨兵丢弃缺失。tauri sessions.js:884 在 mergeHydratedChatItems
// 里 `if (range && range.start < 0) return;`——轮次身份核验失败的保留条目直接
// 丢弃，绝不追加到会话末尾；web bridge.js:2207-2258 的同名函数没有这一行。
test.todo('web: mergeHydratedChatItems must drop start=-1 sentinel items (bridge.js:2207-2258 vs tauri sessions.js:884)');

// 缺陷 2：loadedFromDisk 与 loadWorkingSetFrom 顺序颠倒。tauri sessions.js:1040-1041
// 先 `sessionStates[id].loadedFromDisk = true;` 再 `loadWorkingSetFrom(...)`；web
// bridge.js:2412-2415 反过来（先镜像、且中间还插了一次 state.messages 赋值），
// 活动工作集会一直持有未确认标记——首载历史后立即中断时已确认序号记录不上。
test.todo('web: slow-path rehydration must set loadedFromDisk before mirroring the working set (bridge.js:2412-2415 vs tauri sessions.js:1040-1041)');

// 缺陷 3：缺少 backgroundLoadSeq 批次序守卫。tauri sessions.js:266,267,275,295,304,307
// 取批次序并在新读取发起后放弃旧读取；web bridge.js:1336-1385 的
// ensureSessionBufferLoaded 完全没有 backgroundLoadSeq，两次并发后台读取的
// 旧快照可以回退缓存正文与时间线。
test.todo('web: ensureSessionBufferLoaded must gate commits on a backgroundLoadSeq batch sequence (bridge.js:1336-1385 vs tauri sessions.js:266,267,275,295,304,307)');

// 缺陷 4：缺少提交时刻的前台复核。web bridge.js:1336-1385 只在入口处
// `if (sid === state.activeSessionId) return;`，辅助读取窗口内会话转入前台后
// 仍会提交；tauri 在最后一次 await 之后复核 `sid === state.activeSessionId`。
test.todo('web: ensureSessionBufferLoaded must re-check foreground ownership at commit time (bridge.js:1336-1385 vs tauri sessions.js:295,307)');
