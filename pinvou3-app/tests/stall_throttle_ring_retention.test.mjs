// Stall throttle windows expire by 10s timestamp age, independent of ring membership.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const source = fs.readFileSync(path.join(root, 'src/shared/render-stage-probe.js'), 'utf8');

const CLOCK_BASE_MS = 1000;
const SEAM_ANCHOR = '    snapshot: function () {';
const SEAM = [
  '    _liveEntry: function (sid) {',
  '      return currentBySession[sid || ""] || null;',
  '    },',
].join('\n') + '\n';

function buildSeamSource() {
  if (!source.includes(SEAM_ANCHOR)) {
    throw new Error('render-stage-probe snapshot anchor moved; the harness seam must be re-derived');
  }
  return source.replace(SEAM_ANCHOR, () => SEAM + SEAM_ANCHOR);
}

function harness({ nowMs = CLOCK_BASE_MS } = {}) {
  const recorded = [];
  const rafByHandle = new Map();
  let rafSeq = 0;
  let clockMs = nowMs;
  const window = {
    requestAnimationFrame: fn => { const handle = ++rafSeq; rafByHandle.set(handle, fn); return handle; },
    cancelAnimationFrame: handle => { rafByHandle.delete(handle); },
    PinvouAuthoritySyncDiagnostics: { record: (event, details) => recorded.push({ event, details }) },
  };
  const document = {
    visibilityState: 'visible',
    addEventListener() {},
    dispatchEvent() {},
  };
  const sandbox = { window, document, Event: class { constructor(type) { this.type = type; } } };
  sandbox.performance = { now: () => clockMs };
  vm.createContext(sandbox);
  vm.runInContext(buildSeamSource(), sandbox, { filename: 'render-stage-probe.js' });
  return {
    probe: window.RenderStageProbe,
    recorded,
    clock: {
      now: () => clockMs,
      advance(ms) { clockMs += ms; return clockMs; },
    },
    takeRafs() { const fns = [...rafByHandle.values()]; rafByHandle.clear(); return fns; },
  };
}

function flushFrames(h) {
  for (const fn of h.takeRafs()) if (fn) fn();
}

function makeCleanDelta(h, sid) {
  h.probe.begin(sid);
  h.probe.markDispatched(sid);
  flushFrames(h);
}

function makeStall(h, sid) {
  h.probe.begin(sid);
  const entry = h.probe._liveEntry(sid);
  entry.t_recv -= 500;
  h.probe.markDispatched(sid);
  flushFrames(h);
}

test('throttle window survives finalization and keeps suppressing within 10s', () => {
  const h = harness();
  makeStall(h, 'retained');
  assert.equal(h.recorded.length, 1, 'first stall is recorded');
  makeStall(h, 'retained');
  assert.equal(h.recorded.length, 1, 'throttle window survives currentBySession removal');
});

test('ring eviction does not release an unexpired throttle window', () => {
  const h = harness();
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, 'first stall is recorded');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, 'repeat within the window is suppressed');

  for (let i = 0; i < 64; i++) {
    makeCleanDelta(h, `other-${i}`);
  }
  assert.equal(h.probe.snapshot().length, 64, 'ring holds the 64 replacement cycles');
  assert.ok(!h.probe.snapshot().some(entry => entry.sid === 'evicted'), 'original session left the ring');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, 'ring eviction alone does not release the 10s window');

  h.clock.advance(10000);
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 2, 'reporting resumes once the 10s window expires');
});

test('throttle window is exactly 10s: suppressed at 9999ms, allowed at 10000ms', () => {
  const h = harness();
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 1, 'first stall is recorded');
  h.clock.advance(9999);
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 1, '9999ms after last record is still throttled');
  h.clock.advance(1);
  makeStall(h, 'win');
  assert.equal(h.recorded.length, 2, '10000ms after last record is allowed');
});

test('different session ids throttle independently of other sessions activity', () => {
  const h = harness();
  makeStall(h, 'A');
  makeStall(h, 'B');
  assert.equal(h.recorded.length, 2, 'A and B each record their first stall');
  makeStall(h, 'A');
  makeStall(h, 'B');
  assert.equal(h.recorded.length, 2, 'A and B stay throttled inside their own windows');

  for (let i = 0; i < 10; i++) {
    makeCleanDelta(h, `C-${i}`);
  }
  makeStall(h, 'A');
  makeStall(h, 'B');
  assert.equal(h.recorded.length, 2, 'non-stalling activity does not clear A or B windows');
  assert.deepEqual(h.recorded.map(r => r.details.session_id), ['A', 'B'], 'records keep their session ids');
});

