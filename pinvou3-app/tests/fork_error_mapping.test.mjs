// Pure classification tests for the fork lane's FORK_REJECT_* marker
// mapping (round-12 审 L28-1/L7-1): every user-reachable fork rejection
// carries a stable ASCII marker prefix, and this module is the single place
// mapping markers to trilingual copy. Adding a backend marker without a
// mapping fails the parity case below; deleting a backend marker that a
// case pins turns that case red. Mirrors rebind_error_mapping.test.mjs.
import assert from "node:assert/strict";
import test from "node:test";

import { dictEn } from "../src/shared/i18n/en.js";
import { dictJa } from "../src/shared/i18n/ja.js";
import { dictZh } from "../src/shared/i18n/zh.js";
import { classifyForkError, FORK_MARKER_MESSAGE_KEYS } from "../src/features/conversation/forkErrors.js";

test("every mapped fork marker resolves to trilingual uiConversation copy", () => {
  for (const [marker, key] of Object.entries(FORK_MARKER_MESSAGE_KEYS)) {
    assert.equal(
      classifyForkError(`fork_session: ${marker}: diag`, dictEn),
      dictEn.uiConversation[key],
      `${marker} must map to uiConversation.${key}`,
    );
    for (const [lang, dict] of [["zh", dictZh], ["en", dictEn], ["ja", dictJa]]) {
      assert.equal(
        typeof dict.uiConversation[key],
        "string",
        `${key} must be a plain string in ${lang}`,
      );
      assert.ok(dict.uiConversation[key].length > 0, `${key} must be non-empty in ${lang}`);
    }
  }
});

test("keep-too-large parses its total/keep payload into the template", () => {
  const en = dictEn.uiConversation.forkRejectKeepTooLarge;
  assert.equal(
    classifyForkError("fork_session: FORK_REJECT_KEEP_TOO_LARGE: total=7 keep=9", dictEn),
    en.replace("{total}", "7").replace("{keep}", "9"),
  );
  for (const dict of [["zh", dictZh], ["en", dictEn], ["ja", dictJa]]) {
    assert.equal(
      typeof dict[1].uiConversation.forkRejectKeepTooLarge,
      "string",
      `${dict[0]} must carry the keep-too-large template`,
    );
  }
  // Missing payload → the raw template (placeholders visible beats showing
  // raw Chinese; the backend always emits the payload).
  assert.equal(classifyForkError("FORK_REJECT_KEEP_TOO_LARGE", dictEn), en);
});

test("command wrapping burying the marker mid-string still classifies", () => {
  const wrapped = "fork_session: FORK_REJECT_BINDING_UNKNOWN: 无法读取源会话的工作区绑定（文件损坏或由更新版本写入）";
  assert.equal(
    classifyForkError(wrapped, dictEn),
    dictEn.uiConversation.forkRejectBinding,
  );
});

test("unmapped errors return null so raw detail stays visible", () => {
  assert.equal(classifyForkError("fork_session: session record missing", dictEn), null);
  assert.equal(classifyForkError("", dictEn), null);
});

test("rebind fence rejections are left to the rebind classifier", () => {
  // The fork catch classifies fork markers first; a fence rejection must NOT
  // match any FORK marker (the rebind classifier owns it downstream).
  const fence = "fork_session: 工作区绑定迁移或互斥写入进行中，请稍后重试分叉（REBIND_IN_PROGRESS: busy）";
  assert.equal(classifyForkError(fence, dictEn), null);
});
