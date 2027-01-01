#!/usr/bin/env node
// Behavioural receipt-handoff tests for the knowledge import poll (round-36
// review, PR #1061).
//
// The kb_smoke.js harness covers the visible surfaces, but the two races this
// suite pins live inside the 1s poll callback and its pin bookkeeping, where a
// browser probe can only sample timings. Like kb_paging_behavior.test.mjs, this
// file extracts the real declarations from KnowledgeView.jsx and executes them
// under a minimal React-hooks runtime with a transport mock: the code under
// test is the shipped source, read at test time — a dropped sweep, a lost
// tracked id, or an unguarded render dereference turns these tests red, while
// a pure rename or reformat does not.
//
// Scenarios:
// - a handoff between polls (import C confirmed before any poll reads B's
//   terminal state) must still collect B's refusal receipt while C keeps the
//   pinned progress display;
// - a receipt observed by the pinned read before the handoff still survives
//   pinImportJob (round-17 semantics preserved);
// - the hand-back drains the store and stops sweeping (no receipt replay);
// - a remount with an unread receipt restores the pin over a NULL idx — the
//   state whose unguarded dereference threw during render (the render guard
//   itself is pinned below and exercised live in kb_smoke.js);
// - the outputs-only view must not run the knowledge poll (paused in Outputs,
//   resumed by the unified view's mount);
// - a named read that RESOLVES after pinImportJob already moved the pin to
//   the next import stores the superseded receipt without stomping the new
//   owner's progress, returning flag, or receipt hold, and the next tick
//   keeps the new owner pinned (round-41 review P2);
// - a remount whose only surviving trace is a tracked id (no pin, a finished
//   global state) still schedules the sweep that collects the refusal
//   (round-41 review P2);
// - a transient read error keeps the job tracked so a later tick collects
//   its receipt, with a bounded retry budget for genuinely unreadable jobs
//   (round-41 review P2).

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const SOURCE = readFileSync(
  path.join(here, '..', 'src', 'features', 'knowledge', 'KnowledgeView.jsx'),
  'utf8',
);

// ── source extraction ───────────────────────────────────────────────────────

const skipString = (src, at) => {
  const quote = src[at];
  let i = at + 1;
  while (i < src.length) {
    if (src[i] === '\\') { i += 2; continue; }
    if (src[i] === quote) return i + 1;
    i += 1;
  }
  throw new Error('unterminated string literal');
};

// Returns the whole `const ... ;` / `useIntervalWhen(...);` statement that
// starts with `header`, by scanning to the first `;` at bracket depth 0.
const statementAt = (header) => {
  const at = SOURCE.indexOf(header);
  assert.ok(at >= 0, `KnowledgeView.jsx no longer declares: ${header}`);
  assert.equal(
    SOURCE.indexOf(header, at + 1),
    -1,
    `declaration header must stay unique in KnowledgeView.jsx: ${header}`,
  );
  let depth = 0;
  let i = at;
  while (i < SOURCE.length) {
    const ch = SOURCE[i];
    if (ch === '/' && SOURCE[i + 1] === '/') { i = SOURCE.indexOf('\n', i); if (i < 0) break; continue; }
    if (ch === '/' && SOURCE[i + 1] === '*') { i = SOURCE.indexOf('*/', i) + 2; continue; }
    if (ch === '"' || ch === "'" || ch === '`') { i = skipString(SOURCE, i); continue; }
    if (ch === '{' || ch === '(' || ch === '[') { depth += 1; i += 1; continue; }
    if (ch === '}' || ch === ')' || ch === ']') { depth -= 1; i += 1; continue; }
    if (ch === ';' && depth === 0) return SOURCE.slice(at, i + 1);
    i += 1;
  }
  throw new Error(`unterminated statement for header: ${header}`);
};

const MODULE_DECLS = [
  'let kbLastStartedJobId = null;',
  'const kbUnreadReceipts = new Map();',
  'const mergedUnreadReceipt = () => {',
  'const kbTrackedImportJobs = new Set();',
  'const KB_TRACKED_READ_FAILURE_LIMIT = 5;',
  'const kbSweepReadFailures = new Map();',
].map(statementAt);

