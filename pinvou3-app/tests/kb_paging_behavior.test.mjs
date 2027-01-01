#!/usr/bin/env node
// Behavioural paging tests for the knowledge tables (PR #847 follow-up).
//
// Why this file exists: the paging-stamp / publish-contract suites pin the
// SOURCE TEXT of KnowledgeView.jsx, and the only runtime harness (kb_smoke.js)
// mocks `kb_documents` with 2 rows and `kb_search` with 3 rows against a
// 200-row page size, so `hasMore` is never true and loadMoreSearch /
// loadMoreDocs / loadMoreAllDocs never execute anywhere in the repo. Every
// paging race the PR is built around was therefore unverifiable.
//
// What this file does instead: it extracts the real declarations (state,
// generation refs, dedupe helper, reset + continuation callbacks) from
// KnowledgeView.jsx and executes them under a minimal React-hooks runtime
// (useState / useRef / useCallback / useEffect) with a transport mock that
// honours `limit` / `offset` / the keyset cursor. The code under test is the
// shipped source, read at test time — a removed guard, a dropped stamp or a
// non-deduping append turns these tests red, while a pure rename or reformat
// does not.
//
// No production file is modified: the extraction is done here, in the test.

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

// Returns the whole `const ... ;` / `useEffect(...);` statement that starts
// with `header`, by scanning to the first `;` at bracket depth 0.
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
  'const kbCache = {',
  'const KB_ALL_DOCS_CACHE_CAP = 2000;',
  'const capCachedAllDocs = (docs) =>',
  'const KB_DOCS_PAGE_SIZE = 200;',
  'const KB_SEARCH_PAGE_SIZE = 200;',
  'const kbUnreadReceipts = new Map();',
  'const mergedUnreadReceipt = () => {',
].map(statementAt);

// Hook order must stay fixed across renders, exactly as in the component.
const COMPONENT_DECLS = [
  'const [results, setResults] = useState([]);',
  'const [searched, setSearched] = useState(false);',
  'const CATS = [',
  'const searchCursorOf = (page) =>',
  'const [searchPaging, setSearchPaging] = useState({',
  'const searchGenerationRef = useRef(0);',
  'const dedupeAppendBy = (prev, page, keyOf) =>',
  'const buildSearchQuery = (catKey, text, cursor) =>',
  'const runSearch = async (catKey, text) =>',
  'const loadMoreSearch = async () =>',
  'const [colls, setColls] = useState(kbCache.colls);',
  'const [activeColl, setActiveColl] = useState(null);',
  'const activeCollRef = useRef(activeColl);',
  'useEffect(() => { activeCollRef.current = activeColl; }, [activeColl]);',
  'const [docs, setDocs] = useState([]);',
  'const [allDocs, setAllDocs] = useState(kbCache.allDocs);',
  'const [docsPaging, setDocsPaging] = useState({',
  'const [docsLoadError, setDocsLoadError] = useState(false);',
  'const [allDocsLoadError, setAllDocsLoadError] = useState(false);',
  'const [docsLoadedCollId, setDocsLoadedCollId] = useState(null);',
  'const [allDocsPaging, setAllDocsPaging] = useState({',
  'const [idx, setIdx] = useState(null);',
  'const [failedFilesLoading, setFailedFilesLoading] = useState(false);',
  'const failedPaginationRef = useRef({',
  'const replaceIndexState = useCallback((next) => {',
  'const [embedInfo, setEmbedInfo] = useState(kbCache.embedInfo);',
  'const [kbModel, setKbModel] = useState(kbCache.model);',
  'const docsGenerationRef = useRef(0);',
  'const allDocsGenerationRef = useRef(0);',
  'const loadDocs = async (cid) => {',
  'const loadMoreDocs = async () => {',
  'const [receiptPending, setReceiptPending] = useState(false);',
  'const [unreadNotice, setUnreadNotice] = useState(() => mergedUnreadReceipt());',
  'const unreadNoticeRef = useRef(unreadNotice ? unreadNotice.jobId : null);',
  'const loadColls = useCallback(async () => {',
  'const loadMoreAllDocs = async () => {',
].map(statementAt);

