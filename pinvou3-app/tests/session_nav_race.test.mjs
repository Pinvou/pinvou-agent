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
import './helpers/i18n-all.js';
import * as modelRecovery from '../src/features/conversation/model-recovery.js';

const { isActiveChildRecoveryNotice } = modelRecovery;

const here = path.dirname(fileURLToPath(import.meta.url));
const bridgeDir = path.join(here, '..', 'src', 'platform', 'tauri', 'bridge');

/** vm 装载 sessions.js factory，注入最小依赖面。 */
function loadSessionsFeature(overrides, options) {
  const root = { PinvouModelRecovery: modelRecovery };
  const src = fs.readFileSync(path.join(bridgeDir, 'sessions.js'), 'utf8');
  const sources = [fs.readFileSync(path.join(bridgeDir, '..', '..', '..', 'shared', 'bridge-shared-helpers.js'), 'utf8') + '\n' + src];
  // Optionally mount the real chat-events listeners in the same context:
  // chat:done is the sole bumper of the session-terminal fence (round-35
  // P2-5), so the fence-race pin must drive real events while a session
  // switch is in flight instead of hand-rewriting state.sessionTerminalFenceSeq.
  if (options && options.chatEvents) {
    sources.push(fs.readFileSync(path.join(bridgeDir, '..', '..', '..', 'shared', 'bridge-messages.js'), 'utf8'));
    sources.push(fs.readFileSync(path.join(bridgeDir, 'chat-events.js'), 'utf8'));
  }
  vm.runInNewContext(sources.join('\n'), { window: root, globalThis: root, setTimeout, clearTimeout });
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
  const handlers = {};
  const calls = { invoke: [] };
  const invokeDep = (name, args) => {
    calls.invoke.push(name);
    if (handlers[name]) return Promise.resolve(handlers[name](args));
    if (deferreds[name] && deferreds[name].promise) return deferreds[name].promise;
    return Promise.resolve({});
  };
  const addSystemItem = (text, meta) => {
    state.chatItems.push(Object.assign({ type: 'system', text, id: 'sys-' + (state.chatItems.length + 1) }, meta));
  };
  const addChatItem = (item) => {
    item.id = item.id || ('item-' + (state.chatItems.length + 1));
    state.chatItems.push(item);
  };
  const useRealRouting = !!(options && options.chatEvents);
  const streamBoxes = {
    currentStreamText: { value: '' },
    currentStreamId: { value: 0 },
    pendingAssistantText: { value: '' },
    pendingAssistantBlocks: { value: [] },
    itemIdSeq: { value: 0 },
    toolMeta: { value: {} },
  };
  let api = null;
  const runSyncOnSession = useRealRouting
    ? function routeRunSyncOnSession(sid, fn) {
      if (!sid || sid === state.activeSessionId) { fn(); return; }
      const bg = sessionStates[sid];
      if (!bg) return;
      api.touchSessionBuffer(sid, bg, String(sid || '').indexOf('sched-') === 0);
      const realId = state.activeSessionId;
      const restoreBuffer = realId ? api.getBuffer(realId) : api.freshBuffer();
      api.saveWorkingSetTo(restoreBuffer);
      api.loadWorkingSetFrom(bg);
      state.activeSessionId = sid;
      try { fn(); }
      finally {
        api.saveWorkingSetTo(bg);
        state.activeSessionId = realId;
        api.loadWorkingSetFrom(restoreBuffer);
      }
    }
    : function noopRunSyncOnSession(_sid, fn) { fn(); };
  api = factory(Object.assign({
    state,
    sessionStates,
    notify() { calls.notify = (calls.notify || 0) + 1; },
    listen: null,
    bt(key) { return key; },
    addSystemItem,
    addChatItem,
    timeStr() { return ''; },
    invoke: invokeDep,
    runSyncOnSession,
    persistMessagesFor() {},
    resetPendingAssistant() {},
    stopThinking() {},
    rerenderFromMessages() {},
    restoreSteeredWorkingSet(buf) { state.steeredMessages = buf.steeredMessages || []; },
    saveSteeredWorkingSet(buf) { buf.steeredMessages = state.steeredMessages; },
    get currentStreamText() { return streamBoxes.currentStreamText.value; },
    set currentStreamText(value) { streamBoxes.currentStreamText.value = value; },
    get currentStreamId() { return streamBoxes.currentStreamId.value; },
    set currentStreamId(value) { streamBoxes.currentStreamId.value = value; },
    get pendingAssistantText() { return streamBoxes.pendingAssistantText.value; },
    set pendingAssistantText(value) { streamBoxes.pendingAssistantText.value = value; },
    get pendingAssistantBlocks() { return streamBoxes.pendingAssistantBlocks.value; },
    set pendingAssistantBlocks(value) { streamBoxes.pendingAssistantBlocks.value = value; },
    get itemIdSeq() { return streamBoxes.itemIdSeq.value; },
    set itemIdSeq(value) { streamBoxes.itemIdSeq.value = value; },
    get toolMeta() { return streamBoxes.toolMeta.value; },
    set toolMeta(value) { streamBoxes.toolMeta.value = value; },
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
  // Start chat-events over the same state/sessionStates/invoke (a Proxy
  // falls back for unknown dependencies, same shape as classic_recovery_parity's
  // bootTauriChatEventsListener); the real listener registry is returned for
  // pins that need to drive events.
  const chatListeners = {};
  if (useRealRouting) {
    const mainShared = root.PinvouBridgeShared.create('tauriMain', {
      state,
      sessionStates,
      getBuffer: (...args) => api.getBuffer(...args),
      runSyncOnSession,
      notify() {},
      startThinking() {},
      recordAuthoritySyncDiagnostic() {},
    });
    const chatDefaults = {
      state, sessionStates, invoke: invokeDep,
      listen(event, fn) { chatListeners[event] = fn; },
      notify() {},
      runSyncOnSession,
      onSessionEvent: mainShared.onSessionEvent,
      getBuffer: api.getBuffer,
      ensureSessionBufferLoaded: api.ensureSessionBufferLoaded,
      bt(key) { return key; },
      addSystemItem,
      addChatItem,
      timeStr() { return ''; },
      isScheduledRunSession(id) { return String(id || '').indexOf('sched-') === 0; },
      turnUsageDirty: {},
    };
    const chatContext = new Proxy(chatDefaults, {
      get(target, prop) { if (prop in target) return target[prop]; return function () {}; },
    });
    root.__PINVOU_TAURI_BRIDGE_FEATURES__['chat-events'](chatContext);
  }
  return {
    api, state, sessionStates, calls, chatListeners,
    // Static PinvouBridgeShared surface (vm root window), for pins that drive
    // the shared record/consult primitives the event clusters delegate to.
    shared: root.PinvouBridgeShared,
    defer(name) {
      // 每次创建全新对象：同一 invoke 名的第二次 defer 不得覆盖第一次的 resolve。
      const d = {};
      d.promise = new Promise((resolve, reject) => { d.resolve = resolve; d.reject = reject; });
      deferreds[name] = d;
      return d;
    },
    setHandler(name, fn) { handlers[name] = fn; },
  };
}

// ── ensureSession：再进草稿不劫持 ──────────────────────────

test('desktop recovery slow disk hydration retains a cached child notice of a terminal run', async () => {
  let renders = 0;
  const rt = loadSessionsFeature({ rerenderFromMessages() { renders += 1; } });
  rt.state.activeSessionId = 'other';
  const childReceipt = { agent_id: 'child', operation_id: 'recovery-1', state: 'waiting', attempt: 1, max_attempts: 3 };
  rt.sessionStates['scheduled-child'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{ id: 101, type: 'system', text: 'Waiting child', turnErrorNotice: true,
      modelRecovery: childReceipt }],
  };
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'agent:child', event: 'model_recovery', timestamp: Date.now() - 1000,
      ts: new Date(Date.now() - 1000).toISOString(), model_recovery: childReceipt },
  ]);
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

test('desktop recovery slow disk hydration retains cached foreground waiting when disk timeline leaves it open', async () => {
  const rt = loadSessionsFeature({ rerenderFromMessages() {} });
  const t0 = Date.now() - 60_000;
  const receipt = { state: 'waiting', operation_id: 'tauri-fg-open', attempt: 2, max_attempts: 20, next_retry_at_ms: t0 + 120_000 };
  rt.state.activeSessionId = 'other';
  rt.sessionStates['scheduled-fg-open'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{ id: 201, type: 'system', text: 'Waiting foreground', turnErrorNotice: true, modelRecovery: receipt }],
  };
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn-tauri-open', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn-tauri-open', event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
  ]);
  rt.setHandler('load_session', () => ({ metadata: { id: 'scheduled-fg-open' }, messages: [], artifacts: [] }));
  assert.equal(await rt.api.openScheduledRunChat({
    sessionId: 'scheduled-fg-open', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const kept = rt.state.chatItems.filter(item => item.modelRecovery?.operation_id === 'tauri-fg-open');
  assert.equal(kept.length, 1, 'Tauri cached restore keeps foreground waiting left open by disk timeline');
  assert.equal(kept[0].modelRecovery.state, 'waiting');
});

test('desktop recovery slow disk hydration resolves cached local ui_* recoveryTurnId against backend turn_* timeline', async () => {
  const rt = loadSessionsFeature({ rerenderFromMessages() {} });
  const t0 = Date.now() - 60_000;
  const receipt = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 };
  rt.state.activeSessionId = 'other';
  rt.sessionStates['scheduled-fg-local-ns'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{ id: 203, type: 'system', text: 'Waiting foreground', turnErrorNotice: true,
      recoveryTurnId: 'ui_scheduled_1_0', modelRecovery: receipt }],
  };
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn_be_namespace', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_be_namespace', event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
    { turn_id: 'turn_be_namespace', event: 'model_recovery', timestamp: t0 + 20,
      model_recovery: { ...receipt, state: 'interrupted', next_retry_at_ms: null } },
    { turn_id: 'turn_be_namespace', event: 'assistant_done', timestamp: t0 + 30, status: 'Interrupted' },
  ]);
  rt.setHandler('load_session', () => ({ metadata: { id: 'scheduled-fg-local-ns' }, messages: [], artifacts: [] }));
  assert.equal(await rt.api.openScheduledRunChat({
    sessionId: 'scheduled-fg-local-ns', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  assert.equal(rt.state.chatItems.filter(item => item.modelRecovery?.state === 'waiting').length, 0,
    'Tauri cached restore closure matches backend turn id despite local ui_* recoveryTurnId');
});

test('desktop recovery slow disk hydration keeps a cached ui_* wait while its backend turn_* lineage stays open', async () => {
  // Keep-side mirror of the ui_*/turn_* resolution pin above: the cached card
  // carries a local ui_scheduled_* recoveryTurnId with no operation_id, and
  // the fetched turn_* timeline leaves that lineage OPEN (a waiting receipt,
  // no terminal, no assistant_done). Namespace resolution must bind the local
  // id to the open backend turn and keep the cached card — a false closure
  // here would silently drop an open wait (fail-dangerous direction). The
  // persisted attempt-1 row dedupes into the cached attempt-2 card (same
  // op-less wait), so the survivor's attempt proves WHICH copy survived.
  // Regression guard against future false-closure or resolution regressions.
  const rt = loadSessionsFeature({ rerenderFromMessages() {} });
  const t0 = Date.now() - 60_000;
  rt.state.activeSessionId = 'other';
  rt.sessionStates['scheduled-fg-local-ns-open'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{
      id: 204, type: 'system', text: 'Model service rate limited, 2/5 attempts.', turnErrorNotice: true,
      modelRecovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 },
      recoveryTurnId: 'ui_scheduled_2_0',
    }],
  };
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn_be_keep_open', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_be_keep_open', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 60_000 } },
  ]);
  rt.setHandler('load_session', () => ({ metadata: { id: 'scheduled-fg-local-ns-open' }, messages: [], artifacts: [] }));
  assert.equal(await rt.api.openScheduledRunChat({
    sessionId: 'scheduled-fg-local-ns-open', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const waits = rt.state.chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1, 'Tauri cached restore keeps the op-less ui_* wait left open by the disk timeline');
  assert.equal(waits[0].modelRecovery.attempt, 2, 'the cached ui_* card itself survives (not just the persisted copy)');
  assert.ok(String(waits[0].text || '').includes('2/5'), 'cached attempt-2 text rendered');
  assert.equal(waits[0].recoveryTurnId, 'turn_be_keep_open', 'survivor resolves onto the backend turn id');
});

