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
  vm.runInNewContext(fs.readFileSync(path.join(bridgeDir, '..', '..', '..', 'shared', 'bridge-shared-helpers.js'), 'utf8') + '\n' + src, { window: root, globalThis: root, setTimeout, clearTimeout, console });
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
    compactingSessions: {},
    compactionStarts: {},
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
    // eslint-disable-next-line no-unused-vars -- test stub / deferred assignment kept
    invoke(name, args) {
      calls.invoke.push(name);
      if (deferreds[name] && deferreds[name].promise) return deferreds[name].promise;
      if (name === 'list_sessions') return Promise.resolve([...state.sessions]);
      if (name === 'list_archived_sessions') return Promise.resolve([...state.archivedSessions]);
      return Promise.resolve({});
    },
    purgeSessionBuffer(id) { delete sessionStates[id]; },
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
    turnUsageDirty: {},
    evictedSessionDrafts: {},
    loadWorkingSetFrom() {},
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
    api, state, sessionStates, calls,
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
  await new Promise(r => { setTimeout(r, 0); }); // materialization advances to the trailing refreshHistoryList and suspends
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
  await new Promise(r => { setTimeout(r, 0); }); // advance until leaveSessionView has run (active already set to null)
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

test('archiveSession（scheduled run）：归档 Err 无淘汰事件、runs 磁盘真值无此 id → 不拽回 ghost，不复活行', async () => {
  // 半提交归档 Err 的形态：session:deleted 未送达，但 runs 回读（定时运行
  // 会话的磁盘真值，refreshHistoryList 只管普通会话）里该 id 已消失——
  // 与普通会话分支的 ghost 守卫同源：回滚不得把 ghost id 拽回
  // active/scheduledRunContext，乐观回滚的 recentRuns 行也不得复活。
  const rt = loadSessionsFeature({
    loadScheduledTaskRecentRuns() {
      rt.state.scheduledTaskRecentRuns = [];
      return Promise.resolve([]);
    },
  });
  rt.state.activeSessionId = 'sched-run-1';
  rt.state.scheduledRunContext = { sessionId: 'sched-run-1' };
  rt.state.scheduledTaskRecentRuns = [{ sessionId: 'sched-run-1', runId: 'run-1' }];
  const set = rt.defer('set_session_archived');
  const p = rt.api.archiveSession('sched-run-1');
  await new Promise(r => { setTimeout(r, 0); });
  set.reject(new Error('backend down'));
  assert.equal(await p, false);
  assert.equal(rt.state.activeSessionId, null, '磁盘真值已无此 id，回滚不得留下 ghost activeSessionId');
  assert.equal(rt.state.scheduledRunContext, null, 'ghost id 的 scheduledRunContext 不得成对复活');
  assert.deepEqual(rt.state.scheduledTaskRecentRuns, [], '已消失会话的 recentRuns 行不得复活');
});

// ── retention_evicted consumption and half-committed Err disk-truth refresh (PR #1025 review) ──

test('toggleSessionPinned：unpin 返回 retention_evicted → 调用删除清理（列表/缓冲/监听器）', async () => {
  const deleted = [];
  const rt = loadSessionsFeature({
    invoke(name) {
      if (name === 'set_session_pinned') return Promise.resolve({ id: 'chat-a', action: 'unpinned', retention_evicted: true });
      if (name === 'list_sessions') return Promise.resolve([{ id: 'chat-a', pinned: false }]);
      return Promise.resolve([]);
    },
  });
  rt.api.onSessionDeleted(id => deleted.push(id));
  rt.state.sessions = [{ id: 'chat-a', pinned: true }];
  rt.sessionStates['chat-a'] = { loadedFromDisk: true, messages: [] };
  await rt.api.toggleSessionPinned('chat-a', false);
  assert.equal(rt.state.sessions.length, 0, 'retention 淘汰后即使刷新拿到旧行也须从本地移除');
  assert.equal(rt.sessionStates['chat-a'], undefined, '会话缓冲须清理');
  assert.deepEqual(deleted, ['chat-a']);
});

test('toggleSessionPinned：未发生 retention_evicted → 不触发删除清理', async () => {
  const deleted = [];
  const rt = loadSessionsFeature({
    invoke(name) {
      if (name === 'set_session_pinned') return Promise.resolve({ id: 'chat-a', action: 'unpinned' });
      if (name === 'list_sessions') return Promise.resolve([{ id: 'chat-a', pinned: false }]);
      return Promise.resolve([]);
    },
  });
  rt.api.onSessionDeleted(id => deleted.push(id));
  rt.state.sessions = [{ id: 'chat-a', pinned: true }];
  await rt.api.toggleSessionPinned('chat-a', false);
  assert.equal(rt.state.sessions.length, 1);
  assert.deepEqual(deleted, []);
});

