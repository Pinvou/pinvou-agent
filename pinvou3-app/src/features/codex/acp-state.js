import {
  countsAsFailedOperation,
  isOperationItemType,
  presentConversationItems,
} from '../conversation/conversation-model.js';
import { timelineDisplayError } from '../conversation/deepseek-conversation.js';
import {
  isShellExecutionTool,
  isShellExecutionToolCall,
} from '../../shared/shell-tools.mjs';

export function updateAcpAttachmentDraft(drafts, attachmentId, update) {
  for (const [owner, attachments] of Object.entries(drafts || {})) {
    if (attachments.every(attachment => attachment.id !== attachmentId)) continue;
    return {
      ...drafts,
      [owner]: attachments.map(attachment => (
        attachment.id === attachmentId ? update(attachment) : attachment
      )),
    };
  }
  return drafts;
}

function contentText(content) {
  if (!content) return '';
  if (typeof content === 'string') return content;
  if (content.type === 'text') return String(content.text || '');
  if (content.text != null) return String(content.text);
  return '';
}

function updatePayload(envelope) {
  const data = envelope && envelope.event && envelope.event.data;
  return data && data.update != null ? data.update : (data || {});
}

function mergeTool(current, update) {
  if (!current) return { ...update };
  return {
    ...current,
    ...update,
    content: update.content === undefined ? current.content : update.content,
    locations: update.locations === undefined ? current.locations : update.locations,
    rawInput: update.rawInput === undefined ? current.rawInput : update.rawInput,
    rawOutput: update.rawOutput === undefined ? current.rawOutput : update.rawOutput,
  };
}

function normalizeShellTool(tool) {
  if (!tool || typeof tool !== 'object') return tool;
  const kind = String(tool.kind || '').trim().toLowerCase();
  if (kind && kind !== 'other') return tool;
  if (!isShellExecutionToolCall(tool)) return tool;
  const changes = { kind: 'execute' };
  const title = typeof tool.title === 'string' ? tool.title.trim() : '';
  const command = tool.rawInput && typeof tool.rawInput === 'object'
    && typeof tool.rawInput.command === 'string'
    ? tool.rawInput.command.trim()
    : '';
  if (!title && command) changes.title = command;
  else if (!tool.name && isShellExecutionTool(title)) changes.name = title;
  return { ...tool, ...changes };
}

function emptyTurn(id) {
  return {
    id,
    userText: '',
    userAttachments: [],
    assistantText: '',
    thoughtText: '',
    blocks: [],
    items: [],
    presentation: [],
    tools: [],
    toolIndex: {},
    toolBlockIndex: {},
    planBlockIndex: null,
    permissions: [],
    permissionBlockIndex: {},
    elicitations: [],
    elicitationBlockIndex: {},
    waitingInput: false,
    usage: null,
    status: 'idle',
    error: null,
    startedAt: null,
    completedAt: null,
    lifecycleKnown: false,
    operationCount: 0,
    failedOperationCount: 0,
  };
}

function isTerminalToolStatus(status) {
  return ['completed', 'failed', 'cancelled', 'canceled'].includes(String(status || '').toLowerCase());
}

function toolItemType(tool) {
  const kind = String(tool && tool.kind || '').trim().toLowerCase();
  if (['edit', 'delete', 'move', 'write'].includes(kind)) return 'file_change';
  if (isShellExecutionToolCall(tool)) return 'command_execution';
  return 'tool';
}

function appendTextBlock(turn, type, text, envelope, phase = null) {
  if (!text) return;
  const last = turn.blocks[turn.blocks.length - 1];
  if (last && last.type === type && last.phase === phase) {
    last.text += text;
    last.updatedAt = envelope.timestamp;
    return;
  }
  turn.blocks.push({
    id: `${type}-${envelope.seq}`,
    type,
    text,
    phase,
    seq: envelope.seq,
    startedAt: envelope.timestamp,
    updatedAt: envelope.timestamp,
  });
}