// Hook order must stay fixed across renders, exactly as in the component.
const COMPONENT_DECLS = [
  'const [sub, setSub] = useState(outputsOnly ? \'output\' : \'kb\');',
  'const [idx, setIdx] = useState(null);',
  'const [failedFilesLoading, setFailedFilesLoading] = useState(false);',
  'const failedPaginationRef = useRef({',
  'const replaceIndexState = useCallback((next) => {',
  'const [receiptPending, setReceiptPending] = useState(false);',
  'const [unreadNotice, setUnreadNotice] = useState(() => mergedUnreadReceipt());',
  'const unreadNoticeRef = useRef(unreadNotice ? unreadNotice.jobId : null);',
  'const clearUnreadReceipts = useCallback(() => {',
  'const [pinnedJobId, setPinnedJobId] = useState(() => kbLastStartedJobId || (unreadNotice ? unreadNotice.jobId : null));',
  'const pinnedJobIdRef = useRef(pinnedJobId);',
  'const pinnedReturningRef = useRef(pinnedJobId != null && unreadNotice != null && unreadNotice.jobId === pinnedJobId);',
  'const pinImportJob = useCallback((jobId) => {',
  'const indexing = !!(idx && idx.running) || pinnedJobId != null || kbTrackedImportJobs.size > 0;',
  'const collectPendingReceipts = async (excludeId) => {',
  'const dropPinnedJob = (pinnedId) => {',
  'const storeTerminalReceipt = (jobId, s) => {',
  'const runPinnedPhase = async (pinnedId) => {',
  'useIntervalWhen(async () => {',
].map(statementAt);

const moduleFactory = new Function(
  `${MODULE_DECLS.join('\n')}\nreturn { kbLastStartedJobId, kbUnreadReceipts, mergedUnreadReceipt, kbTrackedImportJobs, KB_TRACKED_READ_FAILURE_LIMIT, kbSweepReadFailures };`,
);

const componentFactory = new Function(
  'env',
  `const { kbUnreadReceipts, mergedUnreadReceipt, kbTrackedImportJobs, KB_TRACKED_READ_FAILURE_LIMIT, kbSweepReadFailures, invokeTauri, t,
    useState, useRef, useCallback, useIntervalWhen, outputsOnly, modelUsable, loadColls, loadDocs, activeCollRef } = env;
// kbLastStartedJobId is a module-level \`let\` in the real view — a var binding
// keeps the extracted statements' reassignments legal inside this factory.
var kbLastStartedJobId = env.kbLastStartedJobId;
${COMPONENT_DECLS.join('\n')}
return {
  sub, setSub, idx, setIdx, replaceIndexState, receiptPending, setReceiptPending,
  unreadNotice, setUnreadNotice, unreadNoticeRef, clearUnreadReceipts,
  pinnedJobId, setPinnedJobId, pinnedReturningRef, pinImportJob, indexing,
  collectPendingReceipts,
  // The module-level let is a local var copy inside this factory: expose it
  // through a live getter (a plain property would snapshot the render-time
  // value) so flush() can sync callback writes back before the next render
  // re-copies it from the module.
  get kbLastStartedJobId() { return kbLastStartedJobId; },
};`,
);

// ── minimal hooks runtime ───────────────────────────────────────────────────

const tStub = new Proxy({}, { get: (_target, key) => String(key) });