test('archiveSession：archive 返回 retention_evicted → 调用删除清理并返回类型化淘汰结果', async () => {
  const deleted = [];
  const rt = loadSessionsFeature({
    invoke(name) {
      if (name === 'set_session_archived') return Promise.resolve({ id: 'chat-a', action: 'archived', retention_evicted: true });
      // Stale rows from a racing backend snapshot: applyDeletedSession must
      // still remove them from both lists and purge the session buffer.
      if (name === 'list_sessions') return Promise.resolve([{ id: 'chat-a', pinned: false }]);
      if (name === 'list_archived_sessions') return Promise.resolve([{ id: 'chat-a', archived: true }]);
      return Promise.resolve([]);
    },
  });
  rt.api.onSessionDeleted(id => deleted.push(id));
  rt.state.sessions = [{ id: 'chat-a', pinned: true }];
  rt.state.archivedSessions = [];
  rt.sessionStates['chat-a'] = { loadedFromDisk: true, messages: [{ role: 'user', text: 'old' }] };
  // PR #1025 评审 P2：后端以 SessionVisibilityOutcome.retention_evicted 区分
  // 「已收纳」与「保留策略删除」；bridge 不得把淘汰折叠成 true——挂载端要据
  // 此保留可还原 toast/View 语义、淘汰走中性提示。
  const result = await rt.api.archiveSession('chat-a');
  assert.equal(result, 'evicted');
  assert.notStrictEqual(result, true, '淘汰结果与保留归档必须是可区分的值');
  assert.equal(rt.state.sessions.length, 0, 'refreshed stale row must be removed');
  assert.equal(rt.state.archivedSessions.length, 0, 'refreshed archived stale row must be removed');
  assert.equal(rt.sessionStates['chat-a'], undefined, 'session buffer must be purged');
  assert.deepEqual(deleted, ['chat-a']);
});

test('archiveSession：正常归档（无淘汰）→ 返回 true 的保留归档语义不变', async () => {
  const deleted = [];
  const rt = loadSessionsFeature({
    invoke(name) {
      if (name === 'set_session_archived') return Promise.resolve({ id: 'chat-a', action: 'archived', retention_evicted: false });
      if (name === 'list_sessions') return Promise.resolve([]);
      if (name === 'list_archived_sessions') return Promise.resolve([{ id: 'chat-a', archived: true }]);
      return Promise.resolve([]);
    },
  });
  rt.api.onSessionDeleted(id => deleted.push(id));
  rt.state.sessions = [{ id: 'chat-a', pinned: true }];
  rt.state.archivedSessions = [];
  assert.equal(await rt.api.archiveSession('chat-a'), true, 'retained archive keeps the boolean success');
  assert.deepEqual(deleted, [], 'retained archive must not run deletion cleanup');
});

test('archiveSession：半落盘淘汰 Err → catch 回滚后按磁盘真值刷新移除幽灵会话', async () => {
  let listCalls = 0;
  const rt = loadSessionsFeature({
    invoke(name) {
      if (name === 'set_session_archived') return Promise.reject(new Error('hidden persist failed; retention evicted'));
      if (name === 'list_sessions') { listCalls += 1; return Promise.resolve([]); }
      return Promise.resolve([]);
    },
  });
  rt.state.sessions = [{ id: 'chat-a', title: 'A' }];
  rt.state.activeSessionId = 'chat-a';
  assert.equal(await rt.api.archiveSession('chat-a'), false);
  assert.ok(listCalls > 0, 'archive Err 后必须刷新历史列表以对齐磁盘真值');
  assert.equal(rt.state.sessions.length, 0, '磁盘已删除的记录不得因本地回滚复活');
  assert.equal(rt.state.activeSessionId, null, '回滚不得留下指向已删除会话的幽灵 activeSessionId');
});


