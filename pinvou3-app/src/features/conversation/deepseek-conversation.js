import { recoveryNotice } from './model-recovery.js';
import {
  countsAsFailedOperation,
  isOperationItemType,
  presentConversationItems,
} from './conversation-model.js';
import { isShellExecutionTool } from '../../shared/shell-tools.mjs';

export function conversationItemsForMode(chatItems = []) {
  const items = Array.isArray(chatItems) ? chatItems : [];
  return items.filter(item => !(item && item.legacyConversationOnly));
}

function stableItemId(item, index) {
  return `deepseek-${item && item.id != null ? item.id : index}`;
}

function toolStatus(item) {
  if (item && item.state === 'running') return 'in_progress';
  if (item && (item.success === false || item.state === 'failed')) return 'failed';
  if (item && (item.state === 'done' || item.success === true)) return 'completed';
  return 'pending';
}

function projectItem(item, index, copyOptions) {
  const id = stableItemId(item, index);
  if (item.type === 'assistant') {
    return {
      id,
      type: 'agent_message',
      text: item.text || '',
      copyOptions,
      status: item.streaming ? 'in_progress' : 'completed',
      legacyItem: item,
    };
  }
  if (item.type === 'reasoning') {
    return {
      id,
      type: 'reasoning',
      text: item.text || '',
      status: item.streaming ? 'in_progress' : 'completed',
      startedAt: item.startedAt,
      completedAt: item.completedAt,
      legacyItem: item,
    };
  }
  if (item.type === 'tool') {
    const status = toolStatus(item);
    const shell = isShellExecutionTool(item.name);
    return {
      id,
      type: shell ? 'command_execution' : 'tool',
      status,
      tool: {
        name: item.name || '',
        title: item.name || '工具',
        kind: shell ? 'execute' : 'tool',
        rawInput: item.args,
        rawOutput: item.output,
        content: item.output,
        status,
      },
      legacyItem: item,
    };
  }

  const semanticType = {
    plan_card: 'plan',
    plan_stuck: 'plan',
    careful_blocked: 'permission',
    user_input: 'user_input',
    artifact_card: 'artifact',
    memory_notice: 'memory',
    memory_candidate: 'memory',
    system: 'system_notice',
  }[item.type] || 'extension';

  return {
    id,
    type: semanticType,
    extensionType: item.type,
    status: item.resolved === false ? 'waiting' : 'completed',
    legacyItem: item,
  };
}

function emptyTurn(id) {
  return {
    id,
    userItem: null,
    userText: '',
    items: [],
    presentation: [],
    permissions: [],
    waitingPermission: false,
    waitingInput: false,
    usage: null,
    status: 'completed',
    error: null,
    startedAt: null,
    completedAt: null,
    lifecycleKnown: false,
    operationCount: 0,
    failedOperationCount: 0,
  };
}

function normalizeTurnStatus(status, completed) {
  const normalized = String(status || '').toLowerCase();
  if (normalized === 'completed') return 'Completed';
  if (['failed', 'send_error', 'refused'].includes(normalized)) return 'Failed';
  if (['interrupted', 'cancelled', 'canceled'].includes(normalized)) return 'Interrupted';
  if (normalized === 'limitreached' || normalized === 'limit_reached') return 'LimitReached';
  return completed ? String(status || 'Completed') : 'incomplete';
}

function timelineUsage(usage) {
  if (!usage || typeof usage !== 'object') return null;
  return {
    inputTokens: Number(usage.input_tokens || 0),
    outputTokens: Number(usage.output_tokens || 0),
  };
}

// Exported for the sibling subagent transcript adapter
// (subagent-conversation.mjs) so every lane shares one gate / redaction /
// trilingual copy implementation instead of reimplementing it.
export function timelineUserError(event, options = {}) {
  const existing = event && (event.user_error || event.userError);
  if (existing && typeof existing === 'object') return existing;
  const error = event && event.error;
  const helper = globalThis.PinvouModelServiceErrors;
  if (!error || !helper || typeof helper.build !== 'function') return null;
  if (typeof helper.isModelServiceError === 'function' && !helper.isModelServiceError(error)) return null;
  const providerLabel = typeof helper.providerLabelFromState === 'function'
    ? helper.providerLabelFromState(options.modelServiceState, options.language)
    : '';
  return helper.build(error, {
    language: options.language,
    providerLabel,
  });
}

