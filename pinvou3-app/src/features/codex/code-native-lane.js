import { analyzeRecoveryTimeline, numericRetryAt, recoveryAgentId, recoveryNotice, sameRecoveryReceiptIdentity, upsertRecoveryNotice, settleRecoveryNotices } from '../conversation/model-recovery.js';
// 代码模块原生（品悟 Engine）会话的本地会话车道。
//
// ACP 会话由后端维护 timeline（get_codex_acp_timeline）；原生会话复用主聊天的
// engine 链路：chat 命令发消息、`chat:*` 事件推进、SavedSession messages 落盘。
// 本模块把一个会话的展示状态（chatItems/busy/thinking/tokens/memory/turn timeline）
// 收敛成纯数据 lane，便于 React 侧按 session 缓存与单测；渲染统一走
// projectDeepSeekConversation → ConversationTimeline。
//
// lane.items 是 bridge chatItems 的兼容子集：user / assistant(text) / reasoning /
// tool / user_input / careful_blocked / system / plan_card。与 bridge 的差异：assistant 保留
// 原始 markdown 文本（bridge 存预渲染 html），渲染层用 ConversationMarkdown；
// plan_card 的终态文案存 statusKey（approved/discarded/superseded/historical），
// 三语文案在渲染层按 key 组装（与 compactPhase 同一约定）。

import { projectDeepSeekConversation, conversationItemsForMode, timelineDisplayError } from '../conversation/deepseek-conversation.js';
import { annotateAgentSpawnGroups } from '../multiagent/spawn-aggregation.mjs';
import {
  isGeneratedCompactionCheckpointBlocks,
  isInternalUserMessage,
  isKnownInternalMetadataBlock,
} from '../../shared/internal-message.mjs';

// Native controls are session-owned; bridge state belongs to the separate
// chat workspace. Only a loaded model whose controls belong to this very
// session identifies the provider behind an error. During a session handoff
// (or before controls load) no model attribution is safer than borrowing the
// previous native session or the chat workspace's default model.
function stringOrNull(value) {
  return value == null || value === '' ? null : String(value);
}

function numberOrNull(value) {
  return value == null || value === '' ? null : Number(value);
}

export function nativeModelServiceContext(sessionId, controlsSessionId, modelId, savedModels) {
  if (!sessionId || controlsSessionId !== sessionId || !modelId) return null;
  return { currentSessionModelId: modelId, savedModels };
}

export function createNativeLane() {
  return {
    hydrated: false,
    items: [],
    busy: false,
    thinking: null,
    tokens: { input: 0, max: 0 },
    timeline: [],
    streamId: 0,
    streamText: '',
    toolMeta: {},
    planSnapshot: { plan: null, todos: null },
    // chat:memory 推送的本回合注入记忆快照（{ items, runtimePath, updatedAt }），
    // 未收到过事件时为 null；会话级状态，不随 hydration 落盘/清空。
    memory: null,
    // chat:compaction phase=start → true，done/fail → false；用于禁用手动压缩入口。
    compacting: false,
    // Approval replay terminal generation (review P3): advanced at the chat:done terminal
    // sweep (see applyNativeChatEvent); CodexAcpView.loadSession's get_pending_approvals
    // replay uses it to invalidate late snapshots as a whole batch (same as the main lane's sessions.js).
    approvalReplayTerminalSeq: 0,
    turnSeq: 0,
    eventEpoch: 0,
    lastTerminalEpoch: 0,
    needsAuthoritativeReload: false,
    // Arming ownership marker for needsAuthoritativeReload (see
    // markNativeLaneAuthoritativeReload): null while unarmed, otherwise the
    // token of the arm that created the current arming.
    authoritativeReloadArming: null,
    optimisticRecoveryUndo: null,
    seq: 0,
  };
}

function nextId(lane) {
  lane.seq += 1;
  return lane.seq;
}

// ── Plan 审批（语义镜像 bridge chat-events.js 的 plan_snapshot/plan_ready）─────
// plan 类工具：hydrate 时不还原工具卡，改在本条 assistant 消息末尾还原只读方案卡
// （对齐 bridge rerenderFromMessages 的 PLAN_TOOLS 处理）。
const PLAN_TOOLS = new Set(['update_plan', 'checklist_write', 'todo_write']);

/// plan 类工具结果格式："...updated:\n{json}"——切第一个换行后 parse（对齐 bridge
/// parsePlanSnapshot / engine.rs）。content 可能是 string 或 Anthropic blocks 数组。
export function parseNativePlanSnapshot(content) {
  const text = typeof content === 'string'
    ? content
    : (Array.isArray(content) ? content.map(block => (block && typeof block.text === 'string' ? block.text : '')).join('') : '');
  const newline = text.indexOf('\n');
  if (newline < 0) return null;
  try { return JSON.parse(text.slice(newline + 1)); } catch { return null; }
}

/// tool_result.content 归一成纯文本（对齐 bridge toolResultText）。
function toolResultText(content) {
  if (typeof content === 'string') return content;
  if (Array.isArray(content)) {
    return content.map(block => (block && typeof block.text === 'string' ? block.text : '')).join('');
  }
  return '';
}

/// request_user_input 结果是纯 JSON {answers:[{id,label,value}]}（turn_loop.rs ToolResult::json）。
/// 按 question.id 匹配，还原成 QuestionChoiceCard 的 answers 数组（顺序对齐 questions，
/// 未命中的问题占 null，渲染层过滤）。multi_select 多选保留全部同 id 答案、不塌缩，
/// 与提交时 markNativeInputResolved 存的全量数组一致。
function parseNativeUserAnswers(content, questions) {
  let ans;
  try { ans = JSON.parse(toolResultText(content)).answers; } catch { return null; }
  if (!Array.isArray(ans)) return null;
  // 用无原型对象：question id 仅被后端校验非空，constructor/toString/__proto__ 是合法输入，
  // 普通 {} 会让这些键命中 Object.prototype 继承属性，.push 抛 TypeError（复核 P1）。
  const byId = Object.create(null);
  ans.forEach(a => {
    if (a && a.id != null) {
      byId[a.id] = byId[a.id] || [];
      byId[a.id].push(a);
    }
  });
  const out = [];
  for (const q of questions) {
    const matches = byId[q.id];
    if (!matches || !matches.length) { out.push(null); continue; }
    matches.forEach(a => { out.push({ id: q.id, label: a.label, value: a.value }); });
  }
  return out;
}

/// accept_plan 的 plan_markdown 拼法（对齐 bridge composePlanMarkdown）：这段文本会进
/// 后端执行指令（LLM 面向），标签保持中文，不随界面语言。
export function composeNativePlanMarkdown(snapshots) {
  const lines = [];
  const plan = snapshots && snapshots.plan;
  const todos = snapshots && snapshots.todos;
  const sym = status => (status === 'completed' ? '●' : status === 'in_progress' ? '◎' : '○');
  if (plan && Array.isArray(plan.items)) {
    if (plan.explanation) lines.push('**方案：**', plan.explanation, '');
    lines.push('**步骤：**');
    plan.items.forEach((item, index) => { lines.push(`${index + 1}. ${sym(item.status)} ${item.step}`); });
    lines.push('');
  }
  if (todos && Array.isArray(todos.items)) {
    lines.push('**细分待办：**');
    todos.items.forEach((item, index) => { lines.push(`${index + 1}. ${sym(item.status)} ${item.content}`); });
  }
  return lines.length > 0 ? lines.join('\n') : '（plan 为空）';
}

/// 渲染层往 lane 追加系统提示项（accept/discard 失败等），对齐 bridge addSystemItem。
/// Optional `extra` merges additional properties onto the pushed item (the same
/// inline-attachment style as the guardrail item's guardrailDenied flag): append
/// sites carrying durability facts pass { durabilityNotice: true } so the
/// hydrateNativeLane preserve keeps them across a SavedSession rehydrate.
export function appendNativeSystemItem(lane, text, extra) {
  lane.items.push({ id: nextId(lane), type: 'system', text: String(text || ''), ...extra });
}

/// Index where the current turn starts (right after the last user item).
/// The bridge clears the previous turn's turnErrorNotice items on every
/// send (chat.js), but the native lane keeps its full history: without
/// turn-scoping, error dedup and terminal upgrades would fold a new
/// turn's same-identity error into the previous turn's stale item.
function currentTurnStart(lane) {
  for (let i = lane.items.length - 1; i >= 0; i -= 1) {
    if (lane.items[i] && lane.items[i].type === 'user') return i + 1;
  }
  return 0;
}

/// Native-lane model-service error bubble, mirroring
/// bridge-messages.addModelServiceErrorNotice: takeover only when the
/// gate (isModelServiceError) passes; dedup by error identity
/// (kind + technical detail) instead of text; a transient-to-done wording
/// upgrade happens in place; on terminal with a timeline terminal record
/// that actually carries an error (terminalRecord), every model-service
/// error bubble of this turn is flagged legacyConversationOnly so the
/// projection (projectNativeLane filtered through
/// conversationItemsForMode) hides the bubbles and keeps only the
/// timeline error card; without a timeline record the bubble stays
/// visible (otherwise the error is silently swallowed). Non-model errors
/// return false and the caller keeps its bare-string fallback. The same
/// fallback applies when the helper is missing (classic script not
/// loaded).
function upsertNativeModelServiceNotice(lane, payload, terminal, options, terminalRecord) {
  const helper = globalThis.PinvouModelServiceErrors;
  const error = payload && payload.error;
  if (!error || !helper || typeof helper.build !== 'function'
      || typeof helper.isModelServiceError !== 'function') return false;
  if (!helper.isModelServiceError(error)) return false;
  const language = options && options.language;
  const userError = helper.build(error, {
    language,
    terminal,
    providerLabel: typeof helper.providerLabelFromState === 'function'
      ? helper.providerLabelFromState(options && options.modelServiceState, language)
      : '',
  });
  const notice = helper.noticeText(userError);
  const nextDetail = userError.technicalDetail;
  const start = currentTurnStart(lane);
  let existing = null;
  for (let i = start; i < lane.items.length; i += 1) {
    const item = lane.items[i];
    if (!item || !item.userError || item.userError.kind !== userError.kind) continue;
    const existingDetail = item.userError.technicalDetail;
    if ((existingDetail || nextDetail) ? existingDetail === nextDetail : true) {
      existing = item;
      break;
    }
  }
  const hideForTimeline = Boolean(terminal && terminalRecord && terminalRecord.error);
  let target = existing;
  if (target) {
    target.text = notice;
    target.userError = userError;
    if (hideForTimeline) target.legacyConversationOnly = true;
  } else {
    target = { id: nextId(lane), type: 'system', text: notice, userError };
    if (hideForTimeline) target.legacyConversationOnly = true;
    lane.items.push(target);
  }
  // On terminal takeover, hide the turn's other model-service transient
  // bubbles too (of a different identity, e.g. an idle timeout followed
  // by HTTP 402): their "will keep retrying" wording contradicts the
  // terminal one. The scan starts at currentTurnStart, so bubbles from
  // earlier turns are out of scope.
  if (hideForTimeline) {
    for (let i = start; i < lane.items.length; i += 1) {
      const item = lane.items[i];
      if (item && item !== target && item.userError && !item.legacyConversationOnly) {
        item.legacyConversationOnly = true;
      }
    }
  }
  return true;
}

/// plan_card 状态迁移（批准/放弃/新方案覆盖），供事件与视图动作共用。
function resolvePlanCard(card, cardState, statusKey) {
  card.cardState = cardState;
  card.resolved = true;
  card.statusKey = statusKey;
}

function visibleUserTurnIndex(lane) {
  const count = lane.items.filter(item => item && item.type === 'user').length;
  return Math.max(0, count - 1);
}

const timelineOpenCache = new WeakMap();

function openTimelineStart(lane, withinMs = 0) {
  const events = Array.isArray(lane.timeline) ? lane.timeline : [];
  let cache = timelineOpenCache.get(lane);
  if (!cache || cache.events !== events || cache.length > events.length) {
    cache = { events, length: 0, completed: new Set(), starts: [] };
    timelineOpenCache.set(lane, cache);
  }
  for (let index = cache.length; index < events.length; index += 1) {
    const event = events[index];
    if (!event) continue;
    if (event.event === 'assistant_done') cache.completed.add(event.turn_id);
    else if (event.event === 'user_start') cache.starts.push(event);
  }
  cache.length = events.length;
  while (cache.starts.length && cache.completed.has(cache.starts[cache.starts.length - 1].turn_id)) {
    cache.starts.pop();
  }
  const open = cache.starts[cache.starts.length - 1] || null;
  if (!open) return null;
  if (withinMs > 0 && Math.abs(Date.now() - Number(open.timestamp || 0)) > withinMs) return null;
  return open;
}

function recordTurnStarted(lane, turnId, language) {
  // A new user_start supersedes the previous unclosed foreground waiting
  // notice (same rule as analyzeRecoveryTimeline.applyUserStart): mark it
  // non-waiting and hide it from display; child waits survive across turns.
  settleRecoveryNotices(lane.items, 'Interrupted', null, language);
  for (const item of lane.items) {
    if (item?.modelRecovery?.state === 'cancelled' && recoveryAgentId(item.modelRecovery) === null) {
      item.legacyConversationOnly = true;
    }
  }
  // Two turns within the same millisecond (automation / rapid-fire)
  // collide on Date.now() ids: the second user_start would be mistaken by
  // openTimelineStart for an already-completed turn, breaking the terminal
  // record and the error card entirely. A per-lane turn sequence keeps ids
  // unique (same idea as the bridge side's turnIndex).
  lane.turnSeq = (lane.turnSeq || 0) + 1;
  const start = {
    turn_id: turnId || `ui_native_${Date.now()}_${lane.turnSeq}`,
    event: 'user_start',
    timestamp: Date.now(),
    ui_turn_index: visibleUserTurnIndex(lane),
  };
  lane.timeline.push(start);
  return start;
}

function recordTurnCompleted(lane, payload) {
  const open = openTimelineStart(lane);
  if (!open) return null;
  const record = {
    turn_id: open.turn_id,
    event: 'assistant_done',
    timestamp: Date.now(),
    status: payload && payload.status || (payload && payload.error ? 'Failed' : 'Completed'),
    error: payload && payload.error || null,
    ui_turn_index: open.ui_turn_index,
  };
  lane.timeline.push(record);
  // The return value drives the terminal-bubble hiding decision: only a
  // timeline terminal record that was actually written with an error lets
  // the timeline error card take over (hiding otherwise = silent
  // swallow).
  return record;
}

function finalizeStream(lane) {
  if (!lane.streamId) return;
  const item = lane.items.find(candidate => candidate.id === lane.streamId);
  if (item) item.streaming = false;
  lane.streamId = 0;
  lane.streamText = '';
}

function finalizeReasoning(lane) {
  const completedAt = Date.now();
  for (const item of lane.items) {
    if (!(item && item.type === 'reasoning' && item.streaming)) {
      continue;
    }

    item.streaming = false;
    item.completedAt = completedAt;
  }
}

/// 发送前乐观插入用户气泡并记录 turn 起点；chat 命令同步失败时用
/// removeLocalUserMessage 回滚。返回临时 item id。
export function appendLocalUserMessage(lane, text) {
  // Snapshot the liveness counters BEFORE bumping so the synchronous-rejection
  // rollback (removeLocalUserMessage) can restore them: a rollback restores
  // prior state and must not extend liveness — its epoch move alone used to
  // set liveChanged=true inside a load-await window and drop the persisted
  // open wait (round-8 P2-1 rollback leg).
  const livenessCounters = { eventEpoch: lane.eventEpoch || 0, turnSeq: lane.turnSeq || 0 };
  // Live-evidence flag captured BEFORE the append (round-35 P2-2): when the
  // lane was quiet pre-send, the rollback may only restore the snapshot's
  // busy/thinking if no INDEPENDENT live evidence (a start this send did not
  // create, or a streaming tail) survived the optimistic-start removal — a
  // live turn that started during the send/refresh window keeps its own
  // liveness. When a turn was already live pre-send, the snapshot IS that
  // turn's state and restores verbatim (unchanged pre-existing semantics).
  const preSendLiveEvidence = Boolean(openTimelineStart(lane) || lane.streamId || lane.streamText);
  lane.eventEpoch = (lane.eventEpoch || 0) + 1;
  // Snapshot prior foreground notices before recordTurnStarted settles them so
  // a synchronous send rejection (removeLocalUserMessage) can restore a still
  // running prior turn's waiting card verbatim. The snapshot carries the full
  // item + its prior position so a rollback after hydration can re-key or
  // re-insert it even when hydration rebuilt item ids.
  lane.optimisticRecoveryUndo = {
    notices: lane.items
      .map((item, index) => ({ item, index }))
      .filter(entry => entry.item?.modelRecovery && recoveryAgentId(entry.item.modelRecovery) === null)
      .map(({ item, index }) => ({
        id: item.id,
        item: { ...item },
        index,
        modelRecovery: item.modelRecovery,
        text: item.text,
        legacyConversationOnly: item.legacyConversationOnly,
        recoveryTurnId: item.recoveryTurnId,
      })),
    busy: lane.busy,
    thinking: lane.thinking,
    startTurnId: null,
    livenessCounters,
    preSendLiveEvidence,
  };
  const id = nextId(lane);
  lane.items.push({ id, type: 'user', text: String(text || ''), localEchoTs: Date.now() });
  const started = recordTurnStarted(lane);
  lane.optimisticRecoveryUndo.startTurnId = started ? started.turn_id : null;
  lane.busy = true;
  lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
  return id;
}

// Round-35 P2-2 rollback discriminator: may the synchronous-rejection
// rollback restore the pre-send busy/thinking snapshot? When the lane was
// already live pre-send (appendLocalUserMessage captured
// preSendLiveEvidence), the snapshot describes that same turn and restores
// verbatim. When it was quiet pre-send, the optimistic start was removed —
// an open start or streaming tail here belongs to an INDEPENDENT live turn
// (started during the send/refresh window), whose busy face must not be
// rolled back to the pre-send quiet state.
function rollbackRestoresPreSendBusy(undo, lane) {
  if (!undo || undo.preSendLiveEvidence) return true;
  return !(openTimelineStart(lane) || lane.streamId || lane.streamText);
}

// Rollback notice restoration (extracted from removeLocalUserMessage for the
// complexity budget): re-find each snapshotted pre-send foreground notice by
// id or recovery identity, or re-insert its verbatim copy, and overwrite the
// item's recovery fields with the pre-send values.
function restoreUndoNotices(undo, lane) {
  for (const snap of undo.notices) {
    let item = lane.items.find(candidate => candidate.id === snap.id);
    if (!item && snap.modelRecovery) {
      item = lane.items.find(candidate => candidate?.modelRecovery
        && sameRecoveryReceiptIdentity(candidate.modelRecovery, snap.modelRecovery));
    }
    if (!item) {
      const restoredItem = snap.item
        ? { ...snap.item, id: nextId(lane) }
        : {
          id: nextId(lane), type: 'system', turnErrorNotice: true,
          modelRecovery: snap.modelRecovery, text: snap.text,
        };
      const position = Math.min(Math.max(0, Number.isSafeInteger(snap.index) ? snap.index : lane.items.length), lane.items.length);
      lane.items.splice(position, 0, restoredItem);
      item = restoredItem;
    }
    item.modelRecovery = snap.modelRecovery;
    item.text = snap.text;
    item.legacyConversationOnly = snap.legacyConversationOnly;
    delete item.recoveryTurnId;
    if (snap.recoveryTurnId !== undefined) item.recoveryTurnId = snap.recoveryTurnId;
  }
}

export function removeLocalUserMessage(lane, id) {
  lane.items = lane.items.filter(item => item.id !== id);
  const undo = lane.optimisticRecoveryUndo;
  lane.optimisticRecoveryUndo = null;
  // Rollback restores prior state, so it must not extend liveness
  // (round-8 P2-1): restore the pre-append epoch/turn counters the append
  // snapshotted instead of bumping. After a rolled-back send the lane is
  // exactly as quiet as before; a bumped epoch used to set liveChanged=true
  // in the failed-pending window and drop the persisted open wait. No
  // snapshot (undo already consumed elsewhere) — no counter touch at all.
  if (undo && undo.livenessCounters) {
    lane.eventEpoch = undo.livenessCounters.eventEpoch;
    lane.turnSeq = undo.livenessCounters.turnSeq;
  }
  // 该 turn 未被 engine 接纳（不会有 assistant_done），把乐观记录的 user_start 一并回滚。
  // Remove only the exact optimistic local start; never delete a start that
  // hydration fetched/paired from the backend (undo.startTurnId is cleared or
  // re-keyed to null when hydration replaced it).
  if (undo && undo.startTurnId) {
    lane.timeline = lane.timeline.filter(event => !(
      event && event.event === 'user_start' && event.turn_id === undo.startTurnId
    ));
  } else if (!undo) {
    const open = openTimelineStart(lane);
    if (open) lane.timeline = lane.timeline.filter(event => event !== open);
  }
  if (undo) {
    restoreUndoNotices(undo, lane);
    // Restore the PRE-SEND busy/thinking snapshot (round-35 P2-2). When the
    // lane was already live pre-send, the snapshot describes that same turn
    // and restores verbatim. When it was quiet pre-send, the optimistic
    // start was removed above — an open start or streaming tail here belongs
    // to an INDEPENDENT live turn (started during the send/refresh window),
    // whose busy face must not be rolled back to the pre-send quiet state.
    if (rollbackRestoresPreSendBusy(undo, lane)) {
      lane.busy = undo.busy;
      lane.thinking = undo.thinking;
    }
  } else {
    lane.busy = false;
    lane.thinking = null;
  }
}

