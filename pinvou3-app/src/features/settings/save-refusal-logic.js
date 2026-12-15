// Model-save refusal classification shared by SettingsView and the chat
// composer's reasoning-effort save (composer-shared.jsx; kept out of
// SettingsView.jsx so the settings chunk stays lazy-loadable). A refused
// model save comes back from the backend with a stable machine-readable
// class as a `[refusal:<code>]` token prefixed to the (English, log-facing)
// message — see src-tauri/src/app/commands/settings.rs. The tri-lingual UI
// must not print that English sentence, so the token selects localized copy
// and is stripped from anything still shown raw.
const SAVE_REFUSAL_TOKEN = /\[refusal:([a-z0-9_]+)\]\s*/;

// Extract the renderable message from a rejection value: a string `.message`
// is taken verbatim (an Error('') therefore degrades to the empty message:
// both renderer twins floor the empty result to the generic unknown-failure
// copy — the literal "Error" is never rendered); anything else is String()-ed.
// Shared by parseSaveRefusal and by SettingsView's setters so the two cannot
// drift (round-6 review: the local copy duplicated this extraction).
export const rejectionMessage = raw => (raw && typeof raw.message === 'string'
  ? raw.message
  : String(raw ?? ''));

export const parseSaveRefusal = raw => {
  const text = rejectionMessage(raw);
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
// raw detail — floored to the generic unknown-failure copy when it is empty
// or whitespace-only (a null/undefined bridge rejection, an Error(''), or a
// pre-trimmed blank), so no wrapper renders a dangling colon or a blank
// suffix (round-4-4 review; the banner twin joined the floor at the round-5
// review, where its setters' String()-ed state still let "Error"/"null"
// literals and empty details through).
const failureDetail = (copy, message) => (message && message.trim() ? message
  : (copy && copy.unknownSaveFailure) || '');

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