const createHarness = ({
  backend, outputsOnly = false, modelUsable = true, lastStartedJobId = null, receipts = [],
} = {}) => {
  const mod = moduleFactory();
  // Seed the module-level survive-unmount state BEFORE the first render: the
  // lazy state initializers read them (remount restoration).
  mod.kbLastStartedJobId = lastStartedJobId;
  for (const receipt of receipts) mod.kbUnreadReceipts.set(receipt.jobId, receipt);

  const slots = [];
  const calls = [];
  let hookIndex = 0;
  const pending = [];
  const interval = { callback: null, delayMs: null, enabled: null };

  const useState = (init) => {
    const index = hookIndex;
    hookIndex += 1;
    if (!slots[index]) slots[index] = { value: typeof init === 'function' ? init() : init };
    const slot = slots[index];
    return [slot.value, (next) => { pending.push({ slot, next }); }];
  };
  const useRef = (init) => {
    const index = hookIndex;
    hookIndex += 1;
    if (!slots[index]) slots[index] = { ref: { current: init } };
    return slots[index].ref;
  };
  const useCallback = (fn, deps) => {
    const index = hookIndex;
    hookIndex += 1;
    if (!slots[index]) slots[index] = { fn, deps };
    const slot = slots[index];
    const unchanged = deps && slot.deps && deps.length === slot.deps.length
      && deps.every((dep, i) => dep === slot.deps[i]);
    if (!unchanged) { slot.fn = fn; slot.deps = deps; }
    return slot.fn;
  };
  // The interval hook only records; the tests fire the callback manually as
  // the 1s poll would, so the timing races are deterministic.
  const useIntervalWhen = (callback, delayMs, enabled) => {
    interval.callback = callback;
    interval.delayMs = delayMs;
    interval.enabled = enabled;
  };

  const invokeTauri = (command, args) => {
    const call = { command, args };
    calls.push(call);
    try {
      const result = backend ? backend(call) : null;
      // A rejected promise from the backend adopts the rejection; a synchronous
      // throw converts to one, exactly like the Tauri command boundary.
      return Promise.resolve(result);
    } catch (e) {
      return Promise.reject(e);
    }
  };

  const render = () => {
    hookIndex = 0;
    const env = {
      ...mod, invokeTauri, t: tStub, useState, useRef, useCallback, useIntervalWhen,
      outputsOnly, modelUsable, loadColls: () => {}, loadDocs: () => {}, activeCollRef: { current: null },
    };
    view = componentFactory(env);
  };

  const flush = () => {
    while (pending.length) {
      const { slot, next } = pending.shift();
      slot.value = typeof next === 'function' ? next(slot.value) : next;
    }
    // Sync the factory's local copy of the module-level `let` back before the
    // next render re-copies it from the module: callbacks write the local, the
    // real view writes the single module binding.
    if (view) mod.kbLastStartedJobId = view.kbLastStartedJobId;
    render();
  };

  let view = null;
  render();

  const h = {
    mod,
    calls,
    interval,
    get view() { return view; },
    // Fire a handler the way a click does (from the latest render) without
    // awaiting it; the caller controls when the transport answers. Void
    // handlers (pinImportJob) are supported too.
    click(name, ...args) {
      const result = view[name](...args);
      if (result && typeof result.catch === 'function') result.catch(() => {});
      return result;
    },
    // Drain microtasks, then commit queued state updates and re-render.
    async settle(ticks = 4) {
      for (let i = 0; i < ticks; i += 1) {
        await new Promise((resolve) => { setImmediate(resolve); });
        flush();
      }
    },
    // One poll tick: run the extracted callback (latest render) and settle.
    async tick() {
      assert.ok(interval.callback, 'the poll interval callback must be registered');
      await interval.callback();
      await h.settle();
    },
  };
  return h;
};

// ── fixtures ────────────────────────────────────────────────────────────────

