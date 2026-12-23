import { analyzeRecoveryTimeline, recoveryAgentId, recoveryNotice, sameRecoveryReceiptIdentity, upsertRecoveryNotice, settleRecoveryNotices } from '../conversation/model-recovery.js';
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
    if (item?.modelRecovery?.state === 'cancelled' && !recoveryAgentId(item.modelRecovery)) {
      item.legacyConversationOnly = true;
    }
  }
  // Two turns within the same millisecond (automation / rapid-fire)
  // collide on Date.now() ids: the second user_start would be mistaken by
  // openTimelineStart for an already-completed turn, breaking the terminal
  // record and the error card entirely. A per-lane turn sequence keeps ids
  // unique (same idea as the bridge side's turnIndex).
  lane.turnSeq = (lane.turnSeq || 0) + 1;
  lane.timeline.push({
    turn_id: turnId || `ui_native_${Date.now()}_${lane.turnSeq}`,
    event: 'user_start',
    timestamp: Date.now(),
    ui_turn_index: visibleUserTurnIndex(lane),
  });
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
  const id = nextId(lane);
  lane.items.push({ id, type: 'user', text: String(text || ''), localEchoTs: Date.now() });
  recordTurnStarted(lane);
  lane.busy = true;
  lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
  return id;
}

export function removeLocalUserMessage(lane, id) {
  lane.items = lane.items.filter(item => item.id !== id);
  // 该 turn 未被 engine 接纳（不会有 assistant_done），把乐观记录的 user_start 一并回滚。
  const open = openTimelineStart(lane);
  if (open) lane.timeline = lane.timeline.filter(event => event !== open);
  lane.busy = false;
  lane.thinking = null;
}