const moduleFactory = new Function(
  `${MODULE_DECLS.join('\n')}\nreturn { kbCache, KB_DOCS_PAGE_SIZE, KB_SEARCH_PAGE_SIZE, capCachedAllDocs, kbUnreadReceipts, mergedUnreadReceipt };`,
);

const componentFactory = new Function(
  'env',
  `const { kbCache, KB_DOCS_PAGE_SIZE, KB_SEARCH_PAGE_SIZE, capCachedAllDocs, mergedUnreadReceipt, invokeTauri, t, useState, useRef, useCallback, useEffect } = env;
${COMPONENT_DECLS.join('\n')}
return {
  results, searched, searchPaging, runSearch, loadMoreSearch,
  colls, activeColl, setActiveColl, activeCollRef,
  docs, allDocs, docsPaging, allDocsPaging, docsLoadError, allDocsLoadError, docsLoadedCollId,
  loadDocs, loadMoreDocs, loadColls, loadMoreAllDocs,
  searchGenerationRef, docsGenerationRef, allDocsGenerationRef,
  unreadNotice, setUnreadNotice, unreadNoticeRef,
};`,
);

// ── minimal hooks runtime ───────────────────────────────────────────────────

const tStub = new Proxy({}, { get: (_target, key) => String(key) });

const createHarness = ({ backend } = {}) => {
  const mod = moduleFactory();
  const slots = [];
  const calls = [];
  let hookIndex = 0;
  const pending = [];
  let effects = [];
  let view = null;
  let hold = 0;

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
  const useEffect = (fn) => { effects.push(fn); };

  const invokeTauri = (command, args) => {
    const call = { command, args, held: false };
    calls.push(call);
    if (hold > 0) {
      hold -= 1;
      call.held = true;
      return new Promise((resolve, reject) => { call.resolve = resolve; call.reject = reject; });
    }
    return Promise.resolve(backend ? backend(call) : null);
  };

  const render = () => {
    hookIndex = 0;
    effects = [];
    view = componentFactory({
      ...mod, invokeTauri, t: tStub, useState, useRef, useCallback, useEffect,
    });
    const queued = effects;
    effects = [];
    queued.forEach((effect) => { effect(); });
  };

  const flush = () => {
    while (pending.length) {
      const { slot, next } = pending.shift();
      slot.value = typeof next === 'function' ? next(slot.value) : next;
    }
    render();
  };

  render();

  return {
    mod,
    calls,
    get view() { return view; },
    holdNext(count = 1) { hold = count; },
    release(call, value) { call.resolve(value); },
    reject(call, error) { call.reject(error); },
    // Fire a handler the way a click does (from the latest render) without
    // awaiting it; the caller controls when the transport answers.
    click(name, ...args) {
      const promise = view[name](...args);
      promise.catch(() => {});
      return promise;
    },
    // Drain microtasks, then commit queued state updates and re-render.
    async settle(ticks = 4) {
      for (let i = 0; i < ticks; i += 1) {
        await new Promise((resolve) => { setImmediate(resolve); });
        flush();
      }
    },
  };
};

// ── fixtures: a backend that really pages ───────────────────────────────────

const makeDocs = (count, { collectionId = 1, startId = 1 } = {}) => Array.from(
  { length: count },
  (_, i) => ({
    id: startId + i,
    collectionId,
    collName: `coll-${collectionId}`,
    path: `/docs/${collectionId}/${startId + i}.md`,
    name: `doc-${startId + i}.md`,
    mtime: 1700000000,
  }),
);

// Search rows are ordered (mtime DESC, id DESC) — the keyset cursor contract.
const makeFiles = (count) => Array.from(
  { length: count },
  (_, i) => ({
    id: 1000 + i,
    path: `/files/${String(i).padStart(5, '0')}.md`,
    name: `file-${i}.md`,
    mtime: 2000000 - i,
  }),
);

