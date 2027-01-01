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
//   resumed by the unified view's mount).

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
  'const pinnedReturningRef = useRef(pinnedJobId != null && unreadNotice != null && unreadNotice.jobId === pinnedJobId);',
  'const pinImportJob = useCallback((jobId) => {',
  'const indexing = !!(idx && idx.running) || pinnedJobId != null;',
  'const collectPendingReceipts = async (excludeId) => {',
  'useIntervalWhen(async () => {',
].map(statementAt);

const moduleFactory = new Function(
  `${MODULE_DECLS.join('\n')}\nreturn { kbLastStartedJobId, kbUnreadReceipts, mergedUnreadReceipt, kbTrackedImportJobs };`,
);

const componentFactory = new Function(
  'env',
  `const { kbUnreadReceipts, mergedUnreadReceipt, kbTrackedImportJobs, invokeTauri, t,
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
    return Promise.resolve(backend ? backend(call) : null);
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
// that job's row, anything else falls back to the global selector.
const makeStatusBackend = () => {
  const state = { named: {}, global: { running: false, done: 2, total: 2, failed: 0 } };
  const backend = (call) => {
    if (call.command === 'kb_index_status') {
      const id = call.args && call.args.jobId;
      if (id) return state.named[id] !== undefined ? state.named[id] : state.global;
      return state.global;
    }
    return null;
  };
  return { state, backend };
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
