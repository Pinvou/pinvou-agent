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

const here = path.dirname(fileURLToPath(import.meta.url));
const bridgeDir = path.join(here, '..', 'src', 'platform', 'tauri', 'bridge');

/** vm 装载 sessions.js factory，注入最小依赖面。 */
function loadSessionsFeature(overrides) {
  const root = {};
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
  const calls = { invoke: [], invokeArgs: [] };
  const api = factory(Object.assign({
    state,
    sessionStates,
    notify() { calls.notify = (calls.notify || 0) + 1; },
    listen: null,
    bt(key) { return key; },
    addSystemItem(text) { state.chatItems.push({ type: 'system', text, id: 'sys-' + (state.chatItems.length + 1) }); },
    addChatItem(item) { item.id = item.id || ('item-' + (state.chatItems.length + 1)); state.chatItems.push(item); },
    timeStr() { return ''; },
    invoke(name, args) {
      calls.invoke.push(name);
      calls.invokeArgs.push({ name, args });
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

// ── materializeSession 后台物化（round-39 review P2，zhuowp）──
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

// ── 后台物化不得抢占后端活动会话（review P2，zhuowp：setActive 契约）──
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
// owns a different one. Match the two existing native command response shapes.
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

// ── 冷读窗口核对(2026-11-26 review 指控 1;2026-11-27 评审 P2 指控 1/2)──
// 后台加载必须「先快照 → 再时间线 → 后核对版本」顺序读取,revision 实参用
// `id`(Rust 命令签名 id: String;sessionId 会被当作缺参拒绝,读取失败按
// 「缺 revision」放行使核对静默失效);整对验收通过才改写缓存,重试仍不一致
// 时换用重读快照并放弃时间线(省略无法归属的徽标)。

// 同步注册六个 deferred:每个名字的第二个 defer 在首个同名 invoke 已被消费
// 之后才覆盖注册表,微任务级联按「resolve 即触发下一个 await」推进,全部
// 调用点确定可命中各自的 deferred(首个 load_session 在 api 调用时同步发出)。
// eslint-disable-next-line no-unused-vars -- 移植的回归场景驱动器暂未接线，保留实现与场景注释供后续接线
function driveBackgroundReads(rt, revisions) {
  const firstLoad = rt.defer('load_session');
  const firstTimeline = rt.defer('get_session_timeline');
  const firstRevision = rt.defer('get_session_transcript_revision');
  const p = rt.api.ensureSessionBufferLoaded('bg-edit');
  firstLoad.resolve({ metadata: { id: 'bg-edit', message_count: 2 }, messages: [
    { role: 'user', content: [{ type: 'text', text: '旧问题' }] },
    { role: 'assistant', content: [{ type: 'text', text: '旧回答' }] },
  ], transcript_revision: 'r1' });
  firstTimeline.resolve([{ turn_id: 't-live', event: 'user_start', live: true }]);
  firstRevision.resolve(revisions.first);
  const retryLoad = rt.defer('load_session');
  const retryTimeline = rt.defer('get_session_timeline');
  const retryRevision = rt.defer('get_session_transcript_revision');
  retryLoad.resolve({ metadata: { id: 'bg-edit', message_count: 2 }, messages: [
    { role: 'user', content: [{ type: 'text', text: '编辑后的问题' }] },
    { role: 'assistant', content: [{ type: 'text', text: '新的回答' }] },
  ], transcript_revision: revisions.secondSnapshot });
  retryTimeline.resolve([{ turn_id: 't-live2', event: 'user_start', live: true }]);
  retryRevision.resolve(revisions.second);
  return p;
}

// ── 迟到的后台读取(2026-11-28 review P2):提交按批次序验收写入资格 ──
// 同一空闲会话并发两次后台读取(会话事件与辅助链路各自触发):各自的三段
// 读取都能通过版本核对,但先发起的快照更旧;旧结果在新结果之后返回并提交,
// 缓存正文和时间线整体回退。读取发起即取批次序,提交前确认仍是最新一次
// 发起的读取,否则放弃——写入资格归最新读取;读取在途期间会话转入前台
// (active)的,提交资格归前台路径,后台读取一律不落盘。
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
  const newRevision = rt.defer('get_session_transcript_revision');
  await Promise.resolve();
  newTimeline.resolve([{ turn_id: 't-new', event: 'user_start', timestamp: 10, ts: '1970-01-01T00:00:10Z' }]);
  newRevision.resolve('r2');
  await second;
  const buf = rt.sessionStates['bg-edit'];
  assert.equal(buf.messages[0].content[0].text, '编辑后的问题',
    'the newer read commits its fresh body');
  assert.equal(buf.turnTimeline.length, 1,
    'the newer read keeps its validated timeline');
  // 先发起的读取(旧快照,内容更多以免命中计数早退)此后才返回并通过自身的
  // 版本核对:批次序已让位,不得把缓存退回旧正文和时间线。
  oldLoad.resolve({ metadata: { id: 'bg-edit', message_count: 3 }, messages: [
    { role: 'user', content: [{ type: 'text', text: '旧问题' }] },
    { role: 'assistant', content: [{ type: 'text', text: '旧回答' }] },
    { role: 'user', content: [{ type: 'text', text: '旧问题二' }] },
  ], transcript_revision: 'r1' });
  const oldTimeline = rt.defer('get_session_timeline');
  const oldRevision = rt.defer('get_session_transcript_revision');
  await Promise.resolve();
  oldTimeline.resolve([{ turn_id: 't-old', event: 'user_start', timestamp: 5, ts: '1970-01-01T00:00:05Z' }]);
  oldRevision.resolve('r1');
  await first;
  assert.equal(buf.messages[0].content[0].text, '编辑后的问题',
    'a late read whose batch seq was superseded must not roll the cache back to the older body');
  assert.equal(buf.turnTimeline.length, 1,
    'the late read must not restore its older timeline either');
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
  const revision = rt.defer('get_session_transcript_revision');
  await Promise.resolve();
  timeline.resolve([]);
  revision.resolve('r1');
  await pending;
  const buf = rt.sessionStates['bg-edit'];
  assert.equal(buf.messages.length, 0,
    'a read that started in the background must not write a session now owned by the foreground path');
  assert.equal(buf.loadedFromDisk, false,
    'the abandoned read must not mark the buffer disk-loaded either');
});

async function waitForInvokeCount(rt, name, count) {
  for (let i = 0; i < 100; i += 1) {
    if (rt.calls.invoke.filter(called => called === name).length >= count) return;
    await Promise.resolve();
  }
  assert.ok(rt.calls.invoke.filter(called => called === name).length >= count,
    `expected the ${count}th ${name} invoke to be issued`);
}

// ── 版本核对失败仍接受他版时间线(2026-11-28 review P2 批8):「旧响应本就
// 没有版本」与「已知版本的核对失败」必须区分 ── 冷读旧正文后若编辑重发已
// 落盘,独立版本查询失败(null)不得当作一致放行:新时间线会配到旧问题(旧
// 问题显示新轮身份与处理中)。快照带修订号而版本查询失败 → 整对重读;重读
// 仍不可证 → 用重读快照(内容更新)、省略时间线;快照本无修订号(旧版后端)
// → 保持放行,不因诊断缺席丢配对。

// 逐拍推进:等第 count 次 name invoke 真正发出再 resolve/reject,保证
// 「被拒 promise 的 await 挂载先于 reject」(否则 unhandledRejection 会让
// 测试文件整体判红,即使子断言全绿),也保证重试轮的 defer 注册晚于上一
// 轮同命令 invoke 的发出(invoke 按「发出时刻」绑定注册表)。
// ── 半成品发布与时间线退回(2026-11-28 review P2 批8):最后一次等待后
// 验证写入资格并一次提交完整快照 ── 此前正文先 hydrate、展示先清空,再逐
// 个 await 辅助读取:窗口内前台快路径会收下「有正文、无时间线」的半成品
// 缓存,回调随后把读取起点的旧时间线盖回直播状态(Completed 退回运行中)。
// ── 运行中恢复的缓存时间线回填(2026-11-28 review P2)── 连续两次无法确认
// 正文版本时,读取流程省略无法配对的时间线;switchToSessionInternal 的运行中
// 恢复分支此前却用旧缓存(liveBuffer.turnTimeline)整体填回空数组——旧轮次
// 的身份和在飞主张(live 行)被显示到新正文上:已收口的旧轮重新显示运行中,
// 锚点越过新正文槽位的记录跌进位置回退池错贴徽标。回填只采用能与当前正文
// 配对、已收口且轮次身份可证实的缓存轮次(2026-11-28 review P2 第二批:编辑
// 重发复用槽位,「已收口+归属键可解析」错把旧失败轮贴到编辑后的新问题上);
// 新鲜读取(核对通过)非空时整表采用,不走回填。
// eslint-disable-next-line no-unused-vars -- 移植的回归场景驱动器暂未接线，保留实现与场景注释供后续接线
function driveLiveHydrateWithRejectedPair(rt, body) {
  const load1 = rt.defer('load_session');
  const pending = rt.api.switchToSessionInternal('sched-a', false, 'test', { hydrateLiveSession: true });
  load1.resolve({ metadata: { id: 'sched-a', message_count: body.length }, messages: body, transcript_revision: 'r1' });
  return (async () => {
    await waitForInvokeCount(rt, 'get_session_timeline', 1);
    rt.defer('get_session_timeline').resolve([{ turn_id: 't-fresh-a', event: 'user_start', live: true }]);
    await waitForInvokeCount(rt, 'get_session_transcript_revision', 1);
    rt.defer('get_session_transcript_revision').resolve('r2');
    await waitForInvokeCount(rt, 'load_session', 2);
    rt.defer('load_session').resolve({ metadata: { id: 'sched-a', message_count: body.length }, messages: body, transcript_revision: 'r2' });
    await waitForInvokeCount(rt, 'get_session_timeline', 2);
    rt.defer('get_session_timeline').resolve([{ turn_id: 't-fresh-b', event: 'user_start', live: true }]);
    await waitForInvokeCount(rt, 'get_session_transcript_revision', 2);
    rt.defer('get_session_transcript_revision').resolve('r3');
    await pending;
  })();
}

// ── 缓存轮次身份核实(2026-11-28 review P2 第二批)── 编辑重发复用原槽位:
// 已收口旧轮的归属键照样解析命中新问题占据的槽位,回填把旧轮次的失败状态、
// ID 和完成时间贴到编辑后的问题上。身份核对两路:缓存快照与当前正文在该槽
// 位的气泡文本一致;同槽位没有更新的 user_start(同一页编辑重发的乐观气泡
// 已把缓存快照文本换成新问题,文本比对证不了异轮,靠同槽位更新的开行证伪)。
// 无法核实的轮次一律省略,权威刷新自愈。
// eslint-disable-next-line no-unused-vars -- 移植的回归场景驱动器暂未接线，保留实现与场景注释供后续接线
function loadLiveHydrateWithTextBubbles() {
  let stateRef = null;
  const rt = loadSessionsFeature({ rerenderFromMessages() {
    // 与真实重建同键同文:可见用户气泡带 messageIndex 与展示文本。
    const st = stateRef;
    st.chatItems = [];
    (st.messages || []).forEach((message, index) => {
      const text = message && message.role === 'user'
        && Array.isArray(message.content) && message.content[0] && message.content[0].text;
      if (text) st.chatItems.push({ type: 'user', messageIndex: index, text: String(text) });
    });
  } });
  stateRef = rt.state;
  return rt;
}