const makeBackend = ({ collDocs = {}, allDocs = [], files = [], colls = [] }) => {
  // The search lane's keyset cursor presumes the backend order
  // (mtime DESC, id DESC); a fixture that violates it would be sliced
  // into fiction, so the mock refuses one up front.
  for (let i = 1; i < files.length; i += 1) {
    const prev = files[i - 1];
    const row = files[i];
    assert.ok(
      prev.mtime > row.mtime || (prev.mtime === row.mtime && prev.id > row.id),
      `search fixture must follow the (mtime DESC, id DESC) contract at index ${i}`,
    );
  }
  return (call) => {
    const { command, args } = call;
    if (command === 'kb_documents') {
      const table = args.collectionId === 0 ? allDocs : (collDocs[args.collectionId] || []);
      return table.slice(args.offset, args.offset + args.limit);
    }
    if (command === 'kb_search') {
      const query = args.query;
      const window = query.mtimeBefore === undefined
        ? files
        : files.filter((row) => row.mtime < query.mtimeBefore
          || (row.mtime === query.mtimeBefore && row.id < query.idBefore));
      return window.slice(0, query.limit);
    }
    if (command === 'kb_collection_list') return colls;
    return null;
  };
};

const ids = (rows) => rows.map((row) => row.id);
const paths = (rows) => rows.map((row) => row.path);
const lastCall = (h, command) => h.calls.filter((call) => call.command === command).pop();

// ── per-collection documents lane ───────────────────────────────────────────

test('docs lane: a full first page reaches load-more, and the continuation covers every row exactly once', async () => {
  const coll = makeDocs(250);
  const h = createHarness({ backend: makeBackend({ collDocs: { 1: coll } }) });
  const pageSize = h.mod.KB_DOCS_PAGE_SIZE;

  h.view.setActiveColl({ id: 1, name: 'A' });
  h.click('loadDocs', 1);
  await h.settle();

  assert.equal(h.view.docs.length, pageSize, 'the reset lands exactly one page');
  assert.deepEqual(
    h.view.docsPaging,
    { gen: 1, collId: 1, offset: pageSize, hasMore: true, loading: false },
    'a full page must leave hasMore true and the next offset at the page size',
  );
  assert.equal(h.view.docsLoadedCollId, 1, 'the landed page owns the rendered rows');

  h.click('loadMoreDocs');
  await h.settle();

  assert.deepEqual(
    lastCall(h, 'kb_documents').args,
    { collectionId: 1, limit: pageSize, offset: pageSize },
    'the continuation must continue from the stamped offset of the stamped collection',
  );
  assert.deepEqual(ids(h.view.docs), ids(coll), 'no row dropped and no row duplicated across the two pages');
  assert.deepEqual(
    h.view.docsPaging,
    { gen: 1, collId: 1, offset: coll.length, hasMore: false, loading: false },
    'a short last page must collapse hasMore and advance the offset by the page length',
  );
});

test('docs lane: a continuation is refused when the focused collection differs from the stamped one', async () => {
  const h = createHarness({
    backend: makeBackend({ collDocs: { 1: makeDocs(250), 2: makeDocs(10, { collectionId: 2, startId: 5000 }) } }),
  });

  h.view.setActiveColl({ id: 1, name: 'A' });
  h.click('loadDocs', 1);
  await h.settle();
  assert.equal(h.view.docsPaging.hasMore, true, 'precondition: the footer is live');

  // The heading moves to B without a reset landing yet (the poll / a click
  // can do exactly this): the footer still carries A's offset.
  h.view.setActiveColl({ id: 2, name: 'B' });
  await h.settle();
  const before = h.calls.length;
  h.click('loadMoreDocs');
  await h.settle();

  assert.equal(h.calls.length, before, 'no continuation may be sent for a foreign offset');
  assert.equal(h.view.docsPaging.offset, h.mod.KB_DOCS_PAGE_SIZE, 'the stale offset must not advance');
});

test('docs lane: a refresh in flight refuses a load-more click for the whole window', async () => {
  const coll = makeDocs(250);
  const h = createHarness({ backend: makeBackend({ collDocs: { 1: coll } }) });

  h.view.setActiveColl({ id: 1, name: 'A' });
  h.click('loadDocs', 1);
  await h.settle();

  h.holdNext(1);
  h.click('loadDocs', 1); // same-collection refresh, still in flight
  await h.settle();
  assert.equal(h.view.docsPaging.loading, true, 'the entry stamp marks the refresh in flight');

  const before = h.calls.length;
  h.click('loadMoreDocs');
  await h.settle();
  assert.equal(h.calls.length, before, 'the old offset must not be fired under the new generation');

  h.release(h.calls[before - 1], coll.slice(0, h.mod.KB_DOCS_PAGE_SIZE));
  await h.settle();
  assert.equal(h.view.docsPaging.offset, h.mod.KB_DOCS_PAGE_SIZE, 'the landed replacement publishes the real next offset');
});

