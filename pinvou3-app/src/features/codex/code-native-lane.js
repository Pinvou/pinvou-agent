import { isActiveChildRecoveryNotice, upsertRecoveryNotice, settleRecoveryNotices } from '../conversation/model-recovery.js';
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
    // busy 是从后端状态恢复的(get_pending_user_inputs 的 busy),不是本通道
    // 自己的发送:编辑重发的「待替换」记录在置位期间不得经 busy 通道配对
    // (投影侧 restoredBusy,2026-11-26 review 冷读窗口 b)。lane 自己的发送
    // /turn 事件(hadLiveTurn、appendLocalUserMessage、chat:user_message、
    // chat:turn_started)都会把它清回 false。
    busyRestored: false,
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
  ans.forEach(a => { if (a && a.id != null) { if (!byId[a.id]) { byId[a.id] = []; } byId[a.id].push(a); } });
  const out = [];
  for (const q of questions) {
    const matches = byId[q.id];
    if (!matches || !matches.length) { out.push(null); continue; }
    for (const a of matches) { out.push({ id: q.id, label: a.label, value: a.value }); }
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
    modelServiceState: options && options.modelServiceState,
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

function openTimelineStart(lane, withinMs = 0) {
  const open = [...lane.timeline]
    .reverse()
    .find(event => event.event === 'user_start'
      && lane.timeline.every(other => !(other.event === 'assistant_done' && other.turn_id === event.turn_id)));
  if (!open) return null;
  if (withinMs > 0 && Math.abs(Date.now() - Number(open.timestamp || 0)) > withinMs) return null;
  return open;
}

function recordTurnStarted(lane, turnId, submittedAt = null) {
  // Two turns within the same millisecond (automation / rapid-fire)
  // collide on Date.now() ids: the second user_start would be mistaken by
  // openTimelineStart for an already-completed turn, breaking the terminal
  // record and the error card entirely. A per-lane turn sequence keeps ids
  // unique (same idea as the bridge side's turnIndex).
  lane.turnSeq = (lane.turnSeq || 0) + 1;
  const localTurnId = turnId || `ui_native_${Date.now()}_${lane.turnSeq}`;
  lane.timelineTurnAnchor = {
    knownStartIds: lane.timeline.filter(event => event?.event === 'user_start').map(event => event.turn_id),
    submittedAt, localTurnId,
  };
  lane.timeline.push({
    turn_id: localTurnId,
    event: 'user_start',
    timestamp: Date.now(),
    ui_turn_index: visibleUserTurnIndex(lane),
  });
}

function recordTurnCompleted(lane, payload) {
  // 同轮终态优先于旧读取(2026-11-27 review 指控 3):普通重开期间,重开时
  // 发起的会话/时间线读取仍在途,此刻到达的完成/停止终态必须让那些读取作废
  // ——hydrateNativeLane 靠 timelineReadEpoch 比较决定保留直播时间线还是
  // 换成读取快照,终态此前不 bump epoch,迟到的读取会用不含终态的快照覆盖
  // lane.timeline,撤销刚写入的同轮完成时间/错误。
  // 无本地开行也要撤销旧读取(2026-11-28 review P2:冷打开旧首读压终态):
  // 页面未收到本轮开始事件(冷打开,首读在途)时终态先到,此刻 timeline 里
  // 没有可归属的开行,此前直接放弃——在途首读不被作废,随后把读取时刻仍
  // 「活动」的时间线提交,已结束的一轮持续显示处理中(忙碌查询已返回空闲也
  // 如此,直到下次有效刷新)。终态是时间线写入:无论能否落到具体开行,先
  // 作废在途读取,让旧快照服从更新的终态;终态记录本身随 chat:done 触发的
  // 权威时间线刷新补齐(开行存在时保持既有路径:写入终态记录)。
  lane.timelineReadEpoch = (lane.timelineReadEpoch || 0) + 1;
  const open = openTimelineStart(lane);
  if (!open) return null;
  const record = {
    turn_id: open.turn_id,
    event: 'assistant_done',
    timestamp: Date.now(),
    status: payload && payload.status || (payload && payload.error ? 'Failed' : 'Completed'),
    error: payload && payload.error || null,
    user_error: payload && (payload.user_error || payload.userError) || null,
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
  lane.timelineReadEpoch = (lane.timelineReadEpoch || 0) + 1;
  const id = nextId(lane);
  lane.items.push({ id, type: 'user', text: String(text || ''), localEchoTs: Date.now() });
  recordTurnStarted(lane, undefined, Date.now());
  lane.timelineTurnAnchor.userItemId = id;
  lane.busy = true;
  lane.busyRestored = false;
  lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
  return id;
}

export function removeLocalUserMessage(lane, id, { preserveFailedTurn = false } = {}) {
  lane.items = lane.items.filter(item => item.id !== id);
  // The default helper contract still rolls back an unaccepted optimistic turn.
  // The IPC catch opts in to retaining UI-only failure timing, since prepare
  // can already have written a real send_error despite no chat:turn_started.
  const anchor = lane.timelineTurnAnchor;
  if (preserveFailedTurn && (!anchor || anchor.userItemId !== id)) return;
  const open = openTimelineStart(lane);
  if (preserveFailedTurn && open && open.turn_id !== anchor.localTurnId) return;
  if (open && preserveFailedTurn && open.turn_id === anchor.localTurnId) {
    recordTurnCompleted(lane, { status: 'send_error' });
  } else if (open) lane.timeline = lane.timeline.filter(event => event !== open);
  lane.busy = false;
  lane.thinking = null;
}

/// chat:* 事件 → lane 状态。payload 一律带 session_id（后端 forwarder 打 tag）。
/// 返回是否有可视变化；无变化时 React 侧不必 bump 渲染。
// eslint-disable-next-line sonarjs/cognitive-complexity -- legacy view/state aggregator; splitting needs a dedicated design (complexity measured on the merged port, not a regression introduced by this branch)
export function applyNativeChatEvent(lane, name, payload, options = {}) {
  const p = payload || {};
  switch (name) {
    case 'chat:user_message': {
      const content = String(p.content || '');
      if (!content) return false;
      // 内部运行时消息（subagent handoff / background shell 完成 / context update 等）：与 bridge 实时
      // 路径一致不上屏；后续 transcript 重载同样会被 hydrate 过滤，两条路径行为对齐。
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
      recordTurnStarted(lane);
      lane.busy = true;
      lane.busyRestored = false;
      lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
      return true;
    }
    case 'chat:turn_started': {
      lane.timelineReadEpoch = (lane.timelineReadEpoch || 0) + 1;
      lane.busy = true;
      lane.busyRestored = false;
      if (!lane.thinking || !lane.thinking.active) {
        lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
      }
      // 本地乐观插入 / chat:user_message 已记录起点时，60 秒内复用不重复记。
      if (!openTimelineStart(lane, 60000)) recordTurnStarted(lane, p.turn_id);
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
      if (p.model_recovery) return upsertRecoveryNotice(p.model_recovery, p.model_recovery.agent_id ? lane.items : lane.items.slice(currentTurnStart(lane)),
        (text, extra) => { lane.items.push({ id: nextId(lane), type: 'system', text, ...extra }); }, options.language);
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
      // 忙碌恢复的元数据限定属于未结束的轮次(2026-11-28 review P2 批8:停止
      // 工具后切回复活已中断轮次的忙碌):执行工具时停止,轮次终态先到、对应
      // 的 tool_end 永不再来,toolMeta 里残留的在飞条目会让 hydrate 的
      // hadLiveTurn 把已中断(Interrupted)的一轮重新显示为处理中,且
      // busyRestored 走发送通道(false),挡住下一次正常发送。终态到达即清空
      // 全部工具元数据——转发器按会话顺序投递,done 之后本轮不再有 tool_end
      // (下一轮工具用新 id),此刻残留的条目必属已结束的本轮;已收尾的工具
      // 元数据早在 tool_end 就已删除,故无需按配对挑选。与桌面桥
      // sweepUnpairedToolMeta 同语义(迟到的 tool_end 兜底走 payload 自带
      // name 的分支,元数据缺失无害)。
      Object.keys(lane.toolMeta).forEach(id => { delete lane.toolMeta[id]; });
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

// 与 src/shared/internal-message.mjs 的内部运行时消息判定同源（classic bridge
// 的等价实现见 src/shared/bridge-messages.js）：CodeWhale 内部运行时信封
// （subagent handoff / background shell 完成等）以 role=user 持久化供父模型
// 上下文使用，展示层不得渲染为用户气泡。

/// SavedSession messages → lane.items（hydration 是 rerenderFromMessages 的精简版：
/// 覆盖 user / assistant text / thinking / tool_use+tool_result / request_user_input /
/// plan 工具的历史方案卡；persona、成品卡等主聊天专属形态不在代码会话出现，不做还原）。
/// 方案卡降级语义与 work 冷启动对齐：只还原**只读历史卡**（planId 为空、不可批准）——
/// 后端没有按会话查询待批方案快照的接口（mode_state 只有 pending_plan_id，work 侧也不读），
/// 待批方案跨 remount 不再可点批准，用户让 AI 重出方案即可。
// eslint-disable-next-line sonarjs/cognitive-complexity -- legacy view/state aggregator; splitting needs a dedicated design (complexity measured on the merged port, not a regression introduced by this branch)
export function hydrateNativeLane(lane, saved, timelineEvents = []) {
  // 只有真正换入新时间线才作废在途读取(2026-11-28 review P2:冷打开旧首读
  // 压终态):读取过期时调用方传入 lane.timeline 本身(discard 通道),lane 的
  // 权威时间线并未改变——无条件 bump 会把 chat:done 触发、读取在途的权威
  // 终态刷新一并作废(终态刷新在 hydrate 期间返回即被丢弃),已结束的一轮
  // 便停留在旧首读的「处理中」。同一引用 = 未换时间线 = 不动他人读取资格;
  // 换入读取快照(或空时间线)仍是时间线写入,照旧作废。
  if (timelineEvents !== lane.timeline) {
    lane.timelineReadEpoch = (lane.timelineReadEpoch || 0) + 1;
  }
  // 同窗口切回正在跑的会话时，lane 已被 chat:* 事件推进过：磁盘快照（只落已提交
  // 内容）会滞后于实时状态，hydration 后保留 busy，由后续事件继续推进；冷启动
  // 首次 hydration 读权威时间线时，在飞轮次带 Rust 的 live 标记按处理中展示，
  // 无标记的未配对 user_start（真孤儿）才按中断展示。
  const hadLiveTurn = Boolean(
    lane.busy
      || lane.streamId
      || (lane.thinking && lane.thinking.active)
      || Object.keys(lane.toolMeta).length > 0,
  );
  // 暖重开的在飞流式正文须在下面的重建清空之前摘出(2026-11-28 review P2)。
  const liveStreamText = lane.streamText || '';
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
  const liveChildRecoveryNotices = lane.items
    .filter(isActiveChildRecoveryNotice)
    .map(item => ({ ...item }));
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
  for (const [messageIndex, message] of messages.entries()) {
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
      // messageIndex = 这条消息在 SavedSession.messages 里的下标：时间线 live 记录
      // 随 Rust 的锚点(message_index)按它对上自己的 Turn，与 work/web 的
      // rerenderFromMessages 同一个键。
      if (text) lane.items.push({ id: nextId(lane), type: 'user', text, messageIndex });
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
    if (!(sawPlanTool && (planSnap || todosSnap))) continue;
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
  for (const notice of liveChildRecoveryNotices) {
    lane.items.push({ ...notice, id: nextId(lane) });
  }
  // 暖重开保留在飞回答的已收前缀(2026-11-28 review P2:切回正在生成的会话
  // 丢失回答前缀):切走再切回仍在流式返回普通文本的会话时,磁盘快照只落已
  // 提交内容,流式中的正文还不在其中;上面的重建把它连同流式缓冲一起清空,
  // 后续 chat:delta 会从空缓冲重新起条目,回答只剩切回之后的后半截。
  // hadLiveTurn 且重开前确有在飞流式正文时,把该轮较新的正文接回。
  // 归属检查(2026-11-28 review P2:先确认轮次再合并/去重):直播缓冲属于
  // 最后一条 user 消息开启的轮次——底座在轮次开始时即提交用户消息(先于
  // 任何 delta),同会话第二问的快照已含其 user 气泡。只有位于该 user 气泡
  // 之后的快照 assistant 才可能是同一消息的已提交残段;其前的 assistant
  // (上一轮回答恰与本轮缓冲同文或互为前缀)不得被改写,缓冲也不得因与之
  // 同文被当作已提交丢弃。快照还没有本轮 user 气泡时(读取早于轮次提交的
  // 极端时序)无从证明跨轮,维持"末条 assistant 同轮"的既有比较,与批5 行为
  // 一致。
  // 归属粒度细化到最后一个 content 段(2026-11-28 review P2:同轮跨工具):
  // 同一问的两段回复隔着一次工具调用,tool_use 前后由 flushText 拆成两条
  // assistant 条目。「assistant 位于最后一条 user 之后」会把工具前的第一段
  // 也算进来——后段(工具后、尚未落盘)与前段同文/前缀时,前段气泡被改写
  // 或缓冲被当作已提交丢弃。工具卡(含 request_user_input 还原的选择卡)是
  // 同轮内回复片段的边界:候选残段必须位于最后一个工具之后,否则置空——
  // 工具后的新段一律在尾部重建,不并入工具前的段。
  // 方案卡与普通工具卡同待遇(2026-11-28 review P2 批8:暖切回在方案卡前后
  // 合并不同回复段):hydrate 把 update_plan 等方案工具还原成 plan_card 而
  // 不是工具卡,只数 tool/user_input 时,方案卡前的第一段仍被当成直播缓冲
  // 的已提交残段——后段与前段同文时缓冲被当作已提交丢弃(后段只剩之后收到
  // 的续文),共享前缀时后段重写前段。片段边界因此必须包含 plan_card。
  //   - 同轮快照 assistant 已含同文(最后一次 delta 与读取之间恰好提交完成)
  //     → 保留快照条目、丢弃直播缓冲,不重复上屏;
  //   - 快照文本是该正文的陈旧前缀(提交滞后于流式) → 并入快照条目继续增量;
  //   - 其余(同轮尚无已提交回答或残段不是前缀) → 在尾部重建流式条目,
  //     streamId/streamText 一并恢复,后续增量续在同一缓冲上。
  // 比较按压缩空白:重建把相邻文本块以空行连接并 trim,直播缓冲是原始增量
  // 串联,分隔差异不构成分叉证据。无法证明同一条消息的分叉文本保持既有
  // 行为(丢弃直播缓冲)。
  if (hadLiveTurn && liveStreamText) {
    let lastUserIndex = -1;
    let lastToolIndex = -1;
    let turnAssistant = null;
    let turnAssistantIndex = -1;
    lane.items.forEach((item, index) => {
      if (!item) return;
      if (item.type === 'user') lastUserIndex = index;
      else if (['tool', 'user_input', 'plan_card'].includes(item.type)) lastToolIndex = index;
      else if (item.type === 'assistant') { turnAssistant = item; turnAssistantIndex = index; }
    });
    // turnAssistant 仅在它位于最后一条 user 与最后一个工具/方案卡之后时才是
    // 本轮的已提交残段;否则(上一轮的回答、工具或方案卡前段,或无 assistant)
    // 置空,走尾部重建。
    if (turnAssistantIndex <= lastUserIndex || turnAssistantIndex <= lastToolIndex) turnAssistant = null;
    const savedNorm = String((turnAssistant && turnAssistant.text) || '').replaceAll(/\s+/g, ' ').trim();
    const liveNorm = liveStreamText.replaceAll(/\s+/g, ' ').trim();
    if (savedNorm !== liveNorm) {
      if (turnAssistant && savedNorm && liveNorm.startsWith(savedNorm)) {
        turnAssistant.text = liveStreamText;
        turnAssistant.streaming = true;
        lane.streamId = turnAssistant.id;
      } else {
        const item = { id: nextId(lane), type: 'assistant', text: liveStreamText, streaming: true };
        lane.items.push(item);
        lane.streamId = item.id;
      }
      lane.streamText = liveStreamText;
    }
  }
  lane.timeline = Array.isArray(timelineEvents) ? [...timelineEvents] : [];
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
  // 保留忙碌的恢复来源(2026-11-27 review P2:重复加载清掉来源标志):
  // hadLiveTurn 是 lane 自己的直播状态(发送/流式/工具在飞),切走再切回同一
  // 会话时它保留的这份忙碌,可能本就是上一轮 loadSession 从后端恢复的
  // (busyRestored=true)。无条件清掉后,loadSession 的 pending 分支见 lane
  // 已忙便跳过重置,投影退回发送方通道——旧问答被当成当前轮,完成时间与
  // 错误被清掉,待替换记录也绕过恢复通道的跳过保护。恢复来源随忙碌保留;
  // lane 自己的发送/turn 事件(appendLocalUserMessage / chat:user_message /
  // chat:turn_started)会把标志翻回 false,之后重复加载仍保持发送方通道。
  lane.busyRestored = hadLiveTurn && lane.busyRestored === true;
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
    restoredBusy: Boolean(lane && lane.busyRestored),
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

/// loadSession 的 pending 查询忙碌恢复验收(2026-11-27 review P2:迟到的会话
/// 状态可以在本轮结束后恢复忙碌;2026-11-28 review P2:会话级忙碌决定停止/
/// 发送,轮次徽章单独归属;同日 review P2:同版本明确空闲清除查询恢复的
/// 忙碌)。`get_pending_user_inputs` 返回的 busy 是查询采样
/// 时刻的快照,完成事件与查询返回的先后不受约束——采样在本轮仍在飞、完成
/// 事件先于查询返回时,迟到结果不得把同一会话再次设为忙碌(重新显
/// 示「处理中」并阻挡下一次发送)。时间线读取有终态保护(timelineReadEpoch),
/// 这份状态走独立写入路径,按状态版本验收:
///   - 发起查询时的 `queryEpoch` 与当前 timelineReadEpoch 不一致:查询在途
///     期间处理过 turn 生命周期事件(本/新轮终态、turn_started、本页发送),
///     采样已过期;
///   - 版本未前进的采样是后端对「会话仍在运行」的权威陈述,直接恢复会话级
///     忙碌(停止入口/发送禁用),不要求 lane 时间线存在未配对开行——两次
///     版本核对不一致时 loadSession 的正文重读管线省略时间线(空),此前按
///     开行验收会让运行中的会话误显空闲并开放发送入口;
///   - 轮次徽章的归属由投影侧时间线记录单独核对(restoredBusy 通道只在记录
///     配到具体轮次时给该轮 running,projectDeepSeekConversation 的发送方
///     覆盖对它关闭):时间线省略/读取失败时不给任何轮次套运行状态,旧问答
///     的完成时间与错误原样保留;
///   - 明确的空闲响应同样按版本验收(2026-11-28 review P2:查询恢复的忙碌
///     在重开后无人清除):上一轮 loadSession 从查询恢复了忙碌、结束事件
///     此后未到(事件丢失/投递缺口)时,重开的 pending 查询返回 busy=false
///     却在函数入口被直接丢弃——查询恢复的忙碌没有结束事件可等,永远占着
///     停止入口并拒绝发送。同一会话、同一状态版本(非迟到)的明确空闲是
///     后端对「会话已结束」的权威陈述,清掉此前由查询恢复的忙碌
///     (busyRestored=true 通道);状态版本已前进的空闲采样仍是过期快照,
///     继续拦截。本地主动发起的忙碌(busyRestored=false 发送方通道)不受
///     空闲响应清除——刚发送的轮次可能尚未登记进后端忙碌账目,采样无害
///     假空闲不得掐断在飞发送;它的清除只归轮次终态事件。
/// 返回是否恢复了忙碌(测试钉;空闲清除路径返回 false,状态以 lane 字段为准)。
/// 挂起确认卡的还原与忙碌无关,调用方先行处理。
export function restoreBusyFromPendingQuery(lane, pendingState, queryEpoch) {
  if (!pendingState || !pendingState.busy) {
    // 明确空闲:版本一致才清除查询恢复的忙碌(发送方通道与迟到采样除外)。
    if (!pendingState || (lane.timelineReadEpoch || 0) !== queryEpoch) return false;
    if (!lane.busy || lane.busyRestored !== true) return false;
    lane.busy = false;
    lane.busyRestored = false;
    lane.thinking = null;
    return false;
  }
  // 发送方通道的忙碌(本页发送/事件推进)不被迟到的查询改写来源标志。
  if (lane.busy) return false;
  if ((lane.timelineReadEpoch || 0) !== queryEpoch) return false;
  lane.busy = true;
  // 从后端恢复的忙碌不是发送方自己的通道:lane 的内容快照仍来自磁盘,
  // 编辑重发的「待替换」记录在置位期间不得经 busy 通道配对(投影侧以
  // restoredBusy 区分,2026-11-26 review 冷读窗口 b)。lane 自己的
  // 发送/turn 事件会把本标记清回 false。
  lane.busyRestored = true;
  if (!lane.thinking || !lane.thinking.active) {
    lane.thinking = { active: true, startedAt: Date.now(), phase: 'thinking', toolName: null };
  }
  return true;
}

// Completion/submit-failure refresh changes timeline only: live bubbles, composer
// drafts, pending requests and control state remain owned by their original paths.
function authoritativeTimelineCoversCurrentTurn(local, authoritative, turnAnchor) {
  const localStarts = local.filter(event => event?.event === 'user_start');
  const current = localStarts.at(-1);
  if (!current && !turnAnchor) return true;
  const incoming = authoritative.filter(event => event?.event === 'user_start').at(-1);
  if (!incoming?.turn_id) return false;
  const priorIds = new Set([...(turnAnchor?.knownStartIds || []), ...localStarts.slice(0, -1).map(event => event.turn_id)]);
  if (priorIds.has(incoming.turn_id)) return false;
  // submittedAt is captured before IPC. Event receipt time is deliberately not
  // used: backend timing can precede a received native chat:turn_started event.
  if (Number.isFinite(turnAnchor?.submittedAt)
      && (!Number.isFinite(Number(incoming.timestamp)) || Number(incoming.timestamp) < turnAnchor.submittedAt)) return false;
  if (current && !priorIds.has(current.turn_id)
      && local.some(event => event?.event === 'assistant_done' && event.turn_id === current.turn_id)
      && authoritative.every(event => !(event?.event === 'assistant_done' && event.turn_id === incoming.turn_id))) return false;
  return true;
}

export async function refreshNativeTurnTimeline(lane, readTimeline, ownsLane) {
  lane.timelineReadToken = (lane.timelineReadToken || 0) + 1;
  const token = lane.timelineReadToken;
  const epoch = lane.timelineReadEpoch || 0;
  const latestStart = events => [...(events || [])].reverse().find(event => event?.event === 'user_start')?.turn_id || null;
  const anchor = latestStart(lane.timeline);
  let authoritative;
  try { authoritative = await readTimeline(); } catch { return false; }
  if (!ownsLane() || lane.timelineReadToken !== token || (lane.timelineReadEpoch || 0) !== epoch
      || latestStart(lane.timeline) !== anchor || !Array.isArray(authoritative) || !authoritative.length) return false;
  if (!authoritativeTimelineCoversCurrentTurn(lane.timeline, authoritative, lane.timelineTurnAnchor)) return false;
  const terminals = new Map(authoritative.filter(event => event?.event === 'assistant_done').map(event => [event.turn_id, event]));
  const starts = new Set(authoritative.filter(event => event?.event === 'user_start').map(event => event.turn_id));
  if (lane.timeline.some(event => event?.event === 'assistant_done' && starts.has(event.turn_id) && !terminals.has(event.turn_id))) return false;
  const latestCompletion = events => Math.max(0, ...events.filter(event => event?.event === 'assistant_done').map(event => Number(event.timestamp) || 0));
  if (latestCompletion(lane.timeline) > latestCompletion(authoritative) + 5000) return false;
  const local = new Map(lane.timeline.filter(event => event?.event === 'assistant_done').map(event => [event.turn_id, event]));
  const nextTimeline = authoritative.map(event => {
    const previous = event?.event === 'assistant_done' && local.get(event.turn_id);
    return previous ? { ...event, user_error: event.user_error || previous.user_error || null } : { ...event };
  });
  if (sameTimelineRows(lane.timeline, nextTimeline)) return false;
  lane.timeline = nextTimeline;
  lane.timelineReadEpoch = (lane.timelineReadEpoch || 0) + 1;
  return true;
}

function sameTimelineRows(current, next) {
  if (current.length !== next.length) return false;
  for (let index = 0; index < current.length; index += 1) {
    const left = current[index] || {};
    const right = next[index] || {};
    const leftKeys = Object.keys(left);
    const rightKeys = Object.keys(right);
    if (leftKeys.length !== rightKeys.length) return false;
    for (const key of leftKeys) {
      if (!Object.prototype.hasOwnProperty.call(right, key)) return false;
      if (Object.is(left[key], right[key])) continue;
      if (left[key] && right[key] && typeof left[key] === 'object' && typeof right[key] === 'object') {
        if (JSON.stringify(left[key]) !== JSON.stringify(right[key])) return false;
      } else {
        return false;
      }
    }
  }
  return true;
}

const MAX_HYDRATION_REREAD_ATTEMPTS = 3;
const HYDRATION_REREAD_BACKOFF_MS = 80;
const COLD_HYDRATION_RECOVERY_DELAYS_MS = [300, 800, 1500];

function defaultHydrationSleep(ms) {
  return new Promise(resolve => { setTimeout(resolve, ms); });
}

/// Body adoption guard for loadSession. Live turn lifecycle events
/// (chat:user_message / turn_started / local send / terminal chat:done via
/// recordTurnCompleted) advance timelineReadEpoch, so a body snapshot taken
/// before those events must never rebuild lane.items over newer live items:
///   - Epoch unchanged since loadSession started its first read: adopt the
///     verified first-read snapshot (consistentSaved) directly, no reread IPC.
///   - Epoch advanced before adoption: reread the body. Each reread captures
///     a fresh timelineReadEpoch immediately before THAT io.reread() call and
///     accepts the reread snapshot only when io.isCurrent() still holds and
///     timelineReadEpoch is unchanged when that reread settles. Accepted
///     snapshots are applied by the caller via hydrateNativeLane, which sets
///     lane.hydrated = true for the epoch-consistent adoption.
///   - Epoch advanced again during a reread: the snapshot may predate the new
///     live progress, so wait HYDRATION_REREAD_BACKOFF_MS between attempts
///     (never after the last attempt) and retry with a freshly captured epoch,
///     up to MAX_HYDRATION_REREAD_ATTEMPTS reread attempts in total. Backoff
///     lets attempts span quiet windows instead of one microtask burst.
///     io.sleep(ms) optionally injects the wait for tests. io.isCurrent() is
///     checked before and after the wait; losing currentness aborts the load.
///   - Retries exhausted (persistent epoch churn): return skip=true so the
///     caller never calls hydrateNativeLane. Live lane.items and lane.timeline
///     stay intact and lane.hydrated is NOT set here. For a cold lane this is
///     a transient skip, not the final state: the caller pairs it with
///     createNativeColdHydrationRecovery (delayed retries plus chat:done
///     retries) so a later epoch-consistent hydration still completes.
///   - Reread IPC failure: report through io.onRereadFailure (no retry on
///     transport errors) and skip for BOTH warm and cold lanes (round-16
///     review P2): reaching the reread loop means the epoch moved, so the
///     first-read snapshot predates live progress received during the
///     timeline wait — adopting it would rebuild lane.items over a newer
///     live answer. Skipping keeps the live items and hands the retry to the
///     cold-hydration recovery chain within its bounded budget; for warm
///     lanes a skip is also safe (nothing is rebuilt, lane.hydrated stays).
/// Returns { saved, skip, aborted }: aborted=true discards the whole load;
/// skip=true skips hydrateNativeLane (live lane.items / lane.hydrated untouched).
export async function resolveNativeHydrationSnapshot(lane, laneEpochAtReadStart, consistentSaved, io) {
  if ((lane.timelineReadEpoch || 0) === laneEpochAtReadStart) {
    return { saved: consistentSaved, skip: false, aborted: false };
  }
  const sleep = typeof io.sleep === 'function' ? io.sleep : defaultHydrationSleep;
  for (let attempt = 0; attempt < MAX_HYDRATION_REREAD_ATTEMPTS; attempt += 1) {
    if (!io.isCurrent()) return { saved: null, skip: true, aborted: true };
    const epochBeforeReread = lane.timelineReadEpoch || 0;
    let rereadSaved = null;
    let rereadError = null;
    try {
      rereadSaved = await io.reread();
    } catch (err) {
      rereadError = err;
    }
    if (!io.isCurrent()) return { saved: null, skip: true, aborted: true };
    if (rereadError) {
      if (typeof io.onRereadFailure === 'function') io.onRereadFailure(rereadError);
      // Round-16 review P2: never adopt the known-stale first read. The epoch
      // moved to enter this loop, so live events (a newer answer/completion)
      // landed during the wait; skipping keeps them and the cold-hydration
      // recovery chain retries within its bounded budget.
      return { saved: null, skip: true, aborted: false };
    }
    if ((lane.timelineReadEpoch || 0) === epochBeforeReread) {
      return { saved: rereadSaved || consistentSaved, skip: false, aborted: false };
    }
    if (attempt + 1 >= MAX_HYDRATION_REREAD_ATTEMPTS) continue;
    if (!io.isCurrent()) return { saved: null, skip: true, aborted: true };
    await sleep(HYDRATION_REREAD_BACKOFF_MS);
    if (!io.isCurrent()) return { saved: null, skip: true, aborted: true };
  }
  return { saved: null, skip: true, aborted: false };
}

/**
 * Self-heals a cold lane that skipped hydration after reread epoch churn so
 * lane.hydrated is never latched false for the session lifetime. Combines a
 * bounded delayed-reload chain after an exhausted skip with event-driven
 * retries on chat:done (a turn terminal is followed by a quiet window, so its
 * reload can accept an epoch-consistent snapshot). A REJECTED reload (e.g.
 * the superseding load_session from a chat:done trigger failing) settles
 * through the same bounded chain instead of being swallowed. A lane never
 * overlaps ITS OWN recovery reloads; once lane.hydrated becomes true (or the
 * lane is no longer active/owned), its timers and chat:done triggers become
 * no-ops; and a chat:done arriving while THIS lane's reload is still in
 * flight is never dropped — one completion is retained per activation and
 * the reload's settlement retries it (fresh budget, immediate reload) while
 * the lane is still cold (round-42 review P2: the in-flight reload is
 * frequently the very loadSession whose post-settlement awaits deliver the
 * completion, so dropping it there used to leave a cold lane with the whole
 * budget spent and no timer, and sending stayed disabled).
 * @param {(sessionId: string) => Promise<unknown>} reload - Guarded session reload (e.g. guardedReload).
 * @param {object} options - Ownership predicate and optional timer/delay overrides for tests.
 * @param {(sessionId: string, lane: object) => boolean} options.isActive - Whether lane is still the mounted active lane for sessionId.
 * @param {number[]} [options.delaysMs] - Delays for the bounded post-exhaustion retry chain; defaults to [300, 800, 1500].
 * @param {typeof globalThis.setTimeout | null} [options.setTimeout] - Timer factory override for tests.
 * @param {typeof globalThis.clearTimeout | null} [options.clearTimeout] - Timer cancel override for tests.
 */
export function createNativeColdHydrationRecovery(reload, {
  isActive,
  delaysMs = COLD_HYDRATION_RECOVERY_DELAYS_MS,
  setTimeout: setTimeoutOption = null,
  clearTimeout: clearTimeoutOption = null,
} = {}) {
  const scheduleTimer = setTimeoutOption || ((callback, ms) => setTimeout(callback, ms));
  const cancelTimer = clearTimeoutOption || (handle => clearTimeout(handle));
  const delays = Array.isArray(delaysMs) && delaysMs.length ? delaysMs : COLD_HYDRATION_RECOVERY_DELAYS_MS;
  // PR #940 round-31 review P2 (finding 5): the bounded-chain budget and the
  // in-flight flag are PER LANE. The controller instance is shared across
  // native lanes (CodexAcpView keeps one ref); the previous singleton
  // {timer, armedOwner, generation, nextDelayedStep, inFlight} let session
  // A's exhausted or pending recovery starve a freshly opened session B —
  // B's chat:done trigger returned on the shared in-flight flag, B's settle
  // found the shared step exhausted by A's chain, and with no further events
  // lane.hydrated stayed false and sending stayed disabled. Each lane now
  // owns its chain (its own step budget, timer, generation and in-flight
  // flag), so one lane's recovery may run while another lane's reload is
  // still pending; a lane never overlaps its own reloads. The map is
  // view-scoped (cancel() runs at view unmount), so strong lane refs stay
  // bounded by the component lifetime like the lanes map itself.
  const laneChains = new Map();

  const chainFor = (lane) => {
    let chain = laneChains.get(lane);
    if (!chain) {
      chain = {
        step: 0,
        timer: null,
        generation: 0,
        inFlight: false,
        flightSeq: 0,
        pendingDone: false,
      };
      laneChains.set(lane, chain);
    }
    return chain;
  };

  const clearLaneTimer = (lane) => {
    const chain = chainFor(lane);
    if (chain.timer !== null) {
      cancelTimer(chain.timer);
      chain.timer = null;
    }
  };

  // Shared settle arm (bounded chain): called by onHydrationSettled and by a
  // rejected recovery reload — both are "settled but not hydrated" outcomes.
  // Only the caller's OWN chain is touched: a settle from one lane must never
  // wipe another lane's pending retry (round-16 review P2, now structural —
  // per-lane state makes cross-lane interference impossible).
  const settleAndArm = (sessionId, lane) => {
    const chain = chainFor(lane);
    if (lane.hydrated || !isActive(sessionId, lane)) {
      chain.step = 0;
      clearLaneTimer(lane);
      return;
    }
    if (chain.step >= delays.length) {
      clearLaneTimer(lane);
      return;
    }
    armDelayed(sessionId, lane, chain.step);
  };

  const runReload = (sessionId, lane) => {
    const chain = chainFor(lane);
    chain.inFlight = true;
    // PR #940 round-36 review P2: a stale activation's reload may still be
    // pending when the session is re-activated (beginLaneActivation below
    // resets the chain and starts fresh flights). The obsolete flight must
    // neither clear the current flight's in-flight marker in its settlement
    // nor arm a settle from its dead context — both are guarded by the
    // flight identity.
    const flight = ++chain.flightSeq;
    let rejected = false;
    Promise.resolve()
      .then(() => reload(sessionId))
      .catch(() => { rejected = true; return null; })
      // .finally (not .then) keeps the base guarantee: inFlight resets on
      // every settled outcome, before the settle arm below runs.
      .finally(() => { if (chain.flightSeq === flight) chain.inFlight = false; })
      .then(() => {
        if (!(lane && !lane.hydrated && isActive(sessionId, lane)
          && chain.flightSeq === flight)) {
          return;
        }
        // A rejected reload (PR #940 round-6 review P2: the second
        // load_session issued from a chat:done trigger while the initial
        // hydration read is still awaiting its timeline) used to be swallowed
        // here with no timer re-armed — lane.hydrated stayed false with no
        // further trigger, sessionReady never flipped, and the native session
        // could not send. Settle a failed attempt through the same bounded
        // chain as a settled hydration: retry while the lane is still the
        // active mounted owner, stop once hydrated or exhausted.
        if (rejected) {
          settleAndArm(sessionId, lane);
        }
        // PR #940 round-42 review P2: a chat:done delivered DURING the
        // in-flight reload is retained (onChatDone below), never dropped.
        // The retained completion fires exactly once here, after settlement,
        // when the lane is still cold: a completion is a fresh event
        // trigger, so it restarts the bounded budget (the same step reset a
        // non-coalesced onChatDone would have applied) and reloads
        // immediately. The in-flight reload itself is the very loadSession
        // whose post-settlement awaits (pending inputs, approvals,
        // controls) deliver the completion, so without this retention the
        // dropped done left a cold lane with the whole budget spent and no
        // timer — sending stayed disabled until some unrelated event.
        if (chain.pendingDone) {
          chain.pendingDone = false;
          chain.step = 0;
          clearLaneTimer(lane);
          runReload(sessionId, lane);
        }
      });
  };

  const armDelayed = (sessionId, lane, step) => {
    clearLaneTimer(lane);
    const chain = chainFor(lane);
    const token = ++chain.generation;
    chain.timer = scheduleTimer(() => {
      if (token !== chain.generation) return;
      chain.timer = null;
      if (lane.hydrated || !isActive(sessionId, lane)) return;
      if (chain.inFlight) {
        armDelayed(sessionId, lane, step);
        return;
      }
      chain.step = step + 1;
      runReload(sessionId, lane);
    }, delays[step]);
  };

  return {
    // Call after loadSession has applied (or skipped) the hydration snapshot
    // for a non-aborted hydration result.
    onHydrationSettled(sessionId, lane) {
      settleAndArm(sessionId, lane);
    },
    // Call when the view activates a session (its session-switch edge, before
    // the fresh initial read starts). PR #940 round-36 review P2: recovery
    // state belongs to ONE activation. Leaving a session while a delayed
    // reload of its spent chain was in flight and returning later used to
    // inherit that state: the stale in-flight marker swallowed the completion
    // arriving during the fresh initial read (onChatDone's gate), the
    // obsolete response resolved with no retry, and the fresh read's settle
    // found all three steps spent — no timer, lane still cold, sending
    // disabled with no further event. Reset the budget, kill the previous
    // activation's pending delayed fires, and retire its in-flight reload:
    // its settlement keeps the lane's state untouched (the flight identity
    // guard in runReload).
    beginLaneActivation(lane) {
      const chain = chainFor(lane);
      chain.step = 0;
      chain.generation += 1;
      clearLaneTimer(lane);
      chain.flightSeq += 1;
      chain.inFlight = false;
      // Retention belongs to ONE activation like the rest of the chain: a
      // completion retained by the previous activation must not reload
      // behind the fresh initial read (round-42 review P2).
      chain.pendingDone = false;
    },
    // Call on native chat:done after applyNativeChatEvent has processed it.
    onChatDone(sessionId, lane) {
      const chain = chainFor(lane);
      if (lane.hydrated) {
        // Owner-first (round-16 review P2): a hydrated completion resets only
        // its OWN chain — a hydrated BACKGROUND session's done event
        // previously cleared the armed timer of the cold ACTIVE session
        // unconditionally, leaving it unable to send until some other trigger
        // fired.
        chain.step = 0;
        clearLaneTimer(lane);
        return;
      }
      if (!isActive(sessionId, lane)) return;
      // The in-flight gate is per lane (round-31 review P2): another lane's
      // pending recovery reload must not suppress this lane's chat:done
      // recovery. PR #940 round-42 review P2: a completion arriving while
      // THIS lane's reload is in flight used to be dropped here — the
      // in-flight reload is frequently the very loadSession whose
      // post-settlement awaits (pending inputs, approvals, controls) deliver
      // the completion, so after the third delayed retry the budget was
      // spent, the drop left no timer and no further trigger, and a cold
      // lane could not send. Retain ONE completion for the current
      // activation; the reload's settlement retries it while the lane is
      // still cold (the load's own settle has already reported and cannot
      // see it).
      if (chain.inFlight) {
        chain.pendingDone = true;
        return;
      }
      chain.step = 0;
      clearLaneTimer(lane);
      runReload(sessionId, lane);
    },
    cancel() {
      for (const chain of laneChains.values()) {
        chain.step = 0;
        chain.generation += 1;
        chain.pendingDone = false;
        if (chain.timer === null) continue;
        cancelTimer(chain.timer);
        chain.timer = null;
      }
    },
  };
}
