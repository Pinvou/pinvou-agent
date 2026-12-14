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
export const parseSaveRefusal = raw => {
  // A string `.message` is taken verbatim (an Error('') therefore degrades
  // to the empty message, so callers fall through to their generic copy
  // instead of rendering the literal "Error"); a plain string is taken
  // verbatim too, and everything else — a null/undefined bridge rejection
  // or an object without a usable message included — degrades to the empty
  // string, never a "[object Object]"/"undefined" literal: the same
  // null-safe shape as SettingsView's normalizeSaveError (round-11),
  // trimmed so no blank detail can render. The module stays import-free
  // (SettingsView imports FROM it), so the shape is duplicated here on
  // purpose and pinned by settings_race.
  const text = (typeof raw === 'string'
    ? raw
    : (raw && typeof raw.message === 'string' ? raw.message : '')).trim();
  const match = text.match(SAVE_REFUSAL_TOKEN);
  return { code: match ? match[1] : null, message: text.replace(SAVE_REFUSAL_TOKEN, '') };
};

export const refusalCopyFor = (copy, code) => (code && copy && copy.modelSaveRefusals
  && Object.prototype.hasOwnProperty.call(copy.modelSaveRefusals, code)
  ? copy.modelSaveRefusals[code]
  : null);

// Full localized text for a save failure: a classified refusal speaks for
// itself (the save was blocked and nothing was written), anything else keeps
// the generic renderer with its raw detail — already floored to the
// localized generic reason by the normalizeSaveError setters upstream.
export const saveFailureText = (copy, raw) => {
  const { code, message } = parseSaveRefusal(raw);
  return refusalCopyFor(copy, code)
    || (typeof copy?.imageCapabilitySaveFailed === 'function'
      ? copy.imageCapabilitySaveFailed(message)
      : message);
};

// Body-only twin for the endpoint-add notices, whose renderer is pinned to
// the generic wrapper by tests/settings_ui_smoke.js. These notices read the
// rejection directly (no normalized setter upstream), so the same floor the
// sibling catches use applies here: an empty or unclassifiable body falls
// back to the localized generic reason instead of a dangling colon or a
// blank " · " suffix.
export const saveFailureBody = (copy, raw) => {
  const { code, message } = parseSaveRefusal(raw);
  return refusalCopyFor(copy, code) || message
    || (copy && copy.saveModelUnknownError) || '';
};