// The mock backend mirrors the real status read: a named job id answers from
// that job's row, anything else falls back to the global selector. Named reads
// can be parked until the test resolves them (a click racing an in-flight
// poll read) or made to reject (a transient store error that propagates out
// of kb_index_status even though the job row exists).
const makeStatusBackend = () => {
  const state = { named: {}, global: { running: false, done: 2, total: 2, failed: 0 } };
  const deferred = new Map();
  const failOnce = new Set();
  const failAlways = new Set();
  const backend = (call) => {
    if (call.command === 'kb_index_status') {
      const id = call.args && call.args.jobId;
      if (id) {
        if (failAlways.has(id) || failOnce.delete(id)) {
          return Promise.reject(new Error('database is locked'));
        }
        if (deferred.has(id)) {
          const parked = deferred.get(id);
          deferred.delete(id);
          return parked;
        }
        return state.named[id] !== undefined ? state.named[id] : state.global;
      }
      return state.global;
    }
    return null;
  };
  // The parked promise reads the state at RESOLVE time, mirroring a backend
  // that answers only after the state has moved on underneath it.
  const deferNamed = (jobId) => {
    let resolve;
    const parked = new Promise((r) => { resolve = r; })
      .then(() => (state.named[jobId] !== undefined ? state.named[jobId] : state.global));
    deferred.set(jobId, parked);
    return () => resolve();
  };
  return {
    state,
    backend,
    deferNamed,
    failNextNamed: (jobId) => failOnce.add(jobId),
    failNamedAlways: (jobId) => failAlways.add(jobId),
  };
};

const runningJob = (jobId, total) => ({
  jobId, running: true, resumable: false, collectionId: 2,
  done: 0, total, failed: 0, currentPath: null, currentChunksDone: 0, currentChunksTotal: 0,
  skippedFiles: [], failedFiles: [],
});

const refusedJob = (jobId, name) => ({
  jobId, running: false, resumable: false, collectionId: 2,
  done: 2, total: 2, failed: 0, currentPath: null, currentChunksDone: 0, currentChunksTotal: 0,
  skippedFiles: [{ itemId: 9, name, path: `/tmp/${name}`, error: 'refused partial replace: sheet 2' }],
  failedFiles: [],
});

const namedReads = (h, jobId) => h.calls.filter((call) => call.command === 'kb_index_status' && call.args && call.args.jobId === jobId);

// ── round-36 review P2: a handoff between polls must not lose the receipt ──

test('a handoff between polls still collects the replaced job\u2019s terminal receipt', async () => {
  const { state, backend } = makeStatusBackend();
  const h = createHarness({ backend });

  // Start import B (the add-sources handler pins it and shows its progress).
  state.named['job-B'] = runningJob('job-B', 2);
  h.click('pinImportJob', 'job-B');
  h.view.replaceIndexState(runningJob('job-B', 2));
  await h.settle();
  assert.equal(h.view.pinnedJobId, 'job-B', 'precondition: B owns the pin');

  // Tick 1: the named read observes B running.
  await h.tick();
  assert.equal(namedReads(h, 'job-B').length, 1, 'precondition: the poll reads B by ID');

  // B finishes with the refused partial replacement BETWEEN polls — no poll
  // has observed the terminal state yet.
  state.named['job-B'] = refusedJob('job-B', 'refused.md');

  // The user confirms import C before the next one-second tick: pinImportJob
  // replaces the remembered ids and C owns the pinned progress display.
  state.named['job-C'] = runningJob('job-C', 1);
  h.click('pinImportJob', 'job-C');
  h.view.replaceIndexState(runningJob('job-C', 1));
  await h.settle();
  assert.equal(h.view.pinnedJobId, 'job-C', 'precondition: C owns the pin after the handoff');

  // Tick 2: C's progress stays pinned AND B's refusal must be collected by
  // the continued tracking sweep.
  await h.tick();
  assert.ok(namedReads(h, 'job-B').length >= 2, 'the poll must keep reading B by ID after the handoff');
  assert.equal(namedReads(h, 'job-C').length >= 1, true, 'C keeps its named read');

  const collected = h.mod.kbUnreadReceipts.get('job-B');
  assert.ok(collected, 'B\u2019s refusal receipt must be collected into the unread store');
  assert.equal(collected.skippedFiles[0].name, 'refused.md', 'the kept-reason receipt carries the refusal');
  assert.equal(h.view.unreadNotice && h.view.unreadNotice.jobId, 'job-B',
    'the unread notice must surface B\u2019s reason while C owns the pinned display');

  // C's progress display is preserved: idx stays on C, running, pinned.
  assert.equal(h.view.idx && h.view.idx.jobId, 'job-C', 'the progress display must stay on C');
  assert.equal(h.view.idx.running, true, 'C is still running');
  assert.equal(h.view.pinnedJobId, 'job-C', 'C keeps the pin');
  assert.equal(h.view.indexing, true, 'the panel stays in its indexing state');
  assert.equal(h.view.receiptPending, false, 'C\u2019s progress is not held back by B\u2019s receipt');
});