/// chat:* 事件 → lane 状态。payload 一律带 session_id（后端 forwarder 打 tag）。
/// 返回是否有可视变化；无变化时 React 侧不必 bump 渲染。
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
      lane.items.push({ id: nextId(lane), type: 'user', text: content });
      recordTurnStarted(lane, undefined, options.language);
      lane.busy = true;
      lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
      return true;
    }
    case 'chat:turn_started': {
      lane.busy = true;
      if (!lane.thinking || !lane.thinking.active) {
        lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
      }
      // 本地乐观插入 / chat:user_message 已记录起点时，60 秒内复用不重复记。
      if (!openTimelineStart(lane, 60000)) recordTurnStarted(lane, p.turn_id, options.language);
      return true;
    }
    case 'chat:reasoning_start': {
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
      if (!item) {
        applyNativeChatEvent(lane, 'chat:reasoning_start', p);
        item = lane.items[lane.items.length - 1];
      }
      item.text += text;
      return true;
    }
    case 'chat:reasoning_done': {
      finalizeReasoning(lane);
      lane.items = lane.items.filter(item => !(
        item && item.type === 'reasoning' && !item.streaming && !item.text
      ));
      return true;
    }
    case 'chat:delta': {
      const text = String(p.text || '');
      if (!text) return false;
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
      if (!item || !p.content) return false;
      item.output = String(item.output || '') + String(p.content);
      return true;
    }
    case 'chat:tool_end': {
      const meta = lane.toolMeta[p.id];
      delete lane.toolMeta[p.id];
      lane.thinking = lane.busy
        ? { active: true, startedAt: lane.thinking?.startedAt || Date.now(), phase: 'thinking', toolName: null }
        : null;
      // remount 恢复的 active 卡（pending → chat:user_input_required）没有经过
      // tool_start，toolMeta 缺失；后端 tool_end payload 自带 name，用它兜底判断，
      // 避免超时/收口时落入普通工具分支导致卡片不收口。
      if ((meta?.name || p.name) === 'request_user_input') {
        const card = [...lane.items].reverse().find(item => (
          item && item.type === 'user_input' && item.toolCallId === p.id && !item.resolved
        ));
        if (card) {
          card.resolved = true;
          card.cardState = p.success ? 'submitted' : 'cancelled';
        }
        return true;
      }
      const item = [...lane.items].reverse().find(candidate => (
        candidate && candidate.type === 'tool' && candidate.toolId === p.id
      ));
      if (item) {
        item.output = typeof p.output === 'string' ? p.output : JSON.stringify(p.output);
        item.success = Boolean(p.success);
        item.state = 'done';
      }
      // Careful 拦截：metadata.safety_level==='dangerous' 且 blocked → 拦截提示卡。
      const md = p.metadata;
      if (md && md.safety_level === 'dangerous' && md.blocked) {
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
        existing.resolved = false;
        existing.cardState = 'active';
        existing.questions = questions;
        return true;
      }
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
        const agentId = recoveryAgentId(p.model_recovery);
        if (!agentId) {
          const open = openTimelineStart(lane);
          if (open) {
            const timestamp = Date.now();
            lane.timeline.push({
              turn_id: open.turn_id,
              event: 'model_recovery',
              timestamp,
              ts: new Date(timestamp).toISOString(),
              model_recovery: p.model_recovery,
            });
          }
        }
        const openTurn = openTimelineStart(lane);
        const owningTurnId = agentId
          ? `agent:${agentId}`
          : (openTurn ? String(openTurn.turn_id) : null);
        return upsertRecoveryNotice(p.model_recovery, agentId ? lane.items : lane.items.slice(currentTurnStart(lane)),
          (text, extra) => { lane.items.push({ id: nextId(lane), type: 'system', text, ...extra }); }, options.language, owningTurnId);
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
      settleRecoveryNotices(lane.items.slice(currentTurnStart(lane)), p.status, p.error, options.language);
      // A Completed terminal carries no rate-limit error card: hide any
      // leftover non-waiting foreground notice in place (e.g. a child was
      // interrupted and the main turn still completed) so no orphan
      // system_notice bubble remains.
      if (!p.error && String(p.status || '').toLowerCase() === 'completed') {
        for (const item of lane.items.slice(currentTurnStart(lane))) {
          if (item?.modelRecovery && !recoveryAgentId(item.modelRecovery) && item.modelRecovery.state !== 'waiting') {
            item.legacyConversationOnly = true;
          }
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
      // Terminal-generation fence for the get_pending_approvals replay
      // (review P3): the backend registry is cleared at every terminal, so a
      // snapshot captured before this point is stale even when no in-place
      // card existed (fresh-remount lane). The consumer in
      // CodexAcpView.loadSession drops the whole snapshot when the counter
      // moved on; mirrors the main lane's chat-events.js
      // approvalReplayTerminalSeq bump consumed by sessions.js.
      lane.approvalReplayTerminalSeq = (lane.approvalReplayTerminalSeq || 0) + 1;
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

const MAX_LOCAL_START_PAIR_DELTA_MS = 10_000;
const LOCAL_START_DONE_GRACE_MS = 2_000;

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
    if (!row || row.event !== 'model_recovery' || !receipt || recoveryAgentId(receipt) || !receipt.operation_id || !row.turn_id) continue;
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
    if (!row || row.event !== 'model_recovery' || !receipt || recoveryAgentId(receipt) || !receipt.operation_id || !row.turn_id) continue;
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

function mapIndexedLocalStarts(prior, fetchedUserStarts, ghostTurnIds, doneTimesByTurn, context) {
  const { usedFetchedIds, localToFetchedTurnId, replacedLocalStartIds } = context;
  for (const event of prior) {
    if (!event || event.event !== 'user_start' || !event.turn_id || !Number.isSafeInteger(event.ui_turn_index)) continue;
    const localId = String(event.turn_id);
    if (replacedLocalStartIds.has(localId)) continue;
    const localTs = Number(event.timestamp) || 0;
    const candidates = fetchedUserStarts.filter(row => {
      const fetchedId = String(row.turn_id);
      if (row.ui_turn_index !== event.ui_turn_index || usedFetchedIds.has(fetchedId) || ghostTurnIds.has(fetchedId)) return false;
      const doneTs = doneTimesByTurn.get(fetchedId);
      return doneTs === undefined || doneTs >= localTs - LOCAL_START_DONE_GRACE_MS;
    });
    if (candidates.length !== 1) continue;
    const fetchedId = String(candidates[0].turn_id);
    localToFetchedTurnId.set(localId, fetchedId);
    replacedLocalStartIds.add(localId);
    usedFetchedIds.add(fetchedId);
  }
}

function mapNearbyLocalStartsInTime(prior, fetchedUserStarts, ghostTurnIds, doneTimesByTurn, context) {
  const { usedFetchedIds, localToFetchedTurnId, replacedLocalStartIds } = context;
  const localStarts = [];
  const seenLocalIds = new Set();
  for (const event of prior) {
    if (!event || event.event !== 'user_start' || !event.turn_id) continue;
    const localId = String(event.turn_id);
    if (replacedLocalStartIds.has(localId) || seenLocalIds.has(localId)) continue;
    seenLocalIds.add(localId);
    localStarts.push({ localId, timestamp: Number(event.timestamp) || 0 });
  }
  const orderedFetchedStarts = [...fetchedUserStarts]
    .filter(row => !ghostTurnIds.has(String(row.turn_id)))
    .sort((left, right) => (Number(left.timestamp) || 0) - (Number(right.timestamp) || 0));
  const pairs = [];
  for (const local of localStarts) {
    for (const row of orderedFetchedStarts) {
      const fetchedId = String(row.turn_id);
      if (usedFetchedIds.has(fetchedId)) continue;
      const fetchedTs = Number(row.timestamp) || 0;
      const delta = Math.abs(fetchedTs - local.timestamp);
      if (delta > MAX_LOCAL_START_PAIR_DELTA_MS) continue;
      const doneTs = doneTimesByTurn.get(fetchedId);
      if (doneTs != null && doneTs < local.timestamp - LOCAL_START_DONE_GRACE_MS) continue;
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

function mapLocalTurnIdsToFetched(merged, fetchedUserStarts, prior) {
  // Never pair local and fetched starts by raw array ordinal: a partial local
  // lane (only turn 3 observed) or a rolled-back send_error ghost turn shifts
  // local ordinals relative to timing turns. Pair only via (1) exact turn_id,
  // (2) a unique shared foreground recovery operation_id on a fetched turn,
  // or (3) explicit ui_turn_index match or (4) bounded timestamp proximity with
  // 1:1 min-cost greedy assignment that excludes send_error turns and turns
  // completed before the local start. Never fall back to raw array ordinal.
  const fetchedStartIds = new Set(fetchedUserStarts.map(event => String(event.turn_id)));
  const ghostTurnIds = sendErrorTurnIds(merged);
  const doneTimesByTurn = earliestDoneTimestampsByTurn(merged);
  const context = {
    usedFetchedIds: new Set(),
    localToFetchedTurnId: new Map(),
    replacedLocalStartIds: new Set(),
  };
  mapExactAndOperationLocalStarts(merged, prior, fetchedStartIds, ghostTurnIds, context);
  mapIndexedLocalStarts(prior, fetchedUserStarts, ghostTurnIds, doneTimesByTurn, context);
  mapNearbyLocalStartsInTime(prior, fetchedUserStarts, ghostTurnIds, doneTimesByTurn, context);
  return {
    localToFetchedTurnId: context.localToFetchedTurnId,
    replacedLocalStartIds: context.replacedLocalStartIds,
  };
}

function collectExtraTimelineEvents(merged, prior, localToFetchedTurnId, replacedLocalStartIds) {
  // Merge by dedupe only; never drop local rows by a fetched max-timestamp
  // watermark: the snapshot may be cut before later local model_recovery /
  // assistant_done rows. Unpaired ui_native_* user_starts older than the fetched
  // tail (without a raced local assistant_done) are dropped as duplicate turn
  // records rather than left behind with a misleading local ui_turn_index.
  const keys = new Set(merged.map(event => timelineEventKey(event, localToFetchedTurnId)).filter(Boolean));
  const doneTurnIds = new Set(merged
    .filter(event => event.event === 'assistant_done' && event.turn_id)
    .map(event => String(event.turn_id)));
  const fetchedUserStarts = merged.filter(event => event.event === 'user_start' && event.turn_id);
  const lastFetchedStartTs = fetchedUserStarts.length
    ? Math.max(...fetchedUserStarts.map(event => Number(event.timestamp) || 0))
    : 0;
  const localDoneTurnIds = new Set(prior
    .filter(event => event && event.event === 'assistant_done' && event.turn_id)
    .map(event => String(event.turn_id)));
  const extra = [];
  for (const event of prior) {
    if (event.event === 'user_start') {
      const localId = event.turn_id ? String(event.turn_id) : '';
      if (localId && replacedLocalStartIds.has(localId)) continue;
      if (fetchedUserStarts.length > 0 && localId.startsWith('ui_native_')
          && !localDoneTurnIds.has(localId)
          && (Number(event.timestamp) || 0) <= lastFetchedStartTs + MAX_LOCAL_START_PAIR_DELTA_MS) {
        continue;
      }
    }
    if (event.event === 'assistant_done' && event.turn_id) {
      const mappedTurnId = localToFetchedTurnId.get(String(event.turn_id)) || String(event.turn_id);
      const key = `assistant_done:${mappedTurnId}`;
      if (doneTurnIds.has(mappedTurnId) || keys.has(key)) continue;
      keys.add(key);
      doneTurnIds.add(mappedTurnId);
      extra.push({ ...event, turn_id: mappedTurnId });
      continue;
    }
    const key = timelineEventKey(event, localToFetchedTurnId);
    if (key && keys.has(key)) continue;
    if (key) keys.add(key);
    extra.push({ ...event });
  }
  return extra;
}

function rebindForegroundRecoveryTurnIds(combined, localToFetchedTurnId) {
  // Rebind a foreground model_recovery without a matching user_start in
  // combined to the nearest preceding user_start (explicit confident mapping
  // first, then timestamp-nearest start), so a leftover local turn_id does
  // not make pairDeepSeekTimeline emit an orphaned empty startedAt record.
  const startIds = new Set(combined
    .filter(event => event.event === 'user_start' && event.turn_id)
    .map(event => String(event.turn_id)));
  let lastStartId = null;
  for (const event of combined) {
    if (event.event === 'user_start' && event.turn_id) {
      lastStartId = String(event.turn_id);
      continue;
    }
    if (event.event !== 'model_recovery' || !event.model_recovery || recoveryAgentId(event.model_recovery)) continue;
    const turnId = event.turn_id ? String(event.turn_id) : '';
    const mappedId = localToFetchedTurnId.get(turnId);
    if (mappedId) event.turn_id = mappedId;
    else if ((!turnId || !startIds.has(turnId)) && lastStartId) event.turn_id = lastStartId;
  }
}

function mergeRecoveryTimeline(fetched, live) {
  const merged = (Array.isArray(fetched) ? fetched : []).filter(Boolean).map(event => ({ ...event }));
  const prior = (Array.isArray(live) ? live : []).filter(Boolean);
  if (!prior.length) return merged;

  const fetchedUserStarts = merged.filter(event => event.event === 'user_start' && event.turn_id);
  const { localToFetchedTurnId, replacedLocalStartIds } = mapLocalTurnIdsToFetched(merged, fetchedUserStarts, prior);
  const extra = collectExtraTimelineEvents(merged, prior, localToFetchedTurnId, replacedLocalStartIds);
  // Same-millisecond events sort in the user_start → model_recovery →
  // assistant_done causal order so analyzeRecoveryTimeline and
  // pairDeepSeekTimeline (timestamp sort) agree.
  const combined = [...merged, ...extra].sort((left, right) => (
    (Number(left.timestamp) || 0) - (Number(right.timestamp) || 0)
      || timelineSortRank(left) - timelineSortRank(right)
  ));
  rebindForegroundRecoveryTurnIds(combined, localToFetchedTurnId);
  // Dedupe AFTER rebinding turn_id: rebinding can make a local row collide with
  // an existing fetched row on the same owning turn.
  const seen = new Set();
  return combined.filter(event => {
    const key = timelineEventKey(event, null);
    if (!key) return true;
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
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
  for (const { item, uiTurnIndex, ordinal } of placements) {
    let slot = null;
    if (Number.isSafeInteger(uiTurnIndex) && uiTurnIndex >= 0 && uiTurnIndex < userIndices.length) slot = uiTurnIndex;
    else if (Number.isSafeInteger(ordinal) && ordinal >= 0 && ordinal < userIndices.length) slot = ordinal;
    // When no owning user bubble is found, append at the end (e.g. a
    // detached child's cross-turn notice); otherwise insert at the end of
    // that turn's slice (before the next user message), never after a later
    // turn's messages.
    const position = slot == null ? items.length : (userIndices[slot + 1] ?? items.length);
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

function findOwningUserStart(userStarts, userOrdinal, receiptTurnId) {
  if (receiptTurnId) {
    const exact = userStarts.find(event => String(event.turn_id) === String(receiptTurnId));
    if (exact) return exact;
  }
  if (userOrdinal >= 0) {
    return userStarts.find(event => event.ui_turn_index === userOrdinal)
      || userStarts[userOrdinal]
      || null;
  }
  return null;
}

function recoveryCandidatePosition(start, fallbackUiIndex, fallbackOrdinal) {
  return {
    uiTurnIndex: start && Number.isSafeInteger(start.ui_turn_index) ? start.ui_turn_index : fallbackUiIndex,
    ordinal: fallbackOrdinal,
  };
}

function collectLiveRecoveryCandidates(priorItems, userStarts, recoveryTimeline, isTurnLive) {
  const candidates = [];
  let userCount = 0;
  for (const item of priorItems) {
    if (item && item.type === 'user') {
      userCount += 1;
      continue;
    }
    if (!item?.modelRecovery || !isPreservableLiveRecoveryNotice(item)) continue;
    const receipt = item.modelRecovery;
    const receiptAgentId = recoveryAgentId(receipt);
    if (!receiptAgentId && !isTurnLive) continue;
    const userOrdinal = userCount - 1;
    const outerTurnId = startTurnIdForReceipt(userStarts, userOrdinal, receipt, recoveryTimeline);
    const start = outerTurnId
      ? userStarts.find(event => String(event.turn_id) === outerTurnId) || null
      : null;
    const turnId = outerTurnId || (receiptAgentId
      ? `agent:${receiptAgentId}`
      : (receipt.turn_id ? String(receipt.turn_id) : null));
    // Child entries live under outer timing turn agent:<id>, never the root
    // user turn id, so child closure matching passes no root turn filter.
    if (recoveryTimeline.isReceiptClosed(receipt, receiptAgentId ? null : turnId)) continue;
    const exactTurnMatch = Boolean(start && receipt.turn_id && String(receipt.turn_id) === String(start.turn_id));
    candidates.push({
      item: { ...item },
      receipt,
      turnId,
      ...recoveryCandidatePosition(start, userOrdinal, userOrdinal),
      slotPriority: exactTurnMatch ? 2 : (start ? 1 : 0),
    });
  }
  return candidates;
}

function startTurnIdForReceipt(userStarts, userOrdinal, receipt, recoveryTimeline) {
  const initialStart = findOwningUserStart(userStarts, userOrdinal, receipt.turn_id);
  if (initialStart) return String(initialStart.turn_id);
  const matched = recoveryTimeline.matchEntry(receipt, recoveryAgentId(receipt) ? null : undefined);
  if (!recoveryAgentId(receipt) && matched && matched.turnId
      && userStarts.some(event => String(event.turn_id) === String(matched.turnId))) {
    return String(matched.turnId);
  }
  return null;
}

function collectPersistedRecoveryCandidates(userStarts, recoveryTimeline, isTurnLive, priorItems = []) {
  if (!isTurnLive) return [];
  const candidates = [];
  const hiddenPrior = [];
  let priorUserCount = 0;
  for (const item of Array.isArray(priorItems) ? priorItems : []) {
    if (item && item.type === 'user') {
      priorUserCount += 1;
      continue;
    }
    if (!item?.modelRecovery || isPreservableLiveRecoveryNotice(item)) continue;
    hiddenPrior.push({ item, userOrdinal: priorUserCount - 1 });
  }
  for (const { turnId, receipt } of recoveryTimeline.waitingForegroundEntries()) {
    const startIndex = turnId == null
      ? -1
      : userStarts.findIndex(event => String(event.turn_id) === String(turnId));
    const start = startIndex >= 0 ? userStarts[startIndex] : null;
    // A lineage already settled/hidden locally in this turn must not be
    // re-materialized into a fresh bubble by a lagging disk timeline that still
    // shows a stale open waiting row.
    const settledLocally = hiddenPrior.some(({ item, userOrdinal }) => {
      if (!sameRecoveryReceiptIdentity(item.modelRecovery, receipt)) return false;
      const itemTurn = item.recoveryTurnId ? String(item.recoveryTurnId) : null;
      if (itemTurn && turnId && itemTurn !== String(turnId)) return false;
      if (userOrdinal >= 0 && startIndex >= 0 && userOrdinal !== startIndex) return false;
      return Boolean((itemTurn && turnId && itemTurn === String(turnId)) || (userOrdinal >= 0 && userOrdinal === startIndex));
    });
    if (settledLocally) continue;
    candidates.push({
      item: null,
      receipt,
      turnId: turnId ? String(turnId) : (start ? String(start.turn_id) : null),
      ...recoveryCandidatePosition(start, startIndex, startIndex),
      slotPriority: start ? 2 : 1,
    });
  }
  return candidates;
}

function mergeRecoveryCandidatesByTurnIdentity(candidates) {
  const groups = new Map();
  for (const candidate of candidates) {
    const operationId = candidate.receipt.operation_id ? String(candidate.receipt.operation_id) : null;
    const groupKey = operationId
      ? `op:${recoveryAgentId(candidate.receipt) || ''}:${operationId}`
      : (candidate.turnId
        ? `turn:${candidate.turnId}`
        : `ordinal:${candidate.ordinal >= 0 ? candidate.ordinal : 'end'}`);
    if (!groups.has(groupKey)) groups.set(groupKey, []);
    const group = groups.get(groupKey);
    const existing = group.find(entry => sameRecoveryReceiptIdentity(entry.receipt, candidate.receipt));
    if (!existing) {
      group.push({ ...candidate });
      continue;
    }
    existing.receipt = preferNewerRecoveryReceipt(existing.receipt, candidate.receipt);
    existing.item = existing.item || candidate.item;
    if (!existing.turnId && candidate.turnId) existing.turnId = candidate.turnId;
    // Prefer placement backed by an exact owning-turn match (slotPriority 2)
    // over a positional fallback inferred from partial prior user bubbles.
    const candidatePriority = candidate.slotPriority || 0;
    const existingPriority = existing.slotPriority || 0;
    const preferCandidateSlot = candidatePriority > existingPriority
      || (candidatePriority === existingPriority && existing.ordinal < 0 && candidate.ordinal >= 0);
    if (!preferCandidateSlot) continue;
    existing.ordinal = candidate.ordinal;
    existing.uiTurnIndex = candidate.uiTurnIndex;
    existing.slotPriority = candidatePriority;
  }
  return [...groups.values()].flat();
}

// Merge live preserved notices (unclosed waiting only; foreground requires
// the turn to be live) with persisted unclosed foreground waiting notices
// (materialized only on a live turn), dedupe by owning turn + receipt
// identity, keep the newer attempt / next_retry_at_ms, and map each notice
// to its owning user_start slice in the rebuilt items.
function deriveHydrationRecoveryPlacements(priorItems, laneTimeline, recoveryTimeline, language, isTurnLive, nextIdFn) {
  const userStarts = laneTimeline.filter(event => event && event.event === 'user_start' && event.turn_id);
  const candidates = [
    ...collectLiveRecoveryCandidates(priorItems, userStarts, recoveryTimeline, isTurnLive),
    ...collectPersistedRecoveryCandidates(userStarts, recoveryTimeline, isTurnLive, priorItems),
  ];
  const merged = mergeRecoveryCandidatesByTurnIdentity(candidates);
  const placements = [];
  for (const candidate of merged) {
    const text = recoveryNotice(candidate.receipt, language);
    if (!text) continue;
    const item = candidate.item
      ? { ...candidate.item, id: nextIdFn(), modelRecovery: candidate.receipt, text, turnErrorNotice: true }
      : { id: nextIdFn(), type: 'system', text, modelRecovery: candidate.receipt, turnErrorNotice: true };
    placements.push({ item, uiTurnIndex: candidate.uiTurnIndex, ordinal: candidate.ordinal });
  }
  return placements;
}

/// SavedSession messages → lane.items（hydration 是 rerenderFromMessages 的精简版：
/// 覆盖 user / assistant text / thinking / tool_use+tool_result / request_user_input /
/// plan 工具的历史方案卡；persona、成品卡等主聊天专属形态不在代码会话出现，不做还原）。
/// 方案卡降级语义与 work 冷启动对齐：只还原**只读历史卡**（planId 为空、不可批准）——
/// 后端没有按会话查询待批方案快照的接口（mode_state 只有 pending_plan_id，work 侧也不读），
/// 待批方案跨 remount 不再可点批准，用户让 AI 重出方案即可。
// eslint-disable-next-line sonarjs/cognitive-complexity -- session message hydration: restore each persisted shape by category; splitting would lose paired-state semantics
export function hydrateNativeLane(lane, saved, timelineEvents = [], options = {}) {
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
  const priorItems = lane.items;
  const priorTimeline = Array.isArray(lane.timeline) ? [...lane.timeline] : [];
  const fetchedTimeline = Array.isArray(timelineEvents) ? timelineEvents : [];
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
  // Merge events appended to the live lane while loadSession was awaiting the
  // disk snapshot (notably local model_recovery events), so the later terminal
  // can still adopt recoveryOperationId. Closure and persisted open foreground
  // waiting rows are then computed once on the merged timeline. Persisted child
  // rows stay off foreground items; live child waits follow their own closure.
  lane.timeline = mergeRecoveryTimeline(fetchedTimeline, priorTimeline);
  const recoveryTimeline = analyzeRecoveryTimeline(lane.timeline);
  const isTurnLive = options && options.busy != null ? options.busy === true : hadLiveTurn;
  const placements = deriveHydrationRecoveryPlacements(
    priorItems,
    lane.timeline,
    recoveryTimeline,
    options && options.language,
    isTurnLive,
    () => nextId(lane),
  );
  lane.items = insertRecoveryNoticesIntoTurns(lane.items, placements);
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
  lane.busy = hadLiveTurn;
  if (!lane.busy) lane.thinking = null;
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
/// parallel, THEN read a fresh get_pending_user_inputs snapshot so events that
/// arrived during load_session are reflected in the registry read. The terminal
/// generation fence (approvalReplayTerminalSeq) and session request guard are
/// re-checked after the final await; hydrate + pending/busy replay run in one
/// synchronous block with no intervening await so the snapshot cannot go stale.
export async function loadNativeSessionLaneSnapshot({ lane, sessionId, language, invoke, isStale }) {
  const [saved, sessionTimeline] = await Promise.all([
    invoke('load_session', { id: sessionId, setActive: false }),
    invoke('get_session_timeline', { sessionId }).catch(() => []),
  ]);
  if (typeof isStale === 'function' && isStale()) return { stale: true };
  const terminalFence = lane.approvalReplayTerminalSeq || 0;
  const pendingState = await invoke('get_pending_user_inputs', { sessionId }).catch(() => null);
  if (typeof isStale === 'function' && isStale()) return { stale: true };
  const fenceChanged = (lane.approvalReplayTerminalSeq || 0) !== terminalFence;
  const busyOption = fenceChanged
    ? false
    : (pendingState && typeof pendingState.busy === 'boolean' ? pendingState.busy : null);
  hydrateNativeLane(lane, saved, sessionTimeline || [], { language, busy: busyOption });
  if (fenceChanged) {
    lane.busy = false;
    lane.thinking = null;
  } else if (pendingState) {
    (pendingState.pending || []).forEach(request => {
      if (!request || !request.id) return;
      const alreadyResolved = lane.items.some(item => (
        item && item.type === 'user_input' && item.toolCallId === request.id && item.resolved === true
      ));
      if (alreadyResolved) return;
      applyNativeChatEvent(lane, 'chat:user_input_required', {
        session_id: sessionId,
        id: request.id,
        questions: request.questions,
      });
    });
    if (pendingState.busy && !lane.busy) {
      lane.busy = true;
      lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
    }
  }
  return { stale: false, lane, saved, pendingState, fenceChanged };
}
