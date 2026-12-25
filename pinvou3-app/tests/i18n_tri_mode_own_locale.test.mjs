// Round-24 review M4 (mutation gap): the locale dictionaries compose as
// dictJa = { ...dictEn, ...jaBase, ... } (+ post-spread section overlays), so
// a key DELETED from its ja/zh definition site is silently re-inherited from
// the English spread. The existing ui_language_coverage parity loop checks
// key presence on the COMPOSED dictionaries only, so the L12 mutation that
// deleted a ja tri-mode key shipped silent English fallback with zero
// failures (machine-verified). AGENTS.md forbids copy that depends on
// fallback from another language, so this pin asserts the composed ja/zh
// value at every tri-mode key path DIFFERS from the en value: a deleted or
// emptied definition falls back to the en spread, equality goes red, and the
// net works identically for keys defined in the base, in a nested section,
// or in a post-spread overlay. Every tri-mode string is a real translation,
// so en-equality is always a fallback symptom here, never a legitimate
// identical copy.
import test from 'node:test';
import assert from 'node:assert/strict';
import { dictEn } from '../src/shared/i18n/en.js';
import { dictJa } from '../src/shared/i18n/ja.js';
import { dictZh } from '../src/shared/i18n/zh.js';

const TRI_MODE_KEYS = [
  // Approval card surface
  'approvalAllow', 'approvalAllowSession', 'approvalAllowed', 'approvalAllowedSession',
  'approvalDenied', 'approvalDeny', 'approvalIntent', 'approvalOutcomeUnknown',
  'approvalShowFullInput', 'approvalSubmitting', 'approvalTitle',
  // Desktop (codex/codex-acp lane) approval + guardrail notices
  'nativeApprovalAllowed', 'nativeApprovalAllowedSession', 'nativeApprovalCancelled',
  'nativeApprovalDecisionFailed', 'nativeApprovalDenied', 'nativeApprovalOutcomeUnknown',
  'nativeApprovalShowFullInput',
  'nativeGuardrailDenied', 'nativeGuardrailDeniedAskOff', 'nativeGuardrailDeniedPlan',
  'nativeGuardrailDeniedSession',
  // Mode chips + switch contracts
  'modeAskOnGuardrail', 'modeAskOnGuardrailDesc', 'modeAskPersistFailed',
  'modeAuto', 'modeAutoDesc', 'modeAutoUnsupportedHint',
  'modePersistFailed', 'modeSyncFailedEffective',
  'modeYoloConfirmBody', 'modeYoloConfirmCancel', 'modeYoloConfirmHint',
  'modeYoloConfirmHintWeb', 'modeYoloConfirmOk', 'modeYoloConfirmTitle',
  // Plan-stuck / Yolo confirm continuation
  'stuckGoAuto', 'stuckGoYolo', 'stuckReplan',
  'yoloConfirmCancel', 'yoloConfirmHint', 'yoloConfirmHintWeb', 'yoloConfirmOk',
  // Batch add completion notices (endpoint picker confirm)
  'addedCountPartial', 'addedCountReloadFailed',
  // Degraded post-save list refresh reason (fed into addedCountReloadFailed)
  'modelsListRefreshDegraded',
];

// Loanword labels whose copy is legitimately identical in all three locales
// ("Auto" is the mode name itself). For these, equality with en is not a
// fallback symptom: deleting the locale definition is observationally
// equivalent because the spread shows the same string. The net therefore
// requires only presence and non-emptiness for them.
const EN_IDENTICAL_LOANWORDS = new Set(['modeAuto']);

function leafPaths(obj, keyName, prefix = '', out = []) {
  for (const key of Object.keys(obj)) {
    const path = prefix ? `${prefix}.${key}` : key;
    const value = obj[key];
    if (value && typeof value === 'object' && !Array.isArray(value)) {
      leafPaths(value, keyName, path, out);
    } else if (key === keyName) {
      out.push(path);
    }
  }
  return out;
}

function valueAt(obj, path) {
  return path.split('.').reduce((node, key) => (node == null ? node : node[key]), obj);
}

test('tri-mode i18n keys carry real ja/zh copy, not the English fallback', () => {
  assert.ok(TRI_MODE_KEYS.length >= 40, `tri-mode key list looks wrong: ${TRI_MODE_KEYS.length}`);
  for (const key of TRI_MODE_KEYS) {
    const paths = leafPaths(dictEn, key);
    assert.ok(paths.length >= 1, `en dictionary must define "${key}" (the net is meaningless otherwise)`);
    for (const path of paths) {
      const en = valueAt(dictEn, path);
      assert.ok(String(en).trim().length > 0, `en "${path}" must be non-empty`);
      for (const [locale, dict] of [['ja', dictJa], ['zh', dictZh]]) {
        const value = valueAt(dict, path);
        assert.ok(value !== undefined, `${locale} "${path}" must exist`);
        assert.ok(String(value).trim().length > 0, `${locale} "${path}" must be non-empty`);
        if (EN_IDENTICAL_LOANWORDS.has(key)) continue;
        assert.ok(
          String(value) !== String(en),
          `${locale} "${path}" must carry its own copy — equality with en means the ${locale} definition was deleted or emptied and the English spread is silently showing (round-24 M4 mutation gap)`,
        );
      }
    }
  }
});