test('a receipt the pinned read observed before the handoff still survives pinImportJob', async () => {
  const { state, backend } = makeStatusBackend();
  const h = createHarness({ backend });

  state.named['job-B'] = runningJob('job-B', 2);
  h.click('pinImportJob', 'job-B');
  h.view.replaceIndexState(runningJob('job-B', 2));
  await h.settle();
  await h.tick();

  // B lands terminal and the NEXT pinned read observes it (the round-17
  // ordering): the receipt moves into the unread store on that tick.
  state.named['job-B'] = refusedJob('job-B', 'observed.md');
  await h.tick();
  assert.ok(h.mod.kbUnreadReceipts.get('job-B'), 'precondition: the observed receipt is stored');

  // The handoff to C must not discard it; the unread notice keeps displaying
  // it independently of C's pinned progress.
  state.named['job-C'] = runningJob('job-C', 1);
  h.click('pinImportJob', 'job-C');
  h.view.replaceIndexState(runningJob('job-C', 1));
  await h.settle();
  await h.tick();

  assert.equal(h.view.unreadNotice && h.view.unreadNotice.jobId, 'job-B',
    'the observed receipt must survive the pin reset');
  assert.equal(h.view.idx && h.view.idx.jobId, 'job-C', 'C keeps the progress display');
  // The sweep must not re-read or replay an already-collected receipt.
  const before = namedReads(h, 'job-B').length;
  await h.tick();
  assert.equal(namedReads(h, 'job-B').length, before, 'a collected receipt is never re-read');
});

test('the hand-back drains the store and the sweep goes quiet', async () => {
  const { state, backend } = makeStatusBackend();
  const h = createHarness({
    backend,
    lastStartedJobId: 'job-B',
    receipts: [refusedJob('job-B', 'held.md')],
  });

  // Mount with an unread receipt (held while the panel could not display it).
  state.named['job-B'] = refusedJob('job-B', 'held.md');
  state.named['job-C'] = runningJob('job-C', 1);
  h.mod.kbTrackedImportJobs.add('job-B');
  await h.settle();
  assert.equal(h.view.pinnedJobId, 'job-B', 'precondition: the pin is restored on mount');

  // Panel visible (sub kb): the first tick hands back to the global state and
  // drains the store; the tracked id is consumed with it.
  await h.tick();
  assert.equal(h.view.pinnedJobId, null, 'the hand-back clears the pin');
  assert.equal(h.view.unreadNotice, null, 'the displayed receipt is dropped from the notice');
  assert.equal(h.mod.kbUnreadReceipts.size, 0, 'the store is empty after display');
  assert.equal(h.mod.kbTrackedImportJobs.size, 0, 'the tracked set is drained');
  assert.equal(h.view.idx && h.view.idx.running, false, 'the global state owns the display again');

  // Subsequent ticks read only the global state — no named re-reads.
  const before = h.calls.length;
  await h.tick();
  assert.equal(h.calls.slice(before).filter((call) => call.args && call.args.jobId).length, 0,
    'no tracked job remains to sweep');
});

