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
 *
 * Round-38 982 P2: a committed intent describes DISK, not merely the last
 * save. The desktop CLI can clear the stored credential while an open
 * session still holds the committed intent from its own earlier save —
 * collapsing an explicit re-entry of the same key into keep_existing would
 * silently drop it. The builder therefore also consults the live snapshot's
 * credential evidence (bs.settings.search.credentials): an intent is only
 * consumable while that evidence still agrees with what the committed
 * action wrote.
 *
 * Overlapping submissions are a separate hazard with the same symptom: a
 * payload built while the previous save is still pending compares against
 * the PREVIOUS save's committed map, so a re-entry matching the older
 * intent collapses and is lost once the newer save commits (both saves
 * succeed; the stored key ends up different from the last submission), and
 * two Replace payloads for the same draft can hit the unverified-replacement
 * refusal (second save fails after the first landed). main.jsx serializes
 * payload construction through the successful commit for that half.
 */

const KEEP_EXISTING = 'keep_existing';

// Whether a committed intent still describes the live one: the action AND
// the draft text must both match (the draft trimmed, mirroring what the
// payload carries), and the snapshot's credential evidence must still agree
// with what the committed action wrote — a Replace implies a stored secret
// (has_secret, or a stored credential_ref pointer under the file fallback),
// a Delete implies none. Anything else — an edited key, a delete→replace
// flip, a re-added provider, an externally cleared or rewritten credential —
// is a genuine pending change and is sent.
export function isCommittedSearchKeyIntent(committed, action, draft, snapshotCredential) {
  if (!committed) return false;
  if (committed.action !== action || committed.draft !== (draft || '').trim()) return false;
  const hasSecret = !!(snapshotCredential
    && (snapshotCredential.has_secret || snapshotCredential.credential_ref));
  if (committed.action === 'replace') return hasSecret;
  if (committed.action === 'delete') return !hasSecret;
  return true;
}

// The action that may be written into the next payload: an intent the last
// successful save already committed (and that has not changed in flight,
// with the snapshot evidence still agreeing) collapses to keep_existing —
// the stored credential already holds exactly what the field shows;
// anything else passes through unchanged.
export function effectiveSearchKeyAction(committed, action, draft, snapshotCredential) {
  if (isCommittedSearchKeyIntent(committed, action, draft, snapshotCredential)) return KEEP_EXISTING;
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