/// chat:* 事件 → lane 状态。payload 一律带 session_id（后端 forwarder 打 tag）。
/// 返回是否有可视变化；无变化时 React 侧不必 bump 渲染。
// Liveness epoch policy for the hydration reconciliation
// (loadNativeSessionLaneSnapshot liveChanged). A blanket bump on every
// chat:* broadcast used to be enough to defeat the conservative
// pending-fetch-failure busy: liveChanged only needs one epoch move, and a
// broadcast that changes nothing detector-visible (a finalize no-op, a ghost
// tool id, a null snapshot, an informational pill, an echo early return, the
// optimistic-send rollback) flipped busyOption false on a quiet lane and
// dropped the persisted open wait (round-8 P2-1 sweep). The bump therefore
// lives INSIDE each dispatch branch and fires only when the branch creates
// or changes state nativeLaneLiveStateActive can see:
// - unconditional bumps (real turn/turn-state transitions):
//   chat:turn_started, chat:user_message (admitted turn), chat:delta,
//   chat:tool_start, chat:reasoning_start, chat:done (its bump plus the
//   lastTerminalEpoch fence is the intended observed-terminal arm);
// - conditional bumps (bump only when the branch actually mutates state):
//   chat:reasoning_delta / chat:reasoning_done (streaming reasoning items),
//   chat:tool_delta / chat:tool_end (matched tool/question cards),
//   chat:compaction phase=start (lane.compacting),
//   chat:user_input_required / chat:approval_required (card created or
//   re-armed), chat:plan_ready with a plan_id (active plan card),
//   chat:transient_error when a NEW visible waiting recovery card appears;
// - never bumps (state-free for liveness — they must not indicate that the
//   waited turn is live, and a bump on a quiet lane would drop the wait):
//   bare/terminal chat:transient_error arms, the chat:tool_end
//   blocked-tool-only arm (its careful_blocked card is invisible to
//   nativeLaneLiveStateActive — round-11 P2-4), chat:tool_gate_decision,
//   chat:guardrail_denied, chat:plan_snapshot (the planSnapshot store is not
//   liveness evidence), the no-plan_id historical plan_ready card, the
//   chat:user_message internal-envelope early return and echo-dedup arm,
//   and every branch's no-op early return (empty payloads, ghost ids,
//   dedup/tombstone arms).
// Six further in-dispatch case arms sit in the same never-bump family
// (each is a case arm of this very switch, not a broadcast outside it,
// and none of their branches may move the epoch): chat:usage,
// chat:mode_changed, chat:memory, chat:shell_task_status,
// chat:plan_resolved and chat:approval_resolved keep carrying no
// liveness signal at all.
function bumpLaneEventEpoch(lane) {
  lane.eventEpoch = (lane.eventEpoch || 0) + 1;
}

// eslint-disable-next-line sonarjs/cognitive-complexity -- chat:* event dispatch: each event maps to one lane state transition; the switch branches are the event contract
export function applyNativeChatEvent(lane, name, payload, options = {}) {
  const p = payload || {};
  switch (name) {
    case 'chat:user_message': {
      const content = String(p.content || '');
      if (!content) return false;
      // Internal runtime messages (subagent handoff / background shell
      // completion / context update): match the bridge live path and never
      // render; the transcript reload hydrate filter keeps both paths aligned.
      // Both this early return and the echo-dedup arm below change nothing the
      // liveness detector can see, so neither may bump the epoch (round-8 P2-1).
      if (isInternalUserMessage([{ type: 'text', text: content }])) return false;
      // accept_plan 的用户回声（本地/远端批准都会广播）：先把命中的 active 方案卡
      // 置为已批准（对齐 bridge chat-events.js 的 action === "accept_plan" 处理），
      // 再走普通用户消息去重/插入。
      let changed = false;
      if (String(p.action || '') === 'accept_plan') {
        const actionPlanId = String(p.plan_id || p.planId || '').trim();
        lane.items.forEach(item => {
          if (item && item.type === 'plan_card' && item.cardState === 'active' && !item.resolved
              && (!actionPlanId || String(item.planId || '') === actionPlanId)) {
            resolvePlanCard(item, 'approved', 'approved');
            changed = true;
          }
        });
      }
      const lastUser = [...lane.items].reverse().find(item => item && item.type === 'user');
      // 本地乐观插入已覆盖：文本一致，或刚发送（本地气泡带 📎 附件名等展示
        // 修饰，与后端回声文本不同）30 秒内视为同一消息的回声。
        if (lastUser && (lastUser.text === content
          || (lastUser.localEchoTs && Date.now() - lastUser.localEchoTs < 30000))) {
          delete lastUser.localEchoTs;
          return changed;
        }
      bumpLaneEventEpoch(lane);
      lane.items.push({ id: nextId(lane), type: 'user', text: content });
      recordTurnStarted(lane, undefined, options.language);
      lane.busy = true;
      lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
      return true;
    }
    case 'chat:turn_started': {
      // A new turn start legitimately supersedes any prior wait — always an
      // epoch bump (see the liveness policy comment above the dispatch).
      bumpLaneEventEpoch(lane);
      lane.busy = true;
      if (!lane.thinking || !lane.thinking.active) {
        lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
      }
      // 本地乐观插入 / chat:user_message 已记录起点时，60 秒内复用不重复记。
      if (!openTimelineStart(lane, 60000)) recordTurnStarted(lane, p.turn_id, options.language);
      return true;
    }
    case 'chat:reasoning_start': {
      // Creates a streaming reasoning item — detector-visible live state
      // (nativeLaneLiveStateActive), so this bump is legitimate.
      bumpLaneEventEpoch(lane);
      finalizeStream(lane);
      finalizeReasoning(lane);
      lane.items.push({
        id: nextId(lane),
        type: 'reasoning',
        text: '',
        streaming: true,
        startedAt: Date.now(),
        completedAt: null,
      });
      return true;
    }
    case 'chat:reasoning_delta': {
      const text = String(p.text || '');
      if (!text) return false;
      let item = [...lane.items].reverse().find(candidate => (
        candidate && candidate.type === 'reasoning' && candidate.streaming
      ));
      if (item) {
        // Appending to an existing streaming reasoning item: one bump (the
        // delegated chat:reasoning_start below already bumps on its own).
        bumpLaneEventEpoch(lane);
      } else {
        applyNativeChatEvent(lane, 'chat:reasoning_start', p);
        item = lane.items[lane.items.length - 1];
      }
      item.text += text;
      return true;
    }
    case 'chat:reasoning_done': {
      // Finalize/drop no-op guard (round-8 P2-1): the bump is honest only
      // when the drop changes DETECTOR-visible state — finalizing a
      // streaming reasoning item removes live state the detector counts, so
      // that loss needs the bump. Dropping a non-streaming empty item moves
      // nothing the detector sees (it never counts non-streaming reasoning),
      // and its bump used to flip the conservative pending-failure busy on a
      // quiet lane (a stale finalize of an empty item tool_start had already
      // settled).
      const settlesReasoning = lane.items.some(item => (
        item && item.type === 'reasoning' && item.streaming
      ));
      if (settlesReasoning) bumpLaneEventEpoch(lane);
      finalizeReasoning(lane);
      lane.items = lane.items.filter(item => !(
        item && item.type === 'reasoning' && !item.streaming && !item.text
      ));
      return true;
    }
    case 'chat:delta': {
      const text = String(p.text || '');
      if (!text) return false;
      bumpLaneEventEpoch(lane);
      finalizeReasoning(lane);
      lane.streamText += text;
      const existing = lane.items.find(item => item.id === lane.streamId);
      if (existing) {
        existing.text = lane.streamText;
        existing.streaming = true;
      } else {
        lane.streamId = nextId(lane);
        lane.items.push({
          id: lane.streamId,
          type: 'assistant',
          text: lane.streamText,
          streaming: true,
        });
      }
      return true;
    }
    case 'chat:tool_start': {
      if (!p.id) return false;
      // A valid tool start always activates the thinking phase (see below) —
      // detector-visible live state — so the bump is legitimate.
      bumpLaneEventEpoch(lane);
      lane.toolMeta[p.id] = { name: p.name, args: p.args };
      finalizeReasoning(lane);
      finalizeStream(lane);
      lane.thinking = { active: true, startedAt: lane.thinking?.startedAt || Date.now(), phase: 'tool', toolName: p.name || null };
      // request_user_input 不渲染工具卡，等 chat:user_input_required 的选择卡片。
      if (p.name === 'request_user_input') return true;
      if (lane.items.some(item => item && item.type === 'tool' && item.toolId === p.id)) return false;
      lane.items.push({
        id: nextId(lane),
        type: 'tool',
        toolId: p.id,
        name: p.name || '',
        args: p.args,
        output: null,
        success: null,
        state: 'running',
      });
      return true;
    }
    case 'chat:tool_delta': {
      const item = [...lane.items].reverse().find(candidate => (
        candidate && candidate.type === 'tool' && candidate.toolId === p.id
      ));
      // Ghost-id / empty-content deltas change nothing — no bump (round-8 P2-1).
      if (!item || !p.content) return false;
      bumpLaneEventEpoch(lane);
      item.output = String(item.output || '') + String(p.content);
      return true;
    }
    case 'chat:tool_end': {
      const meta = lane.toolMeta[p.id];
      delete lane.toolMeta[p.id];
      // Ghost-id tool_end on a quiet lane changes nothing observable — resolve
      // the mutation targets up front and bump only when one exists
      // (round-8 P2-1: the bare bump used to drop the persisted open wait).
      // The blocked-tool arm is NOT a bump trigger (round-11 P2-4): the
      // careful_blocked card it pushes is invisible to
      // nativeLaneLiveStateActive, so a stray blocked tool_end (ghost id,
      // no matched card) must not count as lane activity — its bump flipped
      // the conservative pending-fetch-failure busy and dropped the open
      // persisted foreground wait. Only the detector-counted mutations
      // (settling an unresolved question card or a running tool card) bump.
      const isRequestGate = (meta?.name || p.name) === 'request_user_input';
      const requestCard = isRequestGate
        ? [...lane.items].reverse().find(item => (
          item && item.type === 'user_input' && item.toolCallId === p.id && !item.resolved
        ))
        : null;
      const toolItem = isRequestGate ? null : [...lane.items].reverse().find(candidate => (
        candidate && candidate.type === 'tool' && candidate.toolId === p.id
      ));
      const md = p.metadata;
      const blocksTool = Boolean(md && md.safety_level === 'dangerous' && md.blocked);
      if (requestCard || toolItem) bumpLaneEventEpoch(lane);
      lane.thinking = lane.busy
        ? { active: true, startedAt: lane.thinking?.startedAt || Date.now(), phase: 'thinking', toolName: null }
        : null;
      // remount 恢复的 active 卡（pending → chat:user_input_required）没有经过
      // tool_start，toolMeta 缺失；后端 tool_end payload 自带 name，用它兜底判断，
      // 避免超时/收口时落入普通工具分支导致卡片不收口。
      if (isRequestGate) {
        if (requestCard) {
          requestCard.resolved = true;
          requestCard.cardState = p.success ? 'submitted' : 'cancelled';
        }
        return true;
      }
      if (toolItem) {
        toolItem.output = typeof p.output === 'string' ? p.output : JSON.stringify(p.output);
        toolItem.success = Boolean(p.success);
        toolItem.state = 'done';
      }
      // Careful 拦截：metadata.safety_level==='dangerous' 且 blocked → 拦截提示卡。
      if (blocksTool) {
        lane.items.push({ id: nextId(lane), type: 'careful_blocked', args: meta && meta.args, metadata: md });
      }
      return true;
    }
    case 'chat:usage': {
      // Prefer the per-request occupancy (the last parent request's reported
      // input); input_tokens is the billing aggregate summed over the turn's
      // requests, which overshoots the real context size on tool turns.
      const input = Number(p.context_input_tokens || p.input_tokens || 0);
      if (input <= 0) return false;
      // The forwarder resolves context_window for the active route. Preserve the previous
      // value when legacy or partial payloads omit it.
      const max = Number(p.context_window || 0);
      lane.tokens = { input, max: max > 0 ? max : lane.tokens.max };
      return true;
    }
    case 'chat:user_input_required': {
      const questions = Array.isArray(p.questions) ? p.questions : [];
      if (!p.id || !questions.length) return false;
      const existing = lane.items.find(item => (
        item && item.type === 'user_input' && item.toolCallId === p.id
      ));
      if (existing) {
        // 同 id 卡片已存在：未解决 → 无需重复；已 resolved（历史快照误标为
        // submitted 的进行中提问）→ 重置为 active，让用户仍能选择。
        if (!existing.resolved) return false;
        bumpLaneEventEpoch(lane);
        existing.resolved = false;
        existing.cardState = 'active';
        existing.questions = questions;
        return true;
      }
      bumpLaneEventEpoch(lane);
      lane.items.push({
        id: nextId(lane),
        type: 'user_input',
        toolCallId: p.id,
        questions,
        resolved: false,
        cardState: 'active',
      });
      return true;
    }
    case 'chat:transient_error': {
      if (p.model_recovery) {
        const liveWaitCount = () => lane.items.reduce((count, item) => (
          count + ((item && item.modelRecovery && !item.legacyConversationOnly
            && item.modelRecovery.state === 'waiting') ? 1 : 0)
        ), 0);
        const waitsBefore = liveWaitCount();
        const agentId = recoveryAgentId(p.model_recovery);
        const childReceipt = agentId !== null;
        const openTurn = openTimelineStart(lane);
        // The owning id is String()-normalized exactly like the upsert scope
        // below: timeline rows may carry NUMERIC turn ids, and the guard's
        // strict row compare used to miss the settled lineage on an
        // all-numeric turn, letting a late regressive waiting replay be
        // recorded as fresh evidence.
        const regressiveWaiting = !childReceipt && openTurn
          && isRegressiveForegroundWaitingRow(lane.timeline, String(openTurn.turn_id), p.model_recovery);
        if (!childReceipt && openTurn && !regressiveWaiting) {
          const timestamp = Date.now();
          lane.timeline.push({
            turn_id: openTurn.turn_id,
            event: 'model_recovery',
            timestamp,
            ts: new Date(timestamp).toISOString(),
            model_recovery: p.model_recovery,
          });
        } else if (!childReceipt && !openTurn && p.model_recovery.state !== 'waiting') {
          // Round-36 P2-2: a foreground SETTLEMENT (recovered/interrupted/…)
          // with no open turn to own it used to vanish without a trace — no
          // timeline row here and no card update (the upsert's no-text branch
          // finds nothing). A load in flight then committed the stale fetched
          // log whose waiting row for the same operation still read open, and
          // hydration rebuilt the settled wait with nothing left to converge
          // it away. Record the settlement under the receipt's own turn id so
          // the load merge (mergeRecoveryTimeline) carries the newer
          // operation-level settlement into hydration's closure analysis;
          // turn-less rows are inert for turn pairing (pairDeepSeekTimeline
          // skips them) and op-bearing receipts key by operation id.
          const timestamp = Date.now();
          lane.timeline.push({
            turn_id: p.model_recovery.turn_id,
            event: 'model_recovery',
            timestamp,
            ts: new Date(timestamp).toISOString(),
            model_recovery: p.model_recovery,
          });
        }
        // A stale regressive waiting receipt must not create a phantom bubble
        // when no existing card of that lineage is on screen; an existing card
        // may still be updated/hidden in place. This arm provably changes
        // nothing (no timeline record, no item push, no epoch move), so it
        // reports no visual change per the dispatch contract above.
        if (regressiveWaiting) {
          const hasExistingCard = lane.items.some(item => item?.modelRecovery
            && !item.legacyConversationOnly
            && (p.model_recovery.operation_id
              ? item.modelRecovery.operation_id === p.model_recovery.operation_id
              : sameRecoveryReceiptIdentity(item.modelRecovery, p.model_recovery)));
          if (!hasExistingCard) return false;
        }
        const owningTurnId = childReceipt
          ? `agent:${agentId}`
          : (openTurn ? String(openTurn.turn_id) : null);
        // Pass the merged lane timeline so the upsert's no-match creation path
        // can consult the shared closure analyzer: a settled/recovered lineage
        // loses its item-level finality across hydration (hidden terminal
        // items are dropped), and a late replayed same-op waiting receipt used
        // to re-open as a visible 'retrying' card the timeline contradicts.
        // The parameter is optional and fail-open (upsertRecoveryNotice), so
        // the non-waiting terminal-card flow and the disk-lag window keep
        // their exact prior behavior.
        const upserted = upsertRecoveryNotice(p.model_recovery, lane.items,
          (text, extra) => { lane.items.push({ id: nextId(lane), type: 'system', text, ...extra }); }, options.language, owningTurnId, lane.timeline);
        // A waiting receipt that materializes a NEW visible FOREGROUND
        // waiting card is detector-visible parent activity and moves the
        // epoch so a racing hydration knows the lane changed. A DETACHED
        // CHILD's new waiting card (agent-scoped) is a lane mutation but NOT
        // foreground activity: the card is excluded from
        // nativeLaneLiveStateActive (round-35 P2-1), yet the epoch move still
        // crossed the lastTerminalEpoch fence inside a load-await window —
        // liveAfterTerminal went true and bypassed the observed-terminal idle
        // arm, restoring busy on a finished parent turn with nothing left to
        // clear it; on a quiet lane with both registry reads failed it
        // flipped the conservative pending-fetch-failure arm to an explicit
        // false and dropped the persisted open foreground wait (round-36
        // P2-1). Child cards survive hydration through the recovery
        // placements channel (collectLiveRecoveryCandidates keeps
        // agent-scoped items without isTurnLive), so the child bump is
        // withheld entirely — child card updates stay separate from the
        // foreground activity signal. Terminal/failed receipts, in-place
        // updates (the card already present), and the regressive
        // phantom-suppression arm above change no liveness state and must not
        // move the epoch (round-8 P2-1).
        if (liveWaitCount() > waitsBefore && !childReceipt) bumpLaneEventEpoch(lane);
        return upserted;
      }
      if (!p.error) return false;
      // Bare-string fallbacks are redacted too (gateway/provider bodies
      // the gate missed must not reach the screen with credentials).
      const displayError = timelineDisplayError(p.error, { language: options.language });
      // Model-service errors go through the unified
      // classification/redaction/tri-lingual bubble; local tool errors
      // keep the bare-string fallback.
      if (upsertNativeModelServiceNotice(lane, p, false, options)) return true;
      const notice = `⚠️ ${displayError}`;
      // Same-text dedup is turn-scoped (same scope as the identity dedup
      // above).
      const start = currentTurnStart(lane);
      let duplicate = false;
      for (let i = start; i < lane.items.length; i += 1) {
        const item = lane.items[i];
        if (item && item.type === 'system' && item.text === notice) { duplicate = true; break; }
      }
      if (duplicate) return false;
      lane.items.push({ id: nextId(lane), type: 'system', text: notice });
      return true;
    }
    case 'chat:shell_task_status': {
      // 后台 shell 任务终态（语义对齐 bridge finishBackgroundToolItem）：
      // 把对应工具卡更新为最终状态并合并 stdout/stderr 尾段。
      const item = [...lane.items].reverse().find(candidate => (
        candidate && candidate.type === 'tool' && candidate.toolId === p.tool_id
      ));
      if (!item) return false;
      const status = String(p.status || 'Failed');
      const success = status === 'Completed';
      item.success = success;
      item.state = success ? 'done' : 'failed';
      item.exitCode = p.exit_code ?? null;
      const tail = [p.stdout_tail, p.stderr_tail && `[STDERR] ${p.stderr_tail}`]
        .filter(Boolean)
        .join('\n');
      if (tail) item.output = item.output ? `${item.output}\n${tail}` : tail;
      return true;
    }
    case 'chat:compaction': {
      // 压缩事件渲染为系统提示项；三语文案在渲染层按 compactPhase 组装。
      const phase = String(p.phase || 'done');
      // phase=start arms lane.compacting — detector-visible live state, so the
      // start bump is legitimate. phase=done only pushes the informational
      // pill and disarms the flag: no liveness state, no bump (round-8 P2-1).
      if (phase === 'start') bumpLaneEventEpoch(lane);
      lane.compacting = phase === 'start';
      // Refresh from the conservative post-compaction estimate instead of showing the old
      // value until the next authoritative chat:usage event.
      const postTokens = Number(p.post_tokens || 0);
      if (phase === 'done' && postTokens > 0) {
        lane.tokens = { input: postTokens, max: lane.tokens.max };
      }
      lane.items.push({
        id: nextId(lane),
        type: 'system',
        compactPhase: phase,
        text: String(p.message || ''),
      });
      return true;
    }
    case 'chat:tool_gate_decision': {
      lane.items.push({
        id: nextId(lane),
        type: 'system',
        toolGateDecision: true,
        toolId: String(p.tool_id || ''),
        toolName: String(p.tool_name || ''),
        decision: String(p.decision || 'unavailable'),
        reason: String(p.reason || ''),
        risk: String(p.risk || ''),
        agentId: String(p.agent_id || ''),
      });
      return true;
    }
    case 'chat:approval_required': {
      // tri-mode approval card (popped with ask-on-guardrail armed / in the Auto posture).
      // Idempotent dedup by approvalId (the backend registry replaces the same approval in
      // place, and a post-remount get_pending_approvals replay must not produce duplicate cards).
      // Fields align with both channels — PendingApproval (the serde camelCase query return) and
      // the event's snake_case payload: both casings are read compatibly here, the lane stores camelCase uniformly.
      const approvalId = String(p.approval_id || p.approvalId || '');
      if (!approvalId) return false;
      if (lane.items.some(item => (
        item && item.type === 'approval' && item.approvalId === approvalId
      ))) return false;
      // Replay tombstone (review P2): if the approval settles from another surface while the
      // get_pending_approvals snapshot is in its await, chat:approval_resolved arrives first with
      // no card in the lane and the empty branch leaves a tombstone; the late stale snapshot is blocked here, no longer re-inserting the decided approval as an active card.
      if (lane.approvalTombstones && lane.approvalTombstones.has(approvalId)) return false;
      // A new undecided approval card is detector-visible live state — bump.
      bumpLaneEventEpoch(lane);
      lane.items.push({
        id: nextId(lane),
        type: 'approval',
        approvalId,
        toolName: String(p.tool_name || p.toolName || ''),
        description: String(p.description || ''),
        intentSummary: (p.intent_summary ?? p.intentSummary) == null
          ? ''
          : String(p.intent_summary ?? p.intentSummary),
        input: (p.input ?? null),
        forcePrompt: Boolean(p.force_prompt ?? p.forcePrompt),
        resolved: false,
        cardState: 'active',
      });
      return true;
    }
    case 'chat:guardrail_denied': {
      // Guardrail hard deny (no card): reason is a stable English key; the render layer maps
      // localized copy per key; unknown keys pass through verbatim for auditability (the same normalization as chat:tool_gate_decision).
      lane.items.push({
        id: nextId(lane),
        type: 'system',
        guardrailDenied: true,
        toolName: String(p.tool_name || ''),
        reason: String(p.reason || ''),
      });
      return true;
    }
    case 'chat:approval_resolved': {
      // Approval-decision convergence broadcast (tri-mode M5): the decision may come from a
      // second window or a remote surface; once the backend's decide_approval settles it broadcasts
      // the terminal state, and this lane's undecided same-id card settles in place. Applies to
      // undecided cards only (idempotent): the initiator's settled terminal state and the terminal sweep's cancelled must not be overwritten by the echo. The payload carries no tool input (pinned at the backend construction site).
      const resolvedId = String(p.approval_id || p.approvalId || '');
      if (!resolvedId) return false;
      const decision = String(p.decision || '');
      // fail-neutral (same treatment as the chat-events main lane): unknown/missing decision values
      // return early as no-op — a malformed payload on the approval surface must not map an undecided
      // card to "allowed"; better to leave it undecided for the authoritative echo / terminal sweep.
      // decision "unknown" (host P2) is the backend's authoritative disposition of its unknown-outcome
      // arm (ack + settle dual-window timeout, registry entry dropped): the card moves to the undecidable
      // unknown state (resolved stays false — a late authoritative resolution event can still settle it in
      // place, and the turn-terminal sweep takes over otherwise), the button face stops inviting a re-click on a possibly consumed decision; other unknown values stay malformed-payload no-ops.
      if (!['deny', 'allow', 'allow_for_session', 'unknown'].includes(decision)) return false;
      let changed = false;
      lane.items.forEach(item => {
        if (item && item.type === 'approval' && item.approvalId === resolvedId && !item.resolved) {
          if (decision === 'unknown') {
            item.cardState = 'unknown';
          } else {
            item.resolved = true;
            item.cardState = decision === 'deny' ? 'denied'
              : decision === 'allow_for_session' ? 'allowed_session' : 'allowed';
          }
          changed = true;
        }
      });
      // No undecided card to settle: the decision came from another surface inside the snapshot's
      // in-flight window. Leave a tombstone — the in-flight snapshot's return must not re-insert this decided
      // approval as an active card (the lane rebuilds with its session, so the tombstone never crosses sessions).
      if (!changed) {
        if (!lane.approvalTombstones) lane.approvalTombstones = new Set();
        lane.approvalTombstones.add(resolvedId);
        // 512 cap, oldest-insertion evicted — the main lane's tombstone map
        // is capped the same way and the PR body's "512 entries, evict oldest" claim
        // covers both lanes (round-8 L8-2: the native set was the uncapped
        // one). The lane rebuilds with its session, so the cap is a
        // long-session hygiene bound, not a correctness primitive.
        if (lane.approvalTombstones.size > 512) {
          const oldest = lane.approvalTombstones.values().next().value;
          lane.approvalTombstones.delete(oldest);
        }
      }
      return changed;
    }
    case 'chat:mode_changed': {
      // Authoritative mode broadcast: the lane holds no mode display of its own (native controls
      // are driven by CodexAcpView.refreshNativeControls per sessionId, with request sequence +
      // ownership protection); nothing visual changes here — return false, no render bump.
      return false;
    }
    case 'chat:memory': {
      // 每轮 chat 后后端推送的本会话注入记忆快照（chat.rs 对全部会话发射）。
      // 只归一化 id/kind/text 三字段，渲染层做轻量展示（条数徽标 + 弹层列表）。
      const items = (Array.isArray(p.items) ? p.items : [])
        .map(item => ({
          id: String(item && item.id || ''),
          kind: String(item && item.kind || ''),
          text: String(item && item.text || ''),
        }))
        .filter(item => item.text);
      lane.memory = { items, runtimePath: String(p.runtime_path || ''), updatedAt: Date.now() };
      return true;
    }
    case 'chat:plan_snapshot': {
      // update_plan/checklist_write 后实时更新快照（只带本次改的那份，另一份为 null）。
      // The planSnapshot store is live document state the liveness detector
      // does not read, so NO plan_snapshot leg may move the epoch: a bump on
      // an otherwise quiet lane used to flip the conservative pending-failure
      // busy and drop the persisted open wait (round-8 P2-1).
      let changed = false;
      if (p.plan_snapshot) { lane.planSnapshot.plan = p.plan_snapshot; changed = true; }
      if (p.todos_snapshot) { lane.planSnapshot.todos = p.todos_snapshot; changed = true; }
      return changed;
    }
    case 'chat:plan_ready': {
      // Plan 模式调过 update_plan → 弹方案审批卡（对齐 bridge：快照可空、无 plan_id
      // 时按只读历史卡处理）。
      const planId = String(p.plan_id || p.planId || '').trim();
      if (planId && lane.items.some(item => (
        item && item.type === 'plan_card' && String(item.planId || '') === planId
      ))) return false;
      // An active plan card is detector-visible live state — bump. The
      // no-plan_id historical (frozen, resolved) card and the supersede sweep
      // only settle state, so they carry no liveness signal and must not bump
      // (round-8 P2-1).
      if (planId) bumpLaneEventEpoch(lane);
      // 新方案出现 → 旧的 active 方案卡冻结（已被新方案覆盖）。
      lane.items.forEach(item => {
        if (item && item.type === 'plan_card' && item.cardState === 'active') {
          resolvePlanCard(item, 'frozen', 'superseded');
        }
      });
      const snaps = { plan: p.plan_snapshot || null, todos: p.todos_snapshot || null };
      lane.items.push({
        id: nextId(lane),
        type: 'plan_card',
        plan: snaps.plan,
        todos: snaps.todos,
        planMarkdown: composeNativePlanMarkdown(snaps),
        planId: planId || null,
        cardState: planId ? 'active' : 'frozen',
        resolved: !planId,
        statusKey: planId ? '' : 'historical',
      });
      return true;
    }
    case 'chat:done': {
      // The observed-terminal arm: this bump plus the lastTerminalEpoch fence
      // below is the intended machinery that lets a terminal force the lane
      // idle — keep it unconditional (round-8 P2-1 leaves this intact).
      bumpLaneEventEpoch(lane);
      lane.optimisticRecoveryUndo = null;
      settleRecoveryNotices(lane.items.slice(currentTurnStart(lane)), p.status, p.error, options.language);
      // Hydration never restores non-waiting foreground recovery bubbles
      // (terminal presentation comes from the collapsed timeline card). Hide
      // lingering non-waiting foreground notices on every terminal status so
      // live and post-hydration views agree; detached child notices are kept.
      for (const item of lane.items.slice(currentTurnStart(lane))) {
        if (item?.modelRecovery && recoveryAgentId(item.modelRecovery) === null && item.modelRecovery.state !== 'waiting') {
          item.legacyConversationOnly = true;
        }
      }
      finalizeReasoning(lane);
      finalizeStream(lane);
      // Live-path terminal ratchet: a stop or an error mid-tool never
      // delivers chat:tool_end, so an unpaired tool card (typically an
      // in-flight `agent` spawn) would stay state "running" forever and the
      // spawn count row would keep pulsing until the lane is rehydrated —
      // the replay sweep in hydrateNativeLane only runs on reload. Mirrors
      // the main lane's chat:done sweep; the background/shellSnapshot
      // exclusions do not apply because the native lane has no such
      // synthetic card kinds. Happy-path turns are a no-op (every tool
      // already settled via tool_end).
      for (const item of lane.items) {
        // Aligned with the main lane's chat:done sweep predicate
        // (chat-events.js): only cards still pending/running are in-flight;
        // a failed card already settled (e.g. by chat:shell_task_status) must
        // not be rewritten to done.
        if (!(item && item.type === 'tool' && (item.state === 'pending' || item.state === 'running'))) continue;
        item.state = 'done';
        item.success = item.success === null ? false : item.success;
      }
      // Approval-card terminal sweep (tri-mode, round-2 M3): mirrors the
      // main lane's chat-events.js sweep — the backend registry is cleared
      // at every terminal (emit_chat_terminal → clear_pending), so a stale
      // active card's click can only ever yield "approval not found".
      // Settle it in place as cancelled (status copy maps
      // nativeApprovalCancelled) and stop the buttons, exactly like the
      // main lane; only a session switch/remount previously cleared these.
      for (const item of lane.items) {
        if (!(item && item.type === 'approval' && !item.resolved)) continue;
        item.resolved = true;
        item.cardState = 'cancelled';
      }
      // A turn terminal also cancels any still-active question card (the backend
      // pending registry is cleared at every terminal).
      for (const item of lane.items) {
        if (!(item && item.type === 'user_input' && !item.resolved)) continue;
        item.resolved = true;
        item.cardState = 'cancelled';
      }
      // Terminal-generation fence for the get_pending_approvals replay
      // (review P3): the backend registry is cleared at every terminal, so a
      // snapshot captured before this point is stale even when no in-place
      // card existed (fresh-remount lane). The consumer in
      // CodexAcpView.loadSession drops the whole snapshot when the counter
      // moved on; mirrors the main lane's chat-events.js
      // approvalReplayTerminalSeq bump consumed by sessions.js.
      lane.approvalReplayTerminalSeq = (lane.approvalReplayTerminalSeq || 0) + 1;
      lane.lastTerminalEpoch = lane.eventEpoch || 0;
      const terminalRecord = recordTurnCompleted(lane, p);
      lane.busy = false;
      lane.thinking = null;
      if (p.error && !upsertNativeModelServiceNotice(lane, p, true, options, terminalRecord)) {
        // Terminal: the same-identity transient bubble upgrades in place
        // to the terminal wording and flips to legacyConversationOnly
        // (the timeline error card takes over); non-model errors mirror
        // the bridge chat:done fallback - a same-text transient item is
        // hidden in place (the timeline shows the raw error in small
        // text) instead of appending a second bubble. Hiding likewise
        // requires a timeline terminal record that was actually written
        // with an error, otherwise the bubble stays visible. The bare
        // fallback shares the transient fallback's redacted text so the
        // same-text dedup can hit.
        const timelineTakesOver = Boolean(terminalRecord && terminalRecord.error);
        const notice = `⚠️ ${timelineDisplayError(p.error, { language: options.language })}`;
        const start = currentTurnStart(lane);
        let existing = null;
        for (let i = start; i < lane.items.length; i += 1) {
          const item = lane.items[i];
          if (item && item.type === 'system' && item.text === notice) { existing = item; break; }
        }
        if (existing) {
          if (timelineTakesOver) existing.legacyConversationOnly = true;
        } else {
          const item = { id: nextId(lane), type: 'system', text: notice };
          if (timelineTakesOver) item.legacyConversationOnly = true;
          lane.items.push(item);
        }
      } else if (!p.error) {
        // Successful (error-free) terminal: the turn has recovered, so the
        // current turn's transient model-service bubbles ("will keep
        // retrying") are stale and hidden, matching
        // bridge settleModelServiceErrorNotices; bare-string fallbacks
        // (statements about errors that did happen) keep the existing
        // behavior.
        const start = currentTurnStart(lane);
        for (let i = start; i < lane.items.length; i += 1) {
          const item = lane.items[i];
          if (item && item.userError && !item.legacyConversationOnly) item.legacyConversationOnly = true;
        }
      }
      return true;
    }
    case 'chat:plan_resolved': {
      // discard_plan 后端广播（本地已乐观冻结，此为多端/远端回声同步）：把匹配的
      // active 方案卡幂等冻结为 discarded（对齐 bridge chat-events.js plan_resolved）。
      const planId = String(p.plan_id || p.planId || '').trim();
      if (!planId) return false;
      let changed = false;
      lane.items.forEach(item => {
        if (item && item.type === 'plan_card' && String(item.planId || '') === planId
            && item.cardState === 'active' && !item.resolved) {
          resolvePlanCard(item, 'frozen', 'discarded');
          changed = true;
        }
      });
      return changed;
    }
    default:
      return false;
  }
}