/// A timeline's bare error feeds the red-text fallback display: the
/// authoritative replay / historical sessions may carry gateway or raw
/// provider bodies that the gate did not take over (no user_error card),
/// so they must be redacted before display - classification may miss,
/// credentials must not. userError cards go through build(), which
/// redacts on its own; provider-signal extraction (e.g. api.deepseek.com
/// in a URL) runs inside build() on the original text and is unaffected.
export function timelineDisplayError(error, options = {}) {
  if (!error) return error || null;
  const helper = globalThis.PinvouModelServiceErrors;
  if (!helper || typeof helper.redactTechnicalDetail !== 'function') return error;
  return helper.redactTechnicalDetail(String(error), options.language);
}

/**
 * timing_events.jsonl 是 DeepSeek 回合生命周期的事实源。这里把
 * user_start / assistant_done 配成只读 Turn 元数据，不改写消息历史。
 * Exported for tests (deepseek_conversation_timeline.test.mjs) — no runtime
 * consumer outside this module.
 */
function applyInterruptedRecoveryNotice(record, event, options) {
  if (!event || record.status !== 'Interrupted' || record.modelRecovery?.state !== 'interrupted' || !record.userError) return;
  const message = recoveryNotice(record.modelRecovery, options.language);
  record.userError = { ...record.userError, kind: 'rate_limit' };
  if (message) {
    record.userError.message = message;
    record.userError.recoveryOperationId = record.modelRecovery.operation_id;
  }
}

export function pairDeepSeekTimeline(events = [], options = {}) {
  const ordered = [...events]
    .filter(event => event && event.turn_id && ['user_start', 'assistant_done', 'model_recovery'].includes(event.event))
    .sort((left, right) => Number(left.timestamp || 0) - Number(right.timestamp || 0));
  const records = [];
  const byId = new Map();
  const completionEvents = new Map();
  for (const event of ordered) {
    const id = String(event.turn_id);
    let record = byId.get(id);
    if (!record) {
      record = {
        id,
        turnIndex: Number.isSafeInteger(event.ui_turn_index) ? event.ui_turn_index : null,
        startedAt: null,
        completedAt: null,
        status: 'incomplete',
        rawStatus: '',
        error: null,
        userError: null,
        usage: null,
      };
      byId.set(id, record);
      records.push(record);
    }
    if (event.event === 'model_recovery') {
      const receipt = event.model_recovery;
      // Prefer the non-waiting terminal receipt over a trailing lagging/replayed
      // waiting row on the same outer turn so Interrupted terminals keep their
      // rate_limit recoveryOperationId and attempt wording.
      const foregroundReceipt = receipt && (receipt.agent_id == null || receipt.agent_id === '');
      if (foregroundReceipt && (!record.modelRecovery || receipt.state !== 'waiting' || record.modelRecovery.state === 'waiting')) {
        record.modelRecovery = receipt;
      }
      continue;
    }
    if (event.event === 'user_start') {
      record.startedAt = Number(event.timestamp || 0) || event.ts || null;
      if (Number.isSafeInteger(event.ui_turn_index)) record.turnIndex = event.ui_turn_index;
    } else {
      record.completedAt = Number(event.timestamp || 0) || event.ts || null;
      record.rawStatus = String(event.status || '');
      record.status = normalizeTurnStatus(event.status, true);
      record.error = timelineDisplayError(event.error, options);
      record.userError = timelineUserError(event, options);
      completionEvents.set(id, event);
      record.usage = timelineUsage(event.usage);
    }
  }
  // Recovery rows can sort after the terminal event on late persistence or
  // same-timestamp ties; decorate once from the full receipt set.
  for (const record of records) {
    applyInterruptedRecoveryNotice(record, completionEvents.get(record.id), options);
  }
  // send_error 发生在消息被 engine 接纳之前，不对应可见的用户 Turn。
  return records.filter(record => record.startedAt && record.rawStatus.toLowerCase() !== 'send_error');
}

