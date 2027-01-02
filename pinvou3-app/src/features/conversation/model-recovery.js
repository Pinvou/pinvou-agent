import { dict, languageFromLocaleTags } from '../../shared/i18n.js';

export function isActiveRecoveryNotice(item) {
  return !item?.legacyConversationOnly && item?.modelRecovery?.state === 'waiting';
}

export function isActiveChildRecoveryNotice(item) {
  return isActiveRecoveryNotice(item) && recoveryAgentId(item.modelRecovery) !== null;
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

// Adoption pools group open waiting entries by lineage (agent + max_attempts)
// plus outer turn filtering at lookup; attempt monotonicity is checked against
// the incoming receipt so an attempt N open wait can adopt an attempt N+1
// opposite-form terminal/heartbeat of the same lineage.
function recoveryAdoptionSignature(receipt) {
  return [recoveryAgentId(receipt) || '', recoveryMaxAttempts(receipt) || ''].join('\u0000');
}

function numericAttempt(receipt) {
  if (!receipt || receipt.attempt == null || receipt.attempt === '') return null;
  const value = Number(receipt.attempt);
  return Number.isFinite(value) ? value : null;
}

export function numericRetryAt(receipt) {
  if (!receipt || receipt.next_retry_at_ms == null || receipt.next_retry_at_ms === '') return null;
  const value = Number(receipt.next_retry_at_ms);
  return Number.isFinite(value) ? value : null;
}

function hasRegressiveDeadline(currentReceipt, incomingReceipt) {
  const currentRetry = numericRetryAt(currentReceipt);
  const incomingRetry = numericRetryAt(incomingReceipt);
  return currentRetry != null && incomingRetry != null && incomingRetry < currentRetry;
}

function isReopenableTerminalState(state) {
  return state === 'cancelled' || state === 'stopped';
}

function selectBestMatch(items, predicate, scoreOf) {
  let best = null;
  let bestScore = -1;
  let tiedEntries = [];
  for (const item of items) {
    if (!predicate(item)) continue;
    const score = scoreOf(item);
    if (score > bestScore) {
      best = item;
      bestScore = score;
      tiedEntries = [item];
    } else if (score === bestScore) {
      tiedEntries.push(item);
    }
  }
  if (!best) return { entry: null, tiedEntries: [] };
  return {
    entry: tiedEntries.length > 1 ? null : best,
    tiedEntries: tiedEntries.length > 1 ? tiedEntries : [],
  };
}

function receiptFallbackScore(entry, innerTurn, expectedAttempt, useInnerTurn) {
  let score = 0;
  // Canonical alias-aware reader (turn_id || turnId): a stored camelCase
  // receipt keeps the +4 inner-turn score exactly like its snake_case twin.
  if (useInnerTurn && innerTurn && recoveryTurnId(entry.receipt) === innerTurn) score += 4;
  if (expectedAttempt != null && recoveryAttempt(entry.receipt) === expectedAttempt) score += 2;
  if (!entry.closed && entry.receipt.state === 'waiting') score += 1;
  return score;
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
  const entriesByAgent = new Map();
  const terminalTurnIds = new Set();
  const supersededStartTurnIds = new Set();
  const knownTurnIds = new Set();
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
    const signature = recoveryAdoptionSignature(entry.receipt);
    const targetMap = recoveryOperationId(entry.receipt) ? openOpAdoptBySignature : openNoOpAdoptBySignature;
    addToBucket(targetMap, signature, entry);
  }

  function unindexEntry(entry) {
    const agentId = recoveryAgentId(entry.receipt);
    if (agentId) removeFromBucket(openChildByAgent, agentId, entry);
    else removeFromBucket(openForegroundByTurn, String(entry.turnId || ''), entry);
    const signature = recoveryAdoptionSignature(entry.receipt);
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
    for (const entry of [...bucket]) {
      if (entry.closed) {
        // Preserve the entry's terminal closedState ('recovered'/'interrupted'/
        // 'cancelled'/'stopped'), while still marking turnClosed so reopenable
        // terminals cannot reopen on a finished turn via null/local turn ids.
        entry.turnClosed = true;
        continue;
      }
      closeEntry(entry, 'turn_closed', true);
    }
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
    knownTurnIds.add(nextTurn);
    if (entry.turnId === nextTurn) return;
    const agentId = recoveryAgentId(entry.receipt);
    if (!agentId) {
      removeFromBucket(foregroundByTurn, String(entry.turnId || ''), entry);
      const oldKey = `turn\u0000\u0000${entry.turnId || ''}`;
      const nextKey = `turn\u0000\u0000${nextTurn}`;
      if (byKey.get(oldKey) === entry && !byKey.has(nextKey)) {
        byKey.delete(oldKey);
        byKey.set(nextKey, entry);
      }
    }
    entry.turnId = nextTurn;
    if (!agentId) {
      addToBucket(foregroundByTurn, nextTurn, entry);
    }
  }

  function applyReceiptState(entry, receipt, turnId) {
    const isWaiting = receipt.state === 'waiting';
    const nextAttempt = numericAttempt(receipt);
    const currentAttempt = numericAttempt(entry.receipt);
    if (!isWaiting) {
      // `recovered` confirms the operation succeeded and always settles the open
      // notice. `interrupted`/`recovered` are episode-final: an equal/lower-
      // attempt stopped/cancelled row must not overwrite that finality, re-show
      // a hidden card, or unlock a later reopen. A lower-attempt terminal is
      // stale against a higher attempt.
      if (receipt.state !== 'recovered') {
        const existingFinal = entry.closed
          && (entry.closedState === 'recovered' || entry.closedState === 'interrupted');
        if (existingFinal && (currentAttempt == null || nextAttempt == null || nextAttempt <= currentAttempt)) {
          return false;
        }
        if (currentAttempt != null && nextAttempt != null && nextAttempt < currentAttempt) return false;
      }
      entry.receipt = receipt;
      closeEntryState(entry, receipt.state, false);
      updateEntryTurn(entry, turnId);
      return true;
    }
    const sameOuterTurn = !entry.turnId || !turnId || String(entry.turnId) === String(turnId);
    const turnBlocked = Boolean(
      (turnId && (terminalTurnIds.has(String(turnId)) || supersededStartTurnIds.has(String(turnId))))
        || (entry.turnClosed && sameOuterTurn)
    );
    if (entry.closed) {
      // Only cancelled/stopped cycles reopen on a strictly newer attempt of a
      // turn that itself has not finished (recovered/interrupted are episode
      // final, matching forwarder tombstones); model_recovery_terminal closes
      // one observation so a fresh child waiting observation may open after it
      // only on an equal or newer attempt when the attempt is known.
      const terminalAttempt = entry.closedAttempt == null ? null : entry.closedAttempt;
      // A new child waiting observation after model_recovery_terminal may open
      // at the same attempt (new observation of the same agent), but never at a
      // stale lower attempt that would regress the closed lineage.
      const advancesTerminal = terminalAttempt == null || nextAttempt == null || nextAttempt >= terminalAttempt;
      const reopenable = (entry.closedState === 'agent_terminal' && advancesTerminal)
        || (isReopenableTerminalState(entry.closedState)
          && nextAttempt != null && terminalAttempt != null && nextAttempt > terminalAttempt);
      if (turnBlocked || !reopenable) return false;
    } else if (turnBlocked && recoveryAgentId(entry.receipt) === null) {
      // Open-entry turn termination only settles FOREGROUND waits. An
      // agent-scoped entry is exempt (mirroring applyAssistantDone, which
      // deliberately leaves children open): a detached child outlives the
      // foreground turn, so its next receipt adopts in place — newer state
      // wins instead of closing the entry and dropping the heartbeat.
      closeEntryState(entry, 'turn_closed', true);
      return false;
    } else {
      if (currentAttempt != null && nextAttempt != null && nextAttempt < currentAttempt) return false;
      if (currentAttempt != null && nextAttempt === currentAttempt
          && hasRegressiveDeadline(entry.receipt, receipt)) return false;
    }
    entry.receipt = receipt;
    entry.closed = false;
    entry.closedState = null;
    entry.turnClosed = false;
    updateEntryTurn(entry, turnId);
    return true;
  }

  function applyReceiptToEntry(entry, receipt, turnId) {
    unindexEntry(entry);
    const accepted = applyReceiptState(entry, receipt, turnId);
    // Clear the child agent terminal tombstone only after a waiting observation
    // is actually accepted into an entry; a stale rejected wait must not flip
    // unmatched closed queries back to open.
    if (accepted && receipt.state === 'waiting') {
      const agentId = recoveryAgentId(receipt);
      if (agentId) closedAgents.delete(agentId);
    }
    if (!entry.closed && entry.receipt && entry.receipt.state === 'waiting') indexEntry(entry);
    return accepted;
  }

  function openEntriesOnOuterTurn(agentId, turnId) {
    const turnKey = turnId == null ? '' : String(turnId);
    if (agentId) {
      const openForAgent = openChildByAgent.get(agentId);
      if (!openForAgent) return [];
      return [...openForAgent].filter(entry => String(entry.turnId || '') === turnKey);
    }
    return [...(openForegroundByTurn.get(turnKey) || [])];
  }

  // Cross-form adoption is only for mid-wait wire-identity transitions of ONE
  // lineage on the same non-null outer turn, and only while that candidate is
  // the single open lineage on that (agent_id, outerTurnId):
  // - An op-bearing non-waiting terminal settles a unique open no-op waiting
  //   entry with the same lineage (agent + max_attempts) and monotonic attempt
  //   (cold-remount mixed-form terminal).
  // - An op-less waiting heartbeat may mirror a unique open op-keyed waiting
  //   entry when retry deadlines are within 5s (preserving its operation_id).
  // Op-bearing waiting receipts never adopt into a no-op entry, and op-less
  // non-waiting terminals NEVER adopt an op-bearing lineage: an op-less child
  // terminal with operation_id omitted is an unmatched passthrough from the
  // backend and must not close a sibling operation's wait.
  function adoptReceiptEntry(receipt, turnId, key) {
    if (!key || !turnId) return false;
    const operationId = recoveryOperationId(receipt);
    const isWaiting = receipt.state === 'waiting';
    if (operationId && isWaiting) return false;
    if (!operationId && !isWaiting) return false;
    const incomingAttempt = numericAttempt(receipt);
    if (incomingAttempt == null) return false;
    const signature = recoveryAdoptionSignature(receipt);
    const pool = (operationId ? openNoOpAdoptBySignature : openOpAdoptBySignature).get(signature);
    if (!pool || pool.size === 0) return false;
    const agentId = recoveryAgentId(receipt);
    const candidates = [];
    for (const candidateEntry of pool) {
      if (candidateEntry.turnId == null || String(candidateEntry.turnId) !== String(turnId)) continue;
      // Monotonic lineage adoption: candidate attempt N may be adopted by an
      // attempt N or higher opposite-form receipt, never by a stale lower one.
      const candidateAttempt = numericAttempt(candidateEntry.receipt);
      if (candidateAttempt == null || candidateAttempt > incomingAttempt) continue;
      candidates.push(candidateEntry);
    }
    if (candidates.length !== 1) return false;
    const candidate = candidates[0];
    if (openEntriesOnOuterTurn(agentId, turnId).length !== 1) return false;
    if (!operationId && isWaiting) {
      const leftRetry = numericRetryAt(receipt);
      const rightRetry = numericRetryAt(candidate.receipt);
      if (leftRetry != null && rightRetry != null && Math.abs(leftRetry - rightRetry) > 5000) return false;
    }
    if (!operationId) {
      applyReceiptToEntry(candidate, { ...receipt, operation_id: recoveryOperationId(candidate.receipt) }, turnId);
      return true;
    }
    const oldKey = recoveryReceiptKey(candidate.receipt, candidate.turnId);
    if (oldKey && byKey.get(oldKey) === candidate) byKey.delete(oldKey);
    byKey.set(key, candidate);
    applyReceiptToEntry(candidate, receipt, turnId);
    return true;
  }

  function applyRecoveryReceipt(receipt, turnId) {
    const agentId = recoveryAgentId(receipt);
    const key = recoveryReceiptKey(receipt, turnId);
    const entry = key ? byKey.get(key) : null;
    if (entry) {
      applyReceiptToEntry(entry, receipt, turnId);
      return;
    }
    if (adoptReceiptEntry(receipt, turnId, key)) return;
    if (receipt.state !== 'waiting' && !recoveryOperationId(receipt)) {
      if (agentId) {
        // Unmatched op-less child terminal: no positive lineage target, so record
        // nothing (mirrors live upsertRecoveryNotice ignoring it) and leave all
        // open lineages untouched.
        return;
      }
      // Anonymous op-less foreground terminal with no turn-keyed target: when
      // an op-bearing foreground wait is still open on this turn it is an
      // unmatched passthrough, not a new visible interrupted lineage (mirrors
      // live upsert suppression and keeps hydrate parity).
      const openOpForeground = openEntriesOnOuterTurn(null, turnId)
        .some(entry => !entry.closed && entry.receipt.state === 'waiting' && recoveryOperationId(entry.receipt));
      if (openOpForeground) return;
    }
    const created = {
      receipt,
      turnId: turnId ? String(turnId) : null,
      closed: false,
      closedState: null,
      closedAttempt: null,
      turnClosed: false,
    };
    entries.push(created);
    addToBucket(entriesByAgent, agentId || '', created);
    if (!agentId) addToBucket(foregroundByTurn, String(created.turnId || ''), created);
    if (key) byKey.set(key, created);
    applyReceiptToEntry(created, receipt, turnId);
  }

  function applyEvent(event) {
    if (!event) return;
    const turnId = event.turn_id ? String(event.turn_id) : null;
    if (turnId) knownTurnIds.add(turnId);
    if (event.event === 'user_start' && turnId) {
      applyUserStart(turnId);
      return;
    }
    if (event.event === 'assistant_done' && turnId) {
      applyAssistantDone(turnId);
      return;
    }
    if (event.event === 'model_recovery_terminal' && event.agent_id != null && event.agent_id !== '') {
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

  // Positive lookup for a receipt's analyzer entry:
  // - An op-bearing receipt resolves only by exact operation_id (byKey hit
  //   regardless of outer turn namespace, else same-operation fallback with
  //   exact outer turn match when turnFilter is given) and NEVER binds to an
  //   op-less or different-op entry on key miss.
  // - An op-less receipt matches by exact no-op outer-turn key, else a fallback
  //   scored by inner turn_id / attempt / openness; ties across distinct
  //   lineages return null instead of guessing an unrelated entry.
  function resolveMatch(receipt, turnId = null) {
    if (!receipt) return { entry: null, tiedEntries: [] };
    const turnFilter = nonEmptyStringOrNull(turnId);
    const agentId = recoveryAgentId(receipt);
    const operationId = recoveryOperationId(receipt);
    const agentKey = agentId || '';
    const matchesTurn = entry => !turnFilter
      || (entry.turnId != null && String(entry.turnId) === turnFilter);
    if (operationId) {
      const direct = byKey.get(`op\u0000${agentKey}\u0000${operationId}`);
      if (direct) return { entry: direct, tiedEntries: [] };
    } else if (turnFilter) {
      const direct = byKey.get(`turn\u0000${agentKey}\u0000${turnFilter}`);
      if (direct) return { entry: direct, tiedEntries: [] };
    }
    const pool = [...(entriesByAgent.get(agentKey) || [])];
    const innerTurn = nonEmptyStringOrNull(receipt.turn_id);
    const expectedAttempt = recoveryAttempt(receipt);
    if (operationId) {
      return selectBestMatch(
        pool,
        entry => recoveryOperationId(entry.receipt) === operationId && matchesTurn(entry),
        entry => receiptFallbackScore(entry, innerTurn, expectedAttempt, false),
      );
    }
    if (turnFilter) {
      const strict = selectBestMatch(
        pool,
        matchesTurn,
        entry => receiptFallbackScore(entry, innerTurn, expectedAttempt, true),
      );
      if (strict.entry || strict.tiedEntries.length) return strict;
      // Classic bridges stamp cached notices with local ui_* turn ids while the
      // disk timeline uses backend turn_* ids. When the filter turn id is not a
      // turn known to this analysis, retry namespace-independent on any real
      // outer turn entry with compatible inner identity (unique match or tie).
      if (knownTurnIds.has(turnFilter)) return { entry: null, tiedEntries: [] };
      const expectedMaxAttempts = recoveryMaxAttempts(receipt);
      const compatible = pool.filter(entry => (
        entry.turnId != null
          && String(entry.turnId) !== turnFilter
          && (!innerTurn || !recoveryTurnId(entry.receipt) || recoveryTurnId(entry.receipt) === innerTurn)
          && (expectedMaxAttempts == null || recoveryMaxAttempts(entry.receipt) == null
            || recoveryMaxAttempts(entry.receipt) === expectedMaxAttempts)
      ));
      // Prefer open waiting candidates: a closed older attempt must not hide a
      // currently open retry lineage. Ambiguous ties among open candidates fail
      // open via isReceiptClosed's all-closed tie rule.
      const openCandidates = compatible.filter(entry => !entry.closed && entry.receipt.state === 'waiting');
      const fallbackPool = openCandidates.length ? openCandidates : compatible;
      return selectBestMatch(
        fallbackPool,
        () => true,
        entry => receiptFallbackScore(entry, innerTurn, expectedAttempt, true),
      );
    }
    return selectBestMatch(
      pool,
      () => true,
      entry => receiptFallbackScore(entry, innerTurn, expectedAttempt, true),
    );
  }

  function matchEntry(receipt, turnId = null) {
    return resolveMatch(receipt, turnId).entry;
  }

  function isTurnTerminated(turnId) {
    const id = nonEmptyStringOrNull(turnId);
    return Boolean(id && (terminalTurnIds.has(id) || supersededStartTurnIds.has(id)));
  }

  return {
    entries,
    matchEntry,
    isReceiptClosed(receipt, turnId = null) {
      if (!receipt) return false;
      const turnFilter = nonEmptyStringOrNull(turnId);
      const resolution = resolveMatch(receipt, turnFilter);
      const entry = resolution.entry;
      const agentId = recoveryAgentId(receipt);
      if (!entry && resolution.tiedEntries.length) {
        // Ambiguous untagged fallback: fail closed only when every tied
        // candidate is already closed; any open candidate stays fail-open.
        return resolution.tiedEntries.every(candidate => (
          candidate.closed || candidate.receipt.state !== 'waiting'
            || (!agentId && isTurnTerminated(candidate.turnId || turnFilter))
        ));
      }
      if (entry) {
        if (entry.closed) {
          // Query/apply parity for the closure consult (round-35 P2-8): the
          // analyzer's APPLY path reopens a cancelled/stopped entry on a
          // strictly newer attempt (the forwarder admits that rewait — see
          // forwarder.rs cancelled_and_stopped_receipts_allow_same_operation_
          // reopen), but the frontend never records child receipts, so the
          // consult analyzes the saved closure WITHOUT the new row and used
          // to report the saved closure as final, suppressing the legitimate
          // attempt-N+1 card. Mirror the closed-entry reopen rule by attempt
          // and closure kind: cancelled/stopped reopen on a strictly newer
          // attempt, recovered/interrupted stay episode final, and any
          // non-waiting query stays closure evidence. Stale replays (same or
          // lower attempt) stay rejected, and a turn-blocked entry cannot
          // reopen. The agent_terminal query rule keeps its pinned stricter
          // behavior (an equal-attempt replay of the consumed receipt stays
          // closed — recovery_review_gaps Finding 7).
          if (receipt.state === 'waiting'
            && isReopenableTerminalState(entry.closedState)
            && !entry.turnClosed) {
            const closedAttempt = entry.closedAttempt;
            const nextAttempt = numericAttempt(receipt);
            const turnBlocked = Boolean(turnFilter && isTurnTerminated(turnFilter));
            if (!turnBlocked
              && closedAttempt != null && nextAttempt != null && nextAttempt > closedAttempt) {
              return false;
            }
          }
          return true;
        }
        if (entry.receipt.state !== 'waiting') return true;
        if (!agentId && isTurnTerminated(entry.turnId || turnFilter)) return true;
        return false;
      }
      // Foreground receipts whose owning outer turn already finished (or was
      // superseded by a later user_start) are closed even when their own
      // model_recovery row was never persisted.
      if (!agentId) {
        return isTurnTerminated(turnFilter || receipt.turn_id);
      }
      // Fail open for child op-bearing receipts with no matching entry: disk
      // timeline lags live receipts, so closedAgents or a prior agent terminal
      // must not drop a brand-new operation's live wait.
      if (recoveryOperationId(receipt)) return false;
      return closedAgents.has(agentId);
    },
    waitingForegroundEntries,
    waitingForegroundReceipts() {
      return waitingForegroundEntries().map(entry => entry.receipt);
    },
  };
}

// Build display items for unclosed persisted foreground waiting rows so classic
// bridges can reconstruct them on a cold reopen (no cached live buffer). Closed
// rows and child groups never materialize as foreground items.
export function persistedForegroundRecoveryItems(timelineOrAnalysis, language) {
  const analysis = Array.isArray(timelineOrAnalysis)
    ? analyzeRecoveryTimeline(timelineOrAnalysis)
    : timelineOrAnalysis;
  if (!analysis || typeof analysis.waitingForegroundEntries !== 'function') return [];
  const items = [];
  for (const entry of analysis.waitingForegroundEntries()) {
    const receipt = entry.receipt;
    const text = recoveryNotice(receipt, language);
    if (!text) continue;
    const item = { type: 'system', text, modelRecovery: receipt, turnErrorNotice: true };
    if (entry.turnId) item.recoveryTurnId = String(entry.turnId);
    items.push(item);
  }
  return items;
}

// isReceiptClosed handles foreground (assistant_done / next user_start / terminal
// receipt) and child (model_recovery_terminal / non-waiting receipt, never root
// assistant_done) closure rules, so classic bridges and hydration share one gate.
// outerTurnId, when supplied, is an OUTER timeline turn id. When it is not
// supplied, the foreground no-entry path falls back to the receipt's INNER
// turn_id as a proxy filter (isTurnTerminated below): a local/inner id is
// normally absent from the outer-namespace terminal/superseded sets so the
// proxy fails open, and backend foreground receipts embed the owning turn id
// so the fallback usually matches — it is not a namespace-accurate filter.
export function isRecoveryNoticeClosedInTimeline(receipt, timelineOrAnalysis, outerTurnId = null) {
  if (!receipt) return false;
  const analysis = Array.isArray(timelineOrAnalysis)
    ? analyzeRecoveryTimeline(timelineOrAnalysis)
    : timelineOrAnalysis;
  if (!analysis || typeof analysis.isReceiptClosed !== 'function') return false;
  return analysis.isReceiptClosed(receipt, outerTurnId || null);
}

export function filterUnclosedRecoveryItems(items, timelineOrAnalysis, options = null) {
  const active = (Array.isArray(items) ? items : []).filter(isActiveRecoveryNotice);
  if (!active.length) return [];
  const precomputed = (timelineOrAnalysis && !Array.isArray(timelineOrAnalysis)
      && typeof timelineOrAnalysis.isReceiptClosed === 'function')
    ? timelineOrAnalysis
    : (options && typeof options.isReceiptClosed === 'function' ? options : options?.analysis);
  const analysis = precomputed
    || analyzeRecoveryTimeline(Array.isArray(timelineOrAnalysis) ? timelineOrAnalysis : []);
  return active.filter(item => {
    const optionTurn = typeof options?.outerTurnId === 'function'
      ? options.outerTurnId(item)
      : options?.outerTurnId;
    const outerTurnId = nonEmptyStringOrNull(optionTurn) || nonEmptyStringOrNull(item.recoveryTurnId) || nonEmptyStringOrNull(item.turnId);
    return !isRecoveryNoticeClosedInTimeline(item.modelRecovery, analysis, outerTurnId);
  });
}

function recoveryItemOuterTurn(item) {
  return nonEmptyStringOrNull(item?.recoveryTurnId) || nonEmptyStringOrNull(item?.turnId);
}

function strictRecoveryItemMatch(left, right) {
  const leftReceipt = left.modelRecovery;
  const rightReceipt = right.modelRecovery;
  if (recoveryAgentId(leftReceipt) !== recoveryAgentId(rightReceipt)) return false;
  const leftOp = recoveryOperationId(leftReceipt);
  const rightOp = recoveryOperationId(rightReceipt);
  if (leftOp || rightOp) return Boolean(leftOp && rightOp && leftOp === rightOp);
  const leftOuter = recoveryItemOuterTurn(left);
  const rightOuter = recoveryItemOuterTurn(right);
  if (leftOuter || rightOuter) return Boolean(leftOuter && rightOuter && leftOuter === rightOuter);
  if (recoveryTurnId(leftReceipt) !== recoveryTurnId(rightReceipt)) return false;
  if (recoveryMaxAttempts(leftReceipt) !== recoveryMaxAttempts(rightReceipt)) return false;
  if (recoveryAgentId(leftReceipt) !== null) return true;
  return recoveryAttempt(leftReceipt) != null
    && recoveryAttempt(leftReceipt) === recoveryAttempt(rightReceipt);
}

function crossFormRecoveryItemMatch(left, right) {
  const leftReceipt = left.modelRecovery;
  const rightReceipt = right.modelRecovery;
  if (recoveryAgentId(leftReceipt) !== recoveryAgentId(rightReceipt)) return false;
  const leftOp = recoveryOperationId(leftReceipt);
  const rightOp = recoveryOperationId(rightReceipt);
  // Cross-form means exactly one side carries an operation_id. Two distinct
  // operation ids are different lineages and two op-less receipts are not
  // cross-form (strict matching handles them).
  if (Boolean(leftOp) === Boolean(rightOp)) return false;
  const leftOuter = recoveryItemOuterTurn(left);
  const rightOuter = recoveryItemOuterTurn(right);
  if (leftOuter || rightOuter) {
    if (!leftOuter || !rightOuter || leftOuter !== rightOuter) return false;
  } else {
    // Without an owning outer turn, require an explicit matching inner turn so
    // concurrent child lineages on the same agent are never conflated.
    const leftInner = recoveryTurnId(leftReceipt);
    const rightInner = recoveryTurnId(rightReceipt);
    if (!leftInner || !rightInner || leftInner !== rightInner) return false;
  }
  if (recoveryMaxAttempts(leftReceipt) !== recoveryMaxAttempts(rightReceipt)) return false;
  const leftAttempt = numericAttempt(leftReceipt);
  const rightAttempt = numericAttempt(rightReceipt);
  if (leftAttempt == null || rightAttempt == null) return false;
  // Same cross-form lineage across retry attempts (attempt N -> N+1) matches
  // so rollback dedupe/merge never duplicates one lineage's two wire forms,
  // but never in a regressive direction (concurrent/older attempts must not
  // steal a newer lineage when outer turn scoping is absent).
  return leftAttempt <= rightAttempt;
}

function matchRestoredNotice(item, currList, used) {
  const exactIndex = currList.findIndex((candidate, i) => (
    !used.has(i) && Boolean(candidate?.modelRecovery) && strictRecoveryItemMatch(item, candidate)
  ));
  if (exactIndex >= 0) return exactIndex;
  const crossIndices = [];
  currList.forEach((candidate, i) => {
    if (!used.has(i) && candidate?.modelRecovery && crossFormRecoveryItemMatch(item, candidate)) crossIndices.push(i);
  });
  return crossIndices.length === 1 ? crossIndices[0] : -1;
}

// Rollback merge for optimistic edits: start from previous items in their exact
// positions (never append rebuilt user/assistant/streaming items from current),
// substitute a matching recovery item from current when one positively matches,
// and append only unmatched ACTIVE CHILD recovery notices that arrived during
// the optimistic window. Matching is strict/transitive (exact outer turn or
// exact operation_id first, unambiguous cross-form fallback second, and strict
// non-wildcard turn/attempt identity for untagged items) so historical cards are
// never stolen or duplicated.
export function restoreChildRecoveryNotices(previous, current) {
  const prevList = Array.isArray(previous) ? previous : [];
  const currList = Array.isArray(current) ? current : [];
  const used = new Set();
  const restored = prevList.map(item => {
    if (!item?.modelRecovery) return item;
    const index = matchRestoredNotice(item, currList, used);
    if (index < 0) return item;
    used.add(index);
    return currList[index];
  });
  const appended = [];
  currList.forEach((item, index) => {
    if (used.has(index) || !isActiveChildRecoveryNotice(item)) return;
    const duplicate = [...restored, ...appended].some(existing => (
      Boolean(existing?.modelRecovery)
        && (strictRecoveryItemMatch(existing, item) || crossFormRecoveryItemMatch(existing, item))
    ));
    if (!duplicate) appended.push(item);
  });
  return [...restored, ...appended];
}

export function recoveryNotice(receipt, language) {
  const lang = languageFromLocaleTags(language, 'en');
  const copy = dict[lang]?.uiChat;
  if (!copy || !receipt || !['waiting', 'interrupted', 'recovered', 'cancelled', 'stopped'].includes(receipt.state)) return null;
  const next = new Date(Number(receipt.next_retry_at_ms));
  const time = next.getTime() > Date.now()
    ? next.toLocaleString(lang === 'zh' ? 'zh-CN' : lang === 'ja' ? 'ja-JP' : 'en-US') : '';
  const agentId = recoveryAgentId(receipt);
  const hasAgent = agentId !== null;
  const key = {
    waiting: hasAgent ? 'modelRecoveryChildWaiting' : 'modelRecoveryWaiting',
    interrupted: 'modelRecoveryInterrupted',
    cancelled: 'modelRecoveryCancelled',
    stopped: hasAgent ? 'modelRecoveryChildStopped' : 'modelRecoveryStopped',
  }[receipt.state];
  if (receipt.state === 'recovered') return '';
  const prefix = hasAgent ? copy.modelRecoveryAgent.replace('{agent}', () => agentId) : '';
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
  if (operationId || itemOp) {
    // operation_id identifies the operation globally; outer recoveryTurnId
    // namespaces (local ui_* vs backend turn_*) may differ after hydration.
    return Boolean(operationId && itemOp && operationId === itemOp);
  }
  const itemScope = nonEmptyStringOrNull(item.recoveryTurnId);
  if (itemScope && scopeTurn && itemScope !== scopeTurn) return false;
  // Untagged foreground item above the current turn's user bubble belongs
  // to an older turn and must not be overwritten by the current turn.
  if (scopeTurn && !itemScope && !agentId && index < segmentStart) return false;
  if (!scopeTurn && !itemScope) {
    if (agentId) {
      return recoveryTurnId(item.modelRecovery) === recoveryTurnId(receipt);
    }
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

// Tightly scoped cross-form fallback for NON-WAITING closure receipts whose
// operation_id form changed relative to an open waiting card. Closes at most
// one unambiguous open waiting lineage in the owning turn scope and NEVER
// closes when two or more distinct operation_id lineages are open in scope.
function inClosureFallbackScope(index, itemScope, agentId, scopeTurn, segmentStart, innerTurn) {
  if (agentId) {
    const childScope = `agent:${agentId}`;
    return !(scopeTurn && itemScope && itemScope !== scopeTurn && itemScope !== childScope && itemScope !== innerTurn);
  }
  if (scopeTurn && itemScope !== scopeTurn) return false;
  if (scopeTurn && !itemScope && index < segmentStart) return false;
  return !(!scopeTurn && itemScope);
}

function findClosureFallbackIndex(list, context) {
  const { receipt, agentId, operationId, scopeTurn, segmentStart } = context;
  const innerTurn = recoveryTurnId(receipt);
  const openOpIds = new Set();
  const candidates = [];
  for (let index = 0; index < list.length; index += 1) {
    const item = list[index];
    if (!isActiveRecoveryNotice(item) || recoveryAgentId(item.modelRecovery) !== agentId) continue;
    const itemScope = nonEmptyStringOrNull(item.recoveryTurnId);
    if (!inClosureFallbackScope(index, itemScope, agentId, scopeTurn, segmentStart, innerTurn)) continue;
    const itemOp = recoveryOperationId(item.modelRecovery);
    if (itemOp) openOpIds.add(itemOp);
    if (operationId && itemOp && itemOp !== operationId) continue;
    // Op-less terminals are unmatched anonymous passthroughs (foreground or
    // child); they must never close an op-bearing card/lineage.
    if (!operationId && itemOp) continue;
    if (innerTurn && recoveryTurnId(item.modelRecovery)
        && innerTurn !== recoveryTurnId(item.modelRecovery)) continue;
    candidates.push(index);
  }
  if (candidates.length !== 1 || openOpIds.size > 1) return -1;
  return candidates[0];
}

function findUpsertTargetIndex(list, context) {
  const direct = findUpsertExistingIndex(list, context);
  if (direct >= 0 || context.receipt.state === 'waiting') return direct;
  return findClosureFallbackIndex(list, context);
}

function shouldSkipExistingUpsert(existing, receipt) {
  const lastReceipt = existing.modelRecovery || {};
  const lastAttempt = numericAttempt(lastReceipt);
  const incomingAttempt = numericAttempt(receipt);
  if (receipt.state !== 'waiting') {
    if (receipt.state === 'recovered') return false;
    const existingFinal = lastReceipt.state === 'recovered' || lastReceipt.state === 'interrupted';
    if (existingFinal && (lastAttempt == null || incomingAttempt == null || incomingAttempt <= lastAttempt)) {
      return true;
    }
    return lastAttempt != null && incomingAttempt != null && incomingAttempt < lastAttempt;
  }
  if (lastReceipt.state !== 'waiting') {
    // Closed/settled notices never reopen on stale or same-attempt waits and
    // recovered/interrupted episodes stay closed; cancelled/stopped reopen on
    // a strictly newer attempt.
    const reopenableState = isReopenableTerminalState(lastReceipt.state);
    const strictlyNewer = incomingAttempt != null && lastAttempt != null && incomingAttempt > lastAttempt;
    return !reopenableState || !strictlyNewer;
  }
  if (existing.legacyConversationOnly) return true;
  if (lastAttempt != null && incomingAttempt != null) {
    if (incomingAttempt < lastAttempt) return true;
    if (incomingAttempt === lastAttempt && hasRegressiveDeadline(lastReceipt, receipt)) return true;
  }
  return false;
}

function isUnmatchedOpLessChildTerminal(receipt, agentId, operationId) {
  // Unmatched op-less child non-waiting receipt (no matching no-op card and no
  // single-lineage closure target): ignore consistently with the analyzer so
  // no phantom stopped/interrupted bubble appears beside open op waits.
  return Boolean(agentId && !operationId);
}

function isUnmatchedAnonymousTerminalPassthrough(list, receipt, agentId, scopeTurn, lastUserIndex) {
  // Anonymous op-less foreground terminal: when an op-bearing foreground wait
  // is open in scope, this is an unmatched passthrough (not a second visible
  // interrupted card); ignore it consistently with hydration/analyzer.
  if (agentId || recoveryOperationId(receipt)) return false;
  const innerTurn = recoveryTurnId(receipt);
  return list.some((item, index) => (
    isActiveRecoveryNotice(item)
      && recoveryAgentId(item.modelRecovery) === null
      && Boolean(recoveryOperationId(item.modelRecovery))
      && inClosureFallbackScope(index, nonEmptyStringOrNull(item.recoveryTurnId), agentId, scopeTurn, lastUserIndex + 1, innerTurn)
  ));
}

function isClosedLineageReopen(receipt, operationId, closureTimelineOrAnalysis, scopeTurn) {
  // Waiting receipts only: a non-waiting receipt is itself closure evidence
  // (the live lane appends its own row to the same timeline before this call),
  // and op-less verdicts (turn-terminated / agent tombstone) are unreliable
  // for live receipts in the disk-lag window, so both stay fail-open here.
  return receipt.state === 'waiting' && Boolean(operationId)
    && Boolean(closureTimelineOrAnalysis)
    && isRecoveryNoticeClosedInTimeline(receipt, closureTimelineOrAnalysis, scopeTurn);
}

export function upsertRecoveryNotice(receipt, items, addItem, language, owningTurnId = null, closureTimelineOrAnalysis = null) {
  const text = recoveryNotice(receipt, language);
  if (text === null) return false;
  const list = Array.isArray(items) ? items : [];
  const scopeTurn = nonEmptyStringOrNull(owningTurnId);
  const agentId = recoveryAgentId(receipt);
  const operationId = recoveryOperationId(receipt);
  const lastUserIndex = lastUserItemIndex(list);
  const context = { receipt, agentId, operationId, scopeTurn, segmentStart: lastUserIndex + 1 };
  const existingIndex = findUpsertTargetIndex(list, context);
  const existing = existingIndex >= 0 ? list[existingIndex] : null;
  if (!existing && receipt.state !== 'waiting') {
    if (isUnmatchedOpLessChildTerminal(receipt, agentId, operationId)) return true;
    if (isUnmatchedAnonymousTerminalPassthrough(list, receipt, agentId, scopeTurn, lastUserIndex)) return true;
  }
  if (!text) {
    if (existing) {
      if (shouldSkipExistingUpsert(existing, receipt)) return true;
      existing.modelRecovery = receipt;
      existing.legacyConversationOnly = true;
      if (scopeTurn && recoveryAgentId(receipt) === null) existing.recoveryTurnId = scopeTurn;
    }
  } else if (existing) {
    if (shouldSkipExistingUpsert(existing, receipt)) return true;
    existing.text = text;
    existing.modelRecovery = receipt;
    existing.legacyConversationOnly = false;
    if (scopeTurn && (recoveryAgentId(receipt) === null || existing.recoveryTurnId === scopeTurn)) {
      existing.recoveryTurnId = scopeTurn;
    }
  } else {
    // Closed-lineage reopen guard: across hydration the item layer loses an
    // episode's finality (hidden recovered/interrupted items are not
    // preserved), so a stale/replayed op-bearing waiting receipt for a
    // lineage the authoritative timeline already settled would re-open as a
    // visible card the timeline contradicts. Consult the shared closure
    // analyzer first (isClosedLineageReopen).
    if (isClosedLineageReopen(receipt, operationId, closureTimelineOrAnalysis, scopeTurn)) {
      return true;
    }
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
    if (recoveryAgentId(item.modelRecovery) !== null) continue;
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
// isActiveRecoveryNotice stays a module export (used internally within this
// module) but is not on this global surface: no bridge or listener resolves
// it via the global.
globalThis.PinvouModelRecovery = {
  recoveryNotice,
  upsertRecoveryNotice,
  settleRecoveryNotices,
  settleRecoveryEvent,
  isActiveChildRecoveryNotice,
  restoreChildRecoveryNotices,
  recoveryAgentId,
  sameRecoveryReceiptIdentity,
  analyzeRecoveryTimeline,
  isRecoveryNoticeClosedInTimeline,
  filterUnclosedRecoveryItems,
  persistedForegroundRecoveryItems,
};