function messageText(blocks) {
  return blocks
    .filter(block => block && block.type === 'text' && block.text)
    .map(block => String(block.text))
    .join('\n')
    .trim();
}

function userMessageText(blocks) {
  return messageText(blocks.filter(block => !(
    block && block.type === 'text' && isKnownInternalMetadataBlock(block.text)
  )));
}

// Same classifier family as src/shared/internal-message.mjs (the classic
// bridge equivalent lives in src/shared/bridge-messages.js): CodeWhale's
// internal runtime messages (sub-agent handoff / background shell completion /
// context update) are persisted as role=user for the parent model's context
// and must never render as user bubbles.

function isPreservableLiveRecoveryNotice(item) {
  // Keep only live notices still waiting; interrupted presentation comes
  // solely from the merged timeline's collapsed terminal card, so hydration
  // never resurrects a standalone system_notice bubble.
  return Boolean(item?.modelRecovery && !item.legacyConversationOnly
    && item.modelRecovery.state === 'waiting');
}

// Regressive foreground-wait classifier for the chat:transient_error arm.
// turn_id is compared through String() exactly like the shared analyzer's
// normalization (model-recovery.js applyEvent): a persisted row whose turn_id
// is a NUMBER equal to the owning string id used to fail the strict compare,
// be skipped, and let the regressive waiting receipt pass the guard
// (round-8 A16 P3-1). Callers must pass the owning id through String() for
// the same reason (the native arm does; an all-numeric owning turn used to
// disable the guard the same way). Byte-faithful twin of the classic port in
// src/shared/bridge-shared-helpers.js — keep both bodies identical (the
// parity drift guard in tests/classic_recovery_parity.test.mjs compares them).
function isRegressiveForegroundWaitingRow(timeline, turnId, receipt) {
  if (receipt.state !== 'waiting') return false;
  const operationId = stringOrNull(receipt.operation_id);
  for (let index = timeline.length - 1; index >= 0; index -= 1) {
    const row = timeline[index];
    if (!row || row.event !== 'model_recovery' || String(row.turn_id) !== turnId || !row.model_recovery) continue;
    const prev = row.model_recovery;
    const prevOp = stringOrNull(prev.operation_id);
    if (operationId && prevOp && operationId !== prevOp) continue;
    if (prev.state === 'recovered' || prev.state === 'interrupted') return true;
    if (prev.state !== 'cancelled' && prev.state !== 'stopped') continue;
    const prevAttempt = numberOrNull(prev.attempt);
    const nextAttempt = numberOrNull(receipt.attempt);
    if (prevAttempt == null || nextAttempt == null || nextAttempt <= prevAttempt) return true;
  }
  return false;
}

function normalizedRecoveryTurnId(event, localToFetchedTurnId) {
  const raw = event && event.turn_id != null && event.turn_id !== ''
    ? String(event.turn_id)
    : (event && event.model_recovery && event.model_recovery.turn_id != null
      ? String(event.model_recovery.turn_id)
      : '');
  if (!raw) return '';
  return localToFetchedTurnId && localToFetchedTurnId.has(raw)
    ? String(localToFetchedTurnId.get(raw))
    : raw;
}

function timelineEventKey(event, localToFetchedTurnId) {
  if (!event) return null;
  if (event.event === 'model_recovery' && event.model_recovery) {
    // Dedupe by receipt content for operation-scoped receipts; when
    // operation_id is absent the owning turn identity is part of the
    // fallback key so equal-content receipts from distinct turns never
    // suppress each other. waiting / interrupted, different attempts and
    // different retry deadlines always stay distinct.
    const receipt = event.model_recovery;
    const agent = recoveryAgentId(receipt) || '';
    const operation = receipt.operation_id ? String(receipt.operation_id) : '';
    const attempt = receipt.attempt == null ? '' : receipt.attempt;
    const nextRetry = receipt.next_retry_at_ms == null ? '' : receipt.next_retry_at_ms;
    if (!operation) {
      const turn = normalizedRecoveryTurnId(event, localToFetchedTurnId);
      return `model_recovery:turn:${agent}\u0000${turn}\u0000${receipt.state || ''}\u0000${attempt}\u0000${nextRetry}`;
    }
    return `model_recovery:op:${agent}\u0000${operation}\u0000${receipt.state || ''}\u0000${attempt}\u0000${nextRetry}`;
  }
  if (event.event === 'user_start' || event.event === 'assistant_done') {
    return `${event.event}:${event.turn_id || ''}`;
  }
  return `${event.event || ''}:${event.turn_id || ''}:${event.timestamp || ''}`;
}

function timelineSortRank(event) {
  if (event.event === 'user_start') return 0;
  if (event.event === 'assistant_done') return 2;
  return 1;
}

// Pairing window for mapNearbyLocalStartsInTime: a fetched start may pair
// with a local start only when |adjustedFetchedTs − localTs| is within this
// radius. Five minutes because the delta check runs before any anchor gate:
// without anchors offsetMs is 0 and the entire raw client/server skew lands
// inside the delta, so the radius must cover minutes-level skew (with
// anchors the calibrated delta shrinks to latency + median-estimate
// residual, far inside the window). It stays a finite bound so each local
// start scans only a binary-searched in-window slice instead of draining
// every fetched row, and so starts of genuinely different turns far apart in
// time are never offered to the nearest-delta assignment below.
const MAX_LOCAL_START_PAIR_DELTA_MS = 5 * 60_000;
// Ordering grace for doneCandidateAllowed / fetchedCandidatePairingAllowed:
// the offset-adjusted terminal must not precede the candidate's local start.
// A genuine pair can still show the done slightly before the start (median
// clock-offset estimation residual + writer timestamp jitter), so a small
// grace keeps those pairs admissible; 250ms dwarfs that jitter while staying
// far below any real turn duration, so a done belonging to an older turn
// (the server-ahead pairing that used to swallow a repeated prompt's
// terminal record) still fails the check.
const LOCAL_START_DONE_GRACE_MS = 250;

function sendErrorTurnIds(events) {
  return new Set((Array.isArray(events) ? events : [])
    .filter(event => event && event.event === 'assistant_done'
      && String(event.status || '').toLowerCase() === 'send_error' && event.turn_id)
    .map(event => String(event.turn_id)));
}

function fetchedTurnIdsByForegroundOperation(merged, fetchedStartIds, ghostTurnIds) {
  const byOperation = new Map();
  for (const row of merged) {
    const receipt = row && row.model_recovery;
    if (!row || row.event !== 'model_recovery' || !receipt || recoveryAgentId(receipt) !== null || !receipt.operation_id || !row.turn_id) continue;
    const turnId = String(row.turn_id);
    if (!fetchedStartIds.has(turnId) || ghostTurnIds.has(turnId)) continue;
    const operationId = String(receipt.operation_id);
    if (!byOperation.has(operationId)) byOperation.set(operationId, new Set());
    byOperation.get(operationId).add(turnId);
  }
  return byOperation;
}

function earliestDoneTimestampsByTurn(merged) {
  const doneTimesByTurn = new Map();
  for (const event of merged) {
    if (!event || event.event !== 'assistant_done' || !event.turn_id) continue;
    const id = String(event.turn_id);
    const timestamp = Number(event.timestamp) || 0;
    doneTimesByTurn.set(id, doneTimesByTurn.has(id) ? Math.min(doneTimesByTurn.get(id), timestamp) : timestamp);
  }
  return doneTimesByTurn;
}

function mapExactAndOperationLocalStarts(merged, prior, fetchedStartIds, ghostTurnIds, context) {
  const { usedFetchedIds, localToFetchedTurnId, replacedLocalStartIds } = context;
  for (const event of prior) {
    if (!event || event.event !== 'user_start' || !event.turn_id) continue;
    const localId = String(event.turn_id);
    if (!fetchedStartIds.has(localId) || usedFetchedIds.has(localId)) continue;
    usedFetchedIds.add(localId);
    replacedLocalStartIds.add(localId);
  }

  const fetchedByOp = fetchedTurnIdsByForegroundOperation(merged, fetchedStartIds, ghostTurnIds);
  const candidateFetchedByLocal = new Map();
  for (const row of prior) {
    const receipt = row && row.model_recovery;
    if (!row || row.event !== 'model_recovery' || !receipt || recoveryAgentId(receipt) !== null || !receipt.operation_id || !row.turn_id) continue;
    const localId = String(row.turn_id);
    if (replacedLocalStartIds.has(localId)) continue;
    const matched = fetchedByOp.get(String(receipt.operation_id));
    if (!matched || !matched.size) continue;
    if (!candidateFetchedByLocal.has(localId)) candidateFetchedByLocal.set(localId, new Set());
    for (const fetchedId of matched) candidateFetchedByLocal.get(localId).add(fetchedId);
  }
  for (const [localId, candidateIds] of candidateFetchedByLocal) {
    const available = [...candidateIds].filter(fetchedId => !usedFetchedIds.has(fetchedId));
    if (available.length !== 1) continue;
    localToFetchedTurnId.set(localId, available[0]);
    replacedLocalStartIds.add(localId);
    usedFetchedIds.add(available[0]);
  }
}