test('desktop cold reopen materializes unclosed persisted foreground waiting row', async () => {
  const rt = loadSessionsFeature({ rerenderFromMessages() {} });
  const t0 = Date.now() - 60_000;
  const receipt = { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 };
  rt.state.activeSessionId = 'other';
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn_tauri_cold', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_tauri_cold', event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
  ]);
  rt.setHandler('load_session', () => ({ metadata: { id: 'cold-foreground' }, messages: [], artifacts: [] }));
  assert.equal(await rt.api.openScheduledRunChat({
    sessionId: 'cold-foreground', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const waits = rt.state.chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1, 'Tauri cold reopen reconstructs persisted foreground waiting');
  assert.equal(waits[0].recoveryTurnId, 'turn_tauri_cold');
});

test('desktop scheduled activation with an empty buffer rebuilds the persisted foreground wait', async () => {
  // Tauri twin of the round-35 P2-4 web pin (recovery_review_followup): a
  // queued/running scheduled-run open activation marks a fresh EMPTY buffer
  // busy (markScheduledInitialTurnActive creates the buffer and sets busy)
  // before the durable history loads, so the open takes the
  // live-presentation branch with ZERO cached cards — that branch used to
  // merge only the empty live list and never materialized the persisted
  // foreground wait the timing log still shows (the reviewer's cold-entry
  // repro). The live branch must merge the unclosed persisted notices by
  // identity, exactly like the idle cold-reopen branch above.
  const rt = loadSessionsFeature({ rerenderFromMessages() {} });
  const t0 = Date.now() - 60_000;
  rt.state.activeSessionId = 'other';
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn_tauri_activation', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_tauri_activation', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 } },
  ]);
  rt.setHandler('load_session', () => ({ metadata: { id: 'sched-activation-cold' }, messages: [], artifacts: [] }));
  assert.equal(await rt.api.openScheduledRunChat({
    sessionId: 'sched-activation-cold', status: 'running', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  assert.equal(rt.state.busy, true, 'the running activation keeps the busy face');
  const waits = rt.state.chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1, 'the persisted foreground wait is rebuilt on the activation live hydrate');
  assert.equal(waits[0].recoveryTurnId, 'turn_tauri_activation', 'the rebuilt card carries the backend turn id');
});