function normalizeTurnItems(turn) {
  return turn.blocks.map((block, index) => {
    const next = turn.blocks[index + 1];
    const inferredEnd = next && next.startedAt || turn.completedAt || null;
    if (block.type === 'thought') {
      const completedAt = inferredEnd;
      return {
        ...block,
        type: 'reasoning',
        status: completedAt ? 'completed' : 'in_progress',
        completedAt,
      };
    }
    if (block.type === 'message') {
      const completedAt = inferredEnd;
      return {
        ...block,
        type: 'agent_message',
        status: completedAt ? 'completed' : 'in_progress',
        completedAt,
      };
    }
    if (block.type === 'tool') {
      const status = block.tool && block.tool.status || 'pending';
      return {
        ...block,
        type: toolItemType(block.tool),
        status: turn.completedAt && !isTerminalToolStatus(status) ? 'cancelled' : status,
        completedAt: block.completedAt || turn.completedAt || null,
      };
    }
    if (block.type === 'permission') {
      return {
        ...block,
        status: block.permission.resolved
          ? 'completed'
          : turn.completedAt ? 'cancelled' : 'waiting',
        completedAt: block.permission.resolvedAt || turn.completedAt || null,
      };
    }
    if (block.type === 'elicitation') {
      return {
        ...block,
        status: block.elicitation.resolved
          ? 'completed'
          : turn.completedAt ? 'cancelled' : 'waiting',
        completedAt: block.elicitation.resolvedAt || turn.completedAt || null,
      };
    }
    if (block.type === 'plan') {
      return { ...block, status: turn.completedAt ? 'completed' : 'in_progress', completedAt: turn.completedAt };
    }
    return block;
  });
}

/**
 * 把不可变 ACP event log 投影成 Codex 的 Thread → Turn → Item 模型。
 * 原始 event log 仍是事实源；tool update 只更新同一个 tool_call_id。
 */
