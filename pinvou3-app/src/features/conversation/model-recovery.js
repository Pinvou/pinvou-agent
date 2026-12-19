import { dict, languageFromLocaleTags } from '../../shared/i18n.js';

export function isActiveRecoveryNotice(item) {
  return !item?.legacyConversationOnly && item?.modelRecovery?.state === 'waiting';
}

export function isActiveChildRecoveryNotice(item) {
  return Boolean(isActiveRecoveryNotice(item) && item.modelRecovery.agent_id);
}

function recoveryAgentId(receipt) {
  return receipt && receipt.agent_id != null && receipt.agent_id !== '' ? String(receipt.agent_id) : null;
}

function recoveryOperationId(receipt) {
  return receipt && receipt.operation_id != null && receipt.operation_id !== ''
    ? String(receipt.operation_id)
    : null;
}

function recoveryAttempt(receipt) {
  return receipt && receipt.attempt != null && receipt.attempt !== ''
    ? String(receipt.attempt)
    : null;
}

function recoveryMaxAttempts(receipt) {
  return receipt && receipt.max_attempts != null && receipt.max_attempts !== ''
    ? String(receipt.max_attempts)
    : null;
}

function recoveryAttemptSignature(receipt) {
  const attempt = recoveryAttempt(receipt);
  if (!attempt) return null;
  return [recoveryAgentId(receipt) || '', attempt, recoveryMaxAttempts(receipt) || ''].join('\u0000');
}

function recoveryReceiptKey(receipt, turnId) {
  if (!receipt) return null;
  const agent = recoveryAgentId(receipt) || '';
  const operationId = recoveryOperationId(receipt);
  if (operationId) return `op\u0000${agent}\u0000${operationId}`;
  const attempt = recoveryAttempt(receipt);
  if (turnId && attempt) return `turn\u0000${agent}\u0000${turnId}\u0000${attempt}`;
  return null;
}

function recoveryTurnId(value) {
  if (!value) return null;
  const raw = value.turn_id || value.turnId;
  return raw ? String(raw) : null;
}

export function sameRecoveryReceiptIdentity(left, right) {
  if (!left || !right) return false;
  if (recoveryAgentId(left) !== recoveryAgentId(right)) return false;
  const leftOperation = recoveryOperationId(left);
  const rightOperation = recoveryOperationId(right);
  if (leftOperation || rightOperation) {
    return Boolean(leftOperation && rightOperation && leftOperation === rightOperation);
  }
  const leftAttempt = recoveryAttempt(left);
  const rightAttempt = recoveryAttempt(right);
  if (!leftAttempt || leftAttempt !== rightAttempt) return false;
  const leftMax = recoveryMaxAttempts(left);
  const rightMax = recoveryMaxAttempts(right);
  if (leftMax && rightMax && leftMax !== rightMax) return false;
  const leftTurn = recoveryTurnId(left);
  const rightTurn = recoveryTurnId(right);
  return !leftTurn || !rightTurn || leftTurn === rightTurn;
}