test('desktop chat:done racing the timeline fetch stops the stale wait from being published', async () => {
  // Tauri twin of the round-35 P2-5 web pin: a scheduled session's terminal
  // (chat:done — the only session-terminal fence bumper, and scheduled runs
  // skip the ordinary post-done reconciliation) lands while the switch's
  // load_session/timing-log fetches are still in flight. The fetched log is
  // then stale by definition: its open foreground wait was already settled by
  // the newer terminal, so publishing the reconstruction would stick a
  // settled wait that nothing converges away. The switch must capture the
  // fence before the fetches and suppress the persisted reconstruction when
  // it advanced during the load.
  const build = () => {
    const instance = loadSessionsFeature({ rerenderFromMessages() {} });
    const t0 = Date.now() - 60_000;
    instance.state.activeSessionId = 'other';
    instance.setHandler('get_session_timeline', () => [
      { turn_id: 'turn_tauri_sched_fence', event: 'user_start', timestamp: t0 },
      { turn_id: 'turn_tauri_sched_fence', event: 'model_recovery', timestamp: t0 + 10,
        model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 120_000 } },
    ]);
    return instance;
  };
  const saved = { metadata: { id: 'sched-fence-race' }, messages: [], artifacts: [] };

  // Control: without the racing terminal, the persisted wait is reconstructed.
  const control = build();
  control.setHandler('load_session', () => saved);
  assert.equal(await control.api.openScheduledRunChat({
    sessionId: 'sched-fence-race', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const controlWaits = control.state.chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(controlWaits.length, 1,
    'control: an unclosed persisted wait is reconstructed on a scheduled session open');
  assert.equal(controlWaits[0].recoveryTurnId, 'turn_tauri_sched_fence');

  // Race: chat:done (real listener, the fence bumper) lands while the
  // transcript load is still in flight.
  const rt = loadSessionsFeature({ rerenderFromMessages() {} }, { chatEvents: true });
  const t0 = Date.now() - 60_000;
  rt.state.activeSessionId = 'other';
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn_tauri_sched_fence', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_tauri_sched_fence', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 120_000 } },
  ]);
  let releaseLoad;
  const parkedLoad = new Promise(resolve => { releaseLoad = () => resolve(saved); });
  rt.setHandler('load_session', () => parkedLoad);
  const switching = rt.api.openScheduledRunChat({
    sessionId: 'sched-fence-race', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' });
  await new Promise(resolve => { setTimeout(resolve, 0); }); // park inside the load_session await
  assert.ok(rt.chatListeners['chat:done'], 'precondition: the real chat:done listener is mounted');
  rt.chatListeners['chat:done']({ event: 'chat:done', payload: { session_id: 'sched-fence-race', status: 'Completed' } });
  releaseLoad();
  assert.equal(await switching, true);
  assert.equal(rt.state.busy, false, 'the racing terminal released the busy face');
  assert.equal(rt.state.chatItems.filter(item => item.modelRecovery?.state === 'waiting').length, 0,
    'the stale wait reconstruction is not published after the newer terminal');
});

test('desktop round-36 P2-2: a live recovery settlement during the load stops the stale wait from being restored', async (t) => {
  // Tauri twin of the round-36 P2-2 web pin (recovery_review_followup): the
  // backend emits a live recovery receipt before persisting its durable
  // timeline row (forwarder.rs), and a settlement arrives without chat:done so
  // the round-35 P2-5 terminal fence never advances. Committing the fetched
  // timeline fetch-wins without re-attaching unsettled live-window settlements
  // dropped the settlement and reconstructed the stale waiting row — even
  // replacing a live card the settlement had just hidden in place (equal-
  // attempt persisted-wins dedupe). The control leg keeps cold reconstruction
  // without a live settlement, and the already-persisted leg verifies that a
  // settlement already reflected in the fetched log is not duplicated.
  const waitReceipt = {
    state: 'waiting', attempt: 1, max_attempts: 10,
    operation_id: 'op-r36-tauri', next_retry_at_ms: Date.now() + 120_000, turn_id: 'T-r36tauri',
  };
  const recoveredReceipt = { ...waitReceipt, state: 'recovered', next_retry_at_ms: null };
  const visibleWaits = items => (Array.isArray(items) ? items : []).filter(
    item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly,
  );
  const buildTauri = () => {
    const instance = loadSessionsFeature({
      // Mirror rerenderFromMessagesCore clearing state.chatItems before replaying saved.messages.
      rerenderFromMessages() { instance.state.chatItems = []; },
    }, { chatEvents: true });
    const t0 = Date.now() - 60_000;
    instance.state.activeSessionId = 'other';
    instance.setHandler('get_session_timeline', () => [
      { turn_id: 'T-r36tauri', event: 'user_start', timestamp: t0 },
      { turn_id: 'T-r36tauri', event: 'model_recovery', timestamp: t0 + 10, model_recovery: waitReceipt },
    ]);
    return instance;
  };
  const saved = { metadata: { id: 'sched-r36' }, messages: [], artifacts: [] };
  const staleTimeline = [
    { turn_id: 'T-r36tauri', event: 'user_start', timestamp: Date.now() - 60_000 },
    { turn_id: 'T-r36tauri', event: 'model_recovery', timestamp: Date.now() - 59_990, model_recovery: waitReceipt },
  ];

  await t.test('control: without a racing live settlement, the persisted wait is reconstructed', async () => {
    const control = buildTauri();
    control.setHandler('load_session', () => saved);
    assert.equal(await control.api.openScheduledRunChat({
      sessionId: 'sched-r36', status: 'running', automationId: 'task', runId: 'run-control',
    }, { id: 'task' }), true);
    assert.equal(control.state.busy, true, 'control: the running scheduled open keeps busy');
    const controlWaits = visibleWaits(control.state.chatItems);
    assert.equal(controlWaits.length, 1,
      'control: the persisted wait is reconstructed on a plain running scheduled session open');
    assert.equal(controlWaits[0].recoveryTurnId, 'T-r36tauri');
  });

  await t.test('race 1: recovered receipt lands during running scheduled load without chat:done', async () => {
    const rt = buildTauri();
    let releaseTimeline;
    rt.setHandler('load_session', () => saved);
    rt.setHandler('get_session_timeline', () => new Promise(resolve => {
      releaseTimeline = () => resolve(staleTimeline);
    }));
    const switchPromise = rt.api.openScheduledRunChat({
      sessionId: 'sched-r36', status: 'running', automationId: 'task', runId: 'run-race-1',
    }, { id: 'task' });
    await new Promise(resolve => { setTimeout(resolve, 0); });
    assert.equal(typeof releaseTimeline, 'function', 'precondition: parked inside get_session_timeline');
    rt.chatListeners['chat:user_message']({
      event: 'chat:user_message', payload: { session_id: 'sched-r36', content: 'run turn' },
    });
    await Promise.resolve();
    rt.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 'sched-r36',
        error: 'Rate limit exceeded: model recovery state changed',
        model_recovery: recoveredReceipt,
      },
    });
    assert.equal(
      rt.sessionStates['sched-r36'].turnTimeline.some(
        row => row && row.event === 'model_recovery' && row.model_recovery?.state === 'recovered',
      ),
      true,
      'precondition: mid-load settlement landed in sessionStates[id].turnTimeline via runSyncOnSession',
    );
    releaseTimeline();
    assert.equal(await switchPromise, true);
    assert.equal(rt.state.busy, true, 'the turn keeps running (no terminal arrived)');
    assert.equal(visibleWaits(rt.state.chatItems).length, 0,
      'the settled wait is not restored from the stale log while the turn keeps running');
    assert.equal(
      rt.state.turnTimeline.some(
        row => row && row.event === 'model_recovery' && row.model_recovery?.state === 'recovered',
      ),
      true,
      'the unsettled live settlement row is re-attached into the committed timeline',
    );
  });

  await t.test('race 2: hidden live waiting card is not replaced by stale persisted reconstruction', async () => {
    const rt2 = buildTauri();
    let releaseTimeline2;
    rt2.setHandler('load_session', () => saved);
    rt2.setHandler('get_session_timeline', () => new Promise(resolve => {
      releaseTimeline2 = () => resolve(staleTimeline);
    }));
    const switchPromise2 = rt2.api.openScheduledRunChat({
      sessionId: 'sched-r36', status: 'running', automationId: 'task', runId: 'run-race-2',
    }, { id: 'task' });
    await new Promise(resolve => { setTimeout(resolve, 0); });
    rt2.chatListeners['chat:user_message']({
      event: 'chat:user_message', payload: { session_id: 'sched-r36', content: 'run turn' },
    });
    await Promise.resolve();
    rt2.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 'sched-r36',
        error: 'Rate limit exceeded: model recovery state changed',
        model_recovery: waitReceipt,
      },
    });
    rt2.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 'sched-r36',
        error: 'Rate limit exceeded: model recovery state changed',
        model_recovery: recoveredReceipt,
      },
    });
    assert.equal(
      rt2.sessionStates['sched-r36'].chatItems.some(
        item => item?.modelRecovery?.operation_id === 'op-r36-tauri'
          && item.modelRecovery?.state === 'recovered'
          && item.legacyConversationOnly === true,
      ),
      true,
      'precondition: the live waiting card was hidden in place before the switch commits',
    );
    releaseTimeline2();
    assert.equal(await switchPromise2, true);
    assert.equal(visibleWaits(rt2.state.chatItems).length, 0,
      'the hidden settled card is not replaced by the stale persisted reconstruction');
    assert.equal(
      rt2.state.chatItems.filter(item => item?.modelRecovery?.operation_id === 'op-r36-tauri').length,
      0,
      'the settled operation converges cleanly with no stale waiting or leftover recovery card',
    );
    assert.equal(
      rt2.state.turnTimeline.some(
        row => row && row.event === 'model_recovery' && row.model_recovery?.state === 'recovered',
      ),
      true,
      'committed timeline retains the re-attached settlement row',
    );
  });

  await t.test('race 3: turn-less settlement during plain switchToSession re-attaches and drops stale wait', async () => {
    const rt3 = buildTauri();
    let releaseLoad3;
    rt3.setHandler('load_session', () => new Promise(resolve => {
      releaseLoad3 = () => resolve(saved);
    }));
    const switchPromise3 = rt3.api.switchToSession('sched-r36');
    await new Promise(resolve => { setTimeout(resolve, 0); });
    rt3.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 'sched-r36',
        error: 'Rate limit exceeded: model recovery state changed',
        model_recovery: recoveredReceipt,
      },
    });
    assert.equal(
      rt3.sessionStates['sched-r36'].turnTimeline.some(
        row => row && row.event === 'model_recovery' && row.model_recovery?.state === 'recovered',
      ),
      true,
      'precondition: turn-less settlement landed in sessionStates[id].turnTimeline',
    );
    releaseLoad3();
    assert.equal(await switchPromise3, true);
    assert.equal(visibleWaits(rt3.state.chatItems).length, 0,
      'plain switchToSession re-attaches turn-less live settlements and drops the stale wait');
    assert.equal(
      rt3.state.turnTimeline.some(
        row => row && row.event === 'model_recovery' && row.model_recovery?.state === 'recovered',
      ),
      true,
      'committed slow-path timeline retains the re-attached turn-less settlement',
    );
  });

  await t.test('race 4: settlement landing on already-active forceDurableLoad reload re-attaches from state', async () => {
    const rtActive = buildTauri();
    rtActive.state.activeSessionId = 'sched-r36';
    let releaseActiveLoad;
    rtActive.setHandler('load_session', () => new Promise(resolve => {
      releaseActiveLoad = () => resolve(saved);
    }));
    const switchPromiseActive = rtActive.api.switchToSessionInternal(
      'sched-r36', false, 'test', { forceDurableLoad: true },
    );
    await new Promise(resolve => { setTimeout(resolve, 0); });
    rtActive.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 'sched-r36',
        error: 'Rate limit exceeded: model recovery state changed',
        model_recovery: recoveredReceipt,
      },
    });
    assert.equal(
      rtActive.state.turnTimeline.some(
        row => row && row.event === 'model_recovery' && row.model_recovery?.state === 'recovered',
      ),
      true,
      'precondition: active-session reload receives settlement directly on state.turnTimeline',
    );
    releaseActiveLoad();
    assert.equal(await switchPromiseActive, true);
    assert.equal(visibleWaits(rtActive.state.chatItems).length, 0,
      'active-session forceDurableLoad re-attaches live settlements from state.turnTimeline');
    assert.equal(
      rtActive.state.turnTimeline.some(
        row => row && row.event === 'model_recovery' && row.model_recovery?.state === 'recovered',
      ),
      true,
      'committed timeline keeps the re-attached active-session settlement',
    );
  });

  await t.test('control: a settlement already reflected in the fetched log is not duplicated', async () => {
    const rt4 = buildTauri();
    const t0 = Date.now() - 60_000;
    rt4.setHandler('get_session_timeline', () => [
      { turn_id: 'T-r36tauri', event: 'user_start', timestamp: t0 },
      { turn_id: 'T-r36tauri', event: 'model_recovery', timestamp: t0 + 10, model_recovery: waitReceipt },
      { turn_id: 'T-r36tauri', event: 'model_recovery', timestamp: t0 + 20, model_recovery: recoveredReceipt },
    ]);
    let releaseLoad4;
    rt4.setHandler('load_session', () => new Promise(resolve => {
      releaseLoad4 = () => resolve(saved);
    }));
    const switchPromise4 = rt4.api.switchToSession('sched-r36');
    await new Promise(resolve => { setTimeout(resolve, 0); });
    rt4.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 'sched-r36',
        error: 'Rate limit exceeded: model recovery state changed',
        model_recovery: recoveredReceipt,
      },
    });
    releaseLoad4();
    assert.equal(await switchPromise4, true);
    assert.equal(visibleWaits(rt4.state.chatItems).length, 0);
    assert.equal(
      rt4.state.turnTimeline.filter(
        row => row && row.event === 'model_recovery' && row.model_recovery?.state === 'recovered',
      ).length,
      1,
      'a settlement already reflected in the fetched log must not be duplicated on re-attach',
    );
  });
});

