#!/usr/bin/env node
// Recovery perf pins: the absorb-gate echo ceiling outcomes, the echo
// re-hydrate complexity ratio, the mapNearbyLocalStartsInTime pairing
// complexity ratio (lowerBoundAdjustedFetchedStart early-side binary search
// plus the late-side monotone break over a non-empty clock-skewed fetched
// timeline), and the classic-restore shared analysis. Behavior is unchanged by
// construction — the /tmp differential replayed the old and new gate decisions
// over seeded and fuzzed fixtures with identical verdicts — so these pins hold
// the documented visibility outcomes plus scaling-ratio pins on both the
// re-hydrate absorb gate and the local-to-fetched pairing scan (round-4
// lesson: absolute timing ceilings flake; the A11-1 audit proved the old
// 5000ms ceiling vacuous — the pre-fix quadratic gate passed it with 8x
// margin — so the pins assert scaling, not speed).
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

// Non-empty fetched + local pairing fixture under calibrated server-trails-client
// clock skew (-1,800,000ms, well past MAX_LOCAL_START_PAIR_DELTA_MS = 300,000ms).
// Half the fetched starts sit over-window EARLY (adjustedTs <= base - 10M ms) and
// half sit over-window LATE (adjustedTs >= base + 10M ms) around the localStarts
// band at base, so dropping EITHER optimization turns the scan quadratic:
//   - reverting lowerBoundAdjustedFetchedStart (binary search -> index 0) drains
//     the early prefix per local start (the round-8 A16 P3-2 shape);
//   - reverting the late-side monotone break drains the late tail per local start;
//   - reverting both drains the full fetched list per local start.
// Four boundary controls plus a skewed clock anchor ride along so the in-run
// correctness guard also verifies exact-boundary pairing across the skew.
const MAP_NEARBY_MAX_WINDOW_MS = 5 * 60_000;
const MAP_NEARBY_SKEW_MS = -1_800_000;
const MAP_NEARBY_BASE_TS = 1_700_000_000_000;

const buildMapNearbyPairingFixture = (localCount, fetchedCount) => {
  const lane = createNativeLane();
  const fetchedTimeline = [];
  const halfFetched = Math.floor(fetchedCount / 2);

  // Calibrated clock anchor (fetchedTs - localTs === MAP_NEARBY_SKEW_MS):
  // distinct client/server timestamps keep fetchedCloneEventKeys from excluding it.
  const anchorClientTs = MAP_NEARBY_BASE_TS - 22_000_000;
  lane.timeline.push({ turn_id: 'anchor_0', event: 'user_start', timestamp: anchorClientTs });
  fetchedTimeline.push({ turn_id: 'anchor_0', event: 'user_start', timestamp: anchorClientTs + MAP_NEARBY_SKEW_MS });

  // Boundary controls spaced 1,000,000ms apart so they never cross-pair:
  // exact early/late window edges (delta === 300,000ms) pair across the skew;
  // +1ms outside either edge refuses pairing and survives as a local start.
  const ctrlBase = MAP_NEARBY_BASE_TS - 20_000_000;
  const addBoundaryControl = (localId, fetchedId, localTs, adjustedFetchedTs) => {
    lane.timeline.push({ turn_id: localId, event: 'user_start', timestamp: localTs });
    const fetchedTs = adjustedFetchedTs + MAP_NEARBY_SKEW_MS;
    fetchedTimeline.push({ turn_id: fetchedId, event: 'user_start', timestamp: fetchedTs });
    // 400s turn duration places assistant_done past localTs - LOCAL_START_DONE_GRACE_MS
    // even when adjustedFetchedTs sits at localTs - MAP_NEARBY_MAX_WINDOW_MS.
    fetchedTimeline.push({ turn_id: fetchedId, event: 'assistant_done', timestamp: fetchedTs + 400_000, status: 'Completed' });
  };
  addBoundaryControl('ui_native_ctrl_early_in', 'srv_ctrl_early_in', ctrlBase, ctrlBase - MAP_NEARBY_MAX_WINDOW_MS);
  addBoundaryControl('ui_native_ctrl_early_out', 'srv_ctrl_early_out', ctrlBase + 1_000_000, ctrlBase + 1_000_000 - MAP_NEARBY_MAX_WINDOW_MS - 1);
  addBoundaryControl('ui_native_ctrl_late_in', 'srv_ctrl_late_in', ctrlBase + 2_000_000, ctrlBase + 2_000_000 + MAP_NEARBY_MAX_WINDOW_MS);
  addBoundaryControl('ui_native_ctrl_late_out', 'srv_ctrl_late_out', ctrlBase + 3_000_000, ctrlBase + 3_000_000 + MAP_NEARBY_MAX_WINDOW_MS + 1);

  for (let i = 0; i < halfFetched; i += 1) {
    fetchedTimeline.push({
      turn_id: `srv_early_${i}`,
      event: 'user_start',
      timestamp: (MAP_NEARBY_BASE_TS - 10_000_000 - i) + MAP_NEARBY_SKEW_MS,
    });
  }
  for (let i = 0; i < fetchedCount - halfFetched; i += 1) {
    fetchedTimeline.push({
      turn_id: `srv_late_${i}`,
      event: 'user_start',
      timestamp: (MAP_NEARBY_BASE_TS + 10_000_000 + i) + MAP_NEARBY_SKEW_MS,
    });
  }
  for (let i = 0; i < localCount; i += 1) {
    lane.timeline.push({
      turn_id: `ui_native_mid_${i}`,
      event: 'user_start',
      timestamp: MAP_NEARBY_BASE_TS + i,
    });
  }
  return { lane, fetchedTimeline };
};