test('docs lane: a continuation landing after a newer reset is dropped whole', async () => {
  const coll = makeDocs(450);
  const h = createHarness({ backend: makeBackend({ collDocs: { 1: coll } }) });

  h.view.setActiveColl({ id: 1, name: 'A' });
  h.click('loadDocs', 1);
  await h.settle();

  h.holdNext(1);
  h.click('loadMoreDocs'); // continuation of generation 1, held
  await h.settle();
  const stale = h.calls[h.calls.length - 1];

  h.click('loadDocs', 1); // newer reset lands first
  await h.settle();

  h.release(stale, coll.slice(200, 400));
  await h.settle();

  assert.deepEqual(ids(h.view.docs), ids(coll.slice(0, 200)), 'the superseded page must not be appended onto the fresh reset');
  assert.deepEqual(
    h.view.docsPaging,
    { gen: 2, collId: 1, offset: 200, hasMore: true, loading: false },
    'the stale landing must not touch the newer paging state',
  );
});

test('docs lane: two load-more clicks before a re-render never double-append a page', async () => {
  const coll = makeDocs(450);
  const h = createHarness({ backend: makeBackend({ collDocs: { 1: coll } }) });

  h.view.setActiveColl({ id: 1, name: 'A' });
  h.click('loadDocs', 1);
  await h.settle();

  // Both clicks run against the same render, so the in-flight stamp cannot
  // refuse the second one — the append must still be idempotent.
  h.click('loadMoreDocs');
  h.click('loadMoreDocs');
  await h.settle();

  assert.equal(
    h.calls.filter((call) => call.command === 'kb_documents' && call.args.offset === 200).length,
    2,
    'both clicks are accepted (the second guard only exists after a re-render)',
  );
  assert.deepEqual(ids(h.view.docs), ids(coll.slice(0, 400)), 'the same page delivered twice appends once');
  assert.equal(h.view.docsPaging.offset, 400, 'the offset advances by one page, not by two');
});

test('docs lane: a click after the in-flight stamp is refused', async () => {
  const coll = makeDocs(450);
  const h = createHarness({ backend: makeBackend({ collDocs: { 1: coll } }) });

  h.view.setActiveColl({ id: 1, name: 'A' });
  h.click('loadDocs', 1);
  await h.settle();

  h.holdNext(1);
  h.click('loadMoreDocs');
  await h.settle();

  const before = h.calls.length;
  h.click('loadMoreDocs');
  await h.settle();
  assert.equal(h.calls.length, before, 'a second click while the first page is in flight must not fire');

  h.release(h.calls[before - 1], coll.slice(200, 400));
  await h.settle();
  assert.deepEqual(ids(h.view.docs), ids(coll.slice(0, 400)), 'the single accepted continuation still lands');
});

test('docs lane: a continuation is refused when a reset bumped the generation in the same batch', async () => {
  const coll = makeDocs(450);
  const h = createHarness({ backend: makeBackend({ collDocs: { 1: coll } }) });

  h.view.setActiveColl({ id: 1, name: 'A' });
  h.click('loadDocs', 1);
  await h.settle();

  // The reset bumps the generation ref synchronously, but its state stamp is
  // still queued: a click handled from the previous render sees the old
  // offset with loading false, and only the generation check refuses it.
  h.holdNext(1);
  h.click('loadDocs', 1);
  const before = h.calls.length;
  h.click('loadMoreDocs');
  await h.settle();

  assert.equal(h.calls.length, before, 'the old offset must not be fired once a newer reset owns the generation');
  h.release(h.calls[before - 1], coll.slice(0, 200));
  await h.settle();
  assert.deepEqual(ids(h.view.docs), ids(coll.slice(0, 200)), 'only the reset page is present');
});