test('a remount with an unread receipt restores the pin over a null idx', async () => {
  const { state, backend } = makeStatusBackend();
  // The whole view unmounted with the receipt unread: only the module store
  // and the last started id survive. On return the pin is restored while idx
  // is still null — the exact state whose unguarded render dereference threw
  // when the user opened a collection before the first tick.
  const h = createHarness({
    backend,
    lastStartedJobId: 'job-B',
    receipts: [refusedJob('job-B', 'refused.md')],
  });

  assert.equal(h.view.pinnedJobId, 'job-B', 'the last started job wins the restored pin');
  assert.equal(h.view.idx, null, 'no progress has been fetched yet');
  assert.equal(h.view.indexing, true, 'the pin alone makes indexing true — the render guard must cover this');
  assert.equal(h.view.unreadNotice && h.view.unreadNotice.jobId, 'job-B', 'the unread receipt is restored');
  assert.equal(h.view.receiptPending, false, 'the transient hold flag dies with the unmount');

  // The first tick recovers: global hand-back, receipt displayed then cleared.
  state.global = { jobId: 'job-old', running: false, done: 2, total: 2, failed: 0 };
  await h.tick();
  assert.equal(h.view.pinnedJobId, null, 'the restored pin hands back');
  assert.equal(h.view.idx && h.view.idx.jobId, 'job-old', 'the global state takes over');
  assert.equal(h.mod.kbUnreadReceipts.size, 0, 'the receipt was displayed and dropped');
});

test('the outputs-only view pauses the knowledge poll and the unified view runs it', async () => {
  const { backend } = makeStatusBackend();

  // Outputs-only mount with an ongoing pin: the poll must be disabled.
  const outputs = createHarness({ backend, outputsOnly: true, lastStartedJobId: 'job-B', receipts: [refusedJob('job-B', 'refused.md')] });
  assert.equal(outputs.view.pinnedJobId, 'job-B', 'precondition: the pin is restored in Outputs too');
  assert.equal(outputs.view.indexing, true, 'precondition: the pin alone would enable the poll');
  assert.equal(outputs.interval.enabled, false, 'the Outputs-only view must not query knowledge status');
  assert.equal(outputs.interval.delayMs, 1000, 'the cadence is unchanged');

  // The unified knowledge view (the return) runs the poll again.
  const unified = createHarness({ backend, outputsOnly: false, lastStartedJobId: 'job-B', receipts: [refusedJob('job-B', 'refused.md')] });
  assert.equal(unified.interval.enabled, true, 'returning to Knowledge resumes the poll');
});

// ── round-41 review P2: a named read that resolves after the pin moved ──────

test('a named read resolving after the pin moved stores the superseded receipt and leaves the new owner alone', async () => {
  const { state, backend, deferNamed } = makeStatusBackend();
  const h = createHarness({ backend });

  // Start import B (the add-sources handler pins it and shows its progress).
  state.named['job-B'] = runningJob('job-B', 2);
  h.click('pinImportJob', 'job-B');
  h.view.replaceIndexState(runningJob('job-B', 2));
  await h.settle();
  assert.equal(h.view.pinnedJobId, 'job-B', 'precondition: B owns the pin');

  // Fire the poll tick manually but PARK it on B's named read: the answer
  // only arrives after the click below (the reviewer's return order: C's
  // start first, then B's terminal status).
  const resolveB = deferNamed('job-B');
  const parkedTick = h.interval.callback();
  await new Promise((resolve) => { setImmediate(resolve); });
  assert.equal(namedReads(h, 'job-B').length, 1, 'precondition: the tick is parked on B’s named read');

  // While B's read is outstanding, the Files button's start of C resolves:
  // pinImportJob hands the pin to C and replaces the progress display.
  state.named['job-C'] = runningJob('job-C', 1);
  h.click('pinImportJob', 'job-C');
  h.view.replaceIndexState(runningJob('job-C', 1));
  await h.settle();
  assert.equal(h.view.pinnedJobId, 'job-C', 'precondition: C owns the pin now');

  // B terminalizes and its parked read finally answers — AFTER the handoff.
  state.named['job-B'] = refusedJob('job-B', 'late.md');
  resolveB();
  await parkedTick;
  await h.settle();

  // The superseded receipt is still stored for the unread notice…
  const collected = h.mod.kbUnreadReceipts.get('job-B');
  assert.ok(collected, 'B’s late terminal receipt must be stored');
  assert.equal(collected.skippedFiles[0].name, 'late.md', 'the stored receipt carries the refusal');
  assert.equal(h.view.unreadNotice && h.view.unreadNotice.jobId, 'job-B',
    'the notice surfaces the superseded refusal');
  // …but it must not stomp C's progress or claim the shared returning flag.
  assert.equal(h.view.idx && h.view.idx.jobId, 'job-C', 'the display must stay on C');
  assert.equal(h.view.idx.running, true, 'C is still running');
  assert.equal(h.view.receiptPending, false, 'the returning hold belongs to C, not to B’s late read');

  // The next tick keeps C pinned: no hand-back while C still runs.
  await h.tick();
  assert.equal(h.view.pinnedJobId, 'job-C', 'C keeps the pin');
  assert.equal(h.mod.kbLastStartedJobId, 'job-C', 'C’s last-started marker survives the late read');
  assert.equal(h.view.idx && h.view.idx.jobId, 'job-C', 'the display stays on C');
  assert.equal(h.view.indexing, true, 'the poll stays enabled while C runs');
  assert.equal(namedReads(h, 'job-B').length, 1, 'the superseded receipt is collected exactly once');
});