test('archiveSession：session:deleted 先于 Err 到达 → 不回滚复活已删会话 activeSessionId/缓冲', async () => {
  let rejectArchive;
  const listeners = {};
  const box = { rt: null };
  const rt = loadSessionsFeature({
    listen(name, cb) {
      listeners[name] = cb;
      return Promise.resolve(() => {});
    },
    purgeSessionBuffer(id) {
      delete box.rt.sessionStates[id];
      if (box.rt.state.activeSessionId === id) box.rt.state.activeSessionId = null;
    },
    invoke(name) {
      if (name === 'set_session_archived') {
        return new Promise((_resolve, reject) => { rejectArchive = reject; });
      }
      if (name === 'list_sessions') return Promise.resolve([]);
      if (name === 'list_archived_sessions') return Promise.resolve([]);
      return Promise.resolve({});
    },
  });
  box.rt = rt;
  rt.state.sessions = [{ id: 'chat-a', title: 'A' }];
  rt.state.activeSessionId = 'chat-a';
  const pending = rt.api.archiveSession('chat-a');
  assert.ok(rejectArchive, 'set_session_archived invoke must be in flight');
  listeners['session:deleted']({ payload: { id: 'chat-a' } });
  assert.equal(rt.state.activeSessionId, null);
  rejectArchive(new Error('hidden persist failed; retention evicted'));
  assert.equal(await pending, 'evicted', 'evicted session archive outcome is already landed on disk and is reported typed');
  assert.equal(rt.state.activeSessionId, null, 'activeSessionId 不得被 Err 回滚拽回已删除会话');
  assert.equal(rt.state.sessions.length, 0);
  assert.equal(rt.state.archivedSessions.length, 0);
  assert.equal(rt.sessionStates['chat-a'], undefined, '已删除会话不得重建空缓冲');
});

test('archiveSession（scheduled run）：session:deleted 先于 Err → 不复活 active/context/recentRuns', async () => {
  let rejectArchive;
  const listeners = {};
  const box = { rt: null };
  const rt = loadSessionsFeature({
    listen(name, cb) {
      listeners[name] = cb;
      return Promise.resolve(() => {});
    },
    purgeSessionBuffer(id) {
      delete box.rt.sessionStates[id];
      if (box.rt.state.activeSessionId === id) box.rt.state.activeSessionId = null;
    },
    invoke(name) {
      if (name === 'set_session_archived') {
        return new Promise((_resolve, reject) => { rejectArchive = reject; });
      }
      if (name === 'list_sessions') return Promise.resolve([]);
      if (name === 'list_archived_sessions') return Promise.resolve([]);
      return Promise.resolve({});
    },
  });
  box.rt = rt;
  rt.state.scheduledTaskRecentRuns = [{ sessionId: 'sched-run-1', title: 'run' }];
  rt.state.activeSessionId = 'sched-run-1';
  rt.state.scheduledRunContext = { sessionId: 'sched-run-1' };
  const pending = rt.api.archiveSession('sched-run-1');
  assert.ok(rejectArchive);
  listeners['session:deleted']({ payload: { id: 'sched-run-1' } });
  rejectArchive(new Error('hidden persist failed; retention evicted'));
  assert.equal(await pending, 'evicted');
  assert.equal(rt.state.activeSessionId, null);
  assert.equal(rt.state.scheduledRunContext, null);
  assert.deepEqual(rt.state.scheduledTaskRecentRuns, []);
  assert.equal(rt.sessionStates['sched-run-1'], undefined);
});

test('archiveSession（非列表会话）：confirmed eviction 事件先于 Err → 返回 true 并清理缓冲', async () => {
  let rejectArchive;
  const listeners = {};
  const box = { rt: null };
  const rt = loadSessionsFeature({
    listen(name, cb) {
      listeners[name] = cb;
      return Promise.resolve(() => {});
    },
    purgeSessionBuffer(id) {
      delete box.rt.sessionStates[id];
      if (box.rt.state.activeSessionId === id) box.rt.state.activeSessionId = null;
    },
    invoke(name) {
      if (name === 'set_session_archived') {
        return new Promise((_resolve, reject) => { rejectArchive = reject; });
      }
      if (name === 'list_sessions') return Promise.resolve([]);
      if (name === 'list_archived_sessions') return Promise.resolve([]);
      return Promise.resolve({});
    },
  });
  box.rt = rt;
  rt.state.activeSessionId = 'codex-1';
  rt.state.archivedSessions = [{ id: 'codex-1', title: 'C' }];
  rt.sessionStates['codex-1'] = { loadedFromDisk: true, messages: [] };
  const pending = rt.api.archiveSession('codex-1');
  assert.ok(rejectArchive, 'set_session_archived invoke must be in flight');
  listeners['session:deleted']({ payload: { id: 'codex-1' } });
  rejectArchive(new Error('hidden persist failed; retention evicted'));
  assert.equal(await pending, 'evicted', 'confirmed eviction archive outcome is already landed on disk and is reported typed');
  assert.equal(rt.state.activeSessionId, null, 'activeSessionId 不得被 Err 回滚拽回已删除会话');
  assert.equal(rt.state.archivedSessions.length, 0);
  assert.equal(rt.sessionStates['codex-1'], undefined, '已删除会话不得重建缓冲');
});