test('docs lane: a failed reset collapses the footer and a newer success is not collapsed by the stale failure', async () => {
  const coll = makeDocs(450);
  const h = createHarness({ backend: makeBackend({ collDocs: { 1: coll } }) });

  h.view.setActiveColl({ id: 1, name: 'A' });
  h.click('loadDocs', 1);
  await h.settle();

  h.holdNext(1);
  h.click('loadDocs', 1); // older refresh, will fail
  await h.settle();
  const failing = h.calls[h.calls.length - 1];

  h.click('loadDocs', 1); // newer refresh succeeds
  await h.settle();
  assert.equal(h.view.docsPaging.hasMore, true, 'the newer reset publishes a live footer');

  h.reject(failing, new Error('backend down'));
  await h.settle();

  assert.equal(h.view.docsPaging.hasMore, true, 'a superseded failure must not collapse the newer footer');
  assert.equal(h.view.docsLoadError, false, 'a superseded failure must not raise the error banner');
});

test('docs lane: a fresh reset failure collapses the footer and raises the error banner', async () => {
  const coll = makeDocs(250);
  const h = createHarness({ backend: makeBackend({ collDocs: { 1: coll } }) });

  h.view.setActiveColl({ id: 1, name: 'A' });
  h.holdNext(1);
  h.click('loadDocs', 1); // the first refresh, will fail
  await h.settle();
  assert.equal(h.view.docsPaging.loading, true, 'precondition: the failed refresh is stamped in flight');

  h.reject(h.calls[h.calls.length - 1], new Error('backend down'));
  await h.settle();

  assert.deepEqual(
    h.view.docsPaging,
    { gen: 1, collId: 1, offset: 0, hasMore: false, loading: false },
    'the failed reset must collapse the footer and keep the stamped identity',
  );
  assert.equal(h.view.docsLoadError, true, 'the failed reset must raise the error banner');

  h.click('loadDocs', 1); // the retry affordance re-enters through loadDocs
  await h.settle();
  assert.equal(h.view.docsLoadError, false, 'a retry clears the error banner');
  assert.deepEqual(
    h.view.docsPaging,
    { gen: 2, collId: 1, offset: h.mod.KB_DOCS_PAGE_SIZE, hasMore: true, loading: false },
    'the retry publishes a live footer again',
  );
});

// ── all-documents lane ──────────────────────────────────────────────────────

test('all-docs lane: pages the same way and drops a continuation that lands after a newer reset', async () => {
  const all = makeDocs(450, { collectionId: 0 });
  const h = createHarness({ backend: makeBackend({ allDocs: all, colls: [{ id: 1, name: 'A' }] }) });
  const pageSize = h.mod.KB_DOCS_PAGE_SIZE;

  h.click('loadColls');
  await h.settle();
  assert.equal(h.view.allDocs.length, pageSize, 'the reset lands one page');
  assert.deepEqual(
    h.view.allDocsPaging,
    { gen: 1, offset: pageSize, hasMore: true, loading: false },
    'a full page leaves the all-documents footer live',
  );

  h.click('loadMoreAllDocs');
  await h.settle();
  assert.deepEqual(
    lastCall(h, 'kb_documents').args,
    { collectionId: 0, limit: pageSize, offset: pageSize },
    'the continuation stays on the all-documents lane at the stamped offset',
  );
  assert.deepEqual(ids(h.view.allDocs), ids(all.slice(0, 400)), 'rows are appended once, in order');

  h.holdNext(1);
  h.click('loadMoreAllDocs'); // continuation of generation 1
  await h.settle();
  const stale = h.calls[h.calls.length - 1];

  h.click('loadColls'); // newer reset
  await h.settle();
  h.release(stale, all.slice(400, 450));
  await h.settle();

  assert.deepEqual(ids(h.view.allDocs), ids(all.slice(0, pageSize)), 'the superseded continuation is dropped');
  assert.deepEqual(
    h.view.allDocsPaging,
    { gen: 2, offset: pageSize, hasMore: true, loading: false },
    'the stale landing leaves the newer paging state untouched',
  );
});

