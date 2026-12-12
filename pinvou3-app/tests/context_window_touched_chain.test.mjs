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

// round-13 F-61：函数体边界（从声明行到下一个同缩进或更浅的兄弟声明
// 行），取代 round-12 的 4000 字符定长窗口——定长窗口把相邻函数的标记
// 调用也圈进来：catalog 用例的窗口同时含有 55 行外 handleModelIdChange
// 的标记，删除 applyCatalogItem 自己的标记后用例仍然绿（mutation 盲），
// 该点位在全部测试里没有第二根钉。每个用例还带「窗口内恰好一次标记」
// 的排他断言——窗口一旦再次圈进第二个标记位点，用例自行报红。
function siteBody(fnHeader) {
  const at = source.indexOf(fnHeader);
  assert.ok(at >= 0, `${fnHeader} must exist`);
  const lineStart = source.lastIndexOf('\n', at) + 1;
  const headerLine = source.slice(lineStart, source.indexOf('\n', at));
  const headerIndent = headerLine.match(/^\s*/)[0].length;
  const rest = source.slice(at);
  const lines = rest.split('\n');
  for (let index = 1; index < lines.length; index++) {
    const line = lines[index];
    const indent = line.match(/^\s*/)[0].length;
    if (indent <= headerIndent && /^\s*(function |const )/.test(line)) {
      return lines.slice(0, index).join('\n');
    }
  }
  return rest;
}

function assertExactlyOneMark(body, label) {
  const marks = body.split('setContextWindowTouched(true)').length - 1;
  assert.equal(marks, 1, `${label}: the bounded body must contain exactly its own marking call (got ${marks}) — a second one means the function extent leaked into a sibling`);
}

test('catalog apply marks the context window touched', () => {
  const body = siteBody('function applyCatalogItem');
  assert.match(body, /setContextWindowTouched\(true\)/);
  assertExactlyOneMark(body, 'applyCatalogItem');
});

test('manual model-ID entry clears the window and marks it touched', () => {
  const body = siteBody('function handleModelIdChange');
  assert.match(body, /setContextWindowTouched\(true\)/);
  assert.match(body, /setContextWindow\(/, 'the manual entry must reset the window field');
  assertExactlyOneMark(body, 'handleModelIdChange');
});

test('endpoint probe fill marks touched only when it actually fills', () => {
  // The probe arm marks touched INSIDE the "filled" branch: a no-fill must
  // stay preserve-eligible (no value change happened).
  const body = siteBody('function applyProbedFacts');
  assert.ok(
    body.includes("setContextWindow(String(probedContext)); setContextWindowTouched(true); filled = true;"),
    'the probe fill arm must mark touched inline with the fill',
  );
  assertExactlyOneMark(body, 'applyProbedFacts');
});

test('local manual model route marks the window touched', () => {
  const body = siteBody('function startManualLocalModel');
  assert.match(body, /setContextWindowTouched\(true\)/);
  assertExactlyOneMark(body, 'startManualLocalModel');
});

test('in-provider chooseModel marks the window touched after both arms merge', () => {
  const body = siteBody('const chooseModel = (item) => {');
  assert.ok(body, 'chooseModel must exist');
  // The custom and preset arms share one reset+mark tail reached by both:
  // pin the reset (clears the old record's window) followed by the marking.
  assert.match(body, /setContextWindow\(''\);\s*setContextWindowTouched\(true\);/);
  assertExactlyOneMark(body, 'chooseModel');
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
