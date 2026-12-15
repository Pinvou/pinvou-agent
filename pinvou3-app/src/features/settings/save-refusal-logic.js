// Model-save refusal classification shared by SettingsView and the chat
// composer's reasoning-effort save (composer-shared.jsx; kept out of
// SettingsView.jsx so the settings chunk stays lazy-loadable). A refused
// model save comes back from the backend with a stable machine-readable
// class as a `[refusal:<code>]` token prefixed to the (English, log-facing)
// message — see src-tauri/src/app/commands/settings.rs. The tri-lingual UI
// must not print that English sentence, so the token selects localized copy
// and is stripped from anything still shown raw.
const SAVE_REFUSAL_TOKEN = /\[refusal:([a-z0-9_]+)\]\s*/;

export const parseSaveRefusal = raw => {
  // A string `.message` is taken verbatim (an Error('') therefore degrades
  // to the empty message: the full renderer falls through to its generic
  // wrapper and the body twin floors to the generic unknown-failure copy —
  // either way the literal "Error" is never rendered); anything else is
  // String()-ed.
  const text = raw && typeof raw.message === 'string' ? raw.message : String(raw ?? '');
  const match = text.match(SAVE_REFUSAL_TOKEN);
  return { code: match ? match[1] : null, message: text.replace(SAVE_REFUSAL_TOKEN, '') };
};

export const refusalCopyFor = (copy, code) => (code && copy && copy.modelSaveRefusals
  && Object.prototype.hasOwnProperty.call(copy.modelSaveRefusals, code)
  ? copy.modelSaveRefusals[code]
  : null);

// Full localized text for a save failure: a classified refusal speaks for
// itself (the save was blocked and nothing was written), anything else keeps
// the generic renderer with its raw detail.
export const saveFailureText = (copy, raw) => {
  const { code, message } = parseSaveRefusal(raw);
  return refusalCopyFor(copy, code)
    || (typeof copy?.imageCapabilitySaveFailed === 'function'
      ? copy.imageCapabilitySaveFailed(message)
      : message);
};

// Body-only twin for the endpoint-add notices, whose renderer is pinned to
// the generic wrapper by tests/settings_ui_smoke.js. An empty result (a
// bridge rejection carrying null/undefined, or an Error('')) floors to the
// generic unknown-failure copy: the localized partial template renders the
// reason after a trailing colon (addedCountPartial), so an empty body would
// show a dangling colon (or a dangling ' · ' in the batch's distinct-reason
// join) instead of a readable fallback (round-4-4 review).
export const saveFailureBody = (copy, raw) => {
  const { code, message } = parseSaveRefusal(raw);
  return refusalCopyFor(copy, code) || message || (copy && copy.unknownSaveFailure) || '';
};