// Attach timing-record lifecycles to the projected turns. Kept standalone so
// the projection itself stays under the cognitive-complexity budget.
//   - Primary pairing matches record.turnIndex against admitted user turns
//     (steered mid-turn injections are excluded upstream: they logged no
//     user_start of their own and must not consume a record). While the
//     session is busy, a record without a terminal is merely in flight — skip
//     it AND consume it so the trailing fallback cannot re-attach it (live
//     repro: a steered continuation badged the admitted turn "interrupted"
//     although its own response segment had already finished).
//   - The trailing fallback pairs leftovers positionally; with more records
//     than turns the surplus is record noise (a parked-steer resume
//     continuation whose assistant_done attached to the original turn id), so
//     prefer records that actually carry a terminal.
function assignTimelineRecord(target, record) {
  Object.assign(target, {
    status: record.status,
    error: record.error,
    userError: record.userError,
    startedAt: record.startedAt,
    completedAt: record.completedAt,
    usage: record.usage,
    lifecycleKnown: true,
  });
}

// A persisted send_error turn has a user_start and an assistant_done with
// status send_error. pairDeepSeekTimeline drops its record, so when user
// bubbles include that rejected prompt 1:1, positional fallback would shift
// the preceding Failed turn onto the rejected prompt. Align by the full
// user_start sequence when counts and send_error presence match 1:1.
function alignSendErrorTimelineRecords(userTurns, timeline, timelineEvents, assigned) {
  const events = Array.isArray(timelineEvents) ? timelineEvents : [];
  const sendErrorTurnIds = new Set(events
    .filter(event => event?.event === 'assistant_done' && String(event.status || '').toLowerCase() === 'send_error' && event.turn_id)
    .map(event => String(event.turn_id)));
  if (sendErrorTurnIds.size === 0) return;
  const orderedStartIds = [];
  for (const event of events
    .filter(event => event?.event === 'user_start' && event.turn_id)
    .sort((left, right) => Number(left.timestamp || 0) - Number(right.timestamp || 0))) {
    const id = String(event.turn_id);
    if (!orderedStartIds.includes(id)) orderedStartIds.push(id);
  }
  if (orderedStartIds.length !== userTurns.length) return;
  for (const record of timeline) {
    if (assigned.has(record.id) || sendErrorTurnIds.has(record.id)) continue;
    const userStartIndex = orderedStartIds.indexOf(record.id);
    if (userStartIndex < 0) continue;
    const target = userTurns[userStartIndex];
    if (!target || target.lifecycleKnown) continue;
    assignTimelineRecord(target, record);
    assigned.add(record.id);
  }
}

function assignDeepSeekTimelines(userTurns, timelineEvents, busy, options) {
  const timeline = pairDeepSeekTimeline(timelineEvents, options);
  const assigned = new Set();
  for (const record of timeline) {
    if (!Number.isSafeInteger(record.turnIndex) || !userTurns[record.turnIndex]) continue;
    if (busy && record.status === 'incomplete') {
      assigned.add(record.id);
      continue;
    }
    assignTimelineRecord(userTurns[record.turnIndex], record);
    assigned.add(record.id);
  }
  alignSendErrorTimelineRecords(userTurns, timeline, timelineEvents, assigned);
  const unassignedRecords = timeline.filter(record => !assigned.has(record.id));
  const unassignedTurns = userTurns.filter(turn => !turn.lifecycleKnown);
  const trailingSource = unassignedRecords.length > unassignedTurns.length
    ? unassignedRecords.filter(record => record.status !== 'incomplete')
    : unassignedRecords;
  const trailingPairCount = Math.min(trailingSource.length, unassignedTurns.length);
  if (trailingPairCount <= 0) return;
  const trailingRecords = trailingSource.slice(-trailingPairCount);
  const trailingTurns = unassignedTurns.slice(-trailingPairCount);
  trailingRecords.forEach((record, index) => {
    assignTimelineRecord(trailingTurns[index], record);
  });
}

