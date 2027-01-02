// Model-save refusal classification shared by SettingsView and the chat
// composer's reasoning-effort save (composer-shared.jsx; kept out of
// SettingsView.jsx so the settings chunk stays lazy-loadable). A refused
// model save comes back from the backend with a stable machine-readable
// class as a leading `[refusal:<code>]` token prefixed to the (English,
// log-facing) message — see src-tauri/src/app/commands/settings.rs. The
// tri-lingual UI must not print that English sentence, so a LEADING token
// selects localized copy and is stripped from anything still shown raw; a
// `[refusal:...]` mention inside prose stays verbatim and unclassified.
// Loose leading-token stripper: removes any complete leading `[refusal:...]`
// bracket, including an empty code, a hyphen/uppercase spelling, or a nested
// redacted form like `[refusal:[REDACTED]]` (the inner bracket pair is part
// of the token, so the trailing outer `]` does not survive). Only the strict
// code grammar below classifies; everything else strips with code null so the
// raw detail still renders without residual `]`/`[REDACTED]` machine junk.
const SAVE_REFUSAL_TOKEN = /^\[refusal:((?:[^\][\r\n]|\[[^\][\r\n]*\])*)\]\s*/;
const SAVE_REFUSAL_CODE = /^[a-z0-9_]+$/;

// Round-1014 review P2 (round two): the interrupted-replacement failure can
// co-occur with a FAILED credential rollback, and the command layer then
// emits BOTH codes as consecutive leading tokens
// (`[refusal:settings_recovery_required] [refusal:credential_recovery_failed] …`).
// The FIRST token still wins the single `code` slot (first-token-wins
// unchanged); every consecutive leading valid code is also collected into
// `codes` (inside parseSaveRefusal's strip loop) so the renderer twins can
// compose both localized recovery steps instead of silently dropping the
// store-desync warning behind the file advice. A malformed first token pins
// `code` to null AND leaves `codes` empty — classification is disabled for
// the whole message, exactly like the single-code rule; a duplicated
// consecutive code is collected once (identical tags carry no extra
// information and would render the step twice); a token after the leading
// run stays verbatim in `message` and never classifies.

// Message extraction mirrors SettingsView's normalizeSaveError (round-11):
// a plain string or a string `.message` is taken verbatim and trimmed,
// everything else — a null/undefined bridge rejection included — degrades to
// the empty string, so no "[object Object]"/"null" literal ever reaches the
// token parse. The module stays import-free (SettingsView imports FROM it),
// so the shape is duplicated here on purpose and pinned by settings_race.
// The command layer additionally prefixes every save failure with the
// internal `save_model: ` context marker (prelude.rs sanitize_command_error)
// for CLI/log routing. That prefix is machine-facing and must not reach the
// UI: strip every LEADING occurrence (doubled prefixes included) before
// parsing and again after each leading refusal token, so prefixes between
// or after tokens never reach the banner (round-1014 review). Only LEADING
// refusal tokens classify — the FIRST token supplies `code` when its capture
// is non-empty and matches the strict wire grammar (`/^[a-z0-9_]+$/`); an
// unknown-but-valid code still classifies as its text (forward-compat raw
// detail), while a hyphen/uppercase/empty/malformed token leaves `code` null
// and is still stripped from `message` — while all consecutive leading tokens
// and interleaved prefixes are removed from `message` so no residual machine
// token renders. Each loop pass removes a non-empty flat anchored match,
// strictly shrinking the string (provably terminating) without nested-quantifier
// backtracking (sonarjs/slow-regex).
const LEADING_SAVE_COMMAND_PREFIX = /^\s*save_model:\s*/;

const stripLeadingCommandPrefixes = value => {
  let text = value;
  while (LEADING_SAVE_COMMAND_PREFIX.test(text)) {
    text = text.replace(LEADING_SAVE_COMMAND_PREFIX, '');
  }
  return text;
};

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
  text = stripLeadingCommandPrefixes(text);
  let code = null;
  const codes = [];
  let first = true;
  let match = text.match(SAVE_REFUSAL_TOKEN);
  while (match) {
    // First-token-wins: a malformed first token pins code to null instead of
    // letting a later token reclassify the failure — and disables the whole
    // multi-code collection with it (round-1014 review P2, round two).
    if (first) {
      first = false;
      if (SAVE_REFUSAL_CODE.test(match[1])) {
        code = match[1];
        codes.push(match[1]);
      }
    } else if (code !== null && SAVE_REFUSAL_CODE.test(match[1])
      && codes[codes.length - 1] !== match[1]) {
      codes.push(match[1]);
    }
    text = stripLeadingCommandPrefixes(text.replace(SAVE_REFUSAL_TOKEN, ''));
    match = text.match(SAVE_REFUSAL_TOKEN);
  }
  // `codes` extends the single `code` slot with every consecutive leading
  // valid code: `[code]` for the plain single-tag shape, `[]` whenever the
  // first token failed the wire grammar (classification disabled), so the
  // existing first-token-wins behavior stays byte-identical.
  return { code, codes, message: text };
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
const failureDetail = (copy, message, fallback = '') => (message && message.trim() ? message
  : (fallback || (copy && copy.saveModelUnknownError) || ''));

// Round-1014 review P2 (round two): a multi-code message carries SEVERAL
// independent recovery conditions (the interrupted replacement plus the
// failed credential rollback), and each classified step must reach the UI.
// Every LEADING code with localized copy contributes its step; the composed
// run stops at the first code without localized copy — a future/unknown
// trailing code never masks a classified step, and a leading unknown code
// (empty run) leaves the whole render to the raw-detail chain below, exactly
// like the single-code forward-compat rule. A single-code message returns
// that one copy unchanged (no separator ever appears).
const composedRefusalSteps = (copy, codes) => {
  const steps = [];
  for (const candidate of (Array.isArray(codes) ? codes : [])) {
    const step = refusalCopyFor(copy, candidate);
    if (!step) break;
    steps.push(step);
  }
  return steps.length === 0 ? null : steps.join(' ');
};

// Full localized text for a save failure banner: a classified refusal renders
// its localized copy (composed from every leading classified step on a
// multi-code message), anything else keeps the generic renderer with the
// floored detail. An already-floored detail (empty message, or a setter that
// stored `saveModelUnknownError` to keep its non-empty render gate satisfied)
// returns `saveModelUnknownError` once — never wrapped a second time under
// the generic "Save failed:" / localized wrapper template.
export const saveFailureText = (copy, raw) => {
  const { codes, message } = parseSaveRefusal(raw);
  const composed = composedRefusalSteps(copy, codes);
  if (composed) return composed;
  const detail = failureDetail(copy, message);
  if (!message || !message.trim() || detail === copy?.saveModelUnknownError) {
    return (copy && copy.saveModelUnknownError) || detail;
  }
  return typeof copy?.imageCapabilitySaveFailed === 'function'
    ? copy.imageCapabilitySaveFailed(detail)
    : detail;
};

// Body-only twin for the endpoint-add notices and the batch reason join. The
// localized partial template renders the reason after a trailing colon
// (addedCountPartial), so an empty body would show a dangling colon (or a
// dangling ' · ' in the batch's distinct-reason join) instead of a readable
// fallback — the same floor as the banner twin. A caller whose context has
// its own fallback copy (e.g. the post-save list-refresh message) may pass it
// as the third argument so an empty rejection never renders the model-save
// generic copy inside an unrelated template.
export const saveFailureBody = (copy, raw, fallback = '') => {
  const { codes, message } = parseSaveRefusal(raw);
  return composedRefusalSteps(copy, codes) || failureDetail(copy, message, fallback);
};