test('desktop review 6586208839: first-open scheduled run merges live attempt-2 settlement with no local card', async (t) => {
  // Event-order model (review 6586208839, desktop first open): running
  // scheduled session, no local recovery card, fetched timing log holds an
  // open turn and a future retry for operation X (attempt 1). Deliver the live
  // recovery for X (attempt 2) before the load commits while the turn keeps
  // running (no chat:done). With no existing card, model-recovery.js:944-950
  // leaves no hidden card to counter stale wait reconstruction; merging the
  // unsettled settlement row before commit closes X without rebuilding the
  // wait. Tested both without and with the matching settlement, with an
  // unrelated-operation settlement control, and with an empty-fetch live-buffer
  // preservation check.
  const t0 = Date.now() - 60_000;
  const waitReceipt = {
    state: 'waiting', attempt: 1, max_attempts: 10,
    operation_id: 'op-r46-desk', next_retry_at_ms: Date.now() + 120_000, turn_id: 'T-r46desk',
  };
  const recoveredAttempt2 = {
    ...waitReceipt, state: 'recovered', attempt: 2, next_retry_at_ms: null,
  };
  const staleTimeline = [
    { turn_id: 'T-r46desk', event: 'user_start', timestamp: t0 },
    { turn_id: 'T-r46desk', event: 'model_recovery', timestamp: t0 + 10, model_recovery: waitReceipt },
  ];
  const saved = { metadata: { id: 'sched-r46-desk' }, messages: [], artifacts: [] };
  const visibleWaits = items => (Array.isArray(items) ? items : []).filter(
    item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly,
  );
  const buildDesktop = () => {
    const instance = loadSessionsFeature({
      rerenderFromMessages() { instance.state.chatItems = []; },
    }, { chatEvents: true });
    instance.state.activeSessionId = 'other';
    instance.setHandler('load_session', () => saved);
    instance.setHandler('get_session_timeline', () => staleTimeline);
    return instance;
  };

  await t.test('control: without a matching settlement, first open reconstructs the persisted attempt-1 wait', async () => {
    const control = buildDesktop();
    assert.equal(await control.api.openScheduledRunChat({
      sessionId: 'sched-r46-desk', status: 'running', automationId: 'task', runId: 'run-r46-ctrl',
    }, { id: 'task' }), true);
    assert.equal(control.state.busy, true, 'control: running scheduled open stays busy');
    const waits = visibleWaits(control.state.chatItems);
    assert.equal(waits.length, 1, 'control: persisted attempt-1 wait is reconstructed');
    assert.equal(waits[0].modelRecovery.operation_id, 'op-r46-desk');
    assert.equal(waits[0].modelRecovery.attempt, 1);
  });

  await t.test('with matching attempt-2 live recovery and no local card, stale attempt-1 wait is not reconstructed', async () => {
    const rt = buildDesktop();
    let releaseTimeline;
    rt.setHandler('get_session_timeline', () => new Promise(resolve => {
      releaseTimeline = () => resolve(staleTimeline);
    }));
    const openPromise = rt.api.openScheduledRunChat({
      sessionId: 'sched-r46-desk', status: 'running', automationId: 'task', runId: 'run-r46-race',
    }, { id: 'task' });
    await new Promise(resolve => { setTimeout(resolve, 0); });
    assert.equal(typeof releaseTimeline, 'function', 'precondition: parked inside get_session_timeline');

    rt.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 'sched-r46-desk',
        error: 'Rate limit exceeded: model recovery state changed',
        model_recovery: recoveredAttempt2,
      },
    });
    const bgBuffer = rt.sessionStates['sched-r46-desk'];
    assert.equal(
      (bgBuffer.chatItems || []).filter(item => item?.modelRecovery).length,
      0,
      'precondition: with no existing card, model-recovery.js leaves no hidden card',
    );
    assert.equal(
      (bgBuffer.turnTimeline || []).some(
        row => row?.event === 'model_recovery'
          && row.model_recovery?.operation_id === 'op-r46-desk'
          && row.model_recovery?.attempt === 2
          && row.model_recovery?.state === 'recovered',
      ),
      true,
      'precondition: turn-less attempt-2 recovery landed in background buffer timeline',
    );

    releaseTimeline();
    assert.equal(await openPromise, true);
    assert.equal(rt.state.busy, true, 'the turn continues (no chat:done)');
    assert.equal(
      visibleWaits(rt.state.chatItems).length,
      0,
      'matching attempt-2 settlement prevents stale attempt-1 wait reconstruction on desktop first open',
    );
    assert.equal(
      rt.state.turnTimeline.some(
        row => row?.event === 'model_recovery'
          && row.model_recovery?.operation_id === 'op-r46-desk'
          && row.model_recovery?.attempt === 2
          && row.model_recovery?.state === 'recovered',
      ),
      true,
      'committed desktop timeline retains the re-attached attempt-2 settlement row',
    );
  });

  await t.test('control: settlement for an unrelated operation does not suppress the persisted wait for X', async () => {
    const rtOther = buildDesktop();
    let releaseTimeline;
    rtOther.setHandler('get_session_timeline', () => new Promise(resolve => {
      releaseTimeline = () => resolve(staleTimeline);
    }));
    const openPromise = rtOther.api.openScheduledRunChat({
      sessionId: 'sched-r46-desk', status: 'running', automationId: 'task', runId: 'run-r46-other',
    }, { id: 'task' });
    await new Promise(resolve => { setTimeout(resolve, 0); });
    rtOther.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: {
        session_id: 'sched-r46-desk',
        model_recovery: {
          state: 'recovered', attempt: 2, max_attempts: 10,
          operation_id: 'op-r46-unrelated', next_retry_at_ms: null, turn_id: 'T-r46desk',
        },
      },
    });
    releaseTimeline();
    assert.equal(await openPromise, true);
    const waits = visibleWaits(rtOther.state.chatItems);
    assert.equal(waits.length, 1, 'unrelated settlement must not suppress operation X');
    assert.equal(waits[0].modelRecovery.operation_id, 'op-r46-desk');
    assert.equal(waits[0].modelRecovery.attempt, 1);
  });

  await t.test('empty/failed timeline fetch on live hydrate preserves the full live timeline instead of truncating it', async () => {
    const rtEmpty = buildDesktop();
    rtEmpty.setHandler('get_session_timeline', () => Promise.reject(new Error('timeline unavailable')));
    assert.equal(await rtEmpty.api.openScheduledRunChat({
      sessionId: 'sched-r46-desk', status: 'running', automationId: 'task', runId: 'run-r46-empty-1',
    }, { id: 'task' }), true);
    // Active session accumulates open turn + settled op-A + still-waiting op-B
    // directly on working state while sessionStates[id].turnTimeline stays [].
    rtEmpty.chatListeners['chat:turn_started']({
      event: 'chat:turn_started', payload: { session_id: 'sched-r46-desk' },
    });
    const opAWait = {
      state: 'waiting', attempt: 1, max_attempts: 10,
      operation_id: 'op-r46-A', next_retry_at_ms: Date.now() + 120_000, turn_id: 'T-r46A',
    };
    const opARec = { ...opAWait, state: 'recovered', attempt: 2, next_retry_at_ms: null };
    const opBWait = {
      state: 'waiting', attempt: 1, max_attempts: 10,
      operation_id: 'op-r46-B', next_retry_at_ms: Date.now() + 120_000, turn_id: 'T-r46B',
    };
    rtEmpty.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: { session_id: 'sched-r46-desk', model_recovery: opAWait },
    });
    rtEmpty.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: { session_id: 'sched-r46-desk', model_recovery: opARec },
    });
    rtEmpty.chatListeners['chat:transient_error']({
      event: 'chat:transient_error',
      payload: { session_id: 'sched-r46-desk', model_recovery: opBWait },
    });

    // Re-open while get_session_timeline fails again (falls back to []).
    assert.equal(await rtEmpty.api.openScheduledRunChat({
      sessionId: 'sched-r46-desk', status: 'running', automationId: 'task', runId: 'run-r46-empty-2',
    }, { id: 'task' }), true);
    assert.equal(
      rtEmpty.state.turnTimeline.some(row => row?.event === 'user_start'),
      true,
      'empty timeline fetch must preserve live user_start row instead of truncating to settlement rows',
    );
    assert.equal(
      rtEmpty.state.turnTimeline.some(
        row => row?.event === 'model_recovery' && row.model_recovery?.operation_id === 'op-r46-A' && row.model_recovery?.state === 'recovered',
      ),
      true,
      'empty timeline fetch keeps the op-A settlement row',
    );
    const waits = visibleWaits(rtEmpty.state.chatItems);
    assert.equal(waits.length, 1, 'empty timeline fetch must keep op-B wait alive');
    assert.equal(waits[0].modelRecovery.operation_id, 'op-r46-B');
  });
});