// eslint-disable-next-line sonarjs/cognitive-complexity -- legacy view/state aggregator; splitting needs a dedicated design (complexity measured on the merged port, not a regression introduced by this branch)
export function projectAcpTimeline(input, options = {}) {
  const language = options && options.language;
  const seen = new Set();
  const events = [...(input || [])]
    .filter(event => {
      const key = `${event && event.sessionId}:${event && event.seq}`;
      if (!event || seen.has(key)) return false;
      seen.add(key);
      return true;
    })
    .sort((a, b) => Number(a.seq || 0) - Number(b.seq || 0));

  const turns = [];
  const turnIndex = {};
  const global = [];

  function getTurn(event) {
    const id = event.turnId;
    if (!id) return null;
    if (turnIndex[id] == null) {
      turnIndex[id] = turns.length;
      turns.push(emptyTurn(id));
    }
    return turns[turnIndex[id]];
  }

  for (const envelope of events) {
    const type = envelope.event && envelope.event.type;
    const data = envelope.event && envelope.event.data || {};
    const update = updatePayload(envelope);
    const turn = getTurn(envelope);
    if (!turn) {
      global.push(envelope);
      continue;
    }
    if (type === 'user_message') {
      const blocks = Array.isArray(data.content) ? data.content : [];
      turn.userText += blocks.map(contentText).join('');
      turn.userAttachments = Array.isArray(data.attachments) ? data.attachments : [];
    } else if (type === 'user_message_chunk') {
      turn.userText += contentText(update.content);
    } else if (type === 'agent_message_chunk') {
      const text = contentText(update.content);
      const phase = update && update._meta && update._meta.codex && update._meta.codex.phase || 'message';
      turn.assistantText += text;
      appendTextBlock(turn, 'message', text, envelope, phase);
    } else if (type === 'agent_thought_chunk') {
      const text = contentText(update.content);
      turn.thoughtText += text;
      appendTextBlock(turn, 'thought', text, envelope);
    } else if (type === 'tool_call' || type === 'tool_call_update') {
      const id = String(update.toolCallId || '');
      if (!id) continue;
      const existingAt = turn.toolIndex[id];
      if (existingAt == null) {
        turn.toolIndex[id] = turn.tools.length;
        const tool = normalizeShellTool(mergeTool(null, update));
        turn.tools.push(tool);
        turn.toolBlockIndex[id] = turn.blocks.length;
        turn.blocks.push({
          id: `tool-${id}`,
          type: 'tool',
          tool,
          seq: envelope.seq,
          startedAt: envelope.timestamp,
          updatedAt: envelope.timestamp,
          completedAt: isTerminalToolStatus(tool.status) ? envelope.timestamp : null,
        });
      } else {
        const tool = normalizeShellTool(mergeTool(turn.tools[existingAt], update));
        turn.tools[existingAt] = tool;
        const block = turn.blocks[turn.toolBlockIndex[id]];
        block.tool = tool;
        block.updatedAt = envelope.timestamp;
        if (isTerminalToolStatus(tool.status)) block.completedAt = envelope.timestamp;
      }
    } else if (type === 'plan') {
      if (turn.planBlockIndex == null) {
        turn.planBlockIndex = turn.blocks.length;
        turn.blocks.push({
          id: `plan-${envelope.seq}`,
          type: 'plan',
          plan: update,
          seq: envelope.seq,
          startedAt: envelope.timestamp,
          updatedAt: envelope.timestamp,
        });
      } else {
        const block = turn.blocks[turn.planBlockIndex];
        block.plan = update;
        block.updatedAt = envelope.timestamp;
      }
    } else if (type === 'permission_requested') {
      const request = data.request || {};
      const permission = {
        toolCallId: String(data.toolCallId || (request.toolCall && request.toolCall.toolCallId) || ''),
        request,
        resolved: false,
        requestedAt: envelope.timestamp,
        resolvedAt: null,
      };
      turn.permissions.push(permission);
      turn.permissionBlockIndex[permission.toolCallId] = turn.blocks.length;
      turn.blocks.push({
        id: `permission-${permission.toolCallId || envelope.seq}`,
        type: 'permission',
        permission,
        seq: envelope.seq,
        startedAt: envelope.timestamp,
        updatedAt: envelope.timestamp,
      });
    } else if (type === 'permission_resolved') {
      const item = [...turn.permissions].reverse().find(p => p.toolCallId === String(data.toolCallId || '') && !p.resolved);
      if (item) {
        Object.assign(item, {
          resolved: true,
          resolvedAt: envelope.timestamp,
          optionId: data.optionId,
          outcome: data.outcome,
        });
        const block = turn.blocks[turn.permissionBlockIndex[item.toolCallId]];
        if (block) block.updatedAt = envelope.timestamp;
      }
    } else if (type === 'elicitation_requested') {
      const request = data.request || {};
      const elicitation = {
        elicitationId: String(data.elicitationId || ''),
        request,
        resolved: false,
        requestedAt: envelope.timestamp,
        resolvedAt: null,
      };
      turn.elicitations.push(elicitation);
      turn.elicitationBlockIndex[elicitation.elicitationId] = turn.blocks.length;
      turn.blocks.push({
        id: `elicitation-${elicitation.elicitationId || envelope.seq}`,
        type: 'elicitation',
        elicitation,
        seq: envelope.seq,
        startedAt: envelope.timestamp,
        updatedAt: envelope.timestamp,
      });
    } else if (type === 'elicitation_resolved') {
      const item = [...turn.elicitations].reverse().find(
        elicitation => elicitation.elicitationId === String(data.elicitationId || '')
          && !elicitation.resolved,
      );
      if (item) {
        Object.assign(item, {
          resolved: true,
          resolvedAt: envelope.timestamp,
          action: data.action,
        });
        const block = turn.blocks[turn.elicitationBlockIndex[item.elicitationId]];
        if (block) block.updatedAt = envelope.timestamp;
      }
    } else if (type === 'usage') {
      turn.usage = update;
    } else if (type === 'turn_started') {
      turn.status = 'running';
      turn.startedAt = envelope.timestamp;
    } else if (type === 'turn_completed') {
      turn.status = data.status || 'completed';
      turn.lifecycleKnown = true;
      // ACP-lane error text comes from agent CLIs (codex/claude/gemini)
      // and may carry gateway bodies or credentials verbatim; redact
      // unconditionally before the red-text display (classification may
      // miss, credentials must not). Kept as-is when the helper (classic
      // script) is missing, degrading to existing behavior.
      turn.error = timelineDisplayError(data.error || null, { language });
      turn.completedAt = envelope.timestamp;
    }
  }

  for (const turn of turns) {
    turn.waitingInput = !turn.completedAt
      && turn.elicitations.some(elicitation => !elicitation.resolved);
    turn.items = normalizeTurnItems(turn);
    turn.presentation = presentConversationItems(turn.items);
    const operations = turn.items.filter(item => isOperationItemType(item.type));
    turn.operationCount = operations.length;
    turn.failedOperationCount = operations.filter(countsAsFailedOperation).length;
  }
  return {
    turns,
    global,
  };
}

export function appendAcpEvent(events, incoming) {
  if (!incoming) return events || [];
  if ((events || []).some(event => event.sessionId === incoming.sessionId && event.seq === incoming.seq)) {
    return events;
  }
  return [...(events || []), incoming].sort((a, b) => Number(a.seq || 0) - Number(b.seq || 0));
}

