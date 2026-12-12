// Pure classification of a `fork_session` failure into the toast text the
// chat lane renders.
//
// The backend signals every user-reachable fork rejection with a stable ASCII
// marker prefix (same contract as the rebind REBIND_* family: the frontend
// maps markers to trilingual copy and never matches human wording; the raw
// diagnostics stay in logs). Command-layer wrapping buries the marker
// mid-string ("fork_session: FORK_REJECT_…"), so classification uses an
// `includes` fallback like the rebind classifier; the FORK_REJECT_ namespace
// is reserved and carries no parseable payload except KEEP_TOO_LARGE's
// total/keep numbers, so a false positive would require a session error
// quoting a literal marker.
//
// round-12 审 (L28-1/L7-1): the fork rejections were Chinese-only raw strings
// surfaced verbatim to en/ja users (and contradicted the project's own
// marker contract stated in rebindErrors.js). This module is the fork-side
// single mapping place, unit-testable without mounting the app shell.

const FORK_REJECT_TURN_ACTIVE = 'FORK_REJECT_TURN_ACTIVE';
const FORK_REJECT_COMPACTING = 'FORK_REJECT_COMPACTING';
const FORK_REJECT_RESERVE = 'FORK_REJECT_RESERVE';
const FORK_REJECT_SCHEDULED = 'FORK_REJECT_SCHEDULED';
const FORK_REJECT_AUX = 'FORK_REJECT_AUX';
const FORK_REJECT_CODE = 'FORK_REJECT_CODE';
const FORK_REJECT_BINDING_UNKNOWN = 'FORK_REJECT_BINDING_UNKNOWN';
const FORK_REJECT_NO_TURNS = 'FORK_REJECT_NO_TURNS';
const FORK_REJECT_KEEP_TOO_LARGE = 'FORK_REJECT_KEEP_TOO_LARGE';

const FORK_MARKER_MESSAGE_KEYS = {
  [FORK_REJECT_TURN_ACTIVE]: 'forkRejectTurnActive',
  [FORK_REJECT_COMPACTING]: 'forkRejectCompacting',
  [FORK_REJECT_RESERVE]: 'forkRejectBusy',
  [FORK_REJECT_SCHEDULED]: 'forkRejectScheduled',
  [FORK_REJECT_AUX]: 'forkRejectAux',
  [FORK_REJECT_CODE]: 'forkRejectCode',
  [FORK_REJECT_BINDING_UNKNOWN]: 'forkRejectBinding',
  [FORK_REJECT_NO_TURNS]: 'forkRejectNoTurns',
};

// KEEP_TOO_LARGE carries `total=<n> keep=<k>` as data (the sidebar's turn
// count can be stale); the copy template embeds both numbers.
const KEEP_TOO_LARGE_PAYLOAD = /total=(\d+)\s+keep=(\d+)/;

// `null` when the failure carries no fork marker (an unmapped backend error,
// which the caller shows verbatim); otherwise the trilingual toast text.
function classifyForkError(error, t) {
  const message = String(error);
  const marker = Object.keys(FORK_MARKER_MESSAGE_KEYS).find((prefix) =>
    message.includes(prefix),
  );
  if (!marker) {
    if (!message.includes(FORK_REJECT_KEEP_TOO_LARGE)) return null;
    const payload = message.match(KEEP_TOO_LARGE_PAYLOAD);
    const template = t.uiConversation.forkRejectKeepTooLarge;
    if (!payload) return template;
    // split/join：unicorn/no-unsafe-string-replacement 禁非字面 replace
    // 替换值（$ 序列注入面）；split/join 无该语义。
    return template.split('{total}').join(payload[1]).split('{keep}').join(payload[2]);
  }
  return t.uiConversation[FORK_MARKER_MESSAGE_KEYS[marker]];
}

export { classifyForkError, FORK_MARKER_MESSAGE_KEYS };
