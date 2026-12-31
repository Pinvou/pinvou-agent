#!/usr/bin/env node
// Round-7 perf pins (fix lane FX-D): the absorb-gate echo ceiling, the
// mapNearby early break, and the classic-restore shared analysis. Behavior is
// unchanged by construction — the /tmp differential replayed the old and new
// gate decisions over seeded and fuzzed fixtures with identical verdicts — so
// these pins hold the documented visibility outcomes plus one generous timing
// ceiling (round-4 lesson: timing pins flake, margins are the fix).
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import './helpers/i18n-all.js';
import {
  appendLocalUserMessage,
  createNativeLane,
  hydrateNativeLane,
} from '../src/features/codex/code-native-lane.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.join(here, '..');
const readSrc = relative => fs.readFileSync(path.join(appRoot, relative), 'utf8');
const userMsg = text => ({ role: 'user', content: [{ type: 'text', text }] });

const sandbox = { window: {}, Date };
vm.runInNewContext(readSrc('src/shared/model-service-errors.js'), sandbox);
globalThis.PinvouModelServiceErrors = sandbox.window.PinvouModelServiceErrors;

const doneRow = (turnId, ts) => ({ turn_id: turnId, event: 'assistant_done', timestamp: ts, status: 'Completed' });
const userTexts = lane => lane.items.filter(item => item.type === 'user').map(item => item.text);

test('perf pin: the echo ceiling keeps the documented absorb outcomes on equal and out-of-order done times', () => {
  const echoTs = 1_700_000_000_000;

  // A done exactly AT the echo timestamp terminates it locally: pure-dedupe
  // absorb into the saved row (doneTs >= echoTs ⇔ echoTs <= ceiling).
  const equalTs = createNativeLane();
  equalTs.items.push({ id: 1, type: 'user', text: 'continue', localEchoTs: echoTs });
  equalTs.timeline.push(doneRow('ui_native_eq', echoTs));
  hydrateNativeLane(equalTs, { messages: [userMsg('continue')] }, [], { language: 'en', busy: true });
  assert.deepEqual(userTexts(equalTs), ['continue'],
    'a done exactly at the echo timestamp keeps the pure-dedupe absorb');
  assert.ok(equalTs.items.find(item => item.type === 'user')?.localEchoTs,
    'the absorbed saved row keeps the local echo marker');

  // Out-of-order done list: the verdict depends only on the newest done, not
  // on list order — the pre-fix some() and the ceiling agree on both scans.
  const outOfOrder = createNativeLane();
  outOfOrder.items.push({ id: 1, type: 'user', text: 'resume', localEchoTs: echoTs });
  outOfOrder.timeline.push(doneRow('ui_native_old', echoTs - 5000));
  outOfOrder.timeline.push(doneRow('ui_native_new', echoTs + 1500));
  outOfOrder.timeline.push(doneRow('ui_native_mid', echoTs - 800));
  hydrateNativeLane(outOfOrder, { messages: [userMsg('resume')] }, [], { language: 'en', busy: true });
  assert.deepEqual(userTexts(outOfOrder), ['resume'],
    'an out-of-order done list still absorbs when the newest done is at or after the echo');

  // Control: the echo is newer than every done (in-flight repeat) so the
  // ceiling stays closed and the repeat keeps trailing.
  const inFlight = createNativeLane();
  inFlight.items.push({ id: 1, type: 'user', text: 'continue', localEchoTs: echoTs });
  inFlight.timeline.push(doneRow('ui_native_old1', echoTs - 5000));
  inFlight.timeline.push(doneRow('ui_native_old2', echoTs - 800));
  hydrateNativeLane(inFlight, { messages: [userMsg('continue')] }, [], { language: 'en', busy: true });
  assert.deepEqual(userTexts(inFlight), ['continue', 'continue'],
    'an echo newer than every done keeps the in-flight repeat trailing');

  // Empty ceiling: every prior done is a verbatim hydration clone (written
  // back by an earlier hydration), the local done list is empty, and the
  // -Infinity ceiling refuses the absorb exactly like some() over an empty
  // list (P4-1 isolation shape).
  const clones = createNativeLane();
  appendLocalUserMessage(clones, 'continue');
  const now = Date.now();
  const fetchedRows = [
    { turn_id: 'T1', event: 'user_start', timestamp: now - 16_000 + 60_000 },
    { turn_id: 'T1', event: 'assistant_done', timestamp: now - 11_000 + 60_000, status: 'Interrupted', error: 'Rate limit exceeded: old' },
  ];
  clones.timeline.push(...fetchedRows.map(row => ({ ...row })));
  hydrateNativeLane(clones, { messages: [userMsg('continue')] }, fetchedRows, { language: 'en', busy: true });
  assert.deepEqual(userTexts(clones), ['continue', 'continue'],
    'an empty local done list (all clones) keeps the repeat trailing');
});