test('archiveSession（非列表会话）：归档失败且无淘汰事件 → 刷新后返回 false', async () => {
  let listCalls = 0;
  const rt = loadSessionsFeature({
    invoke(name) {
      if (name === 'set_session_archived') return Promise.reject(new Error('backend down'));
      if (name === 'list_sessions') { listCalls += 1; return Promise.resolve([]); }
      if (name === 'list_archived_sessions') return Promise.resolve([]);
      return Promise.resolve({});
    },
  });
  rt.state.archivedSessions = [{ id: 'codex-1', title: 'C' }];
  assert.equal(await rt.api.archiveSession('codex-1'), false);
  assert.ok(listCalls > 0, 'archive Err 后必须刷新历史列表以对齐磁盘真值');
  assert.equal(rt.state.archivedSessions.length, 0, '本地归档列表须与磁盘刷新结果对齐');
});

// ── 删除后的在途导航（PR #1025 评审 P2：pending selection 失效）──────────────

test('switchToSession：目标会话在导航期间被删除 → 提交前拦截，不复活已删会话', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = 'chat-other';
  rt.sessionStates['chat-other'] = { loadedFromDisk: true, messages: [{ role: 'user', text: 'keep' }] };
  const load = rt.defer('load_session');
  const pending = rt.api.switchToSession('chat-doomed');
  assert.ok(rt.calls.invoke.includes('load_session'), 'slow path must be in flight');
  // session:deleted / 保留策略淘汰在 load_session 返回前到达：列表与缓冲已清。
  assert.equal(rt.api.applyDeletedSession('chat-doomed'), true);
  load.resolve({ metadata: { id: 'chat-doomed' }, messages: [], artifacts: [] });
  assert.equal(await pending, false, '删除后的在途导航必须在提交 active 前中止');
  assert.equal(rt.state.activeSessionId, 'chat-other', 'pending 响应不得把已删除会话恢复为 active');
  assert.equal(rt.sessionStates['chat-doomed'], undefined, '中止的导航不得为已删会话重建缓冲');
});

test('switchToSession：删除的是别的会话 → 无关在途选会话照常完成（逐 id 失效）', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = null;
  const load = rt.defer('load_session');
  const pending = rt.api.switchToSession('chat-incoming');
  assert.equal(rt.api.applyDeletedSession('chat-doomed'), true, '另一个会话在导航期间被删除');
  load.resolve({ metadata: { id: 'chat-incoming' }, messages: [], artifacts: [] });
  assert.equal(await pending, true, '无关在途选会话不得被别的删除作废');
  assert.equal(rt.state.activeSessionId, 'chat-incoming');
});

test('switchToSession：删除登记表按版本生效，删除前开始的导航可重开复用 id 的新会话', async () => {
  const rt = loadSessionsFeature();
  const before = rt.api.sessionRemovedStamp();
  rt.api.applyDeletedSession('chat-gone');
  assert.equal(rt.api.isSessionRemovedSince('chat-gone', before), true, '导航期间发生的删除必须被判定');
  assert.equal(rt.api.isSessionRemovedSince('chat-alive', before), false, '无关 id 不得进入删除登记表');
  assert.equal(rt.api.isSessionRemovedSince('', before), false);
  const after = rt.api.sessionRemovedStamp();
  assert.ok(after > before, '每次删除都前移登记版本');
  assert.equal(rt.api.isSessionRemovedSince('chat-gone', after), false,
    '删除提交后才开始的新导航不得被旧登记项拦住（同 id 会话可重建重开）');
});