// ── round-41 review P2: a remount with only a tracked id still sweeps ───────

test('a remount with a tracked job but no pin still schedules the sweep', async () => {
  const { state, backend } = makeStatusBackend();
  // The state that survives the unmount: C's id is still tracked, the
  // last-started marker was already consumed (hand-back), no receipt is
  // unread, and the global selector answers with the OLDER failed job A
  // (import_jobs.rs orders done_with_errors ahead of the finished C).
  // C refused a partial replacement while the view was away.
  state.global = { jobId: 'job-A', running: false, done: 1, total: 3, failed: 2 };
  state.named['job-C'] = refusedJob('job-C', 'remount.md');
  const h = createHarness({ backend });
  h.mod.kbTrackedImportJobs.add('job-C');
  await h.settle();

  assert.equal(h.view.pinnedJobId, null, 'precondition: no pin survives the remount');
  assert.equal(h.view.unreadNotice, null, 'precondition: no unread receipt survived');
  assert.equal(h.view.idx, null, 'precondition: no progress has been fetched yet');
  assert.equal(h.interval.enabled, true,
    'a tracked job must keep the poll enabled so its sweep can run');

  await h.tick();
  const collected = h.mod.kbUnreadReceipts.get('job-C');
  assert.ok(collected, 'C’s refusal must be collected by the remounted sweep');
  assert.equal(collected.skippedFiles[0].name, 'remount.md', 'the collected receipt carries C’s refusal');
  assert.equal(h.view.unreadNotice && h.view.unreadNotice.jobId, 'job-C',
    'the notice surfaces why the old index was kept');
  assert.equal(h.mod.kbTrackedImportJobs.has('job-C'), false, 'the collected id leaves the tracked set');
  assert.equal(h.view.idx && h.view.idx.jobId, 'job-A',
    'the global selector answers with the older failed job A');
});

// ── round-41 review P2: a transient read error must not lose the receipt ────

test('a transient sweep read error keeps the receipt collectable', async () => {
  const { state, backend, failNextNamed } = makeStatusBackend();
  const h = createHarness({ backend });

  // B ran, was observed running by one tick, and terminalized between polls;
  // C owns the pin and keeps the poll alive (C retains progress).
  state.named['job-B'] = runningJob('job-B', 2);
  h.click('pinImportJob', 'job-B');
  h.view.replaceIndexState(runningJob('job-B', 2));
  await h.settle();
  await h.tick();
  state.named['job-B'] = refusedJob('job-B', 'flaky.md');
  state.named['job-C'] = runningJob('job-C', 1);
  h.click('pinImportJob', 'job-C');
  h.view.replaceIndexState(runningJob('job-C', 1));
  await h.settle();

  // The sweep's first read of B rejects: a transient store error propagates
  // through kb_index_status even though B's row still exists.
  failNextNamed('job-B');
  await h.tick();

  assert.equal(h.mod.kbTrackedImportJobs.has('job-B'), true,
    'a rejected read is not proof of removal — B stays tracked');
  assert.equal(h.view.pinnedJobId, 'job-C', 'C keeps the pin');
  assert.equal(h.view.idx && h.view.idx.jobId, 'job-C', 'C keeps the display');

  // The next tick retries B and collects the receipt.
  await h.tick();
  const collected = h.mod.kbUnreadReceipts.get('job-B');
  assert.ok(collected, 'B’s refusal must still be collected after the transient error');
  assert.equal(collected.skippedFiles[0].name, 'flaky.md', 'the recovered receipt carries the refusal');
  assert.equal(h.view.unreadNotice && h.view.unreadNotice.jobId, 'job-B',
    'the notice surfaces the recovered refusal');
});