test('all-docs lane: a fresh reset failure collapses the live footer and raises the error banner', async () => {
  const all = makeDocs(450, { collectionId: 0 });
  const h = createHarness({ backend: makeBackend({ allDocs: all }) });

  h.click('loadColls'); // the first reset succeeds and the footer is live
  await h.settle();
  assert.equal(h.view.allDocsPaging.hasMore, true, 'precondition: the footer is live');

  // loadColls resolves the collection list BEFORE the reset request, so both
  // transport legs must be held to keep the reset in flight.
  h.holdNext(2);
  h.click('loadColls'); // the refresh that will fail
  await h.settle();
  const listCall = h.calls[h.calls.length - 1];
  assert.equal(listCall.command, 'kb_collection_list', 'precondition: the held call is the collection list');
  h.release(listCall, [{ id: 1, name: 'A' }]); // list resolves; the reset fires (still held)
  await h.settle();
  const failing = h.calls[h.calls.length - 1];
  assert.equal(failing.command, 'kb_documents', 'precondition: the held call is the all-docs reset');

  h.reject(failing, new Error('backend down'));
  await h.settle();

  assert.equal(h.view.allDocsPaging.hasMore, false, 'the failed reset must collapse the live footer');
  assert.equal(h.view.allDocsLoadError, true, 'the failed reset must raise the error banner');

  h.click('loadColls'); // the retry affordance re-enters through loadColls
  await h.settle();
  assert.equal(h.view.allDocsLoadError, false, 'a retry clears the error banner');
  assert.deepEqual(
    h.view.allDocsPaging,
    { gen: 3, offset: h.mod.KB_DOCS_PAGE_SIZE, hasMore: true, loading: false },
    'the retry publishes a live footer again',
  );
});

// ── search lane ─────────────────────────────────────────────────────────────

test('search lane: the continuation reuses the stamped request and cursor, not the live query', async () => {
  const files = makeFiles(450);
  const h = createHarness({ backend: makeBackend({ files }) });
  const pageSize = h.mod.KB_SEARCH_PAGE_SIZE;

  h.click('runSearch', 'all', 'alpha');
  await h.settle();
  assert.equal(h.view.results.length, pageSize, 'the first page is full');
  assert.equal(h.view.searchPaging.hasMore, true, 'a full search page leaves the footer live');
  const stamped = h.view.searchPaging.query;

  h.click('loadMoreSearch');
  await h.settle();

  const request = lastCall(h, 'kb_search').args.query;
  assert.equal(request.text, stamped.text, 'the continuation must reuse the stamped query text');
  assert.equal(request.limit, pageSize, 'the continuation keeps the stamped page size');
  assert.equal(request.mtimeBefore, files[pageSize - 1].mtime, 'the cursor comes from the landed page');
  assert.equal(request.idBefore, files[pageSize - 1].id, 'the cursor carries the id tie-break');
  assert.deepEqual(paths(h.view.results), paths(files.slice(0, 400)), 'no file dropped or duplicated across pages');
  assert.equal(h.view.searchPaging.query, stamped, 'the stamped request survives into the next paging state');
});

test('search lane: a continuation is refused while a newer search is in flight', async () => {
  const files = makeFiles(450);
  const h = createHarness({ backend: makeBackend({ files }) });

  h.click('runSearch', 'all', 'alpha');
  await h.settle();

  h.holdNext(1);
  h.click('runSearch', 'all', 'beta'); // newer reset, still in flight
  await h.settle();

  const before = h.calls.length;
  h.click('loadMoreSearch');
  await h.settle();
  assert.equal(h.calls.length, before, 'the superseded cursor must not be fired');
});

test('search lane: a continuation landing after a newer search is dropped whole', async () => {
  const files = makeFiles(450);
  const h = createHarness({ backend: makeBackend({ files }) });

  h.click('runSearch', 'all', 'alpha');
  await h.settle();

  h.holdNext(1);
  h.click('loadMoreSearch'); // continuation of generation 1, held
  await h.settle();
  const stale = h.calls[h.calls.length - 1];

  h.click('runSearch', 'all', 'beta'); // newer search lands first
  await h.settle();

  h.release(stale, files.slice(200, 400));
  await h.settle();

  assert.deepEqual(paths(h.view.results), paths(files.slice(0, 200)), 'the superseded page must not be appended');
  assert.equal(h.view.searchPaging.gen, 2, 'the stale landing must not restamp the newer paging state');
});