// A steered turn belongs to the same engine turn as the admitted message
// before it (it consumed no timing record of its own). That engine turn's
// terminal arrives on the admitted turn's record — but visually the task
// ended at the run's TAIL (the last steered continuation), and only the tail
// should carry the badge (live feedback: stamping every turn before an
// insertion point duplicated the terminal down the whole run). While busy,
// a typed card on a settled head keeps its existing placement.
function transferSteeredRunTerminals(turns, busy) {
  const visibleRecoveryIds = new Map();
  let start = 0;
  while (start < turns.length) {
    let end = start;
    while (end + 1 < turns.length
      && turns[end + 1].userItem
      && turns[end + 1].userItem.steeredMidTurn) end += 1;
    if (end > start) {
      const head = turns[start];
      const tail = turns[end];
      if (head.lifecycleKnown && head.completedAt) {
        const recoveryId = head.userError?.recoveryOperationId;
        if (recoveryId) {
          for (let index = start; index <= end; index += 1) {
            visibleRecoveryIds.set(turns[index], recoveryId);
          }
        }
        if (!busy) {
          tail.status = head.status;
          tail.error = head.error;
          tail.userError = head.userError;
          tail.startedAt = head.startedAt;
          tail.completedAt = head.completedAt;
          tail.usage = head.usage;
          tail.lifecycleKnown = true;
          for (let clear = start; clear < end; clear += 1) {
            turns[clear].status = 'completed';
            turns[clear].error = null;
            turns[clear].userError = null;
            turns[clear].completedAt = null;
            turns[clear].usage = null;
            turns[clear].lifecycleKnown = false;
          }
        }
      }
    }
    start = end + 1;
  }
  return visibleRecoveryIds;
}

/**
 * 是否构成一个可计序号的用户 turn。Rust 侧 fork/rewind 用底座
 * `user_turn_prompt_indices`（Editable 分类）计 turn：纯图片（无文本块）的
 * user message 不占序号。前端入口表（分叉/回退）必须用同一口径跳过这类
 * turn，否则序号错位——轻则多报一轮的拒绝错误，重则把「从此轮分叉」静默
 * 变成全量分支（把后续 turn 也带进新分支）。
 *
 * 压缩摘要头 turn 同样不占序号：以摘要头首句开头的 user 消息要么是会话内
 * 压缩的 stamped 载体（底座两个 era 口径下都是 runtime-owned，永不计入），
 * 要么是用户粘贴的摘要头（pre-provenance 历史的宽松口径读作已保存摘要，
 * 也不计入）。历史重放已把 stamped 载体还原成系统提示、不再产生 userItem
 * （bridge-shared-helpers.js 的 rerenderFromMessagesCore）；这里的标记判定
 * 守的是仍会以 userItem 出现的形态——用户粘贴的摘要头、无出处戳的旧版裸
 * 载体，以及未经重放的 chatItems——否则这类会话的 fork/回退序号整体 +1。
 * 标记字面量镜像自底座 `CodeWhale/crates/tui/src/history_recognition.rs`
 * COMPACTION_SUMMARY_MARKER / LEGACY_COMPACTION_SUMMARY_MARKER（未从底座
 * 根导出）。已知残留：post-provenance 历史（会话内压缩过）里用户再粘贴
 * 摘要头时，底座 era 口径会计入而前端跳过——该场景罕见，根治是把序号由
 * 后端下发（见 forkTurnEntries.js 注释）。
 *
 * 反向形态（后端计入而投影层无 turn）由 bridge 层的
 * runtimeContextUpdatesBefore 计数闭合：引擎 <context_update> 运行时消息
 * （pinned 上下文漂移）按底座 Editable 分类计入 era 列表，投影层不产生
 * turn——bridge 在投递/重放两路把计数随下一个用户气泡下发，入口表在此
 * 之上并入序号（forkTurnEntries.js / checkpoints.js）。
 *
 * 对齐细节：镜像底座 Editable 分类——不 trim。纯空白文本在底座是真实
 * Editable turn（无 trim），前端旧实现 trim 后跳过会让序号与后端错位
 * （外部写入/导入的记录可能携带）；标记匹配同样在未 trim 文本上做
 * startsWith，与底座 `has_compaction_summary_header` 一致。
 */
const COMPACTION_SUMMARY_MARKERS = [
  'Another language model started to solve this problem',
  'Conversation Summary (Auto-Generated)',
];

