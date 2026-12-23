import { dict, languageFromLocaleTags } from '../../shared/i18n.js';

export function isActiveRecoveryNotice(item) {
  return !item?.legacyConversationOnly && item?.modelRecovery?.state === 'waiting';
}

export function isActiveChildRecoveryNotice(item) {
  return Boolean(isActiveRecoveryNotice(item) && recoveryAgentId(item.modelRecovery));
}

export function recoveryAgentId(receipt) {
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

function numericAttempt(receipt) {
  const value = Number(receipt && receipt.attempt);
  return Number.isFinite(value) ? value : null;
}

// Analyzer entry keys live in the OUTER timeline turn namespace (event.turn_id):
// child rows use agent:<agent_id> and foreground rows use the user turn id.
// Inner receipt.turn_id (engine/origin turn id) never enters this key. No-op
// receipts are keyed by lineage (agent + outer turn group) without attempt so a
// retry's higher attempt updates one entry instead of stranding older entries.
function recoveryReceiptKey(receipt, turnId) {
  if (!receipt) return null;
  const agent = recoveryAgentId(receipt) || '';
  const operationId = recoveryOperationId(receipt);
  if (operationId) return `op\u0000${agent}\u0000${operationId}`;
  return `turn\u0000${agent}\u0000${turnId ? String(turnId) : ''}`;
}

function recoveryTurnId(value) {
  if (!value) return null;
  const raw = value.turn_id || value.turnId;
  return raw ? String(raw) : null;
}

// Strict equivalence predicate (symmetric and transitive): fallback turn
// scoping uses exact normalized turn_id equality, never a one-sided wildcard
// that lets A(T1) ~ B(null) ~ C(T2) chain across owning turns. For child no-op
// receipts the equivalence class is (agent_id, turn_id) across retry attempts.
export function sameRecoveryReceiptIdentity(left, right) {
  if (!left || !right) return false;
  if (recoveryAgentId(left) !== recoveryAgentId(right)) return false;
  const leftOperation = recoveryOperationId(left);
  const rightOperation = recoveryOperationId(right);
  if (leftOperation || rightOperation) {
    return Boolean(leftOperation && rightOperation && leftOperation === rightOperation);
  }
  if (recoveryTurnId(left) !== recoveryTurnId(right)) return false;
  if (recoveryMaxAttempts(left) !== recoveryMaxAttempts(right)) return false;
  if (recoveryAgentId(left)) return true;
  const leftAttempt = recoveryAttempt(left);
  return Boolean(leftAttempt && leftAttempt === recoveryAttempt(right));
}

function nonEmptyStringOrNull(value) {
  if (value == null || value === '') return null;
  return String(value);
}

export function analyzeRecoveryTimeline(events = []) {
  const entries = [];
  const byKey = new Map();
  const terminalTurnIds = new Set();
  const supersededStartTurnIds = new Set();
  let lastSeenStartTurnId = null;
  const closedAgents = new Set();
  // Open waiting entries only, indexed so turn/agent/adoption lookups never scan
  // the whole history on every event (keeps long-session analysis near-linear).
  const openForegroundByTurn = new Map();
  const foregroundByTurn = new Map();
  const openChildByAgent = new Map();
  const openNoOpAdoptBySignature = new Map();
  const openOpAdoptBySignature = new Map();

  function addToBucket(map, key, entry) {
    let bucket = map.get(key);
    if (!bucket) {
      bucket = new Set();
      map.set(key, bucket);
    }
    bucket.add(entry);
  }

  function removeFromBucket(map, key, entry) {
    const bucket = map.get(key);
    if (!bucket || !bucket.delete(entry)) return;
    if (bucket.size === 0) map.delete(key);
  }


  function indexEntry(entry) {
    const agentId = recoveryAgentId(entry.receipt);
    if (agentId) addToBucket(openChildByAgent, agentId, entry);
    else addToBucket(openForegroundByTurn, String(entry.turnId || ''), entry);
    const signature = recoveryAttemptSignature(entry.receipt);
    if (!signature) return;
    const targetMap = recoveryOperationId(entry.receipt) ? openOpAdoptBySignature : openNoOpAdoptBySignature;
    addToBucket(targetMap, signature, entry);
  }

  function unindexEntry(entry) {
    const agentId = recoveryAgentId(entry.receipt);
    if (agentId) removeFromBucket(openChildByAgent, agentId, entry);
    else removeFromBucket(openForegroundByTurn, String(entry.turnId || ''), entry);
    const signature = recoveryAttemptSignature(entry.receipt);
    if (!signature) return;
    const targetMap = recoveryOperationId(entry.receipt) ? openOpAdoptBySignature : openNoOpAdoptBySignature;
    removeFromBucket(targetMap, signature, entry);
  }

  function closeEntryState(entry, closedState, turnClosed = false) {
    entry.closed = true;
    entry.closedState = closedState;
    if (turnClosed) entry.turnClosed = true;
    const attempt = numericAttempt(entry.receipt);
    if (attempt != null && (entry.closedAttempt == null || attempt > entry.closedAttempt)) {
      entry.closedAttempt = attempt;
    }
  }

  function closeEntry(entry, closedState, turnClosed = false) {
    unindexEntry(entry);
    closeEntryState(entry, closedState, turnClosed);
  }

  function applyUserStart(turnId) {
    if (lastSeenStartTurnId !== null && lastSeenStartTurnId !== turnId) {
      supersededStartTurnIds.add(lastSeenStartTurnId);
    }
    lastSeenStartTurnId = turnId;
    for (const [openTurnId, bucket] of [...openForegroundByTurn.entries()]) {
      if (openTurnId === turnId) continue;
      for (const entry of [...bucket]) {
        closeEntry(entry, 'turn_closed', true);
        if (entry.turnId) terminalTurnIds.add(String(entry.turnId));
      }
    }
  }

  function applyAssistantDone(turnId) {
    terminalTurnIds.add(turnId);
    const bucket = foregroundByTurn.get(turnId);
    if (!bucket) return;
    for (const entry of [...bucket]) closeEntry(entry, 'turn_closed', true);
  }

  function applyRecoveryTerminal(agentId) {
    closedAgents.add(agentId);
    const bucket = openChildByAgent.get(agentId);
    if (!bucket) return;
    for (const entry of [...bucket]) closeEntry(entry, 'agent_terminal');
  }

  function updateEntryTurn(entry, turnId) {
    if (!turnId) return;
    const nextTurn = String(turnId);
    if (entry.turnId === nextTurn) return;
    if (!recoveryAgentId(entry.receipt)) {
      removeFromBucket(foregroundByTurn, String(entry.turnId || ''), entry);
    }
    entry.turnId = nextTurn;
    if (!recoveryAgentId(entry.receipt)) {
      addToBucket(foregroundByTurn, nextTurn, entry);
    }
  }

  function applyReceiptState(entry, receipt, turnId) {
    const isWaiting = receipt.state === 'waiting';
    const nextAttempt = numericAttempt(receipt);
    if (!isWaiting) {
      entry.receipt = receipt;
      closeEntryState(entry, receipt.state, false);
      updateEntryTurn(entry, turnId);
      return;
    }
    const sameOuterTurn = !entry.turnId || !turnId || String(entry.turnId) === String(turnId);
    const turnBlocked = Boolean(
      (turnId && (terminalTurnIds.has(String(turnId)) || supersededStartTurnIds.has(String(turnId))))
        || (entry.turnClosed && sameOuterTurn)
    );
    if (entry.closed) {
      // Only cancelled/stopped cycles reopen on a strictly newer attempt of a
      // turn that itself has not finished; model_recovery_terminal closes one
      // observation so a fresh child waiting observation may open after it.
      const reopenable = entry.closedState === 'agent_terminal'
        || ((entry.closedState === 'cancelled' || entry.closedState === 'stopped')
          && nextAttempt != null && entry.closedAttempt != null && nextAttempt > entry.closedAttempt);
      if (turnBlocked || !reopenable) return;
    } else if (turnBlocked) {
      closeEntryState(entry, 'turn_closed', true);
      return;
    } else {
      const currentAttempt = numericAttempt(entry.receipt);
      if (currentAttempt != null && nextAttempt != null && nextAttempt < currentAttempt) return;
    }
    entry.receipt = receipt;
    entry.closed = false;
    entry.closedState = null;
    entry.turnClosed = false;
    updateEntryTurn(entry, turnId);
  }

  function applyReceiptToEntry(entry, receipt, turnId) {
    unindexEntry(entry);
    applyReceiptState(entry, receipt, turnId);
    if (!entry.closed && entry.receipt && entry.receipt.state === 'waiting') indexEntry(entry);
  }

  // Identity transitions between op-less and op-bearing wire forms of ONE
  // lineage share a single analyzer entry:
  // - An op-bearing terminal settles a unique open no-op waiting entry with the
  //   same attempt signature and owning turn (cold-remount mixed-form terminal).
  // - A no-op heartbeat/terminal settles a unique open op-keyed waiting entry on
  //   a byKey miss (mirror shape). For waiting heartbeats the retry deadlines
  //   must be close so two concurrent distinct operations never fuse.
  // Op-bearing waiting receipts never adopt into a no-op entry: a new op-keyed
  // waiting starts its own open lineage instead of hijacking an existing one.
  function adoptReceiptEntry(receipt, turnId, key) {
    if (!key) return false;
    const operationId = recoveryOperationId(receipt);
    if (operationId && receipt.state === 'waiting') return false;
    const existingForKey = byKey.get(key);
    if (existingForKey && existingForKey.receipt !== receipt) return false;
    const signature = recoveryAttemptSignature(receipt);
    if (!signature) return false;
    const pool = (operationId ? openNoOpAdoptBySignature : openOpAdoptBySignature).get(signature);
    if (!pool || pool.size === 0) return false;
    const candidates = [];
    for (const candidateEntry of pool) {
      if (!turnId || !candidateEntry.turnId || String(candidateEntry.turnId) === String(turnId)) {
        candidates.push(candidateEntry);
      }
    }
    if (candidates.length !== 1) return false;
    const candidate = candidates[0];
    if (!operationId && receipt.state === 'waiting') {
      const leftRetry = Number(receipt.next_retry_at_ms);
      const rightRetry = Number(candidate.receipt.next_retry_at_ms);
      if (Number.isFinite(leftRetry) && Number.isFinite(rightRetry)
          && Math.abs(leftRetry - rightRetry) > 5000) return false;
    }
    if (!operationId) {
      applyReceiptToEntry(candidate, { ...receipt, operation_id: recoveryOperationId(candidate.receipt) }, turnId);
      return true;
    }
    const oldKey = recoveryReceiptKey(candidate.receipt, candidate.turnId);
    if (byKey.has(key) && byKey.get(key) !== candidate) return false;
    if (oldKey && byKey.get(oldKey) === candidate) byKey.delete(oldKey);
    byKey.set(key, candidate);
    applyReceiptToEntry(candidate, receipt, turnId);
    return true;
  }

  function applyRecoveryReceipt(receipt, turnId) {
    const agentId = recoveryAgentId(receipt);
    if (receipt.state === 'waiting' && agentId) closedAgents.delete(agentId);
    const key = recoveryReceiptKey(receipt, turnId);
    const entry = key ? byKey.get(key) : null;
    if (entry) {
      applyReceiptToEntry(entry, receipt, turnId);
      return;
    }
    if (adoptReceiptEntry(receipt, turnId, key)) return;
    const created = {
      receipt,
      turnId: turnId ? String(turnId) : null,
      closed: false,
      closedState: null,
      closedAttempt: null,
      turnClosed: false,
    };
    entries.push(created);
    if (!agentId) addToBucket(foregroundByTurn, String(created.turnId || ''), created);
    if (key) byKey.set(key, created);
    applyReceiptToEntry(created, receipt, turnId);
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

  function matchEntry(receipt, turnId = null) {
    if (!receipt) return null;
    const turnFilter = nonEmptyStringOrNull(turnId);
    const agentId = recoveryAgentId(receipt);
    const operationId = recoveryOperationId(receipt);
    const matchesOuterTurn = entry => (
      !turnFilter || Boolean(agentId) || !entry.turnId || String(entry.turnId) === turnFilter
    );
    const key = recoveryReceiptKey(receipt, turnFilter);
    if (key) {
      const direct = byKey.get(key);
      if (direct && matchesOuterTurn(direct)) return direct;
    }
    const candidates = entries.filter(entry => {
      if (recoveryAgentId(entry.receipt) !== agentId) return false;
      if (!matchesOuterTurn(entry)) return false;
      const entryOperation = recoveryOperationId(entry.receipt);
      if (operationId && entryOperation) return operationId === entryOperation;
      return true;
    });
    if (!candidates.length) return null;
    const scoreOf = entry => (
      (recoveryAttempt(entry.receipt) === recoveryAttempt(receipt) ? 2 : 0)
      + (!entry.closed && entry.receipt.state === 'waiting' ? 1 : 0)
    );
    let best = candidates[0];
    let bestScore = scoreOf(best);
    for (let index = 1; index < candidates.length; index += 1) {
      const score = scoreOf(candidates[index]);
      if (score < bestScore) continue;
      best = candidates[index];
      bestScore = score;
    }
    return best;
  }

  return {
    entries,
    matchEntry,
    isReceiptClosed(receipt, turnId = null) {
      const entry = matchEntry(receipt, turnId);
      if (entry) return Boolean(entry.closed || entry.receipt.state !== 'waiting');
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
// outerTurnId, when supplied, is an OUTER timeline turn id; inner receipt.turn_id
// (engine/origin turn namespace) is never used as an outer timeline filter.
export function isRecoveryNoticeClosedInTimeline(receipt, timelineOrAnalysis, outerTurnId = null) {
  if (!receipt) return false;
  const analysis = Array.isArray(timelineOrAnalysis)
    ? analyzeRecoveryTimeline(timelineOrAnalysis)
    : timelineOrAnalysis;
  if (!analysis || typeof analysis.isReceiptClosed !== 'function') return false;
  return analysis.isReceiptClosed(receipt, outerTurnId || null);
}

export function filterUnclosedRecoveryItems(items, turnTimeline) {
  const analysis = analyzeRecoveryTimeline(turnTimeline);
  return (Array.isArray(items) ? items : []).filter(item => (
    isActiveRecoveryNotice(item) && !isRecoveryNoticeClosedInTimeline(item.modelRecovery, analysis)
  ));
}

// Merge prior transcript items with notices produced during an optimistic
// window without collapsing distinct owning turns: a current item is consumed
// at most once and no-op fallback matching carries turn_id disambiguation.
export function restoreChildRecoveryNotices(previous, current) {
  const prevList = Array.isArray(previous) ? previous : [];
  const currList = Array.isArray(current) ? current : [];
  const used = new Set();
  const itemTurn = item => (
    item?.recoveryTurnId || item?.turnId || recoveryTurnId(item?.modelRecovery) || null
  );
  const sameNotice = (left, right) => {
    const leftReceipt = left.modelRecovery;
    const rightReceipt = right.modelRecovery;
    if (recoveryAgentId(leftReceipt) !== recoveryAgentId(rightReceipt)) return false;
    const leftOp = recoveryOperationId(leftReceipt);
    const rightOp = recoveryOperationId(rightReceipt);
    if (leftOp || rightOp) return Boolean(leftOp && rightOp && leftOp === rightOp);
    const leftTurn = itemTurn(left);
    const rightTurn = itemTurn(right);
    if (leftTurn && rightTurn && leftTurn !== rightTurn) return false;
    const leftMax = recoveryMaxAttempts(leftReceipt);
    const rightMax = recoveryMaxAttempts(rightReceipt);
    if (leftMax && rightMax && leftMax !== rightMax) return false;
    return recoveryAttempt(leftReceipt) != null
      && recoveryAttempt(leftReceipt) === recoveryAttempt(rightReceipt);
  };
  const restored = prevList.map(item => {
    if (!item?.modelRecovery) return item;
    const index = currList.findIndex((candidate, i) => (
      !used.has(i) && Boolean(candidate?.modelRecovery) && sameNotice(item, candidate)
    ));
    if (index < 0) return item;
    used.add(index);
    return currList[index];
  });
  // Only unmatched recovery notices from the optimistic window are appended:
  // previous already carries the full prior transcript (user/assistant rows),
  // so appending every unmatched current row would duplicate the optimistic
  // transcript after a failed edit rollback.
  return [...restored, ...currList.filter((item, index) => !used.has(index) && Boolean(item?.modelRecovery))];
}

export function recoveryNotice(receipt, language) {
  const lang = languageFromLocaleTags(language, 'en');
  const copy = dict[lang]?.uiChat;
  if (!copy || !receipt || !['waiting', 'interrupted', 'recovered', 'cancelled', 'stopped'].includes(receipt.state)) return null;
  const next = new Date(Number(receipt.next_retry_at_ms));
  const time = next.getTime() > Date.now()
    ? next.toLocaleString(lang === 'zh' ? 'zh-CN' : lang === 'ja' ? 'ja-JP' : 'en-US') : '';
  const agentId = recoveryAgentId(receipt);
  const key = {
    waiting: agentId ? 'modelRecoveryChildWaiting' : 'modelRecoveryWaiting',
    interrupted: 'modelRecoveryInterrupted',
    cancelled: 'modelRecoveryCancelled',
    stopped: agentId ? 'modelRecoveryChildStopped' : 'modelRecoveryStopped',
  }[receipt.state];
  if (receipt.state === 'recovered') return '';
  const prefix = agentId ? copy.modelRecoveryAgent.replace('{agent}', () => agentId) : '';
  return prefix + copy[key].replace('{attempt}', () => String(receipt.attempt))
    .replace('{max}', () => String(receipt.max_attempts))
    .replace('{time}', () => time || copy.modelRecoveryUnknownTime);
}

function lastUserItemIndex(list) {
  let lastUserIndex = -1;
  for (let index = 0; index < list.length; index += 1) {
    if (list[index]?.type === 'user') lastUserIndex = index;
  }
  return lastUserIndex;
}

function isUpsertTargetMatch(item, index, context) {
  const { receipt, agentId, operationId, scopeTurn, segmentStart } = context;
  if (recoveryAgentId(item.modelRecovery) !== agentId) return false;
  const itemOp = recoveryOperationId(item.modelRecovery);
  if ((operationId || itemOp) && operationId !== itemOp) return false;
  const itemScope = nonEmptyStringOrNull(item.recoveryTurnId);
  if (itemScope && scopeTurn && itemScope !== scopeTurn) return false;
  // Untagged foreground item above the current turn's user bubble belongs
  // to an older turn and must not be overwritten by the current turn.
  if (scopeTurn && !itemScope && !agentId && index < segmentStart) return false;
  if (!operationId && !scopeTurn && !itemScope) {
    if (agentId) return recoveryTurnId(item.modelRecovery) === recoveryTurnId(receipt);
    return sameRecoveryReceiptIdentity(item.modelRecovery, receipt);
  }
  return true;
}

function findUpsertExistingIndex(list, context) {
  for (let index = list.length - 1; index >= 0; index -= 1) {
    const item = list[index];
    if (!item?.modelRecovery) continue;
    if (isUpsertTargetMatch(item, index, context)) return index;
  }
  return -1;
}

function shouldSkipExistingUpsert(existing, receipt) {
  if (receipt.state !== 'waiting') return false;
  const lastReceipt = existing.modelRecovery || {};
  const lastAttempt = numericAttempt(lastReceipt);
  const incomingAttempt = numericAttempt(receipt);
  if (lastReceipt.state !== 'waiting') {
    // Closed/settled notices never reopen on stale or same-attempt waits and
    // recovered episodes stay closed; cancelled/stopped reopen on a newer attempt.
    const reopenableState = lastReceipt.state === 'cancelled' || lastReceipt.state === 'stopped';
    const strictlyNewer = incomingAttempt != null && lastAttempt != null && incomingAttempt > lastAttempt;
    return !reopenableState || !strictlyNewer;
  }
  if (existing.legacyConversationOnly) return true;
  return lastAttempt != null && incomingAttempt != null && incomingAttempt < lastAttempt;
}

export function upsertRecoveryNotice(receipt, items, addItem, language, owningTurnId = null) {
  const text = recoveryNotice(receipt, language);
  if (text === null) return false;
  const list = Array.isArray(items) ? items : [];
  const scopeTurn = nonEmptyStringOrNull(owningTurnId);
  const agentId = recoveryAgentId(receipt);
  const operationId = recoveryOperationId(receipt);
  const lastUserIndex = lastUserItemIndex(list);
  const existingIndex = findUpsertExistingIndex(list, {
    receipt, agentId, operationId, scopeTurn, segmentStart: lastUserIndex + 1,
  });
  const existing = existingIndex >= 0 ? list[existingIndex] : null;
  if (!text) {
    if (existing) {
      existing.modelRecovery = receipt;
      existing.legacyConversationOnly = true;
    }
  } else if (existing) {
    if (shouldSkipExistingUpsert(existing, receipt)) return true;
    existing.text = text;
    existing.modelRecovery = receipt;
    existing.legacyConversationOnly = false;
    if (scopeTurn) existing.recoveryTurnId = scopeTurn;
  } else {
    const meta = { modelRecovery: receipt, turnErrorNotice: true };
    if (scopeTurn) meta.recoveryTurnId = scopeTurn;
    addItem(text, meta);
  }
  return true;
}

export function settleRecoveryNotices(items, status, error, language) {
  const outcome = String(status || '').toLowerCase();
  for (const item of items) {
    if (item?.modelRecovery?.state !== 'waiting') continue;
    // Detached children outlive a foreground turn. Only their own recovery or
    // terminal receipt can settle the notice, including its visibility.
    if (recoveryAgentId(item.modelRecovery)) continue;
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
  recoveryAgentId,
  sameRecoveryReceiptIdentity,
  analyzeRecoveryTimeline,
  // Deprecated (no in-repo callers) — kept only for the frozen classic-bridge
  // global contract; see the comment on the function itself.
  waitingRecoveryReceiptsFromTimeline,
  isRecoveryNoticeClosedInTimeline,
  filterUnclosedRecoveryItems,
};