// One timed pairing hydrate with its correctness guard inside the helper.
const timedMapNearbyPairingMs = (localCount, fetchedCount) => {
  const { lane, fetchedTimeline } = buildMapNearbyPairingFixture(localCount, fetchedCount);
  const started = performance.now();
  hydrateNativeLane(lane, { messages: [] }, fetchedTimeline, { language: 'en', busy: true });
  const elapsed = performance.now() - started;

  const survivingStarts = lane.timeline.filter(event => event && event.event === 'user_start');
  const expectedStarts = (fetchedCount + 5) + (localCount + 2);
  assert.equal(survivingStarts.length, expectedStarts,
    'only anchor and exact-boundary controls pair; all out-of-window local starts survive (correctness guard inside the timing pin)');
  const survivingLocalIds = new Set();
  let anchorCount = 0;
  for (const event of survivingStarts) {
    const id = String(event.turn_id);
    if (id === 'anchor_0') anchorCount += 1;
    else if (id.startsWith('ui_native_')) survivingLocalIds.add(id);
  }
  assert.equal(anchorCount, 1,
    'skewed clock anchor dedupes to the single fetched row');
  assert.equal(survivingLocalIds.has('ui_native_ctrl_early_in'), false,
    'early exact-window boundary pairs across clock skew');
  assert.equal(survivingLocalIds.has('ui_native_ctrl_early_out'), true,
    '1ms past the early window boundary refuses pairing');
  assert.equal(survivingLocalIds.has('ui_native_ctrl_late_in'), false,
    'late exact-window boundary pairs across clock skew');
  assert.equal(survivingLocalIds.has('ui_native_ctrl_late_out'), true,
    '1ms past the late window boundary refuses pairing');
  return elapsed;
};

test('perf pin: mapNearbyLocalStartsInTime pairing stays O((L+F) log F) under clock skew (ratio pin)', () => {
  // Asserts scaling class on the pairing path directly (r14 P2-4): scaling both
  // local starts (L=3*F) and fetched starts by 4x scales the linearithmic fixed
  // path ~4.5-5.3x while any reverted O(L x F) scan scales its quadratic term
  // 16x across BOTH the early-side prefix and the late-side tail.
  //
  // Measured on this machine (arm64, node v22.24.0, full-suite interleaved min-of-3):
  //   fixed tip (HEAD):           ~14.1-17.7ms @L=6000/F=2000 / ~59.0-82.4ms @L=24000/F=8000
  //                               -> ratio 3.73-4.66 (3.73 / 3.85 / 3.96 / 4.22 / 4.45 / 4.66;
  //                               worst observed across calibration 5.27)
  //   no-bsearch revert (idx=0):  ~78.0-81.6ms @L=6000/F=2000 / ~1083.6-1164.5ms @L=24000/F=8000
  //                               -> ratio 13.28 / 14.54 / 14.74 (worst 13.28)
  //   no-late-break revert:       ~65.4-73.4ms @L=6000/F=2000 / ~986.7-1101.4ms @L=24000/F=8000
  //                               -> ratio 15.00 / 15.09 / 15.51 (worst 15.00; earlier 14.05)
  //   full quadratic revert:      ~127.4-143.0ms @L=6000/F=2000 / ~2011.1-2263.8ms @L=24000/F=8000
  //                               -> ratio 14.72 / 15.78 / 16.44 (worst 14.72)
  // Ceiling 8.5 sits at the geometric midpoint (1.61x above the worst observed
  // linear ratio 5.27 and 0.64x of the worst single-mechanism quadratic ratio
  // 13.28, 0.57x of 15.00 without late-side break, and 0.58x of 14.72 full
  // quadratic), leaving >35% margin on both sides.
  const halfLocal = 6000;
  const halfFetched = 2000;
  const fullLocal = halfLocal * 4;
  const fullFetched = halfFetched * 4;
  // Warm-up: absorb JIT tier-up before the interleaved measured window.
  timedMapNearbyPairingMs(1000, 1000);
  const halfTimes = [];
  const fullTimes = [];
  for (let rep = 0; rep < 3; rep += 1) {
    halfTimes.push(timedMapNearbyPairingMs(halfLocal, halfFetched));
    fullTimes.push(timedMapNearbyPairingMs(fullLocal, fullFetched));
  }
  const halfMs = Math.min(...halfTimes);
  const fullMs = Math.min(...fullTimes);
  const ratio = fullMs / halfMs;
  console.log(`[recovery_perf_pins] mapNearby pairing L=${halfLocal}/${fullLocal} F=${halfFetched}/${fullFetched}: ${halfMs.toFixed(1)}ms / ${fullMs.toFixed(1)}ms, ratio ${ratio.toFixed(2)}`);
  // Absolute backstop: trip only on a pathological machine, never on load.
  assert.ok(halfMs < 30000 && fullMs < 30000,
    `mapNearby pairing backstop: ${halfMs.toFixed(1)}ms @L=${halfLocal}/F=${halfFetched} / ${fullMs.toFixed(1)}ms @L=${fullLocal}/F=${fullFetched}, ceiling is 30000ms each`);
  assert.ok(ratio < 8.5,
    `mapNearby pairing took ${ratio.toFixed(2)}x longer at L=${fullLocal}/F=${fullFetched} than at L=${halfLocal}/F=${halfFetched} (ceiling 8.5x): the pairing scan has gone quadratic`);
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