function estimateClockOffsetMs(localToFetchedTurnId, prior, fetchedUserStarts, cloneEventKeys) {
  const fetchedTsById = new Map(fetchedUserStarts.map(row => [String(row.turn_id), Number(row.timestamp) || 0]));
  const deltas = [];
  for (const event of prior) {
    if (!event || event.event !== 'user_start' || !event.turn_id) continue;
    const localId = String(event.turn_id);
    // A prior start that byte-matches a fetched row (same event, turn id and
    // timestamp) is a verbatim clone written back by a previous
    // non-authoritative hydration, not a genuine local anchor. Pairing it
    // with its own fetched twin yields a delta of 0 and a fake anchored
    // offset that neutralizes every calibrated comparison downstream. An
    // id-colliding row with its own differing timestamp is a real anchor
    // (its delta carries the true skew), so only the verbatim byte-match is
    // excluded; genuine local starts carry ui_native_ ids that can never
    // collide with fetched ids at all.
    if (cloneEventKeys && cloneEventKeys.has(`user_start:${localId}:${Number(event.timestamp) || 0}`)) continue;
    const mapped = localToFetchedTurnId.get(localId)
      || (fetchedTsById.has(localId) ? localId : null);
    if (!mapped || !fetchedTsById.has(String(mapped))) continue;
    const localTs = Number(event.timestamp) || 0;
    const fetchedTs = fetchedTsById.get(String(mapped));
    if (Number.isFinite(localTs) && Number.isFinite(fetchedTs)) deltas.push(fetchedTs - localTs);
  }
  // offset = server − client. anchored=false means no exact/op anchor matched:
  // the offset is then unknown (not 0) and callers must not compare across
  // clock domains.
  if (!deltas.length) return { offsetMs: 0, anchored: false };
  deltas.sort((left, right) => left - right);
  return { offsetMs: deltas[Math.floor(deltas.length / 2)], anchored: true };
}

/// Whether a done-bearing fetched candidate may pair with a local start.
/// With anchors, compare through the calibrated offset (server − client);
/// without anchors the offset is unknown (≠0), so a server-side done and the
/// client clock are incomparable — only locally terminated starts (pure-dedupe
/// pairing, a benign equal-clock scenario) pass the original comparison, and
/// in-flight starts (no local terminal) are always rejected: a server-ahead
/// offset once paired an old turn's done with an in-flight start, so its own
/// later chat:done found no open start and the terminal record was silently
/// swallowed.
function doneCandidateAllowed(doneTs, localTs, localTerminated, clockOffsetMs, hasClockAnchors) {
  if (!hasClockAnchors && !localTerminated) return false;
  return doneTs - clockOffsetMs >= localTs - LOCAL_START_DONE_GRACE_MS;
}

/// Whether a fetched candidate may pair with a local start. A done-bearing
/// candidate defers to doneCandidateAllowed (see its calibration notes). A
/// done-less candidate is still in flight and used to pair with zero
/// evidence, letting a local start be consumed by an older open turn whose
/// real chat:done was then silently lost — the same conservative refusal
/// applies: anchors plus an offset-adjusted freshness comparison, or the
/// in-flight start being the newest in the snapshot (the local start's own
/// turn caught mid-flight by the snapshot).
function fetchedCandidatePairingAllowed(doneTs, fetchedId, fetchedTs, localTs, localTerminated, newestFetchedStartId, clockOffsetMs, hasClockAnchors) {
  if (doneTs != null) return doneCandidateAllowed(doneTs, localTs, localTerminated, clockOffsetMs, hasClockAnchors);
  if (fetchedId === newestFetchedStartId) return true;
  return hasClockAnchors
    && fetchedTs - clockOffsetMs >= localTs - LOCAL_START_DONE_GRACE_MS;
}

/// Binary-search lower bound over the timestamp-ascending fetched starts: the
/// first index whose offset-adjusted timestamp is >= floorAdjusted. Uses the
/// same Number() normalization as the sort comparator, so the ordering it
/// searches is identical to the one the scan walks.
function lowerBoundAdjustedFetchedStart(orderedFetchedStarts, clockOffsetMs, floorAdjusted) {
  let low = 0;
  let high = orderedFetchedStarts.length;
  while (low < high) {
    const mid = Math.floor((low + high) / 2);
    if ((Number(orderedFetchedStarts[mid].timestamp) || 0) - clockOffsetMs < floorAdjusted) low = mid + 1;
    else high = mid;
  }
  return low;
}

function mapNearbyLocalStartsInTime(prior, fetchedUserStarts, ghostTurnIds, doneTimesByTurn, context) {
  const { usedFetchedIds, localToFetchedTurnId, replacedLocalStartIds, clockOffsetMs = 0, hasClockAnchors = false } = context;
  const localStarts = [];
  const seenLocalIds = new Set();
  for (const event of prior) {
    if (!event || event.event !== 'user_start' || !event.turn_id) continue;
    const localId = String(event.turn_id);
    if (replacedLocalStartIds.has(localId) || seenLocalIds.has(localId)) continue;
    seenLocalIds.add(localId);
    localStarts.push({ localId, timestamp: Number(event.timestamp) || 0 });
  }
  // A start already closed by a local terminal (a local assistant_done with
  // the same turn_id): absorbing it into the matching fetched row is pure
  // dedup — the local done/echo are both in the client clock domain and thus
  // comparable.
  const localDoneTurnIds = new Set(prior
    .filter(event => event && event.event === 'assistant_done' && event.turn_id)
    .map(event => String(event.turn_id)));
  const orderedFetchedStarts = [...fetchedUserStarts]
    .filter(row => !ghostTurnIds.has(String(row.turn_id)))
    .sort((left, right) => (Number(left.timestamp) || 0) - (Number(right.timestamp) || 0));
  // The newest visible fetched start is the only done-less candidate that may
  // pair without calibrated evidence (see the in-flight guard below).
  const newestFetchedStartId = orderedFetchedStarts.length
    ? String(orderedFetchedStarts[orderedFetchedStarts.length - 1].turn_id)
    : null;
  const pairs = [];
  for (const local of localStarts) {
    // Rows over-window on the EARLY side are a prefix: the fetched rows are
    // timestamp-ascending and the clock offset is a constant, so every row
    // with an adjusted timestamp below (localTs - window) can never pair. The
    // pre-fix `continue` scan drained that whole prefix per local start — an
    // L x F product per hydration that compounds because unpaired local starts
    // accumulate across switch-backs exactly when the server clock trails the
    // client by more than the window (round-8 A16 P3-2: 838ms per switch-back
    // at L=4000/F=20000). Binary-search the lower bound for the first
    // in-window fetched row (see lowerBoundAdjustedFetchedStart); boundary
    // semantics unchanged: the >= bound keeps delta == MAX pairing and the
    // late-side break stays.
    const windowFloorAdjusted = local.timestamp - MAX_LOCAL_START_PAIR_DELTA_MS;
    const firstInWindow = lowerBoundAdjustedFetchedStart(orderedFetchedStarts, clockOffsetMs, windowFloorAdjusted);
    for (let index = firstInWindow; index < orderedFetchedStarts.length; index += 1) {
      const row = orderedFetchedStarts[index];
      const fetchedId = String(row.turn_id);
      if (usedFetchedIds.has(fetchedId)) continue;
      const fetchedTs = Number(row.timestamp) || 0;
      // Compare after subtracting the calibrated client/server clock offset so
      // a constant skew does not prevent pairing.
      const adjustedFetchedTs = fetchedTs - clockOffsetMs;
      const delta = Math.abs(adjustedFetchedTs - local.timestamp);
      if (delta > MAX_LOCAL_START_PAIR_DELTA_MS) {
        // orderedFetchedStarts is timestamp-ascending and the offset is
        // constant, so the adjusted delta grows monotonically: past the
        // window on the late side every remaining row is even further and
        // the scan can stop instead of draining the tail. (The over-window
        // early side is the binary-searched prefix above; the boundary
        // delta == window still pairs.)
        if (adjustedFetchedTs > local.timestamp) break;
        continue;
      }
      const doneTs = doneTimesByTurn.get(fetchedId);
      if (!fetchedCandidatePairingAllowed(doneTs, fetchedId, fetchedTs, local.timestamp, localDoneTurnIds.has(local.localId), newestFetchedStartId, clockOffsetMs, hasClockAnchors)) continue;
      pairs.push({ localId: local.localId, fetchedId, delta, localTs: local.timestamp, fetchedTs });
    }
  }
  pairs.sort((left, right) => (
    left.delta - right.delta || left.localTs - right.localTs || left.fetchedTs - right.fetchedTs
  ));
  for (const pair of pairs) {
    if (replacedLocalStartIds.has(pair.localId) || usedFetchedIds.has(pair.fetchedId)) continue;
    localToFetchedTurnId.set(pair.localId, pair.fetchedId);
    replacedLocalStartIds.add(pair.localId);
    usedFetchedIds.add(pair.fetchedId);
  }
}

// Byte-match keys of fetched rows: a prior row matching one of these is a
// verbatim hydration clone, not local pairing/termination evidence (see the
// clock-offset self-pair exclusion and the clone exclusion of the
// repeated-prompt gate). ONE builder for both call sites
// (mapLocalTurnIdsToFetched and the preserve-live echo gate) prevents the
// key-format drift that would silently un-exclude clones.
function fetchedCloneEventKeySet(events) {
  const keys = new Set();
  for (const event of Array.isArray(events) ? events : []) {
    if (!event || !event.turn_id) continue;
    keys.add(`${event.event}:${String(event.turn_id)}:${Number(event.timestamp) || 0}`);
  }
  return keys;
}

function mapLocalTurnIdsToFetched(merged, fetchedUserStarts, prior) {
  // Never pair local and fetched starts by raw array ordinal: a partial local
  // lane (only turn 3 observed) or a rolled-back send_error ghost turn shifts
  // local ordinals relative to timing turns. Pair only via (1) exact turn_id,
  // (2) a unique shared foreground recovery operation_id on a fetched turn, or
  // (3) clock-offset-adjusted timestamp proximity with 1:1 min-cost greedy
  // assignment that excludes send_error turns and turns completed before the
  // local start. Never fall back to raw array ordinal or a fabricated index.
  const fetchedStartIds = new Set(fetchedUserStarts.map(event => String(event.turn_id)));
  const ghostTurnIds = sendErrorTurnIds(merged);
  const doneTimesByTurn = earliestDoneTimestampsByTurn(merged);
  const fetchedCloneEventKeys = fetchedCloneEventKeySet(merged);
  const context = {
    usedFetchedIds: new Set(),
    localToFetchedTurnId: new Map(),
    replacedLocalStartIds: new Set(),
  };
  mapExactAndOperationLocalStarts(merged, prior, fetchedStartIds, ghostTurnIds, context);
  const clock = estimateClockOffsetMs(context.localToFetchedTurnId, prior, fetchedUserStarts, fetchedCloneEventKeys);
  context.clockOffsetMs = clock.offsetMs;
  context.hasClockAnchors = clock.anchored;
  mapNearbyLocalStartsInTime(prior, fetchedUserStarts, ghostTurnIds, doneTimesByTurn, context);
  return {
    localToFetchedTurnId: context.localToFetchedTurnId,
    replacedLocalStartIds: context.replacedLocalStartIds,
    clockOffsetMs: clock.offsetMs,
    hasClockAnchors: clock.anchored,
  };
}

function collectExtraTimelineEvents(merged, prior, localToFetchedTurnId, replacedLocalStartIds) {
  // Merge by dedupe only; never drop local rows by a fetched max-timestamp
  // watermark: the snapshot may be cut before later local turns. Only local
  // user_starts positively paired with a fetched start (replacedLocalStartIds)
  // are removed as duplicates; an unpaired local user_start is a real local
  // turn whose backend user_start is not in this snapshot and must survive so
  // a later chat:done writes its assistant_done onto it.
  const keys = new Set(merged.map(event => timelineEventKey(event, localToFetchedTurnId)).filter(Boolean));
  const doneTurnIds = new Set(merged
    .filter(event => event.event === 'assistant_done' && event.turn_id)
    .map(event => String(event.turn_id)));
  const extra = [];
  for (const event of prior) {
    if (event.event === 'user_start') {
      const localId = event.turn_id ? String(event.turn_id) : '';
      if (localId && replacedLocalStartIds.has(localId)) continue;
    }
    if (event.event === 'assistant_done' && event.turn_id) {
      const mappedTurnId = localToFetchedTurnId.get(String(event.turn_id)) || String(event.turn_id);
      const key = `assistant_done:${mappedTurnId}`;
      if (doneTurnIds.has(mappedTurnId) || keys.has(key)) continue;
      keys.add(key);
      doneTurnIds.add(mappedTurnId);
      const copy = { ...event, turn_id: mappedTurnId };
      // A surviving prior row that is itself an old fetch clone keeps the
      // marker: the clone origin must survive consecutive refetches that omit
      // the row.
      if (event.hydrationClone) markHydrationClone(copy);
      extra.push(copy);
      continue;
    }
    const key = timelineEventKey(event, localToFetchedTurnId);
    if (key && keys.has(key)) continue;
    if (key) keys.add(key);
    const copy = { ...event };
    if (event.hydrationClone) markHydrationClone(copy);
    extra.push(copy);
  }
  return extra;
}

function rebindForegroundRecoveryTurnIds(combined, localToFetchedTurnId) {
  // Rebind a foreground model_recovery without a matching user_start in
  // combined to the nearest preceding OPEN user_start (explicit confident
  // mapping first, then open start fallback), so a leftover local turn_id does
  // not make pairDeepSeekTimeline emit an orphaned empty startedAt record and
  // never attaches to an already completed turn.
  const startIds = new Set(combined
    .filter(event => event.event === 'user_start' && event.turn_id)
    .map(event => String(event.turn_id)));
  const completedIds = new Set();
  let lastOpenStartId = null;
  for (const event of combined) {
    if (event.event === 'user_start' && event.turn_id) {
      const id = String(event.turn_id);
      lastOpenStartId = completedIds.has(id) ? null : id;
      continue;
    }
    if (event.event === 'assistant_done' && event.turn_id) {
      completedIds.add(String(event.turn_id));
      if (lastOpenStartId === String(event.turn_id)) lastOpenStartId = null;
      continue;
    }
    if (event.event !== 'model_recovery' || !event.model_recovery || recoveryAgentId(event.model_recovery) !== null) continue;
    const turnId = event.turn_id ? String(event.turn_id) : '';
    const mappedId = localToFetchedTurnId.get(turnId);
    if (mappedId) {
      event.turn_id = mappedId;
      // The row now belongs to a fetched (hydrated) turn, so the merge-time
      // localOnly marker (stamped on surviving local extras) must go: timeline
      // record consumers (pairDeepSeekTimeline/assignDeepSeekTimelines) would
      // otherwise exclude the record from hydrated-turn assignment.
      delete event.localOnly;
    } else if ((!turnId || !startIds.has(turnId)) && lastOpenStartId) {
      event.turn_id = lastOpenStartId;
    }
  }
}

// Same-millisecond events sort in the user_start → model_recovery →
// assistant_done causal order so analyzeRecoveryTimeline and
// pairDeepSeekTimeline (timestamp sort) agree. Shared by the cold-open path
// (no prior live rows) and the merge path — the cold path used to skip it
// entirely, leaving scrambled producer arrival order on equal stamps.
function sortTimelineCausally(events) {
  return [...events].sort((left, right) => (
    (Number(left.timestamp) || 0) - (Number(right.timestamp) || 0)
      || timelineSortRank(left) - timelineSortRank(right)
  ));
}

// Non-enumerable origin marker for rows that came verbatim from a server
// fetch (mergeRecoveryTimeline clones them into lane.timeline). Non-enumerable
// keeps it invisible to spread/JSON/deep-equal consumers, while surviving on
// the exact objects a later hydrate reads back from lane.timeline. The marker
// is what lets local-evidence predicates tell a genuine local row from a
// stale server-stamped clone even when the current fetch no longer carries
// the row (failed/omitting refetch), which the byte-match exclusion alone
// cannot do.
function markHydrationClone(event) {
  Object.defineProperty(event, 'hydrationClone', { value: true, enumerable: false, configurable: true });
}