export function analyzeRecoveryTimeline(events = []) {
  const entries = [];
  const byKey = new Map();
  const byTurn = new Map();
  const byAgent = new Map();
  const byAttempt = new Map();
  const closedAgents = new Set();
  const activeForeground = new Set();

  function addToMap(map, key, entry) {
    if (!key) return;
    let group = map.get(key);
    if (!group) {
      group = new Set();
      map.set(key, group);
    }
    group.add(entry);
  }

  function addAttempt(entry) {
    addToMap(byAttempt, recoveryAttemptSignature(entry.receipt), entry);
  }

  function closeEntry(entry) {
    entry.closed = true;
    activeForeground.delete(entry);
  }

  function applyUserStart(turnId) {
    for (const entry of activeForeground) {
      if (String(entry.turnId || '') !== turnId) closeEntry(entry);
    }
  }

  function applyAssistantDone(turnId) {
    const group = byTurn.get(turnId);
    if (!group) return;
    for (const entry of group) {
      if (!recoveryAgentId(entry.receipt)) closeEntry(entry);
    }
  }

  function applyRecoveryTerminal(agentId) {
    closedAgents.add(agentId);
    const group = byAgent.get(agentId);
    if (!group) return;
    for (const entry of group) closeEntry(entry);
    byAgent.delete(agentId);
  }

  function updateEntryTurn(entry, turnId) {
    if (!turnId) return;
    if (entry.turnId) {
      const oldGroup = byTurn.get(entry.turnId);
      if (oldGroup) oldGroup.delete(entry);
    }
    entry.turnId = turnId;
    addToMap(byTurn, turnId, entry);
  }

  function updateRecoveryEntry(entry, receipt, turnId) {
    entry.receipt = receipt;
    updateEntryTurn(entry, turnId);
    entry.closed = receipt.state !== 'waiting';
    if (entry.closed) activeForeground.delete(entry);
    else if (!recoveryAgentId(receipt)) activeForeground.add(entry);
    addAttempt(entry);
  }

  // Receipt identity transition (no-op ↔ op) must keep ONE analyzer entry per
  // lineage. A receipt that gains an operation_id mid-wait (heartbeat persisted
  // without the id, terminal persisted with it) would otherwise split the
  // lineage into a turn-keyed and an op-keyed entry: matchEntry's ambiguity
  // fallback then fails to identify closure on cold remount and a stale
  // "waiting, retrying" card resurrects for a dead turn (mixed-form heartbeats
  // restore duplicate waiting cards the same way). Adopt-at-ingest: a byKey
  // miss whose attempt signature + agent matches an existing entry of the
  // opposite operation-id form merges into that entry instead of creating a
  // second one.
  function adoptReceiptEntry(receipt, turnId, key) {
    const signature = recoveryAttemptSignature(receipt);
    if (!signature) return false;
    const agentId = recoveryAgentId(receipt);
    const operationId = recoveryOperationId(receipt);
    const candidate = [...(byAttempt.get(signature) || [])].find(entryCandidate => (
      recoveryAttemptSignature(entryCandidate.receipt) === signature
      && recoveryAgentId(entryCandidate.receipt) === agentId
      && Boolean(recoveryOperationId(entryCandidate.receipt)) !== Boolean(operationId)
      && (!turnId || !entryCandidate.turnId || String(entryCandidate.turnId) === String(turnId))
    ));
    if (!candidate) return false;
    if (!operationId) {
      // Mirror shape: the newer event lost the operation id. Update the
      // op-keyed entry in place — newer event state wins, operation id (and
      // therefore the byKey mapping) is preserved.
      updateRecoveryEntry(candidate, { ...receipt, operation_id: recoveryOperationId(candidate.receipt) }, turnId);
      return true;
    }
    // Op transition: re-key the adopted entry from its turn key to the op key.
    // updateRecoveryEntry recomputes closed/activeForeground membership (and
    // keeps the entry's creation/turnId when the event carries none) but not
    // byKey, so the old key is dropped here first.
    const oldKey = recoveryReceiptKey(candidate.receipt, candidate.turnId);
    if (oldKey && byKey.get(oldKey) === candidate) byKey.delete(oldKey);
    byKey.set(key, candidate);
    updateRecoveryEntry(candidate, receipt, turnId);
    return true;
  }

  function applyRecoveryReceipt(receipt, turnId) {
    const key = recoveryReceiptKey(receipt, turnId);
    const entry = key ? byKey.get(key) : null;
    if (entry) {
      updateRecoveryEntry(entry, receipt, turnId);
      return;
    }
    if (adoptReceiptEntry(receipt, turnId, key)) return;
    const created = { receipt, turnId, closed: receipt.state !== 'waiting' };
    entries.push(created);
    if (key) byKey.set(key, created);
    addToMap(byTurn, turnId, created);
    addToMap(byAgent, recoveryAgentId(receipt), created);
    addAttempt(created);
    if (!created.closed && !recoveryAgentId(receipt)) activeForeground.add(created);
  }

  function applyEvent(event) {
    if (!event) return;
    const turnId = event.turn_id ? String(event.turn_id) : null;
    if (event.event === 'user_start' && turnId) {
      applyUserStart(turnId);
      return;
    }
    if (event.event === 'assistant_done' && turnId) {
      applyAssistantDone(turnId);
      return;
    }
    if (event.event === 'model_recovery_terminal' && event.agent_id) {
      applyRecoveryTerminal(String(event.agent_id));
      return;
    }
    if (event.event === 'model_recovery' && event.model_recovery) {
      applyRecoveryReceipt(event.model_recovery, turnId);
    }
  }

  function waitingForegroundEntries() {
    return entries
      .filter(entry => !entry.closed && entry.receipt.state === 'waiting' && !recoveryAgentId(entry.receipt))
      .map(entry => ({ turnId: entry.turnId, receipt: entry.receipt }));
  }

  for (const event of Array.isArray(events) ? events : []) applyEvent(event);

  function matchEntry(receipt, turnId) {
    if (!receipt) return null;
    for (const key of [recoveryReceiptKey(receipt, turnId), recoveryReceiptKey(receipt, null)]) {
      if (!key) continue;
      const direct = byKey.get(key);
      if (direct) return direct;
    }
    const signature = recoveryAttemptSignature(receipt);
    if (!signature) return null;
    const operationId = recoveryOperationId(receipt);
    const agentId = recoveryAgentId(receipt);
    const candidates = [...(byAttempt.get(signature) || [])].filter(entry => {
      if (recoveryAttemptSignature(entry.receipt) !== signature) return false;
      if (recoveryAgentId(entry.receipt) !== agentId) return false;
      const entryOperation = recoveryOperationId(entry.receipt);
      if (operationId && entryOperation) return operationId === entryOperation;
      if (turnId && entry.turnId && String(turnId) !== String(entry.turnId)) return false;
      return true;
    });
    return candidates.length === 1 ? candidates[0] : null;
  }

  return {
    entries,
    matchEntry,
    isReceiptClosed(receipt, turnId) {
      const entry = matchEntry(receipt, turnId);
      if (entry) return entry.closed || entry.receipt.state !== 'waiting';
      const agentId = recoveryAgentId(receipt);
      return Boolean(agentId && closedAgents.has(agentId));
    },
    waitingForegroundEntries,
    waitingForegroundReceipts() {
      return waitingForegroundEntries().map(entry => entry.receipt);
    },
  };
}

