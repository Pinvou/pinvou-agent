import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { dict } from './helpers/i18n-all.js';
import { createNativeLane, refreshNativeTurnTimeline } from '../src/features/codex/code-native-lane.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const srcDir = path.join(here, '..', 'src');
const readSrc = (...parts) => readFileSync(path.join(srcDir, ...parts), 'utf8');

const knowledgeSource = readSrc('features', 'knowledge', 'KnowledgeView.jsx');
const petSource = readSrc('features', 'pet', 'PetWindow.jsx');
const settingsSource = readSrc('features', 'settings', 'SettingsView.jsx');
const codexViewSource = readSrc('features', 'codex', 'CodexAcpView.jsx');

function skipQuoted(src, at) {
  const quote = src[at];
  let i = at + 1;
  while (i < src.length) {
    if (src[i] === '\\') { i += 2; continue; }
    if (src[i] === quote) return i + 1;
    i += 1;
  }
  throw new Error('unterminated string literal');
}

function statementIn(source, header) {
  const at = source.indexOf(header);
  assert.ok(at >= 0, `declaration not found: ${header}`);
  assert.equal(source.indexOf(header, at + 1), -1, `declaration header must be unique: ${header}`);
  let depth = 0;
  let i = at;
  while (i < source.length) {
    const ch = source[i];
    if (ch === '/' && source[i + 1] === '/') { i = source.indexOf('\n', i); if (i < 0) break; continue; }
    if (ch === '/' && source[i + 1] === '*') { i = source.indexOf('*/', i) + 2; continue; }
    if (ch === '"' || ch === "'" || ch === '`') { i = skipQuoted(source, i); continue; }
    if (ch === '{' || ch === '(' || ch === '[') { depth += 1; i += 1; continue; }
    if (ch === '}' || ch === ')' || ch === ']') { depth -= 1; i += 1; continue; }
    if (ch === ';' && depth === 0) return source.slice(at, i + 1);
    i += 1;
  }
  throw new Error(`unterminated statement: ${header}`);
}