test('desktop buffer capacity eviction cleans the session-terminal fence entry', () => {
  // Both capacity-eviction loops (scheduled LRU, all-session LRU) delete the
  // buffer and its per-session side tables; they used to skip
  // state.sessionTerminalFenceSeq, so a fence entry outlived its buffer for
  // the app lifetime while purgeSessionBuffer (real deletion) cleaned it.
  // The stale entry is unobservable today (session ids are never reused) but
  // the asymmetry leaks the map; eviction hygiene matches the purge sweep.
  const seeded = () => {
    const rt = loadSessionsFeature();
    rt.state.sessionTerminalFenceSeq = new Map();
    // The eviction loops clear these side tables; the base harness state
    // omits them (no other pin reaches an eviction loop).
    rt.state.compactingSessions = {};
    rt.state.compactionStarts = {};
    return rt;
  };

  // Scheduled LRU: pruneScheduledSessionBuffers is exported; 65 scheduled
  // buffers overflow the 64 cap by one and evict the oldest.
  const sched = seeded();
  for (let i = 0; i < 65; i++) {
    const id = `sched-evict-${i}`;
    sched.sessionStates[id] = { scheduledRunSession: true, lastTouched: i + 1, messages: [], artifacts: [], queued: [] };
    sched.state.sessionTerminalFenceSeq.set(id, i + 1);
  }
  sched.api.pruneScheduledSessionBuffers(null);
  assert.ok(!sched.sessionStates['sched-evict-0'], 'precondition: the scheduled LRU evicted the oldest buffer');
  assert.equal(sched.state.sessionTerminalFenceSeq.has('sched-evict-0'), false,
    'scheduled capacity eviction must delete the evicted session fence entry');
  assert.equal(sched.state.sessionTerminalFenceSeq.has('sched-evict-64'), true,
    'the kept newest scheduled buffer keeps its fence entry');

  // All-session LRU: pruneSessionBuffers is not exported; touchSessionBuffer
  // (exported, shared) is its production trigger. 33 ordinary buffers
  // overflow the 32 cap by one; the touched keep id is skipped.
  const all = seeded();
  for (let i = 0; i < 33; i++) {
    const id = `evict-${i}`;
    all.sessionStates[id] = { lastTouched: i + 1, messages: [], artifacts: [], queued: [] };
    all.state.sessionTerminalFenceSeq.set(id, i + 1);
  }
  all.api.touchSessionBuffer('keep', { messages: [], artifacts: [], queued: [] }, false);
  assert.ok(!all.sessionStates['evict-0'], 'precondition: the all-session LRU evicted the oldest buffer');
  assert.equal(all.state.sessionTerminalFenceSeq.has('evict-0'), false,
    'all-session capacity eviction must delete the evicted session fence entry');
  assert.equal(all.state.sessionTerminalFenceSeq.has('evict-32'), true,
    'the kept newest buffer keeps its fence entry');
});

