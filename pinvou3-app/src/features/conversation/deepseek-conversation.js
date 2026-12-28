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

function claimProjectionId(base, usedIds) {
  if (!usedIds) return base;
  let candidate = base;
  let suffix = 2;
  while (usedIds.has(candidate)) {
    candidate = `${base}-${suffix}`;
    suffix += 1;
  }
  usedIds.add(candidate);
  return candidate;
}

function projectItem(item, index, copyOptions, usedIds) {
  const id = claimProjectionId(stableItemId(item, index), usedIds);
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
    modelServiceState: options.modelServiceState,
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

// eslint-disable-next-line sonarjs/cognitive-complexity -- legacy view/state aggregator; splitting needs a dedicated design (complexity measured on the merged port, not a regression introduced by this branch)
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
        // 有意放宽到 isInteger(比 isSafeInteger 接受面更宽):转发层标记非
        // 安全整数也不丢弃记录;真正用于数组下标前,pairedTurnIndex 会再用
        // Number.isSafeInteger 复检(下方),消费面始终安全——原注释把收窄/
        // 放宽方向写反了,现按实际语义更正(round-8 审)。
        // eslint-disable-next-line unicorn/prefer-number-is-safe-integer -- acceptance here is deliberately wider (isInteger); the consumer re-guards with isSafeInteger before any indexing (see pairedTurnIndex)
          turnIndex: Number.isInteger(event.ui_turn_index) ? event.ui_turn_index : null,
        startedAt: null,
        completedAt: null,
        status: 'incomplete',
        rawStatus: '',
        error: null,
        userError: null,
        usage: null,
        liveTurn: false,
        messageIndex: null,
        anchorPendingReplacement: false,
      };
      byId.set(id, record);
      records.push(record);
    }
    if (event.event === 'model_recovery') {
      const receipt = event.model_recovery;
      if (receipt && !receipt.agent_id) record.modelRecovery = receipt;
      continue;
    }
    if (event.event === 'user_start') {
      record.startedAt = Number(event.timestamp || 0) || event.ts || null;
      // eslint-disable-next-line unicorn/prefer-number-is-safe-integer -- same acceptance criteria as the turnIndex mapping above
      if (Number.isInteger(event.ui_turn_index)) record.turnIndex = event.ui_turn_index;
      // Rust 读取接口在引擎 turn 仍在飞时打的传输层标记:无终态 ≠ 已中断。
      // 重载后的客户端 / 未亲见 turn 开始的查看方 busy=false,没有这个标记
      // 就会把在飞轮次误渲染成「已中断」徽章(2026-11-23 实证:浏览器后台
      // 标签被卸载,回前台重载后假中断,turn 实际还在跑)。
      // 单调置位：迟到的重复 user_start 行（同键稳定排序靠后）不得抹掉
      // 已成立的在飞标记——与下方 messageIndex/anchorPendingReplacement
      // 的防迟到口径一致（round-10 审）。
      if (event.live === true) record.liveTurn = true;
      // 随 live 标记一起下发的锚点:本轮用户消息在会话记录里的下标,与用户
      // 气泡的 messageIndex、附件账本的 message_index 是同一个键。Rust 侧是
      // u64,负数只会来自畸形输入——按没有锚点处理,否则下界匹配会命中第一条
      // 带下标的气泡。已在 assistant_done 采纳过持久化锚点的记录不回退:
      // 事件按时间戳排序,迟到写入的 user_start(落盘晚于 done)不得抹掉
      // 已成立的锚点。
      if (record.messageIndex == null) {
        record.messageIndex = Number.isSafeInteger(event.message_index) && event.message_index >= 0
          ? event.message_index
          : null;
      }
      // 编辑重发的「待替换」标志:锚点指向被替换的旧消息,替换内容尚未落盘
      // (登记→快照保存窗口)。置位期间冷加载读取方的内容快照仍是旧问题,
      // 锚点/位置配对都会把旧问答套上新轮次的 running 状态——配对在下方
      // assign 阶段被禁用,替换落盘后(Rust 在提交发布处清除标志)恢复。
      // 只增不减(2026-11-28 review 低):事件按时间戳排序,时钟回拨时同一
      // 轮的失败终态行(带持久化标志)先于不带该键的开始行到达,此前的赋值
      // 会把已读到的正向标记清掉,记录经终态锚点把失败/错误/完成时间套到
      // 旧问答上。开始行读取面只在在飞 live 行携带该键,对已收口记录不可能
      // 合法地证伪终态行已证实的状态。
      if (event.anchor_pending_replacement === true) record.anchorPendingReplacement = true;
    } else {
      record.completedAt = Number(event.timestamp || 0) || event.ts || null;
      record.rawStatus = String(event.status || '');
      record.status = normalizeTurnStatus(event.status, true);
      record.error = timelineDisplayError(event.error, options);
      record.userError = timelineUserError(event, options);
      completionEvents.set(id, event);
      record.usage = timelineUsage(event.usage);
      // 终态行持久化的锚点(2026-11-26 review 指控 1):live 行的锚点是传输层
      // 标记,终态一到就消失;Rust 侧现在把绑定过的下标写进 assistant_done,
      // 已收口记录——包括被编辑重发替换的旧尝试——重载后仍按锚点精确配对,
      // 不再跌进尾部对齐把历史徽章整体错位。live 行已带同值时以它为准。
      if (record.messageIndex == null) {
        record.messageIndex = Number.isSafeInteger(event.message_index) && event.message_index >= 0
          ? event.message_index
          : null;
      }
      // 终态行持久化的「待替换」标志(2026-11-27 review P2:重开会话把未保存
      // 编辑的失败归到旧问答):收口时标志仍在,说明替换从未被确认保存——该
      // 记录的锚点指向的槽位仍是旧问答。开始记录此时已收口、不再是 live 行,
      // 其读取行不带该键(Rust 解析丢弃 user_start 行的磁盘键,注册表推导只
      // 作用于在飞 live 行),只从开始记录读取会漏掉失败终态上的信号,冷打开
      // 把失败/错误/完成时间经锚点套到旧问答上。只增不减:事件按时间戳排序,
      // 迟到写入的开始行不得抹掉终态已证实的待替换状态。
      if (event.anchor_pending_replacement === true) {
        record.anchorPendingReplacement = true;
      }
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

// Where a record's own turn sits in `userTurns`, or -1 when the record does
// not name one. The frontend-synthesized `ui_turn_index` (the sender's bridge
// stamps it on turns it witnessed) wins. A record without a usable one falls
// back to its transport anchor — the transcript message index Rust sends on
// the read surface, the same key the user bubbles carry as `messageIndex`
// (today only live records carry one). It is what makes a reloaded viewer
// work: it has no indexes at all, and the timeline can hold more records than
// visible turns (an edit-resend, a retry or a rewind all leave stale pairs
// behind), which is exactly where the positional fallback below would drop
// the live record as surplus.
//
// The anchor is a lower bound, not an exact position: the sender binds the
// transcript length it sees BEFORE the send, and the engine may append
// runtime-owned user-role messages ahead of the user message (a shell
// completion flush, a `<context_update>`, the Operate contract ahead of a
// session's first Operate turn); they are persisted but never projected, so
// the user bubble lands at anchor + k. The first bubble at or past the
// anchor is the turn's own — the sender's optimistic bubble sits exactly on
// it, a reloaded transcript k slots later. An anchor past every loaded
// bubble means the live message is not in the transcript snapshot yet (the
// transcript is read before the timeline): nothing to pair here.
function indexedTurnIndex(record, userTurns) {
  return Number.isSafeInteger(record.turnIndex) && userTurns[record.turnIndex]
    ? record.turnIndex
    : -1;
}

// userTurns' userItem.messageIndex is non-decreasing by construction (every
// user message is appended after the previous one), so the anchor lookup can
// binary-search instead of a per-record linear scan (a several-hundred-turn
// session used to pay an O(records × turns) scan per streaming projection).
// One pass per projection verifies that ordering assumption; a foreign
// ordering falls back to the linear scan. Anchors without a messageIndex
// (remote-turn user echo, card-action pushUserEcho) land as NaN: the binary
// search treats NaN as "less than every query" and returns -1 where the
// linear fallback still pairs, so any NaN anchor must also disable the fast
// path (round-4 m-8).
function buildUserTurnAnchors(userTurns) {
  // The loop below assigns every index in order, so a plain literal grows to
  // the same shape as the pre-allocated form.
  const anchors = [];
  let sorted = true;
  let previous = -Infinity;
  for (let i = 0; i < userTurns.length; i += 1) {
    const userItem = userTurns[i] && userTurns[i].userItem;
    const messageIndex = userItem && Number.isSafeInteger(userItem.messageIndex)
      ? userItem.messageIndex
      : NaN;
    anchors[i] = messageIndex;
    if (Number.isSafeInteger(messageIndex)) {
      if (messageIndex < previous) sorted = false;
      previous = messageIndex;
    } else {
      sorted = false;
    }
  }
  return { anchors, sorted };
}

function firstTurnAtOrPastAnchor(anchors, messageIndex) {
  let low = 0;
  let high = anchors.length;
  while (low < high) {
    const mid = (low + high) >> 1;
    const anchor = anchors[mid];
    if (Number.isSafeInteger(anchor) && anchor >= messageIndex) {
      high = mid;
    } else {
      low = mid + 1;
    }
  }
  return low < anchors.length ? low : -1;
}

function pairedTurnIndex(record, userTurns, turnAnchors) {
  const indexed = indexedTurnIndex(record, userTurns);
  if (indexed >= 0) {
    return indexed;
  }
  if (Number.isSafeInteger(record.messageIndex)) {
    if (turnAnchors && turnAnchors.sorted) {
      return firstTurnAtOrPastAnchor(turnAnchors.anchors, record.messageIndex);
    }
    return userTurns.findIndex(turn => (
      turn.userItem
      && Number.isSafeInteger(turn.userItem.messageIndex)
      && turn.userItem.messageIndex >= record.messageIndex
    ));
  }
  return -1;
}

// A turn whose record is open and still in flight: running, with the record's
// real start time and no terminal. Whatever an earlier record left on the
// same turn (an edit-resend re-stamps the same index) must not survive as a
// stale completion, error or usage under a running badge.
function markTurnRunning(turn, record) {
  Object.assign(turn, {
    status: 'running',
    startedAt: record.startedAt,
    completedAt: null,
    error: null,
    userError: null,
    usage: null,
    lifecycleKnown: true,
  });
}

// Attach timing-record lifecycles to the projected turns. Kept standalone so
// the projection itself stays under the cognitive-complexity budget.
//   - Primary pairing puts a record on its own turn (`pairedTurnIndex`: the
//     frontend-synthesized index, else the record's message-index anchor).
//     Steered mid-turn injections are excluded upstream: they logged no
//     user_start of their own and must not consume a record. While the session
//     is busy — or the record carries the authoritative live flag (Rust marks
//     the open user_start while the engine turn is still running) — a record
//     without a terminal is merely in flight: skip the terminal assignment AND
//     consume it so the trailing fallback cannot re-attach it (live repro: a
//     steered continuation badged the admitted turn "interrupted" although its
//     own response segment had already finished). For a non-busy viewer (web
//     page reloaded mid-turn, or the message was sent from another client)
//     there is no busy override, so the live turn is explicitly rendered
//     running — never as the interrupted orphan badge.
//   - An anchor-matched live turn is never offered to the positional fallback
//     a second time. While busy the claimed turn keeps `lifecycleKnown: false`
//     (the busy override owns its status), so it is tracked separately:
//     `unassignedTurns` alone would hand it to the fallback, and with
//     unindexed closed rows present the tail-aligned pairing would shift every
//     history badge one turn late (a viewer that reloaded mid-turn and then
//     turned busy). An INDEX-matched open row deliberately keeps the
//     long-standing behavior — see the claim site below.
//   - The trailing fallback pairs leftovers positionally; with more records
//     than turns the surplus is record noise (a parked-steer resume
//     continuation whose assistant_done attached to the original turn id), so
//     prefer records that actually carry a terminal — unless a live row is
//     in the pool, which pairs running ahead of closed leftovers.
// eslint-disable-next-line sonarjs/cognitive-complexity -- legacy view/state aggregator; splitting needs a dedicated design (complexity measured on the merged port, not a regression introduced by this branch)
function assignDeepSeekTimelines(userTurns, timelineEvents, busy, options) {
  const timeline = pairDeepSeekTimeline(timelineEvents, options);
  // 恢复的忙碌(从后端 pending 状态还原的 lane.busy)不是发送方自己的通道:
  // 它的内容快照仍来自磁盘,编辑重发的「待替换」记录若照常走 busy 通道,
  // 会绕过非 busy 冷加载已有的跳过保护,把旧问答套上新轮次的身份
  // (2026-11-26 review 指控冷读窗口 b)。发送方自己的通道(乐观气泡已替换
  // 该槽位内容)不受影响——调用方以 restoredBusy 区分两种忙碌。
  const pendingReplacementGated = !busy || options.restoredBusy === true;
  const assigned = new Set();
  const claimedTurns = new Set();
  // 锚点(持久化 message_index)在主配对命中的最大 Turn 下标:锚定主张落在
  // 未认领池之外(更靠后的槽位)时,池内多出的记录按「紧邻其替换者的被替换
  // 尝试」取 surplus(见下方 surplusAtTail,2026-11-26 review 指控混合历史 a)。
  let anchoredClaimMaxTurn = -1;
  // 池外带锚且已收口的主张(2026-11-28 review 指控 4):冗余沉向是否可证由此
  // 判定(见下方 surplusAtTail 取向处)。
  let anchoredClosedClaimMaxTurn = -1;
  const turnAnchors = buildUserTurnAnchors(userTurns);
  for (const record of timeline) {
    // 编辑重发的「待替换」记录(2026-11-26 review 指控 2):锚点指向的位置在
    // 读取方的内容快照里仍是旧问题——非 busy 的冷加载按锚点命中旧问答后会把
    // 它套上新轮次的 running 状态。置位期间不参与主配对,也不进位置回退
    // (见下方 provablyUnplaceable);替换落盘后 Rust 在提交发布处清除标志,
    // 下一次读取恢复配对。busy 通道不受影响:发送方的乐观气泡本来就替换了
    // 该槽位的内容;恢复的忙碌(非发送方通道)同样跳过(见 pendingReplacementGated)。
    if (record.anchorPendingReplacement && pendingReplacementGated) continue;
    const turnIndex = pairedTurnIndex(record, userTurns, turnAnchors);
    if (turnIndex < 0) continue;
    // 锚点命中的主张(非 ui_turn_index 通道)记录最大落点,供回退池判向;
    // 已收口主张另记(冗余沉向判定,见下方 surplusAtTail)。
    if (indexedTurnIndex(record, userTurns) < 0 && Number.isSafeInteger(record.messageIndex)) {
      if (turnIndex > anchoredClaimMaxTurn) anchoredClaimMaxTurn = turnIndex;
      if (record.status !== 'incomplete' && turnIndex > anchoredClosedClaimMaxTurn) {
        anchoredClosedClaimMaxTurn = turnIndex;
      }
    }
    if (record.status === 'incomplete' && (busy || record.liveTurn)) {
      if (busy && options.restoredBusy !== true) {
        // The busy override owns this turn's status and the turn stays
        // lifecycleKnown:false (an in-flight run head renders no badge). A
        // terminal an older record left on the same slot — a retry re-stamps
        // the index — must not outlive the claim: back to the no-evidence
        // default, carrying only the in-flight record's id.
        Object.assign(userTurns[turnIndex], {
          status: 'completed',
          startedAt: null,
          completedAt: null,
          error: null,
          userError: null,
          usage: null,
            lifecycleKnown: false,
        });
        // Only a row that was found through its ANCHOR takes the turn out of
        // the positional pool. An indexed open row is the bridge's own, and
        // its slot may carry a previous attempt's unindexed closed record
        // right in front of it (a retry / edit-resend: the authoritative
        // re-read at chat:done strips indexes). With the active slot out of
        // the pool that stale record passes for surplus history and shifts
        // every badge one turn EARLY; inside the pool the active slot absorbs
        // exactly its own previous attempt. Telling that record apart from
        // real history needs the superseded attempt's identity, not position.
        if (record.liveTurn && indexedTurnIndex(record, userTurns) < 0) {
          claimedTurns.add(turnIndex);
        }
      } else if (record.liveTurn) {
        // Fresh viewer of a live engine turn — or a restored-busy viewer
        // (2026-11-27 review 指控 3:恢复的忙碌不是发送方通道,其内容快照
        // 仍是替换前的问题,下面的尾部 running 改写对它关闭):no busy
        // override will set the status, so mark it running with the real
        // start time. lifecycleKnown keeps this turn out of the trailing
        // fallback pairing. Only records carrying the transport live flag
        // self-certify as running: a non-live open row under restoredBusy
        // may be a dead/crashed turn and must not spin forever.
        markTurnRunning(userTurns[turnIndex], record);
      }
      assigned.add(record.id);
      continue;
    }
    Object.assign(userTurns[turnIndex], {
      status: record.status,
      error: record.error,
      userError: record.userError,
      startedAt: record.startedAt,
      completedAt: record.completedAt,
      usage: record.usage,
      lifecycleKnown: true,
    });
    assigned.add(record.id);
  }
  // An anchored live record that named no loaded turn is not a leftover
  // either: its message is simply not in the transcript snapshot yet. Its
  // identity is known, so proximity says nothing about it — paired by
  // position it would badge the previous turn running whenever records do
  // not outnumber turns, and push that turn's own closed record one slot up.
  // That reading is only sound when every bubble carries its transcript
  // slot: a bubble without one (the engine's chat:user_message echo) hides
  // the live turn from the anchor, and the record must keep falling through
  // to the positional rules as it always did.
  const slotsKnown = userTurns.every(
    // 与 buildUserTurnAnchors/线性回退的同款守卫一致：userItem 为空（构造
    // 期未挂上的中间态）按「槽位未知」处理，不读 undefined 的属性。
    turn => turn.userItem && Number.isSafeInteger(turn.userItem.messageIndex),
  );
  const lastSlotIndex = slotsKnown && userTurns.length
    ? userTurns[userTurns.length - 1].userItem.messageIndex
    : null;
  // 可证明异轮的记录退出位置回退(2026-11-26 review 指控混合历史 b):
  //   - 待替换记录的内容不在读取方快照里,位置配对同样不可信——无论气泡是否
  //     都带下标,位置落点都会命中旧问答(编辑重发的锚点=被替换条目下标,旧问答
  //     就在那儿)。下一读替换落盘后标志清除,恢复既有规则。
  //   - 带明确锚点却没有任何落点的记录(锚点越过快照最后一个槽位):其消息
  //     可证明不在本快照里。live 行是「消息尚未写进读取方快照」(读取在写入
  //     之前);终态行则是「轮次被截去」——回退把截去轮次的终态保存在盘上,
  //     位置落点只会砸中保留下来的旧轮次。两类都不许进池;锚点在范围内的
  //     记录在主配对已被下界匹配收走,不会出现在这里。无 live 标记的开行
  //     不在此列(读取面从不给 user_start 行锚点,该形状只能来自畸形输入,
  //     保持既有位置行为)。
  const provablyUnplaceable = record => (record.anchorPendingReplacement
    || (slotsKnown
      && Number.isSafeInteger(record.messageIndex)
      && record.messageIndex > lastSlotIndex
      && (record.status !== 'incomplete' || record.liveTurn)));
  const unassignedRecords = timeline.filter(
    record => !assigned.has(record.id) && !provablyUnplaceable(record),
  );
  const unassignedTurnEntries = [];
  userTurns.forEach((turn, index) => {
    if (!turn.lifecycleKnown && !claimedTurns.has(index)) unassignedTurnEntries.push(index);
  });
  const unassignedTurns = unassignedTurnEntries.map(index => userTurns[index]);
  const hasLiveUnassigned = unassignedRecords.some(record => record.liveTurn);
  const trailingSource = unassignedRecords.length > unassignedTurns.length
    ? unassignedRecords.filter(record => (hasLiveUnassigned ? record.liveTurn : record.status !== 'incomplete'))
    : unassignedRecords;
  const trailingPairCount = Math.min(trailingSource.length, unassignedTurns.length);
  if (trailingPairCount <= 0) return;
  // surplus 取向:锚定主张落在池外(更靠后的槽位)时,池的尾部槽位不再吸收
  // 冗余——被替换尝试(无持久锚点的升级前记录)总是紧邻其替换者、按时间序
  // 位于真实历史之后,所以按 FIFO 从池首配对,surplus 从池尾(紧邻锚定主张
  // 的一端)退出。旧会话残留的已闭合尝试由此挂不到前一轮:历史 1:1 保序,
  // 尝试本身退出。锚定主张都在池内时保持既有尾部对齐(重试/编辑重发的
  // 未索引闭合记录由活动槽位就地吸收,见上方 claimedTurns 注释)。
  // 已知残留:池首一侧的孤立记录(升级前崩溃残留)在 FIFO 下会整体前移一位——
  // 记录自身没有任何可证明异轮的信号,只能按更常见的形状(替换紧邻替换者)
  // 取向,并如实披露。
  const poolMaxTurn = unassignedTurnEntries.length
    ? unassignedTurnEntries[unassignedTurnEntries.length - 1]
    : -1;
  const surplusAtTail = anchoredClaimMaxTurn > poolMaxTurn;
  // 池不可信时省略(2026-11-27 review 指控 4):surplusAtTail(FIFO 从池首)
  // 模式的前提是池内每个轮次各自持有自己的记录、冗余按时间序沉在池尾退出。
  // 池内记录少于轮次 = 可证明至少一轮无记录可配,头部对齐必然错位——历史
  // 保留回退撤掉无锚点尝试后,「无记录的保留历史 + 残留异轮记录」正是这个
  // 形状,此时强配会把异轮的中断/错误/用量挂到保留轮次、顶掉它的真实终态。
  // 按指控语义省略不可靠的状态(诚实无徽章),不进入配对。
  // 已知残留(与下方 surplusAtTail 取向披露同类,如实记录):池内记录数恰好
  // 等于轮次数、其中混有异轮记录且某轮次无记录时,计数形状与「普通会话全员
  // 有自己的记录」完全一致(批2 attribution 钉守的正形状),投影输入不含任何
  // 可证明异轮的信号——该子形状不可判,保持既有配对并在此披露;根治需读取面
  // 为升级前历史补锚点或接受该场景整体无徽章。
  if (surplusAtTail && unassignedRecords.length < unassignedTurns.length) return;
  // 池内记录多于轮次(surplus 存在)且池外带锚主张已收口时,冗余的沉向不可证
  // (2026-11-28 review 指控 4):FIFO「冗余沉尾」的前提是被替换尝试紧邻其
  // 替换者、替换者是池外的带锚在飞主张(live 行)。升级前失败 → 编辑重发成功
  // → 升级后追加并完成带锚一轮的会话里,两条无锚点闭合记录(旧失败尝试 +
  // 成功重发)同属被重发替换的槽位而先后落在池首,替换发生在重发当时;锚定
  // 主张已收口时该形状与「历史 1:1 + 池尾冗余」不可区分,FIFO 会把被替换的
  // 旧失败套到已成功的轮次上,并错移后续历史状态。按指控语义只展示能可靠
  // 归属的终态——带锚轮次已在主配对收走(带锚点的轮次优先于位置配对),
  // 不可证的位置池整体省略(诚实无徽章)。
  // 已知残留(如实披露):升级前失败+编辑重发成功、且替换轮仍在飞(live 主张)
  // 的复合形状不可与既有 FIFO 形状区分,保持既有取向,池首冗余可能前移一位
  // ——与下方 surplus 取向披露同一不可判形状,根治需读取面为升级前历史补锚点。
  if (surplusAtTail && anchoredClosedClaimMaxTurn > poolMaxTurn
    && unassignedRecords.length > unassignedTurns.length) return;
  const trailingRecords = surplusAtTail
    ? trailingSource.slice(0, trailingPairCount)
    : trailingSource.slice(-trailingPairCount);
  const trailingTurns = surplusAtTail
    ? unassignedTurns.slice(0, trailingPairCount)
    : unassignedTurns.slice(-trailingPairCount);
  trailingRecords.forEach((record, index) => {
    if (record.status === 'incomplete' && record.liveTurn) {
      // Same live contract as the primary pairing: a fresh viewer of a live
      // engine turn renders running, never the interrupted orphan badge.
      markTurnRunning(trailingTurns[index], record);
      return;
    }
    Object.assign(trailingTurns[index], {
      status: record.status,
      error: record.error,
      userError: record.userError,
      startedAt: record.startedAt,
      completedAt: record.completedAt,
      usage: record.usage,
      lifecycleKnown: true,
    });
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
  restoredBusy = false,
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
  const usedTurnIds = new Set();
  const usedItemIds = new Set();
  let current = null;

  function ensureTurn(index) {
    if (!current) {
      current = emptyTurn(claimProjectionId(`deepseek-${sessionId || 'session'}-preamble-${index}`, usedTurnIds));
      turns.push(current);
    }
    return current;
  }

  for (let index = 0; index < chatItems.length; index += 1) {
    const item = chatItems[index];
    if (!item) continue;
    if (item.type === 'user') {
      const baseTurnId = `deepseek-${sessionId || 'session'}-turn-${item.id == null ? index : item.id}`;
      current = emptyTurn(claimProjectionId(baseTurnId, usedTurnIds));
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
    ensureTurn(index).items.push(projectItem(item, index, { allowScheduledTaskDraft }, usedItemIds));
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

  assignDeepSeekTimelines(userTurns, timelineEvents, busy, { language, modelServiceState, restoredBusy });
  const steeredRunRecoveryIds = transferSteeredRunTerminals(turns, busy);

  const activeTurn = turns[turns.length - 1];
  // 会话忙碌与气泡所属轮次要分开(2026-11-27 review 指控 3):restoredBusy
  // 是从后端 pending 状态还原的忙碌,不是发送方自己的通道——此刻内容快照里
  // 的最后一个气泡可能仍是替换前的旧问答,把「会话在忙」盖成「最后一个气泡
  // 在跑」会清掉旧问答的完成时间与错误。恢复通道的在飞轮次改由时间线记录
  // 自证(上方 markTurnRunning 分支),记录无法归属时宁可没有 running 徽章。
  if (activeTurn && busy && restoredBusy !== true) {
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
  if (activeTurn && busy && restoredBusy !== true && tokens && tokens.max > 0) {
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
