/**
 * Shared memory profile label-refusal copy and classifier.
 *
 * Loaded as a classic script before the bridge scripts (index.html) so the
 * eager bridge BT_TABLE blocks can spread the same copy the ESM i18n
 * dictionaries import (via memory-refusal.mjs). The classifier unwraps the
 * Tauri raw-string vs Web Error wrapper and maps the Rust producers'
 * structured `memory_profile_label_rejected:<subcode>:` refusals to one copy
 * key per cause, shared by SettingsView.jsx and bridge-shared-helpers.js.
 */
(function (root) {
  // biome-ignore lint/suspicious/noRedundantUseStrict: verbatim classic-script artifact; strict mode is part of the payload
  "use strict";

  const REFUSAL_PREFIX = "memory_profile_label_rejected";
  const SUBCODE_KEYS = Object.freeze({
    submitted: "memoryProfileLabelRejectedSubmitted",
    stored: "memoryProfileLabelRejectedStored",
    candidate: "memoryProfileLabelRejectedCandidate",
    stored_retained: "memoryProfileLabelRejectedStoredRetained",
  });

  // Single copy source for both the bridge BT_TABLE blocks and the shared
  // en/zh/ja i18n dictionaries. Terminology follows the editor labels:
  // en "name" (Your name / Assistant nickname), zh 称呼, ja 呼び名.
  const COPY = Object.freeze({
    en: Object.freeze({
      memoryProfileLabelRejectedSubmitted:
        "The name would be emptied after normalization, so nothing was saved. Shorten it or clear the field.",
      memoryProfileLabelRejectedStored:
        "A saved name would be emptied after normalization, so nothing was saved. Set or clear that name first, then save the other changes.",
      memoryProfileLabelRejectedCandidate:
        "This name candidate would be emptied after normalization, so it cannot be remembered. Ignore it instead.",
      memoryProfileLabelRejectedStoredRetained:
        "The other saved name would be emptied after normalization, so this candidate cannot be remembered. Fix that name in Settings or ignore the candidate.",
    }),
    zh: Object.freeze({
      memoryProfileLabelRejectedSubmitted:
        "该称呼经规范化后会被清空，未保存。请缩短称呼或清空该字段",
      memoryProfileLabelRejectedStored:
        "已保存的称呼经规范化后会被清空，未保存。请先设置或清空该称呼，再保存其他更改",
      memoryProfileLabelRejectedCandidate:
        "该称呼候选经规范化后会被清空，无法记住。请改为忽略",
      memoryProfileLabelRejectedStoredRetained:
        "另一位已保存的称呼经规范化后会被清空，无法记住该候选。请先在设置中修改该称呼，或忽略该候选",
    }),
    ja: Object.freeze({
      memoryProfileLabelRejectedSubmitted:
        "この呼び名は正規化後に空になるため保存されませんでした。短くするか、項目を空にしてください。",
      memoryProfileLabelRejectedStored:
        "保存済みの呼び名が正規化後に空になるため保存されませんでした。先にその呼び名を設定または空にしてから、他の変更を保存してください。",
      memoryProfileLabelRejectedCandidate:
        "この呼び名の候補は正規化後に空になるため記憶できません。代わりに無視してください。",
      memoryProfileLabelRejectedStoredRetained:
        "もう一方の保存済みの呼び名が正規化後に空になるため、この候補を記憶できません。設定でその呼び名を修正するか、候補を無視してください。",
    }),
  });

  function unwrapErrorMessage(error) {
    const raw = String((error && error.message) || error || "");
    return raw.startsWith("Error: ") ? raw.slice(7) : raw;
  }

  function classifyMemoryLabelRefusal(error) {
    const detail = unwrapErrorMessage(error);
    if (!detail.startsWith(REFUSAL_PREFIX)) return "";
    const rest = detail.slice(REFUSAL_PREFIX.length);
    const match = /^:([a-z_]+):/.exec(rest);
    if (match && Object.prototype.hasOwnProperty.call(SUBCODE_KEYS, match[1])) {
      return match[1];
    }
    // Legacy/unstructured refusal: still a profile-label refusal; the
    // submitted-label guidance is the closest generic fallback.
    return "submitted";
  }

  function memoryLabelRefusalKey(error) {
    const subcode = classifyMemoryLabelRefusal(error);
    return subcode ? SUBCODE_KEYS[subcode] : "";
  }

  function memoryLabelRefusalMessage(error, copy, fallback) {
    const key = memoryLabelRefusalKey(error);
    return (key && copy && copy[key]) || fallback || "";
  }

  root.PinvouMemoryRefusal = Object.freeze({
    REFUSAL_PREFIX,
    SUBCODE_KEYS,
    copy: COPY,
    unwrapErrorMessage,
    classifyMemoryLabelRefusal,
    memoryLabelRefusalKey,
    memoryLabelRefusalMessage,
  });
})(typeof window === "undefined" ? globalThis : window);
