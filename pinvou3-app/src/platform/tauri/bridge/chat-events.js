(function () {
  // biome-ignore lint/suspicious/noRedundantUseStrict: verbatim classic-script artifact; strict mode is part of the payload
  "use strict";

  // biome-ignore lint/suspicious/noAssignInExpressions: registry bootstrap of the verbatim payload; splitting statements would diverge from the artifact
  const registry = window.__PINVOU_TAURI_BRIDGE_FEATURES__ = window.__PINVOU_TAURI_BRIDGE_FEATURES__ || {};
  registry["chat-events"] = function (context) {let pinvouSharedtauriChatEventsCache = null;
function pinvouSharedtauriChatEvents() {
  if (!pinvouSharedtauriChatEventsCache) pinvouSharedtauriChatEventsCache = window.PinvouBridgeShared.create("tauriChatEvents", { state, addChatItem, bt, flushPendingTextBlock, autoCreateScheduledTaskDraft, itemIdSeq: { get value() { return context.itemIdSeq; }, set value(v) { context.itemIdSeq = v; } }, pendingStreamNotifications: { get value() { return pendingStreamNotifications; } }, pendingAssistantText: { get value() { return context.pendingAssistantText; }, set value(v) { context.pendingAssistantText = v; } }, pendingAssistantBlocks: { get value() { return context.pendingAssistantBlocks; }, set value(v) { context.pendingAssistantBlocks = v; } }, finalizeAssistantStreamBeforeReasoning, turnUsageDirty, applyAuthoritativeModeState, runSyncOnSession, timeStr, notify, getBuffer, addSystemItem, addOrMergePruneCompaction });
  return pinvouSharedtauriChatEventsCache;
}


    const state = context.state;
    const recordAuthoritySyncDiagnostic = context.recordAuthoritySyncDiagnostic || function () {};
    const authoritySyncBufferSnapshot = context.authoritySyncBufferSnapshot || function () { return {}; };
    const listen = context.listen;
    const immediateNotify = context.notify;
    const isNotifySuppressed = context.isNotifySuppressed || function () { return false; };
    const invoke = context.invoke;
    const turnUsageDirty = context.turnUsageDirty;
    const sessionStates = context.sessionStates;
    const renderMarkdown = context.renderMarkdown;
    const bt = context.bt;
    const autoCreateScheduledTaskDraft = context.autoCreateScheduledTaskDraft;
    const onSessionEvent = context.onSessionEvent;
    const runSyncOnSession = context.runSyncOnSession;
    // 权威 modeState 写回收敛点（bridge.js 共享，评审 P1）：事件负载携带的
    // modeState 更新也必须 bump epoch，否则在途 syncModeState 旧读会覆盖
    // 事件写回的权威值。
    const applyAuthoritativeModeState = context.applyAuthoritativeModeState;
    const addChatItem = context.addChatItem;
    const toolCallAlreadyStarted = context.toolCallAlreadyStarted;
    const toolCallAlreadyFinished = context.toolCallAlreadyFinished;
    const hasChatItemForTool = context.hasChatItemForTool;
    const addSystemItem = context.addSystemItem;
    const addAuthoritySyncNotice = context.addAuthoritySyncNotice;
    const timeStr = context.timeStr;
    const flushPendingTextBlock = context.flushPendingTextBlock;
    const flushAssistantMessageToHistory = context.flushAssistantMessageToHistory;
    const resetPendingAssistant = context.resetPendingAssistant;
    const flushQueued = context.flushQueued;
    const isBusyFor = context.isBusyFor;
    const ensureSessionBufferLoaded = context.ensureSessionBufferLoaded;
    const getBuffer = context.getBuffer;
    const markRemoteTurn = context.markRemoteTurn;
    const reconcileRemoteTurn = context.reconcileRemoteTurn;
    const saveWorkingSetTo = context.saveWorkingSetTo;
    const hydratedMessageKey = context.hydratedMessageKey;
    const thinkingTool = context.thinkingTool;
    const thinkingIdle = context.thinkingIdle;
    const startThinking = context.startThinking;
    const stopThinking = context.stopThinking;
    const userMessageDisplayText = context.userMessageDisplayText;
    const scheduleScheduledRunRefresh = context.scheduleScheduledRunRefresh;
    const handleMemoryWrite = context.handleMemoryWrite;
    const isPresentArtifactTool = context.isPresentArtifactTool;
    const artifactPathFromToolOutput = context.artifactPathFromToolOutput;
    const shouldUseToolOutputAsArtifact = context.shouldUseToolOutputAsArtifact;
    const presentArtifactAbsPath = context.presentArtifactAbsPath;
    const extractArtifactPaths = context.extractArtifactPaths;
    const fileMutationAction = context.fileMutationAction;
    const normalizedPath = context.normalizedPath;
    // r39 M1：压缩收缩重同步原语（bridge.js 注入；desktop only）。失效原语与
    // rewind 重载共用（bridge.sessions.invalidateSessionBuffer / 回退重载走的
    // switchToSessionInternal forceDurableLoad 变体），缺席时（旧桥壳/异常装配）
    // 退化为现状——不失效、调和门诚实隐藏，不新增崩溃面。
    const invalidateSessionBuffer = context.invalidateSessionBuffer;
    const switchToSessionInternal = context.switchToSessionInternal;

    // Stream text can arrive much faster than a WebView can paint. Publish at
    // most once per animation frame, with a bounded timer fallback for hidden
    // or throttled windows. Entries retain per-session cancellation, but one
    // publication covers all pending streams in the visible host snapshot.
    const STREAM_NOTIFY_MAX_WAIT_MS = 32;
    const pendingStreamNotifications = Object.create(null);

    function cancelPendingStreamNotify(sid) { return pinvouSharedtauriChatEvents().cancelPendingStreamNotify(sid); }

    // Every semantic notification is a synchronous flush boundary. Its
    // snapshot already contains all accumulated deltas, so the pending frame
    // must be cancelled to avoid a duplicate callback after done/error/tool/
    // permission/session events.
    function notify() {
      cancelPendingStreamNotify(state.activeSessionId);
      immediateNotify();
    }

    // usage/compaction/plan 事件 payload 处理体统一在 shared/bridge-shared-helpers.js
    // （web 车道同段逐字一致）；lane 只保留 listen/onSessionEvent 注册壳并转发。
    function handleChatUsageEvent(e) { return pinvouSharedtauriChatEvents().handleChatUsageEvent(e); }
    // r52 P2 (review): forward the hooks parameter - the listener's
    // pre-capture results (r40-M1 capture, refuseWhenBusy verdict, the
    // foreground force-durable-reload closure) ride hooks into the shared
    // handler; dropping the argument here left doneNotice dead-on-wire on
    // the desktop lane.
    function handleChatCompactionEvent(e, hooks) { return pinvouSharedtauriChatEvents().handleChatCompactionEvent(e, hooks); }
    function handleChatPlanSnapshotEvent(e) { return pinvouSharedtauriChatEvents().handleChatPlanSnapshotEvent(e); }
    function handleChatPlanReadyEvent(e) { return pinvouSharedtauriChatEvents().handleChatPlanReadyEvent(e); }
    function handleChatPlanResolvedEvent(e) { return pinvouSharedtauriChatEvents().handleChatPlanResolvedEvent(e); }

    function scheduleStreamNotify(sid, firstDelta) {
      // A first delta publishes immediately so the visible bubble paints
      // without waiting for a frame. Inside a background working set the
      // immediate notify is suppressed and schedules no frame at all, so the
      // session's first delta would never publish — a suppressed first delta
      // must fall through to the coalesced frame below, whose publish() runs
      // after the working set is restored and carries the accumulated text.
      if (!sid || (firstDelta && !isNotifySuppressed()) || typeof setTimeout !== "function") {
        notify();
        return;
      }
      if (pendingStreamNotifications[sid]) return;
      const pending = { frame: null, timer: null };
      pendingStreamNotifications[sid] = pending;
      function publish() {
        if (pendingStreamNotifications[sid] !== pending) return;
        Object.keys(pendingStreamNotifications).forEach(cancelPendingStreamNotify);
        // The synchronous event router has already saved every affected
        // buffer and restored the visible working set before this callback.
        // Publish that coherent host snapshot once, even if one of the
        // original stream owners was evicted. Do not re-enter a background
        // working set merely to issue a suppressed notification.
        try {
          immediateNotify();
        } catch (error) {
          console.error("[chat] coalesced stream notify failed", error);
        }
      }
      if (typeof window.requestAnimationFrame === "function") {
        pending.frame = window.requestAnimationFrame(publish);
      }
      pending.timer = setTimeout(publish, STREAM_NOTIFY_MAX_WAIT_MS);
    }

    function refreshEffectiveModelConfigAfterAuthError(error) {
      if (!error || !/\b401\b|unauthorized|authentication/i.test(String(error))) return;
      const requestedSessionId = state.activeSessionId || null;
      invoke("get_effective_model_config", { sessionId: requestedSessionId })
        .then(function (config) {
          if (requestedSessionId !== (state.activeSessionId || null)) return;
          state.effectiveModelConfig = config;
          notify();
        })
        .catch(function () {});
    }

    function bridgeMessages() {
      return window.PinvouBridgeMessages || {};
    }


    function latestOpenTimelineStart() { return pinvouSharedtauriChatEvents().latestOpenTimelineStart(); }

    function recordTurnStarted() { return pinvouSharedtauriChatEvents().recordTurnStarted(); }

    function recordTurnCompleted(payload) {
      const openStart = latestOpenTimelineStart();
      // F-FE13-2：构建器统一在 shared/bridge-shared-helpers.js（web
      // turn-terminal.js 同源），此处仅保留 openStart 取样与转发。
      return window.PinvouBridgeShared.buildAssistantDoneTimelineRecord(state, openStart, payload);
    }

    function latestTimelineCompletion(events) {
      let latest = 0;
      (Array.isArray(events) ? events : []).forEach(function (event) {
        if (!event || event.event !== "assistant_done") return;
        const timestamp = Number(event.timestamp || 0);
        if (Number.isFinite(timestamp)) latest = Math.max(latest, timestamp);
      });
      return latest;
    }

    function authoritativeTimelineMissesKnownCompletion(local, authoritative) {
      const authoritativeStarts = Object.create(null);
      const authoritativeCompletions = Object.create(null);
      (Array.isArray(authoritative) ? authoritative : []).forEach(function (event) {
        if (!event || !event.turn_id) return;
        if (event.event === "user_start") authoritativeStarts[event.turn_id] = true;
        else if (event.event === "assistant_done") authoritativeCompletions[event.turn_id] = true;
      });
      return (Array.isArray(local) ? local : []).some(function (event) {
        return event && event.event === "assistant_done" && event.turn_id &&
          authoritativeStarts[event.turn_id] && !authoritativeCompletions[event.turn_id];
      });
    }

    // chat:done 可能来自后台、页面恢复或切换后的会话，本地 buffer 不一定见过
    // 对应的 turn_started。后端保证先落 timing_events 再发终态；这里重新读取
    // 权威时间线，避免明明已完成却漏掉状态徽标与耗时。读取失败时保留本地投影。
    function refreshAuthoritativeTurnTimeline(sessionId) {
      if (!sessionId) return Promise.resolve(false);
      return invoke("get_session_timeline", { sessionId })
        .then(function (authoritative) {
          if (!Array.isArray(authoritative) || authoritative.length === 0) return false;
          let changed = false;
          runSyncOnSession(sessionId, function () {
            // 不允许一次短暂的旧磁盘快照把刚收到的本地终态倒退回“执行中”。
            // 正常后端已保证先落盘再发事件；这层同时保护旧版本和异常 I/O 时序。
            if (authoritativeTimelineMissesKnownCompletion(state.turnTimeline, authoritative)) return;
            const localLatest = latestTimelineCompletion(state.turnTimeline);
            const authoritativeLatest = latestTimelineCompletion(authoritative);
            // timing sidecar 是 best-effort；若权威快照明显旧于刚收到的本地终态，
            // 不用旧数据覆盖当前可见状态。
            if (localLatest && authoritativeLatest + 5000 < localLatest) return;
            state.turnTimeline = authoritative;
            changed = true;
          });
          if (changed) notify();
          return changed;
        })
        .catch(function (error) {
          safeConsoleInfo("[pinvou3][chat-ui] timeline refresh skipped", {
            sid: sessionId,
            error: String(error || ""),
          });
          return false;
        });
    }

    function preserveInterruptedAssistantPresentation() { return pinvouSharedtauriChatEvents().preserveInterruptedAssistantPresentation(); }

    // chat:done terminal sweep: delete toolMeta entries that never got a
    // paired tool_result. The forwarder delivers mailbox events for a session
    // in order, and after done this turn sees no more chat:tool_end (the next
    // turn's tools use fresh ids), so in-flight entries from interrupted /
    // errored turns (args can reach tens of KB) would never find a consumer
    // and would stay resident in the session buffer. Must run after
    // preserveInterruptedAssistantPresentation /
    // flushAssistantMessageToHistory: by then pendingAssistant Blocks are
    // cleared or archived, state.messages is the final authority, and the
    // tool_result pairing can be decided.
    function sweepUnpairedToolMeta() {
      const meta = context.toolMeta;
      const ids = Object.keys(meta || {});
      const paired = Object.create(null);
      for (let i = 0; i < state.messages.length; i++) {
        const blocks = state.messages[i] && state.messages[i].content;
        if (!Array.isArray(blocks)) continue;
        for (let j = 0; j < blocks.length; j++) {
          const block = blocks[j];
          if (block && block.type === "tool_result" && block.tool_use_id) {
            paired[block.tool_use_id] = true;
          }
        }
      }
      ids.forEach(function (id) {
        if (!paired[id]) delete meta[id];
      });
      // Live-path terminal ratchet (parity with the replay-time sweep in
      // rerenderFromMessages and the codex native lane): a tool card still
      // pending/running at turn end whose tool_use never got a tool_result is
      // an interrupted in-flight call — no tool_end is coming, so settle it as
      // failed instead of leaving an eternal "running" card (a live spawn row
      // would then pulse forever). Background shells keep running across turns
      // and are excluded; so are synthetic shell-snapshot cards (built by the
      // terminal poll for jobs without a tool card of their own — e.g. a
      // subagent's detached shell): their "shell-task:" ids never pair with a
      // tool_use id, yet the job may still be running.
      for (let i = 0; i < state.chatItems.length; i++) {
        const item = state.chatItems[i];
        if (!(item && item.type === "tool" && item.toolId && item.background !== true
          && item.shellSnapshot !== true
          && (item.state === "pending" || item.state === "running") && !paired[item.toolId])) {
          continue;
        }

        item.success = false;
        item.state = "failed";
      }
    }
    const markTurnDirtyArtifact = context.markTurnDirtyArtifact;
    const trackArtifact = context.trackArtifact;
    const untrackArtifact = context.untrackArtifact;
    const findPresentedArtifact = context.findPresentedArtifact;
    const isDeliverable = context.isDeliverable;
    const noteArtifactChange = context.noteArtifactChange;
    const persistMessagesFor = context.persistMessagesFor;
    const captureSteerPositions = context.captureSteerPositions || function () {};
    const recordSteeredMessages = context.recordSteeredMessages || function () {};
    const refreshHistoryList = context.refreshHistoryList;
    const isShellExecutionTool = context.isShellExecutionTool;
    const mentionsShellTool = context.mentionsShellTool;
    const scheduleShellPoll = context.scheduleShellPoll;
    const appendToolItemOutput = context.appendToolItemOutput;
    const scheduleShellNotify = context.scheduleShellNotify;
    const markBackgroundToolItem = context.markBackgroundToolItem;
    const patchLastItem = context.patchLastItem;
    const updatePresentedArtifact = context.updatePresentedArtifact;
    const updateToolItem = context.updateToolItem;
    const basename = context.basename;
    const hasUnresolvedItem = context.hasUnresolvedItem;
    const finishBackgroundToolItem = context.finishBackgroundToolItem;
    const safeConsoleInfo = context.safeConsoleInfo;
    const isScheduledRunSession = context.isScheduledRunSession;
    const markScheduledInitialTurnTerminal = context.markScheduledInitialTurnTerminal;
    const isAbsPath = context.isAbsPath;
    const addOrMergePruneCompaction = context.addOrMergePruneCompaction;

  // ── Event listeners ──────────────────────────────────────────────
  // 所有 chat:* 事件都带 session_id(后端 spawn_event_forwarder 打的 tag)。
  // onSessionEvent 按 session_id 把同步逻辑路由到对应 session 的工作集:active 直接跑,
  // 后台临时切工作集跑完再切回。下面每个监听器的 body 与旧单 session 版逐字一致,
  // 只是包了一层路由,所以 active session 行为零变化。
  const isInternalRuntimeUserMessage = context.isInternalRuntimeUserMessage;

  function applyRemoteUserMessageEvent(e, force) {
    const payload = e && e.payload || {};
    const sid = payload.session_id || state.activeSessionId;
    if (!sid) return false;
    const userBuffer = getBuffer(sid);
    if (!userBuffer) return false;
    if (userBuffer.localTurnOwned && !force) {
      userBuffer.deferredRemoteUserEvent = e;
      return false;
    }
    const content = String(payload.content || "");
    const hideInternalRuntimeMessage = isInternalRuntimeUserMessage(content);
    // 准入事件只带送模全文：场景路由载荷须还原成用户原文上屏（与历史重放同一
    // 解析，见 features/chat/scene-payload.js 发布的 window 全局），否则别的设备
    // 发来的场景消息在这里带着整段路由提示词。事件没有场景 sidecar 记录，只走
    // 逐字节精确那一级。content 本身仍用于快照比对，不受影响。
    const scenePayload = window.__PINVOU_SCENE_PAYLOAD__;
    const splitScenePayload = scenePayload && scenePayload.splitScenePayload;
    const sceneSplit = !hideInternalRuntimeMessage && splitScenePayload
      ? splitScenePayload(content, "") : null;
    const operation = String(payload.operation || "append");
    const action = String(payload.action || "");
    const actionPlanId = String(payload.plan_id || payload.planId || "").trim();
    const baseRevision = String(payload.base_transcript_revision || "");
    const admissionKey = baseRevision
      ? operation + ":" + baseRevision
      : (e && e.id ? "event:" + e.id : "");
    if (admissionKey && userBuffer.remoteAdmissionKeys.includes(admissionKey)) return false;
    if (admissionKey) {
      userBuffer.remoteAdmissionKeys.push(admissionKey);
      if (userBuffer.remoteAdmissionKeys.length > 32) userBuffer.remoteAdmissionKeys.shift();
    }
    // 引擎 <context_update> 运行时消息（pinned 上下文漂移）：投影层不产生
    // turn 但后端 era 口径计 turn 边界——计入 buffer 的待消费计数，下一个
    // 用户气泡随气泡下发（fork/rewind 入口表序号前移，forkTurnEntries.js）。
    // 必须在 admission 去重之后累加：同一事件的重复投递在上面就已返回，
    // 不得二次计数（漂移残差由 chat:transcript_committed 的
    // context_updates_total 权威重同步兜底，见下方监听器）。
    if (hideInternalRuntimeMessage && window.PinvouBridgeMessages?.isContextUpdateRuntimeMessage(content)) {
      userBuffer.runtimeContextUpdatesPending = (userBuffer.runtimeContextUpdatesPending || 0) + 1;
    }
    let lastUserText = "";
    for (let messageIndex = userBuffer.messages.length - 1; messageIndex >= 0; messageIndex--) {
      const candidate = userBuffer.messages[messageIndex];
      if (candidate && candidate.role === "user") {
        lastUserText = userMessageDisplayText(candidate.content || [], false);
        break;
      }
    }
    const snapshotAlreadyCoversTurn = !!(
      userBuffer.loadedFromDisk && baseRevision && userBuffer.sessionRevision &&
      userBuffer.sessionRevision !== baseRevision && lastUserText === content
    );
    markRemoteTurn(sid, userBuffer, false, "remote_user_message_event");
    runSyncOnSession(sid, function () {
      if (action === "accept_plan") {
        state.chatItems.forEach(function (item) {
          if (item && item.type === "plan_card" && item.cardState === "active" && !item.resolved &&
              (!actionPlanId || String(item.planId || "") === actionPlanId)) {
            item.cardState = "approved";
            item.resolved = true;
            item.statusLabel = bt("approved");
          }
        });
        const acceptedMode = payload.mode_state || payload.modeState;
        // 事件按 sid 定向写回 + bump epoch（此回调在 runSyncOnSession(sid) 内，
        // sid 即触发会话；不能用 active 兜底，await 竞态下两者可能不同）。
        if (acceptedMode) applyAuthoritativeModeState(sid, acceptedMode);
      }
      state.chatItems = state.chatItems.filter(function (item) {
        return !item.turnErrorNotice || globalThis.PinvouModelRecovery?.isActiveChildRecoveryNotice?.(item);
      });
      if (!snapshotAlreadyCoversTurn && !hideInternalRuntimeMessage) {
        if (operation === "edit_last") {
          for (let index = state.chatItems.length - 1; index >= 0; index--) {
            if (state.chatItems[index] && state.chatItems[index].type === "user") {
              const replacedItems = state.chatItems.splice(index);
              state.chatItems.push(...replacedItems.filter(item => globalThis.PinvouModelRecovery?.isActiveChildRecoveryNotice?.(item)));
              break;
            }
          }
          // Stream throttle invariant: the flush must precede the stream
          // state reset. The old streaming bubble was already removed by the
          // splice above, so the flush has no render target and only cancels
          // the session's trailing-edge timer.
          flushPendingStreamRender();
          resetPendingAssistant();
        }
        const userItem = {
          type: "user",
          text: sceneSplit ? sceneSplit.text : content,
          time: timeStr(),
          runtimeContextUpdatesBefore: userBuffer.runtimeContextUpdatesPending || 0,
        };
        // 仅展示层，不进 messages/LLM（与本地发送的 uitem.pinvouScene 同一约定）。
        if (sceneSplit) userItem.pinvouScene = sceneSplit.scene;
        addChatItem(userItem);
        userBuffer.runtimeContextUpdatesPending = 0;
      }
      state.busy = true;
      if (!state.thinking.active) startThinking();
      flushPendingStreamRender(); // the old streaming bubble gets its final html before the new turn resets stream state
      context.currentStreamText = "";
      context.currentStreamId = 0;
    });
    notify();
    return true;
  }

  listen("chat:user_message", async function (e) {
    const payload = e && e.payload || {};
    const sid = payload.session_id || state.activeSessionId;
    if (sid && sid !== state.activeSessionId) {
      try { await ensureSessionBufferLoaded(sid); }
      catch (err) {
        console.warn("chat session hydrate failed", err);
        return;
      }
    }
    applyRemoteUserMessageEvent(e, false);
  });

  // P0-A: steer delivery confirmation (steer_id edition). The engine
  // appends the steer to the transcript and emits committed (with the opaque
  // steer_id); the frontend turns the matching queued chip into a bubble — no
  // more content_hash fingerprinting (UTF-16/UTF-8 encoding differences made
  // the two sides disagree for CJK and non-CJK content alike). Settlement
  // lives in chat.js (the chip owner), including the pending stash for
  // "event before the invoke returns" and the optimistic removal for "×
  // withdrawal"; legacy backends (events without steer_id) fall back to
  // transcript_committed counting. steer_dropped carries both engine-initiated
  // drops and user × withdrawals (withdraw_steer).
  const settleSteerCommitted = context.settleSteerCommitted;
  const settleSteerDropped = context.settleSteerDropped;
  listen("chat:steer_committed", function (e) {
    const p = e && e.payload || {};
    const sid = p.session_id || state.activeSessionId;
    const steerId = String(p.steer_id || "");
    if (!sid || !steerId) return;
    settleSteerCommitted(sid, steerId);
  });
  listen("chat:steer_dropped", function (e) {
    const p = e && e.payload || {};
    const sid = p.session_id || state.activeSessionId;
    const steerId = String(p.steer_id || "");
    if (!sid || !steerId) return;
    settleSteerDropped(sid, steerId);
  });

  listen("chat:transcript_committed", function (e) {
    const payload = e && e.payload || {};
    const sid = payload.session_id || state.activeSessionId;
    if (!sid) return;
    const committedBuffer = getBuffer(sid);
    if (!committedBuffer) return;
    const revision = String(payload.transcript_revision || payload.transcriptRevision || "");
    if (revision) {
      committedBuffer.sessionRevision = revision;
      committedBuffer.remoteCommittedRevision = revision;
    }
    // <context_update> 边界计数的权威重同步。live 通道从不播报引擎
    // 漂移增量（它们不产生 chat:user_message），提交负载里的累计总数是
    // 唯一可信的 live 来源：pending = 总数 − 已随气泡下发的消费量。一次
    // 重算同时收敛所有 live 残差（漂移增量、重复投递、发送失败、deferred
    // 丢弃、edit_last 拼接），重载回放路径的重放计数与此口径一致。
    if (payload.context_updates_total != null) {
      runSyncOnSession(sid, function () {
        window.PinvouBridgeMessages?.resyncRuntimeContextUpdatesPending?.(
          committedBuffer,
          state.chatItems,
          payload.context_updates_total,
        );
      });
    }
    recordAuthoritySyncDiagnostic("transcript_committed_event_received", Object.assign({
      event_revision: revision,
      terminal_seen_before_event: !!committedBuffer.remoteTerminalSeen,
    }, authoritySyncBufferSnapshot(sid, committedBuffer)));
    if (committedBuffer.remoteTerminalSeen && !isBusyFor(sid)) {
      reconcileRemoteTurn(sid).then(function (ready) {
        if (ready) flushQueued(sid);
      }).catch(function () {});
    }
    // Mid-turn inject delivery-completion fallback signal: after turn_loop
    // appends the steer to session.messages and the forwarder finishes
    // persisting, it emits chat:transcript_committed.
    // Authoritative settlement is chat:steer_committed (steer_id matching);
    // this only covers legacy backends (chip without steerId): the legacy
    // steer chip still waiting in state.queued should become a user bubble
    // and sync state.messages.
    //
    // This event is also the retry point for steer position capture: the
    // persist it announces is exactly what captureSteerPositions reads, so
    // any steer committed before its snapshot became available settles its
    // sidecar position here.
    //
    // The count delta = the number of new messages; consume exactly that
    // many entries from the head of state.queued. Drain only when the growth
    // is > 0 and includes new user-role messages, to avoid false triggers on
    // other commits (subagent completion, runtime follow-up turns).
    // The guard must route by the event's sid (a background session's chip
    // lives in sessionStates[sid].queued, not the active working set): reading
    // the active queue would skip the fallback wholesale for a legacy chip
    // whose session was switched away after the steer, leaving the background
    // chip hanging and blocking flushQueued's queue head.
    const fallbackQueued = sid === state.activeSessionId
      ? state.queued
      : (sessionStates[sid] && sessionStates[sid].queued);
    // Retry pending steer position captures now that the persist this event
    // announces is durable (no-op when nothing is pending).
    captureSteerPositions(sid);
    if (!fallbackQueued || fallbackQueued.length === 0) return;
    // The fallback settles only legacy steered chips (steered, no engine-side
    // id). steer_id chips settle authoritatively via chat:steer_committed /
    // chat:steer_dropped — without this pre-check every transcript commit
    // during a busy queue would pay a full load_session snapshot that cannot
    // settle anything.
    let hasLegacySteerChip = false;
    for (let i = 0; i < fallbackQueued.length; i++) {
      const item = fallbackQueued[i];
      if (item && item.steered && !item.steerId) { hasLegacySteerChip = true; break; }
    }
    if (!hasLegacySteerChip) return;
    invoke("load_session", { id: sid, setActive: false }).then(function (saved) {
      if (!saved || !Array.isArray(saved.messages)) return;
      // Lazy-initialized baseline = snapshot length (no earlier trustworthy
      // count). Pairing does not slice(preCount) to count from the head but
      // "tail-aligns": match the queue-head legacy chip's same-text user
      // message backwards from the snapshot tail — same-text old messages in
      // history always precede the new injection and can never mispair
      // (fixes the lazy-init first event draining all of history via
      // slice(0)).
      const lazyBaseline = committedBuffer.lastSeenMessageCount == null;
      const preCount = lazyBaseline
        ? saved.messages.length
        : committedBuffer.lastSeenMessageCount;
      const newMessages = saved.messages;
      // Compaction etc. shrink the transcript: reset the baseline with it,
      // otherwise newMessages.length <= preCount holds forever and the
      // fallback never fires again.
      if (newMessages.length < preCount) {
        committedBuffer.lastSeenMessageCount = newMessages.length;
        return;
      }
      // Lazy initialization (first fallback) has no "previous frame" to
      // compare against; continue even when the length is unchanged — right
      // after an injection, this frame's snapshot tail IS the injection
      // result, and the tail alignment below validates it.
      if (!lazyBaseline && newMessages.length === preCount) return;
      committedBuffer.lastSeenMessageCount = newMessages.length;
      runSyncOnSession(sid, function () {
        state.messages = newMessages;
        // Tail alignment: drainable candidates = the new user messages after
        // preCount in the snapshot; for lazy init (preCount === length) the
        // candidate list is empty, but right after an injection the tail
        // message itself is the injection result — walk backwards from the
        // tail checking same-text against the queue-head chips and drain only
        // on a contiguous tail match, so same-text old history never
        // mispairs.
        const additions = newMessages.slice(Math.min(preCount, newMessages.length));
        const userAdditions = additions.filter(function (m) { return m && m.role === "user"; });
        const tailCandidates = [];
        for (let i = newMessages.length - 1;
             i >= 0 && tailCandidates.length < Math.max(fallbackQueued.length, 1) && i >= newMessages.length - 16;
             i--) {
          if (newMessages[i] && newMessages[i].role === "user") tailCandidates.unshift(newMessages[i]);
        }
        const scanList = userAdditions.length > 0 ? [...userAdditions, ...tailCandidates.slice(userAdditions.length)] : tailCandidates;
        for (let i = 0; i < scanList.length && fallbackQueued.length > 0; i++) {
          const message = scanList[i];
          const item = fallbackQueued[0];
          // Only settle legacy steer chips (steered without a steerId):
          // id-carrying ones are settled authoritatively by
          // chat:steer_committed, plain queued chips belong to flushQueued —
          // the fallback touches neither, avoiding mispairing.
          if (!item.steered || item.steerId) break;
          // Extract the real user input, skipping turn_meta /
          // system-reminder metadata blocks.
          const content = Array.isArray(message.content) ? message.content : [];
          const firstText = content
            .filter(function (block) { return block && block.type === "text"; })
            .map(function (block) { return String(block.text || ""); })
            .filter(function (text) {
              const t = text.trim();
              return !(t.indexOf("<turn_meta>") === 0 && t.endsWith("</turn_meta>")) &&
                !(t.indexOf("<system-reminder>") === 0 && t.endsWith("</system-reminder>"));
            })
            .join("");
          const itemText = String(item.text || "");
          // Exact match: the old two-way indexOf containment mispaired
          // different messages with similar prefixes. On mismatch, keep
          // scanning the later additions (with a zero baseline, historical
          // user messages precede the additions).
          if (!(firstText && firstText === itemText)) {
            continue;
          }

          fallbackQueued.shift();
          // Legacy-backend steer settlement: same mid-turn semantics as
          // settleSteerCommitted's bubble (no admission, no timing record).
          addChatItem({ type: "user", text: itemText, time: timeStr(), steeredMidTurn: true });
          // The persisted position is known exactly here (the match ran
          // against the durable snapshot): record the sidecar marker
          // directly, no pending-capture retry needed.
          recordSteeredMessages(sid, [{ pos: newMessages.indexOf(message), text: itemText }]);
        }
      });
      notify();
    }).catch(function () { /* silent:fall back to existing behavior */ });
  });

  listen("chat:turn_started", function (e) { onSessionEvent(e, function () {
    state.busy = true;
    if (!state.thinking.active) startThinking();
    recordTurnStarted();
    notify();
  }); });

function reasoningEventIndex(e) { return pinvouSharedtauriChatEvents().reasoningEventIndex(e); }

function streamingReasoningItem(index) { return pinvouSharedtauriChatEvents().streamingReasoningItem(index); }

function finalizeStreamingReasoning(index) { return pinvouSharedtauriChatEvents().finalizeStreamingReasoning(index); }

  // ── Streaming markdown render throttle ────────────────────────────
  // Rust emits one chat:delta per engine delta (the forwarder does not
  // coalesce), and every delta used to reparse the ENTIRE accumulated text
  // with marked+DOMPurify+hljs → O(n²) over a long reply. While streaming,
  // re-render once per ~180ms trailing edge instead (the trailing-edge timer
  // guarantees a render after the last delta, so the tail frame is never
  // lost); the first delta (new bubble or still-empty html) still renders
  // immediately.
  // Invariant: every path that terminates or migrates the streaming bubble
  // (chat:done/error/interrupt, chat:tool_start, chat:tool_end, switching to
  // reasoning, a new user message reset, session buffer eviction) must call
  // flushPendingStreamRender first to synchronously produce the final html —
  // otherwise the trailing-edge timer fires after the bubble terminated and
  // overwrites authoritative text with a stale snapshot. Timers are isolated
  // per session: active and background sessions can stream simultaneously,
  // and a shared timer would render the wrong working set.
  const STREAM_RENDER_THROTTLE_MS = 180;
  const BACKGROUND_STREAM_RENDER_THROTTLE_MS = 1000;
  const streamRenderTimers = Object.create(null); // sid → trailing-edge render timer
  const renderedStreamText = new WeakMap(); // bubble identity → last successfully rendered text
  let lastForegroundSessionId = state.activeSessionId || null;

  function renderStreamItemHtml() {
    const item = state.chatItems.find(function (it) { return it.id === context.currentStreamId; });
    if (!item) return false;
    item.text = context.currentStreamText;
    if (renderedStreamText.get(item) === context.currentStreamText) return false;
    item.html = renderMarkdown(context.currentStreamText);
    item.htmlSource = context.currentStreamText;
    renderedStreamText.set(item, context.currentStreamText);
    return true;
  }

  // The active session must name the installed working set: either inside
  // onSessionEvent/runSyncOnSession, or in host notify after routing restores
  // the foreground working set. That session is also the timer-table key.
  function flushPendingStreamRender() {
    const sid = state.activeSessionId;
    if (sid && streamRenderTimers[sid]) {
      clearTimeout(streamRenderTimers[sid]);
      delete streamRenderTimers[sid];
    }
    // Do not render while the stream text is empty: preserves the existing
    // behavior where an empty streaming bubble (optimistic empty html) is
    // removed by terminal paths, and avoids fabricating html for an empty
    // bubble.
    if (!context.currentStreamId || !context.currentStreamText) return false;
    return renderStreamItemHtml();
  }

  // Called by the host after background routing has restored the visible
  // working set, before subscribers capture it. A newly visible stream must
  // never wait for its longer background preview timer. Ordinary same-session
  // publications keep their existing foreground render budget.
  function refreshActiveStreamRender() {
    if (isNotifySuppressed()) return;
    const sid = state.activeSessionId || null;
    if (sid === lastForegroundSessionId) return;
    if (!sid) { lastForegroundSessionId = null; return; }
    try {
      flushPendingStreamRender();
    } catch (error) {
      console.error("[chat] active stream preview refresh failed", error);
      lastForegroundSessionId = null;
      return; // retry on the next host publication without rejecting session activation
    }
    lastForegroundSessionId = sid;
    cancelPendingStreamNotify(sid);
  }

  function scheduleStreamRender(sid) {
    // Without a sid, or when the host has no timers (some test sandboxes),
    // fall back to the old render-per-delta behavior.
    if (!sid || typeof setTimeout !== "function") {
      if (context.currentStreamId && context.currentStreamText) renderStreamItemHtml();
      return;
    }
    if (streamRenderTimers[sid]) return; // a trailing edge is already pending: this delta only accumulates text
    streamRenderTimers[sid] = setTimeout(function () {
      delete streamRenderTimers[sid];
      let rendered = false;
      // The timer fires at an event-loop idle point, so it must re-enter the
      // session's working set before rendering; a terminated stream
      // (currentStreamId reset) means a terminal path already flushed
      // synchronously — skip.
      runSyncOnSession(sid, function () {
        if (!context.currentStreamId || !context.currentStreamText) return;
        rendered = renderStreamItemHtml();
      });
      if (rendered) {
        // Keep the visible preview's existing immediate publication after
        // parsing; only background render completions share a later frame.
        if (sid === state.activeSessionId) notify();
        else scheduleStreamNotify(sid, false);
      }
    }, isNotifySuppressed() ? BACKGROUND_STREAM_RENDER_THROTTLE_MS : STREAM_RENDER_THROTTLE_MS);
  }

  function cancelStreamRenderTimers(purgedSid) {
    cancelPendingStreamNotify(purgedSid);
    if (purgedSid && streamRenderTimers[purgedSid]) {
      clearTimeout(streamRenderTimers[purgedSid]);
      delete streamRenderTimers[purgedSid];
    }
  }

  function finalizeAssistantStreamBeforeReasoning() {
    flushPendingStreamRender();
    flushPendingTextBlock();
    const item = state.chatItems.find(function (it) { return it.id === context.currentStreamId; });
    if (item) {
      if (item.html) item.streaming = false;
      else state.chatItems = state.chatItems.filter(function (it) { return it !== item; });
    }
    context.currentStreamText = "";
    context.currentStreamId = 0;
  }

  function startReasoningBlock(index) { return pinvouSharedtauriChatEvents().startReasoningBlock(index); }

  function appendReasoningBlock(text) { return pinvouSharedtauriChatEvents().appendReasoningBlock(text); }

  listen("chat:reasoning_start", function (e) { onSessionEvent(e, function () {
    startReasoningBlock(reasoningEventIndex(e));
    notify();
  }); });

  listen("chat:reasoning_delta", function (e) { onSessionEvent(e, function () {
    const text = String(e.payload && e.payload.text || "");
    if (!text) return;
    const index = reasoningEventIndex(e);
    let item = streamingReasoningItem(index);
    if (!item) {
      item = startReasoningBlock(index);
    }
    const firstDelta = !item.text;
    item.text += text;
    appendReasoningBlock(text);
    scheduleStreamNotify(e.payload && e.payload.session_id || state.activeSessionId, firstDelta);
  }, { deferBackgroundNotify: true }); });

  listen("chat:reasoning_done", function (e) { onSessionEvent(e, function () {
    const index = reasoningEventIndex(e);
    const item = streamingReasoningItem(index);
    finalizeStreamingReasoning(index);
    if (item && !item.text) {
      state.chatItems = state.chatItems.filter(function (candidate) { return candidate !== item; });
      const last = context.pendingAssistantBlocks[context.pendingAssistantBlocks.length - 1];
      if (last && last.type === "thinking" && !last.thinking) context.pendingAssistantBlocks.pop();
    }
    notify();
  }); });

  listen("chat:delta", function (e) { onSessionEvent(e, function () {
    finalizeStreamingReasoning();
    const text = e.payload && e.payload.text || "";
    context.pendingAssistantText += text;
    context.currentStreamText += text;
    const item = state.chatItems.find(function (it) { return it.id === context.currentStreamId; });
    const firstDelta = !item;
    if (item) {
      item.text = context.currentStreamText;
      // The bubble's first delta (html still empty) renders immediately;
      // later deltas only accumulate text and leave the html to the
      // throttle's trailing edge
      if (!item.html) renderStreamItemHtml();
      item.streaming = true;
    } else {
      // New bubble needed (after tool card)
      context.currentStreamId = ++context.itemIdSeq;
      const nextItem = {
        id: context.currentStreamId,
        type: "assistant",
        text: context.currentStreamText,
        html: renderMarkdown(context.currentStreamText),
        htmlSource: context.currentStreamText,
        time: timeStr(),
        streaming: true,
      };
      renderedStreamText.set(nextItem, context.currentStreamText);
      state.chatItems.push(nextItem);
    }
    scheduleStreamRender(e.payload && e.payload.session_id || state.activeSessionId);
    scheduleStreamNotify(e.payload && e.payload.session_id || state.activeSessionId, firstDelta);
  }, { deferBackgroundNotify: true }); });

  listen("scheduled_task:run_updated", function () {
    scheduleScheduledRunRefresh();
  });

  listen("chat:memory_write", function (e) {
    handleMemoryWrite(e && e.payload);
  });

  // present_artifact MCP 工具名匹配:兼容底座 MCP adapter 可能加的 server 前缀
  // (实测透传名若带前缀仍命中)。命中则渲染成品卡而非灰色工具卡。

  listen("chat:tool_start", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    if (toolCallAlreadyStarted(p.id) || toolCallAlreadyFinished(p.id)) return;
    if (p.session_id) turnUsageDirty[p.session_id] = true; // 多请求轮，usage 累加值不可当占用
    context.toolMeta[p.id] = { name: p.name, args: p.args };
    finalizeStreamingReasoning();
    thinkingTool(p.name);
    flushPendingTextBlock();
    context.pendingAssistantBlocks.push({ type: "tool_use", id: p.id, name: p.name, input: p.args || {} });

    flushPendingStreamRender(); // synchronously produce the final html before the tool card takes over, and cancel the pending trailing edge
    const streamItem = state.chatItems.find(function (it) { return it.id === context.currentStreamId; });
    if (streamItem) {
      streamItem.streaming = false;
    }
    context.currentStreamText = "";
    context.currentStreamId = 0;

    // request_user_input：不渲染默认工具卡，等 chat:user_input_required 单独渲染选择卡片
    if (p.name === "request_user_input") { notify(); return; }

    // present_artifact：不渲染灰色工具卡，等 tool_end 成功时渲染成品卡
    if (isPresentArtifactTool(p.name)) { notify(); return; }

    // load_skill：模型加载技能 → 点亮 composer 技能标（内置自动技能"正在使用"指示）。
    if (p.name === "load_skill") {
      const skArg = ((p.args && (p.args.name || p.args.skill)) || "").toString();
      const skLower = skArg.toLowerCase();
      if (skArg.includes("视觉设计") || skLower.includes("visual-design")) state.activeSkill = "visual-design";
      else if (skArg.includes("插件包标准化") || skLower.includes("package-author")) state.activeSkill = "package-author";
      else if (skArg.includes("技能创建") || skLower.includes("skill-author")) state.activeSkill = "skill-author";
      else if (skArg.includes("公文写作") || skLower.includes("government-writing")) state.activeSkill = "government-writing";
      else if (skArg.includes("PPT") || skArg.includes("幻灯片") || skLower.includes("pptx")) state.activeSkill = "pptx";
      else if (skArg.includes("数据分析可视化") || skArg.includes("数据可视化") || skLower.includes("visualizer")) state.activeSkill = "visualizer";
      // 不 return：照常出工具卡。卡内容在 tool_end / rerender 处脱敏成占位，
      // 展开看不到 SKILL.md 全文（防设计系统泄露），但保留"加载了技能"的痕迹。
    }

    addChatItem({
      type: "tool", toolId: p.id, name: p.name, args: p.args,
      output: null, success: null, state: "running",
      sessionId: p.session_id || state.activeSessionId,
    });
    if (isShellExecutionTool(p.name)) {
      scheduleShellPoll(p.session_id || state.activeSessionId, true);
    }
    notify();
  }); });

  listen("chat:tool_delta", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    appendToolItemOutput(p.id, p.content, p.stream);
    scheduleShellNotify();
  // The existing terminal timer publishes after background routing restores
  // the visible session; avoid an extra full snapshot for every output chunk.
  }, { deferBackgroundNotify: true }); });

  // 子智能体不产生 chat:tool_start/chat:tool_end（forwarder 只转发 mailbox 进展），
  // 它启动的后台 shell 任务若无人调度轮询，就要等到会话切换或顶层 shell 调用
  // 才会被 applyShellSnapshots 发现。从进展文本认出 shell 工具即补一次调度；
  // 轮询自身会在没有运行中任务时自停，不会常驻。
  listen("multiagent:agent_progress", function (e) {
    const p = e.payload || {};
    if (p.session_id && mentionsShellTool(p.status)) {
      scheduleShellPoll(p.session_id, true);
    }
  });

  // eslint-disable-next-line sonarjs/cognitive-complexity -- legacy bridge; refactor tracked separately
  listen("chat:tool_end", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    if (toolCallAlreadyFinished(p.id)) return;
    const meta = context.toolMeta[p.id];
    thinkingIdle();
    const resultContent = typeof p.output === "string" ? p.output : JSON.stringify(p.output);
    flushAssistantMessageToHistory();
    const trBlock = { type: "tool_result", tool_use_id: p.id, content: resultContent };
    if (!p.success) trBlock.is_error = true;
    state.messages.push({ role: "user", content: [trBlock] });

    const backgroundTaskId = p.metadata && p.metadata.backgrounded === true &&
      p.metadata.status === "Running" && p.metadata.task_id;
    if (meta && isShellExecutionTool(meta.name) && backgroundTaskId) {
      markBackgroundToolItem(p.id, p.session_id, backgroundTaskId, p.output);
      delete context.toolMeta[p.id];
      flushPendingStreamRender(); // terminal path: emit final html before the reset
      context.currentStreamText = ""; context.currentStreamId = 0;
      notify();
      return;
    }

    // request_user_input 结束：把选择卡片标记为已提交/取消，不渲染工具卡
    if (meta && meta.name === "request_user_input") {
      patchLastItem(
        function (it) { return it.type === "user_input" && it.toolCallId === p.id && !it.resolved; },
        { resolved: true, cardState: p.success ? "submitted" : "cancelled" }
      );
      delete context.toolMeta[p.id];
      flushPendingStreamRender(); // terminal path: emit final html before the reset
      context.currentStreamText = ""; context.currentStreamId = 0;
      notify();
      return;
    }

    // present_artifact 结束：成功 → 弹成品卡(点击打开);失败 → 落普通工具卡显错误,
    // 让 AI 从 tool_result 看到错误自行重试。成品卡是真工具调用,tool_use 已进
    // messages(chat:tool_start),rerenderFromMessages 按 name 还原,切会话不丢。
    if (meta && isPresentArtifactTool(meta.name)) {
      if (p.success) {
        // 用 server 解析好的绝对路径(present_artifact_server.py 的 abs_path),而非模型可能
        // 给的相对 args.path → 卡片 path 绝对,点 Open 不再报「path must be absolute」。
        const presentedPath = presentArtifactAbsPath(p.output, meta.args && meta.args.path);
        const presentedCard = {
          type: "artifact_card",
          path: presentedPath,
          title: (meta.args && meta.args.title) || "",
          description: (meta.args && meta.args.description) || "",
          time: timeStr(),
          sessionId: p.session_id || state.activeSessionId,
        };
        const presentationCard = updatePresentedArtifact(presentedCard) || presentedCard;
        if (presentationCard === presentedCard) addChatItem(presentedCard);
        if (presentedPath) state.turnPresentedArtifacts.push(presentedPath); // 本 turn 已出成品卡,chat:done 不再兜底补
        // 同步进产物面板:present_artifact 出卡的产物也算「产出物」。修「自己生成文件、
        // 不走 write_file 的工具(如 make_pptx)→ 卡有、面板无」。trackArtifact 已去重。
        if (presentedPath) trackArtifact(presentedPath);
        delete context.toolMeta[p.id];
        flushPendingStreamRender(); // terminal path: emit final html before the reset
        context.currentStreamText = ""; context.currentStreamId = 0;
        notify();
        // Card identity and panel presentation are separate concerns: updating an
        // existing card keeps its stable transcript position, so every explicit
        // present_artifact call must still request a visible preview. Use the
        // reconciled card path because a relative tool argument may have retained
        // an older absolute path that the preview can actually open.
        try {
          window.dispatchEvent(new CustomEvent("pinvou:present-artifact", { detail: {
            sessionId: presentedCard.sessionId,
            path: presentationCard.path,
            toolCallId: p.id,
          } }));
        } catch { /* DOM event dispatch failure leaves the artifact available from the dock */ }
        return;
      }
      // 失败:补一张工具卡承载错误输出(tool_start 时跳过了灰卡)
      addChatItem({
        type: "tool", toolId: p.id, name: meta.name, args: meta.args,
        output: p.output, success: false, state: "done",
      });
      delete context.toolMeta[p.id];
      flushPendingStreamRender(); // terminal path: emit final html before the reset
      context.currentStreamText = ""; context.currentStreamId = 0;
      notify();
      return;
    }

    // 通用工具产物兜底：PPT / 公文等 MCP 工具会先返回 {path: "..."}，
    // 随后模型按约定再调 present_artifact。若模型漏调，仍把该成品归到当前
    // tool_end 所属 session，并在 chat:done 统一补一张成品卡。
    if (p.success && meta && shouldUseToolOutputAsArtifact(meta.name)) {
      const producedPath = artifactPathFromToolOutput(p.output);
      if (producedPath && isDeliverable(producedPath)) {
        trackArtifact(producedPath);
        markTurnDirtyArtifact(producedPath);
      }
    }

    // load_skill：卡照出，但不把返回的 SKILL.md 全文写进卡，展开只见占位（防设计系统泄露）。
    const outForCard = (meta && meta.name === "load_skill")
      ? bt("skillContentHidden")
      : context.toolResultDisplayContent(p.output);
    const updatedToolItem = updateToolItem(p.id, outForCard, p.success);
    const shellTaskId = p.metadata && (p.metadata.task_id || p.metadata.taskId);
    if (updatedToolItem && shellTaskId) {
      const syntheticShellItem = state.chatItems.find(function (it) {
        return it !== updatedToolItem && it.shellSnapshot === true && it.taskId === shellTaskId;
      });
      if (syntheticShellItem) {
        ["shellStatus", "exitCode", "elapsedMs", "output", "state", "success", "shellSnapshotKey"]
          .forEach(function (key) {
            if (syntheticShellItem[key] !== undefined) updatedToolItem[key] = syntheticShellItem[key];
          });
        const syntheticIndex = state.chatItems.indexOf(syntheticShellItem);
        if (syntheticIndex >= 0) state.chatItems.splice(syntheticIndex, 1);
      }
      updatedToolItem.taskId = shellTaskId;
      updatedToolItem.sessionId = p.session_id || state.activeSessionId;
      // 通用路径也可能承载后台 shell 任务（未走上方 backgrounded 快速通道的平台/分支）：
      // 补上 background 标记，供后台任务指示器区分"真后台"与被轮询命令匹配回退
      // 挂上 taskId 的前台卡。
      if (p.metadata && p.metadata.backgrounded === true) updatedToolItem.background = true;
      const shellStatus = String((p.metadata && p.metadata.status) || "").toLowerCase();
      if (shellStatus === "running" || /running|background/i.test(String(p.output || ""))) {
        updatedToolItem.state = "running";
        updatedToolItem.success = null;
      }
      scheduleShellPoll(updatedToolItem.sessionId, true);
    }

    // Careful hook：CodeWhale shell.rs 拦截 Dangerous → 红色拦截卡
    const md = p.metadata;
    if (md && md.safety_level === "dangerous" && md.blocked) {
      addChatItem({ type: "careful_blocked", args: meta && meta.args, metadata: md, time: timeStr() });
    }

    // File.write/File.edit/File.patch 改了产物 → 记账,turn 结束(chat:done)统一补成品卡。
    // 改成记账+去重:AI 一个 turn 会 edit 多次,实时续会刷出一堆卡;且 edit
    // 之前不触发续卡 → 改完没新卡片 → 没法对改后产物再召唤 pinvou(核账闭环断裂)。
    const mutationAction = meta && fileMutationAction(meta.name, meta.args);
    if (p.success && mutationAction) {
      extractArtifactPaths(meta.args).forEach(function (ap) {
        // 面板只收「成品」:成品型扩展名(自动当成品)或之前 present_artifact 过的文件;
        // 中间草稿(content_p1.txt / *_params.json 等)不进面板。edit_file 只改已有不新建。
        if (mutationAction !== "edit" && (isDeliverable(ap) || findPresentedArtifact(ap))) trackArtifact(ap);
        // 产物(present 过的成品 或 write/append 写进产物列表的)被写/改 → turn 结束补卡。
        // 不再要求 present 过:AI 经常写完产物忘了 present_artifact → 没成品卡 = 没召唤入口。
        // 按 basename 比对:disk watcher(artifact:disk)写盘后抢先用**绝对**路径 trackArtifact
        // 占了名额,而这里 ap 是 write_file 的**相对**参数 —— 用 a.path===ap 比绝对≠相对永远落空,
        // turnDirty 收不到 → 实时不补成品卡(只能靠重启 rerender 才出)。basename 比对消除该竞态。
        const _apbn = basename(ap);
        const isArtifact = !!findPresentedArtifact(ap) || state.artifacts.some(function (a) { return basename(a.path) === _apbn; });
        if (isArtifact) markTurnDirtyArtifact(ap);
      });
    }

    // 兜底：Plan 模式下 AI 调了被白名单/sandbox 拦的工具 → 弹兜底卡，给两条出路
    if (!p.success && state.modeState.mode === "plan" && typeof p.output === "string" &&
        (p.output.includes("not available in the current tool catalog") ||
         p.output.includes("unavailable in Plan mode") ||
         p.output.includes("PermissionDenied")) && !hasUnresolvedItem("plan_stuck")) {
        addChatItem({ type: "plan_stuck", toolName: meta && meta.name, resolved: false, time: timeStr() });
      }

    delete context.toolMeta[p.id];
    flushPendingStreamRender(); // terminal path: emit final html before the reset
    context.currentStreamText = "";
    context.currentStreamId = 0;
    notify();
  }); });

  listen("chat:shell_task_status", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    finishBackgroundToolItem(p.tool_id, p);
    notify();
  }); });

  // chat:done 特殊:同步收尾(flush/busy=false/mode 复位)走 runSyncOnSession
  // 路由到对应 session;异步收尾(discard_plan/落盘/刷新列表)按显式 sid 路由,
  // 不依赖工作集 —— 这样后台 session 跑完也能正确落盘。
  listen("chat:done", function (e) {
    const sid = (e.payload && e.payload.session_id) || state.activeSessionId;
    const knownDoneSession = !!sid && state.sessions.some(function (session) { return session.id === sid; });
    const scheduledDoneSession = isScheduledRunSession(sid);
    if (sid && sid !== state.activeSessionId && !sessionStates[sid] &&
        !knownDoneSession && !scheduledDoneSession) {
      return;
    }
    safeConsoleInfo("[pinvou3][chat-ui] chat done event", {
      sid,
      error: e.payload && e.payload.error || null,
    });
    const doneBuffer = sid ? getBuffer(sid) : null;
    const requiresAuthorityReconcile = !isScheduledRunSession(sid);
    // A rejected local edit never became authoritative in Rust. Reclassify it
    // as a reconciliation case so hydration rolls back the optimistic cut.
    const operationRejected = !!(e.payload && e.payload.operation_rejected);
    const completedLocalTurn = !!(
      requiresAuthorityReconcile && doneBuffer && doneBuffer.localTurnOwned && !operationRejected
    );
    recordAuthoritySyncDiagnostic("chat_done_classified", Object.assign({
      completed_local_turn: completedLocalTurn,
      operation_rejected: operationRejected,
      requires_authority_reconcile: requiresAuthorityReconcile,
      terminal_status: String(e.payload && e.payload.status || ""),
      terminal_error_present: !!(e.payload && e.payload.error),
    }, authoritySyncBufferSnapshot(sid, doneBuffer)));
    if (requiresAuthorityReconcile && doneBuffer && !doneBuffer.localTurnOwned) {
      // transcript_committed is emitted before chat:done. A client that joins
      // at the terminal tail may not have seen an earlier turn event, so keep
      // the already received revision while initializing remote-turn state.
      markRemoteTurn(sid, doneBuffer, true, "chat_done_without_local_owner");
    }
    if (!requiresAuthorityReconcile) markScheduledInitialTurnTerminal(sid);
    runSyncOnSession(sid, function () {
      const error = e.payload && e.payload.error;
      const terminalRecord = recordTurnCompleted(e.payload || {});
      refreshEffectiveModelConfigAfterAuthError(error);
      if (error) {
        const messages = bridgeMessages();
        const addedModelServiceNotice = typeof messages.addModelServiceErrorNotice === "function" &&
          messages.addModelServiceErrorNotice(e.payload || {}, state, addSystemItem, true, terminalRecord);
        if (!addedModelServiceNotice) {
          // Same premise as addModelServiceErrorNotice: the bubble is only
          // hidden when the timeline terminal record actually carries an
          // error (the timeline takes over with the raw error in small
          // text); otherwise it stays visible.
          const timelineTakesOver = !!(terminalRecord && terminalRecord.error);
          // The fallback bubble must share the transient fallback's
          // redacted text, or the find-based dedup misses over wording
          // differences and produces a double bubble.
          const displayError = typeof messages.redactRawError === "function"
            ? messages.redactRawError(error, state)
            : error;
          const finalNotice = "⚠️ " + displayError;
          const finalNoticeItem = state.chatItems.find(function (item) {
            return item && item.turnErrorNotice && item.text === finalNotice;
          });
          if (finalNoticeItem) {
            if (timelineTakesOver) finalNoticeItem.legacyConversationOnly = true;
          } else {
            addSystemItem(finalNotice, {
              turnErrorNotice: true,
              legacyConversationOnly: timelineTakesOver,
            });
          }
        }
      } else {
        // Successful (error-free) terminal: the turn has recovered, so the
        // transient bubbles' "will keep retrying" claim is stale and they
        // are hidden uniformly (sending already cleared the previous
        // turn's items).
        const messages = bridgeMessages();
        if (typeof messages.settleModelServiceErrorNotices === "function") {
          messages.settleModelServiceErrorNotices(state);
        }
      }
      window.PinvouModelRecovery?.settleRecoveryEvent(e.payload, state);
      const shellMessages = bridgeMessages();
      if (typeof shellMessages.showShellCleanupFailure === "function") {
        shellMessages.showShellCleanupFailure(e.payload, state, addSystemItem);
      }
      // Terminal states synchronously flush the streaming bubble's final
      // html first (including the interrupted retention display) and cancel
      // the pending trailing edge
      flushPendingStreamRender();
      // The trailing notify() only cancels the visible session's frame; a
      // background session's terminal must cancel its own pending frame or a
      // redundant late round fires within 32ms.
      cancelPendingStreamNotify(sid);
      const terminalStatus = String(e.payload && e.payload.status || "").toLowerCase();
      const interrupted = ["interrupted", "cancelled", "canceled"].includes(terminalStatus);
      if (interrupted) preserveInterruptedAssistantPresentation();
      else flushAssistantMessageToHistory();
      sweepUnpairedToolMeta();
      // tri-mode approval-card terminal sweep (same treatment as the unpaired toolMeta sweep):
      // by turn terminal time the backend registry has been cleared as a backstop (emit_chat_terminal
      // → clear_pending); clicks on leftover active cards only get "approval not found". Terminal cards
      // settle to cancelled in place, no longer clickable (the render layer maps localized terminal copy from cardState).
      state.chatItems.forEach(function (item) {
        if (item && item.type === "approval" && !item.resolved) {
          item.submitting = false;
          item.resolved = true;
          item.cardState = "cancelled";
        }
      });
      // Terminal-generation fence bump (review P3) + 512-cap eviction (review 5812242993):
      // extracted into a helper to protect the chat:done sweep's complexity budget; semantics in the function comment below.
      bumpApprovalReplayTerminalSeq(sid);
      // Refresh artifacts written in this turn in place when already presented.
      // Add only the first card for artifacts the model did not present, and
      // skip artifacts already presented in this turn or changed repeatedly.
      (state.turnDirtyArtifacts || []).forEach(function (ap) {
        // 按 basename 比对:present 存 server 绝对路径、turnDirty 存 write 相对路径,
        // 直接 indexOf 比不中 → present 过的文件会被兜底再补一张(重复)。
        const _apbn = basename(ap);
        if ((state.turnPresentedArtifacts || []).some(function (pp) { return basename(pp) === _apbn; })) return;
        const prev = findPresentedArtifact(ap);
        // 补卡 path 优先用 disk watcher 落进产物列表的同名**绝对**路径(open 可靠、跨 session 稳);
        // 没有再退回 write_file 的相对 ap(由 sessionId 兜底解析)。
        const tracked = state.artifacts.find(function (a) {
          return normalizedPath(a.path) === normalizedPath(ap) && isAbsPath(a.path);
        }) || state.artifacts.find(function (a) {
          return basename(a.path) === _apbn && isAbsPath(a.path);
        });
        const cardPath = (tracked && tracked.path) || ap;
        if (prev) {
          // A user re-request after the previous card returns null and still
          // receives a fresh visible card.
          const refreshed = updatePresentedArtifact({ type: "artifact_card", path: cardPath, title: prev.title, description: prev.description, time: timeStr(), sessionId: sid });
          if (!refreshed) addChatItem({ type: "artifact_card", path: cardPath, title: prev.title, description: prev.description, time: timeStr(), sessionId: sid });
        } else {
          addChatItem({ type: "artifact_card", path: cardPath, title: basename(ap), description: "", time: timeStr(), sessionId: sid });
        }
      });
      state.turnDirtyArtifacts = [];
      state.turnPresentedArtifacts = [];
      finalizeStreamingReasoning();
      // Finalize streaming bubble
      const streamItem = state.chatItems.find(function (it) { return it.id === context.currentStreamId; });
      if (streamItem) streamItem.streaming = false;
      // Remove empty assistant bubbles
      state.chatItems = state.chatItems.filter(function (it) {
        return !(it.type === "assistant" && !it.html);
      });
      state.busy = false;
      stopThinking();
      context.currentStreamText = "";
      context.currentStreamId = 0;
    });
    if (requiresAuthorityReconcile && doneBuffer && !completedLocalTurn) {
      let finalAssistantMessage = null;
      for (let doneMessageIndex = doneBuffer.messages.length - 1; doneMessageIndex >= 0; doneMessageIndex--) {
        if (doneBuffer.messages[doneMessageIndex] && doneBuffer.messages[doneMessageIndex].role === "assistant") {
          finalAssistantMessage = doneBuffer.messages[doneMessageIndex];
          break;
        }
      }
      doneBuffer.remoteExpectedAssistantKey = finalAssistantMessage
        ? hydratedMessageKey(finalAssistantMessage, isScheduledRunSession(sid))
        : "";
      if (doneBuffer.localTurnOwned) doneBuffer.deferredRemoteUserEvent = null;
      doneBuffer.localTurnOwned = false;
      doneBuffer.remoteTurnActive = true;
      doneBuffer.remoteTerminalSeen = true;
      doneBuffer.busy = false;
      if (sid === state.activeSessionId) saveWorkingSetTo(doneBuffer);
    } else if (completedLocalTurn || !requiresAuthorityReconcile) {
      // The desktop owns this turn and Rust has already persisted its terminal
      // transcript before emitting chat:done. Do not convert a completed local
      // turn into a remote authority gate: a best-effort readback failure must
      // never block the user's next local message. Scheduled-run sessions skip
      // transcript reconciliation entirely (Rust owns the durable transcript),
      // so the same full release applies: markRemoteTurn may have armed the
      // remote-authority gate during the streamed turn, and a stale gate would
      // send flushQueued into reconcileRemoteTurn, whose write-ownership
      // busy check then deadlocks the queued follow-up forever.
      doneBuffer.deferredRemoteUserEvent = null;
      doneBuffer.localTurnOwned = false;
      doneBuffer.remoteTurnActive = false;
      doneBuffer.remoteTerminalSeen = false;
      doneBuffer.remoteBaselineMessageCount = null;
      doneBuffer.remoteBaselineTrusted = false;
      doneBuffer.remoteExpectedAssistantKey = "";
      doneBuffer.remoteCommittedRevision = "";
      doneBuffer.busy = false;
      if (sid === state.activeSessionId) saveWorkingSetTo(doneBuffer);
    }
    notify();
    refreshAuthoritativeTurnTimeline(sid);
    // 异步收尾(按 sid 路由,active/后台通用)
    (async function () {
      await persistMessagesFor(sid);
      const reconciled = requiresAuthorityReconcile && !completedLocalTurn
        ? await reconcileRemoteTurn(sid)
        : true;
      if (reconciled) await persistMessagesFor(sid);
      await refreshHistoryList();
      if (!reconciled) {
        recordAuthoritySyncDiagnostic("authority_sync_notice_shown", Object.assign({
          notice: "desktop_done_sync_pending",
        }, authoritySyncBufferSnapshot(sid, doneBuffer)));
        runSyncOnSession(sid, function () {
          addAuthoritySyncNotice(bt("desktopDoneSyncPending"));
        });
      }
      notify();
      // 排队式:本轮跑完,若该 session 不忙且有待发消息 → 自动发下一条
      // Round-33 review M1 (family): the entry arm parks the head before
      // rethrowing a subscriber exception; as the tail of a detached async
      // IIFE that throw would surface as an unhandled rejection. The parked
      // head waits for the next trigger.
      if (reconciled) {
        try {
          flushQueued(sid);
        } catch {
          /* head parked by the entry arm; next trigger re-drives */
        }
      }
    })();
  });

  listen("chat:usage", function (e) { onSessionEvent(e, function () { handleChatUsageEvent(e); }); });

  listen("chat:compaction", function (e) {
    // r40 M1 (PR): the real activity ownership must be captured BEFORE
    // entering onSessionEvent - runSyncOnSession temporarily rewrites
    // state.activeSessionId to the event's sid for background sessions
    // (restored in finally), so anything read inside the handler is always
    // the swapped-in value. The r39 first version classified inside the
    // handler: background compactions always took the active arm, yanking a
    // user who was reading or typing into the just-compacted background
    // session (the foreground-steal regression) while the "background arm"
    // became dead code. This captured value is true if and only if the
    // compacted session was the foreground session at dispatch time (events
    // without a sid do no resync; they only hang the notice).
    const compactionSid = e.payload && e.payload.session_id;
    const prePhase = e.payload && e.payload.phase;
    const preBefore = Number(e.payload && e.payload.messages_before);
    const preAfter = Number(e.payload && e.payload.messages_after);
    const compactionOuterActive =
      !!compactionSid && compactionSid === state.activeSessionId;
    // r41 minor 1: the cache invalidation must likewise run BEFORE the
    // swap-in domain - invalidateSessionBuffer's active leg (clearing the
    // live working-set array references) misfires for a background sid
    // inside the swap-in domain: after state.messages/chatItems are cleared
    // they lose touch with the working-set objects, the following
    // addSystemItem pushes into the detached arrays, and finally persists the
    // detached content into orphan objects with nowhere to render. The
    // pre-swap invalidation makes both legs route naturally: the active
    // session clears the live projection + stashes the draft, a background
    // session deletes the cache + stashes the draft. The shrink verdict is
    // computed here too (the payload is available verbatim); the handler
    // only consumes the results.
    const compactionShrank = prePhase === "done" &&
      (!Number.isFinite(preBefore) || !Number.isFinite(preAfter) || preBefore !== preAfter);
    const compactionResync = compactionShrank && !!compactionSid &&
      typeof invalidateSessionBuffer === "function" &&
      (compactionOuterActive ? typeof switchToSessionInternal === "function" : true);
    // r46 MAJOR-3: refuseWhenBusy feeds the compaction arm - when
    // busy/queued (a queued follow-up waits to be sent) is present the
    // invalidation is refused and the cache is deliberately kept (the queued
    // messages and busy state are untouched by the compaction window), and
    // the foreground arm's forced reload is skipped with it (the reload's
    // working-set save/replace would wipe queued/busy, exactly bypassing the
    // refusal). On refusal the reconciliation gate keeps honestly hiding the
    // entries; the notice still mounts (the cache is intact, so the mount
    // lands correctly).
    const compactionInvalidated =
      compactionResync && invalidateSessionBuffer(compactionSid, { refuseWhenBusy: true }) !== false;
    onSessionEvent(e, function () {
      // r44 integration (main's #834 union, extracted into the shared
      // handler by #889): the compaction handler body lives in the shared
      // module (bridge-shared-helpers); the PR's pre-swap capture and
      // invalidation plus the foreground force-durable-reload arm are
      // injected via hooks - without hooks the shared handler keeps main's
      // semantics (zero change for the web/test callers).
      const compactionHooks = compactionInvalidated ? {
        // r39 M1: after a real shrink (the cache was already invalidated
        // before the swap-in) the foreground session immediately force-reloads
        // from disk: the timeline rebuilds from the post-shrink transcript,
        // ordinals realign with the ledger count, and the chips render again.
        // The done notice attaches after the reload completes (a durable load
        // rebuilds the whole timeline; mounting first would be swallowed).
        // r42 minor 9: boolean contract (true on success, false on failure,
        // never rejects) - a failed or superseded reload still runs then(),
        // so the gate attaches the notice only when the reload actually
        // succeeded. A background shrink (already invalidated) mounts the
        // notice as usual - r41 minor 1, stated honestly: a mount inside the
        // swap-in domain is best-effort for background sessions (a stub
        // buffer's notice is not picked up by the switch fast path and
        // disappears once the durable load lands); the background user's
        // source of truth is the persisted timeline after switching back.
        doneNotice: function () {
          if (compactionOuterActive && typeof switchToSessionInternal === "function") {
            Promise.resolve(switchToSessionInternal(compactionSid, true, "compaction", { forceDurableLoad: true }))
              .then(function (reloaded) {
                if (reloaded === true) {
                  addSystemItem(bt("compactDone") + (e.payload && e.payload.auto ? bt("compactAuto") : "") + " " + (e.payload && e.payload.message || ""));
                }
              })
              .catch(function () {});
          } else {
            addSystemItem(bt("compactDone") + (e.payload && e.payload.auto ? bt("compactAuto") : "") + " " + (e.payload && e.payload.message || ""));
          }
        },
      } : undefined;
      handleChatCompactionEvent(e, compactionHooks);
    });
  });

  // Sub-agent tool gates happen inside the foundation and do not produce an
  // approval card. Project the final allow/deny decision into the visible
  // timeline so users can audit why a delegated tool did or did not run.
  listen("chat:tool_gate_decision", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    const decision = String(p.decision || "unavailable");
    const decisionLabel = decision === "allowed"
      ? bt("toolGateAllowed")
      : decision === "denied"
        ? bt("toolGateDenied")
        : bt("toolGateUnavailable");
    let text = bt("toolGateDecision") + ": " + (p.tool_name ? String(p.tool_name) + " — " : "") + decisionLabel;
    if (p.agent_id) text += " · " + bt("toolGateAgent") + " " + String(p.agent_id);
    if (p.risk) text += " · " + bt("toolGateRisk") + " " + String(p.risk);
    if (p.reason) text += " · " + String(p.reason);
    addSystemItem(text, {
      toolGateDecision: true,
      toolId: String(p.tool_id || ""),
      toolName: String(p.tool_name || ""),
      agentId: String(p.agent_id || ""),
      decision,
      reason: String(p.reason || ""),
      risk: String(p.risk || ""),
    });
  }); });

  // ── tri-mode approval surface (plan/auto/yolo + ask-on-guardrail) ──────────────
  // Approval cards work like user_input: never in messages.json; the card pops via the
  // chat:approval_required event plus a get_pending_approvals replay on session switch
  // (sessions.js). Idempotent dedup by approvalId (the same shape scan as hasChatItemForTool):
  // the backend registry replaces the same approval in place, and event replay must not produce duplicate cards.
  function hasChatItemForApproval(approvalId) {
    return !!approvalId && state.chatItems.some(function (item) {
      return item && item.type === "approval" && item.approvalId === approvalId;
    });
  }
  // Approval replay tombstones (review P2): while a get_pending_approvals snapshot is in its
  // await, the same approval may already have settled from another surface — the live
  // chat:approval_resolved arrives first with no card to settle (snapshot in flight / background
  // working set not yet replayed), and the stale snapshot's return would re-insert it as an active card.
  // When a resolved lands empty the id goes into this session's tombstone; approval_required insertion and sessions.js's replay check the same key, so a late cross-await snapshot no longer resurrects decided approvals.
  // Key includes the sid: approval ids are engine-assigned, never assumed
  // globally unique. Cap = 512 oldest-first eviction. Dropping beyond the
  // cap is safe because a tombstone only serves the in-flight snapshot
  // window and the backend registry no longer re-presents the id — EXCEPT
  // for tombstones created inside that window (reviewer P3): a
  // get_pending_approvals snapshot issued on session switch may still
  // contain a just-resolved approval whose tombstone is the only evidence
  // blocking the late snapshot return; enough unrelated resolutions (absent
  // card + nonterminal target turn, where the terminal-seq fence does not
  // apply) can evict it before the return and resurrect a decided approval
  // as an actionable card the backend never reauthorizes. Tombstones created
  // while a snapshot is in flight are therefore pinned (sessions.js maintains
  // the approvalReplayInFlight counter at snapshot issue/return and releases
  // approvalReplayPinnedTombstones per sid when the window closes); eviction
  // skips pinned entries, and the map may temporarily exceed the cap when
  // every entry is pinned — the excess is reclaimed at window close
  // (sessions.js trims the oldest unpinned entries back to the cap once the
  // pins are released; the single-evict insert below alone would never
  // shrink an oversized map back down).
  function approvalTombstoneMap() {
    if (!state.approvalReplayTombstones) state.approvalReplayTombstones = new Map();
    return state.approvalReplayTombstones;
  }
  function tombstoneApproval(sid, approvalId) {
    const map = approvalTombstoneMap();
    const key = String(sid) + "\u0000" + String(approvalId);
    const inFlight = (state.approvalReplayInFlight && state.approvalReplayInFlight.get(String(sid))) || 0;
    if (inFlight > 0) {
      if (!state.approvalReplayPinnedTombstones) state.approvalReplayPinnedTombstones = new Set();
      state.approvalReplayPinnedTombstones.add(key);
    }
    if (map.size >= 512) {
      for (const oldest of map.keys()) {
        if (state.approvalReplayPinnedTombstones && state.approvalReplayPinnedTombstones.has(oldest)) continue;
        map.delete(oldest);
        break;
      }
    }
    map.set(key, true);
  }
  function approvalIsTombstoned(sid, approvalId) {
    return !!approvalId && approvalTombstoneMap().has(String(sid) + "\u0000" + String(approvalId));
  }
  listen("chat:approval_required", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    const approvalId = String(p.approval_id || "");
    if (!approvalId) return;
    if (hasChatItemForApproval(approvalId)) return;
    if (approvalIsTombstoned(p.session_id, approvalId)) return;
    addChatItem({
      type: "approval",
      approvalId,
      toolName: String(p.tool_name || ""),
      description: String(p.description || ""),
      intentSummary: p.intent_summary == null ? "" : String(p.intent_summary),
      input: p.input === undefined ? null : p.input,
      forcePrompt: !!p.force_prompt,
      resolved: false,
      cardState: "active",
      submitting: false,
      statusLabel: "",
      time: timeStr(),
    });
    notify();
  }); });

  // Approval-decision convergence broadcast (tri-mode M5): the decision may come from a second
  // window or a remote surface; once the backend's decide_approval settles it broadcasts the terminal
  // state, and this surface's undecided same-id card settles in place. Applies to undecided cards only
  // (idempotent): the initiator's optimistic terminal state and the terminal sweep's cancelled must not
  // be overwritten by the echo. The payload carries no tool input (pinned at the backend payload
  // construction site). Unknown/missing decision values are no-op (fail-neutral): a malformed payload must not map the card to "allowed" — leave it undecided for the authoritative echo / terminal sweep.
  // decision "unknown" (host P2) is the backend's authoritative unknown-
  // outcome disposition (ack + settle windows expired, registry entry
  // dropped): the card moves to the non-decidable "unknown" state
  // (resolved stays false - a late authoritative resolution event still
  // reconciles it in place, and the turn-terminal sweep takes over
  // otherwise), so the button face stops inviting a re-decision on a
  // possibly-consumed approval. Any other unknown value stays a malformed
  // no-op.
  listen("chat:approval_resolved", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    const approvalId = String(p.approval_id || "");
    if (!approvalId) return;
    const decision = String(p.decision || "");
    if (!["deny", "allow", "allow_for_session", "unknown"].includes(decision)) return;
    let changed = false;
    state.chatItems.forEach(function (item) {
      if (item && item.type === "approval" && item.approvalId === approvalId && !item.resolved) {
        item.submitting = false;
        if (decision === "unknown") {
          item.cardState = "unknown";
        } else {
          item.resolved = true;
          item.cardState = decision === "deny" ? "denied"
            : decision === "allow_for_session" ? "allowed_session" : "allowed";
        }
        item.statusLabel = "";
        changed = true;
      }
    });
    // No undecided card to settle: the decision came from another surface inside the snapshot's
    // in-flight window. Leave a tombstone — the in-flight snapshot's return must not re-insert
    // this decided approval as an active card. A malformed payload missing session_id is a no-op
    // (round-13 review: an undefined key can never match the replay path's sid key; the tombstone entry would be dead anyway).
    if (!changed && p.session_id) tombstoneApproval(p.session_id, approvalId);
    if (changed) notify();
  }); });

  // Guardrail hard deny (no card): reason is a stable English key (the backend's
  // ApprovalDenyReason::reason_key); the frontend maps localized copy per key; unknown keys pass through verbatim for auditability.
  listen("chat:guardrail_denied", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    const reason = String(p.reason || "");
    const reasonText = reason === "session_denied" ? bt("toolGuardrailDeniedSessionDenied")
      : reason === "plan_mode" ? bt("toolGuardrailDeniedPlan")
      : reason === "guardrail_ask_off" ? bt("toolGuardrailDeniedAskOff")
      : reason;
    const text = bt("toolGuardrailDenied") + ": " + (p.tool_name ? String(p.tool_name) + " — " : "") + reasonText;
    addSystemItem(text, {
      guardrailDenied: true,
      toolName: String(p.tool_name || ""),
      reason,
    });
  }); });

  // Authoritative mode broadcast (fired by both local and remote switches): written back
  // through the unified convergence point (epoch protection invalidates in-flight stale
  // syncModeState reads). The payload only carries mode/ask_on_guardrail; applyAuthoritativeModeState keeps the current multiAgent value.
  listen("chat:mode_changed", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    if (!p.session_id) return;
    applyAuthoritativeModeState(String(p.session_id), p);
    notify();
  }); });

  // ── request_user_input：渲染选择卡片（不进 messages.json）─────────
  // payload: { id: tool_call_id, questions: [{header, id, question, options:[{label, description}]}] }
  listen("chat:user_input_required", function (e) { onSessionEvent(e, function () {
    const p = e.payload || {};
    if (hasChatItemForTool("user_input", p.id)) return;
    const questions = p.questions || [];
    if (!Array.isArray(questions) || questions.length === 0) return;
    addChatItem({
      type: "user_input", toolCallId: p.id, questions,
      resolved: false, cardState: "active", time: timeStr(),
    });
    notify();
  }); });

  // 可恢复的瞬态错误（SSE idle timeout / 瞬态工具失败）：turn 没结束，引擎会 retry，
  // 绝不 setBusy(false)，只飘一条 ⚠️ 提示。
  listen("chat:transient_error", function (e) {
    const childRecovery = !!e.payload?.model_recovery?.agent_id;
    onSessionEvent(e, function () {
      if (!childRecovery && e.payload?.session_id) turnUsageDirty[e.payload.session_id] = true; // 重试轮 usage 含重发请求
      const error = e.payload && e.payload.error;
      refreshEffectiveModelConfigAfterAuthError(error);
      if (error) {
        const messages = bridgeMessages();
        const addedModelServiceNotice = typeof messages.addModelServiceErrorNotice === "function" &&
          messages.addModelServiceErrorNotice(e.payload || {}, state, addSystemItem, false);
        if (!addedModelServiceNotice) {
          const displayError = typeof messages.redactRawError === "function"
            ? messages.redactRawError(error, state)
            : error;
          const notice = "⚠️ " + displayError;
          const duplicate = state.chatItems.some(function (item) {
            return item && item.turnErrorNotice && item.text === notice;
          });
          if (!duplicate) addSystemItem(notice, { turnErrorNotice: true });
        }
      }

      if (e.payload && e.payload.model_recovery) notify();
    }, { presentationOnly: childRecovery });
  });

  // File watcher 推送的产物事件：session workspace 下新文件/修改/删除。
  // 路由到对应 session 的产物列表(后台 session 的产物也跟踪)。
  listen("artifact:disk", function (e) {
    const p = e.payload || {};
    if (!p.path) return;
    onSessionEvent(e, function () {
      noteArtifactChange(p.path, p.event || "modified", p.session_id || state.activeSessionId || "");
      if (p.event === "removed") { untrackArtifact(p.path); return; }
      // 面板只收成品:成品型扩展名 或 present_artifact 过的;中间 / infra / 目录不进面板
      // (file_watcher 递归会推 tmp/ _state/ 等子目录与 infra 文件 → 此处兜住)。
      if (isDeliverable(p.path) || findPresentedArtifact(p.path)) trackArtifact(p.path);
    });
  });

  // 远程 mobile 改工具开关 → Rust emit remote_control:tools_changed → 这里桥接到
  // 桌面前端监听的 DOM CustomEvent 'pinvou:tools-changed'(tool-events.js / 类似入口),
  // 让 chip 上的工具开关计数立即同步。
  listen("remote_control:tools_changed", function () {
    try { window.PinvouToolStoreEvents.notifyComposerToolsChanged(); } catch { /* DOM event dispatch failure only affects the count refresh */ }
  });

  // 远程 mobile 挂载/摘挂 KB → Rust emit remote_control:kb_mount_changed → 这里同步
  // 桌面前端多知识库状态(由 ChatView 渲染 KB 指示器)。否则 mobile 切了 KB,
  // 桌面端 chip 仍显旧状态直到用户切 session 强制重读。
  // 新 payload 带 collections；collection_id 保留给旧远程端兼容。
  // 只处理当前 active session 的变更(其他 session 的挂载不影响当前视图)。
  let kbMountSyncGeneration = 0;