// The server-side OrderedWebDelivery watchdog skips a hole after a stalled
// predecessor times out, so the web live stream can show envelope-seq jumps
// (the desktop native path persists and broadcasts within the same ordered
// unit and is unaffected). The tracker records the max live seq per session
// and reports 'gap' on a jump so the view layer can refetch the authoritative
// timeline and restore the missing permission/terminal events; reconnect
// replays and duplicate deliveries return 'duplicate' and are ignored.
export function createAcpEventSeqTracker() {
  const lastSeqBySession = new Map();
  return {
    note(sessionId, seq) {
      const value = Number(seq) || 0;
      if (!sessionId || value <= 0) return 'ignored';
      const last = lastSeqBySession.get(sessionId) || 0;
      if (value <= last) return 'duplicate';
      lastSeqBySession.set(sessionId, value);
      return last > 0 && value > last + 1 ? 'gap' : 'ok';
    },
    // After a snapshot merge, baseline on the known max seq; a higher seq the
    // live stream already advanced to never regresses.
    rebase(sessionId, seq) {
      const value = Number(seq) || 0;
      if (!sessionId || value <= 0) return;
      if (value > (lastSeqBySession.get(sessionId) || 0)) lastSeqBySession.set(sessionId, value);
    },
  };
}

// Bounded backoff driver for gap resyncs. note() advances its baseline before
// reporting 'gap', so after a failed resync the following live envelopes look
// continuous and never retrigger on their own; without retries a single
// transient failure would permanently disable healing for that gap. schedule()
// debounces a burst of gap reports into one attempt; each failure reschedules
// with exponential backoff until an attempt succeeds or the attempt budget is
// exhausted. Retry state is scoped to the cycle: schedule() starts a fresh
// cycle for its session (a burst of gap reports still debounces into one
// attempt), and cancel() drops any pending attempt (unmount). Both also start
// a new generation, invalidating any attempt still in flight: its late
// completion can no longer reset the failure count, cancel the superseding
// pending attempt, or schedule a retry after cancel().
/**
 * @param {(sessionId: string) => Promise<void>} resync - Performs one gap resync for a session; a rejection marks the attempt as failed.
 * @param {object} [options] - Overrides for the retry policy and timer/callback hooks; mainly for tests.
 * @param {number} [options.maxAttempts] - Attempt budget per gap cycle before giving up; defaults to 5.
 * @param {number} [options.baseDelayMs] - Delay in milliseconds before the first retry; defaults to 800.
 * @param {number} [options.maxDelayMs] - Upper bound in milliseconds for the exponential backoff; defaults to 12800.
 * @param {typeof globalThis.setTimeout | null} [options.setTimeout] - Timer factory override; defaults to null (uses globalThis.setTimeout).
 * @param {typeof globalThis.clearTimeout | null} [options.clearTimeout] - Timer cancel override; defaults to null (uses globalThis.clearTimeout).
 * @param {((sessionId: string, attempt: number) => void) | null} [options.onAttempt] - Called before each resync attempt; defaults to null (no callback).
 * @param {((sessionId: string, attempt: number, error: unknown) => void) | null} [options.onRetry] - Called when a failed attempt is rescheduled with backoff; defaults to null (no callback).
 * @param {((sessionId: string, attempt: number, error: unknown) => void) | null} [options.onGiveUp] - Called when the attempt budget is exhausted; defaults to null (no callback).
 */
