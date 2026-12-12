// round-12 L16-3: the contextWindowTouched chain is the PR's round-4 M-C
// headline fix (in-provider/manual/context/probe mutations must mark the
// window touched so the backend preserve branch cannot carry the old
// record's window onto a new model). Only the Rust backend semantics had
// tests; a regression deleting any single frontend marking site would
// silently resurrect the cross-model window leak. These source pins make
// every marking site load-bearing: removing the marking call turns its
// case red. Mirrors the repo's source-pin discipline (include_str! pins on
// the Rust side).
import test from 'node:test';
import assert from 'node:assert/strict';

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const here = path.dirname(fileURLToPath(import.meta.url));
const source = readFileSync(
  path.join(here, '../src/features/settings/SettingsView.jsx'),
  'utf8',
);

function siteBody(fnHeader) {
  const start = source.indexOf(fnHeader);
  assert.ok(start >= 0, `${fnHeader} must exist`);
  return source.slice(start, start + 4000);
}

test('catalog apply marks the context window touched', () => {
  assert.match(
    siteBody('function applyCatalogItem'),
    /setContextWindowTouched\(true\)/,
  );
});

test('manual model-ID entry clears the window and marks it touched', () => {
  const body = siteBody('function handleModelIdChange');
  assert.match(body, /setContextWindowTouched\(true\)/);
  assert.match(body, /setContextWindow\(/, 'the manual entry must reset the window field');
});

test('endpoint probe fill marks touched only when it actually fills', () => {
  // The probe arm marks touched INSIDE the "filled" branch: a no-fill must
  // stay preserve-eligible (no value change happened).
  const body = siteBody('function applyProbedFacts');
  assert.ok(
    body.includes("setContextWindow(String(probedContext)); setContextWindowTouched(true); filled = true;"),
    'the probe fill arm must mark touched inline with the fill',
  );
});

test('local manual model route marks the window touched', () => {
  assert.match(
    siteBody('function startManualLocalModel'),
    /setContextWindowTouched\(true\)/,
  );
});

test('in-provider chooseModel marks the window touched after both arms merge', () => {
  const body = siteBody('const chooseModel = (item) => {');
  assert.ok(body, 'chooseModel must exist');
  // The custom and preset arms share one reset+mark tail reached by both:
  // pin the reset (clears the old record's window) followed by the marking.
  assert.match(body, /setContextWindow\(''\);\s*setContextWindowTouched\(true\);/);
});

test('direct context-window edit marks touched on every keystroke', () => {
  assert.match(
    source,
    /onChange: e => \{ setContextWindow\(e\.target\.value[^\n]*setContextWindowTouched\(true\)/,
    'the inline editor must mark touched inline with the value write',
  );
});

test('the save path still derives preserve from the touched flag', () => {
  assert.match(
    source,
    /preserve_context_window_tokens: !contextWindowTouched/,
    'the save payload must keep deriving preserve from the touched flag',
  );
});