// Deprecated one-shot wrapper (zero in-repo callers): use
// analyzeRecoveryTimeline(events).waitingForegroundReceipts() directly. The
// export is kept because it is listed on the frozen globalThis.PinvouModelRecovery
// contract consumed by the classic bridges; do not add new callers.
export function waitingRecoveryReceiptsFromTimeline(events = []) {
  return analyzeRecoveryTimeline(events).waitingForegroundReceipts();
}

// isReceiptClosed handles foreground (assistant_done / next user_start / terminal
// receipt) and child (model_recovery_terminal / non-waiting receipt, never root
// assistant_done) closure rules, so classic bridges and hydration share one gate.
export function isRecoveryNoticeClosedInTimeline(receipt, timelineOrAnalysis) {
  if (!receipt) return false;
  const analysis = Array.isArray(timelineOrAnalysis)
    ? analyzeRecoveryTimeline(timelineOrAnalysis)
    : timelineOrAnalysis;
  if (!analysis || typeof analysis.isReceiptClosed !== 'function') return false;
  return analysis.isReceiptClosed(receipt, recoveryTurnId(receipt));
}

export function filterUnclosedRecoveryItems(items, turnTimeline) {
  const analysis = analyzeRecoveryTimeline(turnTimeline);
  return (Array.isArray(items) ? items : []).filter(item => (
    isActiveRecoveryNotice(item) && !isRecoveryNoticeClosedInTimeline(item.modelRecovery, analysis)
  ));
}

