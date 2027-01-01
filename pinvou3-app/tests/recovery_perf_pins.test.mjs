#!/usr/bin/env node
// Round-7 perf pins (fix lane FX-D): the absorb-gate echo ceiling outcomes,
// the echo re-hydrate complexity ratio, and the classic-restore shared
// analysis. The mapNearby early break is NOT among them: the complexity
// fixture below calls hydrateNativeLane with an EMPTY fetched timeline, so
// mapNearbyLocalStartsInTime never scans in the timed run — that early-exit
// is enforced by its in-code comment only. Behavior is unchanged by
// construction — the /tmp differential replayed the old and new gate decisions
// over seeded and fuzzed fixtures with identical verdicts — so these pins hold
// the documented visibility outcomes plus a complexity-ratio pin on the
// re-hydrate (round-4 lesson: absolute timing ceilings flake; the A11-1 audit
// proved the old 5000ms ceiling vacuous — the pre-fix quadratic gate passed it
// with 8x margin — so the pin asserts scaling, not speed).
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

// Worst-case pre-fix shape, parameterized by candidate count: every echo is
// NEWER than every local done, so the absorb gate refuses each echo and every
// repeat keeps trailing (count*2 texts). Texts stay distinct so the
// same-text candidate index never collapses the walk.
const buildEchoRehydrateFixture = count => {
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
  return { lane, messages };
};

// One timed re-hydrate. The correctness guard rides along with every timed
// run so the pin can never silently measure a different behavior.
const timedEchoRehydrateMs = count => {
  const { lane, messages } = buildEchoRehydrateFixture(count);
  const started = performance.now();
  hydrateNativeLane(lane, { messages }, [], { language: 'en', busy: true });
  const elapsed = performance.now() - started;
  assert.equal(userTexts(lane).length, count * 2,
    'echoes newer than every done keep trailing (correctness guard inside the timing pin)');
  return elapsed;
};

test('perf pin: the echo re-hydrate stays linear in the candidate count (ratio pin)', () => {
  // A11-1 machine-proved the former absolute ceiling vacuous (the pre-fix
  // quadratic gate passed the 5000ms pin with 8x margin), so this pin asserts
  // the complexity class instead: a linear re-hydrate scales with the
  // candidate count, while the pre-fix O(candidates x dones) some() rescan
  // scales its quadratic term with the SQUARE of it.
  //
  // Measured on this machine (arm64, node v22.24.0, interleaved min-of-3):
  //   fixed tip:           ~136-147ms @40000 / ~754-836ms @160000
  //                        -> ratio 5.12 / 5.45 / 6.15 (worst 6.15; 160000
  //                        pays cache spill, so the linear plateau is ~5-6,
  //                        above the textbook 4x)
  //   S1 quadratic revert: ~760-960ms @40000 / ~10600-10850ms @160000
  //                        -> ratio 11.33 / 13.54 (worst 11.33)
  // Ceiling 8 sits 1.30x above the worst measured linear ratio and 0.71x of
  // the worst measured quadratic ratio (both sides get the ~30% margin this
  // machine supports). A 2x size step was measured first and CANNOT host
  // such margins here: linear 1.62-2.67 vs quadratic 3.30-4.74 (load noise
  // pushes both toward each other), i.e. the required <=0.7x3.30 and
  // >=1.3x2.67 ranges do not even overlap — so the pin compares 40000 vs
  // 160000 candidates where the quadratic term scales 16x instead of 4x.
  const halfCount = 40000;
  const fullCount = halfCount * 4;
  // Warm-up: the first hydrate absorbs JIT tier-up, so it is timed (with its
  // own correctness guard) and discarded; without it the first measured size
  // runs cold and collapses the ratio (measured 2.26 -> 0.89 at the tip).
  timedEchoRehydrateMs(2000);
  // The two sizes are measured INTERLEAVED and each side keeps its fastest
  // run. Interleaving makes both sizes sample the same machine-load windows,
  // so a load burst that slows one side also slows the other and roughly
  // cancels in the ratio; the per-side min drops the residual one-off
  // GC/scheduler spikes (a sequential window order measured 2.64x on the
  // quadratic side while a burst covered only the small-size window).
  const halfTimes = [];
  const fullTimes = [];
  for (let rep = 0; rep < 3; rep += 1) {
    halfTimes.push(timedEchoRehydrateMs(halfCount));
    fullTimes.push(timedEchoRehydrateMs(fullCount));
  }
  const halfMs = Math.min(...halfTimes);
  const fullMs = Math.min(...fullTimes);
  const ratio = fullMs / halfMs;
  console.log(`[recovery_perf_pins] echo re-hydrate ${halfCount}: ${halfMs.toFixed(1)}ms, ${fullCount}: ${fullMs.toFixed(1)}ms, ratio ${ratio.toFixed(2)}`);
  // Absolute backstop: trip only on a pathological machine, never on load
  // (it sits far above both the linear tip and the S1-probe quadratic run,
  // so the ratio assert below stays the discriminating leg).
  assert.ok(halfMs < 30000 && fullMs < 30000,
    `absorb-gate re-hydrate backstop: ${halfMs.toFixed(1)}ms @${halfCount} / ${fullMs.toFixed(1)}ms @${fullCount}, ceiling is 30000ms each`);
  assert.ok(ratio < 8,
    `echo re-hydrate took ${ratio.toFixed(2)}x longer at ${fullCount} candidates than at ${halfCount} (ceiling 8x): the absorb gate has gone super-linear`);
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