function mergeRecoveryTimeline(fetched, live) {
  const merged = (Array.isArray(fetched) ? fetched : []).filter(Boolean).map(event => {
    const clone = { ...event };
    markHydrationClone(clone);
    return clone;
  });
  const prior = (Array.isArray(live) ? live : []).filter(Boolean);
  if (!prior.length) return { timeline: sortTimelineCausally(merged), localToFetchedTurnId: new Map(), clockOffsetMs: 0, hasClockAnchors: false };

  const fetchedUserStarts = merged.filter(event => event.event === 'user_start' && event.turn_id);
  const { localToFetchedTurnId, replacedLocalStartIds, clockOffsetMs, hasClockAnchors } = mapLocalTurnIdsToFetched(merged, fetchedUserStarts, prior);
  const extra = collectExtraTimelineEvents(merged, prior, localToFetchedTurnId, replacedLocalStartIds);
  // Local lane events carry a ui_turn_index relative to the lane's local item
  // list; once merged into a hydrated timeline that index is stale. Strip it
  // here and recompute only where the hydrated user turns can align it.
  const fetchedTurnIdSet = new Set(merged
    .filter(event => event.event === 'user_start' && event.turn_id)
    .map(event => String(event.turn_id)));
  for (const event of extra) {
    delete event.ui_turn_index;
    // Mark surviving local turns that do not exist in the fetched snapshot so
    // projection prefers hydrated records for hydrated turns (never letting a
    // stale local record steal a hydrated turn's lifecycle).
    if (event.turn_id && !fetchedTurnIdSet.has(String(event.turn_id))) {
      Object.defineProperty(event, 'localOnly', { value: true, enumerable: false, configurable: true });
    }
  }
  // Same-millisecond events sort in the user_start → model_recovery →
  // assistant_done causal order (see sortTimelineCausally).
  const combined = sortTimelineCausally([...merged, ...extra]);
  rebindForegroundRecoveryTurnIds(combined, localToFetchedTurnId);
  // Dedupe AFTER rebinding turn_id: rebinding can make a local row collide with
  // an existing fetched row on the same owning turn.
  const seen = new Set();
  const timeline = combined.filter(event => {
    const key = timelineEventKey(event, null);
    if (!key) return true;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
  return { timeline, localToFetchedTurnId, clockOffsetMs, hasClockAnchors };
}

function preferNewerRecoveryReceipt(left, right) {
  const leftAttempt = Number(left.attempt) || 0;
  const rightAttempt = Number(right.attempt) || 0;
  if (rightAttempt !== leftAttempt) return rightAttempt > leftAttempt ? right : left;
  const leftRetry = Number(left.next_retry_at_ms) || 0;
  const rightRetry = Number(right.next_retry_at_ms) || 0;
  if (rightRetry !== leftRetry) return rightRetry > leftRetry ? right : left;
  return right;
}

function insertRecoveryNoticesIntoTurns(items, placements) {
  if (!placements.length) return items;
  const userIndices = [];
  items.forEach((item, index) => {
    if (item && item.type === 'user') userIndices.push(index);
  });
  const byPosition = new Map();
  for (const { item, targetUserIndex, boundaryUserIndex } of placements) {
    let position = items.length;
    // Owning user bubble's slice end (before the next user bubble). An orphan
    // without an owning user bubble but preceding a known later user turn is
    // inserted immediately before that user bubble; otherwise appended at the
    // end of items (detached child with no local turn context).
    if (Number.isSafeInteger(targetUserIndex) && targetUserIndex >= 0 && targetUserIndex < userIndices.length) {
      position = userIndices[targetUserIndex + 1] ?? items.length;
    } else if (Number.isSafeInteger(boundaryUserIndex)
        && boundaryUserIndex >= 0 && boundaryUserIndex < userIndices.length) {
      position = userIndices[boundaryUserIndex];
    }
    if (!byPosition.has(position)) byPosition.set(position, []);
    byPosition.get(position).push(item);
  }
  const positions = [...byPosition.keys()].sort((left, right) => left - right);
  const result = [];
  let cursor = 0;
  for (const position of positions) {
    result.push(...items.slice(cursor, position), ...byPosition.get(position));
    cursor = position;
  }
  result.push(...items.slice(cursor));
  return result;
}

function startTurnIdForReceipt(userStarts, itemRecoveryTurnId, receipt, recoveryTimeline, localToFetchedTurnId) {
  const matched = recoveryTimeline.matchEntry(receipt, null);
  if (matched && matched.turnId
      && userStarts.some(event => String(event.turn_id) === String(matched.turnId))) {
    return String(matched.turnId);
  }
  const mappedItemTurn = itemRecoveryTurnId
    ? (localToFetchedTurnId.get(String(itemRecoveryTurnId)) || String(itemRecoveryTurnId))
    : null;
  if (mappedItemTurn && userStarts.some(event => String(event.turn_id) === mappedItemTurn)) {
    return mappedItemTurn;
  }
  return null;
}

function liveCandidatePlacement(item, isChild, priorUserIndex, context) {
  const { userStarts, recoveryTimeline, sliceForTurnId, priorUserSlices, allowOrdinalFallback, localToFetchedTurnId } = context;
  if (isChild) {
    const priorSlice = priorUserIndex >= 0 ? priorUserSlices[priorUserIndex] : null;
    const sliceIndex = priorSlice == null
      ? (allowOrdinalFallback && priorUserIndex >= 0 ? priorUserIndex : null)
      : priorSlice;
    return { outerTurnId: null, turnId: null, sliceIndex };
  }
  const outerTurnId = startTurnIdForReceipt(userStarts, item.recoveryTurnId, item.modelRecovery, recoveryTimeline, localToFetchedTurnId);
  const turnId = outerTurnId
    || (item.recoveryTurnId ? String(localToFetchedTurnId.get(String(item.recoveryTurnId)) || item.recoveryTurnId) : null);
  const directSlice = sliceForTurnId(outerTurnId) ?? sliceForTurnId(item.recoveryTurnId);
  const sliceIndex = directSlice == null && allowOrdinalFallback && priorUserIndex >= 0 ? priorUserIndex : directSlice;
  return { outerTurnId, turnId, sliceIndex };
}

function collectLiveRecoveryCandidates(priorItems, context) {
  const candidates = [];
  let priorUserIndex = -1;
  for (const item of priorItems) {
    if (item && item.type === 'user') {
      priorUserIndex += 1;
      continue;
    }
    if (!item?.modelRecovery || !isPreservableLiveRecoveryNotice(item)) continue;
    const receipt = item.modelRecovery;
    const agentId = recoveryAgentId(receipt);
    const isChild = agentId !== null;
    if (!isChild && !context.isTurnLive) continue;
    const { outerTurnId, turnId, sliceIndex } = liveCandidatePlacement(item, isChild, priorUserIndex, context);
    // Child entries live under outer timing group agent:<id>, never the root
    // user turn id, so child closure matching passes no root turn filter.
    if (context.recoveryTimeline.isReceiptClosed(receipt, isChild ? null : (outerTurnId || null))) continue;
    const recoveryScopeTurnId = isChild
      ? `agent:${agentId}`
      : (turnId || (item.recoveryTurnId ? String(item.recoveryTurnId) : null));
    candidates.push({
      item: { ...item },
      receipt,
      turnId: isChild ? null : turnId,
      recoveryScopeTurnId,
      sliceIndex,
      boundaryUserIndex: null,
      slotPriority: sliceIndex == null ? 0 : 2,
    });
  }
  return candidates;
}

function sameLineageForSettledCheck(left, right) {
  const leftOp = stringOrNull(left.operation_id);
  const rightOp = stringOrNull(right.operation_id);
  if (leftOp || rightOp) return Boolean(leftOp && rightOp && leftOp === rightOp);
  return sameRecoveryReceiptIdentity(left, right);
}

// Whether a settled (non-waiting) prior item settles the lineage for an OPEN
// waiting candidate. Attempt-aware, mirroring the shared rules the other two
// layers already apply (round-8 A3): the analyzer reopens a cancelled/stopped
// entry on a strictly newer attempt of an unblocked turn
// (model-recovery.js applyReceiptState), the live upsert reopens the same
// shape in place (model-recovery.js shouldSkipExistingUpsert —
// "cancelled/stopped reopen on a strictly newer attempt"), and
// recovered/interrupted are episode-final. Only a LAGGING disk waiting row
// (attempt <= the settled prior's attempt, or attempts unknown so a reopen
// cannot be proven) must stay suppressed. The candidate is always a
// waitingForegroundEntries row (state 'waiting').
function settledPriorSettlesWaitingRow(prior, receipt) {
  if (prior.state === 'recovered' || prior.state === 'interrupted') return true;
  const reopenable = prior.state === 'cancelled' || prior.state === 'stopped';
  if (!reopenable) return true;
  const priorAttempt = numberOrNull(prior.attempt);
  const nextAttempt = numberOrNull(receipt.attempt);
  const strictlyNewer = priorAttempt != null && nextAttempt != null && nextAttempt > priorAttempt;
  return !strictlyNewer;
}

function hiddenPriorSettles(hiddenPrior, receipt, turnId, sliceIndex, allowOrdinalFallback) {
  return hiddenPrior.some(entry => {
    if (!sameLineageForSettledCheck(entry.item.modelRecovery, receipt)) return false;
    let inScope;
    if (entry.mappedItemTurn && turnId) inScope = entry.mappedItemTurn === String(turnId);
    else if (entry.sliceIndex == null || sliceIndex == null) {
      inScope = Boolean(allowOrdinalFallback && sliceIndex != null && entry.priorUserIndex === sliceIndex);
    } else {
      inScope = entry.sliceIndex === sliceIndex;
    }
    if (!inScope) return false;
    return settledPriorSettlesWaitingRow(entry.item.modelRecovery, receipt);
  });
}

function persistedSlotPriority(sliceIndex, boundaryUserIndex) {
  // The boundary tier (slotPriority 1) is defensively unreachable: an open
  // persisted waiting entry either resolves its own slice (tier 2) or, being
  // an orphan, has no later visible start for orphanBoundaryUserIndex to
  // bind (see its comment). Kept as a guard, not an extension point.
  if (sliceIndex == null) return boundaryUserIndex == null ? 0 : 1;
  return 2;
}

function orphanBoundaryUserIndex(laneTimeline, visibleUserStarts, turnId, receipt) {
  // Defensively unreachable channel (round-10 A1): this lookup can only
  // matter when an OPEN persisted waiting entry's own turn has no visible
  // user_start (sliceIndex == null) while a LATER visible user_start still
  // exists in the fetched timeline. applyUserStart (model-recovery.js)
  // closes every open foreground entry of another turn the moment any
  // user_start row is applied, marks it turn_closed, and nothing reopens a
  // closed entry — so a surviving orphan entry proves no later visible
  // start exists and the findIndex below always misses. Kept as a guard
  // against hand-edited timelines / analyzer drift; do not build new
  // placement tiers on this channel.
  if (!turnId) return null;
  const opKey = stringOrNull(receipt.operation_id);
  const row = laneTimeline.find(event => event?.event === 'model_recovery' && String(event.turn_id) === String(turnId)
    && (!opKey || String(event.model_recovery?.operation_id || '') === opKey));
  const rowTs = Number(row?.timestamp) || 0;
  if (rowTs <= 0) return null;
  const nextIdx = visibleUserStarts.findIndex(event => Number(event.timestamp || 0) > rowTs);
  return nextIdx >= 0 ? nextIdx : null;
}

function collectPersistedRecoveryCandidates(priorItems, context) {
  const {
    recoveryTimeline, isTurnLive, laneTimeline, visibleUserStarts,
    sliceForTurnId, priorUserSlices, allowOrdinalFallback, localToFetchedTurnId,
  } = context;
  if (!isTurnLive) return [];
  const candidates = [];
  const hiddenPrior = [];
  let priorUserIndex = -1;
  for (const item of Array.isArray(priorItems) ? priorItems : []) {
    if (item && item.type === 'user') {
      priorUserIndex += 1;
      continue;
    }
    if (!item?.modelRecovery || isPreservableLiveRecoveryNotice(item)) continue;
    const mappedItemTurn = item.recoveryTurnId
      ? String(localToFetchedTurnId.get(String(item.recoveryTurnId)) || item.recoveryTurnId)
      : null;
    const sliceIndex = priorUserIndex >= 0 ? priorUserSlices[priorUserIndex] : null;
    hiddenPrior.push({ item, mappedItemTurn, sliceIndex, priorUserIndex });
  }
  for (const { turnId, receipt } of recoveryTimeline.waitingForegroundEntries()) {
    const sliceIndex = sliceForTurnId(turnId);
    // A lineage already settled/hidden locally in this same owning scope must
    // not be re-materialized by a lagging disk waiting row. Scope comparison
    // uses mapped outer turn ids / resolved slice indices, not raw turn ids.
    if (hiddenPriorSettles(hiddenPrior, receipt, turnId, sliceIndex, allowOrdinalFallback)) continue;
    const boundaryUserIndex = sliceIndex == null ? orphanBoundaryUserIndex(laneTimeline, visibleUserStarts, turnId, receipt) : null;
    candidates.push({
      item: null,
      receipt,
      turnId: turnId ? String(turnId) : null,
      recoveryScopeTurnId: turnId ? String(turnId) : null,
      sliceIndex,
      boundaryUserIndex,
      slotPriority: persistedSlotPriority(sliceIndex, boundaryUserIndex),
    });
  }
  return candidates;
}

// Direction-aware same-wait gate for the op-less collapse below — a local port
// of hasOpLessDeadlineContinuity (bridge-shared-helpers.js), kept byte-faithful
// to the bridge contract so the native hydration collapse cannot resolve the
// ambiguity the bridge refuses: ceiling-only op-less identity cannot tell a
// same-wait lag/progression from two DISTINCT waits at different attempts.
// numericRetryAt itself is NOT ported: it is the shared export from
// model-recovery.js (imported above), so the deadline parsing cannot drift
// between the analyzer and this gate.
// - cached-wins (persisted attempt < cached attempt): attempt progression
//   within one wait moves the retry deadline monotonically forward, so the
//   persisted row can only be an earlier attempt of the cached card's wait
//   when its deadline is not later than the cached one; a 2+ attempt gap
//   proves distinct waits.
// - persisted-wins (persisted attempt > cached attempt): replacing the cached
//   card additionally requires a strictly later deadline (monotone
//   progression) — without it the stale OPEN row of a crashed wait replaced a
//   NEW wait's live card on attempt ordering alone.
// - Equal attempts collapse only on equal deadlines; missing/degenerate
//   deadlines on either side carry no ordering evidence and render both.
function hasOpLessDeadlineContinuity(cached, persisted) {
  const cachedRetryAt = numericRetryAt(cached);
  const persistedRetryAt = numericRetryAt(persisted);
  if (cachedRetryAt == null || persistedRetryAt == null) return false;
  const cachedAttempt = Number(cached.attempt) || 0;
  const persistedAttempt = Number(persisted.attempt) || 0;
  if (persistedAttempt >= cachedAttempt) {
    if (persistedAttempt === cachedAttempt) return persistedRetryAt === cachedRetryAt;
    return persistedRetryAt > cachedRetryAt;
  }
  if (cachedAttempt - persistedAttempt >= 2) return false;
  return persistedRetryAt <= cachedRetryAt;
}

// Equal-attempt twin within the analyzer's adoption tolerance: adoptReceiptEntry
// (model-recovery.js) lets an op-less waiting heartbeat mirror an open op-keyed
// entry when the retry deadlines sit within 5s, because the two wire forms of
// one foreground retry loop can stamp the deadline on slightly different
// clocks (client echo vs server row). The mixed fold needs the same tolerance:
// strict equal-deadline continuity alone refuses exactly that shape and
// double-cards the lineage. Missing deadlines on either side carry no
// counter-evidence, mirroring the adoption gate's null handling.
function hasEqualAttemptDeadlineTwin(left, right) {
  if ((Number(left.attempt) || 0) !== (Number(right.attempt) || 0)) return false;
  const leftRetryAt = numericRetryAt(left);
  const rightRetryAt = numericRetryAt(right);
  if (leftRetryAt == null || rightRetryAt == null) return true;
  return Math.abs(leftRetryAt - rightRetryAt) <= 5000;
}

function preferCandidateReceipt(left, right) {
  const leftAttempt = Number(left.attempt) || 0;
  const rightAttempt = Number(right.attempt) || 0;
  const leftRetry = Number(left.next_retry_at_ms) || 0;
  const rightRetry = Number(right.next_retry_at_ms) || 0;
  if (leftAttempt === rightAttempt && leftRetry === rightRetry && left.operation_id && !right.operation_id) {
    return left;
  }
  return preferNewerRecoveryReceipt(left, right);
}

function candidateSlotScore(candidate) {
  // The +5 boundary term is defensively unreachable: open persisted orphans
  // never carry a boundaryUserIndex (see orphanBoundaryUserIndex). Kept so
  // the tier ordering stays intact if the guard ever fires instead of
  // silently outranking a slice-aligned candidate.
  return (Number.isSafeInteger(candidate.sliceIndex) ? 10 : 0)
    + (Number.isSafeInteger(candidate.boundaryUserIndex) ? 5 : 0)
    + (candidate.slotPriority || 0);
}

function reduceCandidateGroup(group) {
  const merged = { ...group[0] };
  for (let index = 1; index < group.length; index += 1) {
    const candidate = group[index];
    merged.receipt = preferCandidateReceipt(merged.receipt, candidate.receipt);
    if (candidateSlotScore(candidate) > candidateSlotScore(merged)) {
      merged.sliceIndex = candidate.sliceIndex;
      merged.boundaryUserIndex = candidate.boundaryUserIndex;
      merged.slotPriority = candidate.slotPriority;
    }
    if (!merged.turnId && candidate.turnId) merged.turnId = candidate.turnId;
    if (!merged.recoveryScopeTurnId && candidate.recoveryScopeTurnId) {
      merged.recoveryScopeTurnId = candidate.recoveryScopeTurnId;
    }
  }
  return merged;
}

function candidateGroupKey(candidate) {
  const operationId = stringOrNull(candidate.receipt.operation_id);
  const agent = recoveryAgentId(candidate.receipt) || '';
  if (operationId) return `op:${agent}:${operationId}`;
  if (agent) return `child-turn:${agent}:${candidate.recoveryScopeTurnId || 'end'}`;
  if (candidate.turnId) return `turn:${candidate.turnId}`;
  const sliceKey = Number.isSafeInteger(candidate.sliceIndex) ? candidate.sliceIndex : 'end';
  return `ordinal:${sliceKey}`;
}

function mergeReducedForegroundGroups(reduced) {
  const result = [];
  const fgByTurn = new Map();
  for (const candidate of reduced) {
    if (recoveryAgentId(candidate.receipt) !== null) {
      result.push(candidate);
      continue;
    }
    const turnKey = candidate.turnId || `slice:${candidate.sliceIndex ?? 'none'}:${candidate.recoveryScopeTurnId || ''}`;
    if (!fgByTurn.has(turnKey)) fgByTurn.set(turnKey, []);
    fgByTurn.get(turnKey).push(candidate);
  }
  for (const list of fgByTurn.values()) {
    const opCandidates = list.filter(candidate => stringOrNull(candidate.receipt.operation_id) !== null);
    if (opCandidates.length === 1 && list.length > 1) {
      // Gate each op-less arm on the same-wait evidence the analyzer accepts
      // before folding it into the op card: direction-aware deadline
      // continuity, or an equal-attempt twin within adoptReceiptEntry's 5s
      // adoption tolerance. Without the gate a deadline-refused arm (a stale
      // crashed ceiling) folded into the op card anyway, won by attempt
      // alone, and carried the lineage op id — every later live heartbeat
      // then missed the upsert match and the fresh wait was frozen at the
      // stale ceiling. Refused arms render beside the op card; closure still
      // heals the stale rows.
      const foldsIntoOpCard = candidate => stringOrNull(candidate.receipt.operation_id) !== null
        || hasOpLessDeadlineContinuity(opCandidates[0].receipt, candidate.receipt)
        || hasEqualAttemptDeadlineTwin(opCandidates[0].receipt, candidate.receipt);
      const merged = reduceCandidateGroup(list.filter(foldsIntoOpCard));
      // The op-bearing receipt is the lineage identity (live upsert matches
      // XOR-equal operation_id, and the analyzer keys the same way), so the
      // merged card keeps it even when preferCandidateReceipt let a strictly
      // newer op-less twin win the recency comparison. The plain receipt swap
      // also threw the newest observed wait state away: the card regressed to
      // the stale op receipt's attempt/deadline copy, and being op-bearing it
      // made the next op-less live heartbeat miss the upsert match and
      // double-card. Heal like adoptReceiptEntry does — keep identity with the
      // newest state. recoveryNotice never reads operation_id, so the heal
      // cannot desync the rendered bubble copy.
      const newestReceipt = merged.receipt;
      merged.receipt = { ...newestReceipt, operation_id: opCandidates[0].receipt.operation_id };
      result.push(merged, ...list.filter(candidate => !foldsIntoOpCard(candidate)));
    } else {
      result.push(...list);
    }
  }
  return result;
}

function reduceOpLessTurnGroup(group) {
  // Op-less foreground candidates under one owning turn carry only the attempt
  // ceiling as identity — collapse a pair ONLY when the deadline direction is
  // consistent with one retry lineage (hasOpLessDeadlineContinuity above,
  // mirroring the bridge dedupe gate); otherwise render both cards and let
  // closure heal the stale row. Candidates arrive live-first, persisted-last,
  // so the first-seen side plays the cached role like the bridge scan.
  const output = [];
  for (const candidate of group) {
    let targetIndex = -1;
    for (let index = 0; index < output.length; index += 1) {
      if (hasOpLessDeadlineContinuity(output[index].receipt, candidate.receipt)) {
        targetIndex = index;
        break;
      }
    }
    if (targetIndex < 0) output.push(candidate);
    else output[targetIndex] = reduceCandidateGroup([output[targetIndex], candidate]);
  }
  return output;
}

function mergeRecoveryCandidatesByTurnIdentity(candidates) {
  const groups = new Map();
  for (const candidate of candidates) {
    const groupKey = candidateGroupKey(candidate);
    if (!groups.has(groupKey)) groups.set(groupKey, []);
    groups.get(groupKey).push(candidate);
  }
  // Collapse each identity group across attempts to its newest candidate
  // (one bubble per retry lineage), then merge a foreground no-op group into
  // the single op group on the same owning turn (mixed op/no-op wire forms of
  // one foreground retry loop) — never merging two distinct op lineages.
  // The ceiling-only turn: groups of op-less foreground candidates collapse
  // through the direction-aware deadline gate instead of attempt order alone.
  const reduced = [];
  for (const [groupKey, group] of groups) {
    if (groupKey.startsWith('turn:')) reduced.push(...reduceOpLessTurnGroup(group));
    else reduced.push(reduceCandidateGroup(group));
  }
  return mergeReducedForegroundGroups(reduced);
}

// Merge live preserved notices (unclosed waiting only; foreground requires
// the turn to be live) with persisted unclosed foreground waiting notices
// (materialized only on a live turn), dedupe by owning turn + lineage identity,
// keep the newest attempt / next_retry_at_ms while healing the lineage
// identity onto that newest state when a mixed op/op-less wire form collapses
// (mergeReducedForegroundGroups), and map each notice to its owning user turn
// slice via outer turn ids (never raw inner receipt.turn_id).
function deriveHydrationRecoveryPlacements(priorItems, rebuiltItems, priorTimeline, laneTimeline, recoveryTimeline, language, isTurnLive, nextIdFn, localToFetchedTurnId) {
  const userStarts = laneTimeline.filter(event => event && event.event === 'user_start' && event.turn_id);
  const sendErrorIds = sendErrorTurnIds(laneTimeline);
  const visibleUserStarts = userStarts.filter(event => !sendErrorIds.has(String(event.turn_id)));
  const rebuiltUserCount = rebuiltItems.filter(item => item && item.type === 'user').length;
  // When saved messages still contain a rejected (send_error) user bubble, the
  // rebuilt user bubbles align 1:1 with ALL user_starts (including the ghost
  // start); otherwise they align with non-send_error user_starts.
  const alignmentStarts = rebuiltUserCount === visibleUserStarts.length ? visibleUserStarts : userStarts;
  // turn_id → first alignmentStarts position, prebuilt once per hydrate:
  // sliceForTurnId used to rescan the whole start list (findIndex) for every
  // candidate resolution. First occurrence wins so duplicate turn ids keep
  // the findIndex semantics byte-identically.
  const sliceIndexByTurnId = new Map();
  alignmentStarts.forEach((event, index) => {
    const key = String(event.turn_id);
    if (!sliceIndexByTurnId.has(key)) sliceIndexByTurnId.set(key, index);
  });
  const sliceForTurnId = outerTurnId => {
    if (!outerTurnId) return null;
    const index = sliceIndexByTurnId.get(String(outerTurnId));
    return index != null && index < rebuiltUserCount ? index : null;
  };
  const priorSendErrorIds = sendErrorTurnIds(priorTimeline);
  // Insertion-ordered dedupe (Set iteration order matches the former
  // array+includes push order byte-identically).
  const priorOuterTurnIds = new Set();
  for (const event of priorTimeline) {
    if (!event || event.event !== 'user_start' || !event.turn_id) continue;
    const localId = String(event.turn_id);
    if (priorSendErrorIds.has(localId)) continue;
    priorOuterTurnIds.add(String(localToFetchedTurnId.get(localId) || localId));
  }
  const priorUserSlices = [...priorOuterTurnIds].map(outerTurnId => sliceForTurnId(outerTurnId));
  const priorUserCount = priorItems.filter(item => item && item.type === 'user').length;
  const context = {
    userStarts,
    visibleUserStarts,
    laneTimeline,
    recoveryTimeline,
    isTurnLive,
    sliceForTurnId,
    priorUserSlices,
    allowOrdinalFallback: priorUserCount === rebuiltUserCount && priorUserCount > 0,
    localToFetchedTurnId,
  };
  const candidates = [
    ...collectLiveRecoveryCandidates(priorItems, context),
    ...collectPersistedRecoveryCandidates(priorItems, context),
  ];
  const merged = mergeRecoveryCandidatesByTurnIdentity(candidates);
  const placements = [];
  for (const candidate of merged) {
    const text = recoveryNotice(candidate.receipt, language);
    if (!text) continue;
    const item = {
      ...candidate.item,
      id: nextIdFn(),
      type: 'system',
      modelRecovery: candidate.receipt,
      text,
      turnErrorNotice: true,
      legacyConversationOnly: false,
    };
    // Always refresh recoveryTurnId to the canonical scope: mapped outer turn
    // id for foreground items, agent:<id> for child items (matching live upsert
    // owningTurnId), never a stale pre-merge ui_native_*/inner turn id.
    if (candidate.recoveryScopeTurnId) item.recoveryTurnId = candidate.recoveryScopeTurnId;
    else delete item.recoveryTurnId;
    placements.push({ item, targetUserIndex: candidate.sliceIndex, boundaryUserIndex: candidate.boundaryUserIndex });
  }
  return placements;
}

// Persisted per-lane authority flag: rewind/undo truncate the transcript and
// must force the next load of this lane (even after a session switch or a
// superseded in-flight load) to hydrate authoritatively instead of merging the
// truncated turns back from the prior lane timeline.
//
// Arming ownership (round-10 A4 P3-1): every arm mints a fresh monotonic
// token, but only the arm that CREATED the current arming owns it. A later
// rewind/undo that arms while the flag is already armed (an earlier rewind's
// authoritative reload is still pending or failed awaiting retry) shares the
// flag WITHOUT taking ownership, so its rejected invoke cannot drop the
// still-outstanding authority (clearNativeLaneAuthoritativeReload). The
// snapshot loader's clear-on-success is an unconditional consume that resets
// both fields.
let nativeLaneAuthoritativeReloadTokenSeq = 0;

export function markNativeLaneAuthoritativeReload(lane) {
  if (!lane) return null;
  nativeLaneAuthoritativeReloadTokenSeq += 1;
  const token = nativeLaneAuthoritativeReloadTokenSeq;
  if (lane.needsAuthoritativeReload !== true) {
    lane.needsAuthoritativeReload = true;
    lane.authoritativeReloadArming = token;
  }
  return token;
}

// Compare-and-clear (round-10 A4 P3-2): drops the authority flag ONLY when
// `token` created the lane's current arming, so a rejected rewind/undo clears
// its own authority while a prior rewind's pending authoritative reload stays
// armed. Returns whether this call consumed the arming.
export function clearNativeLaneAuthoritativeReload(lane, token) {
  if (!lane || lane.needsAuthoritativeReload !== true) return false;
  if (lane.authoritativeReloadArming !== token) return false;
  lane.needsAuthoritativeReload = false;
  lane.authoritativeReloadArming = null;
  return true;
}

const LIVE_BASELINE_KEYS = [
  'type', 'text', 'streaming', 'resolved', 'cardState', 'state', 'success', 'output',
  'modelRecovery', 'legacyConversationOnly', 'recoveryTurnId', 'questions', 'toolCallId',
  'toolId', 'planId', 'planMarkdown', 'statusKey', 'compactPhase', 'userError',
  'localEchoTs', 'restoredAnswers', 'submitting', 'exitCode', 'args', 'name', 'metadata',
];

function snapshotLiveItemForBaseline(item) {
  const snapshot = {};
  for (const key of LIVE_BASELINE_KEYS) snapshot[key] = item[key];
  return snapshot;
}

function captureNativeLaneLiveBaseline(lane) {
  const baseline = new Map();
  for (const item of Array.isArray(lane && lane.items) ? lane.items : []) {
    if (item && item.id != null) baseline.set(item.id, snapshotLiveItemForBaseline(item));
  }
  return baseline;
}

function liveItemChangedSinceBaseline(item, baseline) {
  if (!baseline) return true;
  const previous = baseline.get(item.id);
  if (!previous) return true;
  for (const key of LIVE_BASELINE_KEYS) {
    if (item[key] !== previous[key]) return true;
  }
  return false;
}

function nativeLaneLiveStateActive(lane) {
  if (!lane) return false;
  if (lane.busy || lane.streamId || lane.streamText) return true;
  if (lane.thinking && lane.thinking.active) return true;
  // A compaction window (chat:compaction phase=start) is in-turn live state:
  // its broadcast legitimately bumps the epoch, so the detector must see it
  // or the conservative pending-failure arm still flips on a quiet lane
  // (round-8 P2-1 detector blind spots).
  if (lane.compacting) return true;
  if (openTimelineStart(lane)) return true;
  return (lane.items || []).some(item => item && (
    (item.type === 'tool' && (item.state === 'running' || item.state === 'pending'))
      || (item.type === 'user_input' && !item.resolved)
      || (item.type === 'approval' && !item.resolved)
      || (item.type === 'assistant' && item.streaming)
      || (item.type === 'reasoning' && item.streaming)
      || (item.type === 'plan_card' && item.cardState === 'active' && !item.resolved)
      // A DETACHED CHILD's waiting receipt (agent-scoped) is not parent-turn
      // foreground activity (round-35 P2-1): the parent lane stays sendable
      // while the child retries, and the child's settlement never completes a
      // parent turn — counting the card here let an idle parent's refresh
      // restore busy with nothing left to clear it. Foreground waits (no
      // agent id) keep the conservative activity contract.
      || (item.modelRecovery && !item.legacyConversationOnly
        && item.modelRecovery.state === 'waiting'
        && recoveryAgentId(item.modelRecovery) === null)
  ));
}

function stripUserAttachmentDecoration(text) {
  const raw = String(text == null ? '' : text);
  // The decoration is a whole line: "📎 …" opening the final line and running
  // to end of string (the whole string when it has no newline). A marker that
  // is not the whole final line (mid-line marker, marker on an earlier line,
  // plain text) is left untouched. Checking the final line's head keeps the
  // scan linear — the previous /(?:^|\n+)📎 [^\n]*$/u alternation form was
  // super-linear and failed the Sonar gate, which also rejects a /\n+$/u
  // cleanup regex, so the preceding newline run is stripped with a plain loop.
  const lineStart = raw.lastIndexOf('\n') + 1;
  if (!raw.startsWith('📎 ', lineStart)) return raw;
  // Canonical producer guard: chat.rs display_chat_message appends either a
  // JSON name array ("📎 [\"a.png\"]") or the legacy comma list ("📎 a.png,
  // b.png"), and the optimistic bubble emits plain basenames — every producer
  // form is "📎 " followed by at least one comma/space-separated non-empty
  // name token. A bare or whitespace/comma-only tail is not a producer form
  // and stays untouched. A stricter structural check is impossible (plain
  // basenames are indistinguishable from prose words), so a final prose line
  // that merely starts with "📎 " plus words still strips — the collision
  // surface stays narrow and symmetric (both sides normalize identically).
  const names = raw.slice(lineStart + '📎 '.length).split(/[\s,]+/).filter(Boolean);
  if (!names.length) return raw;
  // Drop the decoration line plus ALL immediately preceding newlines: the
  // optimistic bubble joins the marker with a single newline while the
  // persisted display message (chat.rs display_chat_message) joins with two,
  // so equality matching must not let the extra newline leak into the
  // compared text.
  let start = lineStart;
  while (start > 0 && raw[start - 1] === '\n') start -= 1;
  return raw.slice(0, start);
}

function isWorkspaceMentionLine(line) {
  // Producer mention line: `@${path}` mentions joined by single spaces
  // (CodexAcpView sendBody join). workspace.rs never quotes or sanitizes
  // paths, so a reference path may itself contain spaces — parse RUNS
  // between "space-before-@" separators instead of whitespace tokens: each
  // run is one mention ("@my notes.md" is a single mention of path
  // "my notes.md"), and the line is producer prefix only when EVERY run
  // starts with "@" and its path part carries at least one path character
  // (an empty "@ " run is not a producer form — the previous length-only
  // check still accepted "@a @ " and "@  @x", whose whitespace-only paths
  // this rule rejects).
  const runHasPathCharacter = (runStart, runEnd) => {
    for (let index = runStart + 1; index < runEnd; index += 1) {
      if (!' \t\r'.includes(line[index])) return true;
    }
    return false;
  };
  // Residual ambiguity (inherent at the string layer, honestly disclosed):
  // a prose line that merely STARTS with "@word" and carries spaces parses
  // as a single space-path mention — "@alice please review" is
  // indistinguishable from "@my notes.md" — so it strips too. The
  // normalization is symmetric on both compared sides, so self-matching is
  // unaffected; the only residual harm is a cross-turn collapse onto a
  // distinct turn whose text byte-equals the stripped remainder. Closing
  // that class requires producer-side quoting/encoding of mentions.
  if (!line.startsWith('@')) return false;
  let runStart = 0;
  for (let index = 1; index < line.length; index += 1) {
    if (!(line[index] === ' ' && line[index + 1] === '@')) continue;
    if (!runHasPathCharacter(runStart, index)) return false;
    runStart = index + 1;
    index += 1;
  }
  return runHasPathCharacter(runStart, line.length);
}

function stripWorkspaceReferencePrefix(text) {
  // The optimistic bubble carries the bare display text, while the persisted
  // transcript and the chat:user_message echo keep the workspace-reference
  // mentions as dedicated leading lines ("@docs/a.md @docs/b.md" + blank
  // line — prepended to the wire message in CodexAcpView sendBody and wrapped
  // verbatim by chat.rs display_chat_message). Leading lines that parse as
  // producer mentions (isWorkspaceMentionLine above) are dropped — with the
  // newline run after each — from the compared text so a reference turn
  // matches its optimistic bubble. The strip loops: refs prefixed before a
  // message whose own first line is also all-mentions (typing "@alice @bob"
  // as the first line while attaching a reference) used to consume
  // DIFFERENT lines on the two compared sides and never meet. A body line
  // that does not start with "@" is left untouched.
  let rest = text;
  while (rest.startsWith('@')) {
    const lineEnd = rest.indexOf('\n');
    const firstLine = lineEnd < 0 ? rest : rest.slice(0, lineEnd);
    if (!isWorkspaceMentionLine(firstLine)) break;
    let start = lineEnd < 0 ? rest.length : lineEnd + 1;
    while (start < rest.length && (rest[start] === '\n' || rest[start] === '\r')) start += 1;
    rest = rest.slice(start);
  }
  return rest;
}

function normalizeUserBubbleText(text) {
  // Strip the attachment decoration first (the optimistic bubble joins the
  // marker with one newline, the persisted display message with two), then
  // the workspace-reference mention prefix line.
  return stripWorkspaceReferencePrefix(stripUserAttachmentDecoration(text));
}

function sameUserBubbleText(left, right) {
  if (left === right) return true;
  return normalizeUserBubbleText(left) === normalizeUserBubbleText(right);
}

/// SavedSession messages → lane.items（hydration 是 rerenderFromMessages 的精简版：
/// 覆盖 user / assistant text / thinking / tool_use+tool_result / request_user_input /
/// plan 工具的历史方案卡；persona、成品卡等主聊天专属形态不在代码会话出现，不做还原）。
/// 方案卡降级语义与 work 冷启动对齐：只还原**只读历史卡**（planId 为空、不可批准）——
/// 后端没有按会话查询待批方案快照的接口（mode_state 只有 pending_plan_id，work 侧也不读），
/// 待批方案跨 remount 不再可点批准，用户让 AI 重出方案即可。
// eslint-disable-next-line sonarjs/cognitive-complexity -- session message hydration: restore each persisted shape by category; splitting would lose paired-state semantics
export function hydrateNativeLane(lane, saved, timelineEvents = [], options = {}) {
  const authoritative = Boolean(options && options.authoritative);
  // Authoritative reload whose timeline fetch failed (the loadNativeSessionLaneSnapshot
  // failure sentinel): reconstructing from the disk snapshot alone would wipe
  // lane.timeline and the placements evidence with NO new evidence — the reload
  // never actually happened. Keep prior content untouched (a rendered recovery
  // notice must not vanish) and leave needsAuthoritativeReload armed so a later
  // load retries the authoritative reconstruction.
  if (authoritative && options && options.timelineFetchFailed) {
    lane.needsAuthoritativeReload = true;
    return;
  }
  const priorUndo = lane.optimisticRecoveryUndo || null;
  // 同窗口切回正在跑的会话时，lane 已被 chat:* 事件推进过：磁盘快照（只落已提交
  // 内容）会滞后于实时状态，hydration 后保留 busy，由后续事件继续推进；冷启动
  // 首次 hydration 时 lane 无任何 live 痕迹，未配对的 user_start 只能按中断展示。
  const hadLiveTurn = Boolean(
    lane.busy
      || lane.streamId
      || (lane.thinking && lane.thinking.active)
      || Object.keys(lane.toolMeta).length > 0,
  );
  const messages = saved && Array.isArray(saved.messages) ? saved.messages : [];
  // Tool-gate decisions and guardrail hard-denials are host-visible audit
  // records rather than model messages. Keep them across an authoritative
  // SavedSession rehydrate just like the work/web bridge keeps live-only
  // system items in its session buffer; otherwise a reconnect immediately
  // erases the decision (guardrail notices carry the same live-only shape —
  // round-9 extends the toolGateDecision preserve to chat:guardrail_denied).
  // durabilityNotice (round-32) covers host-side persist/sync failure facts
  // (mode persist_error / ask_error / sync-failed-effective): session creation
  // hydrates immediately after appending them, so without the preserve the
  // unsaved-write note is wiped one frame after it renders.
  const liveAuditNotices = lane.items
    .filter(item => item && item.type === 'system'
      && (item.toolGateDecision || item.guardrailDenied || item.durabilityNotice))
    .map(item => ({ ...item }));
  // Bare ⚠️ transient error bubbles (chat:transient_error fallback, chat:done
  // error fallback, model-service notices) and careful_blocked cards are
  // live-only — saved transcripts never restore them — and carry no stable id
  // the changed-since-baseline arm could re-find, so one rendered before the
  // switch-away baseline used to vanish on the next switch-back. Capture and
  // re-append them like audit notices, but ONLY across non-authoritative
  // hydrations: a rewind/undo authoritative reload intentionally drops prior
  // live state. Rows another preserve channel owns (model recovery/placements,
  // audit notices) and rows hidden by a timeline takeover
  // (legacyConversationOnly) stay excluded. The re-append channel OWNS these
  // rows outright: their source ids are excluded from the changed-since-
  // baseline arm below, because the two channels overlap when the item is
  // created during the load await (missing from the baseline → "changed" →
  // the id-match can never find the fresh-id re-appended copy) and the card
  // used to render twice.
  const transientSourceItems = authoritative ? [] : lane.items
    .filter(item => item && (
      item.type === 'careful_blocked'
      || (item.type === 'system' && !item.legacyConversationOnly && !item.modelRecovery
        && !item.turnErrorNotice && !item.toolGateDecision && !item.guardrailDenied
        && !item.durabilityNotice
        && typeof item.text === 'string' && item.text.startsWith('⚠️'))));
  const priorTransientItems = transientSourceItems.map(item => ({ ...item }));
  const transientOwnedIds = new Set(transientSourceItems.map(item => item.id));
  const priorItems = lane.items;
  // A single ternary avoids a nested ternary (unicorn/no-unnecessary-nested-ternary).
  const priorTimeline = (!authoritative && Array.isArray(lane.timeline)) ? [...lane.timeline] : [];
  const placementsPriorItems = authoritative ? [] : priorItems;
  const fetchedTimeline = Array.isArray(timelineEvents) ? timelineEvents : [];
  // The fetched + live timeline merge (including local↔fetched turn pairing
  // and clock-offset estimation) is hoisted ahead of the live-preserve block:
  // the repeated-prompt matching gate (the localEchoTs comparison below) needs
  // the same anchored offset and anchor-presence result. The function only
  // reads its inputs (fetched/prior rows are cloned), so the earlier call
  // changes no observable behavior; the merged result is written back to
  // lane.timeline at its original position below.
  const recoveryMerge = mergeRecoveryTimeline(fetchedTimeline, priorTimeline);
  // Live non-recovery state (streaming text, running tools, active question and
  // approval cards, optimistic user bubbles) must survive a hydration that
  // raced live events. Authoritative reloads (rewind/undo) intentionally drop
  // prior live state and timeline extras.
  const preserveLive = !authoritative;
  const liveBaseline = preserveLive && options && options.liveBaseline instanceof Map
    ? options.liveBaseline
    : null;
  const priorStreamId = lane.streamId || 0;
  const priorStreamText = String(lane.streamText || '');
  const priorStreamingItems = preserveLive
    ? priorItems.filter(item => item && (item.type === 'assistant' || item.type === 'reasoning') && item.streaming)
      .map(item => ({ ...item }))
    : [];
  const priorToolMeta = preserveLive ? { ...lane.toolMeta } : {};
  const resultById = {};
  for (const message of messages) {
    const blocks = Array.isArray(message && message.content) ? message.content : [];
    for (const block of blocks) {
      if (block && block.type === 'tool_result') {
        resultById[block.tool_use_id] = { content: block.content, is_error: Boolean(block.is_error) };
      }
    }
  }
  lane.items = [];
  lane.streamId = 0;
  lane.streamText = '';
  lane.toolMeta = {};
  // planSnapshot 是 live 进度（磁盘无对应物），随全量重载清空；历史方案由下方卡片还原。
  lane.planSnapshot = { plan: null, todos: null };
  for (const message of messages) {
    const role = message && message.role;
    const raw = message && message.content;
    const blocks = Array.isArray(raw)
      ? raw
      : (typeof raw === 'string' && raw ? [{ type: 'text', text: raw }] : []);
    if (role === 'user') {
      // 压缩检查点（带出处戳的摘要载体，见 internal-message.mjs）：还原为一条与
      // 实时 chat:compaction 同款的系统项（文案由渲染层按 compactPhase 取三语），
      // 绝不上屏为用户气泡。检查点只含文本块，没有 tool_result。
      if (isGeneratedCompactionCheckpointBlocks(blocks)) {
        lane.items.push({ id: nextId(lane), type: 'system', compactPhase: 'checkpoint', text: '' });
        continue;
      }
      if (isInternalUserMessage(blocks)) continue; // 内部运行时信封/交接：保留在模型上下文，不上屏
      const text = userMessageText(blocks);
      if (text) lane.items.push({ id: nextId(lane), type: 'user', text });
      for (const block of blocks) {
        if (!block || block.type !== 'tool_result') continue;
        const item = [...lane.items].reverse().find(candidate => (
          candidate && candidate.type === 'tool' && candidate.toolId === block.tool_use_id
        ));
        if (!item) {
          continue;
        }

        item.output = typeof block.content === 'string' ? block.content : JSON.stringify(block.content);
        item.success = !block.is_error;
        item.state = 'done';
      }
      continue;
    }
    if (role !== 'assistant') continue;
    let textBuf = '';
    let planSnap = null;
    let todosSnap = null;
    let sawPlanTool = false;
    const flushText = () => {
      if (!textBuf) return;
      lane.items.push({ id: nextId(lane), type: 'assistant', text: textBuf, streaming: false });
      textBuf = '';
    };
    for (const block of blocks) {
      if (!block) continue;
      if (block.type === 'text') {
        // Adjacent text blocks are separate markdown blocks: join with a blank
        // line (same as the shared rerenderFromMessagesCore hydration) so a
        // table that follows plain text still parses.
        const blockText = block.text || '';
        textBuf = textBuf ? `${textBuf}\n\n${blockText}` : blockText;
      } else if (block.type === 'thinking') {
        flushText();
        const reasoning = String(block.thinking || block.text || '');
        if (reasoning) {
          lane.items.push({ id: nextId(lane), type: 'reasoning', text: reasoning, streaming: false, startedAt: null, completedAt: null });
        }
      } else if (block.type === 'tool_use') {
        flushText();
        if (block.name === 'request_user_input') {
          const questions = (block.input && block.input.questions) || [];
          if (Array.isArray(questions) && questions.length) {
            const result = resultById[block.id];
            // 磁盘快照可能落在 turn 进行中（底座 add_session_message 每次落盘）：
            // 此时 tool_use 还没有对应 tool_result。若按历史恢复，result 缺失会
            // 落入 submitted 误标，且挡住 get_pending_user_inputs 恢复的 active 卡
            // （幂等去重按 toolCallId 命中）。此处跳过，交给 pending 恢复为可交互卡。
            if (!result) continue;
            lane.items.push({
              id: nextId(lane),
              type: 'user_input',
              toolCallId: block.id,
              questions,
              resolved: true,
              cardState: result.is_error ? 'cancelled' : 'submitted',
              // 还原用户曾提交的答案：历史卡切走再切回后仍能看到自己选了啥。
              // （#226 已保证走到这里 result 存在，无需 result && 守卫）
              restoredAnswers: result.is_error
                ? null
                : parseNativeUserAnswers(result.content, questions),
            });
          }
          continue;
        }
        // update_plan / checklist_write / todo_write → 收集快照，本条消息末尾还原
        // 只读方案卡（对齐 work hydration：plan 工具不还原工具卡）。
        if (PLAN_TOOLS.has(block.name)) {
          const snap = parseNativePlanSnapshot(resultById[block.id] && resultById[block.id].content);
          if (snap) {
            if (block.name === 'update_plan') planSnap = snap;
            else todosSnap = snap;
          }
          sawPlanTool = true;
          continue;
        }
        lane.items.push({
          id: nextId(lane),
          type: 'tool',
          toolId: block.id,
          name: block.name || '',
          args: block.input,
          output: null,
          success: null,
          state: 'pending',
        });
      }
    }
    flushText();
    // 本条 assistant 消息用过 plan 工具 → 还原一张只读历史方案卡。
    if (!sawPlanTool || (!planSnap && !todosSnap)) continue;
    const snaps = { plan: planSnap, todos: todosSnap };
    lane.items.push({
      id: nextId(lane),
      type: 'plan_card',
      plan: planSnap,
      todos: todosSnap,
      planMarkdown: composeNativePlanMarkdown(snaps),
      planId: null,
      cardState: 'frozen',
      resolved: true,
      statusKey: 'historical',
    });
  }
  // 未被 tool_result 回填的工具卡按失败收尾，避免历史里残留"执行中"。
  for (const item of lane.items) {
    if (!(item && item.type === 'tool' && item.state !== 'done')) {
      continue;
    }

    item.state = 'done';
    item.success = item.success === null ? false : item.success;
  }
  for (const notice of liveAuditNotices) {
    // Dedup only against same-kind markers (saved session messages never restore these
    // live-only system item kinds, so the comparison here is defensive): tool-gate by
    // toolId+decision, guardrail hard deny by toolName+reason, durability notice by text.
    const duplicate = lane.items.some(item => {
      if (!item || item.type !== 'system') return false;
      if (notice.toolGateDecision) {
        return item.toolGateDecision
          && item.toolId === notice.toolId && item.decision === notice.decision;
      }
      if (notice.durabilityNotice) {
        return item.durabilityNotice && item.text === notice.text;
      }
      return item.guardrailDenied
        && item.toolName === notice.toolName && item.reason === notice.reason;
    });
    if (!duplicate) lane.items.push({ ...notice, id: nextId(lane) });
  }
  const transientBatchStart = lane.items.length;
  for (const notice of priorTransientItems) {
    // Dedupe ONLY against rows hydration itself restored (it never restores
    // these live-only kinds, so the scan is purely defensive), never against
    // batch siblings: the creation-time dedup is turn-scoped
    // (currentTurnStart), so two byte-identical warnings from different turns
    // legitimately coexist, and the former global exact-text scan matched an
    // earlier sibling of the same batch and silently dropped the prior turn's
    // warning on every switch-back.
    const duplicate = lane.items.some((item, index) => {
      if (index >= transientBatchStart) return false;
      if (!item || item.type !== notice.type) return false;
      if (notice.type === 'careful_blocked') return item.metadata === notice.metadata;
      return item.type === 'system' && item.text === notice.text;
    });
    if (!duplicate) lane.items.push({ ...notice, id: nextId(lane) });
  }
  if (preserveLive) {
    const appendToolIndices = new Set();
    const appendInputIndices = new Set();
    const appendApprovalIndices = new Set();
    const appendPlanIndices = new Set();
    const preservedToolIds = new Set();
    // Running tool cards and active question/approval cards: replace matching
    // hydrated/placeholder rows in place, otherwise queue them in prior order.
    for (let priorIndex = 0; priorIndex < priorItems.length; priorIndex += 1) {
      const item = priorItems[priorIndex];
      if (!item) continue;
      if (item.type === 'tool' && (item.state === 'running' || item.state === 'pending')) {
        const existingIndex = lane.items.findIndex(candidate => candidate && candidate.type === 'tool' && candidate.toolId === item.toolId);
        if (existingIndex >= 0) lane.items[existingIndex] = { ...item };
        else appendToolIndices.add(priorIndex);
        preservedToolIds.add(item.toolId);
      } else if (item.type === 'user_input' && !item.resolved) {
        const existingIndex = lane.items.findIndex(candidate => candidate && candidate.type === 'user_input' && candidate.toolCallId === item.toolCallId);
        if (existingIndex < 0) appendInputIndices.add(priorIndex);
        else if (lane.items[existingIndex].resolved !== true) lane.items[existingIndex] = { ...item };
      } else if (item.type === 'approval' && !item.resolved) {
        if (lane.approvalTombstones && lane.approvalTombstones.has(item.approvalId)) continue;
        if (lane.items.every(candidate => !(candidate && candidate.type === 'approval' && candidate.approvalId === item.approvalId))) {
          appendApprovalIndices.add(priorIndex);
        }
      } else if (item.type === 'plan_card' && item.cardState === 'active' && !item.resolved) {
        // Pre-baseline active plan cards survive hydration like unresolved
        // approvals: the changed-since-baseline arm below only covers items
        // the live baseline captured, so a card created before the usual
        // switch-away-and-back used to be wiped with lane.items. Hydrated
        // historical cards always carry planId:null — match by planId when
        // truthy, otherwise queue for append.
        const existingIndex = item.planId
          ? lane.items.findIndex(candidate => candidate && candidate.type === 'plan_card' && candidate.planId === item.planId)
          : -1;
        if (existingIndex >= 0) lane.items[existingIndex] = { ...item };
        else appendPlanIndices.add(priorIndex);
      }
    }
    for (const toolId of preservedToolIds) {
      if (priorToolMeta[toolId]) lane.toolMeta[toolId] = priorToolMeta[toolId];
    }
    // Live/optimistic user bubbles that arrived while the snapshot was in
    // flight must survive. Match prior users in order against hydrated saved
    // users; only unmatched prior users after the last match are a live tail
    // (older unmatched rows belong to a partial saved transcript and are not
    // re-appended). Matched rows keep the local echo marker for echo dedup.
    const hydratedUserIndices = [];
    lane.items.forEach((item, index) => {
      if (item && item.type === 'user') hydratedUserIndices.push(index);
    });
    const matchedHydratedUsers = new Set();
    let hydratedCursor = 0;
    let lastMatchedPriorIndex = -1;
    const matchedPriorUser = Array.from({ length: priorItems.length }, () => false);
    // send_error ghost turns (a rejected send persists user_start) follow the
    // same dual-case selection as the placements channel above and the
    // ui_turn_index recompute below: when the saved messages still contain
    // the rejected user bubble, the hydrated bubbles align 1:1 with ALL
    // user_starts (ghost start included); otherwise they align with the
    // non-send_error starts. Hardcoding a single case yields an off-by-one
    // count that slams the whole alignment gate shut and folds repeated
    // prompts back into the old turn.
    const fetchedSendErrorTurnIds = sendErrorTurnIds(fetchedTimeline);
    const allFetchedUserStarts = fetchedTimeline.filter(event => event && event.event === 'user_start' && event.turn_id);
    const visibleFetchedUserStarts = allFetchedUserStarts
      .filter(event => !fetchedSendErrorTurnIds.has(String(event.turn_id)));
    const fetchedUserStarts = hydratedUserIndices.length === visibleFetchedUserStarts.length
      ? visibleFetchedUserStarts
      : allFetchedUserStarts;
    // Turn id → latest terminal timestamp, single pass like
    // earliestDoneTimestampsByTurn, built lazily on the first echo-bearing
    // comparison (its only consumer): a cold open with zero echoes used to
    // pay an eager O(starts × events) rescan of the whole fetched timeline.
    let fetchedTerminalTsByTurn = null;
    const fetchedUserTurnTerminalTs = cursor => {
      if (!fetchedTerminalTsByTurn) {
        fetchedTerminalTsByTurn = new Map();
        for (const event of fetchedTimeline) {
          if (!event || !event.turn_id) continue;
          const terminal = event.event === 'assistant_done'
            || event.event === 'model_recovery_terminal'
            || (event.event === 'model_recovery' && event.model_recovery
              && event.model_recovery.state && event.model_recovery.state !== 'waiting');
          if (!terminal) continue;
          const timestamp = Number(event.timestamp);
          if (!Number.isFinite(timestamp)) continue;
          const id = String(event.turn_id);
          const known = fetchedTerminalTsByTurn.get(id);
          if (known == null || timestamp > known) fetchedTerminalTsByTurn.set(id, timestamp);
        }
      }
      const start = fetchedUserStarts[cursor];
      return start ? (fetchedTerminalTsByTurn.get(String(start.turn_id)) ?? null) : null;
    };
    const fetchedUserStartsAligned = fetchedUserStarts.length === hydratedUserIndices.length;
    // Absorbing an old bubble that already carries a local terminal (the
    // prior timeline holds an assistant_done whose timestamp is later than
    // the echo, comparable within the client clock domain) into a same-text
    // hydrated row is pure dedupe; only an in-flight echo still running (no
    // later local terminal) needs the anchorless conservative rejection —
    // otherwise a server-ahead offset would duplicate the already-closed old
    // turn as a second row.
    // A prior assistant_done that byte-matches a fetched row (same event,
    // turn id and timestamp) is itself a verbatim hydration clone, not local
    // termination evidence: its server-stamped timestamp would falsely mark
    // an in-flight echo as locally terminated under a server-ahead clock.
    // Re-keyed genuine local terminals (mapped onto a fetched turn id but
    // carrying their own client timestamp) never byte-match and stay.
    const fetchedCloneEventKeys = fetchedCloneEventKeySet(fetchedTimeline);
    // Local terminal evidence mirrors the fetchedUserTurnTerminalTs predicate
    // above: a non-waiting model_recovery row is a terminal too (a
    // recovery-failed turn never writes an assistant_done), so its timestamp
    // counts as local termination evidence. Without the mirror a
    // recovery-failed echo looked in-flight forever and the misaligned /
    // unanchored absorb arms refused the pure-dedupe fold, trailing the
    // already-closed turn as a transient duplicate. Server-stamped hydration
    // clones stay excluded — rows the CURRENT fetch byte-matches AND rows a
    // PRIOR hydration wrote back (tagged at merge time): their server stamps
    // say nothing about the local lane, and when a later refetch fails or
    // omits the row the untagged byte-match check alone used to let a stale
    // clone falsely terminate an in-flight echo under server-ahead skew.
    // Genuinely local rows (live recorder client stamps, or re-keyed
    // terminals that carry their own client timestamp) are never tagged.
    const priorDoneTsList = priorTimeline
      .filter(event => event && !event.hydrationClone
        && (event.event === 'assistant_done'
          || event.event === 'model_recovery_terminal'
          || (event.event === 'model_recovery' && event.model_recovery
            && event.model_recovery.state && event.model_recovery.state !== 'waiting'))
        && !fetchedCloneEventKeys.has(`${event.event}:${String(event.turn_id)}:${Number(event.timestamp) || 0}`))
      .map(event => Number(event.timestamp) || 0);
    // The absorb gate used to rescan this whole list per candidate
    // (some(doneTs >= echoTs)), an O(candidates x dones) nested walk on
    // echo-marked re-hydrates. The predicate is order-independent, so one
    // precomputed ceiling gives the identical verdict per echo. Built with a
    // loop, not Math.max(...priorDoneTsList): the spread would risk the call
    // stack on long timelines. The empty list keeps -Infinity, so the ceiling
    // stays closed exactly like some() over an empty list.
    let maxPriorDoneTs = -Infinity;
    for (const doneTs of priorDoneTsList) {
      if (doneTs > maxPriorDoneTs) maxPriorDoneTs = doneTs;
    }
    const locallyTerminatedEcho = echoTs => echoTs <= maxPriorDoneTs;
    // Hydrated-user candidates indexed by normalized bubble text (indices in
    // ascending cursor order, built once per hydrate). The absorb gate's
    // per-candidate refusals never advance hydratedCursor, so the former
    // cursor rescan compared every prior user against every remaining
    // hydrated user — O(priorUsers × hydratedUsers) sameUserBubbleText calls
    // on echo-marked re-hydrates (a ~230ms main-thread stall @2000 turns).
    // Walking only the same-text candidate list keeps the scan order and the
    // gate evaluation sequence byte-identical (sameUserBubbleText(left, right)
    // ⇔ normalized equality; raw-equal strings normalize equal too).
    const hydratedUserTextIndex = new Map();
    hydratedUserIndices.forEach((itemIndex, cursor) => {
      const key = normalizeUserBubbleText(lane.items[itemIndex].text);
      if (!hydratedUserTextIndex.has(key)) hydratedUserTextIndex.set(key, []);
      hydratedUserTextIndex.get(key).push(cursor);
    });
    for (let priorIndex = 0; priorIndex < priorItems.length; priorIndex += 1) {
      const priorUser = priorItems[priorIndex];
      if (!priorUser || priorUser.type !== 'user') continue;
      const textCandidates = hydratedUserTextIndex.get(normalizeUserBubbleText(priorUser.text));
      if (!textCandidates) continue;
      for (const cursor of textCandidates) {
        if (cursor < hydratedCursor || matchedHydratedUsers.has(cursor)) continue;
        const hydratedItem = lane.items[hydratedUserIndices[cursor]];
        if (!sameUserBubbleText(hydratedItem.text, priorUser.text)) continue;
        // A repeated prompt (e.g. "continue") sent after an older turn that
        // already terminated before this optimistic send is a new turn, not
        // the same bubble: keep it as a trailing live user instead of merging
        // it into the closed saved turn (which would lose the old turn's error).
        if (priorUser.localEchoTs != null) {
          if (fetchedUserStartsAligned) {
            const terminalTs = fetchedUserTurnTerminalTs(cursor);
            if (terminalTs == null) {
              // Done-less fetched candidate (turn still in flight): folding
              // the echo in unconditionally let an in-flight older turn
              // swallow a repeated prompt, whose real terminal record was
              // then silently lost. Require conservative evidence — anchors
              // plus an offset-adjusted comparison against the echo time, or
              // the candidate being the newest start in the snapshot (the
              // echo's own turn caught mid-flight); otherwise keep the
              // repeat trailing.
              const candidateStartTs = Number((fetchedUserStarts[cursor] || {}).timestamp) || 0;
              const anchorFresh = recoveryMerge.hasClockAnchors
                && candidateStartTs - recoveryMerge.clockOffsetMs >= priorUser.localEchoTs - 1000;
              if (!anchorFresh && cursor !== fetchedUserStarts.length - 1) continue;
            } else {
              // offset = server − client: the terminal comparison is uniformly
              // converted into the client clock domain. Anchored: a calibrated
              // comparison, behavior unchanged. Unanchored + in-flight echo (no
              // local terminal): the server terminal and the client echo are in
              // incomparable clock domains, so the absorb is conservatively
              // refused — the repeated prompt stays an independent trailing
              // turn. Unanchored but locally terminated: the original age
              // comparison (offset is 0, same as before the fix); the
              // pure-dedupe absorb is unaffected.
              if (!recoveryMerge.hasClockAnchors && !locallyTerminatedEcho(priorUser.localEchoTs)) continue;
              if (terminalTs - recoveryMerge.clockOffsetMs < priorUser.localEchoTs - 1000) continue;
            }
          } else if (!locallyTerminatedEcho(priorUser.localEchoTs)) {
            // Misaligned fetched side (hydration/transcript count skew, or a
            // failed get_session_timeline hydrating an empty timeline): the
            // per-row calibrated terminal comparison is unavailable, and a
            // misaligned lane has no per-row mapping, so terminal evidence is
            // the only sound absorb rule. Refuse whenever the echo is not
            // LOCALLY terminated (no local assistant_done at or after its
            // time): an in-flight repeat must keep trailing instead of
            // folding into a same-text row — including rows that are
            // provably completed on the server (a zero-evidence lane used to
            // fail open here: canonical remounts hold no local terminals at
            // all because every prior done is a hydration clone, and the
            // anchor conjunct used to short-circuit the whole refusal on
            // anchored+misaligned lanes). A locally terminated echo keeps
            // the pure-dedupe absorb.
            continue;
          }
        }
        matchedHydratedUsers.add(cursor);
        hydratedCursor = cursor + 1;
        lastMatchedPriorIndex = priorIndex;
        matchedPriorUser[priorIndex] = true;
        if (priorUser.localEchoTs != null && hydratedItem.localEchoTs == null) {
          hydratedItem.localEchoTs = priorUser.localEchoTs;
        }
        break;
      }
    }
    const appendUserIndices = new Set();
    for (let priorIndex = lastMatchedPriorIndex + 1; priorIndex < priorItems.length; priorIndex += 1) {
      const item = priorItems[priorIndex];
      if (item && item.type === 'user' && !matchedPriorUser[priorIndex]) appendUserIndices.add(priorIndex);
    }
    // Streaming assistant/reasoning: preserve accumulated stream state unless
    // the saved transcript already carries the final matching assistant text
    // for the SAME (last hydrated) user turn. Older turns' assistant text must
    // not suppress a new turn's stream that happens to share a prefix.
    const lastHydratedUserIndex = (() => {
      // A trailing live/optimistic user bubble is appended after this block;
      // treat it as the new last user so older turns' assistant text cannot
      // supersede the new turn's stream or absorb its completed assistant.
      if (appendUserIndices.size > 0) return lane.items.length;
      for (let index = lane.items.length - 1; index >= 0; index -= 1) {
        if (lane.items[index] && lane.items[index].type === 'user') return index;
      }
      return -1;
    })();
    const lastHydratedAssistant = (() => {
      for (let index = lane.items.length - 1; index > lastHydratedUserIndex; index -= 1) {
        if (lane.items[index] && lane.items[index].type === 'assistant') return lane.items[index];
      }
      return null;
    })();
    const streamSuperseded = Boolean(priorStreamText && lastHydratedAssistant
      && (lastHydratedAssistant.text === priorStreamText || lastHydratedAssistant.text.startsWith(priorStreamText)));
    const streamingAssistantIds = new Set(priorStreamingItems
      .filter(item => item.type === 'assistant')
      .map(item => item.id));
    if (priorStreamId) streamingAssistantIds.add(priorStreamId);
    const appendReasoningIndices = new Set();
    for (let priorIndex = 0; priorIndex < priorItems.length; priorIndex += 1) {
      const item = priorItems[priorIndex];
      if (!item || item.type !== 'reasoning' || !item.streaming) continue;
      if (lane.items.some(candidate => candidate && candidate.type === 'reasoning' && candidate.text === item.text)) continue;
      appendReasoningIndices.add(priorIndex);
    }
    // Live items created or updated after the snapshot baseline (completed
    // assistant/tool, resolved question card, plan card, error/system items,
    // etc.) must also survive: merge updates into matching hydrated rows or
    // append in prior order. Recovery items are owned by placement/closure;
    // transient ⚠️/careful_blocked rows are owned by the re-append channel
    // above (the ownership split keeps a during-await item single-copy).
    const appendChangedIndices = new Set();
    if (liveBaseline) {
      const hydratedAssistantsAfterLastUser = [];
      for (let index = lastHydratedUserIndex + 1; index < lane.items.length; index += 1) {
        if (lane.items[index] && lane.items[index].type === 'assistant') hydratedAssistantsAfterLastUser.push(lane.items[index]);
      }
      const usedAssistantMatches = new Set();
      for (let priorIndex = 0; priorIndex < priorItems.length; priorIndex += 1) {
        const item = priorItems[priorIndex];
        if (!item || item.id == null || item.modelRecovery) continue;
        if (item.type === 'user') continue;
        if (transientOwnedIds.has(item.id)) continue;
        if (!liveItemChangedSinceBaseline(item, liveBaseline)) continue;
        const alreadyAppend = appendToolIndices.has(priorIndex) || appendInputIndices.has(priorIndex)
          || appendApprovalIndices.has(priorIndex) || appendPlanIndices.has(priorIndex)
          || appendUserIndices.has(priorIndex)
          || appendReasoningIndices.has(priorIndex);
        if (item.type === 'tool') {
          if (alreadyAppend) continue;
          if (item.state === 'running' || item.state === 'pending') continue;
          const existing = lane.items.find(candidate => candidate && candidate.type === 'tool' && candidate.toolId === item.toolId);
          if (existing) Object.assign(existing, { ...item, id: existing.id });
          else appendChangedIndices.add(priorIndex);
          continue;
        }
        if (item.type === 'user_input') {
          if (alreadyAppend) continue;
          if (!item.resolved) continue;
          const existing = lane.items.find(candidate => candidate && candidate.type === 'user_input' && candidate.toolCallId === item.toolCallId);
          if (existing) Object.assign(existing, { ...item, id: existing.id });
          else appendChangedIndices.add(priorIndex);
          continue;
        }
        if (item.type === 'approval') {
          if (alreadyAppend) continue;
          if (!item.resolved) continue;
          const existing = lane.items.find(candidate => candidate && candidate.type === 'approval' && candidate.approvalId === item.approvalId);
          if (existing) Object.assign(existing, { ...item, id: existing.id });
          else appendChangedIndices.add(priorIndex);
          continue;
        }
        if (item.type === 'plan_card') {
          if (alreadyAppend) continue; // active card already preserved unconditionally above
          const existing = item.planId
            ? lane.items.find(candidate => candidate && candidate.type === 'plan_card' && candidate.planId === item.planId)
            : null;
          if (existing) Object.assign(existing, { ...item, id: existing.id });
          else appendChangedIndices.add(priorIndex);
          continue;
        }
        if (item.type === 'assistant') {
          if (item.streaming) continue; // handled by streaming arm below
          const existing = lane.items.find(candidate => candidate && candidate.id === item.id)
            || hydratedAssistantsAfterLastUser.find(candidate => !usedAssistantMatches.has(candidate) && candidate.text === item.text);
          if (existing) {
            usedAssistantMatches.add(existing);
            Object.assign(existing, { ...item, id: existing.id });
          } else {
            appendChangedIndices.add(priorIndex);
          }
          continue;
        }
        if (item.type === 'reasoning') {
          if (item.streaming) continue;
          const existing = lane.items.find(candidate => candidate && candidate.type === 'reasoning' && candidate.text === item.text);
          if (existing) Object.assign(existing, { ...item, id: existing.id });
          else appendChangedIndices.add(priorIndex);
          continue;
        }
        if (item.type === 'system') {
          if (item.toolGateDecision || item.guardrailDenied || item.durabilityNotice) continue;
          const existing = lane.items.find(candidate => candidate && candidate.id === item.id)
            || (item.compactPhase ? lane.items.find(candidate => candidate && candidate.type === 'system'
              && candidate.compactPhase === item.compactPhase && candidate.text === item.text) : null);
          if (existing) continue;
          appendChangedIndices.add(priorIndex);
          continue;
        }
        if (alreadyAppend) continue;
        appendChangedIndices.add(priorIndex);
      }
    }
    let restoredStreaming = false;
    for (let priorIndex = 0; priorIndex < priorItems.length; priorIndex += 1) {
      const item = priorItems[priorIndex];
      if (!item) continue;
      if (appendToolIndices.has(priorIndex) || appendInputIndices.has(priorIndex)
          || appendApprovalIndices.has(priorIndex) || appendPlanIndices.has(priorIndex)
          || appendUserIndices.has(priorIndex)
          || appendReasoningIndices.has(priorIndex) || appendChangedIndices.has(priorIndex)) {
        lane.items.push({ ...item });
        continue;
      }
      if (!(item.type === 'assistant' && item.streaming && !streamSuperseded
          && streamingAssistantIds.has(item.id) && !restoredStreaming)) continue;
      const preserved = { ...item, text: priorStreamText || item.text || '' };
      lane.items.push(preserved);
      lane.streamId = preserved.id;
      lane.streamText = preserved.text;
      restoredStreaming = true;
    }
    if (!streamSuperseded && !restoredStreaming && priorStreamId && priorStreamText) {
      const preserved = { id: priorStreamId, type: 'assistant', text: priorStreamText, streaming: true };
      lane.items.push(preserved);
      lane.streamId = preserved.id;
      lane.streamText = priorStreamText;
    }
    // A live active plan card that survived hydration supersedes the same
    // plan's disk-restored frozen historical card. Hydrated historical cards
    // always carry planId:null, so match by composed plan content (the same
    // composeNativePlanMarkdown over the same snapshots on both sides); this
    // also collapses the await-race window where the snapshot landed between
    // the live card and the persisted tool_result.
    const preservedActivePlanMarkdowns = new Set(lane.items
      .filter(item => item && item.type === 'plan_card' && item.cardState === 'active' && !item.resolved)
      .map(item => String(item.planMarkdown || '')));
    if (preservedActivePlanMarkdowns.size > 0) {
      lane.items = lane.items.filter(item => !(item && item.type === 'plan_card'
        && item.cardState === 'frozen' && item.resolved
        && preservedActivePlanMarkdowns.has(String(item.planMarkdown || ''))));
    }
  }
  // Merged events (the recoveryMerge above, including local model_recovery
  // rows appended during the loadSession await) still let later terminals
  // adopt recoveryOperationId. Closure and the persisted open foreground
  // waiting rows are computed in one pass over the merged timeline.
  // Persisted child rows stay off foreground items; live child waits follow
  // their own closure.
  lane.timeline = recoveryMerge.timeline;
  const { localToFetchedTurnId } = recoveryMerge;
  const recoveryTimeline = analyzeRecoveryTimeline(lane.timeline);
  const pendingUnavailable = Boolean(options && options.pendingUnavailable);
  const persistedOpenWait = recoveryTimeline.waitingForegroundEntries().length > 0;
  const isTurnLive = options && options.busy != null
    ? options.busy === true
    : (pendingUnavailable ? (hadLiveTurn || persistedOpenWait) : hadLiveTurn);
  const placements = deriveHydrationRecoveryPlacements(
    placementsPriorItems,
    lane.items,
    priorTimeline,
    lane.timeline,
    recoveryTimeline,
    options && options.language,
    isTurnLive,
    () => nextId(lane),
    localToFetchedTurnId,
  );
  lane.items = insertRecoveryNoticesIntoTurns(lane.items, placements);
  // Recompute the turn index of surviving local-only user_start rows against the
  // hydrated user bubbles; stale local indices used to overwrite an unrelated
  // hydrated turn's status/error in projection. Unalignable local rows lose the
  // index entirely (trailing fallback still handles genuinely unpaired turns).
  const fetchedStartIds = new Set(fetchedTimeline
    .filter(event => event && event.event === 'user_start' && event.turn_id)
    .map(event => String(event.turn_id)));
  const mergedUserStarts = lane.timeline.filter(event => event && event.event === 'user_start' && event.turn_id);
  // sendErrorTurnIds already returns a Set (an empty set is just as safe as a
  // falsy value here), so a single scan suffices.
  const sendErrorIds = sendErrorTurnIds(lane.timeline);
  const visibleMergedStarts = mergedUserStarts.filter(event => !sendErrorIds.has(String(event.turn_id)));
  const hydratedUserTexts = lane.items.filter(item => item && item.type === 'user').map(item => item.text);
  const hydratedUserCount = hydratedUserTexts.length;
  const orderedStarts = hydratedUserCount === mergedUserStarts.length ? mergedUserStarts : visibleMergedStarts;
  const fetchedStartsInOrder = orderedStarts.filter(event => fetchedStartIds.has(String(event.turn_id)));
  const localStartsInOrder = orderedStarts.filter(event => !fetchedStartIds.has(String(event.turn_id)));
  // Map prior local starts to the local user bubble text so partial saved
  // transcripts (latest turn only) still align; local indices may only use
  // hydrated slots not claimed by fetched starts.
  const priorUserTexts = priorItems.filter(item => item && item.type === 'user').map(item => item.text);
  const priorSendErrorIds = sendErrorTurnIds(priorTimeline);
  const priorVisibleStarts = priorTimeline
    .filter(event => event && event.event === 'user_start' && event.turn_id
      && !priorSendErrorIds.has(String(event.turn_id)));
  const priorStartTextByTurnId = new Map();
  if (priorVisibleStarts.length === priorUserTexts.length) {
    priorVisibleStarts.forEach((event, index) => {
      priorStartTextByTurnId.set(String(event.turn_id), priorUserTexts[index]);
    });
  }
  const fetchedClaimedIndices = new Set();
  const fetchedIndexByTurnId = new Map();
  const localIndexByTurnId = new Map();
  if (hydratedUserCount === orderedStarts.length) {
    // Record each start's ordered position during the classification pass so
    // the local branch below reads it keyed instead of rescanning the whole
    // orderedStarts array per local start (O(locals×starts) identity scans
    // measured 4x-per-doubling on switch-back lanes).
    const orderedStartsIndexByEvent = new Map();
    orderedStarts.forEach((event, index) => {
      orderedStartsIndexByEvent.set(event, index);
      if (fetchedStartIds.has(String(event.turn_id))) {
        fetchedClaimedIndices.add(index);
        fetchedIndexByTurnId.set(String(event.turn_id), index);
      }
    });
    localStartsInOrder.forEach(event => {
      const position = orderedStartsIndexByEvent.get(event);
      if (position != null && position < hydratedUserCount && !fetchedClaimedIndices.has(position)) {
        localIndexByTurnId.set(String(event.turn_id), position);
      }
    });
  } else {
    // Consume fetched-start positions first (prefix of hydrated users); only
    // unmatched trailing local starts may map to remaining trailing slots.
    const fetchedCount = Math.min(fetchedStartsInOrder.length, hydratedUserCount);
    for (let index = 0; index < fetchedCount; index += 1) fetchedClaimedIndices.add(index);
    const trailingSlots = [];
    // Keyed slot lookup: sameUserBubbleText(l, r) holds exactly when both
    // sides strip to the same normalized text, so bucketing each trailing
    // slot under its normalized text gives the same first-unused ascending
    // slot the previous linear trailingSlots.find scan chose, without
    // re-stripping every slot for every local start.
    const trailingSlotByText = new Map();
    for (let index = fetchedCount; index < hydratedUserCount; index += 1) {
      trailingSlots.push(index);
      const slotKey = normalizeUserBubbleText(hydratedUserTexts[index]);
      const slots = trailingSlotByText.get(slotKey);
      if (slots) slots.push(index);
      else trailingSlotByText.set(slotKey, [index]);
    }
    const usedSlots = new Set();
    const unresolvedLocals = [];
    for (const event of localStartsInOrder) {
      const turnKey = String(event.turn_id);
      const priorText = priorStartTextByTurnId.get(turnKey);
      let chosen = -1;
      if (priorText != null) {
        const candidateSlots = trailingSlotByText.get(normalizeUserBubbleText(priorText));
        chosen = (candidateSlots && candidateSlots.find(slot => !usedSlots.has(slot))) ?? -1;
      }
      if (chosen >= 0) {
        usedSlots.add(chosen);
        localIndexByTurnId.set(turnKey, chosen);
      } else {
        unresolvedLocals.push(event);
      }
    }
    if (unresolvedLocals.length > 0) {
      const available = trailingSlots.filter(slot => !usedSlots.has(slot));
      const pairCount = Math.min(unresolvedLocals.length, available.length);
      for (let offset = 0; offset < pairCount; offset += 1) {
        const event = unresolvedLocals[unresolvedLocals.length - pairCount + offset];
        const slot = available[available.length - pairCount + offset];
        localIndexByTurnId.set(String(event.turn_id), slot);
      }
    }
  }
  for (const event of mergedUserStarts) {
    const turnKey = String(event.turn_id);
    if (fetchedStartIds.has(turnKey)) {
      // When the alignment branch holds, a fetched start owns its ordered
      // hydrated slot: stamping the index lets projection primary pairing
      // attach the fetched turn's own record. Skipping fetched starts
      // unconditionally sent every fetched record to the tail-biased
      // trailing fallback, where a send_error ghost (an admitted turn with
      // no record of its own) shifted each record one row forward and
      // misattributed the older turn's terminal onto the ghost bubble. The
      // unaligned/deficit case keeps the existing trailing-slot fallback
      // (fetched starts claim a consumed prefix there and stay index-less).
      if (fetchedIndexByTurnId.has(turnKey)) event.ui_turn_index = fetchedIndexByTurnId.get(turnKey);
      else delete event.ui_turn_index;
      continue;
    }
    if (localIndexByTurnId.has(turnKey)) event.ui_turn_index = localIndexByTurnId.get(turnKey);
    else delete event.ui_turn_index;
  }
  // Re-key an in-flight optimistic send across hydration: notice snapshots get
  // the surviving/hydrated item ids and the optimistic start id is kept only
  // if the local start survived as an extra (never a fetched start). The
  // busy/thinking baseline stays the PRE-SEND snapshot (round-35 P2-2): when
  // hydration concludes busy only because of the optimistic send's own live
  // state and the send then rejects, the rollback must restore the pre-send
  // idle state — overwriting the baseline with the hydrated optimistic busy
  // restored busy with no accepted turn to ever clear it.
  if (priorUndo) {
    // Notice snapshots survive only non-authoritative hydrations, mirroring the
    // transientSourceItems/placementsPriorItems/priorTimeline gating: a
    // rewind/undo authoritative reload intentionally drops prior live state,
    // so carrying the pre-send snapshots would let removeLocalUserMessage
    // resurrect cards the reload already dropped.
    const rekeyedNotices = authoritative ? [] : priorUndo.notices.map(snap => {
      const matched = lane.items.find(item => item && item.id === snap.id)
        || (snap.modelRecovery && lane.items.find(item => item?.modelRecovery
          && sameRecoveryReceiptIdentity(item.modelRecovery, snap.modelRecovery)));
      return matched && matched.id !== snap.id ? { ...snap, id: matched.id } : snap;
    });
    const startStillLocal = priorUndo.startTurnId
      && !fetchedStartIds.has(String(priorUndo.startTurnId))
      && lane.timeline.some(event => event && event.event === 'user_start' && event.turn_id === priorUndo.startTurnId);
    lane.optimisticRecoveryUndo = {
      ...priorUndo,
      notices: rekeyedNotices,
      startTurnId: startStillLocal ? priorUndo.startTurnId : null,
    };
  }
  // Restore the newest usage-bearing turn or compaction snapshot after the mutable lane is
  // recreated. Without this, remounting hides the chip or restores pre-compaction usage.
  const lastUsage = [...lane.timeline].reverse().find(event => (
    event && (event.event === 'assistant_done' || event.event === 'context_snapshot')
      && Number(event.usage && event.usage.input_tokens) > 0
  ));
  // A live chat:usage event can land while loadSession is still awaiting the timeline;
  // it is newer than the on-disk snapshot, so hydration must not roll the chip back.
  const hasLiveUsage = Number(lane.tokens && lane.tokens.input) > 0;
  if (lastUsage && !hasLiveUsage) {
    // Legacy events omit context_window, leaving the percentage unavailable.
    const max = Number(lastUsage.usage.context_window || 0);
    lane.tokens = { input: Number(lastUsage.usage.input_tokens), max: max > 0 ? max : lane.tokens.max };
  }
  lane.busy = isTurnLive;
  if (lane.busy) {
    // Cold busy restore (or a live turn hydrated without a thinking event) must
    // still carry an active thinking state so the live timer is stable.
    if (!lane.thinking || !lane.thinking.active) {
      lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
    }
  } else {
    lane.thinking = null;
  }
  lane.hydrated = true;
  return lane;
}

/// lane → ConversationTimeline 使用的 turn 投影。
export function projectNativeLane(lane, sessionId, options = {}) {
  // legacyConversationOnly items (terminal error bubbles) are filtered
  // by conversationItemsForMode, so the native lane never shows both
  // the bubble and the timeline error card.
  // Spawn annotation runs on the projection input, mirroring ChatView:
  // without it the timeline's ToolCard would render one degenerate
  // "spawned 1 agent" count row per spawn call.
  return projectDeepSeekConversation({
    chatItems: conversationItemsForMode(annotateAgentSpawnGroups(lane ? lane.items : [])),
    busy: Boolean(lane && lane.busy),
    thinking: lane ? lane.thinking : null,
    tokens: lane ? lane.tokens : null,
    sessionId,
    timelineEvents: lane ? lane.timeline : [],
    language: options.language,
    modelServiceState: options.modelServiceState || null,
  });
}

/// get_pending_approvals 快照重放（评审 item 4）：loadSession 的挂起审批还原
/// 块与 decide 失败路径的对账共用同一 helper——两处消费同一后端语义（登记表
/// → 合成事件），实现漂移成两份会让对账与还原各自演化。同一终态代栅栏纪律：
/// 围栏值在 fetch 前捕获、返回后比对，快照在途期间发生 turn 终态（chat:done
/// 已清空后端登记表并在席落卡 cancelled）整批作废——迟到快照不得把已消亡的
/// 审批当活卡插回。幂等：applyNativeChatEvent 按 approvalId 去重 + 已决
/// tombstone 拦截，卡在场的重放是无副作用 no-op（decide 失败对账在无重载
/// 场景正是这条臂）。`isStale` 供调用方注自己的作废检查（loadSession 的
/// 请求序号守卫）；decide 失败对账不传。返回是否有插卡（可视变化）。
export async function replayNativePendingApprovals({ lane, sessionId, fetchPendingApprovals, isStale }) {
  if (!lane || !sessionId || typeof fetchPendingApprovals !== 'function') return false;
  const terminalFence = lane.approvalReplayTerminalSeq || 0;
  // No initializer: the try always assigns and the catch pins the null
  // fallback — an initializer here is a dead store (no-useless-assignment).
  let pendingApprovals;
  try {
    pendingApprovals = await fetchPendingApprovals(sessionId);
  } catch {
    pendingApprovals = null; // best-effort recovery: a read failure must not block the caller
  }
  if (typeof isStale === 'function' && isStale()) return false;
  if ((lane.approvalReplayTerminalSeq || 0) !== terminalFence) return false;
  let changed = false;
  ((pendingApprovals) || []).forEach(entry => {
    if (!entry) return;
    changed = applyNativeChatEvent(lane, 'chat:approval_required', {
      session_id: sessionId,
      approval_id: entry.approvalId,
      tool_name: entry.toolName,
      description: entry.description,
      input: entry.input,
      intent_summary: entry.intentSummary,
      approval_key: entry.approvalKey,
      approval_grouping_key: entry.approvalGroupingKey,
      force_prompt: entry.forcePrompt,
    }) || changed;
  });
  return changed;
}

/// Native session open hydration: fetch the SavedSession and timing timeline in
/// parallel, then read a fresh get_pending_user_inputs snapshot (with one retry
/// on failure). Live events arriving during either await are preserved via the
/// snapshot baseline; when a terminal fence fires before a live new turn the
/// pending registry is re-read so stale pre-fence questions are not replayed.
async function readPendingUserInputs(invoke, sessionId) {
  try {
    return await invoke('get_pending_user_inputs', { sessionId });
  } catch {
    try {
      return await invoke('get_pending_user_inputs', { sessionId });
    } catch {
      return null;
    }
  }
}

function reconcileNativeSnapshotBusy({
  pendingState, liveChanged, liveTerminalObserved, liveAfterTerminal, liveStateActive, liveBusyNow,
}) {
  if (pendingState == null) {
    // Keep hydrate's hadLiveTurn fallback, plus materialize persisted open waits
    // conservatively when the pending registry could not be read.
    return liveChanged
      ? (liveTerminalObserved && !liveAfterTerminal ? false : (liveStateActive || liveBusyNow))
      : null;
  }
  if (!liveChanged) {
    return typeof pendingState.busy === 'boolean' ? pendingState.busy : null;
  }
  // Any live event during the load (start, delta, tool, optimistic append,
  // terminal) is newer than the pending snapshot. Only an observed terminal
  // with no later live activity may force idle; otherwise trust a live lane.
  if (liveTerminalObserved && !liveAfterTerminal) return false;
  if (liveStateActive || liveBusyNow) return true;
  if (!liveTerminalObserved && typeof pendingState.busy === 'boolean') return pendingState.busy;
  return false;
}

function replayPendingNativeQuestions(lane, pendingState, sessionId) {
  if (!pendingState) return;
  (pendingState.pending || []).forEach(request => {
    if (!request || !request.id) return;
    const existing = lane.items.find(item => (
      item && item.type === 'user_input' && item.toolCallId === request.id
    ));
    if (existing && (existing.resolved === true || existing.cardState === 'cancelled')) return;
    applyNativeChatEvent(lane, 'chat:user_input_required', {
      session_id: sessionId,
      id: request.id,
      questions: request.questions,
    });
  });
  if (pendingState.busy && !lane.busy) {
    lane.busy = true;
    if (!lane.thinking || !lane.thinking.active) {
      lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
    }
  }
}

// get_session_timeline failure sentinel: an empty array is a VALID timeline
// (a session may genuinely have no rows), so a failed fetch must stay
// distinguishable — an authoritative reload that swallowed the failure as []
// wiped lane.timeline on no evidence.
const TIMELINE_FETCH_FAILED = Symbol('timeline-fetch-failed');

export async function loadNativeSessionLaneSnapshot({ lane, sessionId, language, invoke, isStale, authoritative = false }) {
  if (authoritative === true) markNativeLaneAuthoritativeReload(lane);
  const effectiveAuthoritative = lane.needsAuthoritativeReload === true;
  const startTurnSeq = lane.turnSeq || 0;
  const startTerminalSeq = lane.approvalReplayTerminalSeq || 0;
  const startEventEpoch = lane.eventEpoch || 0;
  const liveBaseline = captureNativeLaneLiveBaseline(lane);
  const [saved, sessionTimeline] = await Promise.all([
    invoke('load_session', { id: sessionId, setActive: false }),
    invoke('get_session_timeline', { sessionId }).catch(() => TIMELINE_FETCH_FAILED),
  ]);
  const timelineFetchFailed = sessionTimeline === TIMELINE_FETCH_FAILED;
  if (typeof isStale === 'function' && isStale()) return { stale: true };
  const terminalFence = lane.approvalReplayTerminalSeq || 0;
  let effectivePendingState = await readPendingUserInputs(invoke, sessionId);
  if (typeof isStale === 'function' && isStale()) return { stale: true };
  const sampleLiveState = () => ({
    fenceChanged: (lane.approvalReplayTerminalSeq || 0) !== terminalFence,
    liveTerminalObserved: (lane.approvalReplayTerminalSeq || 0) !== startTerminalSeq,
    // liveChanged reads the POST-await optimistic-undo state, not a pre-await
    // capture: a send armed before the load that rejects mid-load clears the
    // undo and restores its pre-append counters (removeLocalUserMessage).
    // A restore can only LOWER a counter below the pre-await capture, so a
    // counter counts as activity only when it ADVANCED past the capture —
    // the stale capture used to report the undone send as lane activity and
    // drop the persisted foreground wait. approvalReplayTerminalSeq is never
    // rollback-restored, so its strict compare stays exact.
    liveChanged: Boolean(lane.optimisticRecoveryUndo)
      || (lane.turnSeq || 0) > startTurnSeq
      || (lane.approvalReplayTerminalSeq || 0) !== startTerminalSeq
      || (lane.eventEpoch || 0) > startEventEpoch,
    liveAfterTerminal: (lane.eventEpoch || 0) > (lane.lastTerminalEpoch || 0),
    liveStateActive: nativeLaneLiveStateActive(lane),
    liveBusyNow: Boolean(lane.busy || lane.streamId),
  });
  // First sample: drives the fence re-read decision. After the LAST await
  // (the re-read itself) the state is RESAMPLED (round-35 P2-3): a terminal
  // that fires inside the re-read window must not be reconciled with the
  // pre-await activity sample — the stale sample restored busy on a lane
  // whose turn had already finished, with no accepted turn left to clear it.
  let liveState = sampleLiveState();
  const liveOpenBeforeHydrate = liveState.liveTerminalObserved
    ? (liveState.liveAfterTerminal || liveState.liveStateActive)
    : (liveState.liveChanged ? (liveState.liveStateActive || liveState.liveBusyNow || Boolean(lane.busy)) : Boolean(lane.busy));
  // A terminal fence followed by a live new turn must not replay a stale
  // pre-fence pending request; re-read the fresh registry after the fence.
  if (effectivePendingState && liveState.fenceChanged && liveOpenBeforeHydrate) {
    effectivePendingState = await readPendingUserInputs(invoke, sessionId);
    if (typeof isStale === 'function' && isStale()) return { stale: true };
    liveState = sampleLiveState();
  }
  const { fenceChanged, liveChanged, liveTerminalObserved, liveAfterTerminal, liveStateActive, liveBusyNow } = liveState;
  const pendingUnavailable = effectivePendingState == null;
  const busyOption = reconcileNativeSnapshotBusy({
    pendingState: effectivePendingState, liveChanged, liveTerminalObserved, liveAfterTerminal, liveStateActive, liveBusyNow,
  });
  hydrateNativeLane(lane, saved, timelineFetchFailed ? [] : (sessionTimeline || []), {
    language,
    busy: busyOption,
    authoritative: effectiveAuthoritative,
    pendingUnavailable,
    liveBaseline,
    timelineFetchFailed,
  });
  // A failed-fetch authoritative reload skipped the reconstruction (see
  // hydrateNativeLane): keep the authority armed so the next load retries.
  // Non-authoritative loads never had it armed.
  // The consume is unconditional regardless of which rewind/undo armed it: a
  // successful authoritative hydration satisfies every outstanding arming,
  // so both the flag and its ownership marker are dropped here.
  if (!timelineFetchFailed) {
    lane.needsAuthoritativeReload = false;
    lane.authoritativeReloadArming = null;
  }
  // Pending questions replay independently of timeline availability
  // (round-35 P2-6): the pending-input response succeeded, so the broadcast
  // question must reach the user even when only get_session_timeline failed
  // (the failed fetch skips the timeline reconstruction and the arming
  // consume — see hydrateNativeLane — not the pending registry). The fence
  // gate is unchanged: a stale pre-fence request is still not replayed on an
  // idle lane.
  const shouldReplayPending = Boolean(effectivePendingState) && (!fenceChanged || lane.busy);
  if (shouldReplayPending) replayPendingNativeQuestions(lane, effectivePendingState, sessionId);
  return {
    stale: false,
    lane,
    saved,
    pendingState: effectivePendingState,
    fenceChanged,
    // An authoritative reload whose timeline read failed reconstructed
    // nothing (hydrateNativeLane kept prior content and the arming — see the
    // early return): surface the incompleteness so the rewind/undo flows can
    // retain the reload-only retry instead of closing the recovery UI over
    // pre-rewind content (round-35 P2-7).
    timelineFetchFailed,
    pendingUnavailable,
    authoritative: effectiveAuthoritative,
  };
}
