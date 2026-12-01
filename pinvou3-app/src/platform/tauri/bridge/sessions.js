/** Session working sets, switching, hydration, and lifecycle operations. */
(function (root) {
  "use strict";
  // biome-ignore lint/suspicious/noAssignInExpressions: registry bootstrap of the verbatim payload; splitting statements would diverge from the artifact
  const registry = root.__PINVOU_TAURI_BRIDGE_FEATURES__ = root.__PINVOU_TAURI_BRIDGE_FEATURES__ || {};
  registry.sessions = function (context) {let pinvouSharedtauriSessionsCache = null;
function pinvouSharedtauriSessions() {
  if (!pinvouSharedtauriSessionsCache) pinvouSharedtauriSessionsCache = window.PinvouBridgeShared.create("tauriSessions", { sessionStates, restoreEvictedSessionDraft, state, userMessageDisplayText, evictedSessionDrafts: { get value() { return evictedSessionDrafts; } }, MAX_EVICTED_SESSION_DRAFT_CHARS: { get value() { return MAX_EVICTED_SESSION_DRAFT_CHARS; } }, MAX_EVICTED_SESSION_DRAFTS: { get value() { return MAX_EVICTED_SESSION_DRAFTS; } }, sessionBufferTouchClock: { get value() { return sessionBufferTouchClock; }, set value(v) { sessionBufferTouchClock = v; } }, pruneScheduledSessionBuffers, pruneSessionBuffers, scheduledRunSessionOwners, scheduledRunOwnerTouchClock: { get value() { return scheduledRunOwnerTouchClock; }, set value(v) { scheduledRunOwnerTouchClock = v; } }, MAX_SCHEDULED_RUN_SESSION_OWNERS, enterDraft, setScheduledTaskError, notify, addSystemItem, bt, basename, switchToSessionInternal, openScheduledRunChatOnce, scheduledRunOpenInFlight, invalidateScheduledRecentRunsForSession, purgeSessionBuffer, invoke, personaPlaceholderTitles, refreshHistoryList, sessionSwitchRequestToken: { get value() { return sessionSwitchRequestToken; }, set value(v) { sessionSwitchRequestToken = v; } }, loadScheduledTaskRecentRuns, reportSidecarReadFailure, historyRefreshTimer: { get value() { return historyRefreshTimer; }, set value(v) { historyRefreshTimer = v; } }, historyRefreshPending: { get value() { return historyRefreshPending; }, set value(v) { historyRefreshPending = v; } }, currentStreamText: { get value() { return context.currentStreamText; }, set value(v) { context.currentStreamText = v; } }, currentStreamId: { get value() { return context.currentStreamId; }, set value(v) { context.currentStreamId = v; } }, pendingAssistantText: { get value() { return context.pendingAssistantText; }, set value(v) { context.pendingAssistantText = v; } }, pendingAssistantBlocks: { get value() { return context.pendingAssistantBlocks; }, set value(v) { context.pendingAssistantBlocks = v; } }, itemIdSeq: { get value() { return context.itemIdSeq; }, set value(v) { context.itemIdSeq = v; } }, toolMeta: { get value() { return context.toolMeta; }, set value(v) { context.toolMeta = v; } }, restoreSteeredWorkingSet, saveSteeredWorkingSet, currentDraftModeState, runSyncOnSession, applyAuthoritativeModeState });
  return pinvouSharedtauriSessionsCache;
}


    const state = context.state;
    // Optional hook: clean host-side per-session side tables when a
    // session buffer is reclaimed/deleted (bridge.js's modeStateEpochs,
    // the scene-events localStorage key).
    // reason === "evict" is an LRU capacity eviction, "delete" a real
    // session deletion; the host distinguishes them to keep recoverable
    // data (e.g. the scene cache key) on eviction. No return value.
    const onSessionBufferPurged = context.onSessionBufferPurged || null;
    const invoke = context.invoke;
    const listen = context.listen;
    const notify = context.notify;
    // System directory picker dialog injected by bridge.js.
    const dialogOpen = context.dialogOpen || null;
    const sessionStates = context.sessionStates;
    const scheduledRunSessionOwners = context.scheduledRunSessionOwners;
    const personaPlaceholderTitles = context.personaPlaceholderTitles;
    const runSyncOnSession = context.runSyncOnSession;
    // Approval-card replay (tri-mode): on session switch, re-insert missing approval cards from the backend registry.
    const addChatItem = context.addChatItem;
    const timeStr = context.timeStr;
    const persistMessagesFor = context.persistMessagesFor;
    const resetPendingAssistant = context.resetPendingAssistant;
    const stopThinking = context.stopThinking;
    const rerenderFromMessages = context.rerenderFromMessages;
    const syncModeState = context.syncModeState;
    const applyAuthoritativeModeState = context.applyAuthoritativeModeState;
    const currentDraftModeState = context.currentDraftModeState;
    const syncActivePersona = context.syncActivePersona;
    const syncMountedCollection = context.syncMountedCollection;
    const reconcileArtifacts = context.reconcileArtifacts;
    const loadSessionModel = context.loadSessionModel;
    const clearScheduledTaskSelection = context.clearScheduledTaskSelection;
    const invalidateScheduledRecentRunsForSession = context.invalidateScheduledRecentRunsForSession;
    const refreshHistoryListForRun = context.refreshHistoryListForRun;
    const addSystemItem = context.addSystemItem;
    const turnUsageDirty = context.turnUsageDirty;
    const basename = context.basename;
    const isAbsPath = context.isAbsPath;
    const filterSessionArtifacts = context.filterSessionArtifacts;
    const scheduleShellPoll = context.scheduleShellPoll;
    const bt = context.bt;
    const setScheduledTaskError = context.setScheduledTaskError;
    const userMessageDisplayText = context.userMessageDisplayText;
    const loadMemoryOverview = context.loadMemoryOverview;
    const isScheduledRunSession = context.isScheduledRunSession;
    const invalidateScheduledTaskReads = context.invalidateScheduledTaskReads;
    const applyScheduledRunViewed = context.applyScheduledRunViewed;
    const loadScheduledTaskRecentRuns = context.loadScheduledTaskRecentRuns;
    const loadPinvouSceneEventsForSession = context.loadPinvouSceneEventsForSession || function () { return []; };
    const syncPinvouSceneEventsForSession = context.syncPinvouSceneEventsForSession ||
      function (sid) { return Promise.resolve(loadPinvouSceneEventsForSession(sid)); };
    const loadSteeredMessagesForSession = context.loadSteeredMessagesForSession || function () { return []; };

    const syncSteeredMessagesForSession = context.syncSteeredMessagesForSession ||
      function (sid) { return Promise.resolve(loadSteeredMessagesForSession(sid)); };

    const reportSidecarReadFailure = context.reportSidecarReadFailure;
    // Persona events and pinvou reviews have no local migration cache, but the
    // backend now fails a corrupt sidecar explicitly (missing stays []). Degrade
    // to [] exactly as before, just not silently — report like the scene/steered
    // readers so a durable-data defect cannot pose as "no data".
    function loadPersonaEventsForSession(sid) { return pinvouSharedtauriSessions().loadPersonaEventsForSession(sid); }
    function loadPinvouReviewsForSession(sid) { return pinvouSharedtauriSessions().loadPinvouReviewsForSession(sid); }
    function raisePinvouSummonHighwater(reviews) { return pinvouSharedtauriSessions().raisePinvouSummonHighwater(reviews); }
    const MAX_SCHEDULED_SESSION_BUFFERS = 64;
    const MAX_SCHEDULED_RUN_SESSION_OWNERS = 64;
    // All-session buffer cap: each sessionStates entry holds the full
    // messages+chatItems (with rendered html)+artifacts (heavy sessions
    // run 1-4MB each); previously only scheduled sessions had a 64-entry
    // LRU — normal sessions stayed resident forever once visited. Cap at
    // 32: typical users actively switch among single-digit session
    // counts, 32 × 1-4MB worst case is ~32-128MB, and cold sessions
    // beyond 32 have near-zero hit rate; revisiting an evicted session
    // goes through load_session disk rehydration (already supported by
    // ensureSessionBufferLoaded/switchTo), costing one reload.
    const MAX_SESSION_BUFFERS = 32;
  // Unsent composer drafts are the one piece of a working set that cannot be
  // rebuilt from disk (transcripts hold committed content only), so eviction
  // must never drop them: before a buffer is dropped, its draft moves to this
  // side table and every rebuild path restores it. The table is bounded
  // (256 entries, 1M chars per draft — 10x the composer input cap), and when
  // a bound would be exceeded the eviction is refused instead: the buffer
  // stays resident rather than silently losing user input. Real session
  // deletion (purgeSessionBuffer) invalidates stashed drafts so they never
  // flow back into a recycled session id.
  const MAX_EVICTED_SESSION_DRAFTS = 256;
  const MAX_EVICTED_SESSION_DRAFT_CHARS = 1000000;
  let sessionBufferTouchClock = 0;
  let scheduledRunOwnerTouchClock = 0;
  const scheduledRunOpenInFlight = Object.create(null);
  const scheduledRunOpenOwners = Object.create(null);
  let sessionSwitchRequestToken = 0;
  // Navigation marker only: the record and transcript remain owned by
  // SessionStore. This prevents local working-set persistence for a proxy.
  const evictedSessionDrafts = Object.create(null);
  // Factory scope so the shared scheduleHistoryRefresh cell (deps literal)
  // can close over them.
  let historyRefreshTimer = null;
  let historyRefreshPending = false;
  // Returns true when the buffer's non-rehydratable state is safely retained
  // (or empty) and the caller may drop the buffer; false means eviction must
  // be skipped so the draft stays in the live buffer.
  function stashEvictedSessionDraft(id, buf) { return pinvouSharedtauriSessions().stashEvictedSessionDraft(id, buf); }
  function restoreEvictedSessionDraft(id, buf) {
    if (!id || !buf || buf.composerDraft) return;
    const draft = evictedSessionDrafts[id];
    if (draft) buf.composerDraft = draft;
  }
  function freshBuffer() { return pinvouSharedtauriSessions().freshBuffer(); }
function getBuffer(id) { return pinvouSharedtauriSessions().getBuffer(id); }
function isProtectedScheduledBuffer(id, buf) { return pinvouSharedtauriSessions().isProtectedScheduledBuffer(id, buf); }
  function pruneScheduledSessionBuffers(keepId) {
    const scheduledIds = Object.keys(sessionStates).filter(function (id) {
      return !!sessionStates[id].scheduledRunSession;
    });
    let overflow = scheduledIds.length - MAX_SCHEDULED_SESSION_BUFFERS;
    if (overflow <= 0) return;
    scheduledIds.sort(function (left, right) {
      const delta = (sessionStates[left].lastTouched || 0) - (sessionStates[right].lastTouched || 0);
      return delta || left.localeCompare(right);
    });
    for (let i = 0; i < scheduledIds.length && overflow > 0; i++) {
      const id = scheduledIds[i];
      let buf = sessionStates[id];
      if (!buf || id === keepId || isProtectedScheduledBuffer(id, buf)) continue;
      if (!stashEvictedSessionDraft(id, buf)) continue; // draft cannot be safely retained; keep the buffer
      delete sessionStates[id];
      delete turnUsageDirty[id];
      delete state.compactingSessions[id];
      delete state.compactionStarts[id];
      // personaPlaceholderTitles is lightweight session metadata (the marker
      // for placeholder titles that auto-rename may override); rehydration
      // never restores it, so capacity eviction must keep it and only real
      // session deletion (purgeSessionBuffer) cleans it.
      pruneScheduledRunSessionOwner(id);
      if (onSessionBufferPurged) onSessionBufferPurged(id, "evict");
      overflow -= 1;
    }
  }
function touchSessionBuffer(id, buf, scheduled) { return pinvouSharedtauriSessions().touchSessionBuffer(id, buf, scheduled); }
  // All-session LRU: the scheduled protection predicates still apply (busy/
  // queued/remote turns are never reclaimed); only idle buffers are evicted.
  // messages/chatItems rehydrate from disk; non-rehydratable drafts such as
  // composerDraft move to the evictedSessionDrafts side table first and are
  // restored on rebuild. The active session is covered by isProtected as a
  // final backstop, and a buffer whose draft cannot be safely stashed is kept
  // resident rather than evicted.
  function pruneSessionBuffers(keepId) {
    const ids = Object.keys(sessionStates);
    let overflow = ids.length - MAX_SESSION_BUFFERS;
    if (overflow <= 0) return;
    ids.sort(function (left, right) {
      const delta = (sessionStates[left].lastTouched || 0) - (sessionStates[right].lastTouched || 0);
      return delta || left.localeCompare(right);
    });
    for (let i = 0; i < ids.length && overflow > 0; i++) {
      const id = ids[i];
      let buf = sessionStates[id];
      if (!buf || id === keepId || isProtectedScheduledBuffer(id, buf)) continue;
      if (!stashEvictedSessionDraft(id, buf)) continue; // draft cannot be safely retained; keep the buffer
      delete sessionStates[id];
      delete turnUsageDirty[id];
      delete state.compactingSessions[id];
      delete state.compactionStarts[id];
      // personaPlaceholderTitles survives capacity eviction (see the comment
      // at the scheduled eviction site); only purgeSessionBuffer (real
      // deletion) cleans it.
      if (onSessionBufferPurged) onSessionBufferPurged(id, "evict");
      overflow -= 1;
    }
  }
  function purgeSessionBuffer(id) {
    if (typeof id !== "string" || !id) return;
    delete sessionStates[id];
    // Real session deletion: any stashed draft is invalidated too and must not flow back into a rebuilt buffer with the same id.
    delete evictedSessionDrafts[id];
    if (onSessionBufferPurged) onSessionBufferPurged(id, "delete");
    delete turnUsageDirty[id];
    delete state.compactingSessions[id];
    delete state.compactionStarts[id];
    delete personaPlaceholderTitles[id];
    delete scheduledRunSessionOwners[id];
    if (state.scheduledRunContext && state.scheduledRunContext.sessionId === id) {
      state.scheduledRunContext = null;
    }
    if (state.scheduledTaskCreationSessionId === id) {
      state.scheduledTaskCreationSessionId = null;
    }
    if (state.activeSessionId === id) {
      state.activeSessionId = null;
      loadWorkingSetFrom(freshBuffer());
    }
  }
function registerScheduledRunOwner(id, phase) { return pinvouSharedtauriSessions().registerScheduledRunOwner(id, phase); }
function scheduledRunOwnerVisibleRank(id) { return pinvouSharedtauriSessions().scheduledRunOwnerVisibleRank(id); }
function scheduledRunOwnerPriority(id) { return pinvouSharedtauriSessions().scheduledRunOwnerPriority(id); }
  function isProtectedScheduledRunOwner(id) {
    return scheduledRunOwnerPriority(id) > 1;
  }
  function pruneScheduledRunSessionOwner(id) {
    if (!scheduledRunSessionOwners[id] || isProtectedScheduledRunOwner(id, null)) return;
    delete scheduledRunSessionOwners[id];
  }
function pruneScheduledRunSessionOwners() { return pinvouSharedtauriSessions().pruneScheduledRunSessionOwners(); }
function isScheduledRunTerminal(status) { return pinvouSharedtauriSessions().isScheduledRunTerminal(status); }
function rememberScheduledRunOwner(run) { return pinvouSharedtauriSessions().rememberScheduledRunOwner(run); }
function scheduledRunBuffer(id) { return pinvouSharedtauriSessions().scheduledRunBuffer(id); }
function markScheduledInitialTurnActive(id) { return pinvouSharedtauriSessions().markScheduledInitialTurnActive(id); }
function markScheduledInitialTurnTerminal(id) { return pinvouSharedtauriSessions().markScheduledInitialTurnTerminal(id); }
function beginScheduledOpenActivation(id) { return pinvouSharedtauriSessions().beginScheduledOpenActivation(id); }
function rollbackScheduledOpenActivation(snapshot) { return pinvouSharedtauriSessions().rollbackScheduledOpenActivation(snapshot); }
  // steered sidecar 工作集字段经可选钩子挂回共享 loadWorkingSetFrom/saveWorkingSetTo
  //（上游 ef98a715ee 同形；web lane 不传即跳过，桌面 lane 必传）。
  function restoreSteeredWorkingSet(buf) { state.steeredMessages = buf.steeredMessages || []; }
  function saveSteeredWorkingSet(buf) { buf.steeredMessages = state.steeredMessages; }
  function saveWorkingSetTo(buf) { return pinvouSharedtauriSessions().saveWorkingSetTo(buf); }
  function loadWorkingSetFrom(buf) { return pinvouSharedtauriSessions().loadWorkingSetFrom(buf); }
  function hydrateWorkingSetFromSaved(buf, saved) {
    if (!buf || !saved) return;
    const completedRemoteTurn = !!buf.remoteTerminalSeen || (!!buf.remoteTurnActive && !buf.busy);
    buf.messages = Array.isArray(saved.messages) ? saved.messages : [];
    buf.sessionRevision = String(saved.transcript_revision || saved.transcriptRevision || "");
    buf.chatItems = [];
    buf.turnTimeline = [];
    buf.activeTurnTimelineId = null;
    buf.artifacts = Array.isArray(saved.artifacts) ? saved.artifacts.map(function (a) {
      const p = typeof a === "string" ? a : (a.storage_path || a.path || "");
      return { path: p, basename: basename(p) };
    }) : [];
    buf.artifacts = filterSessionArtifacts(buf.artifacts, saved.metadata && saved.metadata.id);
    buf.personaEvents = [];
    buf.pinvouReviews = [];
    buf.pinvouSceneEvents = loadPinvouSceneEventsForSession(saved.metadata && saved.metadata.id);
    buf.steeredMessages = loadSteeredMessagesForSession(saved.metadata && saved.metadata.id);
    if (completedRemoteTurn) {
      buf.remoteTurnActive = false;
      buf.remoteTerminalSeen = false;
      buf.remoteBaselineMessageCount = null;
      buf.remoteBaselineTrusted = false;
      buf.remoteExpectedAssistantKey = "";
      buf.remoteCommittedRevision = "";
      buf.deferredRemoteUserEvent = null;
    }
    buf.stream = {
      currentStreamText: "", currentStreamId: 0, pendingAssistantText: "",
      pendingAssistantBlocks: [], itemIdSeq: 0, toolMeta: {},
    };
  }
  async function ensureSessionBufferLoaded(sid) {
    if (!sid) return;
    if (sid === state.activeSessionId) return;
    let buf = getBuffer(sid);
    const meta = state.sessions.find(function (s) { return s.id === sid; }) || {};
    const knownCount = Number(meta.message_count || 0);
    if (buf.busy) return;
    if (buf.loadedFromDisk && (!knownCount || buf.messages.length >= knownCount)) return;
    if (!buf.loadedFromDisk && buf.messages.length && (!knownCount || buf.messages.length >= knownCount)) return;
    // 批次序写入资格(2026-11-28 review P2:迟到的后台读取):同一空闲会话可能
    // 并发两次后台读取(会话事件与辅助链路各自触发)。两次读取各自的三段读取
    // 都能通过版本核对,但先发起的快照更旧;旧结果在新结果之后返回并提交,
    // 缓存正文和时间线整体回退。读取发起即取批次序,提交前确认仍是最新一次
    // 发起的读取,否则放弃——写入资格归最新读取;读取在途期间会话转入前台
    // (active)的,提交资格归前台路径。
    buf.backgroundLoadSeq = (buf.backgroundLoadSeq || 0) + 1;
    const loadSeq = buf.backgroundLoadSeq;
    let saved = await invoke("load_session", { id: sid, setActive: false });
    const savedMessages = saved && Array.isArray(saved.messages) ? saved.messages : [];
    const savedMetadataCount = saved && saved.metadata ? Number(saved.metadata.message_count || 0) : 0;
    const savedCount = Math.max(Number.isFinite(savedMetadataCount) ? savedMetadataCount : 0, savedMessages.length);
    // Shell 轮询等后台展示项会先写入 chatItems，但不代表会话正文已经加载。
    // 只有内存里确有 transcript messages 且不短于磁盘版本时，才能跳过 hydration。
    if (buf.messages.length && savedCount <= buf.messages.length) {
      if (loadSeq === buf.backgroundLoadSeq) buf.loadedFromDisk = true;
      return;
    }
    // 下载挂起期间后台回合可能已开始（busy 置位、直播流写入中）：此时用磁盘
    // 快照 hydrate 会截断正在流式生成的内容，必须复检后放弃（审计）。
    if (buf.busy || buf.remoteTurnActive) return;
    // 读取期间后台回合可能已开始:复检后放弃(hydrate 尚未发生,审计防线)。
    if (buf.busy || buf.remoteTurnActive) return;
    // 最后一次等待后的写入资格验收 + 一次提交完整快照(2026-11-28 review
    // P2 批8:半成品发布与时间线退回):此前正文先 hydrate、展示先清空,再
    // 逐个 await 辅助读取——窗口内前台快路径会把「有正文、无时间线」的
    // 半成品缓存收进工作集,回调随后又把读取起点的旧 turnTimeline 盖到直播
    // 状态上(已显示 Completed 的一轮退回运行中);原围栏只挡首次写入前的
    // 迟到,挡不住写入后的辅助读取窗口。现在辅助读取全部提前取齐,最后
    // 一次 await 之后才正式验收写入资格,并把 hydrate、辅助数据、时间线、
    // 展示重建、loadedFromDisk 收进一段无 await 的同步提交——半成品窗口
    // 不复存在;辅助读取在途期间转前台/开轮/被新读取取代的,此刻 hydrate
    // 仍未发生,放弃即无痕。辅助读取窗口内后台回合已收尾的(正文计数已
    // 不落后磁盘快照),按首读早退同一口径跳过 hydration,不用旧快照截断
    // 直播状态。
    const committedMessages = saved && Array.isArray(saved.messages) ? saved.messages : [];
    const committedMetadataCount = saved && saved.metadata ? Number(saved.metadata.message_count || 0) : 0;
    const committedCount = Math.max(Number.isFinite(committedMetadataCount) ? committedMetadataCount : 0, committedMessages.length);
    const personaEvents = await loadPersonaEventsForSession(sid);
    const pinvouReviews = await loadPinvouReviewsForSession(sid);
    const pinvouSceneEvents = await syncPinvouSceneEventsForSession(sid);
    const steeredMessages = await syncSteeredMessagesForSession(sid);
    if (buf.busy || buf.remoteTurnActive) return;
    if (buf.messages.length && committedCount <= buf.messages.length) {
      if (loadSeq === buf.backgroundLoadSeq) buf.loadedFromDisk = true;
      return;
    }
    if (loadSeq !== buf.backgroundLoadSeq || sid === state.activeSessionId) return;
    hydrateWorkingSetFromSaved(buf, saved);
    buf.personaEvents = await loadPersonaEventsForSession(sid);
    buf.pinvouReviews = await loadPinvouReviewsForSession(sid);
    raisePinvouSummonHighwater(buf.pinvouReviews); // 后台缓冲提交即验收抬底(r5 审 M1)
    buf.pinvouSceneEvents = await syncPinvouSceneEventsForSession(sid);
    buf.steeredMessages = await syncSteeredMessagesForSession(sid);
    try { buf.turnTimeline = await invoke("get_session_timeline", { sessionId: sid }) || []; } catch { buf.turnTimeline = []; }
    // 手机可能在桌面仍停留草稿页/其他 session 时先唤醒这个后台 session。
    // 仅 hydrate messages 而把 chatItems 留空，会让后续 switchToSession 命中缓存快路径，
    // 不再 rerenderFromMessages，桌面便只看得到手机唤醒后的新内容，历史像是“丢了”。
    // 在首次磁盘 hydration 后先完整重建展示层，流式增量随后照常追加；
    // buf.busy 时上方已提前返回，不会覆盖正在流式生成的实时 chatItems。
    runSyncOnSession(sid, function () {
      resetPendingAssistant();
      rerenderFromMessages();
    });
    buf.loadedFromDisk = true;
  }
  // 把 active 工作集存好后切到 id 的 buffer(opts.fresh=新建空 buffer)。
  function switchActiveTo(id, opts) {
    // 离开草稿（无论物化还是切去既有会话），未消费的开关寄存意图作废。
    state.pendingDraftMultiAgent = false;
    state.pendingDraftModelRef = null;
    // Set the new active before touching the old buffer: the LRU
    // eviction triggered by touch relies on activeSessionId as the
    // backstop protecting the target session; touching the old one first
    // (active still pointing at the old value) would evict an idle target
    // that happens to be oldest, and the subsequent freshBuffer()
    // replacement would silently show an empty session.
    const previousActiveId = state.activeSessionId;
    state.activeSessionId = id;
    if (previousActiveId) saveWorkingSetTo(getBuffer(previousActiveId));
    let buf = sessionStates[id];
    if (!buf || (opts && opts.fresh)) {
      buf = sessionStates[id] = freshBuffer();
      // fresh is for sessions just materialized on this side: the empty
      // buffer is the authoritative view and must be marked
      // loadedFromDisk — otherwise switchToSessionInternal's fast-path
      // gate routes it to the slow path as an event-rebuilt incomplete
      // buffer, the freshBuffer() replacement bypasses the side-table
      // stash, and the buffer's unsent draft is silently dropped (same
      // gate as the web bridge). fresh does not restore a side-table
      // draft: id-reuse scenarios must not resurrect an old stash.
      if (opts && opts.fresh) buf.loadedFromDisk = true;
      else restoreEvictedSessionDraft(id, buf);
    }
    touchSessionBuffer(id, buf, id.indexOf("sched-") === 0);
    loadWorkingSetFrom(buf);
    state.artifacts = filterSessionArtifacts(state.artifacts, id);
    scheduleShellPoll(id, true);
  }
  // 在指定 session 的工作集上跑一段【同步】逻辑。sid 是 active → 直接跑(零行为变化);
  // 否则临时切到该 buffer 跑完再切回(期间不 notify)。
  // 整表覆盖式刷新：并发调用（list_changed 事件、chat:done 收尾、归档/改名等操作）
  // 乱序返回时旧列表会覆盖新列表（如刚删除的会话复活、改名被回退）。用请求序号
  // 做后发者胜（审计）。
  let historyListSeq = 0;
  async function refreshHistoryList() {
    const seq = ++historyListSeq;
    try {
      const sessions = await invoke("list_sessions");
      if (seq !== historyListSeq) return;
      state.sessions = sessions;
    } catch (e) {
      if (seq !== historyListSeq) return;
      console.warn("list_sessions failed", e);
      // Keep the previously observed list on a transient refresh failure:
      // publishing an empty snapshot here would read as "every task deleted"
      // to the aux-chat purge reconcile (wireAuxSessionPurge), which would
      // then purge every task's unsent drafts and staged quotes. The archived
      // leg below keeps its previous list on failure for the same reason.
      state.sessions = state.sessions || [];
    }
    try {
      const archivedSessions = await invoke("list_archived_sessions");
      if (seq !== historyListSeq) return;
      state.archivedSessions = archivedSessions;
    } catch (e) {
      if (seq !== historyListSeq) return;
      state.archivedSessions = state.archivedSessions || [];
    }
    notify();
  }

  // 进入草稿态:不创建 session,只清空工作集 + activeSessionId=null,落在「你好」欢迎页。
  // session 在首次有实质内容(发消息 / 加卡牌,见 ensureSession)时才物化——这样会话列表里
  // 永远不会堆积没用过的空「新对话」(ChatGPT/Claude 式 lazy session)。
  function enterDraft() {
    sessionSwitchRequestToken += 1; // 新建/返回草稿会话使任何仍在等待的 load_session 结果失效
    state.scheduledRunContext = null;
    state.draftEpoch++; // 每次点击都自增——含下面提前返回的「已在草稿态」分支,让前端能重置 welcomeToolId
    state.scheduledTaskPendingGuide = null; // 换了对话,未发送的定时任务引导词作废
    // 新草稿从关闭状态开始：寄存意图作废，开关行显示同步复位。
    state.pendingDraftMultiAgent = false;
    state.pendingDraftModelRef = null;
    state.currentSessionModelId = null;
    state.currentSessionModelRef = null;
    if (state.modeState && state.modeState.multiAgent) {
      state.modeState = { mode: state.modeState.mode || "yolo", multiAgent: false };
    }
    // The staged explicit mode of a bound draft is registered intent too and is
    // invalidated together with the draft.
    state.pendingDraftMode = null;
    // A new draft resets to the default workspace: the previous draft's directory
    // choice must not carry over (shared by both early-return branches).
    state.draftWorkspacePath = null;
    state.draftWorkspaceRoots = [];
    state.draftProjectId = null;

    // 已在干净草稿态 → 只 notify(epoch 已自增)。注意要连 chatItems 一起判空:messages 与 chatItems
    // 会背离(persona 气泡 / ensureSession 失败的 system 报错卡只进 chatItems),否则残留卡顶掉「你好」。
    if (!state.activeSessionId && state.messages.length === 0 && state.chatItems.length === 0) {
      state.composerDraft = "";
      // 草稿 mode 显示 = 当前 lane 全局默认（两分 lane 语义，design 并入 work）。
      state.modeState = currentDraftModeState();
      notify();
      return true;
    }
    if (state.activeSessionId) saveWorkingSetTo(getBuffer(state.activeSessionId));
    state.activeSessionId = null;
    loadWorkingSetFrom(freshBuffer());
    // freshBuffer's modeState is the generic default (auto, tri-mode); the
    // draft display must be overridden with this lane's global default (the
    // work lane's last_mode).
    state.modeState = currentDraftModeState();
    notify();
    return true;
  }
  // 公开「新建对话」入口(侧边栏按钮)= 进草稿态。名字保留以兼容前端调用。
async function createNewSession() { return pinvouSharedtauriSessions().createNewSession(); }

  // 团队接力等显式工作入口需要立即获得稳定 session id 以建立本机关联；
  // 这类用户动作已经确认要开始工作，不适用侧边栏空草稿的 lazy 语义。
  // 前台物化的草稿内容保护（round-38 review P2，诊断直达）：protectUserDraft
  // 供「等待窗口之后才晚到」的物化调用方（设备页排查动作在 prompt 采样
  // resolve 后才物化）使用——窗口里用户新建对话并输入未发送文本 / 选了工作
  // 目录时，下面 enterDraft 的工作集清空会把这份内容原地吞掉。此刻活动目标
  // 仍是未物化草稿（activeSessionId 为空）且草稿带用户内容（输入文本或目录
  // 绑定）时直接返回 null，调用方按守卫语义放弃发送、内容原地保留；无参
  // 调用保持原语义（点击即时的显式工作入口，如团队接力，仍按「用户已确认
  // 开始工作」覆盖旧草稿）。
  //
  // 后台物化（round-39 review P2，zhuowp：切到既有会话后不得前台物化）：
  // prompt 窗口决算发现用户已切到既有会话 B 时，晚到的物化调用方改走
  // background——B 非空使 protectUserDraft 拦不住，前台路径 enterDraft 的工作
  // 集清空 + switchActiveTo 会把活动工作集切到新会话并 notify，订阅快照随之
  // 携带诊断会话的 chatItems/activeSessionId，B 的正文在 ChatView 被顶掉。
  // 本路径只做创建与登记：后端 create_session（无目录绑定的普通新会话，与
  // 前台空草稿物化同参）+ 空 buffer 登记 sessionStates（sendMessageToSession
  // 的存在性第二把尺子，与 ensureSession 导航中止分支同款）+
  // refreshHistoryList 入侧栏历史（其 notify 只刷列表，不动
  // activeSessionId/chatItems）；不 enterDraft、不切工作集、不抢活动会话，
  // 返回真实 sid 供调用方后台发送。创建失败静默返回 null（addSystemItem 会
  // 把报错卡写进用户当前会话的正文，后台路径不得污染），由调用方按发送失败
  // 契约处理；materializeSession 无 background 选项的调用方不受影响。
  async function createBackgroundSession() {
    try {
      const meta = await invoke("create_session", {
        workspacePath: null,
        workspaceRoots: null,
        projectId: null,
        // 后台诊断会话不得抢占后端活动会话（review P2，zhuowp）：前端工作集
        // 已保持停在 B，但 create_session 的 set_active 后端缺省
        // unwrap_or(true)，缺省调用会静默把 SessionStore.active 切到诊断会话
        // ——按活动会话键控的后端操作（定时记忆压缩等）随之改道。显式
        // setActive:false 与 Web 宿主 web_access_create_session（Some(false)）
        // 契约对齐；前台物化路径保持缺省激活不变。
        setActive: false,
      });
      sessionStates[meta.id] = freshBuffer();
      sessionStates[meta.id].loadedFromDisk = true;
      await refreshHistoryList();
      return meta.id;
    } catch (e) {
      console.warn("background create_session failed", e);
      return null;
    }
  }
  async function materializeSession(options) {
    if (options && options.protectUserDraft && !state.activeSessionId
      && (String(state.composerDraft || "").length > 0 || state.draftWorkspacePath)) {
      return null;
    }
    if (options && options.background) return createBackgroundSession();
    if (!enterDraft()) return null;
    return ensureSession();
  }

  // ── Draft-state working directory selection (plain chat, mirroring the code
  // mode draft selector) ────────────────────────────────────────────────
  // The recents list shares key and semantics with src/shared/workspace-recents.js.
  // This file is a <script src> classic script and cannot import that ES module,
  // so the codec lives in the shared bridge payload
  // (src/shared/bridge-shared-helpers.js, loaded before both bridges); tests/
  // chat_draft_workspace_logic.test.mjs locks the bridge-side behavior,
  // tests/workspace_recents_logic.test.mjs the shared module.
  function rememberDraftWorkspaceRecent(path) { return pinvouSharedtauriSessions().rememberDraftWorkspaceRecent(path); }
  // Recents-list cleanup policy after create_session fails: prune only when the
  // backend explicitly rejected the path (invalid workspace_path — the directory
  // is stale or deleted); transient errors must not remove valid entries. Prune
  // by the boundWorkspace captured at materialization, not the live
  // draftWorkspacePath — if the user re-picks X2 while X1's creation is in
  // flight, X1 is the one that fails and the valid X2 must survive.
  function maybePruneFailedWorkspaceRecent(boundWorkspace, error) { return pinvouSharedtauriSessions().maybePruneFailedWorkspaceRecent(boundWorkspace, error); }

  // Effective in draft state only; path = null means back to the default
  // (session-private directory).
  // Returns whether the draft was staged: an active session owns the
  // composer's binding, so a call during one is a documented silent no-op.
  // The container reads this to keep the grant notice honest (a toast for a
  // staging that never happened would claim access the session does not
  // have; review #484 MINOR).
  function setDraftWorkspace(path, extras) {
    if (state.activeSessionId) return false;
    const previousWorkspacePath = state.draftWorkspacePath || null;
    // Every accepted binding change is a new draft generation for staged-mode
    // ownership (JensenChen28 07:02Z P2): this call clears the staged mode on
    // unbind and re-picks the directory on bind, so an in-flight draft-era
    // booking whose write-time epoch capture predates it must not stage into
    // the binding it did not make — bump the epoch like enterDraft does.
    state.draftEpoch += 1;
    state.draftWorkspacePath = path || null;
    state.draftProjectId = (extras && extras.projectId) || null;
    state.draftWorkspaceRoots = (extras && Array.isArray(extras.workspaceRoots))
      ? extras.workspaceRoots
      : (path ? [String(path)] : []);
    // Binding/unbinding switches the draft mode display lane (bound → code lane,
    // unbound → back to this lane's default); any actual binding change — an
    // unbind OR a direct workspace-to-workspace switch — invalidates the
    // previous binding's staged explicit mode so it cannot carry into the new
    // binding (zhuowp 6349551222 P2 #2). A same-path re-pick is not a new
    // binding and keeps the draft's own staged choice.
    if (!state.draftWorkspacePath || previousWorkspacePath !== state.draftWorkspacePath) {
      state.pendingDraftMode = null;
    }
    state.modeState = currentDraftModeState();
    notify();
    return true;
  }
  // System directory picker: on success, records the path in the recents list,
  // writes it back to the draft selection, and returns the selected path;
  // returns null on user cancel (or dialog unavailable / not in draft state)
  // without changing the current selection.
  async function pickDraftWorkspace() {
    if (state.activeSessionId || !dialogOpen) return null;
    const selected = await dialogOpen({ directory: true, multiple: false, title: bt("pickFolderTitle") });
    const path = Array.isArray(selected) ? selected[0] : selected;
    if (!path) return null;
    rememberDraftWorkspaceRecent(path);
    setDraftWorkspace(path);
    return path;
  }

  // Tauri's rejection message for an unregistered command (compat detection for
  // older backends without the command); an unavailable invoke itself (web-side
  // stub) is treated the same way as "command missing".
  function isCommandMissingError(error) {
    const message = String((error && error.message) || error || "");
    return /unknown command|command not found|not implemented|invoke is unavailable/i.test(message);
  }

  // Working directory binding of a materialized session (plain-chat bound
  // workspace sessions; safety posture aligned with the code mode): returns the
  // full bound path, null when unbound, and null for older backends without the
  // command (UI shows no binding indicator). Other query failures (transient
  // errors) propagate to the caller — the YOLO confirmation gate relies on that
  // to fail closed with one extra confirmation rather than silently skipping a
  // bound session.
  async function getSessionWorkspaceBinding(sessionId) {
    if (!sessionId) return null;
    try {
      const binding = await invoke("get_session_workspace_binding", { sessionId });
      return typeof binding === "string" && binding ? binding : null;
    } catch (error) {
      if (isCommandMissingError(error)) return null;
      throw error;
    }
  }

  // 草稿态首次有实质内容时真正向后端创建 session 并切为 active;已有 active 直接返回。
  // 返回新 session id,创建失败返回 null。调用方:sendMessage(首条消息) / equipPersona(加卡)。
  // 并发防护（审计）：草稿态双击发送会并发 create_session，导致两条消息分家到两个新
  // 会话——in-flight 复用同一 promise；create_session await 期间用户切走会物化在错误
  // 会话（导航被劫持）——物化前校验 activeSessionId 仍为空，已切走则只登记后台 buffer。
  // Synchronous capture point for the materialization payload (workspace
  // binding + keychain snapshot + project ownership); a standalone small
  // function so ensureSession's decision complexity does not keep growing.
  function captureDraftWorkspaceBinding() {
    const boundWorkspace = state.draftWorkspacePath || null;
    const roots = state.draftWorkspaceRoots || [];
    return {
      boundWorkspace,
      // The keychain/project ownership is only passed with a bound draft (a
      // temporary draft is always null); the materialization-failure rollback
      // path restores the draft by value, so this returns the raw values, not
      // read-only copies.
      boundRoots: roots,
      boundProjectId: state.draftProjectId || null,
      payloadRoots: boundWorkspace && roots.length ? roots : null,
      payloadProjectId: boundWorkspace ? (state.draftProjectId || null) : null,
    };
  }
  let ensureSessionInFlight = null;
  let ensureSessionDraftOutcome = null;
  async function ensureSession(draftOwner) {
    function applyDraftOutcome(outcome) {
      if (!draftOwner || !outcome || draftOwner.draftEpoch !== outcome.epoch) return;
      draftOwner.createdSessionId = outcome.createdSessionId;
      if (outcome.rollbackEpoch !== undefined) {
        draftOwner.rollbackFromDraftEpoch = outcome.epoch;
        draftOwner.draftEpoch = outcome.rollbackEpoch;
      }
    }
    if (state.activeSessionId) return state.activeSessionId;
    if (ensureSessionInFlight) {
      const pendingOutcome = ensureSessionDraftOutcome;
      const pendingResult = await ensureSessionInFlight;
      if (draftOwner && pendingOutcome && draftOwner.draftEpoch === pendingOutcome.epoch) {
        applyDraftOutcome(pendingOutcome);
      }
      return pendingResult;
    }
    // 捕获导航 token：仅判 activeSessionId 覆盖不了「再进草稿」——enterDraft
    // 只推进 token 不改 activeSessionId（仍为 null），在途 create_session 返回
    // 后必须连同 token 一起校验，否则会劫持用户新进的草稿（三审 P1）。
    // 物化当前草稿即一次本地导航意图：登记时前移 token，让仍在等待的
    // load_session/旧物化结果同步失效（B enterDraft 同语义）。
    const draftOutcome = { epoch: Number(state.draftEpoch || 0), createdSessionId: null,
      navToken: ++sessionSwitchRequestToken };
    ensureSessionDraftOutcome = draftOutcome;
    // Capture the materialization payload synchronously, outside the try: the
    // catch-side rollback and the recents cleanup both need the values bound by
    // THIS creation, and a try-scoped const would be out of scope there. Later
    // selections made during the await cannot affect this creation. The
    // post-materialization lane default application likewise keys off whether
    // this creation was bound.
    const { boundWorkspace, boundRoots, boundProjectId, payloadRoots, payloadProjectId } =
      captureDraftWorkspaceBinding();
    // eslint-disable-next-line sonarjs/cognitive-complexity -- single materialization state machine (navigation guards + multi-agent rollback + lane defaults); split tracked separately
    const p = (async function () {
      // 多 session 并发:不预热 engine。新建空 session 的 buffer 由 switchActiveTo({fresh}) 起。
      try {
        const meta = await invoke("create_session", {
          workspacePath: boundWorkspace,
          workspaceRoots: payloadRoots,
          projectId: payloadProjectId,
        });
        // Round-24 review L07-F2: the in-memory defaults copy refreshes only
        // at startup and has no backend change broadcast — materializing an
        // unbound session with the stale copy could overwrite a second
        // client's newer default with this client's stale one (widened from
        // Plan-only to the widest mode by tri-mode). Read the CURRENT
        // defaults from the backend for both materialization legs; on
        // failure fall back to the cached copy (fail-soft).
        let materializeDefaults = state.modeDefaults;
        try {
          const fresh = await invoke("get_mode_defaults");
          // ModeDefaultsView shape guard ({work, code}): a null/wrong-shaped
          // response (old backend, stubbed invoke) keeps the cached copy.
          if (fresh && typeof fresh === "object" && ("work" in fresh || "code" in fresh)) {
            materializeDefaults = fresh;
          }
        } catch { /* keep the cached copy */ }
        // create_session 等待期间用户可能已发送/清空输入，必须读取最新值，
        // 不能把 await 前的已发送文本带入新 session。
        let composerDraft = state.composerDraft || "";
        // create_session 等待期间用户可能已退出草稿（切到既有会话或再进草稿）：
        // 物化不得劫持 active（审计 F1），新会话登记为后台 buffer 等下次切换，
        // 调用方按 null 处理不发送本条消息。离开草稿的寄存开关意图一并作废。
        // 「切到既有会话」→ activeSessionId 非空；「再进草稿」→ activeSessionId
        // 仍为 null 但导航 token 已前移——两种导航都中止物化（三审 P1）。
        if (state.activeSessionId || draftOutcome.navToken !== sessionSwitchRequestToken) {
          state.pendingDraftMultiAgent = false;
          // Materialization-abort parity (review P2, background-default): the
          // abort leg used to drop the mode intent entirely — a background-
          // registered session kept the backend Auto resolution even under an
          // explicit work-lane default (unbound) or a draft-staged mode
          // (bound). Apply the same mode the committed leg would have
          // applied, server-side (the per-session record); the background
          // buffer's display state converges on the next switch
          // (get_mode_state). Fire-and-forget: the abort leg must not hold
          // the caller's send on a mode round trip, and a failed application
          // degrades to the Auto fallback.
          const abortStagedMode = state.pendingDraftMode;
          state.pendingDraftMode = null;
          const abortLaneDefault = boundWorkspace
            ? null
            : (materializeDefaults && materializeDefaults[state.modeLane === "code" ? "code" : "work"]);
          const abortMode = boundWorkspace
            ? (["plan", "yolo", "auto"].includes(abortStagedMode) ? abortStagedMode : null)
            : (["plan", "yolo", "auto"].includes(abortLaneDefault) ? abortLaneDefault : null);
          if (abortMode) {
            // Still fire-and-forget (the abort leg must not hold the
            // caller's send on a mode round trip), but the outcome is no
            // longer dropped (round-24 review M2): persist_error means the
            // mode IS effective engine-side while the durable record can
            // reopen as the old value — surface the same truthful notice
            // as the committed legs, scoped to the created session; a
            // rejected command surfaces the switch-failure notice (a
            // failed application degrades to the Auto fallback, and the
            // user can see why the staged mode did not stick).
            const abortAttempt = (abortMode === "plan"
              ? invoke("set_plan_mode_next", { sessionId: meta.id })
              : abortMode === "yolo" && boundWorkspace
              ? invoke("exit_plan_to_yolo", { sessionId: meta.id })
              : invoke("set_session_mode", { sessionId: meta.id, mode: abortMode }));
            abortAttempt
              .then(function (abortOutcome) {
                if (abortOutcome && abortOutcome.persist_error) {
                  runSyncOnSession(meta.id, function () {
                    addSystemItem(bt("modePersistFailed") + abortOutcome.persist_error);
                  });
                  notify();
                }
              })
              .catch(function (abortError) {
                runSyncOnSession(meta.id, function () {
                  addSystemItem(bt("switchModeFailed") + abortError);
                });
                notify();
              });
          }
          sessionStates[meta.id] = freshBuffer();
          sessionStates[meta.id].loadedFromDisk = true;
          draftOutcome.createdSessionId = meta.id;
          return null;
        }
        // Keep this session unpublished until its explicit model is confirmed.
        // Otherwise a second send can bypass ensureSession and use the default
        // model while selection is pending, then lose its session on rollback.
        const pendingModelRef = state.pendingDraftModelRef;
        if (pendingModelRef) {
          try {
            if (pendingModelRef.source === "LOCAL_CONFIG") {
              await invoke("set_session_model", {
                sessionId: meta.id,
                modelId: pendingModelRef.saved_model_id,
              });
            } else {
              throw new Error("unsupported model selection source");
            }
          } catch (modelError) {
            if (!state.activeSessionId && draftOutcome.navToken === sessionSwitchRequestToken) {
              draftOutcome.rollbackEpoch = Number(state.draftEpoch || 0);
            }
            // A newer navigation or model choice owns its own state. In
            // particular, never delete a session adopted by a newer navigation.
            if (state.activeSessionId || draftOutcome.navToken !== sessionSwitchRequestToken
              || state.pendingDraftModelRef !== pendingModelRef) return null;
            try {
              await invoke("delete_session", { id: meta.id });
            } catch (cleanupError) {
              // 空会话残留可手动删除，不掩盖模型选择失败。
            }
            draftOutcome.createdSessionId = null;
            if (state.activeSessionId || draftOutcome.navToken !== sessionSwitchRequestToken
              || state.pendingDraftModelRef !== pendingModelRef) return null;
            // Nothing was consumed or published: keep the current draft and
            // retry ownership rather than resetting its epoch or newer edits.
            draftOutcome.rollbackEpoch = Number(state.draftEpoch || 0);
            addSystemItem(bt("newChatFailed"));
            await refreshHistoryList();
            notify();
            return null;
          }
        }
        const currentBinding = captureDraftWorkspaceBinding();
        const workspaceChanged = pendingModelRef && (
          currentBinding.boundWorkspace !== boundWorkspace
          || currentBinding.boundProjectId !== boundProjectId
          || JSON.stringify(currentBinding.boundRoots) !== JSON.stringify(boundRoots));
        if (state.activeSessionId || draftOutcome.navToken !== sessionSwitchRequestToken
          || state.pendingDraftModelRef !== pendingModelRef || workspaceChanged) {
          if (!sessionStates[meta.id]) {
            sessionStates[meta.id] = freshBuffer();
            sessionStates[meta.id].loadedFromDisk = true;
          }
          // A navigation may recover its original message in the background
          // session. A newer model choice in the same draft keeps that draft.
          if (draftOutcome.navToken !== sessionSwitchRequestToken) draftOutcome.createdSessionId = meta.id;
          else if (!state.activeSessionId) draftOutcome.rollbackEpoch = Number(state.draftEpoch || 0);
          return null;
        }
        const pendingMultiAgent = state.pendingDraftMultiAgent === true;
        const stagedDraftMode = state.pendingDraftMode;
        state.pendingDraftMode = null;
        state.draftWorkspacePath = null;
        state.draftWorkspaceRoots = [];
        state.draftProjectId = null;
        // Read after model confirmation: edits during the await belong to this
        // draft and must follow it, not the pre-confirmation composer snapshot.
        composerDraft = state.composerDraft || "";
        switchActiveTo(meta.id, { fresh: true });
        draftOutcome.createdSessionId = meta.id;
        state.composerDraft = composerDraft;
        sessionStates[meta.id].composerDraft = composerDraft;
        if (pendingModelRef) state.currentSessionModelRef = pendingModelRef;
        if (state.activeSessionId !== meta.id || draftOutcome.navToken !== sessionSwitchRequestToken) return null;
        if (pendingMultiAgent) {
          try {
            await invoke("set_multi_agent_mode", { sessionId: meta.id, enabled: true });
          } catch (toggleError) {
            // 开关落盘失败不得让首条消息静默退化成普通对话（复核 P1）：
            // 中止物化——删掉刚建的空会话、回到草稿并保留开关意图，等用户
            // 处理环境或权限问题后重试。调用方以 activeSessionId 为空判定
            // 中止，不发送本条消息。
            try {
              await invoke("delete_session", { id: meta.id });
            } catch (cleanupError) {
              // 空会话残留可手动删除，不掩盖主错误。
            }
            draftOutcome.createdSessionId = null;
            // A real navigation during the toggle/cleanup awaits is not a rollback.
            if (draftOutcome.navToken !== sessionSwitchRequestToken || state.activeSessionId !== meta.id) return null;
            const rollbackComposerDraft = state.composerDraft || "";
            enterDraft();
            state.composerDraft = rollbackComposerDraft;
            state.pendingDraftModelRef = pendingModelRef;
            // This rollback is still the same logical draft, not user navigation.
            draftOutcome.rollbackEpoch = Number(state.draftEpoch || 0);
            // Restore the registered intent captured before the failure: the
            // retry must keep the user's explicit toggle.
            state.pendingDraftMultiAgent = true;
            state.draftWorkspacePath = boundWorkspace;
            state.draftWorkspaceRoots = boundRoots;
            state.draftProjectId = boundProjectId;
            state.pendingDraftMode = stagedDraftMode || null;
            state.modeState = {
              mode: stagedDraftMode || currentDraftModeState().mode,
              multiAgent: true,
            };
            addSystemItem(bt("switchModeFailed") + toggleError);
            await refreshHistoryList();
            notify();
            return null;
          }
        }
        await refreshHistoryList();
        await syncModeState();
        if (boundWorkspace) {
          // Bound-workspace sessions share the code mode's safety posture: the
          // backend already resolves mode for bound sessions via the code lane
          // global default, so do not apply the work lane default through
          // set_plan_mode_next here; apply only a mode the user explicitly
          // staged in draft state (the one-shot YOLO confirmation gate was
          // already passed by ChatView at draft switch time).
          if (["plan", "yolo", "auto"].includes(stagedDraftMode)) {
            // Use the meta.id captured at materialization, not activeSessionId:
            // during the awaits above the user may have switched away, and
            // running the mode command against the current active session would
            // target the wrong one.
            const stagedAttempt = pinvouSharedtauriSessions().beginModeSwitchAttempt();
            let stagedPreMode = null;
            runSyncOnSession(meta.id, function () { stagedPreMode = state.modeState && state.modeState.mode; });
            try {
              const stagedOutcome = stagedDraftMode === "plan"
                ? await invoke("set_plan_mode_next", { sessionId: meta.id })
                : stagedDraftMode === "yolo"
                ? await invoke("exit_plan_to_yolo", { sessionId: meta.id })
                : await invoke("set_session_mode", { sessionId: meta.id, mode: "auto" });
              // Settlement acceptance BEFORE any projection or notice: a
              // stale success — a newer switch already settled on this
              // freshly created session — must not write the staged mode
              // back over it.
              if (pinvouSharedtauriSessions().settleModeSwitchSuccess(meta.id, stagedAttempt)) {
                // Unwrap the switch outcome (review round-r8 follow-up P2):
                // the envelope must not feed applyAuthoritativeModeState
                // directly, and a persist failure surfaces the unsaved note.
                const stagedModeState = stagedOutcome && stagedOutcome.state ? stagedOutcome.state : stagedOutcome;
                applyAuthoritativeModeState(meta.id, stagedModeState);
                if (stagedOutcome && stagedOutcome.persist_error) {
                  runSyncOnSession(meta.id, function () {
                    addSystemItem(bt("modePersistFailed") + stagedOutcome.persist_error);
                  });
                }
              }
            } catch (stagedModeError) {
              // Convergence (review P2, receipt-equals-effective): the same
              // failed-hot-sync shape as every other switch surface — re-read
              // the authoritative state so the receipt tracks the effective
              // mode and mark the session for the edit-resend guard.
              await pinvouSharedtauriSessions().handleModeSwitchFailure(meta.id, stagedModeError, bt("switchModeFailed"), stagedAttempt, stagedPreMode, stagedDraftMode);
            }
          }
        } else {
        // Two-lane semantics (#428 merged design into work): the backend
        // resolves unbound plain sessions to Auto when no lane default
        // applies; an explicitly chosen lane global default (plan / yolo /
        // auto) is applied right now so it becomes that session's own
        // per-session record (the global default is unaffected). Before the
        // tri-mode reconciliation only "plan" was applied here, silently
        // dropping an explicit yolo/auto work default.
        const laneDefault = materializeDefaults
          && materializeDefaults[state.modeLane === "code" ? "code" : "work"];
        // Use the meta.id captured at materialization, not activeSessionId: the user
        // may have switched away during the awaits above, and a mode command against the current active session would target the wrong object.
        if (["plan", "yolo", "auto"].includes(laneDefault)) {
          const laneAttempt = pinvouSharedtauriSessions().beginModeSwitchAttempt();
          let lanePreMode = null;
          runSyncOnSession(meta.id, function () { lanePreMode = state.modeState && state.modeState.mode; });
          try {
            const laneOutcome = laneDefault === "plan"
              ? await invoke("set_plan_mode_next", { sessionId: meta.id })
              : await invoke("set_session_mode", { sessionId: meta.id, mode: laneDefault });
            // Settlement acceptance BEFORE any projection or notice (review
            // P2): a stale success — a newer switch already settled on this
            // freshly created session — must not write the default back
            // over it.
            if (pinvouSharedtauriSessions().settleModeSwitchSuccess(meta.id, laneAttempt)) {
              const laneModeState = laneOutcome && laneOutcome.state ? laneOutcome.state : laneOutcome;
              applyAuthoritativeModeState(meta.id, laneModeState);
              if (laneOutcome && laneOutcome.persist_error) {
                runSyncOnSession(meta.id, function () {
                  addSystemItem(bt("modePersistFailed") + laneOutcome.persist_error);
                });
              }
            }
          } catch (laneModeError) {
            // Convergence (review P2, receipt-equals-effective): the same
            // failed-hot-sync shape as every other switch surface — re-read
            // the authoritative state so the receipt tracks the effective
            // mode and mark the session for the edit-resend guard.
            await pinvouSharedtauriSessions().handleModeSwitchFailure(meta.id, laneModeError, bt("switchModeFailed"), laneAttempt, lanePreMode, laneDefault);
          }
        }
        }
        await syncActivePersona();
        await syncMountedCollection();
        notify();
        // 尾部这些 await 期间用户仍可能切走（activeSessionId 已是别的会话）或
        // 再进草稿（activeSessionId 仍为 null 但 token 已前移）：与 create_session
        // 窗口同一契约——导航即物化中止，返回 null 让调用方放弃（消息回填输入框），
        // 不得返回切走后的 active 让操作漂进新会话（二审 F1、三审 P1）。
        // 返回非 null 时 active 必等于 meta.id 且无任何新导航，调用方重读
        // state.activeSessionId 即为目标会话。
        return draftOutcome.navToken === sessionSwitchRequestToken
          && state.activeSessionId === meta.id ? meta.id : null;
      } catch (e) {
        addSystemItem(bt("newChatFailed") + e);
        // Recents-list cleanup is centralized in maybePruneFailedWorkspaceRecent
        // (prune only when the path itself was rejected, keyed by the captured
        // bound directory). The draft selection itself is kept per the existing
        // contract so the user can fix the directory and retry.
        maybePruneFailedWorkspaceRecent(boundWorkspace, e);
        return null;
      }
    })();
    ensureSessionInFlight = p;
    p.then(
      function () { if (ensureSessionInFlight === p) ensureSessionInFlight = null; },
      function () { if (ensureSessionInFlight === p) ensureSessionInFlight = null; }
    );
    const result = await p;
    applyDraftOutcome(draftOutcome);
    return result;
  }

function reportSessionSwitchFailure(error, errorScope) { return pinvouSharedtauriSessions().reportSessionSwitchFailure(error, errorScope); }

  function hydratedMessageKey(message, hideInternalEnvelope) { return pinvouSharedtauriSessions().hydratedMessageKey(message, hideInternalEnvelope); }

function mergeHydratedMessages(durableMessages, liveMessages, hideInternalEnvelope) { return pinvouSharedtauriSessions().mergeHydratedMessages(durableMessages, liveMessages, hideInternalEnvelope); }

// ESM 投影模块同名助手(deepseek-conversation.js 的 timelineReadConsistent)
// 在经典脚本桥内的等价实现:经典桥无法 import ESM,两份经典桥(tauri
// sessions / web bridge)与 ESM 版语义必须保持一致——任一侧 revision 缺席
// (旧缓存、读取失败)按一致处理,两侧都在才比较。
function timelineReadConsistent(snapshotRevision, readRevision) {
  const snapshot = String(snapshotRevision || "");
  const read = String(readRevision || "");
  if (!snapshot || !read) return true;
  return snapshot === read;
}


  function mergeHydratedArtifacts(durableArtifacts, liveArtifacts) { return pinvouSharedtauriSessions().mergeHydratedArtifacts(durableArtifacts, liveArtifacts); }

function hydratedChatItemKey(item) { return pinvouSharedtauriSessions().hydratedChatItemKey(item); }

  function mergeHydratedChatItems(liveChatItems, liveCurrentStreamId) {let pinvouSharedtauriSessionsN47342Cache = null;
function pinvouSharedtauriSessionsN47342() {
  if (!pinvouSharedtauriSessionsN47342Cache) pinvouSharedtauriSessionsN47342Cache = window.PinvouBridgeShared.create("tauriSessions:47342", { state });
  return pinvouSharedtauriSessionsN47342Cache;
}


    let remappedCurrentStreamId = 0;
    const availableByKey = Object.create(null);
function interruptedDisplayRange(item) { return pinvouSharedtauriSessionsN47342().interruptedDisplayRange(item); }
    state.chatItems.forEach(function (item, index) {
      const key = hydratedChatItemKey(item);
      if (!key) return;
      if (!availableByKey[key]) availableByKey[key] = [];
      availableByKey[key].push(index);
    });
    (liveChatItems || []).forEach(function (item) {
      const key = hydratedChatItemKey(item);
      const range = interruptedDisplayRange(item);
      // start=-1 哨兵（interruptedDisplayRange 的轮次身份核验失败）：该保留
      // 条目的归属轮确已不在权威重放中（典型：中断时锚在排队未准入的乐观
      // 气泡上，其 messageIndex 永不落盘）。数字锚失配但身份核验通过的位置
      // 变化（引擎前插运行时记录导致的下标漂移）已在 helper 内按新位置放行。
      // 落盘 transcript 是权威，直接丢弃——绝不追加到会话末尾，否则旧轮文本
      // 会出现在后续轮最终答复之后。
      if (range && range.start < 0) return;
      let existingIndex = -1;
      if (range) {
        for (let rangeIndex = range.start; rangeIndex < range.end; rangeIndex++) {
          const rangeItem = state.chatItems[rangeIndex];
          if (rangeItem && rangeItem.interruptedDisplayOnly !== true &&
              hydratedChatItemKey(rangeItem) === key) {
            existingIndex = rangeIndex;
            break;
          }
        }
      } else {
        const matches = key && availableByKey[key];
        existingIndex = matches && matches.length ? matches.shift() : -1;
      }
      if (existingIndex >= 0) {
        const existingId = state.chatItems[existingIndex].id;
        state.chatItems[existingIndex] = Object.assign({}, state.chatItems[existingIndex], item, {
          id: existingId,
        });
        if (item && item.id === liveCurrentStreamId) remappedCurrentStreamId = existingId;
        return;
      }
      const clone = Object.assign({}, item, { id: ++context.itemIdSeq });
      if (item && item.id === liveCurrentStreamId) remappedCurrentStreamId = clone.id;
      if (range && range.end < state.chatItems.length) {
        state.chatItems.splice(range.end, 0, clone);
        Object.keys(availableByKey).forEach(function (availableKey) {
          availableByKey[availableKey] = availableByKey[availableKey].map(function (index) {
            return index >= range.end ? index + 1 : index;
          });
        });
      } else state.chatItems.push(clone);
    });
    return remappedCurrentStreamId;
  }

  // ── tri-mode approval-card replay (session-switch recovery) ─────────────────────
  // Approval cards work like user_input cards: never in messages.json, no revival after
  // disk hydration. The backend registers them when a card pops (pending_approvals); after every
  // session switch this re-inserts the session's missing approval cards from the registry — covering
  // both the first entry after a cold start and idempotent hot-buffer replay (deduped by approvalId, the same dedup key as chat-events.js live events).
  // Read failures skip silently: recovery is best-effort and must not block the session switch.
  function hasApprovalChatItem(approvalId) {
    return !!approvalId && state.chatItems.some(function (item) {
      return item && item.type === "approval" && item.approvalId === approvalId;
    });
  }
  // Replay tombstones (review P2; same key and bound as chat-events.js): a
  // get_pending_approvals snapshot may have raced a resolution from
  // another surface - the live chat:approval_resolved that found no card
  // left a tombstone blocking the stale snapshot from re-inserting the
  // decided approval as an active card. Key includes the sid. Beyond-cap
  // eviction skips entries pinned by an outstanding snapshot (see the
  // window counter in replayPendingApprovals below; "the registry no
  // longer re-presents the id" only holds for tombstones outside any
  // in-flight window).
  function approvalIsTombstoned(sid, approvalId) {
    const map = state.approvalReplayTombstones;
    return !!approvalId && !!map && map.has(String(sid) + "\u0000" + String(approvalId));
  }
  // Replay terminal-generation fence (review P3): if a turn terminal state lands between
  // snapshot issue and return (chat:done has cleared the backend registry and settled in-place
  // cards to cancelled — see chat-events.js's approvalReplayTerminalSeq bump), the whole snapshot
  // batch is invalidated — a post-terminal return would re-insert engine-side dead approvals as active
  // cards. Tombstones only block single decided ids, not a whole batch returning after the terminal; the next session switch replays from a fresh registry.
  function approvalTerminalSeq(sid) {
    const map = state.approvalReplayTerminalSeq;
    return (map && map.get(String(sid))) || 0;
  }
  // In-flight replay window counter (reviewer P3): a resolved-tombstone
  // created between snapshot issue and return may be the only evidence the
  // return needs, so the 512-eviction must not drop it. Inside the window
  // chat-events.tombstoneApproval records the key into
  // approvalReplayPinnedTombstones and skips it at eviction; this side
  // releases the pins (by sid prefix) once the window closes (the last
  // outstanding snapshot returned AND its returned pending consumed or
  // invalidated), so the pin set never accumulates across windows. The
  // window must stay open through consumption: closing it at the read's
  // return - before the approvalIsTombstoned filter below runs - let an
  // in-window capacity reclaim evict the very tombstone the returned
  // snapshot was about to consult (reviewer P2, reviews 5749588942 /
  // 5749912714), resurrecting a decided approval as an active card.
  function releaseApprovalReplayPins(sid) {
    const pinned = state.approvalReplayPinnedTombstones;
    if (!pinned) return;
    const prefix = String(sid) + "\u0000";
    for (const key of pinned) {
      if (key.startsWith(prefix)) pinned.delete(key);
    }
  }
  // Window-close reclaim (reviewer P3, review 5748578652): a window that
  // pinned more records than the 512 cap leaves the map oversized, and the
  // single-evict insert path in chat-events.tombstoneApproval can never
  // shrink it back. Once this window's pins are released, the formerly
  // pinned entries are evictable again - trim the oldest unpinned entries
  // until the map is back within the cap (pins held by other sids' live
  // windows stay protected). Ordering invariant (reviewer P2): this only
  // fires after the last outstanding snapshot's returned pending has been
  // consumed or invalidated - reclaiming while the return was still
  // outstanding let the trim delete the unpinned pre-window tombstone the
  // pending was about to be filtered against.
  function reclaimApprovalReplayTombstones() {
    const map = state.approvalReplayTombstones;
    if (!map) return;
    const pinned = state.approvalReplayPinnedTombstones;
    for (const key of map.keys()) {
      if (map.size <= 512) break;
      if (pinned && pinned.has(key)) continue;
      map.delete(key);
    }
  }
  async function replayPendingApprovals(sid) {
    if (!sid) return;
    const terminalFence = approvalTerminalSeq(sid);
    if (!state.approvalReplayInFlight) state.approvalReplayInFlight = new Map();
    const flightKey = String(sid);
    state.approvalReplayInFlight.set(flightKey, (state.approvalReplayInFlight.get(flightKey) || 0) + 1);
    let pending = null;
    try {
      pending = await invoke("get_pending_approvals", { sessionId: sid }) || [];
    } catch {
      pending = null; // best-effort recovery: a read failure must not block the session switch
    }
    // Window-close ordering (review P2): the returned pending must be consumed (or invalidated)
    // first; only the last outstanding return may close the window (release pins + reclaim). The
    // close sits in the consumption block's finally: read failure (pending null), terminal-fence
    // invalidation, or a consume/notify throw all still pass through here — error-path cleanup is never lost.
    try {
      if (!pending || !pending.length) return;
      if (approvalTerminalSeq(sid) !== terminalFence) return;
      let changed = false;
      runSyncOnSession(sid, function () {
        pending.forEach(function (entry) {
          const approvalId = String(entry && entry.approvalId || "");
          if (!approvalId || hasApprovalChatItem(approvalId)) return;
          if (approvalIsTombstoned(sid, approvalId)) return;
          addChatItem({
            type: "approval",
            approvalId,
            toolName: String(entry.toolName || ""),
            description: String(entry.description || ""),
            intentSummary: entry.intentSummary == null ? "" : String(entry.intentSummary),
            input: entry.input === undefined ? null : entry.input,
            forcePrompt: !!entry.forcePrompt,
            resolved: false,
            cardState: "active",
            submitting: false,
            statusLabel: "",
            time: timeStr(),
          });
          changed = true;
        });
      });
      if (changed) notify();
    } finally {
      const remaining = (state.approvalReplayInFlight.get(flightKey) || 1) - 1;
      if (remaining <= 0) {
        state.approvalReplayInFlight.delete(flightKey);
        releaseApprovalReplayPins(sid);
        reclaimApprovalReplayTombstones();
        // Deferred purge flush (review 5764675531): a buffer reclaim that
        // arrived while this window was open deferred its terminal-seq entry
        // deletion (dropping it mid-window would reset the fence under an
        // in-flight snapshot and let a stale pre-terminal snapshot pass the
        // default 0 == 0 check on return). The window is closed now — the
        // in-flight counter is already zeroed above, so the entry can safely
        // die with the buffer here and a reopen re-arms at 0.
        if (state.approvalReplayTerminalSeqPurgePending
          && state.approvalReplayTerminalSeqPurgePending.has(flightKey)) {
          state.approvalReplayTerminalSeqPurgePending.delete(flightKey);
          if (state.approvalReplayTerminalSeq) {
            state.approvalReplayTerminalSeq.delete(flightKey);
          }
        }
      } else {
        state.approvalReplayInFlight.set(flightKey, remaining);
      }
    }
  }

  // eslint-disable-next-line sonarjs/cognitive-complexity -- legacy bridge; refactor tracked separately
  async function switchToSessionInternal(id, preserveScheduledRunContext, errorScope, options) {
    try {
    const requestToken = ++sessionSwitchRequestToken;
    const forceDurableLoad = !!(options && options.forceDurableLoad);
    const hydrateLiveSession = !!(options && options.hydrateLiveSession);
    if (!id) {
      reportSessionSwitchFailure(new Error(bt("runHasNoSession")), errorScope);
      return false;
    }
    if (hydrateLiveSession && !sessionStates[id]) {
      sessionStates[id] = freshBuffer();
      restoreEvictedSessionDraft(id, sessionStates[id]);
    }
    if (id === state.activeSessionId && !forceDurableLoad && !hydrateLiveSession) {
      if (!preserveScheduledRunContext) state.scheduledRunContext = null;
      state.scheduledTaskPendingGuide = null;
      notify();
      return requestToken === sessionSwitchRequestToken && state.activeSessionId === id;
    }
    // 多 session 并发:切换【不再 cancel】旧 session —— 它在自己的 engine 上继续跑,
    // 工作集存进 sessionStates 后台累积。切回来能看到完整(含切走期间产生的)内容。
    // 已有 buffer(切过/在跑)→ 直接换工作集;没有 → load_session 建 buffer + 重渲染。
    // Event listeners rebuild an unsaved empty buffer via getBuffer for
    // any session an event names (e.g. a late chat:usage/artifact:disk
    // after eviction); taking the fast path with such a buffer shows an
    // empty conversation, so it must fall through to the disk reload
    // below to self-heal (same loadedFromDisk gate as the web bridge).
    // Buffers that are busy/remote/have messages still take the fast
    // path, showing the live partial view completed by the chat:done
    // reconcile. chatItems must not be the usability check: an empty
    // buffer rebuilt by a non-turn event (e.g. chat:compaction) carries
    // only one system chatItem (no busy flag, no messages), and admitting
    // it by chatItems would permanently show a history-less view with no
    // self-heal.
    const existingBuffer = sessionStates[id];
    const cachedBufferUsable = existingBuffer && (existingBuffer.loadedFromDisk ||
      existingBuffer.busy || existingBuffer.remoteTurnActive ||
      (existingBuffer.messages && existingBuffer.messages.length));
    if (cachedBufferUsable && !forceDurableLoad && !hydrateLiveSession) {
      if (!preserveScheduledRunContext) state.scheduledRunContext = null;
      state.scheduledTaskPendingGuide = null; // 仅在目标会话已确认可用后提交导航状态
      switchActiveTo(id, null);
      await syncModeState();
      await syncActivePersona();
      await syncMountedCollection();
      await loadMemoryOverview({ rehydratePending: true });
      await replayPendingApprovals(id);
      if (requestToken !== sessionSwitchRequestToken || state.activeSessionId !== id) return false;
      notify();
      if (requestToken !== sessionSwitchRequestToken || state.activeSessionId !== id) return false;
      reconcileArtifacts(id); // 对账磁盘产物(fire-and-forget)
      return true;
    }
    let saved;
    try {
      saved = await invoke("load_session", { id: id });
    } catch (e) {
      if (requestToken === sessionSwitchRequestToken) reportSessionSwitchFailure(e, errorScope);
      return false;
    }
    if (requestToken !== sessionSwitchRequestToken) return false;
    if (!saved || !saved.metadata || !saved.metadata.id) {
      reportSessionSwitchFailure(new Error(bt("sessionDataInvalid")), errorScope);
      return false;
    }

    const pinvouSceneEvents = await syncPinvouSceneEventsForSession(id);
    const steeredMessages = await syncSteeredMessagesForSession(id);
    const personaEvents = await loadPersonaEventsForSession(id);
    const pinvouReviews = await loadPinvouReviewsForSession(id);
    let turnTimeline = [];
    try { turnTimeline = await invoke("get_session_timeline", { sessionId: id }) || []; } catch { /* optional data; default to empty */ }
    if (requestToken !== sessionSwitchRequestToken) return false;
    raisePinvouSummonHighwater(pinvouReviews); // 验收后才抬底:被拒导航不得抬账目底(JensenChen28 审 P2)

    // load_session 与必要的直接会话数据均成功后，才一次性提交 active/context。
    if (state.activeSessionId) saveWorkingSetTo(getBuffer(state.activeSessionId));
    if (!preserveScheduledRunContext) state.scheduledRunContext = null;
    state.scheduledTaskPendingGuide = null;
    state.activeSessionId = saved.metadata.id;
    const cachedBuffer = sessionStates[id];
    const childRecoveryNotices = (cachedBuffer?.chatItems || []).filter(function (item) {
      return globalThis.PinvouModelRecovery?.isActiveChildRecoveryNotice?.(item);
    });
    if (hydrateLiveSession) {
      const liveBuffer = cachedBuffer || freshBuffer();
      loadWorkingSetFrom(liveBuffer);
      const liveMessages = Array.isArray(state.messages) ? state.messages.slice() : [];
      const liveChatItems = Array.isArray(state.chatItems) ? state.chatItems.slice() : [];
      const liveArtifacts = Array.isArray(state.artifacts) ? state.artifacts.slice() : [];
      const liveCurrentStreamId = context.currentStreamId;
      const hasLivePresentation = !!state.busy || !!context.currentStreamText || !!context.pendingAssistantText ||
        (Array.isArray(context.pendingAssistantBlocks) && context.pendingAssistantBlocks.length > 0);
      state.messages = mergeHydratedMessages(
        saved.messages,
        liveMessages,
        isScheduledRunSession(id)
      );
      state.personaEvents = personaEvents.length ? personaEvents : (liveBuffer.personaEvents || []);
      state.pinvouReviews = pinvouReviews.length ? pinvouReviews : (liveBuffer.pinvouReviews || []);
      state.pinvouSceneEvents = pinvouSceneEvents.length ? pinvouSceneEvents : (liveBuffer.pinvouSceneEvents || []);
      state.steeredMessages = steeredMessages.length ? steeredMessages : (liveBuffer.steeredMessages || []);
      state.artifacts = filterSessionArtifacts(
        mergeHydratedArtifacts(saved.artifacts, liveArtifacts),
        state.activeSessionId
      );
      // Live hydration: the buffer's toolMeta may hold in-flight tool
      // entries (tool_use not yet in messages); keep them for the later
      // chat:tool_end.
      rerenderFromMessages({ keepLiveToolMeta: true });
      state.turnTimeline = turnTimeline.length ? turnTimeline : (liveBuffer.turnTimeline || []);
      if (hasLivePresentation) {
        context.currentStreamId = mergeHydratedChatItems(liveChatItems, liveCurrentStreamId);
      } else {
        resetPendingAssistant();
        if (childRecoveryNotices.length) mergeHydratedChatItems(childRecoveryNotices, 0);
      }
      saveWorkingSetTo(liveBuffer);
    } else {
      sessionStates[id] = freshBuffer();
      // The slow-path disk rehydration bypasses getBuffer; the draft stashed at eviction time must be restored here.
      restoreEvictedSessionDraft(id, sessionStates[id]);
      // 确认位必须先落缓冲、再经 loadWorkingSetFrom 镜像到 workingSetFromDisk：
      // preserveInterruptedAssistantPresentation 按该镜像决定中断序号是否落账，
      // 先镜像后确认会让活动工作集一直持有未确认标记——首载历史后立即中断，
      // 已确认的序号永远记录不上（#2866 评审三轮冷加载时序）。
      sessionStates[id].loadedFromDisk = true;
      loadWorkingSetFrom(sessionStates[id]);
      state.messages = Array.isArray(saved.messages) ? saved.messages : [];
      state.personaEvents = personaEvents;
      state.pinvouReviews = pinvouReviews;
      state.pinvouSceneEvents = pinvouSceneEvents;
      state.steeredMessages = steeredMessages;
      state.turnTimeline = turnTimeline;
      resetPendingAssistant();
      state.chatItems = [];
      state.artifacts = mergeHydratedArtifacts(saved.artifacts, []);
      state.artifacts = filterSessionArtifacts(state.artifacts, state.activeSessionId);
      rerenderFromMessages();
      if (childRecoveryNotices.length) mergeHydratedChatItems(childRecoveryNotices, 0);
    }
    await syncModeState();
    await syncActivePersona();
    await syncMountedCollection();
    await loadMemoryOverview({ rehydratePending: true });
    await replayPendingApprovals(id);
    if (requestToken !== sessionSwitchRequestToken || state.activeSessionId !== saved.metadata.id) return false;
    notify();
    if (requestToken !== sessionSwitchRequestToken || state.activeSessionId !== saved.metadata.id) return false;
    reconcileArtifacts(id); // 对账磁盘产物(修重启/跟踪遗漏导致的面板缺文件)
    return true;
    } catch (e) { console.error('[DBG switchToSessionInternal]', e && e.message, '| id=', id, '| typeof sessionStates=', typeof sessionStates, '| sessionStates[id]=', sessionStates ? String(sessionStates[id]) : 'N/A'); console.error(e && e.stack || e); return false; }
  }

async function switchToSession(id) { return pinvouSharedtauriSessions().switchToSession(id); }


  async function openScheduledRunChatOnce(run, task) {
    const sessionId = run && typeof run.sessionId === "string" ? run.sessionId.trim() : "";
    if (!sessionId) {
      reportSessionSwitchFailure(new Error(bt("runHasNoSession")), "scheduled");
      return false;
    }
    rememberScheduledRunOwner(run);
    const runStatus = String(run && run.status || "").toLowerCase();
    let openActivation = null;
    if (runStatus === "queued" || runStatus === "running") {
      openActivation = beginScheduledOpenActivation(sessionId);
    } else {
      scheduledRunBuffer(sessionId);
    }
    setScheduledTaskError(null);
    notify();
    const returnSessionId = state.scheduledRunContext
      ? state.scheduledRunContext.returnSessionId
      : state.activeSessionId;
    const liveBuffer = sessionStates[sessionId];
    const hasLiveTurn = !!(liveBuffer && (
      liveBuffer.busy ||
      liveBuffer.scheduledInitialTurnPhase === "active" ||
      (liveBuffer.queued && liveBuffer.queued.length) ||
      (liveBuffer.thinking && liveBuffer.thinking.active)
    ));
    const isTerminalRun = runStatus === "completed" || runStatus === "failed" || runStatus === "canceled";
    const forceDurableLoad = isTerminalRun && !hasLiveTurn;
    const switched = await switchToSessionInternal(sessionId, true, "scheduled", {
      forceDurableLoad,
      hydrateLiveSession: !isTerminalRun,
    });
    if (!switched) {
      rollbackScheduledOpenActivation(openActivation);
      notify();
      return false;
    }
    if (forceDurableLoad) markScheduledInitialTurnTerminal(sessionId);
    else scheduledRunBuffer(sessionId);
    const automationId = (run && run.automationId) || (task && task.id) || null;
    const runId = (run && (run.runId || run.id)) || null;
    state.scheduledRunContext = {
      sessionId: sessionId,
      returnSessionId: returnSessionId,
      automationId: automationId,
      runId: runId,
      taskName: (task && task.name) || (run && (run.taskName || run.name)) || "",
      model: (task && task.model) || (run && run.taskModel) || null,
      mode: "yolo",
    };
    // 先发布完整会话视图；只有已完成的运行才持久化为已查看。
    notify();
    if (automationId && runId && runStatus === "completed") {
      try {
        const receipt = await invoke("mark_scheduled_run_viewed", {
          automationId: automationId,
          runId: runId,
        });
        invalidateScheduledTaskReads(automationId);
        applyScheduledRunViewed(automationId, runId, receipt);
      } catch (e) {
        setScheduledTaskError(e, "action");
      }
    }
    notify();
    return true;
  }

function openScheduledRunChat(run, task) { return pinvouSharedtauriSessions().openScheduledRunChat(run, task); }

async function exitScheduledRunChat() { return pinvouSharedtauriSessions().exitScheduledRunChat(); }

function recentScheduledRunForSession(id) { return pinvouSharedtauriSessions().recentScheduledRunForSession(id); }

  // 离开正在查看的会话:清 active + 换空工作集,并清掉指向它的定时运行上下文。
  // 必须连 scheduledRunContext 一起清 —— main.jsx 只按该字段真值决定渲染
  // ChatView 还是 ScheduledTasksView,而 ChatView 内部还要求 sessionId===activeSessionId
  // 才渲染返回按钮;只清 active 会卡在「定时路由下的空白页且没有返回按钮」。
  // 清掉之后 currentView 仍是 'scheduled',界面自然落回定时任务列表。
  // 不负责 buffer:删除要丢弃 buffer,收纳要保留 buffer,由调用方各自处理。
  function leaveSessionView(id) { return pinvouSharedtauriSessions().leaveSessionView(id); }

  // session:deleted fan-out: applyDeletedSession is the ONE path that
  // observes every deleted id — list_sessions excludes code-mode sessions
  // (they are listed by list_codex_acp_sessions), so a slice-diff consumer
  // never learns a code task was deleted. Feature modules cannot reach into
  // this module's scope, so the feature-layer consumer (the aux-chat purge
  // wiring) registers a listener here instead of the sessions domain pushing.
  const sessionDeletedListeners = new Set();
  function onSessionDeleted(listener) { return pinvouSharedtauriSessions().onSessionDeleted(listener); }
  function applyDeletedSession(id) { return pinvouSharedtauriSessions().applyDeletedSession(id); }

  // Stamps the workspace_rebound mark the rebind command emits for the
  // sessions whose persisted artifact paths its lanes rebased (rebound,
  // failed AND post-busy ids — review #463 round-10 Major 2 + round-B
  // Major 1). The mark carries the rebind geometry as an ordered SEGMENT
  // CHAIN consumed by bridge/artifact-tracker.js (rebaseArtifactPathsForRebind
  // / sessionRecentlyRebound): the reconcile's stale-absolute heal arm and
  // the wholesale artifact saves are gated on it, so a chat turn's buffer
  // save cannot durably revert the backend rebase. Chained rebinds APPEND a
  // segment (A→B then B→C); an identical retry of the last segment only
  // refreshes the view-heal window. Marks are memory-only and never pruned —
  // the save transform is prefix-exact and must outlive the reconcile window
  // for the whole process lifetime (a restart starts from the already-rebased
  // JSON with no marks).
  function applyWorkspaceReboundMark(payload) { return pinvouSharedtauriSessions().applyWorkspaceReboundMark(payload); }

  if (typeof listen === "function") {
    listen("session:deleted", function (event) {
      const payload = event && event.payload || {};
      applyDeletedSession(payload.id);
    }).catch(function (error) {
      console.error("[sessions] session:deleted listener failed", error);
    });
    // Burst coalescing (review #463 round-20 R3): the rebind command emits one
    // session:list_changed per affected id, and each undebounced refresh costs
    // an IPC round trip + an O(n) backend list_sessions + a React commit — a
    // large rebind burst translated into hundreds of full history refreshes
    // exactly while the report dialog opens. Leading + trailing: the first
    // event refreshes immediately (single-event semantics unchanged), events
    // inside the window set a pending flag collapsed into ONE trailing
    // refresh. Harnesses without timers fall back to the immediate refresh.
    function scheduleHistoryRefresh() { return pinvouSharedtauriSessions().scheduleHistoryRefresh(); }
    listen("session:list_changed", function (event) {
      const payload = event && event.payload || {};
      // The rebind command stamps the sessions whose persisted artifact paths
      // its lanes rebased (rebound, failed AND post-busy ids — review #463
      // round-10 Major 2 + round-B Major 1). The mark carries the rebind
      // geometry as an ordered segment chain consumed by
      // bridge/artifact-tracker.js (rebaseArtifactPathsForRebind /
      // sessionRecentlyRebound); the stamp/append/refresh semantics live in
      // the shared applyWorkspaceReboundMark (round-13 — previously
      // byte-duplicated with the web lane).
      applyWorkspaceReboundMark(payload);
      scheduleHistoryRefresh();
    }).catch(function (error) {
      console.error("[sessions] session:list_changed listener failed", error);
    });
    listen("session:model_changed", function (event) {
      const payload = event && event.payload || {};
      if (payload.id !== state.activeSessionId) return;
      Promise.resolve(loadSessionModel(payload.id)).catch(function (error) {
        console.error("[sessions] session:model_changed refresh failed", error);
      });
    }).catch(function (error) {
      console.error("[sessions] session:model_changed listener failed", error);
    });
    listen("session:persona_changed", function (event) {
      const payload = event && event.payload || {};
      if (payload.id !== state.activeSessionId) return;
      Promise.resolve(syncActivePersona()).then(notify).catch(function (error) {
        console.error("[sessions] session:persona_changed refresh failed", error);
      });
    }).catch(function (error) {
      console.error("[sessions] session:persona_changed listener failed", error);
    });
  }

  async function deleteSession(id) {
    try {
      // 后端按 SessionKind 分发:定时运行会话在 delete_session 里联动删除
      // 该次 Session、Run 与底座 Task,任务定义与共享工作间保留。
      await invoke("delete_session", { id: id });
      // 复用远端事件与本地操作的统一清理路径，并保留批量操作所需的结果语义。
      return applyDeletedSession(id);
    } catch (e) {
      addSystemItem(bt("deleteFailed") + e);
      return false;
    }
  }

  async function renameSession(id, title) {
    invalidateScheduledRecentRunsForSession(id);
    try {
      await invoke("rename_session", { id: id, title: title });
      const s = state.sessions.find(function (s) { return s.id === id; });
      if (s) s.title = title;
      state.scheduledTaskRecentRuns = (state.scheduledTaskRecentRuns || []).map(function (run) {
        return run && run.sessionId === id ? Object.assign({}, run, { sessionTitle: title }) : run;
      });
      delete personaPlaceholderTitles[id]; // 用户主动命名后不再算卡牌占位,不被对话覆盖
      notify();
    } catch (e) {
      console.warn("rename failed", e);
    }
  }


  async function toggleSessionPinned(id, pinned) {
    invalidateScheduledRecentRunsForSession(id);
    const s = state.sessions.find(function (s) { return s.id === id; });
    const scheduledRun = recentScheduledRunForSession(id);
    const prev = s ? !!s.pinned : false;
    const prevPinnedAt = s ? s.pinned_at : null;
    const previousRunPinned = scheduledRun ? !!scheduledRun.pinned : false;
    const previousRunPinnedAt = scheduledRun ? scheduledRun.pinnedAt : null;
    if (s) {
      s.pinned = !!pinned;
      s.pinned_at = pinned ? new Date().toISOString() : null;
    }
    if (scheduledRun) {
      scheduledRun.pinned = !!pinned;
      scheduledRun.pinnedAt = pinned ? new Date().toISOString() : null;
    }
    notify();
    try {
      await invoke("set_session_pinned", { id: id, pinned: !!pinned });
      await refreshHistoryList();
    } catch (e) {
      if (s) {
        s.pinned = prev;
        s.pinned_at = prevPinnedAt;
      }
      if (scheduledRun) {
        scheduledRun.pinned = previousRunPinned;
        scheduledRun.pinnedAt = previousRunPinnedAt;
      }
      console.warn("set_session_pinned failed", e);
      await refreshHistoryList();
    }
  }


  // One-click full session log export: the backend opens the native save
  // dialog and packs the full-fidelity session record (system prompt, all
  // turns, tool calls and results) together with artifacts into a .tar.xz
  // archive. Resolves to { path, ... }; resolves to null when the user
  // cancels. The web build has no local session files, so the bridge does
  // not expose this entry point (the frontend hides the menu item based on
  // capabilities).
  async function exportSessionArchive(id, defaultName) {
    return invoke("export_session", { id, defaultName, includeArtifacts: true });
  }

  async function archiveSession(id) {
    invalidateScheduledRecentRunsForSession(id);
    const idx = state.sessions.findIndex(function (s) { return s.id === id; });
    if (idx < 0) {
      // 定时运行会话不在 state.sessions;收起 = 从侧边栏记录移除,进设置页归档列表。
      const scheduledRun = recentScheduledRunForSession(id);
      // Codex 等独立会话也不在 state.sessions；交给后端判定并刷新统一历史列表。
      if (!scheduledRun) {
        try {
          await invoke("set_session_archived", { id: id, archived: true });
          await refreshHistoryList();
          return true;
        } catch (e) {
          console.warn("set_session_archived failed", e);
          return false;
        }
      }
      const previousRuns = state.scheduledTaskRecentRuns || [];
      const wasViewingRun = state.activeSessionId === id;
      const previousContext = state.scheduledRunContext;
      // 归档等待期间的导航 token：失败回滚时「activeSessionId === null」不足以
      // 证明无新导航——用户再进草稿也保持 null（enterDraft 只推进 token），
      // 仅 token 未前移才允许把 active 拽回归档会话（三审 P1）。
      const navToken = sessionSwitchRequestToken;
      // 与普通会话收纳同语义:保留 buffer(还能从设置页还原后重开),但要离开当前视图。
      if (wasViewingRun) saveWorkingSetTo(getBuffer(id));
      state.scheduledTaskRecentRuns = previousRuns.filter(function (run) {
        return !run || run.sessionId !== id;
      });
      leaveSessionView(id);
      notify();
      try {
        await invoke("set_session_archived", { id: id, archived: true });
        await refreshHistoryList();
        return true;
      } catch (e) {
        state.scheduledTaskRecentRuns = previousRuns;
        // 回滚 active 仅当用户没有新导航（leaveSessionView 已置 null）：
        // await 期间切到别的会话/再进草稿都不得劫持 active（审计、三审 P1）。
        if (wasViewingRun && state.activeSessionId === null
            && navToken === sessionSwitchRequestToken) {
          // active 与 scheduledRunContext 必须成对回滚,否则会落到
          // 「active 有值但 context 空」的错位态(界面回任务列表却仍持有会话)。
          state.activeSessionId = id;
          state.scheduledRunContext = previousContext;
          loadWorkingSetFrom(getBuffer(id));
        }
        console.warn("set_session_archived failed", e);
        notify();
        return false;
      }
    }
    const s = state.sessions[idx];
    const archived = Object.assign({}, s, { archived: true, archived_at: new Date().toISOString(), pinned: false, pinned_at: null });
    const wasActive = state.activeSessionId === id;
    // 与 scheduled 分支同源：失败回滚须以导航 token 证明「无新导航」——
    // 归档等待期间再进草稿 activeSessionId 仍为 null（三审 P1）。
    const navToken = sessionSwitchRequestToken;
    if (wasActive) saveWorkingSetTo(getBuffer(id));
    state.sessions.splice(idx, 1);
    state.archivedSessions = [archived].concat((state.archivedSessions || []).filter(function (x) { return x.id !== id; }));
    leaveSessionView(id);
    notify();
    try {
      await invoke("set_session_archived", { id: id, archived: true });
      await refreshHistoryList();
      return true;
    } catch (e) {
      state.sessions.splice(idx, 0, s);
      state.archivedSessions = (state.archivedSessions || []).filter(function (x) { return x.id !== id; });
      // 回滚 active 仅当用户没有新导航（leaveSessionView 已置 null）：
      // await 期间切到别的会话/再进草稿都不得劫持 active（审计、三审 P1）。
      if (wasActive && state.activeSessionId === null
          && navToken === sessionSwitchRequestToken) {
        state.activeSessionId = id;
        loadWorkingSetFrom(getBuffer(id));
      }
      console.warn("set_session_archived failed", e);
      notify();
      return false;
    }
  }


  async function restoreArchivedSession(id) { return pinvouSharedtauriSessions().restoreArchivedSession(id); }

    return {
      freshBuffer: freshBuffer,
      getBuffer: getBuffer,
      isProtectedScheduledBuffer: isProtectedScheduledBuffer,
      pruneScheduledSessionBuffers: pruneScheduledSessionBuffers,
      touchSessionBuffer: touchSessionBuffer,
      purgeSessionBuffer: purgeSessionBuffer,
      registerScheduledRunOwner: registerScheduledRunOwner,
      scheduledRunOwnerVisibleRank: scheduledRunOwnerVisibleRank,
      scheduledRunOwnerPriority: scheduledRunOwnerPriority,
      isProtectedScheduledRunOwner: isProtectedScheduledRunOwner,
      pruneScheduledRunSessionOwner: pruneScheduledRunSessionOwner,
      pruneScheduledRunSessionOwners: pruneScheduledRunSessionOwners,
      isScheduledRunTerminal: isScheduledRunTerminal,
      rememberScheduledRunOwner: rememberScheduledRunOwner,
      scheduledRunBuffer: scheduledRunBuffer,
      markScheduledInitialTurnActive: markScheduledInitialTurnActive,
      markScheduledInitialTurnTerminal: markScheduledInitialTurnTerminal,
      beginScheduledOpenActivation: beginScheduledOpenActivation,
      rollbackScheduledOpenActivation: rollbackScheduledOpenActivation,
      saveWorkingSetTo: saveWorkingSetTo,
      loadWorkingSetFrom: loadWorkingSetFrom,
      hydrateWorkingSetFromSaved: hydrateWorkingSetFromSaved,
      ensureSessionBufferLoaded: ensureSessionBufferLoaded,
      switchActiveTo: switchActiveTo,
      refreshHistoryList: refreshHistoryList,
      enterDraft: enterDraft,
      createNewSession: createNewSession,
      materializeSession: materializeSession,
      // #484 draft-workspace trio: shorthand pins the wiring contract
      // (tests/workspace_picker_wiring.test.mjs round-18 M3).
      setDraftWorkspace,
      pickDraftWorkspace,
      rememberDraftWorkspaceRecent,
      getSessionWorkspaceBinding,
      ensureSession,
      reportSessionSwitchFailure,
      hydratedMessageKey,
      mergeHydratedMessages,
      mergeHydratedArtifacts,
      hydratedChatItemKey,
      mergeHydratedChatItems,
      switchToSessionInternal,
      switchToSession,
      // Shared with the interaction cluster (review item 4): the decide-
      // failure reconcile re-runs this same replay primitive (tombstone /
      // in-flight window / terminal fence included) — restoration and
      // reconciliation consume one implementation, not two.
      replayPendingApprovals,
      openScheduledRunChatOnce,
      openScheduledRunChat,
      exitScheduledRunChat,
      recentScheduledRunForSession,
      leaveSessionView,
      applyDeletedSession,
      onSessionDeleted,
      deleteSession,
      renameSession,
      toggleSessionPinned,
      archiveSession,
      restoreArchivedSession,
      exportSessionArchive,
      applyWorkspaceReboundMark
    };
  };
})(window);
