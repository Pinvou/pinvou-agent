import assert from "node:assert/strict";
import test from "node:test";

import {
  FULL_FRONTEND_SMOKES,
  selectFrontendSmokes,
} from "../select-frontend-smokes.mjs";

const labels = (items) => items.map(({ kind, target }) => `${kind}:${target}`);
const fullLabels = labels(FULL_FRONTEND_SMOKES);

const fullSuiteCases = [
  [
    "shared frontend paths fail closed to the full browser suite",
    ["pinvou3-app/src/shared/i18n.js"],
  ],
  [
    "test infrastructure changes fail closed to the full browser suite",
    ["pinvou3-app/tests/ui_test_server.js"],
  ],
  [
    "frontend smoke runner changes fail closed to the full browser suite",
    ["scripts/run-frontend-smokes.mjs"],
  ],
  [
    "shared smoke manifest changes fail closed to the full browser suite",
    ["scripts/select-frontend-smokes.mjs"],
  ],
  [
    // The fixture receipt ledger gate script is consumed by frontend-test and
    // is test infrastructure, so per CONTRIBUTING.md (shared, unknown, or
    // test-infrastructure paths fall back to the complete smoke set) it must
    // fail closed on its own instead of relying on the no-frontend-path
    // fallback.
    "fixture ledger gate script changes fail closed to the full browser suite",
    ["scripts/ci/check_fixture_ledger.mjs"],
  ],
  [
    // Round-31 review P2: the workflow routes the ledger gate to
    // frontend-test, but this selector ignored the path, so a mixed diff
    // selected only the two unwrapped smokes and the after-smoke gate then
    // required zero smoke diagnostic evidence. Test infrastructure mixed
    // with any frontend-relevant path must fail closed in both orders.
    "a ledger gate diff mixed with relay paths fails closed to the full browser suite",
    ["scripts/ci/check_fixture_ledger.mjs", "remote-control-relay/server.js"],
  ],
  [
    "the same mixed ledger gate diff fails closed in the reverse order",
    ["remote-control-relay/server.js", "scripts/ci/check_fixture_ledger.mjs"],
  ],
  [
    "Linux knowledge host package resources run the full suite",
    [
      "pinvou3-app/src-tauri/resources/platforms/linux/knowledge-host/pinvou-knowledge-host-helper",
    ],
  ],
  [
    "unknown frontend features fail closed to the full browser suite",
    ["pinvou3-app/src/features/search/SearchView.jsx"],
  ],
  [
    "an empty or unrelated diff fails closed",
    ["docs/ci.md"],
  ],
];

for (const [name, paths] of fullSuiteCases) {
  test(name, () => {
    assert.deepEqual(labels(selectFrontendSmokes(paths)), fullLabels);
  });
}

test("feature-local changes select core and feature smokes", () => {
  assert.deepEqual(
    labels(
      selectFrontendSmokes([
        "README.md",
        "pinvou3-app/src/features/settings/SettingsView.jsx",
        "pinvou3-app/src/features/pet/PetWindow.jsx",
      ]),
    ),
    [
      "npm:test:ui-smoke",
      "npm:test:settings-ui",
      "npm:test:acp-providers-ui",
      "npm:test:composer-tools-smoke",
      "npm:test:composer-pending-enable-smoke",
      "node:tests/pet_selector_ui_smoke.js",
    ],
  );
});

test("knowledge changes select the desktop knowledge smoke", () => {
  assert.deepEqual(
    labels(
      selectFrontendSmokes([
        "pinvou3-app/src/features/knowledge/KnowledgeBaseView.jsx",
      ]),
    ),
    [
      "npm:test:ui-smoke",
      "npm:test:kb-smoke",
    ],
  );
});

test("relay changes select the web UI smoke", () => {
  assert.deepEqual(
    labels(selectFrontendSmokes(["remote-control-relay/server.js"])),
    ["npm:test:ui-smoke", "npm:test:webui"],
  );
});

test("wrapper-only changes select the web UI smoke plus the core smoke", () => {
  assert.deepEqual(
    labels(selectFrontendSmokes(["pinvou3-app/scripts/run-webui-smoke.mjs"])),
    ["npm:test:ui-smoke", "npm:test:webui"],
  );
});
