(function () {
  // biome-ignore lint/suspicious/noRedundantUseStrict: verbatim classic-script artifact; strict mode is part of the payload
  "use strict";

  // biome-ignore lint/suspicious/noAssignInExpressions: registry bootstrap of the verbatim payload; splitting statements would diverge from the artifact
  const registry = window.__PINVOU_TAURI_BRIDGE_FEATURES__ = window.__PINVOU_TAURI_BRIDGE_FEATURES__ || {};
  registry.chat = function (context) {let pinvouSharedtauriChatCache = null;
function pinvouSharedtauriChat() {
  if (!pinvouSharedtauriChatCache) pinvouSharedtauriChatCache = window.PinvouBridgeShared.create("tauriChat", { state, sessionStates, addChatItem, notify, bt, sendMessage, invoke, pendingAssistantBlocks: { get value() { return context.pendingAssistantBlocks; }, set value(v) { context.pendingAssistantBlocks = v; } }, flushPendingTextBlock, autoCreateScheduledTaskDraft, runSyncOnSession, ensureSessionBufferLoaded, getBuffer, touchSessionBuffer, recordAuthoritySyncDiagnostic, reconcileRemoteTurn, doSendFor, flushQueued, itemIdSeq: { get value() { return context.itemIdSeq; }, set value(v) { context.itemIdSeq = v; } } });
  return pinvouSharedtauriChatCache;
}


    const state = context.state;
    const invoke = context.invoke;
    const notify = context.notify;
    const TAURI = context.TAURI;
    const sessionStates = context.sessionStates;
    // Lazy accessor to the voice feature (chat is installed before voice in
    // bridge.js, so the reference is resolved lazily on first call).
    const voice = context.voice || function () { return {}; };
    const turnUsageDirty = context.turnUsageDirty;
    const safeConsoleInfo = context.safeConsoleInfo;
    const recordAuthoritySyncDiagnostic = context.recordAuthoritySyncDiagnostic || function () {};
    const authoritySyncBufferSnapshot = context.authoritySyncBufferSnapshot || function () { return {}; };
    const bt = context.bt;
    const runSyncOnSession = context.runSyncOnSession;
    const startThinking = context.startThinking;
    const stopThinking = context.stopThinking;
    const ensureSessionBufferLoaded = context.ensureSessionBufferLoaded;
    const ensureSession = context.ensureSession;
    const getBuffer = context.getBuffer;
    const touchSessionBuffer = context.touchSessionBuffer;
    const recordPinvouSceneForMessage = context.recordPinvouSceneForMessage || function () {};
    const recordSteeredMessages = context.recordSteeredMessages || function () {};
    const reconcileRemoteTurn = context.reconcileRemoteTurn;
    const markRemoteTurn = context.markRemoteTurn;
    const adoptManagedAttachments = context.adoptManagedAttachments || function () { return Promise.resolve(); };
    const discardManagedAttachment = context.discardManagedAttachment || function () { return Promise.resolve(); };
    const userMessageDisplayText = context.userMessageDisplayText;
    const autoCreateScheduledTaskDraft = context.autoCreateScheduledTaskDraft;

  // Composer 草稿是纯前端短期状态：写入时不 notify，避免每次按键都克隆
  // 整个 chat slice 并触发 App 重渲染。会话切换本身会 notify，ChatView 会在
  // activeSessionId 变化后主动读取目标 working set 的草稿。
function setComposerDraft(value) { return pinvouSharedtauriChat().setComposerDraft(value); }

  // Composer restores (steer-failure, session-switch mid-send, materialize
  // abort) strip the injection block on restore; one shared implementation in
  // bridge-shared-helpers.js now serves both platform lanes (round-8 minor 10).
  function stripMentionBlockForComposerRestore(text) { return pinvouSharedtauriChat().stripMentionBlockForComposerRestore(text); }

  // Single observable, session-scoped path for restoring dropped/failed steer
  // text (self-review P0 + re-review #1) and send text abandoned by a session
  // switch mid-send (issue #406). A bare setComposerDraft is invisible
  // (the composer is React-local state that only re-reads the store on
  // [activeSessionId, draftEpoch]), so with two dropped chips the first text
  // went store-only and the second chip's prefill write-through destroyed it.
  // Active session: append at the store level with a "\n" separator (immune to
  // same-tick batching) and bump draftEpoch so the existing draft-restore
  // effect re-reads the accumulated draft; ChatView itself stays unchanged.
  // Background session: write the session buffer only — setComposerDraft
  // targets the active working set and would leak background text into the
  // active draft. Must be called outside runSyncOnSession(sid): inside it,
  // state.activeSessionId is temporarily sid even for background sessions.
  // Returns whether anything went back: a refs-only message strips to ""
  // (nothing recoverable to hand back), an attachment-only chip has no text,
  // and a missing background buffer restores nothing — in all of them the
  // caller's notice must not claim a restoration that did not happen.
  function restoreSteerText(sid, text) {
    const value = stripMentionBlockForComposerRestore(text);
    if (!sid || !value) return false;
    if (sid === state.activeSessionId) {
      const current = String(state.composerDraft || "");
      setComposerDraft(current ? current + "\n" + value : value);
      state.draftEpoch = (state.draftEpoch || 0) + 1;
      // Round-34 review (steer containment, M1 family): the draft is already
      // written when this fires — a subscriber exception must not escape the
      // recovery/settlement caller. The steer failure callback would reject
      // the handle whose contract is never to reject, and the sendMessage
      // restore leg would double-restore through its own catch. Render
      // converges on the next notify.
      try {
        notify();
      } catch {
        /* restored draft renders on the next notify */
      }
      return true;
    }
    const buffer = sessionStates[sid];
    if (!buffer) return false;
    const current = String(buffer.composerDraft || "");
    buffer.composerDraft = current ? current + "\n" + value : value;
    return true;
  }

  function reportUnsentDraftLimit() {
    try {
      addSystemItem(bt("unsentDraftLimitReached"), { turnErrorNotice: true });
      notify();
    } catch {
      // The refusal is already determined; a subscriber cannot admit it.
    }
  }

  function reserveUnsentDraft(text, originSessionId = state.activeSessionId || null) {
    const token = window.PinvouBridgeShared.reserveUnsentDraft(state, text, originSessionId);
    if (token === false) reportUnsentDraftLimit();
    return token;
  }

  function releaseUnsentDraft(token) {
    window.PinvouBridgeShared.releaseUnsentDraft(state, token);
  }

  function retainUnsentDraft(text, token, raw = false) {
    const body = raw ? text : stripMentionBlockForComposerRestore(text);
    const retained = window.PinvouBridgeShared.retainUnsentDraft(state, body, notify, token);
    if (body && !retained) reportUnsentDraftLimit();
    return retained;
  }

  function retainComposerUnsentDraft(text, options) {
    const raw = options?.unsentDraftText;
    return retainUnsentDraft(raw ?? text, options?.unsentDraftReservation, raw !== undefined);
  }

  function takeUnsentDraft(id, destination) {
    return window.PinvouBridgeShared.takeUnsentDraft(state, id, notify, destination, setComposerDraft);
  }

  // Retained recovery for a task draft whose send was abandoned mid-await:
  // when the user moved on to another session (or the session creation
  // failed), the text cannot go into the unrelated active composer, so it is
  // kept in this single in-memory slot. Returning to the draft consumes it
  // once (append-only); the slot is not keyed by draft identity — the next
  // draft return is the one chance to hand the text back before it is lost.
  const pendingTaskDraftRecovery = { buffer: null };
  function readComposerDraftWithRecovery() {
    // Consumed once on returning to the draft, never while an unrelated
    // session is open. No epoch gate: re-entering the draft always allocates
    // a new epoch (enterDraft increments unconditionally), so an epoch match
    // could never fire and the retained text would be silently dropped.
    if (pendingTaskDraftRecovery.buffer && !state.activeSessionId) {
      state.composerDraft = [state.composerDraft, pendingTaskDraftRecovery.buffer.text].filter(Boolean).join("\n");
      // The text is visibly back in the live draft: the voice association
      // follows it, or a manual retry would be orphaned in the dead
      // recording-time epoch.
      if (pendingTaskDraftRecovery.buffer.operationId) {
        voice().rebindVoiceOperationToDraft(pendingTaskDraftRecovery.buffer.operationId, state.draftEpoch);
      }
      pendingTaskDraftRecovery.buffer = null;
    }
    return String(state.composerDraft || "");
  }

  // Settles the voice operation of a dispatched send: acceptance ends the
  // operation (the next recording sweeps it). A false/"restored" return keeps
  // the retryable association and is settled by the ChatView funnel and
  // restoreTaskDraft instead.
  function settleAcceptedVoiceSubmission(meta, sessionId) {
    const operationId = meta && meta.voiceOperationId;
    if (operationId) voice().completeVoiceSubmission(operationId, sessionId || null, true);
  }

  // Scoped task-draft restore: resolves by the original ownership (session,
  // created-but-abandoned session, or the operation's voice binding), never
  // into the unrelated active session. A proven same-draft rollback (see
  // sessions.js ensureSession) rebinds the voice association so a manual
  // retry keeps it. Returns whether the restore landed — round-23 asto
  // minor 1: restoreSteerText's own verdict must be honored (a created
  // session whose background buffer was evicted/purged mid-create restores
  // nothing); reporting success anyway made the caller skip its own recovery
  // and the text was gone.
  function restoreTaskDraft(text, owner) {
    if (!owner || owner.restored) return false;
    if (owner.operationId && owner.rollbackFromDraftEpoch !== undefined) {
      voice().rebindVoiceDraftAfterRollback(owner.operationId, owner.rollbackFromDraftEpoch, owner.draftEpoch);
    }
    const sid = owner.sessionId || owner.createdSessionId
      || (owner.operationId && voice().voiceOperationSessionId(owner.operationId));
    // Every restore branch settles the submission (un-park + consume a
    // queued dismiss); without it a rejected send would leave the operation
    // parked forever and never adoptable by a retry.
    if (sid) {
      if (owner.operationId) voice().completeVoiceSubmission(owner.operationId, sid, false);
      // Honor the verdict: false means the text landed NOWHERE (evicted or
      // purged buffer) — keep owner.restored unset so a retry by the caller
      // (voice lane) is not blocked, and report the miss.
      if (!restoreSteerText(sid, text)) return false;
    } else if (state.activeSessionId) {
      // Retain one departed draft in memory, never in the unrelated active session.
      if (owner.operationId) voice().completeVoiceSubmission(owner.operationId, null, false);
      const retained = pendingTaskDraftRecovery.buffer ? pendingTaskDraftRecovery.buffer.text : "";
      const retainedOperationId = pendingTaskDraftRecovery.buffer ? pendingTaskDraftRecovery.buffer.operationId : null;
      pendingTaskDraftRecovery.buffer = {
        text: [retained, text].filter(Boolean).join("\n"),
        // The newest operation wins: the rebind on draft return adopts the
        // most recent stranded send (one operation per manual send).
        operationId: owner.operationId || retainedOperationId || null,
      };
    } else {
      // Back in the draft — any epoch, because re-entering the draft
      // allocates a new one (enterDraft increments unconditionally).
      if (owner.operationId) {
        voice().completeVoiceSubmission(owner.operationId, null, false);
        // The text is visibly back in the live draft: rebind the operation to
        // the new epoch so a manual retry adopts it instead of orphaning the
        // association in the dead recording-time epoch (the complete above
        // may already have terminalized it via a queued cancel; the rebind
        // refuses terminal operations).
        voice().rebindVoiceOperationToDraft(owner.operationId, state.draftEpoch);
      }
      prefillComposer(text, true);
    }
    owner.restored = true;
    return true;
  }

  // Shared tail of the steer-loss branches (review round-8 M1): attempt the
  // session-scoped restore, then emit the notice variant that tells the
  // truth about what happened. restoreSteerText returns false for a
  // refs-only message (it strips to "" — nothing goes back to the input), so
  // the generic "your text was restored to the input" would lie; each call
  // site passes the refs-only variant that matches its delivery semantics:
  //   steerFailedQueued       — the chip is kept as a degraded plain entry
  //                             (delivery proven not to have happened);
  //   steerFailedUnconfirmed  — the engine copy's fate is unproven
  //                             (timeout / not_pending / unreachable): the
  //                             message is NOT re-queued, a late commit
  //                             still renders through the withdrawn
  //                             registration;
  //   steerFailedLost         — non-delivery is proven but nothing is left
  //                             to keep (the chip was consumed by a zap/×).
  function restoreSteerWithNotice(sid, text, refsOnlyKey) {
    const restored = restoreSteerText(sid, text);
    runSyncOnSession(sid, function () {
      addSystemItem("⚠️ " + bt(restored ? "steerFailed" : refsOnlyKey));
    });
    notify();
    return restored;
  }

  // Per-session in-flight interrupt flag: while an interrupt is in flight,
  // flushQueued must not race queued messages ahead — the chat:done handler
  // triggers flushQueued before the interrupt message's doSendFor, and without
  // this gate a queued message would reserve the turn first while the
  // interrupt itself hits session_turn_in_progress. Cleared once the interrupt
  // message is sent (or its failure path finishes); the remaining queue is
  // then served by the interrupt round's chat:done.
  const interruptInFlight = {};
  // Queue reordering/editing may need to withdraw an engine-side steer before
  // changing the local chip. Keep flush/zap from racing another message ahead
  // while that delivery outcome is being established.
  const queueMutationInFlight = {};
  // A queue edit/reorder temporarily removes a known-id steer chip before it
  // awaits withdraw_steer. Preserve a terminal event that lands in that
  // window: dropped proves the old copy is safe to mutate, while committed
  // proves the old copy won and the requested mutation must be abandoned.
  const queueMutationTerminals = {};

  // Zap-owned reconcile claims: runQueuedZap registers its steer id before
  // withdrawSteerOutcome so a chat:steer_dropped landing inside the
  // withdraw-await window routes to the zap recovery (failure notice +
  // restore) instead of settleSteerDropped's silent chip-absent branch —
  // that branch assumed no zap was mid-flight and silently consumed the
  // withdrawn registration, dismantling both safety nets for the exact
  // window the zap opened (the outcome reconcile watchdog is armed only
  // after the withdraw outcome returns). Claims are consumed by the
  // recovery or cleared when the withdraw outcome proves resend (no
  // reconcile window remains).
  const zapReconcileClaims = {};
  function beginZapReconcileClaim(sid, steerId) {
    if (!sid || !steerId) return;
    let byId = zapReconcileClaims[sid];
    if (!byId) {
      byId = Object.create(null);
      zapReconcileClaims[sid] = byId;
    }
    byId[steerId] = true;
  }
  function takeZapReconcileClaim(sid, steerId) {
    const byId = zapReconcileClaims[sid];
    if (!byId || !byId[steerId]) return false;
    delete byId[steerId];
    return true;
  }
  function clearZapReconcileClaim(sid, steerId) {
    const byId = zapReconcileClaims[sid];
    if (byId) delete byId[steerId];
  }

  function beginQueueMutationReconciliation(sid, steerId) {
    let byId = queueMutationTerminals[sid];
    if (!byId) {
      byId = Object.create(null);
      queueMutationTerminals[sid] = byId;
    }
    byId[steerId] = "pending";
  }

  function recordQueueMutationTerminal(sid, steerId, kind) {
    const byId = queueMutationTerminals[sid];
    if (!byId || byId[steerId] === undefined) return false;
    byId[steerId] = kind;
    return true;
  }

  function takeQueueMutationTerminal(sid, steerId) {
    const byId = queueMutationTerminals[sid];
    if (!byId || byId[steerId] === undefined) return null;
    const kind = byId[steerId];
    delete byId[steerId];
    return kind === "pending" ? null : kind;
  }

  // Transport-layer timeout for chat queue/steer invokes: steer_chat,
  // withdraw_steer and cancel_generation all share this constant. The Rust
  // steer() awaits a foundation mpsc send; if the engine task is stuck
  // (alive but not draining its channel) the invoke never settles — the
  // composer is already cleared and the chip has no steerId backfilled, so
  // the queue would be blocked by that hanging chip. For cancel_generation
  // a wedged engine would otherwise leave the stop button's single-flight
  // flag set forever, permanently disabling the user's only recovery
  // action. 25s matches the waitForChatDone fallback: a healthy engine
  // enqueues synchronously, so 25s only catches a real wedge.
  const STEER_INVOKE_TIMEOUT_MS = 25000;

  // The local transport timer rejects with this exact message (kept a literal
  // at the reject site: added_time_bounds_source.test.mjs pins that shape).
  const STEER_TRANSPORT_TIMEOUT = "steer_chat timed out";
  // The backend's own 20s bound (chat.rs STEER_CHAT_TIMEOUT) rejects with a
  // raw STRING carrying this prefix — a Tauri command `Err(String)` arrives as
  // the string itself, so `err.message` is undefined for it. It is a DIFFERENT
  // verdict from the transport timer: the bound cancels the future at the
  // foundation's `reserve_owned()` await, BEFORE a permit or registration
  // exists, so nothing was enqueued and no `chat:steer_dropped` is owed —
  // non-delivery is proven and the chip may degrade and auto-resend. The
  // transport timeout's delivery state is unproven, so it must not.
  const STEER_NOT_ENQUEUED_PREFIX = "steer_chat_not_enqueued:";
  // → "transport_timeout" | "backend_not_enqueued" | "rejected"
  function classifySteerFailure(err) {
    // Error.message first (same convention as the submit-failure classifier
    // above); a raw string rejection falls through to itself.
    const text = String((err && err.message) || err || "");
    if (text === STEER_TRANSPORT_TIMEOUT) return "transport_timeout";
    if (text.indexOf(STEER_NOT_ENQUEUED_PREFIX) === 0) return "backend_not_enqueued";
    return "rejected";
  }

  // ── Chat Items (display format for React) ────────────────────────
  function addChatItem(item) {
    item.id = ++context.itemIdSeq;
    state.chatItems.push(item);
  }
  function toolCallAlreadyStarted(toolCallId) { return pinvouSharedtauriChat().toolCallAlreadyStarted(toolCallId); }
function toolCallAlreadyFinished(toolCallId) { return pinvouSharedtauriChat().toolCallAlreadyFinished(toolCallId); }
function hasChatItemForTool(type, toolCallId) { return pinvouSharedtauriChat().hasChatItemForTool(type, toolCallId); }
function addSystemItem(text, meta) { return pinvouSharedtauriChat().addSystemItem(text, meta); }
function addAuthoritySyncNotice(text) { return pinvouSharedtauriChat().addAuthoritySyncNotice(text); }
function compactPruneRollupText(count) { return pinvouSharedtauriChat().compactPruneRollupText(count); }
function removeCompactionStartItem(compactId) { return pinvouSharedtauriChat().removeCompactionStartItem(compactId); }
function addOrMergePruneCompaction(compactId) { return pinvouSharedtauriChat().addOrMergePruneCompaction(compactId); }
function timeStr() { return pinvouSharedtauriChat().timeStr(); }

  // ── Flush helpers ──────────────────────────────
  function flushPendingTextBlock() {
    if (context.pendingAssistantText) {
      context.pendingAssistantBlocks.push({ type: "text", text: context.pendingAssistantText });
      context.pendingAssistantText = "";
    }
  }
  function flushAssistantMessageToHistory() { return pinvouSharedtauriChat().flushAssistantMessageToHistory(); }

  function resetPendingAssistant() {
    context.pendingAssistantText = "";
    context.pendingAssistantBlocks = [];
    context.currentStreamText = "";
    context.currentStreamId = 0;
  }


  // ── Send message ─────────────────────────────────────────────────
  // 指定 session 是否正在生成(active 看工作集 busy,后台看其 buffer)。
function isBusyFor(sid) { return pinvouSharedtauriChat().isBusyFor(sid); }
function formatAttachmentDisplayText(text, attachments) { return pinvouSharedtauriChat().formatAttachmentDisplayText(text, attachments); }

function makeQueuedMessage(id, userText, payloadText, displayText, attachments, meta, restrictTools) { return pinvouSharedtauriChat().makeQueuedMessage(id, userText, payloadText, displayText, attachments, meta, restrictTools); }
function rebuiltQueuedPayload(item, userText) { return pinvouSharedtauriChat().rebuiltQueuedPayload(item, userText); }
function rebuiltQueuedMetaPayload(item, userText) { return pinvouSharedtauriChat().rebuiltQueuedMetaPayload(item, userText); }
  function queuedMetaNeedsAdmission(meta) {
    if (!meta || typeof meta !== "object") return false;
    return Object.keys(meta).some(function (key) {
      return key.indexOf("pinvou") === 0;
    });
  }
  // 桌宠窗口靠全局事件感知回合起止。turn_start 补齐"发送 → 首 token"的空窗
  // (chat:delta 之前引擎在思考,宠物不该干站着);turn_end 只兜 invoke 直接失败
  // 这种不会有 chat:done 的路径。JS emit 是全局广播,宠物窗口 listen 收得到。
  function emitPetEvent(name, sid) {
    try {
      if (TAURI && TAURI.event && TAURI.event.emit) TAURI.event.emit(name, { session_id: sid });
    } catch { /* 桌宠是纯装饰,广播失败不影响对话 */ }
  }
  // 真正发送:在 sid 的工作集上加 user 气泡 + 流式占位 + busy,然后 invoke chat。
  // active/后台通用(后台走 runSyncOnSession 临时切工作集)。
  const validSendModes = [undefined, "plan", "auto", "yolo"];

  function sessionModeChanged(error) {
    return error === "session_mode_changed" || error?.message === "session_mode_changed";
  }

  function sessionMode(sid) {
    const modeState = sid === state.activeSessionId ? state.modeState : sessionStates[sid]?.modeState;
    return modeState?.mode ?? null;
  }

  function doSendFor(sid, text, displayText, attachmentsPayload, meta, restrictTools, surfaceFailure, expectedMode, fromQueue = false) {
    safeConsoleInfo("[pinvou3][chat-ui] send start", {
      sid,
      textLen: (text || "").length,
      attachments: attachmentsPayload ? attachmentsPayload.length : 0,
    });
    turnUsageDirty[sid] = false; // 新一轮开始，重置口径保护
    const turnOwnerBuffer = getBuffer(sid);
    let submittedMessage = null;
    let submittedMessagePos = -1;
    let submittedUserItemId = 0;
    let submittedStreamId = 0;
    let submittedContextUpdates = 0;
    if (turnOwnerBuffer && turnOwnerBuffer.remoteTurnActive) {
      recordAuthoritySyncDiagnostic("local_send_blocked_by_remote_sync", authoritySyncBufferSnapshot(sid, turnOwnerBuffer));
      return Promise.reject(new Error(bt("sessionSyncingTurn")));
    }
    const admission = { mode: null, requestedMode: expectedMode };
    if (turnOwnerBuffer) {
      turnOwnerBuffer.localTurnOwned = true;
      turnOwnerBuffer.localTurnAdmission = admission;
      turnOwnerBuffer.remoteTurnActive = false;
      turnOwnerBuffer.remoteTerminalSeen = false;
      turnOwnerBuffer.remoteCommittedRevision = "";
      recordAuthoritySyncDiagnostic("local_turn_claimed", Object.assign({
        operation: "send",
      }, authoritySyncBufferSnapshot(sid, turnOwnerBuffer)));
    }
    runSyncOnSession(sid, function () {
      state.chatItems = state.chatItems.filter(function (item) {
        return (!item.turnErrorNotice || globalThis.PinvouModelRecovery?.isActiveChildRecoveryNotice?.(item)) && !item.authoritySyncNotice;
      });
      const uitem = {
        type: "user",
        text: displayText,
        time: timeStr(),
        messageIndex: state.messages.length,
        // 引擎 <context_update> 运行时消息的待消费边界计数（重放回种/live
        // 事件累加，见 chat-events.js 同名字段）：fork/rewind 入口表据此
        // 前移序号，随气泡下发后清零。
        runtimeContextUpdatesBefore: (turnOwnerBuffer && turnOwnerBuffer.runtimeContextUpdatesPending) || 0,
      };
      submittedContextUpdates = uitem.runtimeContextUpdatesBefore;
      if (turnOwnerBuffer) turnOwnerBuffer.runtimeContextUpdatesPending = 0;
      if (meta && meta.pinvouTransfer) uitem.pinvouTransfer = meta.pinvouTransfer; // 仅展示层,不进 messages/LLM
      if (meta && meta.pinvouScene) uitem.pinvouScene = meta.pinvouScene; // 仅展示层,不进 messages/LLM
      addChatItem(uitem);
      submittedUserItemId = uitem.id;
      submittedMessage = { role: "user", content: [{ type: "text", text: displayText }] };
      submittedMessagePos = state.messages.length;
      state.messages.push(submittedMessage);
      state.busy = true;
      startThinking();
      context.currentStreamText = "";
      context.currentStreamId = ++context.itemIdSeq;
      submittedStreamId = context.currentStreamId;
      state.chatItems.push({ id: context.currentStreamId, type: "assistant", text: "", html: "", time: timeStr(), streaming: true });
    });
    notify();
    emitPetEvent("pet:turn_start", sid);
    const submission = validSendModes.includes(expectedMode)
      ? invoke("chat", {
          message: text,
          attachments: attachmentsPayload,
          sessionId: sid,
          restrictTools: !!restrictTools,
          ...(expectedMode === undefined ? {} : { expectedMode }),
        })
      : Promise.reject(new Error("session_mode_changed"));
    return submission
      .then(function (turnGeneration) {
        // 新一轮已被后端受理：会话中未提交的「打开」（pending enable）自此进入
        // 上下文并锁死（ComposerToolMenu 监听）。bridge 层不反向依赖 features，
        // 与 chat-events.js 的 pinvou:tools-changed 一样内联派发。
        try { window.PinvouToolStoreEvents.notifyChatRoundCommitted(); } catch { /* dispatch may fail in non-DOM test harness */ }
        recordAuthoritySyncDiagnostic("local_turn_admitted", Object.assign({
          operation: "send",
        }, authoritySyncBufferSnapshot(sid, turnOwnerBuffer)));
        if (turnOwnerBuffer?.localTurnAdmission === admission) {
          turnOwnerBuffer.deferredRemoteUserEvent = null;
          admission.mode = expectedMode;
          admission.generation = turnGeneration;
        }
        if (meta && meta.pinvouScene) {
          runSyncOnSession(sid, function () {
            recordPinvouSceneForMessage(sid, submittedMessagePos, meta.pinvouScene);
          });
        }
        return true;
      })
      .catch(function (err) {
        console.warn("[pinvou3][chat-ui] send failed", {
          sid,
          error: err && err.toString ? err.toString() : err,
        });
        const ownsPresentation = !turnOwnerBuffer || turnOwnerBuffer.localTurnAdmission === admission;
        if (ownsPresentation) emitPetEvent("pet:turn_end", sid);
        const errorText = String(err && err.message ? err.message : err || "");
        const concurrentTurn = errorText.includes("session_turn_in_progress");
        recordAuthoritySyncDiagnostic("local_turn_admission_failed", Object.assign({
          operation: "send",
          concurrent_turn: concurrentTurn,
          error_category: concurrentTurn ? "session_turn_in_progress" : "command_rejected",
          error_present: true,
        }, authoritySyncBufferSnapshot(sid, turnOwnerBuffer)));
        if (turnOwnerBuffer && ownsPresentation) {
          turnOwnerBuffer.localTurnOwned = false;
          turnOwnerBuffer.localTurnAdmission = null;
        }
        runSyncOnSession(sid, function () {
          state.messages = state.messages.filter(function (message) { return message !== submittedMessage; });
          state.chatItems = state.chatItems.filter(function (item) {
            return item.id !== submittedUserItemId && item.id !== submittedStreamId;
          });
          if (ownsPresentation) {
            resetPendingAssistant();
            state.busy = false;
            stopThinking();
          }
        });
        // The failed turn's bubble never rendered, so its <context_update>
        // boundary count was never handed out: return it to the trailing
        // pending count (the transcript_committed resync would also converge
        // this, but the immediate restore keeps mid-turn ordinals exact).
        if (turnOwnerBuffer && submittedContextUpdates > 0) {
          turnOwnerBuffer.runtimeContextUpdatesPending =
            (turnOwnerBuffer.runtimeContextUpdatesPending || 0) + submittedContextUpdates;
        }
        if (concurrentTurn && ownsPresentation && turnOwnerBuffer) {
          markRemoteTurn(sid, turnOwnerBuffer, false, "local_send_concurrent_turn");
        }
        runSyncOnSession(sid, function () {
          // 稳定错误码(如 image_input_unsupported)按码替换为三语指引,而非剥前缀
          // 透传后端硬编码中文——英/日界面不该看到中文结论;文案与 ChatView
          // 前置警告(t.uiAttachments.*)同源。与 web bridge displayTurnError
          // 同一口径(chat.rs IMAGE_INPUT_*_ERROR)。
          // Error.message first, same as the concurrentTurn check above and
          // the web bridge: toString() prepends "Error: " and would defeat
          // the stable-code prefix matching.
          let errorText = String(err && err.message ? err.message : err || "");
          if (errorText === "session_mode_changed") {
            errorText = bt(fromQueue ? "queuedMessageModeChanged" : "sessionModeChanged");
          } else if (errorText.indexOf("image_input_unsupported") === 0) {
            errorText = errorText.includes("能力未知")
              ? bt("imageUnknown")
              : bt("imageUnsupported");
          } else if (errorText.indexOf("session_model_binding_stale") === 0) {
            // session_model_binding_stale:<missing id> (engine_pool.rs
            // SESSION_MODEL_BINDING_STALE_ERROR) → localized copy carrying
            // the id; matched before redaction so the recovery instruction
            // is never swallowed by the raw-body redact fallback.
            errorText = bt("sessionModelStale")(
              errorText.slice("session_model_binding_stale:".length).trim(),
            );
          } else if (window.PinvouBridgeMessages && typeof window.PinvouBridgeMessages.redactRawError === "function") {
            // Raw submit-failure bodies can also carry gateway bodies or
            // credentials; redact through the same outlet as the
            // transient/done fallbacks (classification may miss, credentials
            // must not).
            errorText = window.PinvouBridgeMessages.redactRawError(errorText, state);
          }
          addSystemItem(concurrentTurn
            ? bt("turnAlreadyInProgress")
            : "⚠️ " + errorText, {
            turnErrorNotice: true,
          });
        });
        notify();
        if (!fromQueue && errorText === "session_mode_changed" && state.activeSessionId === sid) {
          void context.refreshActiveMode();
        }
        if (surfaceFailure) throw err;
        return false;
      });
  }
  // 远端用户消息不再由前端单独 invoke 发布:turn admission 时 Engine 侧统一
  // emit + 转发 chat:user_message(engine.rs emit_turn_admission),前端重复
  // 发布会造成远端双份气泡(旧 remote_control_publish_user_message 命令名
  // 在 Rust 侧从未注册,属 v1 遗留死调用,已删除)。
  // 本轮跑完(或被停止)后,若该 session 不忙且有排队消息 → 严格按 FIFO
  // 只发送队首一条。剩余消息留给后续 turn 的 done 继续逐条触发，避免把用户
  // 连续输入的多个独立任务合并成一个模型请求。
  // Round-33 review M1 (family): the shared containment for every
  // accepted-lane re-drain caller — the entry arm parks the head before
  // rethrowing a subscriber exception, and that rethrow must not escape an
  // accepted enqueue/mutation/settlement (the caller would misreport the
  // accepted state as failed while the queued copy still dispatches on a
  // later trigger). The parked head waits for the next flush trigger.
  function flushQueuedContainingThrow(sid) {
    try {
      flushQueued(sid);
    } catch {
      /* head parked by the entry arm; next trigger re-drives */
    }
  }

  // Earlier entries can settle while asynchronous admission or withdrawal is pending.
  function reinsertQueuedItem(queue, item, precedingIds) {
    const firstLater = queue.findIndex(entry => !precedingIds.has(entry?.id));
    queue.splice(firstLater === -1 ? queue.length : firstLater, 0, item);
  }

  function flushQueued(sid) {
    // Interrupt in flight: queued messages yield — the interrupt message goes
    // first (otherwise flush would reserve the turn and the interrupt itself
    // would be lost to turn_in_progress).
    if (interruptInFlight[sid] || queueMutationInFlight[sid]) return;
    const pendingBuffer = sessionStates[sid];
    if (pendingBuffer && pendingBuffer.remoteTurnActive) {
      reconcileRemoteTurn(sid).then(function (ready) {
        if (ready) flushQueued(sid);
      }).catch(function () {});
      return;
    }
    if (isBusyFor(sid)) return;            // 已在生成中（新一轮已起）→ 留给那轮的 done 再 flush
    const q = sid === state.activeSessionId ? state.queued : (sessionStates[sid] && sessionStates[sid].queued);
    if (!q || q.length === 0) return;
    // A transport-timeout degraded chip is delivery-unproven: hold it until
    // the user edits/prioritizes/removes it or a late steer event settles it,
    // never auto-resend on a later turn end. Held chips are skipped rather
    // than allowed to starve followers: fresh user sends and later queued
    // items may drain past them while the held chip keeps its place.
    let drainIndex = 0;
    while (drainIndex < q.length && q[drainIndex] && q[drainIndex].unconfirmed) drainIndex++;
    if (drainIndex >= q.length) return;
    // The next drainable chip is still a steer awaiting chat:steer_committed
    // → bubble / chat:steer_dropped → removal → yield. It is already queued
    // engine-side; a duplicate doSendFor would send it twice.
    if (q[drainIndex].steered || q[drainIndex].modeChanged) return;
    const precedingIds = new Set(q.slice(0, drainIndex).map(entry => entry?.id));
    const item = q.splice(drainIndex, 1)[0];
    const attachments = item.attachments || [];
    const displayText = item.displayText == null
      ? formatAttachmentDisplayText(item.text, attachments)
      : item.displayText;
    // Entry-arm throw safety (symmetric with the web lane's round-32 fix;
    // review JensenChen28 2026-11-28 P2): notify() deliberately rethrows
    // subscriber exceptions, and with the item already shifted a throw here
    // would escape flushQueued with the item unreferenced — never
    // dispatched, never re-queued, silently lost. Park it back at its
    // original slot and rethrow; the next flush trigger re-runs from a full
    // queue.
    try {
      notify();
    } catch (error) {
      reinsertQueuedItem(q, item, precedingIds);
      throw error;
    }
    doSendFor(sid, item.payloadText == null ? item.text : item.payloadText, displayText, attachments, item.meta || null, !!item.restrictTools, true, item.expectedMode, true)
      .catch(function (error) {
        if (sessionModeChanged(error)) item.modeChanged = true;
        const retryQueue = sid === state.activeSessionId
          ? state.queued
          : (sessionStates[sid] && sessionStates[sid].queued);
        if (!retryQueue) return;
        reinsertQueuedItem(retryQueue, item, precedingIds);
        notify();
        if (item.modeChanged && sid === state.activeSessionId) void context.refreshActiveMode();
      });
  }

  async function sendMessageToSession(sessionId, text, meta, expectedMode) { return pinvouSharedtauriChat().sendMessageToSession(sessionId, text, meta, expectedMode); }

  // Backfill once the steer invoke resolves with a steer_id: settle any
  // committed/dropped events that arrived early; if the chip was taken by
  // ×/zap before backfill (cancelled), fire the compensating withdrawal.
  function onSteerBackfill(queuedItem, sid, steerId) {
    // Legacy backends (no return value) leave the chip id-less; settlement
    // falls back to transcript_committed counting. New backends backfill the
    // id and immediately settle any committed/dropped that arrived early.
    queuedItem.steerId = steerId || null;
    if (!queuedItem.steerId) return;
    if (queuedItem.cancelled) {
      // ⚡-gated chips: the zap path withdraws itself with outcome gating once
      // the invoke settles (see runQueuedZap) — a fire-and-forget withdrawal
      // here would race it and turn the gated outcome into a false
      // not_pending (the second withdraw answers not_pending by idempotency).
      if (!queuedItem.zapGate) withdrawSteerChip(sid, queuedItem);
      return;
    }
    settlePendingSteerEvent(sid, queuedItem);
    // Chips not settled immediately by a stashed event get the settle
    // watchdog (engine reclaim / wedge fallback).
    if (findSteerChipIndex(sid, queuedItem.steerId) >= 0) {
      armSteerSettleWatchdog(sid, queuedItem);
    }
  }

  function retainCheckedSteerText(sid, text) {
    if (state.activeSessionId === sid && String(state.composerDraft || "").trim() === "" && restoreSteerText(sid, text)) {
      return true;
    }
    const body = stripMentionBlockForComposerRestore(text) || text;
    const token = window.PinvouBridgeShared.reserveUnsentDraft(state, body, sid);
    return !!token && window.PinvouBridgeShared.retainUnsentDraft(state, body, () => {}, token);
  }

  function recoverCheckedSteer(sid, item, queue, index, text) {
    if (retainCheckedSteerText(sid, text)) {
      queue.splice(index, 1);
      return true;
    }
    // Storage is full. Preserve the existing chip for explicit user action;
    // a refused bound follow-up must never become an automatic new send.
    degradeFailedSteerChip(sid, item, true, null);
    return false;
  }

  function settleCheckedSteerRecovery(sid, item, queue, noticeKey) {
    const index = queue.indexOf(item);
    if (index < 0) return;
    if (!recoverCheckedSteer(sid, item, queue, index, item.text)) noticeKey = "unsentDraftLimitReached";
    try {
      runSyncOnSession(sid, () => addSystemItem("⚠️ " + bt(noticeKey)));
      notify();
    } catch {
      // The recovery text is already retained; the next notification renders it.
    }
    if (!isBusyFor(sid)) flushQueuedContainingThrow(sid);
  }

  function steerFailureNoticeKey(kind, restored, checkedRefused, capacityBlocked) {
    if (capacityBlocked) return "unsentDraftLimitReached";
    if (checkedRefused) return "followUpRequiresResend";
    if (kind === "transport_timeout") {
      // Delivery unproven: the restored variant reports the restore; the
      // queued variant must not promise an automatic send.
      return restored ? "steerFailedTimedOut" : "steerFailedQueuedUnconfirmed";
    }
    if (kind !== "rejected") {
      return restored ? "steerFailedTimedOut" : "steerFailedQueuedTimedOut";
    }
    return restored ? "steerFailed" : "steerFailedQueued";
  }

  // Degrade a failed steer chip to a plain queue entry. A transport timeout is
  // held `unconfirmed` (no auto-resend); if a late invoke accept raced this
  // callback and already landed, re-link the engine identity instead.
  function degradeFailedSteerChip(sid, queuedItem, steerTimedOut, lateSteerId) {
    queuedItem.steered = false;
    queuedItem.steerId = null;
    if (lateSteerId && takeLateSteerAccept(sid, queuedItem.id)) {
      queuedItem.steered = true;
      queuedItem.steerId = lateSteerId;
      if (typeof queuedItem.expectedTurnGeneration === "string") {
        queuedItem.unconfirmed = true;
      } else {
        delete queuedItem.unconfirmed;
      }
    } else if (steerTimedOut) {
      queuedItem.unconfirmed = true;
    }
  }

  // A late steer_chat accept that raced the failure callback: settle stashed
  // events / arm the watchdog for a preserved chip, or drop the stale pending
  // link when the chip no longer holds it.
  function finalizeLateSteerAccept(sid, queuedItem, lateSteerId, failureQueue) {
    if (!lateSteerId) return;
    if (!failureQueue || !failureQueue.includes(queuedItem)) {
      takeLateSteerAccept(sid, queuedItem && queuedItem.id);
      return;
    }
    if (queuedItem.steered && queuedItem.steerId === lateSteerId) {
      settlePendingSteerEvent(sid, queuedItem);
      if (findSteerChipIndex(sid, lateSteerId) >= 0) {
        armSteerSettleWatchdog(sid, queuedItem);
      }
    }
  }

  function resolveNoopEditHold(item) {
    if (!item || !item.unconfirmed || item.steered) return;
    delete item.unconfirmed;
    notify();
  }

  // Steer failure (invoke rejection / 25s timeout; session missing / engine
  // not started): never silently fall back to invoke("chat") — while busy it
  // would hit session_turn_in_progress and the text would evaporate without a
  // trace. The classifier splits three verdicts: deterministic rejection and
  // the backend's proven-nothing-enqueued timeout may auto-resend a degraded
  // chip; the frontend 25s transport timeout leaves delivery unproven, so its
  // degraded chip is marked `unconfirmed` and held from automatic resend.
  // Queue routing is per-sid: a steer can take up to 25s to settle and the
  // user may have switched sessions meanwhile, so state.queued may already
  // point at another session's working set — take the chip from the target
  // session's queue by reference (steeredQueueFor semantics), otherwise the
  // chip (steered:true, steerId:null) sticks at the background queue head,
  // flushQueued yields forever and that session's queued messages starve.
  function onSteerFailure(queuedItem, sid, steerPreparation, steerInputText, err) {
    console.warn("[pinvou3][chat-ui] steer failed, restoring draft", {
      sid, error: err && err.toString ? err.toString() : err,
    });
    // The 25s transport timeout leaves delivery UNPROVEN (the engine is
    // typically alive-but-wedged, not gone) — round-26 asto m3: a chip that
    // degraded back to a queued entry must not auto-resend on that verdict.
    // The backend's own bound is the opposite verdict (proven non-delivery),
    // so it keeps the auto-resend and shares only the timed-out CAUSE.
    const steerFailureKind = classifySteerFailure(err);
    const steerTimedOut = steerFailureKind === "transport_timeout";
    const failureQueue = steeredQueueFor(sid);
    const failureIndex = failureQueue ? failureQueue.indexOf(queuedItem) : -1;
    const checkedSteer = typeof queuedItem.expectedTurnGeneration === "string";
    const lateCheckedRefused = checkedSteer && queuedItem.lateCheckedRefused === true;
    delete queuedItem.lateCheckedRefused;
    const lateSteerId = peekLateSteerAccept(sid, queuedItem && queuedItem.id);
    // Snapshot restore is sid-guarded (do not clobber the new session's UI
    // turn state after a switch) — same policy as restoreUiTurnState inside
    // sendMessage, expanded here because the nested function is unreachable.
    const snap = steerPreparation.snapshot;
    if (snap && state.activeSessionId === sid) {
      state.scheduledTaskPendingGuide = snap.scheduledTaskPendingGuide;
      state.scheduledTaskCreationSessionId = snap.scheduledTaskCreationSessionId;
      state.activeSkill = snap.activeSkill;
    }
    // Whether restoreSteerText actually handed the text back (a refs-only
    // steer strips to nothing): routes the failure notice below.
    let steerFailureNoticeRestored;
    let unsentCapacityBlocked = false;
    if (failureIndex >= 0 && checkedSteer) {
      if (steerTimedOut && !lateCheckedRefused) {
        // Delivery is unknown. Keep the checked chip held for late identity
        // reconciliation even when the composer is empty.
        degradeFailedSteerChip(sid, queuedItem, true, lateSteerId);
      } else {
        // Proven refusal of a bound follow-up cannot become a fresh turn.
        unsentCapacityBlocked = !recoverCheckedSteer(sid, queuedItem, failureQueue, failureIndex, steerInputText);
      }
    } else if (failureIndex >= 0 && state.activeSessionId === sid &&
        String(state.composerDraft || "").trim() === "") {
      // Refill only when this callback actually took over the chip and the
      // composer is empty: a chip taken by ×/⚡ is owned by that path, and
      // refilling here would resurrect abandoned text or duplicate a zap
      // resend already in flight. restoreSteerText makes the restore visible
      // (draftEpoch bump) without a prefill write-through.
      // Restore FIRST, splice only on success (review round-6 M1): a
      // refs-only steer strips to nothing and restores nothing — the chip
      // must stay queued (degraded to a plain entry for deterministic
      // failures; held `unconfirmed` for a transport timeout) so the queued
      // notice variant below is truthful.
      steerFailureNoticeRestored = restoreSteerText(sid, steerInputText);
      if (steerFailureNoticeRestored) {
        failureQueue.splice(failureIndex, 1);
      } else {
        degradeFailedSteerChip(sid, queuedItem, steerTimedOut, lateSteerId);
      }
    } else if (failureIndex >= 0) {
      // Composer occupied or session switched away: degrade the chip in place
      // to a plain local queue entry (same semantics as the zap failure
      // degrade) — on deterministic failures the text is kept and sent by
      // flushQueued at turn end; ×/zap remain available. A transport-timeout
      // degrade is held (`unconfirmed`) instead of auto-sent because
      // delivery is unproven, until the user acts or a late event settles it.
      degradeFailedSteerChip(sid, queuedItem, steerTimedOut, lateSteerId);
    }
    // Route the notice by sid, and only when this callback still owns the
    // chip: a ×/⚡ takeover owns the recovery from here on (the chip is no
    // longer in the queue), so "your text was restored to the input" would be
    // false — the text was deliberately discarded (×) or is being re-sent by
    // the zap's own gated path.
    if (failureIndex >= 0) {
      // Route by what actually happened: restored → the input holds the
      // stripped body; not restored (refs-only strip, occupied composer,
      // session switched) → the chip stays queued (re-sent by flushQueued,
      // or held `unconfirmed` on the transport timeout) — both variants
      // below are truthful on every path. The
      // 25s-timeout rejection keeps the reason clause accurate (round-25
      // asto minor 5): the engine is typically alive-but-wedged there, so
      // the "session unavailable or engine not running" cause gets its own
      // timed-out variants instead of misattributing the failure — the
      // backend's nothing-enqueued bound included, which is the whole point
      // of its 5s head start (chat.rs STEER_CHAT_TIMEOUT).
      const steerFailedKey = steerFailureNoticeKey(
        steerFailureKind, steerFailureNoticeRestored,
        checkedSteer && (!steerTimedOut || lateCheckedRefused), unsentCapacityBlocked);
      // Round-34 review (steer containment, M1 family): the notice is the
      // failure verdict — addSystemItem notifies after adding the item, and
      // that exception must not escape the settlement callback either. The
      // item itself already landed; render converges on the next notify.
      runSyncOnSession(sid, function () {
        try {
          addSystemItem("⚠️ " + bt(steerFailedKey));
        } catch {
          /* notice item already added; renders on the next notify */
        }
      });
    }
    // Round-34 review (steer containment, M1 family): this handler IS the
    // settlement rejection path — a subscriber exception here escapes before
    // the {ok:false} verdict and rejects the handle whose documented contract
    // is never to reject (it doubles as the zap gate), skipping the
    // compensating drain below. Render refresh happens on the next notify.
    try {
      notify();
    } catch {
      /* failure render happens on the next notify */
    }
    finalizeLateSteerAccept(sid, queuedItem, lateSteerId, failureQueue);
    // The turn may have ended inside the 25s wait window: its chat:done flush
    // was yielded by the then-steered queue head (flushQueued's steered
    // check) and nothing will retrigger after the chip is degraded/removed —
    // compensate with one flush when idle, or the chip hangs forever (sixth
    // review round). Suppressed on the timeout verdict (round-26 asto m3):
    // checked timeout chips are held and skipped by the drain, while later
    // unrelated local messages may proceed. Legacy timeout behavior stays as before.
    if ((!steerTimedOut || (checkedSteer && failureIndex >= 0)) && !isBusyFor(sid)) {
      // Round-33 review M1 (family): the entry arm parks the head before
      // rethrowing a subscriber exception; that rethrow must not escape the
      // failure handler — the steer settlement handle must never reject and
      // the failure notice above must stay the only verdict. The head waits
      flushQueuedContainingThrow(sid);
    }
  }

  // Return protocol (issue #406 — ChatView clears the composer before the
  // await, so every non-dispatching exit must say so; resolving undefined
  // used to read as "accepted" and silently dropped the draft):
  // - true         dispatched: sent, steered (busy chip) or queued for delivery.
  // - "restored"   nothing dispatched, and the bridge-side restore landed —
  //                the caller must not restore again, it would duplicate the
  //                draft. A refs-only message strips to "" (nothing
  //                restorable) but resolves "restored" too: the abort
  //                semantics are the same (never dispatched, draft alive).
  // - false        nothing dispatched and the text was NOT restored
  //                (notice-only early returns, or the scoped restore found
  //                no landing buffer — round-23 asto minor 1) — the caller
  //                owns putting the draft back (handleSend's empty-vs-typed
  //                restore, the voice lane's restoreTaskDraft retry).
  // Main-path send failures still throw (surfaceFailure) and the caller
  // restores through its catch.
  function captureSteerTarget(sid) {
    const admission = sessionStates[sid]?.localTurnAdmission;
    if (!sid || !isBusyFor(sid) || !admission || !["plan", "auto", "yolo"].includes(admission.requestedMode)) return null;
    const generation = admission.mode === admission.requestedMode && typeof admission.generation === "string"
      && /^\d+$/.test(admission.generation) ? admission.generation : null;
    return { sessionId: sid, mode: admission.requestedMode, generation };
  }

  function sendMessage(text, meta, voiceOwner, composerMode, options) {
    const steerTarget = Object.prototype.hasOwnProperty.call(options || {}, "steerTarget")
      ? options.steerTarget
      : (meta?.followUpSessionId ? null : captureSteerTarget(state.activeSessionId));
    const supplied = options?.unsentDraftReservation;
    const originSessionId = meta?.followUpSessionId || (voiceOwner ? voiceOwner.sessionId : state.activeSessionId || null);
    const recoveryText = options?.unsentDraftText ?? stripMentionBlockForComposerRestore(text);
    const reservation = supplied || (options?.restoreToDraft === false ? null : reserveUnsentDraft(recoveryText, originSessionId));
    if (reservation === false) return Promise.resolve(false);
    if (supplied && !window.PinvouBridgeShared.fitUnsentDraftReservation(
      state, supplied, recoveryText)) {
      reportUnsentDraftLimit();
      return Promise.resolve(false);
    }
    return window.PinvouBridgeShared.trackComposerSend(state, composerSource =>
      sendComposerMessage(text, meta, voiceOwner, composerMode,
        { ...options, steerTarget, unsentDraftReservation: reservation }, composerSource))
      .finally(() => { if (!supplied) releaseUnsentDraft(reservation); });
  }

  // eslint-disable-next-line sonarjs/cognitive-complexity -- single send state machine (ownership guard + first-turn materialization + busy steer); split tracked separately
  async function sendComposerMessage(text, meta, voiceOwner, composerMode, options, composerSource) {let pinvouSharedtauriChatN31666Cache = null;
function pinvouSharedtauriChatN31666() {
  if (!pinvouSharedtauriChatN31666Cache) pinvouSharedtauriChatN31666Cache = window.PinvouBridgeShared.create("tauriChat:31666", { state, sid: { get value() { return sid; } } });
  return pinvouSharedtauriChatN31666Cache;
}


    // Ownership guard: capability preparation or first-turn materialization can
    // outlive the originating voice composer (the user switched sessions or
    // re-entered a draft meanwhile); a send whose original ownership is gone
    // must not be admitted into whichever session is active now.
    if (voiceOwner && ((state.activeSessionId || null) !== voiceOwner.sessionId
      || (!voiceOwner.sessionId && Number(state.draftEpoch || 0) !== voiceOwner.draftEpoch))) return false;
    const requiredVisibleMode = options?.requiredVisibleMode;
    function isVisibleModeAllowed() {
      if (!requiredVisibleMode || state.modeState?.mode === requiredVisibleMode) return true;
      addSystemItem(bt("sessionModeChanged"), { turnErrorNotice: true });
      notify();
      return false;
    }
    if (!isVisibleModeAllowed()) return false;
    const expectedMode = requiredVisibleMode ?? (composerMode === undefined ? state.modeState?.mode : composerMode);
    text = (text || "").trim();
    if (meta?.followUpSessionId && state.activeSessionId !== meta.followUpSessionId) {
      return options?.restoreToDraft !== false && retainComposerUnsentDraft(text, options) ? "restored" : false;
    }
    const readyAttachments = state.attachments.filter(function (a) { return a.status === "ready" && a.result; });
    if (!text && readyAttachments.length === 0) return false;
    if (!validSendModes.includes(expectedMode)) {
      addSystemItem("⚠️ " + bt("sessionModeChanged"), { turnErrorNotice: true });
      void context.refreshActiveMode();
      throw new Error("session_mode_changed");
    }
    if (state.attachments.some(function (a) { return a.status === "parsing"; })) {
      addSystemItem(bt("attachStillParsing"));
      return false;
    }

    function holdUnverifiedFollowUp() {
      // Without a matching native admission, keep the follow-up available
      // for an explicit resend instead of targeting another turn.
      const body = options?.unsentDraftText ?? stripMentionBlockForComposerRestore(text);
      if (options?.restoreToDraft === false || !body.trim()) return false;
      addSystemItem(bt("followUpRequiresResend"), { turnErrorNotice: true });
      return retainComposerUnsentDraft(text, options) ? "restored" : false;
    }
    function boundSteerGeneration(sid) {
      const target = options.steerTarget;
      const current = captureSteerTarget(sid);
      return target && current && typeof target.generation === "string" && target.sessionId === sid && target.mode === expectedMode
        && current.mode === target.mode && current.generation === target.generation
        ? target.generation : undefined;
    }
    const activeSid = state.activeSessionId;
    const requestedTurnMode = options.steerTarget?.mode ?? (meta?.followUpSessionId ? null : sessionStates[activeSid]?.localTurnAdmission?.requestedMode);
    const followUpIntent = composerMode !== undefined && !requiredVisibleMode && !readyAttachments.length &&
        !state.scheduledTaskPendingGuide && !queuedMetaNeedsAdmission(meta) &&
        (meta?.followUpSessionId || (activeSid && isBusyFor(activeSid))) && (!requestedTurnMode || requestedTurnMode === expectedMode);
    if (followUpIntent && boundSteerGeneration(activeSid) === undefined) {
      return holdUnverifiedFollowUp();
    }

    if (!state.activeSessionId) {
      // 草稿态首条消息 → 物化 session(命名靠下方 persistSession auto-title)。
      // 必须用返回值判空：切走场景 ensureSession 返回 null 但 activeSessionId
      // 非空（用户已切到别的会话），按 activeSessionId 继续会把本条消息发进
      // 错误会话（审计 #257）。
      const draftOwner = { sessionId: null, draftEpoch: Number(state.draftEpoch || 0),
        operationId: meta && meta.voiceOperationId, restored: false };
      const materialized = await ensureSession(draftOwner);
      if (!materialized || state.activeSessionId !== materialized) {
        if (materialized) draftOwner.createdSessionId = materialized;
        // Round-26 asto m2(a): ensureSession's commit-then-navigate tail
        // COMMITS the session to a background buffer (the draft epoch is
        // dead) yet returns null, so the write below the early-return never
        // fired and the round-25 "restored-materialized" mapping missed this
        // path. The rollback tail is excluded: it re-enters the draft with a
        // fresh epoch (draft alive), so it reports nothing and the chips stay
        // scoped to the dead epoch per the disclosed limitation.
        if (!materialized && draftOwner.createdSessionId
          && draftOwner.rollbackFromDraftEpoch === undefined && meta) {
          meta.materializedSessionId = draftOwner.createdSessionId;
        }
        // Recover in the created session or the original draft epoch, never in
        // the unrelated active composer; "restored" stops the caller from doing
        // it a second time, including when recovery stays in a background buffer.
        // The mention injection block never re-enters any composer or buffer
        // (the chips were consumed by the send attempt) — restore the stripped
        // body. A refs-only message strips to "": nothing is restorable, but
        // the abort semantics are unchanged — the send never dispatched and
        // the draft is still alive — so it resolves "restored" too (round-18
        // MAJOR-1, superseding round-8 M1's false here): the caller's failure
        // tail treats "restored" as the aborted-materialization verdict and
        // clears the provisional draft→session mapping the scope effect
        // recorded for the navigation, keeping the draft's chips scoped to
        // the draft instead of arming them live in the unrelated session.
        // (abandonToOwnSession below keeps false for refs-only: its mapping,
        // when one exists, is a REAL materialization that must stand.)
        const restoredBody = stripMentionBlockForComposerRestore(text);
        if (!restoredBody) return "restored";
        return restoreTaskDraft(restoredBody, draftOwner) ? "restored" : false;
      }
      // Round-24 MAJOR (PR #586 review): report the committed materialization
      // through the caller-owned meta out-param — the composer's scope effect
      // cannot observe a draft→session transition that lands while ChatView is
      // unmounted, so the send closure records the ledger mapping itself.
      if (meta) meta.materializedSessionId = materialized;
    }
    const sid = state.activeSessionId;
    composerSource.sessionId = sid;
    // An async writeback/task send explicitly carries its operationId: hand it
    // to the submission gate before the bridge resolves the current session
    // (the first turn's backend admission associates the real session).
    if (meta && meta.voiceOperationId) voice().beginVoiceSubmission(meta.voiceOperationId, sid);
    function abandonPreparedAttachments() {
      state.attachments = state.attachments.filter(function (attachment) {
        return !readyAttachments.includes(attachment);
      });
      readyAttachments.forEach(function (attachment) {
        if (attachment && attachment.result) discardManagedAttachment(attachment.result);
      });
      notify();
    }
    // Navigation interrupted the send: the prepared attachments are released
    // and the text goes back to the session it was typed in (buffer draft),
    // never into the session now on screen — "restored" keeps the caller
    // from prefilling it there (#406). A refs-only message restores nothing:
    // resolve false so the caller's non-dispatch recovery keeps its chips
    // armed (round-8 M1).
    function abandonToOwnSession() {
      abandonPreparedAttachments();
      if (options?.restoreToDraft === false) return false;
      if (!composerSource.deleted && restoreSteerText(sid, text)) return "restored";
      return retainComposerUnsentDraft(text, options) ? "restored" : false;
    }
    try {
      await adoptManagedAttachments(readyAttachments, sid);
    } catch (error) {
      if (composerSource.deleted || state.activeSessionId !== sid) {
        return abandonToOwnSession();
      }
      addSystemItem(bt("deviceUploadFailed") + String(error && error.message ? error.message : error));
      return false;
    }
    if (composerSource.deleted || state.activeSessionId !== sid) {
      return abandonToOwnSession();
    }
    if (!isVisibleModeAllowed()) return false;
    if (followUpIntent && boundSteerGeneration(sid) === undefined) return holdUnverifiedFollowUp();
    const activeTurnBuffer = getBuffer(sid);
    // 展示文本：把附件 chip 名附在用户消息末尾
    const displayText = formatAttachmentDisplayText(text, readyAttachments);
    const attachmentsPayload = readyAttachments.map(function (a) { return a.result; });
    function consumeUiTurnState() {
      const consumed = {
        scheduledTaskPendingGuide: state.scheduledTaskPendingGuide,
        scheduledTaskCreationSessionId: state.scheduledTaskCreationSessionId,
        activeSkill: state.activeSkill,
      };
      const requestedPayloadText = meta && meta.pinvouPayloadText
        ? String(meta.pinvouPayloadText || "").trim()
        : "";
      let payloadText = requestedPayloadText || text;
      let restrictTools = false;
      if (state.scheduledTaskPendingGuide) {
        payloadText = state.scheduledTaskPendingGuide + "\n\n" + text;
        if (requestedPayloadText) payloadText = state.scheduledTaskPendingGuide + "\n\n" + requestedPayloadText;
        restrictTools = true;
        state.scheduledTaskPendingGuide = null;
        state.scheduledTaskCreationSessionId = sid;
      }
      state.activeSkill = null;
      return { snapshot: consumed, payloadText, restrictTools };
    }
function restoreUiTurnState(consumed) { return pinvouSharedtauriChatN31666().restoreUiTurnState(consumed); }
    function queuePrepared(prepared) {
      state.queued.push({ ...makeQueuedMessage(
        ++context.itemIdSeq,
        text,
        prepared.payloadText,
        displayText,
        attachmentsPayload,
        meta || null,
        prepared.restrictTools,
      ), expectedMode, ...(requiredVisibleMode ? { requiredVisibleMode } : {}) });
      state.attachments = state.attachments.filter(function (attachment) {
        return !readyAttachments.includes(attachment);
      });
      // Round-33 review M1: the chip is already queued — a subscriber
      // exception here must not reject an accepted send (the caller's catch
      // would restore the very text that just queued, and a re-send would
      // duplicate the turn). Render refresh happens on the next notify.
      try {
        notify();
      } catch {
        /* queued chip renders on the next notify */
      }
    }

    // Mid-turn inject (steer): sending text while busy → the chip enters the
    // queue overlay and steer_chat injects into the engine immediately; the
    // turn loop embeds it at the next step boundary. Chips settle by steer_id
    // via chat:steer_committed (→ bubble) / chat:steer_dropped (→ removal +
    // notice); × cancels through a real withdraw_steer (see removeQueued).
    // The steer channel carries text only. Attachments, restricted turns,
    // scene/context metadata, and payloads that differ from the user's text
    // must retain the normal admission contract, so they remain local until
    // flushQueued sends them after this turn's chat:done.
    // The busy branch is extracted into a nested function (closures reach the
    // local helpers like consumeUiTurnState) to keep sendMessage's cognitive
    // complexity under the lint threshold.
    const busySteerBranch = function () {
      if (isBusyFor(sid)) {
        if (readyAttachments.length > 0) {
          const busyQueuePreparation = consumeUiTurnState();
          queuePrepared(busyQueuePreparation);
          return;
        }
        const steerPreparation = consumeUiTurnState();
        const steerText = steerPreparation.payloadText;
        const steerInputText = text;
        const steerEligible = !requiredVisibleMode && steerText === steerInputText &&
          !steerPreparation.restrictTools &&
          !queuedMetaNeedsAdmission(meta);
        const nextTurnMode = composerMode !== undefined && !followUpIntent;
        if (!steerEligible || nextTurnMode) {
          queuePrepared(steerPreparation);
          return;
        }
        const expectedTurnGeneration = composerMode === undefined ? undefined : boundSteerGeneration(sid);
        if (composerMode !== undefined && expectedTurnGeneration === undefined) {
          restoreUiTurnState(steerPreparation.snapshot);
          return holdUnverifiedFollowUp();
        }
        // Clear the composer draft (mirrors sendMessage's success path).
        // setComposerDraft syncs the session buffer so switching away and back
        // does not resurrect the sent text; a background session's steer
        // (remote control etc.) must not clear the active session's composer.
        if (state.activeSessionId === sid) setComposerDraft("");
        // Show the queue chip immediately. steered=true marks it as delivered
        // to the engine: flushQueued skips it (prevents double sends). The
        // steerId is backfilled when the invoke resolves; events may arrive
        // before that, so unsettled events are stashed per session (see
        // pendingSteerEvents below).
        const queuedItem = Object.assign(makeQueuedMessage(
          ++context.itemIdSeq,
          steerInputText,
          steerText,
          steerInputText,
          [],
          null,
          // Eligibility above guarantees the payload has no admission-only
          // context and does not need tool restriction.
          false,
        ), {
          queuedAt: Date.now(),
          expectedMode,
          ...(expectedTurnGeneration === undefined ? {} : { expectedTurnGeneration }),
          steered: true,
          steerId: null,
          cancelled: false,
        });
        state.queued.push(queuedItem);
        // Round-34 review (steer containment, M1 family): the steered chip is
        // retained and the settlement handle registers right below — a
        // subscriber exception here must not reject the accepted send while
        // the unregistered chip stays parked (flushQueued skips steered
        // chips, so nothing would ever deliver it, and the zap gate has no
        // handle to await). Render refresh happens on the next notify.
        try {
          notify();
        } catch {
          /* steered chip renders on the next notify */
        }
        // Backfill/failure recovery are extracted into module-level functions
        // (explicit parameters), also keeping sendMessage's cognitive
        // complexity under the lint threshold. The settlement handle doubles
        // as the ⚡ gate (see runQueuedZap): a zap on a not-yet-backfilled
        // chip must await the engine-side fate before resending. The handle
        // never rejects and is bounded by steer()'s own 25s timeout. It lives
        // in a module-side table, NOT on the chip: queued chips are part of
        // the subscription-visible chat slice, whose snapshot validator only
        // accepts JSON-like values — a Promise on the chip made every
        // notify() throw ("Subscription state only supports arrays and plain
        // objects") and froze the whole streaming UI until the chip left the
        // queue at settlement.
        rememberSteerSettlement(sid, queuedItem.id, steer(sid, steerText, queuedItem).then(
          function (steerId) {
            onSteerBackfill(queuedItem, sid, steerId);
            return { ok: true, steerId: steerId == null ? null : String(steerId) };
          },
          function (err) {
            onSteerFailure(queuedItem, sid, steerPreparation, steerInputText, err);
            return {
              ok: false,
              // Only the transport verdict is unproven; the backend's
              // nothing-enqueued bound stays a deterministic rejection.
              timedOut: classifySteerFailure(err) === "transport_timeout",
            };
          }
        ));
      }
    };

    if (isBusyFor(sid)) {
      const held = busySteerBranch();
      if (held !== undefined) return held;
      settleAcceptedVoiceSubmission(meta, sid);
      return true;
    }
    // Legacy behavior: with state.queued non-empty, still go through
    // flushQueued (cross-session remote-control edge cases).
    if (state.queued.length > 0) {
      const queuedPreparation = consumeUiTurnState();
      queuePrepared(queuedPreparation);
      // Round-33 review M1: the send is ACCEPTED here (the text is queued).
      // The drain's entry arm parks the head before rethrowing a subscriber
      // exception; that rethrow must not reject an accepted send — the
      // caller's catch would restore the very text that just queued, and the
      // queued copy still dispatches on a later trigger, duplicating the
      flushQueuedContainingThrow(sid);
      settleAcceptedVoiceSubmission(meta, sid);
      return true;
    }
    if (activeTurnBuffer && activeTurnBuffer.remoteTurnActive &&
        !(await reconcileRemoteTurn(sid))) {
      if (composerSource.deleted || state.activeSessionId !== sid) {
        return abandonToOwnSession();
      }
      recordAuthoritySyncDiagnostic("remote_sync_blocked_action", Object.assign({
        operation: "send",
      }, authoritySyncBufferSnapshot(sid, activeTurnBuffer)));
      addAuthoritySyncNotice(bt("remoteTurnSyncing"));
      return false;
    }
    if (composerSource.deleted || state.activeSessionId !== sid) {
      return abandonToOwnSession();
    }
    if (!isVisibleModeAllowed()) return false;
    const busyAfterReconcile = isBusyFor(sid);
    if (busyAfterReconcile || state.queued.length > 0) {
      if (busyAfterReconcile && composerMode !== undefined) {
        const held = busySteerBranch();
        if (held !== undefined) return held;
      } else {
        const racedQueuePreparation = consumeUiTurnState();
        queuePrepared(racedQueuePreparation);
        if (!isBusyFor(sid)) flushQueuedContainingThrow(sid);
      }
      settleAcceptedVoiceSubmission(meta, sid);
      return true;
    }

    const preparation = consumeUiTurnState();
    // A rejected submission reaches ChatView when it still owns the composer.
    // After navigation, recover to the source session unless the caller owns
    // recovery for an internally generated prompt.
    try {
      await doSendFor(
        sid,
        preparation.payloadText,
        displayText,
        attachmentsPayload,
        meta,
        preparation.restrictTools,
        true,
        expectedMode,
      );
    } catch (err) {
      try {
        if (!composerSource.deleted && state.activeSessionId === sid) {
          restoreUiTurnState(preparation.snapshot);
          notify();
        } else if (options?.restoreToDraft === false) {
          abandonPreparedAttachments();
        } else {
          return abandonToOwnSession();
        }
      } finally {
        // A mode refusal precedes native submission, so no terminal event
        // will wake ordinary messages queued behind this attempted send.
        if (sessionModeChanged(err) && !isBusyFor(sid)) flushQueuedContainingThrow(sid);
      }
      throw err;
    }
    state.attachments = state.attachments.filter(function (attachment) {
      return !readyAttachments.includes(attachment);
    });
    notify();
    settleAcceptedVoiceSubmission(meta, sid);
    return true;
  }
  // WebUI 草稿首条消息失败时的专用重试入口。桌面端没有远程草稿，
  // 保留同名空实现以维持跨宿主 Bridge API 的稳定形状。
  function retryFirstTurn() {}
  // prefillComposer: template/navigation entries REPLACE the composer draft
  // (restored semantics, re-review #4 — KnowledgeView/scheduled/markdown
  // preview entries are designed for whole-draft replacement). Failure
  // recovery passes append=true to APPEND with a "\n" separator so a draft
  // the user started typing during the await window is not clobbered.
  // ChatView consumes the flag through the prefillAppend prop.
function prefillComposer(text, append) { return pinvouSharedtauriChat().prefillComposer(text, append); }
  // Undo a pending message (chip ×). A plain queued chip (with attachments)
  // = local removal + discard attachments, zero engine calls; a steered chip
  // = optimistic removal + a real withdraw_steer (the withdrawal is confirmed
  // by chat:steer_dropped; if it lands too late, committed renders the
  // bubble — see the race notes on settleSteerCommitted).
  function removeQueued(id) {
    const removed = state.queued.find(function (q) { return q.id === id; });
    if (removed && removed.attachments) {
      removed.attachments.forEach(discardManagedAttachment);
    }
    state.queued = state.queued.filter(function (q) { return q.id !== id; });
    const sid = state.activeSessionId;
    if (removed && removed.steered) withdrawSteerChip(sid, removed);
    if (removed) takeLateSteerAccept(sid, removed.id);
    notify();
    if (sid && !isBusyFor(sid)) {
      flushQueuedContainingThrow(sid);
    }
  }

  function queuedItemIndex(queue, queuedId) {
    if (!queue) return -1;
    for (let i = 0; i < queue.length; i++) {
      if (queue[i] && queue[i].id === queuedId) return i;
    }
    return -1;
  }

  function firstLocalQueueIndex(queue) {
    let index = 0;
    while (index < queue.length && queue[index] && queue[index].steered) index++;
    return index;
  }

  function makeQueuedItemLocal(item) {
    item.steered = false;
    item.steerId = null;
    item.cancelled = false;
    delete item.zapGate;
    delete item.unconfirmed;
    delete item.expectedTurnGeneration;
  }

  // Tail of detachQueuedForMutation's dropped-terminal branch (round-8 M1):
  // a dropped terminal racing an uncertain command response prevents loss,
  // but it does not turn an edit into a silent resend — the original text is
  // handed back explicitly and the user can retry the change. A refs-only
  // message has nothing to hand back; the dropped terminal proves
  // non-delivery, so the chip returns to its slot as a degraded plain entry
  // (flushQueued re-sends it) with the queued-variant notice instead of
  // being silently lost. Returns null (mutation abandoned).
  function settleDroppedTerminalForMutation(sid, item, index, withdrawnText) {
    const restoredText = restoreSteerText(sid, withdrawnText === undefined ? item.text : withdrawnText);
    if (!restoredText) {
      makeQueuedItemLocal(item);
      const currentQueue = steeredQueueFor(sid);
      if (currentQueue) currentQueue.splice(Math.min(index, currentQueue.length), 0, item);
    }
    runSyncOnSession(sid, function () {
      addSystemItem("⚠️ " + bt(restoredText ? "steerEditRestored" : "steerDroppedDuringEdit"));
    });
    notify();
    // Round-26 asto m4: this settlement already told the user the truth —
    // the caller must not also flash the generic queuedActionFailed.
    return "noticed";
  }

  // Detach a queued item only after its engine-side copy is known to be safe
  // to mutate. Plain local items are immediate. A steered item requires an
  // explicit `retired` outcome; uncertain outcomes keep the old content under
  // the established reconcile path so edited/reordered text is never sent in
  // addition to a copy that may already have reached the model.
  async function detachQueuedForMutation(sid, queuedId) {
    const queue = steeredQueueFor(sid);
    const index = queuedItemIndex(queue, queuedId);
    if (index < 0) return null;
    const item = queue[index];
    queue.splice(index, 1);
    if (!item.steered) return { item, index };

    let settlement = null;
    let outcome = null;
    let terminal = null;
    if (item.steerId && sid) {
      beginQueueMutationReconciliation(sid, item.steerId);
      outcome = await withdrawSteerOutcome(sid, item.steerId, item.text);
      terminal = takeQueueMutationTerminal(sid, item.steerId);
    } else if (sid) {
      withdrawSteerChip(sid, item);
      // Reuse the gated-backfill contract from queued zap: onSteerBackfill
      // must leave the outcome to this owner instead of firing a second,
      // outcome-destroying withdrawal.
      item.zapGate = true;
      settlement = takeSteerSettlement(sid, item.id);
      if (!settlement) {
        // Legacy/id-less settlement may already have left the side table.
        // Without an engine identity there is no safe withdrawal primitive.
        item.cancelled = false;
        delete item.zapGate;
        const currentQueue = steeredQueueFor(sid);
        if (currentQueue) currentQueue.splice(Math.min(index, currentQueue.length), 0, item);
        notify();
        return null;
      }
    }
    notify();

    if (settlement) {
      const settled = await settlement;
      if (settled && settled.ok && settled.steerId && sid) {
        item.steerId = settled.steerId;
        beginQueueMutationReconciliation(sid, settled.steerId);
        outcome = await withdrawSteerOutcome(sid, settled.steerId, item.text);
        terminal = takeQueueMutationTerminal(sid, settled.steerId);
      } else if (settled && !settled.ok && !settled.timedOut) {
        // steer_chat itself was deterministically rejected: no engine copy
        // exists, so converting the chip to a local queue item is safe.
        makeQueuedItemLocal(item);
        return { item, index };
      } else if (settled && !settled.ok && settled.timedOut) {
        // Delivery state unproven: the detached chip stays dropped (never
        // degraded into an auto-resend); a refs-only message restores
        // nothing and the notice reports the unconfirmed variant.
        restoreSteerWithNotice(sid, item.text, "steerFailedUnconfirmed");
        // Same double-report shape as the dropped-terminal settlement
        // (round-26 asto m4): the notice already spoke.
        return "noticed";
      } else {
        // A legacy successful steer without an engine id cannot be withdrawn
        // safely. Put the original chip back and let transcript settlement
        // resolve it without changing its content or order.
        item.cancelled = false;
        delete item.zapGate;
        const currentQueue = steeredQueueFor(sid);
        if (currentQueue) currentQueue.splice(Math.min(index, currentQueue.length), 0, item);
        notify();
        return null;
      }
    }

    if (terminal === "dropped") {
      if (outcome === "retired") {
        takeWithdrawn(sid, item.steerId);
        makeQueuedItemLocal(item);
        return { item, index };
      }
      // A dropped terminal racing an uncertain command response prevents
      // loss, but it does not turn an edit into a silent resend. Hand the
      // original user text back explicitly; the user can retry the change.
      return settleDroppedTerminalForMutation(sid, item, index, takeWithdrawn(sid, item.steerId));
    }
    if (terminal === "committed") return null;
    if (outcome !== "retired") {
      // not_pending / timeout / unreachable are all delivery-uncertain. The
      // old message remains authoritative and the existing watchdog/event
      // reconciliation restores or renders it exactly once.
      settleZapSkipResend(sid, item);
      return null;
    }
    makeQueuedItemLocal(item);
    return { item, index };
  }

  async function mutateQueued(sid, queuedId, mutation, nextText) {
    if (!sid || queueMutationInFlight[sid] || interruptInFlight[sid]) return false;
    queueMutationInFlight[sid] = true;
    try {
      const initialQueue = steeredQueueFor(sid);
      const initialIndex = queuedItemIndex(initialQueue, queuedId);
      if (mutation === "edit" && initialIndex >= 0 &&
          String(nextText == null ? "" : nextText).trim() === initialQueue[initialIndex].text) {
        // A no-op save must not demote a live steer to a next-turn local
        // send: the withdrawal below is real and irreversible, so an
        // unchanged text short-circuits before the transport is touched. An
        // explicit save still resolves a transport-timeout hold, matching the
        // edit contract below.
        resolveNoopEditHold(initialQueue[initialIndex]);
        return true;
      }
      if (mutation === "prioritize" && initialIndex >= 0 && initialQueue[initialIndex].steered) {
        // A steer is already ordered in the engine's current-turn inbox. It
        // may move ahead of local-only items in the visual queue without any
        // transport change. It cannot safely leapfrog an earlier steer: the
        // foundation has no reorder primitive, and withdrawing only the
        // target would move it later rather than earlier.
        const earlierSteer = initialQueue.slice(0, initialIndex).some(function (item) {
          return item && item.steered;
        });
        if (earlierSteer) return false;
        const item = initialQueue.splice(initialIndex, 1)[0];
        initialQueue.unshift(item);
        notify();
        return true;
      }
      const detached = await detachQueuedForMutation(sid, queuedId);
      if (!detached) return false;
      // Round-26 asto m4: a settlement that already emitted its own system
      // notice propagates the sentinel — the generic failure flash would
      // double-report and misdirect (the restored variant has the chip
      // spliced and the text back, not "left unchanged").
      if (detached === "noticed") return "noticed";
      const queue = steeredQueueFor(sid);
      if (!queue) {
        (detached.item.attachments || []).forEach(discardManagedAttachment);
        return false;
      }
      if (mutation === "edit") {
        const text = String(nextText == null ? "" : nextText).trim();
        if (!text && !(detached.item.attachments || []).length) {
          queue.splice(Math.min(detached.index, queue.length), 0, detached.item);
          notify();
          return false;
        }
        const payloadText = rebuiltQueuedPayload(detached.item, text);
        if (payloadText === null) {
          queue.splice(Math.min(detached.index, queue.length), 0, detached.item);
          notify();
          return false;
        }
        let metaPayloadText = null;
        // Match send-time admission: only a non-empty meta payload gets an
        // envelope, so only that shape can be rebuilt around the new text.
        const hasMetaPayload = !!(detached.item.meta && detached.item.meta.pinvouPayloadText);
        if (hasMetaPayload) {
          metaPayloadText = rebuiltQueuedMetaPayload(detached.item, text);
          if (metaPayloadText === null) {
            queue.splice(Math.min(detached.index, queue.length), 0, detached.item);
            notify();
            return false;
          }
        }
        detached.item.text = text;
        detached.item.payloadText = payloadText;
        detached.item.displayText = formatAttachmentDisplayText(text, detached.item.attachments || []);
        if (hasMetaPayload) {
          detached.item.meta = Object.assign({}, detached.item.meta, { pinvouPayloadText: metaPayloadText });
        }
      }
      // An explicit user edit/prioritize resolves a transport-timeout hold:
      // the user has now seen the unconfirmed state and chosen to resend.
      // Clear only after the edit validated: clearing before a rejected
      // validation would let the finally flush auto-send the still-unconfirmed
      // message.
      delete detached.item.unconfirmed;
      delete detached.item.expectedTurnGeneration;
      const localStart = firstLocalQueueIndex(queue);
      const insertionIndex = mutation === "prioritize"
        ? localStart
        : Math.max(localStart, Math.min(detached.index, queue.length));
      queue.splice(insertionIndex, 0, detached.item);
      notify();
      return true;
    } finally {
      delete queueMutationInFlight[sid];
      // Round-33 review M1 (family): a drain throw here would replace the
      // mutation's true result with a rejection; the entry arm parks the
      // head, which waits for the next trigger.
      if (!isBusyFor(sid)) {
        flushQueuedContainingThrow(sid);
      }
    }
  }

  function prioritizeQueued(sid, queuedId) {
    return mutateQueued(sid, queuedId, "prioritize");
  }

  function editQueued(sid, queuedId, text) {
    return mutateQueued(sid, queuedId, "edit", text);
  }

  // ── Pinvou v4 召唤式检阅:Boss 主动呼叫,审当前 session 前面的工作 ──
  // 纯召唤、不替 Boss 决策。
  // 审查卡进 chatItems(当前会话可见);跨会话持久化(进 messages/独立存储)是后续增强。
async function summonPinvou(focus, mode) { return pinvouSharedtauriChat().summonPinvou(focus, mode); }

  // 通盘体检(覆盖镜头):查产物"全不全"=缺哪些完整性维度。独立入口,走 mode=coverage。
function inspectPinvou(focus) { return pinvouSharedtauriChat().inspectPinvou(focus); }

  // B2: 审查卡进 sidecar 时间线(pos=当前 messages 数),落盘。同 recordPersonaEvent
  // 范式,**不进 messages/LLM**;rerenderFromMessages 按 pos 插回,切会话/重载不丢。
function recordPinvouReview(review, seq) { return pinvouSharedtauriChat().recordPinvouReview(review, seq); }

  // §2 按勾选裁决:resolution 已由前端写回 review 对象(引用→sidecar),这里持久化 +
  // 把勾「让AI改」的条目走 B1 发定向修订指令(只改对应段落、禁全文重写)。Boss 驾驶,非自动。
async function resolvePinvouReview(resolutions, actions, expectedMode) { return pinvouSharedtauriChat().resolvePinvouReview(resolutions, actions, expectedMode); }

  // 整卡跳过:Boss 看了不处理这次检阅 → 直接关窗(sidecar entry 留着、无 resolution,无害)。
function dismissPinvouReview() { return pinvouSharedtauriChat().dismissPinvouReview(); }
  // 把当前 session 的审查时间线(含勾选写回的 resolution)重新落盘。返回 promise 供 await。
function persistPinvouReviews() { return pinvouSharedtauriChat().persistPinvouReviews(); }

  // Mid-turn inject channel (thin wrapper over the steer_chat command).
  // steer_id contract: steer_chat resolves with an opaque steer_id (the pool
  // stamps the engine generation onto the foundation's ordinal id, e.g.
  // "e173…-steer-3", so ids stay unambiguous across engine rebuilds) on
  // success and rejects when the session does not exist or the engine is not
  // running. Plain sends while busy go through here (see sendMessage);
  // remote control and other hosts may use it too.
  async function steer(sid, content, lateChip) {
    safeConsoleInfo("[pinvou3][chat-ui] steer start", { sid, len: (content || "").length });
    // The backend bounds this invoke itself (STEER_CHAT_TIMEOUT, 20s in
    // app/commands/chat.rs): a wedged engine fails the invoke with the
    // specific nothing-enqueued diagnosis instead of leaving it unsettled
    // forever. The frontend timeout below stays as defense in depth for
    // the case the backend bound cannot see (engine accepted the steer,
    // then wedged before the chip resolves). Bind checked requests to the
    // observed turn and preserve late acceptance reconciliation.
    const expectedTurnGeneration = lateChip?.expectedTurnGeneration;
    const invokePromise = invoke("steer_chat", {
      sessionId: sid,
      content: String(content || ""),
      ...(expectedTurnGeneration === undefined ? {} : { expectedTurnGeneration }),
    });
    let timeoutId = null;
    let timedOut = false;
    const timeout = new Promise(function (_, reject) {
      timeoutId = setTimeout(function () {
        timedOut = true;
        reject(new Error("steer_chat timed out"));
      }, STEER_INVOKE_TIMEOUT_MS);
    });
    let steerId;
    // Review P1-2: a late invoke success after the timeout — the engine has
    // accepted the original message and may inject it at a later step
    // boundary, duplicating delivery against the user's resend of the
    // restored text. Every late success triggers a compensating withdrawal:
    // if not yet injected it will never inject (the foundation's withdrawn
    // marker is idempotent, exactly one SteerDropped). The late steer_id is
    // also linked back to the chip that produced the steer (when it is still
    // the held `unconfirmed` chip or its failure callback is still pending),
    // so a late committed removes that chip and renders one bubble and a late
    // dropped releases the hold. If the chip is gone (restored/edited/removed)
    // the withdrawn registration renders a late committed bubble / keeps a
    // dropped silent (same-text dedup with the resend is already handled).
    // Must be registered BEFORE the race — once the race rejects on timeout
    // this function has thrown and no later code runs.
    invokePromise.then(function (lateId) {
      if (!timedOut || lateId == null) return;
      const lateSteerId = String(lateId);
      rememberWithdrawn(sid, lateSteerId, String(content || ""));
      invoke("withdraw_steer", { sessionId: sid, steerId: String(lateId) })
        .catch(function () { /* engine absent = will never inject */ });
      if (!lateChip) return;
      rememberLateSteerAccept(sid, lateChip.id, lateSteerId);
      if (!applyLateSteerAccept(sid, lateChip, lateSteerId)) {
        takeLateSteerAccept(sid, lateChip.id);
      }
    }, function (error) {
      if (!timedOut || typeof lateChip?.expectedTurnGeneration !== "string") return;
      // The checked native admission verdict covers every proven refusal.
      if (classifySteerFailure(error) !== "backend_not_enqueued") return;
      const queue = steeredQueueFor(sid);
      if (!queue || !queue.includes(lateChip) || lateChip.cancelled || lateChip.steerId) return;
      if (lateChip.unconfirmed) {
        settleCheckedSteerRecovery(sid, lateChip, queue, "followUpRequiresResend");
      } else if (lateChip.steered) {
        // The timeout settlement callback may still be awaiting its microtask.
        lateChip.lateCheckedRefused = true;
      }
    }).catch(function () { /* failure presentation remains recoverable on the next notification */ });
    try {
      steerId = await Promise.race([invokePromise, timeout]);
    } finally {
      clearTimeout(timeoutId);
    }
    invokePromise.catch(function () { /* swallow the late rejection after a timeout to avoid unhandledrejection */ });
    safeConsoleInfo("[pinvou3][chat-ui] steer accepted", { sid, steerId });
    return steerId == null ? null : String(steerId);
  }

  // Steer chip settle watchdog (engine reclaim / wedge fallback, fifth
  // review round): once the steerId is backfilled, an engine reclaim (30min
  // idle / model switch / multi-agent toggle — the forwarder aborts first and
  // the SteerDropped is lost) or a wedge inside the "after the last drain,
  // before finish" window means committed/dropped never arrive, and the
  // steered queue head makes flushQueued yield forever — the session can
  // never send again. When the watchdog fires it withdraws (25s transport
  // timeout, aligned with steer/cancel) and awaits the outcome:
  //   retired = the engine confirms the copy will never inject; degrade the
  //     chip to a plain queue entry consumed by flushQueued;
  //   not_pending = already committed with the event lost; a degrade+resend
  //     would duplicate delivery — remove the chip and restore the draft
  //     (sixth review round, aligned with the zap path's outcome semantics);
  //   timeout or Err (invoke rejection, typically a reclaimed engine) = the
  //     withdrawal state is unproven (the steer may already be committed
  //     while only the response path is wedged — JensenChen28 review #2 —
  //     and a reclaimed engine must not replay minutes-old background
  //     messages, self-review P1-3) — remove the chip and restore the text
  //     to the owning session; resending is the user's call.
  // 60s rather than a symmetric 25s: during long tool calls (minute-scale
  // shells) a steer legitimately waits for the next step boundary, and a
  // shorter watchdog would falsely degrade a healthy engine's steer into an
  // independent next-round send.
  const STEER_SETTLE_WATCHDOG_MS = 60000;

  // Shared scaffold for the two steer watchdogs below: each owns a
  // per-sid → { steerId: timerId } timeout map. arm() lazily creates the sid
  // bucket and registers a self-clearing timer (STEER_SETTLE_WATCHDOG_MS)
  // whose callback runs onFire(sid, steerId, item); clear() cancels a pending
  // timer. The original arm/clear entry points are kept so call sites and
  // semantics stay unchanged.
  function createSteerWatchdog(onFire) {
    const timers = {}; // sid -> { steerId: timerId }
    function clear(sid, steerId) {
      const byId = timers[sid];
      if (!byId || !byId[steerId]) return;
      clearTimeout(byId[steerId]);
      delete byId[steerId];
    }
    function arm(sid, item) {
      const steerId = item.steerId;
      if (!steerId) return;
      let byId = timers[sid];
      if (!byId) {
        byId = Object.create(null);
        timers[sid] = byId;
      }
      byId[steerId] = setTimeout(function () {
        delete byId[steerId];
        onFire(sid, steerId, item);
      }, STEER_SETTLE_WATCHDOG_MS);
    }
    // Session teardown: cancel every pending timer of one sid and drop the
    // bucket (purgeSteerState).
    function purge(sid) {
      const byId = timers[sid];
      if (!byId) return;
      for (const steerId of Object.keys(byId)) clearTimeout(byId[steerId]);
      delete timers[sid];
    }
    // Whether a watchdog timer is currently armed — the zap path probes this
    // BEFORE clear(): an armed reconcile watchdog is the authoritative
    // "never delivered" terminal for a ⚡ zap.
    function isArmed(sid, steerId) {
      return !!(timers[sid] && timers[sid][steerId]);
    }
    return { arm, clear, purge, isArmed };
  }

  const steerSettleWatchdog = createSteerWatchdog(function (sid, steerId, item) {
    const q = steeredQueueFor(sid);
    if (!q || !q.includes(item) || !item.steered || item.steerId !== steerId) return;
    // Withdraw with a bounded await (self-review P1-2): without the 25s race
    // a live-but-wedged engine leaves the chip `steered` forever, blocking
    // the session queue head. Outcome semantics (aligned with the ⚡ path):
    //   "retired" (resolved) = engine copy will never inject, degrade the
    //     chip so flushQueued delivers it as a plain message;
    //   "not_pending" = committed with the event lost; a resend would
    //     duplicate, so remove the chip and restore the text;
    //   timeout = the withdrawal state is UNPROVEN — the steer may already
    //     be committed while only the response path is wedged, so
    //     auto-resending could double-deliver (JensenChen28 review #2);
    //   Err (rejected) = the engine that accepted the steer is gone (pool
    //     lookup), not a wedged response path. A rejection is NOT proof of
    //     non-delivery — the engine may have committed the steer into the
    //     persisted transcript before dying — so neither path resends on
    //     Err any more: the ⚡ path maps it to "withdraw_unreachable" (no
    //     resend, reconcile watchdog), and this autonomous watchdog
    //     restores the text instead — an unattended degrade would make
    //     flushQueued auto-send a message whose commit fate is unknown,
    //     so the user keeps the call. Both outcomes remove the chip and
    //     restore the text; resending is the user's decision.
    // The late commit is still rendered through the withdrawn registration
    // (same-text dedup against a user resend is already handled).
    rememberWithdrawn(sid, steerId, item.text);
    const withdrawPromise = invoke("withdraw_steer", { sessionId: sid, steerId });
    withdrawPromise.catch(function () { /* late rejection after the race settled is expected */ });
    // Sentinels keep a rejected invoke and a transport timeout distinct from
    // junk resolves (harness/legacy backends may resolve null/undefined) —
    // only a real rejection means "engine not present", and only the timeout
    // means "withdrawal state unknown".
    const WITHDRAW_ERR = "engine_err";
    const WITHDRAW_TIMEOUT = "withdraw_timeout";
    const withdrawOutcome = new Promise(function (resolve) {
      const timerId = setTimeout(function () {
        resolve(WITHDRAW_TIMEOUT);
      }, STEER_INVOKE_TIMEOUT_MS);
      withdrawPromise.then(
        function (outcome) { clearTimeout(timerId); resolve(outcome); },
        function () { clearTimeout(timerId); resolve(WITHDRAW_ERR); }
      );
    });
    withdrawOutcome.then(function (outcome) {
      // The chip may have been taken by ×/zap while awaiting: that path owns
      // the text now; restoring/degrading here would resurrect abandoned
      // text (same takeover guard as onSteerFailure).
      const liveQueue = steeredQueueFor(sid);
      if (!liveQueue || !liveQueue.includes(item) || !item.steered || item.steerId !== steerId) return;
      if (typeof item.expectedTurnGeneration === "string") {
        if (outcome === "retired") {
          settleCheckedSteerRecovery(sid, item, liveQueue, "followUpRequiresResend");
        } else {
          // An unresolved withdrawal keeps the known steer identity for a late
          // terminal event, while the held chip is skipped by automatic drain.
          item.unconfirmed = true;
          try {
            runSyncOnSession(sid, () => addSystemItem("⚠️ " + bt("steerFailedQueuedUnconfirmed")));
            notify();
          } catch {
            // The held chip is already retained for reconciliation.
          }
          if (!isBusyFor(sid)) flushQueuedContainingThrow(sid);
        }
        return;
      }
      if ([WITHDRAW_TIMEOUT, WITHDRAW_ERR, "not_pending"].includes(outcome)) {
        // Removal only — the withdrawal state is unproven, so the chip must
        // not degrade into an auto-resend; a refs-only message restores
        // nothing, and restoreSteerWithNotice then emits the unconfirmed
        // variant instead of claiming a restoration (round-8 M1).
        liveQueue.splice(liveQueue.indexOf(item), 1);
        restoreSteerWithNotice(sid, item.text, "steerFailedUnconfirmed");
        return;
      }
      item.steered = false;
      item.steerId = null;
      notify();
      // Round-33 review M1 (family): contain the drain throw — this is the
      // tail of a detached withdrawal completion, so an escape would become
      // an unhandled rejection; the parked head waits for the next trigger.
      if (!isBusyFor(sid)) {
        flushQueuedContainingThrow(sid);
      }
    });
  });
  function clearSteerSettleWatchdog(sid, steerId) {
    steerSettleWatchdog.clear(sid, steerId);
  }
  function armSteerSettleWatchdog(sid, item) {
    steerSettleWatchdog.arm(sid, item);
  }

  // Zap-path not_pending reconciliation watchdog (foundation contract:
  // NotPending is not proof of delivery — the host must wait for a
  // reconciling terminal event). If committed/dropped is lost to an engine
  // reclaim, restore the text to the composer with a notice after 60s instead
  // of treating an uncertain message as delivered. When the event arrives
  // normally, the settle function clears the watchdog (committed renders the
  // bubble / dropped is silent) and the watchdog later no-ops.
  const outcomeReconcileWatchdog = createSteerWatchdog(function (sid, steerId) {
    const text = takeWithdrawn(sid, steerId);
    if (text === undefined) return; // already reconciled (a settle consumed the registration)
    // The reconcile window closed here: drop any zap claim that is still
    // open so a late duplicate dropped event cannot fire a second, false
    // recovery notice after this expiry already restored the text.
    clearZapReconcileClaim(sid, steerId);
    // Session-scoped restore (draftEpoch bump for the owning session when
    // active) instead of a global prefill that overwrites other restores;
    // the notice routes on the restore verdict — a refs-only message
    // restores nothing and reports the unconfirmed variant (round-8 M1).
    restoreSteerWithNotice(sid, text, "steerFailedUnconfirmed");
  });
  function clearOutcomeReconcileWatchdog(sid, steerId) {
    outcomeReconcileWatchdog.clear(sid, steerId);
  }
  function armOutcomeReconcileWatchdog(sid, item) {
    outcomeReconcileWatchdog.arm(sid, item);
  }

  // Pending steer-event stash: chat:steer_committed / chat:steer_dropped can
  // arrive before invoke("steer_chat") resolves (an extremely fast engine
  // commits and the event is dispatched first); the chip has no backfilled
  // steerId yet and cannot match. Stash steer_id → outcome per session and
  // settle immediately when the chip's id is backfilled (sendMessage's
  // steer().then). If the user removes the chip via × before backfill, the
  // stash entry lingers — negligible volume, unique steer_ids, acceptable.
  // Steer settlement side table (sid → chipId → promise): the steer_chat
  // settlement doubles as the ⚡ gate but is NOT subscription state. The chat
  // slice's snapshot validator only accepts arrays/plain objects/JSON scalars,
  // so parking the promise on the queued chip made every notify() throw and
  // froze all streaming updates until the chip left the queue. Entries
  // self-delete once settled; the zap takes (and deletes) its entry before
  // awaiting — whoever holds the promise reference keeps it either way.
  const steerSettlements = {};
  function rememberSteerSettlement(sid, chipId, settlement) {
    let byId = steerSettlements[sid];
    if (!byId) {
      byId = Object.create(null);
      steerSettlements[sid] = byId;
    }
    byId[chipId] = settlement.finally(function () { delete byId[chipId]; });
  }
  function takeSteerSettlement(sid, chipId) {
    const byId = steerSettlements[sid];
    if (!byId) return null;
    const settlement = byId[chipId] || null;
    if (settlement) delete byId[chipId];
    return settlement;
  }

  // Late steer_chat accepts after the frontend transport timeout: the engine
  // may still emit committed/dropped for that steer_id. Link the id back to
  // the chip that produced the steer (sid -> chipId -> steerId) so those
  // events settle the held chip cleanly: committed removes the chip and
  // renders a single bubble, dropped releases the hold (restore or degrade).
  const lateSteerAccepts = {};
  function rememberLateSteerAccept(sid, chipId, steerId) {
    if (!sid || chipId == null || !steerId) return;
    let byChip = lateSteerAccepts[sid];
    if (!byChip) {
      byChip = Object.create(null);
      lateSteerAccepts[sid] = byChip;
    }
    byChip[chipId] = steerId;
  }
  function peekLateSteerAccept(sid, chipId) {
    const byChip = lateSteerAccepts[sid];
    if (!byChip || chipId == null) return null;
    return byChip[chipId] || null;
  }
  function takeLateSteerAccept(sid, chipId) {
    const steerId = peekLateSteerAccept(sid, chipId);
    if (steerId) delete lateSteerAccepts[sid][chipId];
    return steerId;
  }
  function applyLateSteerAccept(sid, item, steerId) {
    if (!sid || !item || !steerId) return false;
    const queue = steeredQueueFor(sid);
    if (!queue || !queue.includes(item) || item.cancelled) return false;
    if (!item.steered && item.unconfirmed && !item.steerId) {
      takeLateSteerAccept(sid, item.id);
      item.steered = true;
      item.steerId = steerId;
      if (typeof item.expectedTurnGeneration !== "string") delete item.unconfirmed;
      notify();
      settlePendingSteerEvent(sid, item);
      if (findSteerChipIndex(sid, steerId) >= 0) {
        armSteerSettleWatchdog(sid, item);
      }
      return true;
    }
    if (item.steered && !item.steerId) {
      // The timeout failure callback hasn't degraded the chip yet: keep the
      // pending link for onSteerFailure to apply instead of clobbering it.
      return true;
    }
    return false;
  }

  const pendingSteerEvents = {};
  // Cap (sixth review round P2): remotely injected steer events may never
  // have a local chip to consume them; the stash must not grow unbounded —
  // evict the oldest by insertion order past the cap (steer_id string keys,
  // Objects preserve insertion order).
  const PENDING_STEER_EVENT_CAP = 64;
  function stashSteerEvent(sid, steerId, kind) {
    let byId = pendingSteerEvents[sid];
    if (!byId) {
      byId = Object.create(null);
      pendingSteerEvents[sid] = byId;
    }
    byId[steerId] = kind;
    const keys = Object.keys(byId);
    if (keys.length > PENDING_STEER_EVENT_CAP) delete byId[keys[0]];
  }
  function takeSteerEvent(sid, steerId) {
    const byId = pendingSteerEvents[sid];
    if (!byId || !byId[steerId]) return null;
    const kind = byId[steerId];
    delete byId[steerId];
    return kind;
  }
  // Steers we withdrew ourselves (chip optimistically removed): a later
  // dropped = withdrawal effective, stay silent (no duplicate notice); a
  // later committed = withdrawal too late (already injected), the engine wins
  // and the stashed text renders a bubble. Key = steer_id, value = message
  // text.
  const withdrawnSteers = {};
  // Committed steers whose persisted position has not been captured yet
  // (sid → [{ text }]). The settle event can arrive before the forwarder
  // finishes persisting the injection, so the capture retries on each
  // chat:transcript_committed (guaranteed to follow the persist).
  const pendingSteerPositions = {};
  // On session delete/eviction, clear that session's steer intermediates:
  // stashed events / withdrawn texts (they contain user message text that
  // must not outlive the deleted session) / the in-flight interrupt flag.
  // Engine-side leftovers are covered by the foundation's
  // SyncSession/Shutdown SteerDropped; the frontend need not wait for events.
  function purgeSteerState(sid) {
    delete pendingSteerEvents[sid];
    delete lateSteerAccepts[sid];
    delete withdrawnSteers[sid];
    delete pendingSteerPositions[sid];
    delete interruptInFlight[sid];
    delete queueMutationInFlight[sid];
    delete queueMutationTerminals[sid];
    delete zapReconcileClaims[sid];
    delete steerSettlements[sid];
    steerSettleWatchdog.purge(sid);
    outcomeReconcileWatchdog.purge(sid);
  }

  function rememberWithdrawn(sid, steerId, text) {
    let byId = withdrawnSteers[sid];
    if (!byId) {
      byId = Object.create(null);
      withdrawnSteers[sid] = byId;
    }
    byId[steerId] = String(text || "");
  }
  function takeWithdrawn(sid, steerId) {
    const byId = withdrawnSteers[sid];
    // biome-ignore lint/suspicious/noPrototypeBuiltins: repo pins ES2021; the prototype-safe hasOwnProperty.call is the idiom, Object.hasOwn is ES2022
    if (!byId || !Object.prototype.hasOwnProperty.call(byId, steerId)) return;
    const text = byId[steerId];
    delete byId[steerId];
    return text;
  }
  function steeredQueueFor(sid) {
    return sid === state.activeSessionId
      ? state.queued
      : (sessionStates[sid] && sessionStates[sid].queued);
  }
  // A committed steer is persisted by the Rust forwarder as a plain display
  // copy (no <turn_meta> tail, same shape as admissions since the
  // persistence alignment). The reload projection can therefore no longer
  // recognize it from the transcript; record its position in the
  // steered-messages sidecar instead. The persisted position is learned
  // from a load_session snapshot: the steer is the latest same-text user
  // message, matched from the tail so older same-text history never
  // mispairs (same tail-alignment rule as the legacy fallback below).
  function noteSteerCommittedForPosition(sid, text) {
    text = String(text || "");
    if (!sid || !text) return;
    const pending = pendingSteerPositions[sid] || [];
    pending.push({ text });
    pendingSteerPositions[sid] = pending;
    captureSteerPositions(sid);
  }
  function captureSteerPositions(sid) {
    const pending = pendingSteerPositions[sid];
    if (!sid || !pending || !pending.length) return;
    const scanned = pending.length;
    invoke("load_session", { id: sid, setActive: false }).then(function (saved) {
      const messages = saved && Array.isArray(saved.messages) ? saved.messages : [];
      const used = Object.create(null);
      const found = [];
      const remaining = [];
      pending.slice(0, scanned).forEach(function (entry) {
        let index = -1;
        for (let i = messages.length - 1; i >= 0; i--) {
          if (used[i]) continue;
          const m = messages[i];
          if (!m || m.role !== "user") continue;
          const content = Array.isArray(m.content) ? m.content : [];
          if (userMessageDisplayText(content, true) === entry.text) { index = i; break; }
        }
        if (index < 0) {
          remaining.push(entry);
          return;
        }
        used[index] = true;
        found.push({ pos: index, text: entry.text });
      });
      // Entries appended while the snapshot was in flight live beyond
      // `scanned` in the same array; keep them alongside the unmatched.
      const current = pendingSteerPositions[sid] || [];
      pendingSteerPositions[sid] = [...remaining, ...current.slice(scanned)];
      if (found.length) recordSteeredMessages(sid, found);
    }).catch(function () { /* snapshot unavailable: retried on the next transcript_committed */ });
  }
  function findSteerChipIndex(sid, steerId) {
    const q = steeredQueueFor(sid);
    if (!q) return -1;
    for (let i = 0; i < q.length; i++) {
      if (q[i] && q[i].steered && q[i].steerId && q[i].steerId === steerId) return i;
    }
    return -1;
  }
  // Withdraw a steered chip: with an id → invoke withdraw_steer immediately
  // and register (an Err means the engine is absent — the message never
  // entered it, local removal suffices); without a backfilled id (invoke in
  // flight) → set the cancelled flag; the backfill callback in sendMessage
  // fires the withdrawal later.
  function withdrawSteerChip(sid, item) {
    if (!item || !item.steered) return;
    if (!item.steerId) {
      item.cancelled = true;
      return;
    }
    if (!sid) return;
    clearSteerSettleWatchdog(sid, item.steerId);
    rememberWithdrawn(sid, item.steerId, item.text);
    invoke("withdraw_steer", { sessionId: sid, steerId: item.steerId })
      .catch(function () { /* engine absent = message never entered the engine, nothing to do */ });
  }
  // Immediate settlement when the event arrives before the chip's steerId
  // backfill.
  function settlePendingSteerEvent(sid, item) {
    if (!item || !item.steerId) return;
    const kind = takeSteerEvent(sid, item.steerId);
    if (!kind) return;
    // The chip may already be removed by the user's ×: drop the event result
    // if it is no longer queued.
    if (findSteerChipIndex(sid, item.steerId) < 0) return;
    if (kind === "committed") settleSteerCommitted(sid, item.steerId);
    else settleSteerDropped(sid, item.steerId);
  }
  // chat:steer_committed settlement: the chip becomes a user bubble. When
  // no chip is found: if we withdrew it ourselves (too late, already
  // injected) → the engine wins, render the bubble; otherwise stash and
  // settle after the id backfill via settlePendingSteerEvent.
  function settleSteerCommitted(sid, steerId) {
    clearSteerSettleWatchdog(sid, steerId);
    clearOutcomeReconcileWatchdog(sid, steerId);
    // A committed terminal closes the zap reconcile window too: a late
    // duplicate dropped event must not fire a recovery notice for a message
    // that was actually delivered.
    clearZapReconcileClaim(sid, steerId);
    recordQueueMutationTerminal(sid, steerId, "committed");
    if (findSteerChipIndex(sid, steerId) < 0) {
      const withdrawnText = takeWithdrawn(sid, steerId);
      if (withdrawnText !== undefined) {
        runSyncOnSession(sid, function () {
          // The zap success path's doSendFor already rendered the same-text
          // bubble → skip to avoid duplication (tiny race window).
          let lastUser = null;
          for (let i = state.chatItems.length - 1; i >= 0; i--) {
            if (state.chatItems[i] && state.chatItems[i].type === "user") { lastUser = state.chatItems[i]; break; }
          }
          if (lastUser && lastUser.text === withdrawnText) return;
          const steerBuffer = getBuffer(sid);
          addChatItem({ type: "user", text: withdrawnText, time: timeStr(), steeredMidTurn: true, runtimeContextUpdatesBefore: (steerBuffer && steerBuffer.runtimeContextUpdatesPending) || 0 });
          if (steerBuffer) steerBuffer.runtimeContextUpdatesPending = 0;
        });
        // A committed event means the engine injected the message regardless
        // of which path rendered the bubble: the persisted position must be
        // recorded either way (re-recording is idempotent per pos).
        noteSteerCommittedForPosition(sid, withdrawnText);
        notify();
        return;
      }
      stashSteerEvent(sid, steerId, "committed");
      return;
    }
    let checkedSteer = false;
    // A late-linked chip also registered a withdrawn fallback; the chip owns
    // this settlement, so drop the stale fallback entry.
    takeWithdrawn(sid, steerId);
    runSyncOnSession(sid, function () {
      const q = steeredQueueFor(sid);
      const index = findSteerChipIndex(sid, steerId);
      if (!q || index < 0) return;
      const item = q[index];
      checkedSteer = typeof item.expectedTurnGeneration === "string";
      q.splice(index, 1);
      // The message is already in the engine transcript; the bubble renders
      // the chip text and transcript_committed later syncs state.messages to
      // the authoritative version. steeredMidTurn tells the conversation
      // projection this is a mid-turn injection, not a turn admission — it
      // must not consume a timing record or carry a phantom lifecycle badge.
      state.chatItems = state.chatItems.filter(function (ci) {
        return (!ci.turnErrorNotice || globalThis.PinvouModelRecovery?.isActiveChildRecoveryNotice?.(ci)) && !ci.authoritySyncNotice;
      });
      const steerBuffer = getBuffer(sid);
      addChatItem({ type: "user", text: item.text, time: timeStr(), steeredMidTurn: true, runtimeContextUpdatesBefore: (steerBuffer && steerBuffer.runtimeContextUpdatesPending) || 0 });
      if (steerBuffer) steerBuffer.runtimeContextUpdatesPending = 0;
      noteSteerCommittedForPosition(sid, item.text);
    });
    if (checkedSteer && !isBusyFor(sid)) flushQueuedContainingThrow(sid);
    notify();
  }
  // chat:steer_dropped settlement: remove the chip + notice. Our own
  // withdrawals (chip optimistically removed) stay silent — no duplicate
  // notice.
  function settleSteerDropped(sid, steerId) {
    clearSteerSettleWatchdog(sid, steerId);
    // Probe the zap reconcile watchdog BEFORE clearing it: a dropped event
    // landing while it is armed is the authoritative "never delivered"
    // terminal for a ⚡ zap whose withdraw answered not_pending or timed out
    // (the foundation reports NotPending for ids that already settled, and
    // the async dropped event routinely lands after the invoke response).
    // The silent path below is only correct for a × removal, where silence
    // means "the user deleted the text"; for a zap it would dismantle both
    // safety nets and silently lose the message.
    const zapReconciling = outcomeReconcileWatchdog.isArmed(sid, steerId);
    clearOutcomeReconcileWatchdog(sid, steerId);
    if (findSteerChipIndex(sid, steerId) < 0) {
      if (recordQueueMutationTerminal(sid, steerId, "dropped")) {
        // detachQueuedForMutation owns this copy. Keep the user's text in its
        // detached item so a racing not_pending/timeout can consume this
        // authoritative terminal and explicitly restore the original text.
        return;
      }
      if (takeZapReconcileClaim(sid, steerId)) {
        // A zap is mid-withdraw on this exact steer: the dropped terminal is
        // the authoritative non-delivery proof for the chip the zap already
        // removed — recover immediately (failure notice + session-scoped
        // restore) instead of silently consuming the withdrawn registration
        // here and leaving the zap's own reconcile to find nothing later.
        // The notice keys on the restore verdict: a restored text reads the
        // "restored to the input" variant, and only a text that restores
        // nothing (attachment-only chip, missing background buffer) reads
        // the lost variant — claiming "could not be restored" while the text
        // sits back in the composer invites a duplicate send.
        const claimedText = takeWithdrawn(sid, steerId) || "";
        const restored = restoreSteerText(sid, claimedText);
        runSyncOnSession(sid, function () {
          addSystemItem("⚠️ " + bt(restored ? "steerFailed" : "steerFailedLost"));
        });
        notify();
        return;
      }
      const withdrawnText = takeWithdrawn(sid, steerId);
      if (withdrawnText !== undefined) {
        if (zapReconciling) {
          // Same recovery as the reconcile watchdog expiry: the dropped
          // event just made the expiry unnecessary by proving
          // non-delivery. The chip is already gone, so a refs-only message
          // has nothing left to keep — the notice names that honestly
          // instead of claiming a restoration (round-8 M1).
          restoreSteerWithNotice(sid, withdrawnText, "steerFailedLost");
        }
        return;
      }
      stashSteerEvent(sid, steerId, "dropped");
      return;
    }
    // Restore FIRST, splice only on success (the onSteerFailure round-6 M1
    // pattern, engine-drop edition): a refs-only message strips to nothing
    // and restores nothing — splicing it unconditionally would consume the
    // chip while the composer chips were already consumed at dispatch,
    // losing the message entirely (nothing queued, nothing restored). The
    // not-restored chip degrades to a plain queued entry re-sent by
    // flushQueued, and the notice says that honestly.
    const dropQueue = steeredQueueFor(sid);
    const dropIndex = dropQueue ? findSteerChipIndex(sid, steerId) : -1;
    if (dropIndex >= 0) {
      takeWithdrawn(sid, steerId);
      const item = dropQueue[dropIndex];
      if (typeof item.expectedTurnGeneration === "string") {
        settleCheckedSteerRecovery(sid, item, dropQueue, "followUpRequiresResend");
        return;
      }
      const restored = restoreSteerText(sid, item.text);
      runSyncOnSession(sid, function () {
        const q = steeredQueueFor(sid);
        const index = q ? findSteerChipIndex(sid, steerId) : -1;
        if (!q || index < 0) return;
        if (restored) {
          q.splice(index, 1);
          addSystemItem("⚠️ " + bt("steerDropped"));
        } else {
          makeQueuedItemLocal(q[index]);
          addSystemItem("⚠️ " + bt("steerDroppedQueued"));
        }
      });
      // The turn already ended (that is what "dropped" means here): nothing
      // will retrigger the flush — compensate on BOTH verdicts like
      // onSteerFailure does (round-20 M1: the restored branch also spliced
      // the steered queue head, and its chat:done flush was consumed by the
      // steer).
      // Round-33 review M1 (family): contain the compensation drain's
      // entry-arm rethrow so the trailing notify below still runs — the
      // chip state changed above and the render must converge.
      if (!isBusyFor(sid)) {
        flushQueuedContainingThrow(sid);
      }
    }
    notify();
  }
  // Mid-turn INTERRUPT: break the current AI step and start a new turn
  // immediately. Unlike steer (which waits for the next step boundary without
  // interrupting tool calls), interrupt cancels the current turn right away,
  // starts a new one, and the message goes through the chat command path.
  //
  // Event-driven synchronization: instead of polling state.busy we await the
  // chat:done event itself. state.busy is set to false synchronously inside
  // the chat:done handler, so the event firing means the turn lifecycle has
  // finished cancel + cleanup and a new turn can be reserved safely. A 25s
  // fallback timeout covers long tool chains (avoids a hanging cancel; 5s is
  // too short for long tool-chain teardown and would trip the failure
  // recovery path too early).
  //
  // Generation matching (P0-B): the chat:done payload carries the backend
  // turn identity (generation); only the target turn resolves the wait —
  // late terminal events from old turns or other turns' terminals cannot
  // unlock it early. Legacy backends (no generation field) degrade to the
  // old sid-only matching.
  // Return value: true = the target turn's terminal was actually observed
  // (chat:done / busy cleared); false = fallback timeout. Callers use this to
  // distinguish "safe to reserve" from "cancel unwind still in progress".
  // chat:done watcher (review P2): on interrupt, register and buffer BEFORE
  // cancel — the old implementation listened only after cancel returned, so
  // events landing in the "cancel returned → listener registered" gap were
  // missed and terminal=false caused a pointless 25s wait. The watcher
  // buffers every done for the session (with generation); waitFor checks the
  // buffer first, then waits for future events; cancel() unsubscribes and
  // clears. Without an event channel (tests / web mode) it returns null and
  // the caller falls back to waitForChatDone's busy polling.
  function createChatDoneWatcher(sid) {
    if (!TAURI || !TAURI.event || typeof TAURI.event.listen !== "function") return null;
    const buffered = [];
    const waiters = [];
    let unlisten = null;
    let closed = false;
    // Same policy as waitForChatDone: if either side lacks a generation
    // (legacy backend), degrade to sid-only matching.
    function matches(generation, observed) {
      if (generation == null || observed == null) return true;
      return Number(observed) === Number(generation);
    }
    function onEvent(e) {
      if (!e || !e.payload || e.payload.session_id !== sid) return;
      const gen = e.payload.generation == null ? null : Number(e.payload.generation);
      buffered.push(gen);
      for (let i = waiters.length - 1; i >= 0; i--) {
        if (matches(waiters[i].generation, gen)) {
          waiters.splice(i, 1)[0].finish(true);
        }
      }
    }
    const listenPromise = TAURI.event.listen("chat:done", onEvent);
    if (listenPromise && typeof listenPromise.then === "function") {
      listenPromise.then(function (un) {
        if (closed) { try { un(); } catch { /* already gone */ } return; }
        unlisten = un;
      }).catch(function () {});
    }
    return {
      // The gap is only truly closed once the registration promise settles;
      // callers await this before cancel.
      ready: listenPromise && typeof listenPromise.then === "function"
        ? listenPromise.then(function () {}).catch(function () {})
        : Promise.resolve(),
      waitFor: function (generation, timeoutMs) {
        if (closed) return Promise.resolve(false);
        if (buffered.some(function (gen) { return matches(generation, gen); })) {
          return Promise.resolve(true);
        }
        return new Promise(function (resolve) {
          const w = {
            generation,
            timer: null,
            finish: function (observed) {
              if (w.timer) { clearTimeout(w.timer); w.timer = null; }
              resolve(observed);
            },
          };
          w.timer = setTimeout(function () {
            const idx = waiters.indexOf(w);
            if (idx >= 0) waiters.splice(idx, 1);
            w.finish(false);
          }, timeoutMs);
          waiters.push(w);
        });
      },
      cancel: function () {
        closed = true;
        if (unlisten) { try { unlisten(); } catch { /* already gone */ } unlisten = null; }
        for (const w of waiters.splice(0)) w.finish(false);
      },
    };
  }

  function waitForChatDone(sid, generation, timeoutMs) {
    return new Promise(function (resolve) {
      let timer = null;
      let resolved = false;
      let unlisten = null;
      function done(observed) {
        if (resolved) return;
        resolved = true;
        if (timer) { clearTimeout(timer); timer = null; }
        if (unlisten && typeof unlisten === "function") {
          try { unlisten(); } catch { /* unlisten may already be gone */ }
          unlisten = null;
        }
        resolve(observed === true);
      }
      // Subscribe to webview events directly via TAURI.event.listen; resolve
      // after matching the sid. Tauri 2's listen returns
      // Promise<UnlistenFn> and invokes the callback as events arrive.
      if (TAURI && TAURI.event && typeof TAURI.event.listen === "function") {
        const p = TAURI.event.listen("chat:done", function (e) {
          if (!e || !e.payload || e.payload.session_id !== sid) {
            return;
          }
          const payloadGeneration = e.payload.generation;
          if (generation != null && payloadGeneration != null &&
              Number(payloadGeneration) !== Number(generation)) {
            return;
          }
          done(true);
        });
        if (p && typeof p.then === "function") {
          p.then(function (un) {
            // The listen promise may resolve after the timeout/event:
            // unsubscribe immediately in that case, otherwise one listener
            // leaks each time (the resolved guard makes it harmless but they
            // accumulate).
            if (resolved) { try { un(); } catch { /* already unlistened */ } return; }
            unlisten = un;
          }).catch(function () {});
        }
      } else {
        // Fallback: poll busy (test environments or web mode).
        const deadline = Date.now() + timeoutMs;
        const poll = function () {
          if (resolved) return;
          if (!isBusyFor(sid)) { done(true); return; }
          if (Date.now() >= deadline) { done(false); return; }
          setTimeout(poll, 50);
        };
        poll();
      }
      timer = setTimeout(function () {
        done(false);
      }, timeoutMs);
    });
  }

  // Withdraw an engine-side steer with a bounded outcome await (25s transport
  // timeout, aligned with steer/cancel). The withdrawn registration happens
  // BEFORE the await so a late committed renders the bubble through it.
  // Outcomes (foundation contract / JensenChen28 review #2 / zhuowp re-review
  // P1-1):
  //   "retired" (resolve) = the engine confirms the copy is marked withdrawn
  //     and will never inject — the caller may safely resend;
  //   "not_pending" (resolve) = already committed/settled — never resend;
  //   "withdraw_timeout" = unresolved, proves nothing either way — the caller
  //     must not resend and defers to its reconcile path;
  //   "withdraw_unreachable" (invoke rejection, e.g. the engine was reclaimed)
  //     = the engine that accepted this steer is gone — it may have committed
  //     the steer into the persisted transcript before dying, so a rejection
  //     is NOT proof of non-delivery and must not be treated as "retired".
  //     No resend; defer to the reconcile path (late committed → bubble /
  //     dropped → silent / event lost → text restored after 60s).
  //   The one genuinely safe-to-resend rejection is the steer_chat invoke's
  //   own deterministic rejection (handled by the zap gate): that engine never
  //   accepted anything.
  async function withdrawSteerOutcome(sid, steerId, text) {
    clearSteerSettleWatchdog(sid, steerId);
    rememberWithdrawn(sid, steerId, text);
    const withdrawPromise = invoke("withdraw_steer", { sessionId: sid, steerId });
    withdrawPromise.catch(function () { /* late rejection after the race settled is expected */ });
    let withdrawTimerId = null;
    let withdrawTimedOut = false;
    const withdrawTimeout = new Promise(function (_, reject) {
      withdrawTimerId = setTimeout(function () {
        withdrawTimedOut = true;
        reject(new Error("withdraw_steer timed out"));
      }, STEER_INVOKE_TIMEOUT_MS);
    });
    try {
      return await Promise.race([withdrawPromise, withdrawTimeout]);
    } catch {
      return withdrawTimedOut ? "withdraw_timeout" : "withdraw_unreachable";
    } finally {
      clearTimeout(withdrawTimerId);
    }
  }

  async function interruptAndSend(sid, text, displayText, attachments, meta, restrictTools, expectedMode) {
    safeConsoleInfo("[pinvou3][chat-ui] interrupt-and-send start", { sid });
    interruptInFlight[sid] = true;
    try {
      // 1) Cancel the current turn. cancel_generation returns CancelOutcome
      //    { generation, terminal }: terminal=true (the claim path's terminal
      //    already confirmed by cancel itself / target turn already over /
      //    idle) → no event wait needed; false → wait for the chat:done
      //    carrying the target generation (event-driven).
      //    This closes two deterministic races: the claim path emits chat:done
      //    before cancel returns (a listener would always miss it), and a
      //    cancel no-op right after natural turn end produces no event — in
      //    both cases the frontend cannot converge by waiting for events and
      //    only the command's return value confirms the terminal.
      // Busy is judged per sid (the user may switch sessions during the
      // await; state.busy would be misleading).
      if (isBusyFor(sid)) {
        // Review P2: register and wait for the listener before cancel,
        // closing the "cancel returns → listen registers" gap where a lost
        // chat:done caused a pointless 25s wait; with a null watcher (no
        // event channel) fall back to busy polling.
        const watcher = createChatDoneWatcher(sid);
        if (watcher) await watcher.ready;
        let outcome = null;
        // The cancel invoke gets the same transport timeout as steer (sixth
        // review round P1): a wedged engine (turn_lock held, not draining)
        // never settles the invoke — this function's finally would never run,
        // interruptInFlight[sid] would never clear and flushQueued would
        // block forever; the zap path's chip is already out of the queue
        // before the call, so its recovery catch would never run either —
        // silent message loss. The 25s timeout fails explicitly and the
        // caller restores the chip/message; a late resolve is harmless (the
        // cancel eventually lands) and a late rejection is swallowed to avoid
        // unhandledrejection.
        const cancelPromise = invoke("cancel_generation", { sessionId: sid, keepInbox: true });
        let cancelTimeoutId = null;
        let cancelTimedOut = false;
        const cancelTimeout = new Promise(function (_, reject) {
          cancelTimeoutId = setTimeout(function () {
            cancelTimedOut = true;
            reject(new Error("cancel_generation timed out"));
          }, STEER_INVOKE_TIMEOUT_MS);
        });
        cancelPromise.catch(function () { /* swallow the late rejection after a timeout */ });
        try {
          // keepInbox=true (interrupt semantics): un-injected steers are kept
          // for the next turn and queued chips are not silently cancelled;
          // the stop button (cancelGeneration) omits the flag, and the
          // backend treats it as false — clearing un-injected steers and
          // emitting chat:steer_dropped.
          outcome = await Promise.race([cancelPromise, cancelTimeout]);
        } catch (e) {
          if (cancelTimedOut) {
            // The timeout throw propagates before the terminal/non-terminal
            // branches below, so it never reaches their watcher.cancel() —
            // release explicitly here to avoid a listener leak.
            if (watcher) watcher.cancel();
            throw e;
          }
          console.warn("[pinvou3][chat-ui] cancel failed before interrupt", e);
        } finally {
          clearTimeout(cancelTimeoutId);
        }
        const terminal = !!(outcome && outcome.terminal);
        const generation = outcome && outcome.generation;
        if (terminal) {
          if (watcher) watcher.cancel();
        } else {
          // Event-driven wait (P0-B): the backend guarantees the reserve gate
          // is reopened by the time chat:done arrives — no fixed sleep is
          // needed to cover the window. The timeout is only a last resort.
          const observed = watcher
            ? await watcher.waitFor(generation, 25000)
            : await waitForChatDone(sid, generation, 25000);
          if (watcher) watcher.cancel();
          if (!observed && isBusyFor(sid)) {
            // 25s fallback timeout with the session still busy: the cancel
            // unwind is unfinished and doSendFor would reliably hit
            // session_turn_in_progress. interruptAndSend is internal to the
            // bridge now (only the queued-chip zap path calls it); the caller
            // restores the message (the UI's zap/chip paths all have recovery
            // catches) — fail explicitly without sending. Never silently drop
            // a message. If the session is no longer busy (the listener
            // missed the event but the turn actually ended), proceed with
            // the send.
            throw new Error(
              "interrupt-and-send: cancel did not reach terminal within 25s and session is still busy; message not sent"
            );
          }
        }
      }
      // 2) Do not clear the queue wholesale: interrupting only abandons the
      //    current turn's progress and keeps the user's other queued messages
      //    (remotely injected steers are kept for the next turn by the
      //    engine-side keepInbox semantics).
      // 3) Attachments are passed along by the caller (a queued chip's
      //    attachments are already in payload form).
      const attachmentPayload = attachments || [];
      // 4) Actually send the new message; on failure the caller owns
      //    recovery (chip zap restores back into the queue overlay).
      const result = await doSendFor(sid, text, displayText, attachmentPayload, meta, restrictTools, true, expectedMode, expectedMode !== undefined);
      return result;
    } finally {
      interruptInFlight[sid] = false;
    }
  }

  // Zap-send a queued chip: remove it from the queue (its attachments go
  // out with the message, no discard) and run the interruptAndSend cancel +
  // doSendFor chain. While busy this interrupts the current generation; when
  // not busy (queue leftover not yet consumed by flushQueued) it sends
  // directly without cancelling.
  // A steered chip first withdraws the engine-side copy and awaits an
  // explicit outcome (review P1-1): retired = the engine copy is marked
  // withdrawn and will never inject, safe to resend; not_pending = already
  // committed (injection done/in flight), must not resend — the bubble comes
  // from the late or stashed steer_committed (the engine wins; same-text
  // dedup already handled).
  // On failure the message is restored to its original queue position (not
  // the composer) with a notice — the restored chip is degraded to
  // non-steered: the withdrawal was already sent and the engine only settles
  // it at the next drain; keeping steered would make flushQueued yield and
  // the next round would never come (queue deadlock). Engine-side leftovers
  // are bubbled by a late steer_committed, dedup already handled.
  // ⚡ entry, per-sid single-flight (concurrency P2 → entry guard): two
  // overlapping zaps let the second cancel_generation claim the FIRST zap's
  // freshly started turn (the cancel target is snapshotted at command
  // execution) and let flushQueued slip a queued chip between the two
  // interrupts. Reject the second zap with an explicit notice BEFORE it
  // touches the queue; retrying is the user's call. The try/finally brackets
  // the whole zap — including the withdraw-outcome window that precedes the
  // interruptAndSend call, which previously ran unlocked. interruptAndSend
  // keeps its own flag section (it is also a public API for remote hosts,
  // which are expected to serialize their own calls).

  // Settle the fate of a zapped chip whose withdraw outcome forbids resend:
  // route by the stashed terminal event first (a committed renders the
  // bubble; a dropped is the authoritative non-delivery terminal → immediate
  // restore), otherwise defer to the outcome reconcile watchdog.
  function settleZapSkipResend(sid, item) {
    const stashedSteerKind = takeSteerEvent(sid, item.steerId);
    if (stashedSteerKind === "committed") {
      settleSteerCommitted(sid, item.steerId);
      return;
    }
    if (stashedSteerKind === "dropped") {
      // A stashed chat:steer_dropped IS the authoritative "never delivered"
      // terminal for this exact steer_id — the very proof the reconcile
      // watchdog would wait a full window for. Settle now with the same
      // recovery semantics as the watchdog expiry and settleSteerDropped's
      // zap-reconciling branch (failure notice + session-scoped restore);
      // the chip itself was already removed by the zap, so a refs-only
      // message has nothing left to keep — the notice says so (round-8 M1).
      // The window is closed: drop any still-open zap claim so a late
      // duplicate dropped event cannot fire a second, false recovery notice.
      clearZapReconcileClaim(sid, item.steerId);
      const withdrawnText = takeWithdrawn(sid, item.steerId);
      restoreSteerWithNotice(sid, withdrawnText === undefined ? item.text : withdrawnText, "steerFailedLost");
      return;
    }
    armOutcomeReconcileWatchdog(sid, item);
  }

  async function interruptAndSendQueued(sid, queuedId, expectedMode = sessionMode(sid)) {
    if (!["plan", "auto", "yolo"].includes(expectedMode)) {
      runSyncOnSession(sid, function () {
        addSystemItem("⚠️ " + bt("sessionModeChanged"), { turnErrorNotice: true });
      });
      if (state.activeSessionId === sid) await context.refreshActiveMode();
      return false;
    }
    if (interruptInFlight[sid] || queueMutationInFlight[sid]) {
      runSyncOnSession(sid, function () {
        addSystemItem("⚠️ " + bt("interruptBusy"));
      });
      notify();
      return false;
    }
    interruptInFlight[sid] = true;
    try {
      return await runQueuedZap(sid, queuedId, expectedMode);
    } finally {
      interruptInFlight[sid] = false;
    }
  }

  // Only an explicit foundation "retired" (or a deterministic rejection of
  // the steer_chat invoke itself, which never accepted anything) proves
  // resend safety; not_pending / transport timeout / an unreachable engine
  // are all uncertain and defer to the reconcile path (zhuowp re-review
  // P1-1: a reclaimed engine may have committed the steer first).
  function withdrawOutcomeForbidsResend(outcome) {
    return ["not_pending", "withdraw_timeout", "withdraw_unreachable"].includes(outcome);
  }

  // Shared tail of runQueuedZap's withdraw-gated branches: a resend-safe
  // outcome kills the zap's reconcile claim (the old steer id is dead — no
  // window remains); a forbids-resend outcome keeps the claim open for
  // settleSteerDropped until the terminal lands or the watchdog consumes the
  // registration.
  function settleWithdrawOutcomeForZap(sid, steerId, outcome) {
    const forbidsResend = withdrawOutcomeForbidsResend(outcome);
    if (!forbidsResend) clearZapReconcileClaim(sid, steerId);
    return forbidsResend;
  }

  async function runQueuedZap(sid, queuedId, expectedMode) {
    const q = steeredQueueFor(sid);
    if (!q) return false;
    let index = -1;
    for (let i = 0; i < q.length; i++) {
      if (q[i] && q[i].id === queuedId) { index = i; break; }
    }
    if (index < 0) return false; // chip already gone (double click / cancelled) — naturally single-flight
    const item = q[index];
    const requiredVisibleMode = item.requiredVisibleMode;
    if (requiredVisibleMode &&
        (expectedMode !== requiredVisibleMode || sessionMode(sid) !== requiredVisibleMode)) {
      runSyncOnSession(sid, function () {
        addSystemItem(bt("sessionModeChanged"), { turnErrorNotice: true });
      });
      notify();
      return false;
    }
    const precedingIds = new Set(q.slice(0, index).map(entry => entry?.id));
    q.splice(index, 1);
    let skipResend = false;
    let steerSettlement = null;
    if (item.steered && item.steerId && sid) {
      // Register the claim BEFORE the withdraw await: a chat:steer_dropped
      // landing inside that await is the authoritative non-delivery proof
      // for this exact steer, and without the claim settleSteerDropped's
      // chip-absent branch would silently consume the withdrawn
      // registration (rememberWithdrawn ran inside withdrawSteerOutcome)
      // while the reconcile watchdog is armed only after the outcome
      // returns — both safety nets skipped, the message lost.
      beginZapReconcileClaim(sid, item.steerId);
      const outcome = await withdrawSteerOutcome(sid, item.steerId, item.text);
      skipResend = settleWithdrawOutcomeForZap(sid, item.steerId, outcome);
    } else if (item.steered && sid) {
      // steerId not backfilled (steer_chat invoke in flight): the engine may
      // already hold the steer, and a copy parked by this zap's own keepInbox
      // cancel would commit at the new turn's first drain — resending before
      // the engine-side fate is known can deliver the same message twice
      // (display dedup does not cover model input). Gate the resend on the
      // invoke's settlement (bounded by steer()'s own 25s timeout; normally
      // milliseconds):
      //   resolves with an id → withdraw with outcome gating, same rules as
      //     the backfilled branch above;
      //   deterministic rejection of the steer_chat invoke itself (engine/
      //     session gone) → nothing entered the engine, resend normally (the
      //     one rejection that IS safe: no engine ever accepted the steer —
      //     unlike a withdraw_steer rejection, see withdrawSteerOutcome);
      //   transport timeout → delivery state unproven — never blindly send;
      //     restore the text to the composer (steer()'s late-success
      //     compensating withdrawal covers the registered-late case).
      withdrawSteerChip(sid, item); // marks cancelled for the backfill path
      item.zapGate = true; // backfill must not fire its own withdrawal (see onSteerBackfill)
      steerSettlement = takeSteerSettlement(sid, item.id);
    }
    notify();
    if (steerSettlement) {
      const settled = await steerSettlement;
      if (settled && settled.ok && settled.steerId && sid) {
        item.steerId = settled.steerId;
        // Same withdraw-window claim as the backfilled branch above: the
        // settlement await moved past the steer invoke, but the withdraw
        // below has its own window for a dropped terminal to land in.
        beginZapReconcileClaim(sid, settled.steerId);
        const outcome = await withdrawSteerOutcome(sid, settled.steerId, item.text);
        skipResend = settleWithdrawOutcomeForZap(sid, settled.steerId, outcome);
      } else if (settled && !settled.ok && settled.timedOut) {
        // Transport timeout: delivery state unproven — never blindly send;
        // restore the text (steer()'s late-success compensating withdrawal
        // covers the registered-late case). A refs-only message restores
        // nothing and the notice reports the unconfirmed variant.
        restoreSteerWithNotice(sid, item.text, "steerFailedUnconfirmed");
        return true;
      }
      // settled.ok && !settled.steerId (legacy backend, no engine-side
      // identity): nothing withdrawable — fall through and resend; display
      // settlement relies on the transcript-counting fallback.
    }
    if (skipResend) {
      // Already injected (not_pending), withdrawal unresolved (timeout), or
      // the engine that accepted the steer is gone (unreachable) — do not
      // resend in any of them. A committed stashed before the backfill
      // renders the bubble immediately; a late committed renders through the
      // withdrawn registration. None of these outcomes is proof of delivery
      // (foundation contract / JensenChen28 review #2 / zhuowp re-review
      // P1-1): wait for the reconciling event; if it is lost (engine
      // reclaim) the watchdog restores the text to the composer with a notice
      // instead of treating an uncertain message as delivered.
      settleZapSkipResend(sid, item);
      return true;
    }
    try {
      return await interruptAndSend(
        sid,
        item.payloadText == null ? item.text : item.payloadText,
        item.displayText,
        item.attachments || [],
        item.meta || null,
        !!item.restrictTools,
        expectedMode,
      );
    } catch (e) {
      return restoreFailedQueuedZap(sid, item, precedingIds, e);
    }
  }

  function restoreFailedQueuedZap(sid, item, precedingIds, error) {
    console.warn("[pinvou3][chat-ui] interrupt-queued failed, restoring chip", {
      sid, error: error && error.toString ? error.toString() : error,
    });
    // The restored chip is degraded to non-steered (plain local queue
    // entry): the withdrawal was already sent and the engine only settles
    // it with a steer_dropped at the next drain; the chat send has failed,
    // so keeping the steered flag would make flushQueued yield to a steered
    // queue head whose next round never comes — queue deadlock. Degraded,
    // the chip is consumed normally by flushQueued; engine-side leftovers
    // (if the withdrawal lands too late) are bubbled by a late
    // steer_committed, dedup already handled.
    if (item.steered) {
      item.steered = false;
      item.steerId = null;
      item.cancelled = false;
    }
    const modeChanged = sessionModeChanged(error);
    if (modeChanged) item.modeChanged = true;
    const retryQueue = steeredQueueFor(sid);
    if (retryQueue) {
      reinsertQueuedItem(retryQueue, item, precedingIds);
    }
    if (modeChanged) {
      notify();
      if (state.activeSessionId === sid) void context.refreshActiveMode();
      // An earlier chip can still send. flushQueued leaves a stale head
      // parked for an explicit retry.
      if (!isBusyFor(sid)) flushQueuedContainingThrow(sid);
      return false;
    }
    runSyncOnSession(sid, function () {
      addSystemItem("⚠️ " + bt("interruptQueuedFailed"));
    });
    notify();
    // If the turn ended inside the wait window, its chat:done flush
    // already yielded — compensate once to prevent a hanging chip. The
    // notice is unconditional: the compensating flush retries
    // asynchronously and its outcome is unknown now — if the retry also
    // fails, flush's internal catch silently re-queues the chip, and a
    // conditional notice would leave the user with zero feedback.
    // The entry arm parks the queue head before rethrowing a subscriber
    // error. Contain that throw so callers still receive the failure result.
    if (!isBusyFor(sid)) flushQueuedContainingThrow(sid);
    return false;
  }

  async function cancelGeneration() {
    safeConsoleInfo("[pinvou3][chat-ui] cancel clicked", {
      sid: state.activeSessionId,
      busy: state.busy,
    });
    if (!state.busy) return;
    try {
      safeConsoleInfo("[pinvou3][chat-ui] cancel invoke start", { sid: state.activeSessionId });
      // Same transport timeout as the interrupt path's cancel: a wedged
      // engine (turn_lock held, not draining) never settles the invoke, and
      // without the race this function never returns — the stop button's
      // single-flight flag in ChatView never clears and the user's only
      // recovery action is dead. A late resolve is harmless (cancel is
      // idempotent) and its rejection is swallowed to avoid
      // unhandledrejection.
      const cancelPromise = invoke("cancel_generation", { sessionId: state.activeSessionId });
      let cancelTimeoutId = null;
      const cancelTimeout = new Promise(function (_, reject) {
        cancelTimeoutId = setTimeout(function () {
          reject(new Error("cancel_generation timed out"));
        }, STEER_INVOKE_TIMEOUT_MS);
      });
      cancelPromise.catch(function () { /* swallow the late rejection after a timeout */ });
      try {
        await Promise.race([cancelPromise, cancelTimeout]);
      } finally {
        clearTimeout(cancelTimeoutId);
      }
      safeConsoleInfo("[pinvou3][chat-ui] cancel invoke ok", { sid: state.activeSessionId });
    } catch (e) {
      console.warn("[pinvou3][chat-ui] cancel invoke failed", {
        sid: state.activeSessionId,
        error: e && e.toString ? e.toString() : e,
      });
      console.warn("cancel failed", e);
    }
  }


  return {
      addChatItem,
      toolCallAlreadyStarted,
      toolCallAlreadyFinished,
      hasChatItemForTool,
      addSystemItem,
      addAuthoritySyncNotice,
      compactPruneRollupText,
      removeCompactionStartItem,
      addOrMergePruneCompaction,
      timeStr,
      flushPendingTextBlock,
      flushAssistantMessageToHistory,
      resetPendingAssistant,
      isBusyFor,
      emitPetEvent,
      doSendFor,
      flushQueued,
      sendMessageToSession,
      sendMessage,
      getComposerDraft: function () { return readComposerDraftWithRecovery(); },
      setComposerDraft,
      retryFirstTurn,
      prefillComposer,
      restoreTaskDraft,
      reserveUnsentDraft,
      releaseUnsentDraft,
      retainUnsentDraft,
      takeUnsentDraft,
      removeQueued,
      prioritizeQueued,
      editQueued,
      summonPinvou,
      inspectPinvou,
      recordPinvouReview,
      resolvePinvouReview,
      dismissPinvouReview,
      persistPinvouReviews,
      cancelGeneration,
      interruptAndSend,
      interruptAndSendQueued,
      captureSteerTarget,
      steer,
      settleSteerCommitted,
      settleSteerDropped,
      // test seam: the steer-recovery tests clear the 60s reconcile
      // watchdog so a red assertion does not stretch the run
      clearOutcomeReconcileWatchdog,
      onSteerFailure,
      captureSteerPositions,
      purgeSteerState,
    };
  };
})();
