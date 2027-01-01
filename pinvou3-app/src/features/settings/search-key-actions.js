/**
 * Search credential key actions: the pending UI intent (per provider:
 * 'keep_existing' | 'replace' | 'delete', plus the draft text it writes)
 * versus the intent the last successful save already committed.
 *
 * Round-32 982 P2: a committed Replace that has not changed in flight must
 * not be replayed into the next save payload. The backend replays the same
 * credential transaction and — with the OS keyring unavailable (file
 * fallback active) and a stored pointer — refuses the ENTIRE save as an
 * unverified replacement, so the second save (e.g. changing only the default
 * provider after adding one) fails even though the key itself never changed.
 * Consume only the EXACT committed intent; a newer in-flight edit (a
 * different action or a different draft) stays pending and is sent.
 */

const KEEP_EXISTING = 'keep_existing';

// Whether a committed intent still describes the live one: the action AND
// the draft text must both match (the draft trimmed, mirroring what the
// payload carries). Anything else — an edited key, a delete→replace flip, a
// re-added provider — is a genuine pending change and is sent.
export function isCommittedSearchKeyIntent(committed, action, draft) {
  if (!committed) return false;
  return committed.action === action && committed.draft === (draft || '').trim();
}

// The action that may be written into the next payload: an intent the last
// successful save already committed (and that has not changed in flight)
// collapses to keep_existing — the stored credential already holds exactly
// what the field shows; anything else passes through unchanged.
export function effectiveSearchKeyAction(committed, action, draft) {
  if (isCommittedSearchKeyIntent(committed, action, draft)) return KEEP_EXISTING;
  return action || KEEP_EXISTING;
}

// The committed intents a sent payload carries, keyed by provider: the
// credential action plus the trimmed key text it wrote (the payload's
// api_key IS the trimmed draft for a Replace and empty for a Delete).
export function committedSearchKeyIntents(credentials) {
  const committed = {};
  Object.keys(credentials || {}).forEach((provider) => {
    const entry = credentials[provider];
    const action = entry && entry.credential_action;
    if (action && action !== KEEP_EXISTING) {
      committed[provider] = { action, draft: (entry.api_key || '').trim() };
    }
  });
  return committed;
}

// Merge one save's committed intents into the running map. Cumulative on
// purpose: an entry the save did not re-send still describes the on-disk
// credential (keep_existing never changes it), so a later save that replays
// THAT intent is still a no-op and stays consumed.
export function mergeCommittedSearchKeyIntents(previous, committed) {
  return Object.assign({}, previous || {}, committed || {});
}