export function turnHasUserText(turn) {
  const text = String((turn && turn.userItem && turn.userItem.text) || '');
  if (!text) return false;
  return COMPACTION_SUMMARY_MARKERS.every(marker => !text.startsWith(marker));
}

/**
 * DeepSeek-TUI 仍以原 chatItems / SavedSession 为事实源；这里只做只读投影，
 * 不改变底座消息、工具、记忆、产物或计划卡的存储格式。
 */
export function projectDeepSeekConversation({
  chatItems = [],
  busy = false,
  thinking = null,
  tokens = null,
  sessionId = null,
  timelineEvents = [],
  allowScheduledTaskDraft = false,
  language = 'zh-Hans',
  modelServiceState = null,
} = {}) {
  const turns = [];
  const userTurns = [];
  let current = null;

  function ensureTurn(index) {
    if (!current) {
      current = emptyTurn(`deepseek-${sessionId || 'session'}-preamble-${index}`);
      turns.push(current);
    }
    return current;
  }

  for (let index = 0; index < chatItems.length; index += 1) {
    const item = chatItems[index];
    if (!item) continue;
    if (item.type === 'user') {
      current = emptyTurn(`deepseek-${sessionId || 'session'}-turn-${item.id == null ? index : item.id}`);
      current.userItem = item;
      current.userText = String(item.text || '');
      turns.push(current);
      // A steered mid-turn injection is NOT a turn admission: it has no
      // user_start timing record of its own, so it must not consume one —
      // otherwise the record lands on the wrong turn (a natural queue showed
      // a phantom "interrupted" badge) and the admitted turn loses its
      // lifecycle. It still renders as its own visual turn.
      if (!item.steeredMidTurn) userTurns.push(current);
      continue;
    }
    ensureTurn(index).items.push(projectItem(item, index, { allowScheduledTaskDraft }));
  }

  for (const turn of turns) {
    const operations = turn.items.filter(item => isOperationItemType(item.type));
    turn.operationCount = operations.length;
    turn.failedOperationCount = operations.filter(countsAsFailedOperation).length;
    turn.waitingPermission = turn.items.some(item => (
      item.type === 'permission'
      && item.legacyItem
      && item.legacyItem.resolved === false
    ));
    turn.waitingInput = turn.items.some(item => (
      item.type === 'user_input'
      && item.legacyItem
      && item.legacyItem.resolved === false
    ));
  }

  assignDeepSeekTimelines(userTurns, timelineEvents, busy, { language, modelServiceState });
  const steeredRunRecoveryIds = transferSteeredRunTerminals(turns, busy);

  const activeTurn = turns[turns.length - 1];
  if (activeTurn && busy) {
    activeTurn.status = 'running';
    activeTurn.startedAt = thinking && thinking.startedAt || Date.now();
    activeTurn.completedAt = null;
    activeTurn.error = null;
    // Cleared in lockstep with error: when a turn re-runs, a leftover
    // userError card would show the previous turn's "has stopped" wording
    // while the turn claims to be running - self-contradictory.
    activeTurn.userError = null;
    activeTurn.lifecycleKnown = true;
    activeTurn.activityToolName = thinking && thinking.phase === 'tool' && thinking.toolName
      ? thinking.toolName
      : null;
  }
  if (activeTurn && busy && tokens && tokens.max > 0) {
    activeTurn.usage = {
      used: Number(tokens.input || 0),
      size: Number(tokens.max || 0),
    };
  }

  for (const turn of turns) {
    // A typed terminal card replaces its engine turn's foreground notice.
    // A later turn can reuse the same operation ID.
    const renderedRecoveryId = turn.userError?.recoveryOperationId ?? steeredRunRecoveryIds.get(turn);
    const visibleItems = renderedRecoveryId
      ? turn.items.filter(item => {
        const receipt = item.legacyItem?.modelRecovery;
        return receipt?.state !== 'interrupted'
          || receipt.agent_id
          || receipt.operation_id !== renderedRecoveryId;
      })
      : turn.items;
    turn.presentation = presentConversationItems(visibleItems);
  }

  return {
    turns,
  };
}