export function restoreChildRecoveryNotices(previous, current) {
  const key = (item, index) => {
    const receipt = item.modelRecovery;
    const agent = receipt.agent_id || '';
    const operationId = recoveryOperationId(receipt);
    if (operationId) return `op\u0000${agent}\u0000${operationId}`;
    const attempt = recoveryAttempt(receipt);
    if (attempt) return `attempt\u0000${agent}\u0000${attempt}\u0000${recoveryMaxAttempts(receipt) || ''}`;
    return `incomplete\u0000${index}`;
  };
  const latest = new Map();
  current.forEach((item, index) => {
    if (item?.modelRecovery) latest.set(key(item, index), item);
  });
  const restored = previous.map((item, index) => {
    if (!item?.modelRecovery) return item;
    const identity = key(item, index);
    const notice = latest.get(identity) || item;
    latest.delete(identity);
    return notice;
  });
  return [...restored, ...latest.values()];
}

export function recoveryNotice(receipt, language) {
  const lang = languageFromLocaleTags(language, 'en');
  const copy = dict[lang]?.uiChat;
  if (!copy || !receipt || !['waiting', 'interrupted', 'recovered', 'cancelled', 'stopped'].includes(receipt.state)) return null;
  const next = new Date(Number(receipt.next_retry_at_ms));
  const time = next.getTime() > Date.now()
    ? next.toLocaleString(lang === 'zh' ? 'zh-CN' : lang === 'ja' ? 'ja-JP' : 'en-US') : '';
  const key = {
    waiting: receipt.agent_id ? 'modelRecoveryChildWaiting' : 'modelRecoveryWaiting',
    interrupted: 'modelRecoveryInterrupted',
    cancelled: 'modelRecoveryCancelled',
    stopped: receipt.agent_id ? 'modelRecoveryChildStopped' : 'modelRecoveryStopped',
  }[receipt.state];
  if (receipt.state === 'recovered') return '';
  const prefix = receipt.agent_id ? copy.modelRecoveryAgent.replace('{agent}', () => receipt.agent_id) : '';
  return prefix + copy[key].replace('{attempt}', () => String(receipt.attempt))
    .replace('{max}', () => String(receipt.max_attempts))
    .replace('{time}', () => time || copy.modelRecoveryUnknownTime);
}

export function upsertRecoveryNotice(receipt, items, addItem, language) {
  const text = recoveryNotice(receipt, language);
  if (text === null) return false;
  let existing = null;
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (item?.modelRecovery && sameRecoveryReceiptIdentity(item.modelRecovery, receipt)) {
      existing = item;
      break;
    }
  }
  if (!text) {
    if (existing) existing.legacyConversationOnly = true;
  } else if (existing) {
    existing.text = text;
    existing.modelRecovery = receipt;
    existing.legacyConversationOnly = false;
  } else {
    addItem(text, { modelRecovery: receipt, turnErrorNotice: true });
  }
  return true;
}

export function settleRecoveryNotices(items, status, error, language) {
  const outcome = String(status || '').toLowerCase();
  for (const item of items) {
    if (item?.modelRecovery?.state !== 'waiting') continue;
    // Detached children outlive a foreground turn. Only their own recovery or
    // terminal receipt can settle the notice, including its visibility.
    if (item.modelRecovery.agent_id) continue;
    const state = !error && outcome === 'completed' ? 'recovered'
      : !error && ['interrupted', 'cancelled', 'canceled'].includes(outcome) ? 'cancelled' : 'stopped';
    const receipt = { ...item.modelRecovery, state };
    item.modelRecovery = receipt;
    if (state === 'recovered') item.legacyConversationOnly = true;
    else item.text = recoveryNotice(receipt, language);
  }
}

export function settleRecoveryEvent(payload = {}, state = {}) {
  settleRecoveryNotices(state.chatItems || [], payload.status, payload.error, state.settings?.language);
}

// Classic desktop/web bridges share this feature with the React native lane.
globalThis.PinvouModelRecovery = {
  recoveryNotice,
  upsertRecoveryNotice,
  settleRecoveryNotices,
  settleRecoveryEvent,
  isActiveRecoveryNotice,
  isActiveChildRecoveryNotice,
  restoreChildRecoveryNotices,
  sameRecoveryReceiptIdentity,
  analyzeRecoveryTimeline,
  // Deprecated (no in-repo callers) — kept only for the frozen classic-bridge
  // global contract; see the comment on the function itself.
  waitingRecoveryReceiptsFromTimeline,
  isRecoveryNoticeClosedInTimeline,
  filterUnclosedRecoveryItems,
};