function extractNamed(source, header, returnNames) {
  const statement = statementIn(source, header);
  const factory = new Function('deps', `with (deps) {\n${statement}\nreturn { ${returnNames.join(', ')} };\n}`);
  return (deps) => factory(deps);
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

function siteBody(fnHeader) {
  const at = settingsSource.indexOf(fnHeader);
  assert.ok(at >= 0, `${fnHeader} must exist`);
  const lineStart = settingsSource.lastIndexOf('\n', at) + 1;
  const headerIndent = settingsSource.slice(lineStart, settingsSource.indexOf('\n', at)).match(/^\s*/)[0].length;
  const lines = settingsSource.slice(at).split('\n');
  for (let index = 1; index < lines.length; index++) {
    const line = lines[index];
    const indent = line.match(/^\s*/)[0].length;
    if (indent <= headerIndent && /^\s*(function |const )/.test(line)) {
      return lines.slice(0, index).join('\n');
    }
  }
  return lines.join('\n');
}

// ── KnowledgeView: deleteColl / createColl / refreshAddToKbColls ─────────────

function makeKnowledgeDeps(overrides = {}) {
  const state = {
    colls: [],
    activeColl: { id: 7, name: 'active' },
    newColl: null,
    delColl: { id: 7, name: 'active' },
    collSaving: false,
    collError: '',
    collsLoading: false,
    collsLoadError: '',
  };
  const calls = { loadColls: 0, invokeTauri: [] };
  const deps = {
    t: dict.zh,
    inv: async () => ({}),
    invokeTauri: async (...args) => {
      calls.invokeTauri.push(args);
      return [];
    },
    get collSaving() { return state.collSaving; },
    get activeColl() { return state.activeColl; },
    get newColl() { return state.newColl; },
    setCollSaving: (value) => { state.collSaving = value; },
    setCollError: (value) => { state.collError = value; },
    setNewColl: (value) => { state.newColl = value; },
    setActiveColl: (value) => { state.activeColl = typeof value === 'function' ? value(state.activeColl) : value; },
    setColls: (value) => { state.colls = typeof value === 'function' ? value(state.colls) : value; },
    setCollsLoading: (value) => { state.collsLoading = value; },
    setCollsLoadError: (value) => { state.collsLoadError = value; },
    setAllDocs: () => {},
    setAllDocsLoadError: () => {},
    setAllDocsPaging: () => {},
    setEmbedInfo: () => {},
    setKbModel: () => {},
    replaceIndexState: () => {},
    capCachedAllDocs: (docs) => docs,
    kbCache: { colls: [], allDocs: [], embedInfo: null, model: null },
    allDocsGenerationRef: { current: 0 },
    addToKbCollsLoadRef: { current: 0 },
    useCallback: (fn) => fn,
    loadColls: async () => { calls.loadColls += 1; return true; },
    ...overrides,
  };
  return { deps, state, calls };
}

test('KnowledgeView deleteColl awaits IPC, keeps collection on failure, reports true/false and resets collSaving', async () => {
  const extractDelete = extractNamed(knowledgeSource, 'const deleteColl = async (id) => {', ['deleteColl']);
  const failure = makeKnowledgeDeps({ inv: async () => { throw new Error('db locked'); } });
  const { deleteColl } = extractDelete(failure.deps);
  const ok = await deleteColl(7);
  assert.equal(ok, false, 'failed delete reports false so caller keeps confirmation state / shows error');
  assert.equal(failure.state.collSaving, false, 'collSaving released after rejection');
  assert.match(failure.state.collError, /db locked/);
  assert.ok(failure.state.collError.includes(failure.deps.t.kbCollDeleteFailed));
  assert.deepEqual(failure.state.activeColl, { id: 7, name: 'active' }, 'failed delete preserves active selection');
  assert.equal(failure.calls.loadColls, 0, 'failed delete does not reload collection list');

  const success = makeKnowledgeDeps({ inv: async () => ({}) });
  const { deleteColl: deleteOk } = extractDelete(success.deps);
  assert.equal(await deleteOk(7), true);
  assert.equal(success.state.collSaving, false);
  assert.equal(success.state.collError, '');
  assert.equal(success.state.activeColl, null);
  assert.equal(success.calls.loadColls, 1);
});

test('KnowledgeView createColl keeps modal input and releases collSaving on failure, blocks duplicate submit', async () => {
  const extractCreate = extractNamed(knowledgeSource, 'const createColl = async () => {', ['createColl']);
  const gate = deferred();
  let calls = 0;
  const ctx = makeKnowledgeDeps({
    invokeTauri: () => { calls += 1; return gate.promise; },
  });
  ctx.state.newColl = { name: 'Alpha', category: '' };
  const { createColl } = extractCreate(ctx.deps);
  const p1 = createColl();
  const p2 = createColl();
  assert.equal(ctx.state.collSaving, true, 'collSaving true while create IPC in flight');
  assert.equal(calls, 1, 'second submit blocked while collSaving is true');
  gate.reject(new Error('dup name'));
  await Promise.all([p1, p2]);
  assert.equal(ctx.state.collSaving, false);
  assert.deepEqual(ctx.state.newColl, { name: 'Alpha', category: '' }, 'failed create keeps dialog input');
  assert.match(ctx.state.collError, /dup name/);
});

test('KnowledgeView refreshAddToKbColls exposes loading and error instead of false empty flash', async () => {
  const listGate = deferred();
  const invokeCalls = [];
  const ctx = makeKnowledgeDeps({
    invokeTauri: (command) => {
      invokeCalls.push(command);
      if (command === 'kb_collection_list') return listGate.promise;
      return Promise.resolve(command === 'kb_documents' ? [] : {});
    },
  });
  const loadStmt = statementIn(knowledgeSource, 'const loadColls = useCallback(async () => {');
  const refreshStmt = statementIn(knowledgeSource, 'const refreshAddToKbColls = async () => {');
  const run = new Function('deps', `with (deps) {\n${loadStmt}\n${refreshStmt}\nreturn { loadColls, refreshAddToKbColls };\n}`)(ctx.deps);

  const pending = run.refreshAddToKbColls();
  assert.equal(ctx.state.collsLoading, true, 'add-to-KB modal sees loading state while kb_collection_list is in flight');
  assert.equal(ctx.state.collsLoadError, '');
  assert.equal(ctx.state.colls.length, 0);
  listGate.resolve([{ id: 1, name: 'Existing KB' }]);
  await pending;
  assert.equal(ctx.state.collsLoading, false);
  assert.equal(ctx.state.collsLoadError, '');
  assert.equal(ctx.state.colls.length, 1);

  // Subsequent open where kb_collection_list rejects must surface an error, not kbNoCollsShort.
  ctx.deps.invokeTauri = async (command) => {
    if (command === 'kb_collection_list') throw new Error('ipc offline');
    return [];
  };
  await run.refreshAddToKbColls();
  assert.equal(ctx.state.collsLoading, false);
  assert.ok(ctx.state.collsLoadError.length > 0, 'list failure sets non-empty error text for modal branch');
  assert.equal(ctx.state.collsLoadError, ctx.deps.t.uiAcpProviders.loadFailed);
});

test('KnowledgeView JSX mounts persistent collError fallback outside colls.length>0 and gates modal dismissal on collSaving', () => {
  const bannerIdx = knowledgeSource.indexOf('{collError && !newColl && !delColl && <div role="alert"');
  const collsCondIdx = knowledgeSource.indexOf('{colls.length > 0 && (', knowledgeSource.indexOf('kbMyColls'));
  assert.ok(bannerIdx >= 0 && collsCondIdx > bannerIdx,
    'page-level collError banner must be mounted before and outside the colls.length>0 block');
  assert.equal(knowledgeSource.split('{collError &&').length - 1, 3,
    'exactly 3 collError alerts: page fallback (only when both modals closed), delColl modal, newColl modal');

  assert.match(knowledgeSource, /\{delColl && \(\s*<KbDialog onClose=\{\(\) => \{ if \(!collSaving\) setDelColl\(null\); \}\}>/);
  assert.match(knowledgeSource, /\{newColl && \(\s*<KbDialog onClose=\{\(\) => \{ if \(!collSaving\) setNewColl\(null\); \}\}>/);
  assert.match(knowledgeSource, /disabled=\{collSaving\} onClick=\{\(\) => setDelColl\(null\)\}/);
  assert.match(knowledgeSource, /disabled=\{collSaving\} onClick=\{\(\) => setNewColl\(null\)\}/);
  assert.match(knowledgeSource, /await deleteColl\(target\.id\)\) setDelColl\(null\)/);

  const modalIdx = knowledgeSource.indexOf('{addToKb && (');
  const modalSlice = knowledgeSource.slice(modalIdx, knowledgeSource.indexOf('</KbDialog>', modalIdx));
  const loadingBranch = modalSlice.indexOf('{collsLoading ? (');
  const errorBranch = modalSlice.indexOf(': collsLoadError ? (');
  const emptyBranch = modalSlice.indexOf(': colls.length === 0 ? (');
  assert.ok(loadingBranch >= 0 && errorBranch > loadingBranch && emptyBranch > errorBranch,
    'add-to-KB modal renders loading and error states before falling back to kbNoCollsShort');
  assert.ok(modalSlice.includes('refreshAddToKbColls'), 'add-to-KB error branch offers retry through refreshAddToKbColls');
  assert.ok(knowledgeSource.includes('openAddToKbPicker(f.path)'), 'outputs add-to-KB button opens picker via refresh helper');
});

// ── PetWindow resize flush supersession race ────────────────────────────────

function runPetResizeHarness() {
  const calls = [];
  const scaleValues = [];
  const scaleRef = { current: 1.0 };
  const resizeRef = { current: null };
  const deps = {
    isTauriAvailable: () => true,
    tauriCommands: {
      invoke: (cmd, args) => {
        const d = deferred();
        calls.push({ cmd, args, d });
        return d.promise;
      },
    },
    scaleRef,
    resizeRef,
    edgeVAlignRef: { current: 'bottom' },
    activityVisibleRef: { current: false },
    activityHeightRef: { current: 0 },
    setScale: (value) => { scaleRef.current = value; scaleValues.push(value); },
    console: { error: () => {} },
  };
  const statement = statementIn(petSource, 'const flushResizeScale = async (drag) => {');
  const { flushResizeScale } = new Function('deps', `with (deps) {\n${statement}\nreturn { flushResizeScale };\n}`)(deps);
  return { deps, calls, scaleValues, resizeRef, scaleRef, flushResizeScale };
}

const makeResizeDrag = (scale) => ({
  anchorX: null,
  anchorY: null,
  alignment: 'left',
  startScale: scale,
  currentScale: scale,
  pendingScale: { scale, persist: false },
  sending: false,
  ended: false,
  cancelled: false,
});

test('PetWindow superseded resize drag neither adopts stale native scale nor flushes leftover queue after new drag', async () => {
  const h = runPetResizeHarness();
  const drag1 = makeResizeDrag(1.1);
  h.resizeRef.current = drag1;
  const p1 = h.flushResizeScale(drag1);
  assert.equal(h.calls.length, 1, 'drag1 first IPC in flight');

  // pointerup leaves an unflushed persist request on drag1 while a newer drag2 starts.
  drag1.ended = true;
  drag1.pendingScale = { scale: 1.1, persist: true };
  const drag2 = makeResizeDrag(1.3);
  drag2.pendingScale = null;
  h.resizeRef.current = drag2;
  h.scaleRef.current = 1.3;
  h.scaleValues.push(1.3);

  h.calls[0].d.resolve(1.1);
  await p1;

  assert.equal(h.calls.length, 1, 'superseded drag1 must not send its leftover persist IPC after drag2 started');
  assert.equal(h.scaleRef.current, 1.3, 'late resolution of drag1 IPC must not overwrite drag2 scale');
  assert.deepEqual(h.scaleValues, [1.3]);
});

test('PetWindow active pointerup and cancelled drag still adopt confirmed native scale for visual sync', async () => {
  const active = runPetResizeHarness();
  const drag = makeResizeDrag(1.2);
  active.resizeRef.current = drag;
  const p = active.flushResizeScale(drag);
  drag.ended = true;
  active.calls[0].d.resolve(1.2);
  await p;
  assert.equal(active.scaleRef.current, 1.2);
  assert.equal(active.resizeRef.current, null, 'finished active drag cleans its own resizeRef');

  const cancelled = runPetResizeHarness();
  const cDrag = makeResizeDrag(1.15);
  cancelled.resizeRef.current = cDrag;
  const pc = cancelled.flushResizeScale(cDrag);
  cDrag.ended = true;
  cDrag.cancelled = true;
  cDrag.pendingScale = null;
  cancelled.resizeRef.current = null;
  cancelled.calls[0].d.resolve(1.05);
  await pc;
  assert.equal(cancelled.scaleRef.current, 1.05, 'pointercancel terminal still adopts confirmed native scale to self-heal DOM');
  assert.deepEqual(cancelled.scaleValues, [1.05]);
});

// ── SettingsView port draft clears ─────────────────────────────────────────

test('SettingsView clears baseUrlPortDraft together with baseUrlPortError in catalog, URL change and manual local routes', () => {
  for (const header of [
    'function applyCatalogItem(group, item)',
    'function handleBaseUrlChange(value)',
    'function startManualLocalModel()',
  ]) {
    const body = siteBody(header);
    assert.ok(body.includes('setBaseUrlPortDraft(null);'), `${header} must discard stale port draft`);
    assert.ok(body.includes('setBaseUrlPortError(null);'), `${header} must clear port error`);
  }
});

// ── Native cold load Promise.all + refreshNativeTurnTimeline changed gate ───

test('CodexAcpView cold native load reads load_session and get_session_timeline via Promise.all with epoch and request guards', () => {
  const start = codexViewSource.indexOf('if (nativeSessionIdsRef.current.has(id)) {');
  const end = codexViewSource.indexOf('const consistentSaved = saved;', start);
  assert.ok(start >= 0 && end > start, 'native cold-load slice must exist');
  const slice = codexViewSource.slice(start, end);
  assert.ok(slice.includes('const laneEpoch = lane.timelineReadEpoch || 0;'));
  assert.ok(slice.includes('Promise.all(['));
  assert.ok(slice.includes("invoke('load_session', { id, setActive: false })"));
  assert.ok(slice.includes("invoke('get_session_timeline', { sessionId: id }).catch(() => [])"));
  assert.ok(slice.indexOf('laneEpoch') < slice.indexOf('Promise.all'), 'laneEpoch captured before concurrent reads start');
  assert.ok(slice.lastIndexOf('sessionLoadRequestRef.current !== requestId') > slice.lastIndexOf('await Promise.all'),
    'request generation guard still runs after Promise.all settles');
});

test('refreshNativeTurnTimeline returns false and skips epoch/timeline replacement when authoritative matches local', async () => {
  const lane = createNativeLane();
  const localRows = [
    { event: 'user_start', turn_id: 't1', timestamp: 10 },
    { event: 'assistant_done', turn_id: 't1', timestamp: 20, status: 'Completed', user_error: null },
  ];
  lane.timeline = localRows;
  lane.timelineReadEpoch = 4;

  const unchanged = await refreshNativeTurnTimeline(lane, async () => localRows.map(row => ({ ...row })), () => true);
  assert.equal(unchanged, false, 'identical authoritative timeline reports no visible change');
  assert.equal(lane.timeline, localRows, 'unchanged timeline reference is preserved');
  assert.equal(lane.timelineReadEpoch, 4, 'unchanged read must not bump epoch / invalidate in-flight hydration');

  const changedAuthoritative = [
    { event: 'user_start', turn_id: 't1', timestamp: 10 },
    { event: 'assistant_done', turn_id: 't1', timestamp: 20, status: 'Failed', user_error: { message: 'late terminal detail' } },
  ];
  const changed = await refreshNativeTurnTimeline(lane, async () => changedAuthoritative, () => true);
  assert.equal(changed, true, 'authoritative difference still adopts and reports changed');
  assert.equal(lane.timelineReadEpoch, 5);
  assert.equal(lane.timeline[1].status, 'Failed');

  assert.ok(codexViewSource.includes('if (changed && sessionId === activeIdRef.current) setNativeLaneTick(tick => tick + 1);'),
    'foreground lane tick is still gated on changed flag');
});

test('native refreshNativeAuthoritativeTimeline and tool-renderers comment stay consistent', () => {
  const toolsSource = readSrc('features', 'tools', 'tool-renderers.jsx');
  assert.ok(!toolsSource.includes('round-13：仅限非时间线泳道'), 'stale non-timeline-only comment removed');
  assert.ok(toolsSource.includes('const shouldAutoExpand = hasLiveShellOutput || hasCard;'));
});