test('search lane: a continuation across an mtime tie keeps every row exactly once', async () => {
  // A real backend orders (mtime DESC, id DESC) and continues with the
  // `(mtime, id) <` keyset — a page boundary can fall INSIDE a group of rows
  // sharing one mtime, where the id tie-break alone decides the split.
  const files = Array.from({ length: 450 }, (_, i) => ({
    id: 450 - i, // ids strictly decrease as the index grows, so a tied mtime keeps the order valid
    path: `/files/${String(i).padStart(5, '0')}.md`,
    name: `file-${i}.md`,
    mtime: 2000000 - i,
  }));
  files[200] = { ...files[200], mtime: files[199].mtime }; // tie across the page boundary
  const h = createHarness({ backend: makeBackend({ files }) });
  const pageSize = h.mod.KB_SEARCH_PAGE_SIZE;

  h.click('runSearch', 'all', 'alpha');
  await h.settle();
  assert.equal(paths(h.view.results)[pageSize - 1], files[199].path, 'the page ends on the higher-id side of the tie');

  h.click('loadMoreSearch');
  await h.settle();

  assert.equal(paths(h.view.results)[pageSize], files[200].path, 'the continuation resumes with the tied row, not the row after it');
  assert.deepEqual(paths(h.view.results), paths(files.slice(0, 400)), 'no row skipped or duplicated across the tie');
});

// ── round-17 review P2: unread receipts own the display until actually shown ──

test('global read-back: an in-flight loadColls re-checks ownership before applying a stale global status', async () => {
  const h = createHarness({ backend: makeBackend({}) });

  // Park one loadColls invocation right before its ownership check: hold the
  // four reads (collections, documents, embed info, model status) so the
  // closure sits mid-await exactly like a loadColls that started before a
  // pinned import landed its terminal receipt.
  h.holdNext(4);
  h.click('loadColls');
  await h.settle();
  const collections = lastCall(h, 'kb_collection_list');
  assert.ok(collections.held, 'precondition: collection list parked mid-flight');
  h.release(collections, []);
  await h.settle();
  const docsRead = lastCall(h, 'kb_documents');
  assert.ok(docsRead.held, 'precondition: documents read parked next');
  h.release(docsRead, []);
  await h.settle();
  const embed = lastCall(h, 'kb_embed_info');
  assert.ok(embed.held, 'precondition: embed info parked');
  h.release(embed, { enabled: true });
  await h.settle();
  const model = lastCall(h, 'kb_model_status');
  assert.ok(model.held, 'precondition: model status parked — the closure now sits right before the ownership check');

  // The pinned import lands its terminal receipt while loadColls is still in
  // flight: the poll's terminal tick moves it into the unread store and flips
  // the ownership marker (emulated here exactly as that tick does).
  h.mod.kbUnreadReceipts.set('job-B', {
    jobId: 'job-B', running: false, resumable: false, collectionId: 2,
    done: 2, total: 2, failed: 0,
    skippedFiles: [{ itemId: 9, name: 'refused.md', path: '/tmp/refused.md', error: 'refused partial replace' }],
    failedFiles: [],
  });
  h.view.unreadNoticeRef.current = 'job-B';
  h.view.setUnreadNotice(h.mod.mergedUnreadReceipt());

  h.release(model, null);
  await h.settle();

  const globalReads = h.calls.filter((call) => call.command === 'kb_index_status');
  assert.equal(globalReads.length, 0,
    'the parked closure must re-check ownership at the point of applying and skip the global read-back');
  assert.equal(h.view.unreadNotice && h.view.unreadNotice.jobId, 'job-B',
    'the unread receipt must be untouched by the stale closure');

  // Once the receipt has actually been displayed (store cleared, marker
  // dropped — the hand-back tick / unread-notice effect in the real view),
  // the global mirror applies again.
  h.mod.kbUnreadReceipts.clear();
  h.view.unreadNoticeRef.current = null;
  h.view.setUnreadNotice(null);
  h.click('loadColls');
  await h.settle();
  assert.equal(h.calls.filter((call) => call.command === 'kb_index_status').length, 1,
    'with no receipt owed, the global read-back resumes');
});