test('neither partial nor full ring turnover releases an unexpired throttle window', () => {
  const h = harness();
  makeStall(h, 'evicted');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, 'first stall is recorded and second is suppressed');

  for (let i = 0; i < 62; i++) {
    makeCleanDelta(h, `o-${i}`);
  }
  assert.equal(h.probe.snapshot().length, 64, 'ring is exactly full at 64 slots');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, 'unexpired window holds while evicted still has a ring slot');

  for (let i = 0; i < 64; i++) {
    makeCleanDelta(h, `p-${i}`);
  }
  assert.ok(!h.probe.snapshot().some(entry => entry.sid === 'evicted'), 'all evicted slots left the ring');
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 1, 'unexpired window still holds after all slots are evicted');

  h.clock.advance(10000);
  makeStall(h, 'evicted');
  assert.equal(h.recorded.length, 2, 'window expiry releases the throttle after ring eviction');
});

test('cross-session delta churn does not reset a 10s throttle window', () => {
  const h = harness();
  h.clock.advance(350);
  makeStall(h, 'S');
  assert.equal(h.clock.now(), 1350, 'S records its first stall at t=1350');
  assert.equal(h.recorded.length, 1);

  for (let i = 0; i < 65; i++) {
    makeCleanDelta(h, `B-${i}`);
    h.clock.advance(8);
  }
  h.clock.advance(10);
  assert.equal(h.clock.now(), 1880, '65 clean B cycles span ~530ms');
  assert.ok(!h.probe.snapshot().some(entry => entry.sid === 'S'), 'B churn evicted S ring entries');
  assert.equal(h.recorded.length, 1, 'clean B cycles do not record stalls');

  makeStall(h, 'S');
  assert.equal(h.recorded.length, 1, 'S stalls again 530ms later without a second report');

  for (let round = 0; round < 40; round++) {
    for (let i = 0; i < 65; i++) {
      makeCleanDelta(h, `B-${round}-${i}`);
      h.clock.advance(2);
    }
    makeStall(h, 'S');
  }
  assert.ok(h.clock.now() - 1350 < 10000, 'churn simulation stays inside the first 10s window');
  assert.equal(h.recorded.length, 1, 'repeated S stalls and B churn produce exactly one report per window');

  h.clock.advance(9999 - (h.clock.now() - 1350));
  makeStall(h, 'S');
  assert.equal(h.recorded.length, 1, 'still suppressed at 9999ms after S last record');
  h.clock.advance(1);
  makeStall(h, 'S');
  assert.equal(h.recorded.length, 2, 'second report allowed after 10s elapsed since S last record');
});

test('live unfinalized currentBySession entry evicted from ring stays throttled on supersede', () => {
  const h = harness();
  const firstRecordAt = h.clock.now();
  makeStall(h, 'live');
  assert.equal(h.recorded.length, 1, 'first stall is recorded');

  h.probe.begin('live');
  const liveEntry = h.probe._liveEntry('live');
  liveEntry.t_dispatch = h.clock.now();
  assert.equal(liveEntry.finalized, false, 'live entry is unfinalized');

  for (let i = 0; i < 65; i++) {
    makeCleanDelta(h, `other-live-${i}`);
    h.clock.advance(2);
  }
  assert.equal(h.probe._liveEntry('live'), liveEntry, 'ring churn leaves the live currentBySession entry intact');
  assert.ok(!h.probe.snapshot().some(entry => entry.sid === 'live'), 'live entry left the 64-slot ring');

  h.probe.begin('live');
  assert.equal(h.recorded.length, 1, 'begin supersede of a >120ms frame wait does not bypass the 10s window');

  h.clock.advance(9999 - (h.clock.now() - firstRecordAt));
  makeStall(h, 'live');
  assert.equal(h.recorded.length, 1, 'still throttled at 9999ms after last record');

  h.clock.advance(1);
  h.probe.begin('live');
  const expiredLive = h.probe._liveEntry('live');
  expiredLive.t_dispatch = h.clock.now();
  h.clock.advance(200);
  h.probe.begin('live');
  assert.equal(h.recorded.length, 2, 'supersede path emits normally once the 10s window expires');
  assert.deepEqual(h.recorded.map(r => r.details.session_id), ['live', 'live']);
});

test('stale throttled background entries are still swept from currentBySession', () => {
  const h = harness();
  h.probe.begin('bg');
  h.probe.markThrottled('bg');
  assert.ok(h.probe._liveEntry('bg'), 'throttled entry is tracked before staleness');

  h.clock.advance(5001);
  h.probe.begin('next');
  assert.equal(h.probe._liveEntry('bg'), null, '5s stale sweep still finalizes and removes throttled entries');
  assert.equal(h.recorded.length, 0, 'stale background entry cleanup emits no stall report');
});