test('perf pin: a 20000-candidate echo re-hydrate completes under the generous ceiling', () => {
  // Worst-case pre-fix shape: every echo is NEWER than every local done, so
  // the old per-candidate some() scan walked the full done list per candidate
  // (and refused each), while the ceiling answers each candidate in O(1).
  // Measured head on this machine: ~100ms; the ceiling is ~50x that
  // (round-4 lesson: timing pins flake, margins are the fix).
  const count = 20000;
  const lane = createNativeLane();
  const messages = [];
  const echoBase = 1_700_000_000_000;
  for (let i = 0; i < count; i += 1) {
    const text = `perf probe prompt number ${i}`;
    lane.items.push({ id: i + 1, type: 'user', text, localEchoTs: echoBase + i * 1000 });
    lane.timeline.push({
      turn_id: `ui_native_perf_${i}`,
      event: 'assistant_done',
      timestamp: echoBase - 200_000 - i,
      status: 'Completed',
    });
    messages.push(userMsg(text));
  }
  const started = performance.now();
  hydrateNativeLane(lane, { messages }, [], { language: 'en', busy: true });
  const elapsed = performance.now() - started;
  console.log(`[recovery_perf_pins] ${count}-candidate absorb-gate re-hydrate: ${elapsed.toFixed(1)}ms`);
  assert.equal(userTexts(lane).length, count * 2,
    'echoes newer than every done keep trailing (correctness guard inside the timing pin)');
  assert.ok(elapsed < 5000, `absorb-gate re-hydrate took ${elapsed.toFixed(1)}ms, ceiling is 5000ms`);
});

test('perf pin: both classic restores compute and share exactly one recovery analysis', () => {
  // filterUnclosedRecoveryItems and persistedForegroundRecoveryItems both
  // accept a precomputed analysis, so each memo body must run the analyzer
  // once and hand the same object to both helpers (before the fix the
  // persisted helper re-analyzed the raw timeline: two passes per restore).
  for (const [label, relative] of [
    ['tauri sessions lane', 'src/platform/tauri/bridge/sessions.js'],
    ['web bridge', 'src/platform/web/bridge.js'],
  ]) {
    const source = readSrc(relative);
    const memoStart = source.indexOf('const getCachedRecoveryNotices');
    const memoEnd = source.indexOf('if (hydrateLiveSession)', memoStart);
    assert.ok(memoStart !== -1 && memoEnd > memoStart, `${label}: memo body located`);
    const memoBody = source.slice(memoStart, memoEnd);
    const analyzeCalls = memoBody.split('analyzeRecoveryTimeline').length - 1;
    assert.equal(analyzeCalls, 1, `${label}: exactly one analyzer call inside the memo (got ${analyzeCalls})`);
    assert.ok(/filterUnclosedRecoveryItems\?\.\(\s*cachedBuffer\?\.chatItems,\s*recoveryAnalysis,/.test(memoBody),
      `${label}: the cached filter consumes the shared analysis`);
    assert.ok(/persistedForegroundRecoveryItems\?\.\(\s*recoveryAnalysis,/.test(memoBody),
      `${label}: the persisted helper consumes the shared analysis instead of re-analyzing`);
  }
});