// Behavior-neutrality control (round-10 fix wave): the shared
// dedupeCachedAndPersistedRecoveryNotices gained a totality guard that skips
// null/non-object persisted entries before the scan and pushes truthy items
// only (they used to fall through the duplicateAt<0 push into the combined
// list). Today's callers cannot produce such entries, so no observable edge
// changed: the dedupe fixtures below keep their exact inputs and expectations
// and must stay green unchanged.
test('desktop cold reopen dedupe keeps the newer persisted attempt of an op-less wait', async () => {
  // Attempt progression: retry attempts 1..N collapse into ONE open analyzer
  // entry, so a cached attempt-1 card and the persisted attempt-2
  // reconstruction share no operation_id and live in different turn-id
  // namespaces (ui_* vs turn_*). The identity predicates match nothing; the
  // op-less attempt/max_attempts rule dedupes them to the NEWER copy when
  // the deadline moved forward monotonically (retry backoff strictly
  // advances the absolute retry time), otherwise both render side by side.
  const rt = loadSessionsFeature({ rerenderFromMessages() {} });
  const t0 = Date.now() - 60_000;
  rt.state.activeSessionId = 'other';
  rt.sessionStates['cold-attempt-progress'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{
      id: 210, type: 'system', text: 'Model service rate limited, 1/5 attempts.', turnErrorNotice: true,
      modelRecovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 120_000 },
      recoveryTurnId: 'ui_local_cold',
    }],
  };
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn_cold_progress', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_cold_progress', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 180_000 } },
  ]);
  rt.setHandler('load_session', () => ({ metadata: { id: 'cold-attempt-progress' }, messages: [], artifacts: [] }));
  assert.equal(await rt.api.openScheduledRunChat({
    sessionId: 'cold-attempt-progress', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const waits = rt.state.chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1, 'cached attempt-1 + persisted attempt-2 of the same op-less wait render once');
  assert.equal(waits[0].modelRecovery.attempt, 2, 'the newer persisted attempt wins');
  assert.equal(waits[0].recoveryTurnId, 'turn_cold_progress', 'surviving item keeps its backend recoveryTurnId');
  assert.ok(String(waits[0].text || '').includes('2/5'), 'attempt-2 text rendered');
});

test('desktop cold reopen dedupe keeps a newer cached attempt of the same op-less wait', async () => {
  // Direction mirror of the fixture above: the cached attempt-2 card is
  // continuity-compatible with the persisted attempt-1 row (the persisted
  // retry deadline is not later than the cached one), so the op-less
  // cached-wins collapse stays allowed and grafts the backend turn id onto
  // the cached copy for later closure checks.
  const rt = loadSessionsFeature({ rerenderFromMessages() {} });
  const t0 = Date.now() - 60_000;
  rt.state.activeSessionId = 'other';
  rt.sessionStates['cold-cached-newer'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{
      id: 211, type: 'system', text: 'Model service rate limited, 2/5 attempts.', turnErrorNotice: true,
      modelRecovery: { state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: t0 + 120_000 },
      recoveryTurnId: 'ui_local_cached_newer',
    }],
  };
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn_cached_newer', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_cached_newer', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 60_000 } },
  ]);
  rt.setHandler('load_session', () => ({ metadata: { id: 'cold-cached-newer' }, messages: [], artifacts: [] }));
  assert.equal(await rt.api.openScheduledRunChat({
    sessionId: 'cold-cached-newer', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const waits = rt.state.chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 1, 'cached attempt-2 + persisted attempt-1 of the same op-less wait render once');
  assert.equal(waits[0].modelRecovery.attempt, 2, 'the newer cached attempt wins');
  assert.equal(waits[0].recoveryTurnId, 'turn_cached_newer', 'surviving cached item grafts the backend recoveryTurnId');
  assert.ok(String(waits[0].text || '').includes('2/5'), 'cached attempt-2 text rendered');
});

test('desktop cold reopen renders a deadline-inverted stale ceiling beside the new wait', async () => {
  // Round-5 P2-1 residual (probe R1) through the real cold-reopen call path:
  // the cached 5/5 card's deadline is still far in the future (force-quit
  // mid-backoff, immediate re-send) while the disk reconstruction holds the
  // new wait's attempt-1 row with a near deadline. The op-less cached-wins
  // collapse used to absorb + graft + freeze the new wait at the stale
  // ceiling (its later attempt-2 upsert was then rejected as regressive);
  // the direction-aware deadline gate renders both un-grafted instead.
  const rt = loadSessionsFeature({ rerenderFromMessages() {} });
  const t0 = Date.now() - 60_000;
  rt.state.activeSessionId = 'other';
  rt.sessionStates['cold-stale-ceiling'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{
      id: 212, type: 'system', text: 'Model service rate limited, 5/5 attempts.', turnErrorNotice: true,
      modelRecovery: { state: 'waiting', attempt: 5, max_attempts: 5, next_retry_at_ms: t0 + 600_000 },
      recoveryTurnId: 'ui_local_stale_ceiling',
    }],
  };
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn_new_wait', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn_new_wait', event: 'model_recovery', timestamp: t0 + 10,
      model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: t0 + 60_000 } },
  ]);
  rt.setHandler('load_session', () => ({ metadata: { id: 'cold-stale-ceiling' }, messages: [], artifacts: [] }));
  assert.equal(await rt.api.openScheduledRunChat({
    sessionId: 'cold-stale-ceiling', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  const waits = rt.state.chatItems.filter(item => item.modelRecovery?.state === 'waiting');
  assert.equal(waits.length, 2, 'the stale ceiling card and the new wait render side by side');
  assert.equal(waits[0].recoveryTurnId, 'ui_local_stale_ceiling', 'stale ceiling card stays un-grafted');
  assert.equal(waits[1].recoveryTurnId, 'turn_new_wait', 'the new wait keeps its own card');
});

test('desktop recovery slow disk hydration drops stale cached foreground waiting closed on disk', async () => {
  const rt = loadSessionsFeature({ rerenderFromMessages() {} });
  const t0 = Date.now() - 60_000;
  const receipt = { state: 'waiting', operation_id: 'tauri-fg-closed', attempt: 2, max_attempts: 20, next_retry_at_ms: t0 + 120_000 };
  rt.state.activeSessionId = 'other';
  rt.sessionStates['scheduled-fg-closed'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false },
    chatItems: [{ id: 202, type: 'system', text: 'Waiting foreground', turnErrorNotice: true, modelRecovery: receipt }],
  };
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn-tauri-closed', event: 'user_start', timestamp: t0 },
    { turn_id: 'turn-tauri-closed', event: 'model_recovery', timestamp: t0 + 10, model_recovery: receipt },
    { turn_id: 'turn-tauri-closed', event: 'model_recovery', timestamp: t0 + 20,
      model_recovery: { ...receipt, state: 'recovered' } },
    { turn_id: 'turn-tauri-closed', event: 'assistant_done', timestamp: t0 + 30, status: 'completed', error: null },
  ]);
  rt.setHandler('load_session', () => ({ metadata: { id: 'scheduled-fg-closed' }, messages: [], artifacts: [] }));
  assert.equal(await rt.api.openScheduledRunChat({
    sessionId: 'scheduled-fg-closed', status: 'completed', automationId: 'task', runId: 'run',
  }, { id: 'task' }), true);
  assert.equal(rt.state.chatItems.filter(item => item.modelRecovery?.operation_id === 'tauri-fg-closed').length, 0,
    'Tauri cached restore must drop stale foreground waiting already closed on disk');
});

