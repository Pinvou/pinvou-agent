#!/usr/bin/env node
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const source = readFileSync(
  path.join(here, '..', 'src', 'features', 'conversation', 'RewindDialogs.jsx'),
  'utf8',
);

// The rewind dialog's file list is the frontend half of the r2 fix wave:
// the backend changes list is deliberately unbounded (one turn can scaffold
// tens of thousands of entries), so the initial render must stay windowed
// and the expander must grow it in batches — mounting the whole list froze
// the webview. The windowed list has no component-test harness, so this
// holds the shape in source. The dialog layer (with ChangeFileList) was split
// out of codex/RewindChip.jsx into conversation/RewindDialogs.jsx by #949,
// so the pin reads that file.
assert.match(
  source,
  /const REWIND_FILE_LIST_INITIAL_ROWS = 100;/,
  'the initial bounded window must stay at 100 rows',
);
assert.match(
  source,
  /const REWIND_FILE_LIST_EXPAND_STEP = 200;/,
  'the expand step must stay batched at 200 rows',
);
assert.match(
  source,
  /const visible = changes\.slice\(0, visibleCount\);/,
  'the rendered rows must stay sliced to the bounded window (deleting the slice remounts the whole list)',
);
assert.match(
  source,
  /setWindowState\(\(state\) => \(\{ \.\.\.state, count: state\.count \+ REWIND_FILE_LIST_EXPAND_STEP \}\)\)/,
  'one expander click must append exactly one batch',
);
// The window is per-change-set state: a preview refresh that swaps the
// change set must reset to the initial batch instead of inheriting the
// previous window (r16 review NIT). The reset uses React's render-time
// derived-state pattern (conditional setState during render), NOT an
// effect — setState-in-effect is the cascading-render lint class.
assert.match(
  source,
  /if \(windowState\.changes !== changes\) \{\s*setWindowState\(\{ changes, count: REWIND_FILE_LIST_INITIAL_ROWS \}\);\s*\}/,
  'the window must reset to the initial batch when the change set changes',
);
// Reachability (r17 review G-3): gating the expander off the rendered
// path (`{false && hidden > 0 && (...)}`) kept every shape pin above
// green because they match dead source text — verified empirically.
// The conditional must therefore hold the button element itself with
// its batched updater: `{hidden > 0 && (<button ... EXPAND_STEP ...}`,
// matched as one chain so a detached or gated-off control fails.
assert.match(
  source,
  /\{\s*hidden\s*>\s*0\s*&&\s*\(\s*<button[\s\S]{0,400}?REWIND_FILE_LIST_EXPAND_STEP/,
  'the expander button must be rendered by the hidden>0 conditional with its batched updater (a gated-off or detached control is unreachable)',
);
const resetPos = source.indexOf('if (windowState.changes !== changes)');
const returnPos = source.indexOf('if (!changes.length) return null;');
assert.ok(resetPos >= 0 && returnPos > resetPos, 'the reset must precede the early return');
assert.doesNotMatch(
  source,
  /setVisibleCount\(REWIND_FILE_LIST_INITIAL_ROWS\);\s*\}, \[changes\]\)/,
  'the reset must not be an effect (setState-in-effect cascading lint)',
);