test('session:list_changed retention_evicted → 非发起客户端清理已淘汰 active 会话缓冲', async () => {
  const listeners = {};
  const box = { rt: null };
  const rt = loadSessionsFeature({
    listen(name, cb) {
      listeners[name] = cb;
      return Promise.resolve(() => {});
    },
    purgeSessionBuffer(id) {
      delete box.rt.sessionStates[id];
      if (box.rt.state.activeSessionId === id) box.rt.state.activeSessionId = null;
    },
  });
  box.rt = rt;
  rt.state.sessions = [{ id: 'chat-a', title: 'A' }];
  rt.state.activeSessionId = 'chat-a';
  rt.sessionStates['chat-a'] = { messages: [{ role: 'user', text: 'old' }] };
  assert.ok(listeners['session:list_changed'], 'session:list_changed listener registered');
  await listeners['session:list_changed']({ payload: { id: 'chat-a', action: 'archived', retention_evicted: true } });
  assert.equal(rt.state.activeSessionId, null);
  assert.equal(rt.state.sessions.length, 0);
  assert.equal(rt.sessionStates['chat-a'], undefined);
  // Non-eviction list_changed events must not delete buffers.
  rt.state.sessions = [{ id: 'chat-b' }];
  rt.state.activeSessionId = 'chat-b';
  rt.sessionStates['chat-b'] = { messages: [] };
  await listeners['session:list_changed']({ payload: { id: 'chat-b', action: 'renamed' } });
  assert.equal(rt.state.activeSessionId, 'chat-b');
  assert.ok(rt.sessionStates['chat-b']);
});

// ── PR #1025 review P2 (round 16): pending navigation removal evidence ──────
// The FIFO (128) can evict an in-flight navigation target's marker during
// bulk deletes, after which the settlement check re-accepts the deleted
// session. Navigation registers the pending target up front, and
// applyDeletedSession mirrors the delete into the FIFO-unbounded pending
// registry, released after settlement (finally); a later navigation rebuilt
// for the same id still passes through via the stamp comparison.

test('switchToSession：导航在途时目标被删且标记被 128 个后续删除挤出 FIFO → 结算仍拦截', async () => {
  const rt = loadSessionsFeature();
  rt.state.activeSessionId = 'chat-other';
  rt.sessionStates['chat-other'] = { loadedFromDisk: true, messages: [{ role: 'user', text: 'keep' }] };
  const load = rt.defer('load_session');
  const pending = rt.api.switchToSession('chat-doomed');
  assert.equal(rt.api.applyDeletedSession('chat-doomed'), true);
  // 128 unrelated deletes exactly evict the target's FIFO marker (cap 128).
  for (let index = 0; index < 128; index++) {
    rt.api.applyDeletedSession(`chat-bulk-${index}`);
  }
  load.resolve({ metadata: { id: 'chat-doomed' }, messages: [], artifacts: [] });
  assert.equal(await pending, false, 'FIFO 淘汰不得让已删目标在结算时被重新接受');
  assert.equal(rt.state.activeSessionId, 'chat-other', 'pending 响应不得把已删除会话恢复为 active');
});

test('删除登记：在途导航证据按引用计数保留，结算后释放并允许同 id 复用', () => {
  const rt = loadSessionsFeature();
  const before = rt.api.sessionRemovedStamp();
  rt.api.markPendingNavigation('chat-pending');
  rt.api.markPendingNavigation('chat-pending');
  rt.api.applyDeletedSession('chat-pending');
  for (let index = 0; index < 128; index++) {
    rt.api.applyDeletedSession(`chat-bulk-${index}`);
  }
  assert.equal(
    rt.api.isSessionRemovedSince('chat-pending', before), true,
    'FIFO 淘汰后在途导航的证据必须仍然有效',
  );
  rt.api.releasePendingNavigation('chat-pending');
  assert.equal(
    rt.api.isSessionRemovedSince('chat-pending', before), true,
    '还有一条在途导航未结算，证据继续保留',
  );
  rt.api.releasePendingNavigation('chat-pending');
  const after = rt.api.sessionRemovedStamp();
  assert.equal(
    rt.api.isSessionRemovedSince('chat-pending', after), false,
    '全部结算并释放后，同 id 重建的新导航凭 stamp 照常放行',
  );
});

test('purgeSessionBuffer：删除打开中的会话 → 草稿模式回填 lane 解析默认（非 Auto 也一致）', () => {
  const rt = loadSessionsFeature({
    currentDraftModeState() { return { mode: 'yolo', multiAgent: false }; },
  });
  rt.state.modeState = { mode: 'auto', multiAgent: false };
  rt.state.activeSessionId = 'chat-open';
  rt.sessionStates['chat-open'] = { loadedFromDisk: true, messages: [] };
  rt.api.purgeSessionBuffer('chat-open');
  assert.equal(rt.state.activeSessionId, null);
  assert.equal(
    rt.state.modeState.mode, 'yolo',
    'freshBuffer 的通用 Auto 必须被 lane 解析默认覆盖，否则草稿芯片显示与后端解析不一致',
  );
});
