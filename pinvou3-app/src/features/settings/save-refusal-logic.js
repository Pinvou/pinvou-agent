// Model-save refusal classification shared by SettingsView and the chat
// composer's reasoning-effort save (composer-shared.jsx; kept out of
// SettingsView.jsx so the settings chunk stays lazy-loadable). A refused
// model save comes back from the backend with a stable machine-readable
// class as a `[refusal:<code>]` token prefixed to the (English, log-facing)
// message — see src-tauri/src/app/commands/settings.rs. The tri-lingual UI
// must not print that English sentence, so the token selects localized copy
// and is stripped from anything still shown raw.
const SAVE_REFUSAL_TOKEN = /\[refusal:([a-z0-9_]+)\]\s*/;

// Message extraction mirrors SettingsView's normalizeSaveError (round-11):
// a plain string or a string `.message` is taken verbatim and trimmed,
// everything else — a null/undefined bridge rejection included — degrades to
// the empty string, so no "[object Object]"/"null" literal ever reaches the
// token parse. The module stays import-free (SettingsView imports FROM it),
// so the shape is duplicated here on purpose and pinned by settings_race.
// The command layer additionally prefixes every save failure with the
// internal `save_model: ` context marker (prelude.rs sanitize_command_error)
// for CLI/log routing. That prefix is machine-facing and must not reach the
// UI: strip every LEADING occurrence (doubled prefixes included) before the
// token parse or any raw render (round-1014 review — the banner twins used
// to wrap the prefixed raw English for unclassified failures). One
// occurrence per pass in a bounded loop: each pass strictly shrinks the
// string, and the flat regex avoids the nested-quantifier backtracking
// shape sonarjs/slow-regex (correctly) rejects.
const LEADING_SAVE_COMMAND_PREFIX = /^\s*save_model:\s*/;

export const parseSaveRefusal = raw => {
  // A string `.message` is taken verbatim (an Error('') therefore degrades
  // to the empty message: both renderer twins floor the empty result to the
  // localized generic reason — the literal "Error" is never rendered); a
  // plain string is taken verbatim too, and everything else — a
  // null/undefined bridge rejection or an object without a usable message
  // included — degrades to the empty string, never a
  // "[object Object]"/"undefined" literal: the same null-safe shape as
  // SettingsView's normalizeSaveError (round-11), trimmed so no blank detail
  // can render. The module stays import-free (SettingsView imports FROM
  // it), so the shape is duplicated here on purpose and pinned by
  // settings_race.
  let text = (typeof raw === 'string'
    ? raw
    : (raw && typeof raw.message === 'string' ? raw.message : '')).trim();
  while (LEADING_SAVE_COMMAND_PREFIX.test(text)) {
    text = text.replace(LEADING_SAVE_COMMAND_PREFIX, '');
  }
  const match = text.match(SAVE_REFUSAL_TOKEN);
  return { code: match ? match[1] : null, message: text.replace(SAVE_REFUSAL_TOKEN, '') };
};

export const refusalCopyFor = (copy, code) => (code && copy && copy.modelSaveRefusals
  && Object.prototype.hasOwnProperty.call(copy.modelSaveRefusals, code)
  && typeof copy.modelSaveRefusals[code] === 'string'
  ? copy.modelSaveRefusals[code]
  : null);

// The two renderer twins share one detail chain: a classified refusal speaks
// for itself (the save was blocked and nothing was written), otherwise the
// raw detail — floored to the localized generic reason (round-11's
// saveModelUnknownError, the same fallback the sibling catches apply) when it
// is empty or whitespace-only (a null/undefined bridge rejection, an
// Error(''), or a pre-trimmed blank), so no wrapper renders a dangling colon
// or a blank suffix (round-4-4 review; the banner twin joined the floor at
// the round-5 review).
const failureDetail = (copy, message) => (message && message.trim() ? message
  : (copy && copy.saveModelUnknownError) || '');

// Full localized text for a save failure banner: a classified refusal renders
// its localized copy, anything else keeps the generic renderer with the
// floored detail.
export const saveFailureText = (copy, raw) => {
  const { code, message } = parseSaveRefusal(raw);
  const detail = failureDetail(copy, message);
  return refusalCopyFor(copy, code)
    || (typeof copy?.imageCapabilitySaveFailed === 'function'
      ? copy.imageCapabilitySaveFailed(detail)
      : detail);
};

// Body-only twin for the endpoint-add notices, whose renderer is pinned to
// the generic wrapper by tests/settings_ui_smoke.js. The localized partial
// template renders the reason after a trailing colon (addedCountPartial), so
// an empty body would show a dangling colon (or a dangling ' · ' in the
// batch's distinct-reason join) instead of a readable fallback — the same
// floor as the banner twin.
export const saveFailureBody = (copy, raw) => {
  const { code, message } = parseSaveRefusal(raw);
  return refusalCopyFor(copy, code) || failureDetail(copy, message);
};