export function createAcpGapResyncScheduler(resync, {
  maxAttempts = 5,
  baseDelayMs = 800,
  maxDelayMs = 12800,
  setTimeout = null,
  clearTimeout = null,
  onAttempt = null,
  onRetry = null,
  onGiveUp = null,
} = {}) {
  const attemptBudget = Math.max(1, Number(maxAttempts) || 1);
  const firstDelayMs = Math.max(0, Number(baseDelayMs) || 0);
  const ceilingMs = Math.max(firstDelayMs, Number(maxDelayMs) || 0);
  const scheduleTimer = setTimeout || globalThis.setTimeout.bind(globalThis);
  const cancelTimer = clearTimeout || globalThis.clearTimeout.bind(globalThis);
  let timer = null;
  let failures = 0;
  let generation = 0;
  const delayAfterFailures = count => Math.min(firstDelayMs * 2 ** count, ceilingMs);
  const clearTimer = () => {
    if (timer !== null) {
      cancelTimer(timer);
      timer = null;
    }
  };
  const fire = async (sessionId, cycle) => {
    if (cycle !== generation) return;
    timer = null;
    if (onAttempt) onAttempt(sessionId, failures + 1);
    try {
      await resync(sessionId);
      if (cycle !== generation) return;
      failures = 0;
    } catch (error) {
      if (cycle !== generation) return;
      failures += 1;
      if (failures >= attemptBudget) {
        if (onGiveUp) onGiveUp(sessionId, failures, error);
        return;
      }
      if (onRetry) onRetry(sessionId, failures, error);
      timer = scheduleTimer(() => { fire(sessionId, cycle); }, delayAfterFailures(failures));
    }
  };
  return {
    schedule(sessionId) {
      generation += 1;
      failures = 0;
      clearTimer();
      const cycle = generation;
      timer = scheduleTimer(() => { fire(sessionId, cycle); }, firstDelayMs);
    },
    cancel() {
      generation += 1;
      clearTimer();
    },
  };
}

function canIndexSnapshotEnvelope(envelope) {
  if (!envelope || typeof envelope !== 'object') return false;
  // Serialized ACP envelopes have own data properties. Accessors, inherited
  // keys and irregular sequences keep the existing replay/read semantics.
  try {
    const owner = Object.getOwnPropertyDescriptor(envelope, 'sessionId');
    const sequence = Object.getOwnPropertyDescriptor(envelope, 'seq');
    const sequenceValue = sequence?.value;
    return typeof owner?.value === 'string'
      && Number.isSafeInteger(sequenceValue) && sequenceValue >= 0;
  } catch {
    return false;
  }
}

export function mergeAcpTimelineSnapshot(snapshot, current, sessionId) {
  const local = (current || []).filter(event => event?.sessionId === sessionId);
  const initial = snapshot || [];
  if (!local.length) return initial;
  const replay = () => local.reduce((merged, event) => appendAcpEvent(merged, event), initial);
  if (!Array.isArray(initial)) return replay();

  const sequences = new Set();
  for (const envelope of initial) {
    if (!canIndexSnapshotEnvelope(envelope)) return replay();
    if (envelope.sessionId === sessionId) sequences.add(envelope.seq);
  }
  const additions = [];
  for (const envelope of local) {
    if (!canIndexSnapshotEnvelope(envelope)) return replay();
    if (sequences.has(envelope.seq)) continue;
    sequences.add(envelope.seq);
    additions.push(envelope);
  }
  // Snapshot entries win duplicate keys and are never deduplicated/replaced.
  // A no-op must retain the snapshot's identity and even its existing order.
  if (!additions.length) return initial;
  return [...initial, ...additions].sort((a, b) => Number(a.seq || 0) - Number(b.seq || 0));
}

export function resolveAcpSessionControls(info) {
  const configOptions = Array.isArray(info && info.config_options)
    ? info.config_options.filter(option => option && option.type === 'select')
    : [];
  const configIds = new Set(configOptions.map(option => String(option.id || '')));
  const modeOption = configOptions.find(option => option.id === 'mode');
  const directModels = Array.isArray(info && info.models) ? info.models : [];

  return {
    configOptions,
    effectiveMode: String(
      modeOption && modeOption.currentValue
        || info && info.modes && info.modes.currentModeId
        || '',
    ),
    fallbackModels: configIds.has('model')
      ? []
      : directModels,
    fallbackModes: configIds.has('mode')
      ? null
      : (info && info.modes || null),
  };
}

// ACP elicitation 提交内容构造：answerKey / otherAnswerKey 是 requestedSchema 的 property key，
// 后端仅校验非空，constructor/toString/__proto__ 是合法输入。普通 {} 会让这些键命中
// Object.prototype（尤其 __proto__ 赋值触发 setter，字段在 JSON 序列化时静默丢失）；
// 统一用无原型对象构造，确保 payload 保留全部字段。
export function buildElicitationContent(groups) {
  const content = Object.create(null);
  for (const group of groups) {
    const custom = group.answers.find(answer => answer.other);
    if (custom && group.otherAnswerKey) {
      content[group.otherAnswerKey] = custom.value;
    } else if (group.multiSelect) {
      content[group.answerKey] = group.answers.map(answer => answer.value);
    } else if (group.answers[0]) {
      content[group.answerKey] = group.answers[0].value;
    }
  }
  return content;
}