// ── Round-10 orphan activeTurnTimelineId window (fetch-wins switch-back) ──

test('desktop fetch-wins switch-back clears an orphan activeTurnTimelineId before the recovery consult', async () => {
  // Round-10 P5b: switching back to a live session whose cached buffer holds
  // a local ui_* user_start row replaces the timeline fetch-wins with the
  // backend log, which does not carry the ui_* row. loadWorkingSetFrom
  // restored the ui_* id into state.activeTurnTimelineId, and
  // foregroundRecoveryTurnId prefers that stale id over the fetched open
  // start — a post-switch-back foreground transient_error was recorded under
  // an orphan id the timeline cannot resolve. The switch must clear the id
  // when the committed fetched timeline does not carry it, so the consult
  // falls to the fetched open start. End-to-end like the web twin: the
  // receipt is driven through the real chat-events listener, whose
  // transient_error body records via the shared latestOpenTimelineStart over
  // the committed state — no locally mirrored selection.
  const t0 = Date.now() - 60_000;
  const uiId = 'ui_switch_target_1_0';
  const localTurnTimeline = [
    { turn_id: uiId, event: 'user_start', timestamp: t0, ts: new Date(t0).toISOString(), ui_turn_index: 0 },
  ];
  const receipt = {
    state: 'waiting', operation_id: 'orphan-consult', attempt: 1, max_attempts: 5,
    next_retry_at_ms: t0 + 120_000,
  };
  const rt = loadSessionsFeature({}, { chatEvents: true });
  rt.state.activeSessionId = 'other';
  rt.sessionStates['switch-target'] = {
    loadedFromDisk: true, messages: [], artifacts: [], queued: [], busy: false,
    thinking: { active: false }, chatItems: [],
    // remoteTurnActive keeps the buffer live on the web lane (its switch
    // escalates hydrateLiveSession from it); the desktop lane reaches the
    // same branch through the explicit hydrateLiveSession option below.
    remoteTurnActive: true,
    turnTimeline: localTurnTimeline,
    activeTurnTimelineId: uiId,
  };
  rt.setHandler('load_session', () => ({ metadata: { id: 'switch-target' }, messages: [], artifacts: [] }));
  // Backend timing log rebuilt in the turn_* namespace: the local ui_* row is gone.
  rt.setHandler('get_session_timeline', () => [
    { turn_id: 'turn_be_switch', event: 'user_start', timestamp: t0 + 5, ts: new Date(t0 + 5).toISOString() },
  ]);
  assert.equal(await rt.api.switchToSessionInternal('switch-target', false, 'test', { hydrateLiveSession: true }), true);
  assert.equal(rt.state.turnTimeline.length, 1, 'precondition: fetch-wins committed the backend timeline');
  assert.equal(rt.state.turnTimeline[0].turn_id, 'turn_be_switch');
  assert.equal(rt.state.activeTurnTimelineId, null,
    'a fetched timeline that lacks the restored id must clear it before any recovery consult');
  assert.ok(rt.chatListeners['chat:transient_error'], 'precondition: the real chat-events listener is mounted');
  rt.chatListeners['chat:transient_error']({ event: 'chat:transient_error', payload: {
    session_id: 'switch-target', error: 'Provider timeout: orphan consult', model_recovery: receipt,
  } });
  const recorded = rt.state.turnTimeline.filter(row => row && row.event === 'model_recovery');
  assert.equal(recorded.length, 1, 'the post-switch-back foreground receipt is recorded once');
  assert.equal(recorded[0].turn_id, 'turn_be_switch',
    'the owning turn id must be a fetched turn id, never the orphaned ui_* id');
});

test('desktop fetch-wins keeps a restored activeTurnTimelineId the fetched timeline still carries, and cached restore keeps it entirely', async () => {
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
  const kept = loadSessionsFeature({});
  kept.state.activeSessionId = 'other';
  kept.sessionStates['switch-target'] = makeBuffer();
  kept.setHandler('load_session', () => ({ metadata: { id: 'switch-target' }, messages: [], artifacts: [] }));
  kept.setHandler('get_session_timeline', () => [
    localTurnTimeline[0],
    { turn_id: 'turn_be_switch', event: 'user_start', timestamp: t0 + 5, ts: new Date(t0 + 5).toISOString() },
  ]);
  assert.equal(await kept.api.switchToSessionInternal('switch-target', false, 'test', { hydrateLiveSession: true }), true);
  assert.equal(kept.state.activeTurnTimelineId, uiId,
    'a fetched timeline that carries the restored id keeps the pointer');

  // Fetched timeline empty: cached restore keeps pointer and local rows.
  const cached = loadSessionsFeature({});
  cached.state.activeSessionId = 'other';
  cached.sessionStates['switch-target'] = makeBuffer();
  cached.setHandler('load_session', () => ({ metadata: { id: 'switch-target' }, messages: [], artifacts: [] }));
  cached.setHandler('get_session_timeline', () => []);
  assert.equal(await cached.api.switchToSessionInternal('switch-target', false, 'test', { hydrateLiveSession: true }), true);
  assert.equal(cached.state.activeTurnTimelineId, uiId,
    'an empty fetched log is a cached restore; the pointer must survive untouched');
  assert.equal(cached.state.turnTimeline, cached.sessionStates['switch-target'].turnTimeline,
    'cached restore commits the local timeline rows');
});