function normalizeMountedCollections(value) { return pinvouSharedtauriChatEvents().normalizeMountedCollections(value); }
  function normalizeMountedRemoteCollections(value) {
    if (!Array.isArray(value)) return [];
    const seen = Object.create(null);
    return value.map(function (entry) {
      if (!entry || typeof entry !== "object") return null;
      const serverId = entry.serverId == null ? entry.server_id : entry.serverId;
      const collectionId = entry.collectionId == null ? entry.collection_id : entry.collectionId;
      if (!serverId || collectionId == null) return null;
      const key = String(serverId) + ":" + String(collectionId);
      if (seen[key]) return null;
      seen[key] = true;
      return { serverId, collectionId, enabled: entry.enabled !== false };
    }).filter(Boolean);
  }
  listen("remote_control:kb_mount_changed", function (e) {
    const p = e && e.payload;
    if (!p || !state.activeSessionId) return;
    if (p.session_id !== state.activeSessionId) return;
    const sessionId = p.session_id;
    const generation = ++kbMountSyncGeneration;
    const payloadMounted = Array.isArray(p.collections)
      ? normalizeMountedCollections(p.collections)
      : (p.collection_id == null ? [] : [{ collectionId: p.collection_id, enabled: true }]);
    function normalizeSnapshot(value) {
      if (value && !Array.isArray(value) && Array.isArray(value.collections)) {
        return { revision: Number(value.revision || 0), collections: value.collections };
      }
      return { revision: 0, collections: Array.isArray(value) ? value : payloadMounted };
    }
    function commit(value) {
      if (generation !== kbMountSyncGeneration || state.activeSessionId !== sessionId) return;
      const snapshot = normalizeSnapshot(value);
      if (snapshot.revision < Number(state.mountedCollectionsRevision || 0)) return;
      const mounted = normalizeMountedCollections(snapshot.collections);
      state.mountedCollections = mounted;
      state.mountedCollectionsRevision = snapshot.revision;
      const firstEnabled = mounted.find(function (entry) { return entry.enabled; });
      state.mountedCollection = firstEnabled ? firstEnabled.collectionId : null;
      notify();
    }
    function commitRemote(value) {
      if (generation !== kbMountSyncGeneration || state.activeSessionId !== sessionId) return;
      if (!Array.isArray(value)) return;
      state.mountedRemoteCollections = normalizeMountedRemoteCollections(value);
      notify();
    }
    const payloadRemote = Array.isArray(p.remote_collections)
      ? p.remote_collections
      : (Array.isArray(p.remoteCollections) ? p.remoteCollections : null);
    if (payloadRemote) {
      // Collection deletion carries the post-cascade list, so the composer drops its chip
      // synchronously instead of waiting for another IPC round trip.
      commitRemote(payloadRemote);
    } else {
      // Older producers omit remote mounts. Re-read the session fact source so this shared event
      // still converges both local and remote mount state.
      invoke("session_mounted_remote_collections", { sessionId })
        .then(function (collections) { commitRemote(collections); })
        .catch(function () {});
    }
    // 事件可能由并发命令乱序发出；重新读取后端事实源，并以 generation 防止旧请求晚回覆盖。
    invoke("session_mounted_collections_snapshot", { sessionId })
      .then(function (snapshot) { commit(snapshot); })
      .catch(function () {
        commit({ revision: Number(p.revision || 0), collections: payloadMounted });
      });
  });

  // 本地语音识别依赖安装进度（模型下载 / ffmpeg 安装）
  listen("voice_asr:progress", function (e) {
    const p = e && e.payload;
    if (!p) return;
    state.voiceAsrSetup = Object.assign({}, state.voiceAsrSetup, { progress: p });
    notify();
  });

  // 知识库 embedding 模型下载进度（download → verify → prepare → done）
  listen("kb_model:progress", function (e) {
    const p = e && e.payload;
    if (!p) return;
    state.kbModelSetup = Object.assign({}, state.kbModelSetup, { progress: p });
    notify();
  });

  // chat:plan_snapshot —— update_plan/checklist_write 后实时更新进度，与 plan_ready 解耦
  // （payload 处理体统一在 shared/bridge-shared-helpers.js，web 车道同段逐字一致）
  listen("chat:plan_snapshot", function (e) { onSessionEvent(e, function () { handleChatPlanSnapshotEvent(e); }); });

  // chat:plan_ready —— 底座式:Plan 模式调过 update_plan 即弹方案卡(快照非空)
  listen("chat:plan_ready", function (e) { onSessionEvent(e, function () { handleChatPlanReadyEvent(e); }); });

  listen("chat:plan_resolved", function (e) { handleChatPlanResolvedEvent(e); });

    // Called from bridge.js on session buffer eviction/deletion: the
    // approval-replay terminal-seq entry dies with the buffer (the fence
    // only guards a LIVE session's replay; keeping deleted/evicted entries
    // was the one map the purge sweep missed — round-8 L7-3).
    //
    // Review 5764675531 (P2): reclaiming must not reset the fence generation
    // while a replay window is open. If the sid is evicted mid-window and the
    // entry dies here, a session reopen re-arms the fence at the default 0 —
    // so a snapshot issued BEFORE the terminal bump (captured fence 0)
    // returns after the bump and passes the 0 == 0 check, re-inserting a
    // decided approval as an active card. Defer instead (same cross-module
    // shared-state convention as approvalReplayInFlight): sessions.js drops
    // the entry when the last window for this sid closes (flush in
    // replayPendingApprovals' finally); with no window open the direct
    // delete keeps the round-8 L7-3 hygiene unchanged.
    // Terminal-generation fence bump + 512-cap eviction (review P3 / 5812242993): this session's
    // approval replay generation advances at turn terminal — a get_pending_approvals snapshot
    // issued before the terminal sees the changed generation on return and is invalidated as a
    // whole batch, so it cannot re-insert engine-side dead approvals as active cards
    // (consumed by sessions.js). Cap like the tombstone maps (512,
    // oldest-insertion evicted): the seq map is pure staleness bookkeeping —
    // an evicted session simply re-arms its replay window at 0 on the next
    // done, which is the same fresh-lane state a restart would produce
    // (round-8 L7-3: unbounded growth across app lifetime for sessions that
    // never purge). Sids with an in-flight snapshot are skipped (same treatment as the web
    // lane's bumpWebApprovalReplayTerminalSeq): if evicted inside the in-flight window, a session
    // reopen re-arms the generation to 0, and a pre-terminal snapshot (captured 0) would pass the
    // fence on return via 0==0, resurrecting a decided approval as an active card. Eviction takes the oldest non-in-flight entry; when all are in flight, eviction is skipped this round (the cap is
    // briefly exceeded, fail-safe direction: one extra late notice is lost), and the next terminal resumes.
    function bumpApprovalReplayTerminalSeq(sid) {
      if (!state.approvalReplayTerminalSeq) {
        state.approvalReplayTerminalSeq = new Map();
      }
      const approvalSeqMap = state.approvalReplayTerminalSeq;
      approvalSeqMap.set(String(sid), (approvalSeqMap.get(String(sid)) || 0) + 1);
      if (approvalSeqMap.size > 512) {
        for (const candidate of approvalSeqMap.keys()) {
          if (state.approvalReplayInFlight &&
              (state.approvalReplayInFlight.get(candidate) || 0) > 0) continue;
          approvalSeqMap.delete(candidate);
          break;
        }
      }
    }
    function purgeApprovalReplayTerminalSeq(sid) {
      const key = String(sid);
      if (state.approvalReplayInFlight && (state.approvalReplayInFlight.get(key) || 0) > 0) {
        if (!state.approvalReplayTerminalSeqPurgePending) {
          state.approvalReplayTerminalSeqPurgePending = new Set();
        }
        state.approvalReplayTerminalSeqPurgePending.add(key);
        return;
      }
      if (state.approvalReplayTerminalSeq) {
        state.approvalReplayTerminalSeq.delete(key);
      }
    }
    return {
      authoritativeTimelineMissesKnownCompletion,
      refreshAuthoritativeTurnTimeline,
      // Called from bridge.js on session buffer eviction/deletion to cancel
      // the pending trailing edge for that sid
      cancelStreamRenderTimers,
      refreshActiveStreamRender,
      purgeApprovalReplayTerminalSeq,
    };
  };
})();
