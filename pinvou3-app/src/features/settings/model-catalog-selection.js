// Model selection refs shared by the composer model selector. In the open
// tree only the LOCAL_CONFIG selection arm exists: saved user models are
// addressed by id. The closed-source account-platform selection arm
// (source 'ACCOUNT_PLATFORM') is not part of the open bridge, matching
// features/codex/native-session-handoff.js, which rejects any other ref
// source when persisting a selection. (Moved out of the closed-named
// features/account-platform/ directory in the round-4 review: the module
// is open-tree content and its only consumer is composer-shared.jsx.)

export const LOCAL_CONFIG_SOURCE = 'LOCAL_CONFIG';

// Strict equality for model selection refs: refs match only when they point
// at the same model through the same source. Two null refs count as equal
// ("no selection" on both sides); a null and a non-null ref never do.
//
/**
 * @param {{ source: string, saved_model_id: string | null }} a
 * @param {{ source: string, saved_model_id: string | null }} b
 * @returns {boolean}
 */
export function sameModelSelectionRef(a, b) {
  if (a === b) return true;
  if (!a || !b) return false;
  return a.source === b.source && a.saved_model_id === b.saved_model_id;
}