for (const bufferBusy of [false, true]) {
  test(`desktop hydrateLiveSession=true cached restore (busy=${bufferBusy}) drops closed foreground waits and keeps open waits`, async () => {
    const t0 = Date.now() - 60_000;
    const openNoOp = { state: 'waiting', attempt: 2, max_attempts: 5, turn_id: 'inner-open-eng', next_retry_at_ms: t0 + 120_000 };
    const closedNoOp = { state: 'waiting', attempt: 1, max_attempts: 5, turn_id: 'inner-closed-eng', next_retry_at_ms: t0 + 120_000 };
    const closedOp = { state: 'waiting', attempt: 1, max_attempts: 5, operation_id: 'tauri-live-closed-op', next_retry_at_ms: t0 + 120_000 };
    const rt = loadSessionsFeature({
      rerenderFromMessages() {
        rt.state.chatItems = rt.state.messages
          .filter(message => message.role === 'user')
          .map((message, index) => ({ id: index + 1, type: 'user', text: message.content[0].text }));
      },
    });
    rt.state.activeSessionId = 'other';
    rt.sessionStates['sched-live-open'] = {
      loadedFromDisk: true,
      messages: [{ role: 'user', content: [{ type: 'text', text: 'live run prompt' }] }],
      artifacts: [],
      queued: [],
      busy: bufferBusy,
      thinking: { active: bufferBusy },
      turnTimeline: [],
      activeTurnTimelineId: null,
      chatItems: [
        { id: 1, type: 'user', text: 'live run prompt' },
        { id: 2, type: 'system', text: 'open no-op wait', turnErrorNotice: true, modelRecovery: openNoOp },
        { id: 3, type: 'system', text: 'closed no-op wait', turnErrorNotice: true, modelRecovery: closedNoOp },
        { id: 4, type: 'system', text: 'closed op wait', turnErrorNotice: true, modelRecovery: closedOp },
      ],
    };
    rt.setHandler('get_session_timeline', () => [
      { turn_id: 'turn-live-old', event: 'user_start', timestamp: t0 - 1000 },
      { turn_id: 'turn-live-old', event: 'model_recovery', timestamp: t0 + 11, model_recovery: closedNoOp },
      { turn_id: 'turn-live-old', event: 'model_recovery', timestamp: t0 + 13, model_recovery: { ...closedNoOp, state: 'interrupted', next_retry_at_ms: null } },
      { turn_id: 'turn-live-outer', event: 'user_start', timestamp: t0 },
      { turn_id: 'turn-live-outer', event: 'model_recovery', timestamp: t0 + 10, model_recovery: openNoOp },
      { turn_id: 'turn-live-outer', event: 'model_recovery', timestamp: t0 + 12, model_recovery: closedOp },
      { turn_id: 'turn-live-outer', event: 'model_recovery', timestamp: t0 + 14, model_recovery: { ...closedOp, state: 'recovered' } },
    ]);
    rt.setHandler('load_session', () => ({
      metadata: { id: 'sched-live-open' },
      messages: [{ role: 'user', content: [{ type: 'text', text: 'live run prompt' }] }],
      artifacts: [],
    }));
    assert.equal(await rt.api.openScheduledRunChat({
      sessionId: 'sched-live-open', status: 'running', automationId: 'task', runId: 'run',
    }, { id: 'task' }), true);
    const waits = rt.state.chatItems.filter(item => item.modelRecovery);
    assert.equal(waits.length, 1,
      `hydrateLiveSession (bufferBusy=${bufferBusy}) keeps only timeline-open foreground waiting notice`);
    assert.equal(waits[0].modelRecovery.next_retry_at_ms, openNoOp.next_retry_at_ms);
    assert.equal(waits[0].modelRecovery.state, 'waiting');
  });
}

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

function createSharedCommit(cluster, state) {
  const sharedWindow = { PinvouModelRecovery: modelRecovery };
  const helpersPath = path.join(bridgeDir, '..', '..', '..', 'shared', 'bridge-shared-helpers.js');
  vm.runInNewContext(fs.readFileSync(helpersPath, 'utf8'), {
    window: sharedWindow, globalThis: sharedWindow, setTimeout, clearTimeout,
  });
  return sharedWindow.PinvouBridgeShared.create(cluster, {
    state,
    runSyncOnSession(_sid, fn) { fn(); },
    resetPendingAssistant() {},
    stopThinking() {},
    rerenderFromMessages() {},
    filterSessionArtifacts(list) { return list || []; },
    mergeHydratedArtifacts(list) { return list || []; },
    mergeHydratedChatItems(kept) { state.chatItems.push(...kept); },
    saveWorkingSetTo() {},
    notify() {},
    currentStreamId: { value: 0 },
    currentStreamText: { value: '' },
    pendingAssistantText: { value: '' },
    pendingAssistantBlocks: { value: [] },
    itemIdSeq: { value: 0 },
    toolMeta: { value: {} },
  });
}

for (const cluster of ['tauriMain', 'web']) {
  test(`reconcile commit (${cluster}) drops foreground waiting on idle commit despite open local turnTimeline`, () => {
    const t0 = Date.now() - 60_000;
    const fgReceipt = { operation_id: 'fg-stale-open', state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: t0 + 120_000 };
    const childReceipt = { agent_id: 'child-open', operation_id: 'child-still-open', state: 'waiting', attempt: 1, max_attempts: 3 };
    const openLocalTimeline = [
      { turn_id: 'turn-local-open', event: 'user_start', timestamp: t0, ts: new Date(t0).toISOString(), ui_turn_index: 0 },
      { turn_id: 'turn-local-open', event: 'model_recovery', timestamp: t0 + 10, ts: new Date(t0 + 10).toISOString(), model_recovery: fgReceipt },
      { turn_id: 'agent:child-open', event: 'model_recovery', timestamp: t0 + 20, ts: new Date(t0 + 20).toISOString(), model_recovery: childReceipt },
    ];
    const state = {
      activeSessionId: 's-reconcile-fg',
      messages: [],
      busy: true,
      chatItems: [
        { id: 1, type: 'system', text: 'Stale foreground wait', turnErrorNotice: true, modelRecovery: fgReceipt },
        { id: 2, type: 'system', text: 'Open child wait', turnErrorNotice: true, modelRecovery: childReceipt },
      ],
      artifacts: [],
      turnTimeline: openLocalTimeline,
    };
    const buf = { turnTimeline: openLocalTimeline, busy: true };
    const saved = {
      messages: [{ role: 'user', content: [{ type: 'text', text: 'prompt' }] }],
      artifacts: [],
      transcript_revision: 'rev-idle',
    };
    const shared = createSharedCommit(cluster, state);
    shared.commitReconciledWorkingSet('s-reconcile-fg', buf, saved);
    assert.equal(state.busy, false, 'idle reconcile commits busy=false');
    assert.equal(buf.busy, false, 'buffer busy flag released');
    assert.equal(state.chatItems.some(item => item.modelRecovery?.operation_id === 'fg-stale-open'), false,
      'stale local turnTimeline openness alone must not retain foreground waiting after idle reconcile');
    assert.equal(state.chatItems.filter(item => item.modelRecovery?.operation_id === 'child-still-open').length, 1,
      'child wait still open in timeline is preserved');
    assert.equal(state.messages.length, saved.messages.length, 'authoritative transcript installed');
  });

  test(`reconcile commit (${cluster}) falls back to buf.turnTimeline when local turnTimeline is empty`, () => {
    const t0 = Date.now() - 60_000;
    const closedChild = { agent_id: 'child-closed', operation_id: 'child-closed-op', state: 'waiting', attempt: 1, max_attempts: 3 };
    const openChild = { agent_id: 'child-live', operation_id: 'child-live-op', state: 'waiting', attempt: 1, max_attempts: 3 };
    const bufTimeline = [
      { turn_id: 'agent:child-closed', event: 'model_recovery', timestamp: t0 + 10, model_recovery: closedChild },
      { turn_id: 'agent:child-closed', event: 'model_recovery', timestamp: t0 + 20,
        model_recovery: { ...closedChild, state: 'stopped' } },
      { turn_id: 'agent:child-live', event: 'model_recovery', timestamp: t0 + 15, model_recovery: openChild },
    ];
    const state = {
      activeSessionId: 's-reconcile-buf',
      messages: [],
      busy: false,
      chatItems: [
        { id: 1, type: 'system', text: 'Closed child', turnErrorNotice: true, modelRecovery: closedChild },
        { id: 2, type: 'system', text: 'Open child', turnErrorNotice: true, modelRecovery: openChild },
      ],
      artifacts: [],
      turnTimeline: [],
    };
    const buf = { turnTimeline: bufTimeline, busy: false };
    const shared = createSharedCommit(cluster, state);
    shared.commitReconciledWorkingSet('s-reconcile-buf', buf, { messages: [], artifacts: [] });
    assert.equal(state.busy, false);
    assert.equal(state.chatItems.some(item => item.modelRecovery?.operation_id === 'child-closed-op'), false,
      'buf.turnTimeline closure evidence must be consulted when state.turnTimeline is empty');
    assert.equal(state.chatItems.filter(item => item.modelRecovery?.operation_id === 'child-live-op').length, 1);
  });
}