test('a transient pinned-read error drops only the pin and keeps the receipt collectable', async () => {
  const { state, backend, failNextNamed } = makeStatusBackend();
  const h = createHarness({ backend });

  state.named['job-B'] = runningJob('job-B', 2);
  h.click('pinImportJob', 'job-B');
  h.view.replaceIndexState(runningJob('job-B', 2));
  await h.settle();

  // B's pinned read rejects once (the same transient store error).
  failNextNamed('job-B');
  await h.tick();

  assert.equal(h.mod.kbTrackedImportJobs.has('job-B'), true,
    'the pinned job stays tracked after a transient read error');
  assert.equal(h.view.pinnedJobId, null,
    'the pin itself is dropped — the display must not stay stuck on an unreadable owner');

  // The next tick's sweep recovers the terminal state once B lands it.
  state.named['job-B'] = refusedJob('job-B', 'pinned-flaky.md');
  await h.tick();
  const collected = h.mod.kbUnreadReceipts.get('job-B');
  assert.ok(collected, 'the receipt is collected by the sweep after the pin dropped');
  assert.equal(collected.skippedFiles[0].name, 'pinned-flaky.md', 'the recovered receipt carries the refusal');
});

test('a tracked job whose reads keep failing is eventually dropped from the sweep', async () => {
  const { state, backend, failNamedAlways } = makeStatusBackend();
  const h = createHarness({ backend });

  state.named['job-B'] = runningJob('job-B', 2);
  h.click('pinImportJob', 'job-B');
  h.view.replaceIndexState(runningJob('job-B', 2));
  await h.settle();

  // Every read of B rejects from here on: the budget must retry before it
  // concludes the job is unreadable, then stop sweeping it.
  failNamedAlways('job-B');
  for (let i = 0; i < 8; i += 1) await h.tick();

  assert.ok(
    namedReads(h, 'job-B').length >= h.mod.KB_TRACKED_READ_FAILURE_LIMIT,
    'the budget retries the read before concluding the job is unreadable',
  );
  assert.equal(h.mod.kbTrackedImportJobs.has('job-B'), false,
    'persistent failures eventually stop the sweep');
  assert.equal(h.mod.kbSweepReadFailures.has('job-B'), false,
    'the failure budget is cleared with the job');
});

// ── source contract: the render guard on the collection add button ──────────

test('the collection add button shows a pending label until progress exists', () => {
  // The pin alone makes `indexing` true, and after a remount with an unread
  // receipt `idx` is still null — the label dereferenced idx.done/idx.total
  // unguarded and threw during render when a collection was opened before the
  // first poll tick. The label must now dereference idx only behind an
  // existence check and fall back to the pending label.
  assert.doesNotMatch(
    SOURCE,
    /indexing \? `\$\{t\.kbIndexing\} \$\{idx\.done\}\/\$\{idx\.total\}` : t\.kbAdd/,
    'the unguarded idx.done/idx.total dereference must be gone',
  );
  assert.match(
    SOURCE,
    /indexing \? \(idx && typeof idx\.done === 'number' && typeof idx\.total === 'number'[\s\S]{0,80}t\.kbIndexing\) : t\.kbAdd/,
    'the add button must show the pending label until progress exists',
  );
});
