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
 *
 * Round-38 982 P2: the committed intent describes DISK, not merely the last
 * save. The desktop CLI can change the stored credential while an open
 * session still holds the committed intent from its own earlier save, and
 * overlapping submissions must serialize through the successful commit.
 *
 * Round-43 982 P2: the committed-intent map cannot tell a RETAINED value
 * from an EXTERNAL rewrite — the snapshot evidence (has_secret /
 * credential_ref) is value-blind, and under the file fallback only a pointer
 * is stored. Evidence-gated collapsing therefore answered "does the disk
 * still hold what we wrote?" wrongly in one direction or the other: a CLI
 * clear made an untouched stale draft look like a genuine re-entry (an
 * unrelated save wrote the old key back over the cleared state), while a CLI
 * rewrite made an explicit re-entry look like a committed replay (the save
 * succeeded with the foreign value still configured). The decision moved to
 * a per-provider edit ledger kept by main.jsx (searchKeyEditsRef): only a
 * provider with an unconsumed user edit contributes a credential action,
 * untouched drafts always collapse to keep_existing, and an explicit
 * re-entry — being a new edit — is always sent. A save consumes exactly the
 * edits its payload carried. The backend's verified-replacement gate
 * (commands/settings.rs) stays the referee for re-entries it cannot verify
 * under the file fallback.
 */

const KEEP_EXISTING = 'keep_existing';

// The action a provider contributes to the next payload. `hasPendingEdit`
// is the per-provider edit ledger: true from the user's edit until a save
// that CARRIED that edit commits. An untouched draft — a previous save's
// leftover, a committed replay — is never a pending change; an unconsumed
// edit is always sent verbatim.
export function effectiveSearchKeyAction(pendingAction, hasPendingEdit) {
  if (!hasPendingEdit) return KEEP_EXISTING;
  return pendingAction || KEEP_EXISTING;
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
// credential (keep_existing never changes it).
export function mergeCommittedSearchKeyIntents(previous, committed) {
  return Object.assign({}, previous || {}, committed || {});
}
