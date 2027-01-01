#!/usr/bin/env node
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { dictEn } from '../src/shared/i18n/en.js';
import { dictJa } from '../src/shared/i18n/ja.js';
import { dictZh } from '../src/shared/i18n/zh.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const chipSource = readFileSync(
  path.join(here, '..', 'src', 'features', 'codex', 'RewindChip.jsx'),
  'utf8',
);
const viewSource = readFileSync(
  path.join(here, '..', 'src', 'features', 'codex', 'CodexAcpView.jsx'),
  'utf8',
);

// Round-34 P2-4 (PR #1025 review): confirmation used to work while the diff
// preview was still loading or had failed — the missing preview carried no
// `previewRootGeneration`, so the backend's preview-freshness check was
// skipped entirely and a peer turn that wrote files during admission was
// invisible to it. A workspace-restoring rewind must confirm over a VALID
// preview. Transcript-only (conversation-only) rewinds and the
// retry-after-reload-failure path stay available — neither restores code.

// ── RewindChip: the confirm button is disabled without a valid preview ──
// The dialog derives the workspace-restoring shape (checkpoint target, not
// conversation-only, not the reload-retry variant) and the preview-ready
// state (a diff, loaded, error-free, carrying a finite rootGeneration), and
// the shell's OK button honors an okDisabled input distinct from `busy`.
assert.match(
  chipSource,
  /const previewRequired = !entry\.conversationOnly && !reloadFailed && Boolean\(entry\.checkpoint\);/,
  'the dialog must derive whether this confirmation restores workspace code',
);
assert.match(
  chipSource,
  /Number\.isFinite\(previewState\?\.diff\?\.rootGeneration\)/,
  'preview readiness must include the finite rootGeneration credential (P2-4: a missing generation would skip the backend freshness check)',
);
assert.match(
  chipSource,
  /const okDisabled = previewRequired && !previewReady;/,
  'a workspace-restoring confirmation must be disabled until the preview is valid',
);
assert.match(
  chipSource,
  /function RewindDialogShell\(\{[\s\S]{0,400}?okDisabled,[\s\S]{0,2500}?disabled=\{busy \|\| okDisabled\}/,
  'the dialog shell must disable the OK button on okDisabled independently of busy',
);

// ── CodexAcpView: confirmRewind refuses to invoke without a valid preview ──
// The disabled button can be stale (the preview can fail between render and
// click), so the orchestrating handler re-checks and refuses before the
// invoke; the guard must sit BEFORE rewind_to_turn is sent.
const guardPos = viewSource.indexOf('needsPreviewCredential');
const invokePos = viewSource.indexOf("invoke('rewind_to_turn'");
assert.ok(guardPos >= 0, 'confirmRewind must carry the valid-preview guard (P2-4)');
assert.ok(invokePos > guardPos, 'the valid-preview guard must precede the rewind_to_turn invoke');
assert.match(
  viewSource,
  /const needsPreviewCredential = Boolean\(target\.checkpoint\) && !target\.conversationOnly && !target\.reloadFailed;/,
  'the guard scopes to workspace-restoring rewinds only (transcript-only and reload retry stay available)',
);
assert.match(
  viewSource,
  /setRewindError\(codexCopy\.rewindPreviewRequired\);/,
  'the refusal must surface a truthful, localized reason',
);

// ── i18n: the refusal copy exists in all three locales (the codex lane's
// uiCodex section), each a real translation (no fallback-from-en dependency
// per AGENTS.md). ──
for (const [name, dict] of [['en', dictEn], ['zh', dictZh], ['ja', dictJa]]) {
  assert.equal(
    typeof dict.uiCodex?.rewindPreviewRequired,
    'string',
    `${name} uiCodex must define rewindPreviewRequired`,
  );
  assert.notEqual(
    dict.uiCodex.rewindPreviewRequired,
    '',
    `${name} rewindPreviewRequired must not be empty`,
  );
}
assert.notEqual(dictZh.uiCodex.rewindPreviewRequired, dictEn.uiCodex.rewindPreviewRequired, 'zh must be a real translation');
assert.notEqual(dictJa.uiCodex.rewindPreviewRequired, dictEn.uiCodex.rewindPreviewRequired, 'ja must be a real translation');
