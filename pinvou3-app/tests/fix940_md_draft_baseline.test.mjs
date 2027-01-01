// PR #940 review follow-up regressions:
// - P1 item 3: unprojected DOM input during an in-flight save keeps the old
//   cache baseline B0 after disk advances to D1; baseline-only CAS rebase must
//   preserve text/pendingHtml so close/fullscreen reopen at D1 restores input.
// - P3: a successful markdownFromDom() projection after a turndown throw must
//   clear pendingDomEditRef and reset net-zero saveState so dirty badge and
//   reload-conflict refusal do not stick.

import assert from 'node:assert/strict';
import test from 'node:test';
import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import * as draftCacheMod from '../src/features/artifacts/markdown-draft-cache.mjs';
import { isOwnedByCurrentEditor } from '../src/features/artifacts/markdown-callback-ownership.mjs';
import * as confirmMod from '../src/features/artifacts/markdown-save-confirmation.mjs';
import * as reloadMod from '../src/features/artifacts/markdown-reload-controller.mjs';
import * as waitMod from '../src/features/artifacts/markdown-turndown-wait.mjs';

const ts = createRequire(import.meta.url)('typescript');

const PREVIEW_COMPILED_JS = (() => {
  const source = readFileSync(
    fileURLToPath(new URL('../src/features/artifacts/EditableMarkdownPreview.jsx', import.meta.url)),
    'utf8',
  ).replace(/\r\n/g, '\n');
  return ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, jsx: ts.JsxEmit.ReactJSX, target: ts.ScriptTarget.ES2022 },
  }).outputText;
})();

const deferredPromise = () => {
  let resolve;
  let reject;
  const promise = new Promise((resolveFn, rejectFn) => { resolve = resolveFn; reject = rejectFn; });
  return { promise, resolve, reject };
};

const tickMicrotasks = async (rounds = 10) => {
  for (let i = 0; i < rounds; i += 1) await Promise.resolve();
};

const simpleHtmlToMarkdown = (html) => html
  .replace(/<br\s*\/?>/gi, '\n')
  .replace(/<\/p>\s*<p>/gi, '\n\n')
  .replace(/<\/?p>/gi, '')
  .replace(/<[^>]+>/g, '')
  .trim();

function installEditorDomGlobals(rafQueue) {
  const saved = {
    requestAnimationFrame: globalThis.requestAnimationFrame,
    document: globalThis.document,
  };
  globalThis.requestAnimationFrame = (cb) => { rafQueue.push(cb); return rafQueue.length; };
  globalThis.document = {
    addEventListener() {},
    removeEventListener() {},
    querySelector: () => null,
    activeElement: null,
  };
  return () => {
    if (saved.requestAnimationFrame === undefined) delete globalThis.requestAnimationFrame;
    else globalThis.requestAnimationFrame = saved.requestAnimationFrame;
    if (saved.document === undefined) delete globalThis.document;
    else globalThis.document = saved.document;
  };
}

function createEditorRuntime({ bridgeMock, turndownFactory, isWebFlag = false }) {
  const rafQueue = [];
  let currentInst = null;
  let factoryImpl = turndownFactory;
  const cacheCalls = { remember: [], rebase: [] };
  const draftCacheForEditor = {
    ...draftCacheMod,
    rememberMarkdownDraft: (...args) => {
      cacheCalls.remember.push(args);
      return draftCacheMod.rememberMarkdownDraft(...args);
    },
    rebaseMarkdownDraftBaseline: (...args) => {
      cacheCalls.rebase.push(args);
      return draftCacheMod.rebaseMarkdownDraftBaseline?.(...args);
    },
  };

  function depsEq(a, b) {
    if (!a || !b || a.length !== b.length) return false;
    return a.every((v, i) => Object.is(v, b[i]));
  }
  function makeFakeEl() {
    return {
      innerHTML: '', textContent: '', style: {},
      setAttribute() {}, removeAttribute() {}, addEventListener() {}, removeEventListener() {},
      focus() {}, querySelector: () => null,
    };
  }
  const hooksApi = {
    forwardRef: (fn) => (props, ref) => fn(props, ref),
    useRef(init) {
      const i = currentInst.cursor++;
      if (!(i in currentInst.hooks)) currentInst.hooks[i] = { current: init };
      return currentInst.hooks[i];
    },
    useState(init) {
      const i = currentInst.cursor++;
      if (!(i in currentInst.hooks)) currentInst.hooks[i] = { v: typeof init === 'function' ? init() : init };
      const slot = currentInst.hooks[i];
      return [slot.v, (next) => { slot.v = typeof next === 'function' ? next(slot.v) : next; }];
    },
    useCallback(fn, deps) {
      const i = currentInst.cursor++;
      const prev = currentInst.hooks[i];
      if (!prev || !depsEq(prev.deps, deps)) currentInst.hooks[i] = { fn, deps };
      return currentInst.hooks[i].fn;
    },
    useEffect(fn, deps) {
      const i = currentInst.cursor++;
      const prev = currentInst.hooks[i];
      if (!prev || !depsEq(prev.deps, deps)) {
        currentInst.hooks[i] = { deps, cleanup: prev ? prev.cleanup : undefined };
        currentInst.pendingEffects.push({ slot: currentInst.hooks[i], fn });
      }
    },
    useImperativeHandle(ref, create) {
      if (ref) ref.current = create();
      currentInst.cursor++;
    },
    useSyncExternalStore(sub, get) {
      currentInst.cursor++;
      return get();
    },
  };
  function jsxFn(type, props) {
    if (props && props.ref && typeof props.ref === 'object') {
      if (!props.ref.__fakeEl) props.ref.__fakeEl = makeFakeEl();
      props.ref.current = props.ref.__fakeEl;
      currentInst.attachedRefs.add(props.ref);
    }
    return { type, props };
  }

  const m = { exports: {} };
  const customRequire = (spec) => {
    if (spec === 'react') return hooksApi;
    if (spec === 'react/jsx-runtime') return { jsx: jsxFn, jsxs: jsxFn, Fragment: 'div' };
    if (spec.includes('icons.jsx')) return { Check: 'Check', Sparkles: 'Sparkles', X: 'X' };
    if (spec.includes('useBridge.js')) return { bridge: bridgeMock };
    if (spec.includes('ime-guard.mjs')) return { isImeComposing: () => false };
    if (spec.includes('turndown-factory.js')) return { createTurndownService: () => factoryImpl() };
    if (spec.includes('syntax-highlighter.js')) {
      return { getSyntaxHighlightVersion: () => 0, subscribeSyntaxHighlight: () => () => {} };
    }
    if (spec.includes('artifact-utils.js')) {
      return { artifactErrorCode: () => null, artifactErrorText: (e) => String((e && e.message) || e) };
    }
    if (spec.includes('platform.js')) return { isWeb: isWebFlag };
    if (spec.endsWith('markdown-draft-cache.mjs')) return draftCacheForEditor;
    if (spec.endsWith('markdown-save-confirmation.mjs')) return confirmMod;
    if (spec.endsWith('markdown-reload-controller.mjs')) return reloadMod;
    if (spec.endsWith('markdown-turndown-wait.mjs')) return waitMod;
    throw new Error(`unexpected require: ${spec}`);
  };
  new Function('require', 'module', 'exports', PREVIEW_COMPILED_JS)(customRequire, m, m.exports);
  const Comp = m.exports.EditableMarkdownPreview;

  function findNode(node, predicate) {
    if (!node || typeof node !== 'object') return null;
    if (predicate(node)) return node;
    const children = node.props && node.props.children;
    const list = Array.isArray(children) ? children : [children];
    for (const child of list) {
      const found = findNode(child, predicate);
      if (found) return found;
    }
    return null;
  }

  function mountEditor(props, ref = { current: null }) {
    const inst = {
      cursor: 0, hooks: [], pendingEffects: [], attachedRefs: new Set(), props, ref, tree: null, unmounted: false,
    };
    inst.render = (nextProps) => {
      if (nextProps) inst.props = nextProps;
      currentInst = inst;
      inst.cursor = 0;
      inst.pendingEffects = [];
      inst.tree = Comp(inst.props, inst.ref);
      currentInst = null;
      const effects = [...inst.pendingEffects];
      inst.pendingEffects = [];
      for (const e of effects) {
        if (typeof e.slot.cleanup === 'function') e.slot.cleanup();
        const cleanup = e.fn();
        e.slot.cleanup = typeof cleanup === 'function' ? cleanup : undefined;
      }
    };
    inst.renderStable = () => { inst.render(); inst.render(); };
    inst.unmount = () => {
      if (inst.unmounted) return;
      inst.unmounted = true;
      // React mutation phase detaches refs before passive unmount cleanups run.
      for (const r of inst.attachedRefs) r.current = null;
      for (const slot of inst.hooks) {
        if (slot && typeof slot.cleanup === 'function') {
          const cleanup = slot.cleanup;
          slot.cleanup = null;
          cleanup();
        }
      }
    };
    inst.render(props);
    inst.ce = () => findNode(inst.tree, (n) => n.props && n.props.contentEditable)?.props;
    inst.ceEl = () => {
      const ce = inst.ce();
      return ce && ce.ref ? ce.ref.current : null;
    };
    inst.hasDirtyBadge = () => JSON.stringify(inst.tree, (key, value) => (key === 'ref' ? undefined : value)).includes('DIRTY_BADGE');
    inst.hasErrorBadge = () => JSON.stringify(inst.tree, (key, value) => (key === 'ref' ? undefined : value)).includes('ERROR_BADGE');
    inst.flushRafs = () => {
      inst.renderStable();
      for (let round = 0; round < 10; round += 1) {
        if (!rafQueue.length) break;
        while (rafQueue.length) rafQueue.shift()();
        inst.renderStable();
      }
    };
    return inst;
  }

  return {
    rafQueue, mountEditor, cacheCalls,
    setTurndownFactory: (fn) => { factoryImpl = fn; },
  };
}

const T = { apMdDirty: 'DIRTY_BADGE', apMdSaving: 'SAVING_BADGE', apMdSaveFailed: 'ERROR_BADGE', artifactPreview: {} };

// ===================== rebaseMarkdownDraftBaseline unit contract =====================

test('rebaseMarkdownDraftBaseline keeps pendingHtml text===baseline invariant and plain text unchanged', () => {
  const { rebaseMarkdownDraftBaseline } = draftCacheMod;
  assert.equal(typeof rebaseMarkdownDraftBaseline, 'function');

  const p = '/fix940/unit-cas.md';
  draftCacheMod.rememberPendingHtmlDraft(p, '<p>unprojected keystrokes</p>', 'B0');
  assert.equal(rebaseMarkdownDraftBaseline(p, 'WRONG_BASELINE', 'D1'), false);
  assert.equal(draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'B0'), '<p>unprojected keystrokes</p>');

  assert.equal(rebaseMarkdownDraftBaseline(p, 'B0', 'D1'), true);
  assert.equal(draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'D1'), '<p>unprojected keystrokes</p>');
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'), 'D1', 'pendingHtml record keeps text === newBaseline');

  // Plain markdown record (no pendingHtml): text unchanged, only baseline moves.
  const plain = '/fix940/unit-cas-plain.md';
  draftCacheMod.rememberMarkdownDraft(plain, 'projected draft', 'B0');
  assert.equal(rebaseMarkdownDraftBaseline(plain, 'B0', 'D1'), true);
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(plain, 'D1'), 'projected draft');
  assert.equal(draftCacheMod.peekRestorableMarkdownDraftHtml(plain, 'D1'), undefined);
  draftCacheMod.discardMarkdownDraft(plain);

  // Concurrent newer write already rebased/registered under D1: a late stale
  // rebase expecting B0 must not roll its baseline or text back.
  draftCacheMod.rememberMarkdownDraft(p, 'newer draft', 'D1');
  assert.equal(rebaseMarkdownDraftBaseline(p, 'B0', 'D0'), false);
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'), 'newer draft');
  assert.equal(draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'D1'), undefined);

  assert.equal(rebaseMarkdownDraftBaseline('', 'B0', 'D1'), false);
  assert.equal(rebaseMarkdownDraftBaseline(p, null, 'D1'), false);
  assert.equal(rebaseMarkdownDraftBaseline(p, 'D1', null), false);
  assert.equal(rebaseMarkdownDraftBaseline('/fix940/missing.md', 'B0', 'D1'), false);
  draftCacheMod.discardMarkdownDraft(p);
});

// ===================== P1 item 3 interleavings =====================

async function assertReopenSurvivesAtD1({ runtime, inst, p, html, expectedTextHalf }) {
  // Best-effort close/fullscreen unmount: React detaches refs before passive
  // cleanup, so :515's editableRef guard cannot re-register HTML.
  inst.unmount();
  const disk = 'D1';
  const reopenHtml = draftCacheMod.peekRestorableMarkdownDraftHtml(p, disk);
  const reopenText = draftCacheMod.peekRestorableMarkdownDraft(p, disk);
  assert.equal(reopenHtml, html, 'pendingHtml must survive reopen at disk D1');
  assert.equal(reopenText, expectedTextHalf, 'pendingHtml record text half must equal the rebased baseline');

  const refN = { current: null };
  const instN = runtime.mountEditor({
    artifact: { path: p },
    initialText: reopenText,
    initialSavedText: disk,
    initialPendingHtml: reopenHtml,
    t: T,
  }, refN);
  await tickMicrotasks(20);
  instN.flushRafs();
  instN.renderStable();
  assert.equal(instN.ceEl().innerHTML, html, 'restored DOM carries the exact unprojected input');
  return { instN, refN };
}

test('P1 item 3 (turndown throw during save): baseline-only rebase saves new keystrokes across close/reopen at D1', async () => {
  const p = '/fix940/throw-during-save.md';
  let disk = 'B0';
  let throwOnConvert = false;
  const writeGate = deferredPromise();
  const writeStarted = deferredPromise();
  const writes = [];
  const savedTexts = [];
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => {
        writes.push(content);
        writeStarted.resolve();
        await writeGate.promise;
        disk = content;
      },
      artifactInfo: async () => ({}),
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = {
    turndown: (html) => {
      if (throwOnConvert) throw new Error('turndown rule crash during save');
      return simpleHtmlToMarkdown(html);
    },
  };
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => Promise.resolve(turndown),
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: T }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();

    const savePromise = ref.current.flush();
    await writeStarted.promise;
    await tickMicrotasks(5);
    assert.deepEqual(writes, ['D1']);

    throwOnConvert = true;
    const html = '<p>D1 plus NEWKEY</p>';
    inst.ceEl().innerHTML = html;
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(ref.current.hasDirty(), true);
    const rememberCountBeforeSettle = runtime.cacheCalls.remember.length;

    writeGate.resolve();
    assert.equal(await savePromise, false, 'in-flight save did not settle unprojected DOM input');
    assert.equal(disk, 'D1');
    const rememberCountAfterSettle = runtime.cacheCalls.remember.length;

    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'), 'D1');
    assert.equal(draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'D1'), html);

    throwOnConvert = false;
    const { instN, refN } = await assertReopenSurvivesAtD1({ runtime, inst, ref, p, html, expectedTextHalf: 'D1' });
    assert.equal(
      rememberCountAfterSettle,
      rememberCountBeforeSettle,
      'domPending settlement must not call rememberMarkdownDraft (would clobber pendingHtml)',
    );
    assert.ok(
      runtime.cacheCalls.rebase.some((args) => args[0] === p && args[1] === 'B0' && args[2] === 'D1'),
      'baseline rebase uses expectedBaseline B0 captured before lastSavedRef overwrite and new baseline D1',
    );
    assert.equal(refN.current.hasDirty(), true, 'reopened projected input is still unsaved relative to D1');
    assert.equal(await refN.current.flush(), true);
    assert.ok(String(disk).includes('NEWKEY'), `reopened and flushed markdown contains new keystrokes (disk=${disk})`);
    instN.unmount();
    draftCacheMod.discardMarkdownDraft(p);
    assert.deepEqual(savedTexts, []);
  } finally {
    restoreGlobals();
  }
});

test('P1 item 3 (cold turndown window during save): baseline-only rebase saves cold input across reopen at D1', async () => {
  const p = '/fix940/cold-during-save.md';
  let disk = 'B0';
  const turndownGate = deferredPromise();
  const writeGate = deferredPromise();
  const writeStarted = deferredPromise();
  const writes = [];
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => {
        writes.push(content);
        writeStarted.resolve();
        await writeGate.promise;
        disk = content;
      },
      artifactInfo: async () => ({}),
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => turndownGate.promise,
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    // Restored unsaved draft D1 over disk B0, turndown chunk still loading.
    const ref = { current: null };
    const inst = runtime.mountEditor({
      artifact: { path: p }, initialText: 'D1', initialSavedText: 'B0', t: T,
    }, ref);
    await tickMicrotasks(5);
    inst.flushRafs();

    const savePromise = ref.current.flush();
    await writeStarted.promise;
    await tickMicrotasks(5);
    assert.deepEqual(writes, ['D1']);

    const html = '<p>D1 plus COLDKEY</p>';
    inst.ceEl().innerHTML = html;
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(ref.current.hasDirty(), true);

    writeGate.resolve();
    assert.equal(await savePromise, false, 'cold DOM input is still unprojected at save confirmation');
    assert.equal(disk, 'D1');

    const { instN, refN } = await assertReopenSurvivesAtD1({ runtime, inst, ref, p, html, expectedTextHalf: 'D1' });
    assert.ok(
      runtime.cacheCalls.rebase.some((args) => args[0] === p && args[1] === 'B0' && args[2] === 'D1'),
      'cold-window domPending arm rebases baseline B0 -> D1 via guarded helper',
    );
    turndownGate.resolve({ turndown: simpleHtmlToMarkdown });
    await tickMicrotasks(20);
    instN.flushRafs();
    instN.renderStable();

    assert.ok(instN.ceEl().innerHTML.length > 0);
    assert.equal(await refN.current.flush(), true);
    assert.ok(String(disk).includes('COLDKEY'), `cold-window keystrokes reach disk after reopen (disk=${disk})`);
    instN.unmount();
    draftCacheMod.discardMarkdownDraft(p);
  } finally {
    restoreGlobals();
  }
});

test('P1 follow-on: reopen while turndown still throws keeps pendingHtml and never writes stale B0 over D1', async () => {
  const p = '/fix940/throw-reopen-twice.md';
  let disk = 'B0';
  let throwOnConvert = false;
  let blockNextWrite = true;
  const writeGate = deferredPromise();
  const writeStarted = deferredPromise();
  const writes = [];
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => {
        writes.push(content);
        if (blockNextWrite) {
          blockNextWrite = false;
          writeStarted.resolve();
          await writeGate.promise;
        }
        disk = content;
      },
      artifactInfo: async () => ({}),
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = {
    turndown: (html) => {
      if (throwOnConvert) throw new Error('turndown still throwing on reopen');
      return simpleHtmlToMarkdown(html);
    },
  };
  const realSetTimeout = globalThis.setTimeout;
  const realClearTimeout = globalThis.clearTimeout;
  const autosaveTimers = new Map();
  let nextTimerId = 1;
  globalThis.setTimeout = (fn, ms, ...rest) => {
    if (ms === 1000) {
      const id = nextTimerId++;
      autosaveTimers.set(id, () => fn(...rest));
      return id;
    }
    return realSetTimeout(fn, ms, ...rest);
  };
  globalThis.clearTimeout = (id) => {
    if (autosaveTimers.delete(id)) return;
    return realClearTimeout(id);
  };
  const fireAutosaves = async () => {
    const callbacks = [...autosaveTimers.values()];
    autosaveTimers.clear();
    for (const cb of callbacks) cb();
    await tickMicrotasks(20);
  };
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => Promise.resolve(turndown),
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: T }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    const savePromise = ref.current.flush();
    await writeStarted.promise;
    await tickMicrotasks(5);

    throwOnConvert = true;
    const html = '<p>D1 plus NEWKEY</p>';
    inst.ceEl().innerHTML = html;
    inst.ce().onInput();
    inst.renderStable();

    writeGate.resolve();
    assert.equal(await savePromise, false);
    assert.equal(disk, 'D1');
    assert.equal(draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'D1'), html, 'settle keeps pendingHtml and rebases baseline to D1');

    // Un-flushed external unmount: refs detached before passive cleanups.
    inst.unmount();
    const reopenHtml1 = draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'D1');
    const reopenText1 = draftCacheMod.peekRestorableMarkdownDraft(p, 'D1');
    assert.equal(reopenHtml1, html);

    // Reopen 1 while turndown STILL throws on newHtml; keep throwOnConvert=true.
    const ref1 = { current: null };
    const inst1 = runtime.mountEditor({
      artifact: { path: p },
      initialText: reopenText1 ?? 'D1',
      initialSavedText: 'D1',
      initialPendingHtml: reopenHtml1,
      t: T,
    }, ref1);
    await tickMicrotasks(20);
    inst1.flushRafs();
    inst1.renderStable();
    assert.equal(inst1.ceEl().innerHTML, html);

    inst1.unmount();
    await fireAutosaves();
    assert.equal(disk, 'D1');
    assert.ok(!writes.includes('B0'), `reopen 1 must never write stale B0 (writes=${JSON.stringify(writes)})`);

    // Reopen 2 must still receive non-empty initialPendingHtml and disk baseline text.
    const reopenHtml2 = draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'D1');
    const reopenText2 = draftCacheMod.peekRestorableMarkdownDraft(p, 'D1');
    assert.equal(reopenHtml2, html, 'cache still retains pendingHtml into reopen 2 (not wiped by mount)');
    assert.equal(reopenText2, 'D1', 'reopen 2 text half matches disk D1 rather than stale B0');

    const ref2 = { current: null };
    const inst2 = runtime.mountEditor({
      artifact: { path: p },
      initialText: reopenText2 ?? 'D1',
      initialSavedText: 'D1',
      initialPendingHtml: reopenHtml2,
      t: T,
    }, ref2);
    await tickMicrotasks(20);
    inst2.flushRafs();
    inst2.renderStable();
    assert.equal(inst2.ceEl().innerHTML, html);
    assert.equal(ref2.current.hasDirty(), true);

    await fireAutosaves();
    assert.equal(disk, 'D1', 'autosave while turndown throws must never overwrite disk D1 with B0');
    assert.ok(!writes.includes('B0'), `writeArtifactText never wrote stale B0 (writes=${JSON.stringify(writes)})`);
    assert.equal(draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'D1'), html);

    // Turndown recovers: subsequent projection + flush writes the real input.
    throwOnConvert = false;
    inst2.ceEl().innerHTML = '<p>D1 plus NEWKEY recovered</p>';
    inst2.ce().onInput();
    inst2.renderStable();
    assert.equal(await ref2.current.flush(), true);
    assert.ok(String(disk).includes('NEWKEY recovered'), `disk carries recovered keystrokes (disk=${disk})`);
    inst2.unmount();
    draftCacheMod.discardMarkdownDraft(p);
  } finally {
    autosaveTimers.clear();
    globalThis.setTimeout = realSetTimeout;
    globalThis.clearTimeout = realClearTimeout;
    restoreGlobals();
  }
});

// ===================== P3 pendingDomEditRef cleanup =====================

test('P3: turndown throw followed by successful undo-to-baseline clears dirty badge, cache and reload conflict', async () => {
  const p = '/fix940/undo-after-throw.md';
  let disk = 'B0';
  const reloaded = [];
  const realSetTimeout = globalThis.setTimeout;
  const realClearTimeout = globalThis.clearTimeout;
  const activeAutosaveTimers = new Set();
  globalThis.setTimeout = (fn, ms, ...rest) => {
    const id = realSetTimeout(fn, ms, ...rest);
    if (ms === 1000) activeAutosaveTimers.add(id);
    return id;
  };
  globalThis.clearTimeout = (id) => {
    activeAutosaveTimers.delete(id);
    return realClearTimeout(id);
  };
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => { disk = content; },
      artifactInfo: async () => ({}),
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = {
    turndown: (html) => {
      if (html.includes('<table')) throw new Error('turndown rule crash');
      return simpleHtmlToMarkdown(html);
    },
  };
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => Promise.resolve(turndown),
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({
      artifact: { path: p },
      initialText: 'B0',
      initialSavedText: 'B0',
      t: T,
      onReloaded: (text) => { reloaded.push(text); },
    }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    inst.ceEl().innerHTML = '<table><tr><td>crash</td></tr></table>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(ref.current.hasDirty(), true, 'turndown throw marks DOM edit dirty');
    assert.ok(inst.hasDirtyBadge(), 'dirty badge visible after turndown throw');
    assert.equal(draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'B0'), '<table><tr><td>crash</td></tr></table>');
    assert.ok(activeAutosaveTimers.size >= 1);

    // Undo back to baseline once turndown works again.
    inst.ceEl().innerHTML = '<p>B0</p>';
    inst.ce().onInput();
    inst.renderStable();

    assert.equal(ref.current.hasDirty(), false, 'pendingDomEditRef cleared on successful projection');
    assert.equal(inst.hasDirtyBadge(), false, 'saveState reset on net-zero draft');
    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'), undefined);
    assert.equal(draftCacheMod.peekRestorableMarkdownDraftHtml(p, 'B0'), undefined);
    assert.equal(activeAutosaveTimers.size, 0, 'net-zero draft disarms autosave timer');

    assert.equal(await ref.current.reloadFromDisk(), true, 'clean reload is no longer refused as a conflict');
    assert.deepEqual(reloaded, ['B0']);
    inst.unmount();
  } finally {
    for (const id of activeAutosaveTimers) realClearTimeout(id);
    globalThis.setTimeout = realSetTimeout;
    globalThis.clearTimeout = realClearTimeout;
    restoreGlobals();
  }
});

// ===================== round-6 review (PR #940) =====================

// F2 (P1): web artifact paths are workspace-relative, so two sessions can
// hold the same relative Markdown path. The cache used the bare path as key,
// so the second session's peek could delete the first session's only rescue
// draft (baseline mismatch) or restore it into the wrong file (baseline
// match). Relative keys must be scoped to the owning session; desktop
// absolute paths stay globally unique and keep the legacy path-only keys
// (the tracker's rel→abs rekey contract stays intact).
test('F2: relative draft keys are scoped to the owning session; absolute keys stay global', () => {
  const rel = 'notes.md';
  draftCacheMod.rememberMarkdownDraft(rel, 'draft A', 'B0', null, 'session-a');
  assert.equal(
    draftCacheMod.peekRestorableMarkdownDraft(rel, 'B0', 'session-b'),
    undefined,
    'another session must not see the record under the same relative path',
  );
  assert.equal(
    draftCacheMod.peekRestorableMarkdownDraft(rel, 'B0', 'session-a'),
    'draft A',
    'a foreign-session peek must not evict the owning session record',
  );
  draftCacheMod.rememberMarkdownDraft(rel, 'draft B', 'B0', null, 'session-b');
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(rel, 'B0', 'session-a'), 'draft A', 'same-path records of two sessions coexist');
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(rel, 'B0', 'session-b'), 'draft B');
  draftCacheMod.discardMarkdownDraft(rel, 'session-b');
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(rel, 'B0', 'session-a'), 'draft A', 'scoped discard must not delete another session record');
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(rel, 'B0', 'session-b'), undefined);
  draftCacheMod.discardMarkdownDraft(rel, 'session-a');

  const abs = '/Users/demo/workspaces/a/notes.md';
  draftCacheMod.rememberMarkdownDraft(abs, 'desktop draft', 'B0', null, 'session-a');
  assert.equal(
    draftCacheMod.peekRestorableMarkdownDraft(abs, 'B0', 'session-zzz'),
    'desktop draft',
    'absolute paths keep the legacy global key regardless of scope',
  );
  draftCacheMod.discardMarkdownDraft(abs);

  draftCacheMod.rememberMarkdownDraft('rel-old.md', 'web draft', 'B0', null, 'session-a');
  draftCacheMod.rememberMarkdownDraft('rel-old.md', 'other draft', 'B0', null, 'session-b');
  draftCacheMod.migrateMarkdownDraftKey('rel-old.md', 'rel-new.md', 'session-a');
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft('rel-new.md', 'B0', 'session-a'), 'web draft', 'scoped rekey moves only the owning session record');
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft('rel-old.md', 'B0', 'session-a'), undefined);
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft('rel-old.md', 'B0', 'session-b'), 'other draft', 'foreign-session record stays at the old key');
  draftCacheMod.discardMarkdownDraft('rel-old.md', 'session-b');
  draftCacheMod.discardMarkdownDraft('rel-new.md', 'session-a');
});

// F1 (P1): the owner-checked handoff. A late stale settlement from an
// unmounted editor may only advance the cached record it produced itself —
// never a newer instance's record registered under the same path.
test('F1: the unmounted handoff rebases only its own successor record (owner CAS)', () => {
  const p = '/fix940/owner-handoff.md';
  const mine = { id: 1 };
  const theirs = { id: 2 };
  draftCacheMod.rememberMarkdownDraft(p, 'successor draft', 'B0', mine);
  assert.equal(
    draftCacheMod.rebaseMarkdownDraftBaseline(p, 'B0', 'D1', theirs),
    false,
    'a foreign owner token must not rebase the record',
  );
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'), 'successor draft');
  assert.equal(draftCacheMod.rebaseMarkdownDraftBaseline(p, 'B0', 'D1', mine), true);
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'), 'successor draft');
  // A newer instance replaced the record under the same path: the old
  // instance's late handoff (still expecting B0) must stay a no-op.
  draftCacheMod.rememberMarkdownDraft(p, 'newer instance draft', 'D1', theirs);
  assert.equal(draftCacheMod.rebaseMarkdownDraftBaseline(p, 'B0', 'D2', mine), false);
  assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'), 'newer instance draft');
  // Untagged records (panel-side registrations) are also out of bounds.
  draftCacheMod.rememberMarkdownDraft(p, 'untagged draft', 'D1');
  assert.equal(draftCacheMod.rebaseMarkdownDraftBaseline(p, 'D1', 'D2', mine), false);
  draftCacheMod.discardMarkdownDraft(p);
});

// F1 (P1): D1 saving, type D2, navigate away before the write returns — D1
// reaches disk but the unmounted editor could not advance the cached D2
// baseline (the rebase branch required editorMounted). Reopening reconciled
// the record against the UPDATED disk text (D1), saw a baseline mismatch and
// deleted D2 — the typed successor draft was lost. The settlement must hand
// the successor draft a fresh baseline via an owner-checked CAS.
test('F1: late save after navigation keeps the successor draft restorable at the updated disk text', async () => {
  const p = '/fix940/late-save-handoff.md';
  let disk = 'B0';
  const writeStarted = deferredPromise();
  let releaseWrite = null;
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => {
        if (!releaseWrite) {
          writeStarted.resolve();
          await new Promise((resolve) => { releaseWrite = resolve; });
        }
        disk = content;
      },
      artifactInfo: async () => ({}),
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = { turndown: (html) => simpleHtmlToMarkdown(html) };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => Promise.resolve(turndown) });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: T }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    // Type D1 and let the autosave fire into the gated write.
    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    const flushPromise = ref.current.flush();
    await writeStarted.promise;
    await tickMicrotasks(5);
    assert.equal(disk, 'B0', 'precondition: the gated write has not reached disk yet');

    // Type D2 inside the write window: the cache now holds (D2, B0).
    inst.ceEl().innerHTML = '<p>D2</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'), 'D2', 'precondition: successor draft cached at the old baseline');

    // Navigate away: the editor unmounts before the write returns.
    inst.unmount();
    releaseWrite();
    await flushPromise;
    await tickMicrotasks(20);
    assert.equal(disk, 'D1', 'the gated write landed D1 after navigation');

    // THE PIN: reopen reconciles against the actual updated disk text — D2
    // must survive with its baseline advanced to D1, not be deleted.
    assert.equal(
      draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'),
      'D2',
      'successor draft must be restorable against the updated disk text after navigation',
    );
    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'), undefined, 'no stale record may survive at the outdated baseline');
  } finally {
    restoreGlobals();
  }
});

// F3 (P2): a persistently rejected write (e.g. the desktop Markdown size
// limit) settles with the baseline unchanged and saveState 'error'; the
// autosave effect watching saveState flipped straight back to 'dirty' and
// scheduled one write per tick, with the timer still armed afterwards. The
// error must stay until a new edit; a settled undo ('dirty') must keep
// re-arming (the round-4 undo fix).
test('F3: persistent write rejection keeps the error and does not re-arm autosave without a new edit', async () => {
  const p = '/fix940/rejected-write-no-rearm.md';
  const disk = 'B0';
  let attempts = 0;
  const realSetTimeout = globalThis.setTimeout;
  const realClearTimeout = globalThis.clearTimeout;
  const autosaveTimers = new Map();
  let nextTimerId = 1;
  globalThis.setTimeout = (fn, ms, ...rest) => {
    if (ms === 1000) {
      const id = nextTimerId++;
      autosaveTimers.set(id, () => fn(...rest));
      return id;
    }
    return realSetTimeout(fn, ms, ...rest);
  };
  globalThis.clearTimeout = (id) => {
    if (autosaveTimers.delete(id)) return;
    return realClearTimeout(id);
  };
  const fireAutosaves = async () => {
    const callbacks = [...autosaveTimers.values()];
    autosaveTimers.clear();
    for (const cb of callbacks) cb();
    await tickMicrotasks(20);
  };
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async () => { attempts += 1; throw new Error('markdown_size_limit'); },
      artifactInfo: async () => ({}),
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = { turndown: (html) => simpleHtmlToMarkdown(html) };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => Promise.resolve(turndown) });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: T }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(autosaveTimers.size, 1, 'precondition: first edit arms one autosave');
    await fireAutosaves();
    inst.renderStable();
    assert.equal(attempts, 1, 'exactly one write attempt for one edit');
    assert.ok(inst.hasErrorBadge(), 'the rejection is presented as an error');
    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'), 'D1', 'the failed draft stays cached for recovery');

    // THE PIN: no re-arm without another edit — the old version re-scheduled
    // here (saveState flip → dirty → timer) and kept one timer pending.
    assert.equal(autosaveTimers.size, 0, 'no autosave timer may survive a persistent rejection');
    await tickMicrotasks(50);
    inst.renderStable();
    assert.equal(autosaveTimers.size, 0, 'timer stays disarmed without another edit');
    assert.equal(attempts, 1, 'no repeated attempts without another edit');

    // A new edit re-arms exactly once; the next rejection lands the same way.
    inst.ceEl().innerHTML = '<p>D2</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(autosaveTimers.size, 1, 'a new edit re-arms the autosave');
    await fireAutosaves();
    inst.renderStable();
    assert.equal(attempts, 2, 'the new edit attempted exactly one write');
    assert.equal(autosaveTimers.size, 0, 'the repeated rejection leaves no timer');

    // The explicit retry entry (flush) still attempts the write.
    const ok = await ref.current.flush();
    assert.equal(ok, false, 'flush reports the persistent failure');
    assert.equal(attempts, 3, 'flush attempts the write');
    assert.equal(autosaveTimers.size, 0, 'flush rejection leaves no timer');
    inst.unmount();
  } finally {
    autosaveTimers.clear();
    globalThis.setTimeout = realSetTimeout;
    globalThis.clearTimeout = realClearTimeout;
    restoreGlobals();
  }
});

// zhuowp review follow-up (nonblocking): undoing to the previous text while an
// autosave write is pending must reschedule the autosave. The in-flight write
// confirms over the restored text (lastSavedRef advances past it) and the
// settlement lands saveState 'dirty' while the draft state value never
// changes — watching only [draft] left the restored text dirty with no timer.
test('P3: undo to previous text during a pending autosave reschedules the save at settlement', async () => {
  const p = '/fix940/undo-during-pending-save.md';
  let disk = 'B0';
  const writes = [];
  const writeStarted = deferredPromise();
  let releaseWrite = null;
  let gateFirstWrite = true;
  const realSetTimeout = globalThis.setTimeout;
  const realClearTimeout = globalThis.clearTimeout;
  const autosaveTimers = new Map();
  let nextTimerId = 1;
  globalThis.setTimeout = (fn, ms, ...rest) => {
    if (ms === 1000) {
      const id = nextTimerId++;
      autosaveTimers.set(id, () => fn(...rest));
      return id;
    }
    return realSetTimeout(fn, ms, ...rest);
  };
  globalThis.clearTimeout = (id) => {
    if (autosaveTimers.delete(id)) return;
    return realClearTimeout(id);
  };
  const pendingAutosaveCount = () => autosaveTimers.size;
  const fireAutosaves = async () => {
    const callbacks = [...autosaveTimers.values()];
    autosaveTimers.clear();
    for (const cb of callbacks) cb();
    await tickMicrotasks(20);
  };
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => {
        writes.push(content);
        if (gateFirstWrite) {
          gateFirstWrite = false;
          writeStarted.resolve();
          await new Promise((resolve) => { releaseWrite = resolve; });
        }
        disk = content;
      },
      artifactInfo: async () => ({}),
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = { turndown: (html) => simpleHtmlToMarkdown(html) };
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => Promise.resolve(turndown),
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: T }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    // Type D1 and let the autosave fire into a gated write.
    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    await fireAutosaves();
    await writeStarted.promise;
    await tickMicrotasks(5);
    assert.equal(disk, 'B0', 'precondition: gated write has not reached disk yet');
    assert.equal(pendingAutosaveCount(), 0);

    // Undo to the previous text while the write is in flight: B0 is still the
    // save baseline at this instant, so the projection is net-zero — the cache
    // record is dropped and no autosave timer exists.
    inst.ceEl().innerHTML = '<p>B0</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(inst.hasDirtyBadge(), false, 'net-zero undo shows clean state before settlement');
    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'), undefined);
    assert.equal(pendingAutosaveCount(), 0, 'net-zero undo arms no timer by itself');

    // The in-flight write settles over the restored text: lastSavedRef
    // advances B0 → D1, the settlement rebases the cache to (B0, D1) and
    // marks the editor dirty — with no draft state change.
    releaseWrite();
    await tickMicrotasks(20);
    inst.renderStable();
    assert.equal(disk, 'D1');
    assert.equal(ref.current.hasDirty(), true, 'restored B0 is dirty against the advanced D1 baseline');
    assert.ok(inst.hasDirtyBadge(), 'settlement shows the dirty badge');
    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'), 'B0', 'settlement rebases the cache to (B0, D1)');

    // THE PIN: the settlement itself must re-arm the autosave timer even
    // though the draft value never changed.
    assert.equal(pendingAutosaveCount(), 1, 'settlement after undo must reschedule the autosave');
    await fireAutosaves();
    await tickMicrotasks(20);
    inst.renderStable();
    assert.equal(disk, 'B0', 'rescheduled autosave persists the restored text');
    assert.equal(ref.current.hasDirty(), false, 'restored text settles clean');
    assert.ok(!inst.hasDirtyBadge(), 'dirty badge clears after the rescheduled save');
    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'), undefined, 'cache cleared once the restored draft is saved');
    inst.unmount();
  } finally {
    autosaveTimers.clear();
    globalThis.setTimeout = realSetTimeout;
    globalThis.clearTimeout = realClearTimeout;
    restoreGlobals();
  }
});

// Round-16 review P1: undo to baseline (B0) while D1 is in flight, then
// navigate away BEFORE the write returns. The net-zero input dropped the cache
// record, so the unmounted confirmation handoff (owner CAS) found nothing to
// rebase — the disk settled at D1 and reopening showed D1 over the user's
// undo. Two pins in one flow: (a) the unmount cleanup tracks the pending
// successor even when it equals the previous baseline, and (b) the write
// confirmation rebases the cache BEFORE the metadata wait, so a panel remount
// reading the cache inside the metadata window already sees (B0, D1).
test('round-16 F3: undo during an in-flight save survives navigation, rebased before metadata', async () => {
  const p = '/fix940/undo-navigation-handoff.md';
  let disk = 'B0';
  const writeStarted = deferredPromise();
  const infoStarted = deferredPromise();
  let releaseWrite = null;
  let releaseInfo = null;
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => {
        writeStarted.resolve();
        await new Promise((resolve) => { releaseWrite = resolve; });
        disk = content;
      },
      artifactInfo: async () => {
        infoStarted.resolve();
        await new Promise((resolve) => { releaseInfo = resolve; });
        return {};
      },
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = { turndown: (html) => simpleHtmlToMarkdown(html) };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => Promise.resolve(turndown) });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: T }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    // Type D1 and let the flush carry it into the gated write.
    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    const flushPromise = ref.current.flush();
    await writeStarted.promise;
    await tickMicrotasks(5);
    assert.equal(disk, 'B0', 'precondition: the gated write has not reached disk yet');

    // Undo back to the baseline inside the write window: the net-zero input
    // drops the record (the pre-existing invariant).
    inst.ceEl().innerHTML = '<p>B0</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'), undefined);

    // Navigate away before the write returns. THE FIRST PIN: the unmount
    // cleanup tracks the pending successor (B0, B0) while the write is still
    // in flight — the confirmation rebase needs a record to reconcile.
    inst.unmount();
    assert.equal(
      draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'),
      'B0',
      'navigation inside the write window must track the equal-to-baseline successor',
    );

    // The write settles at D1. THE SECOND PIN: the cache is rebased to
    // (B0, D1) BEFORE the metadata wait — a panel remount reading the cache
    // inside the metadata window must already see the reconciled record.
    releaseWrite();
    await tickMicrotasks(20);
    assert.equal(disk, 'D1', 'the gated write landed D1');
    assert.ok(infoStarted.promise, 'precondition: metadata read started');
    assert.equal(
      draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'),
      'B0',
      'the successor is rebased at write confirmation, before the metadata wait returns',
    );

    releaseInfo();
    await flushPromise;
    await tickMicrotasks(20);
    assert.equal(
      draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'),
      'B0',
      'the undo stays restorable at the settled disk text after the full settlement',
    );
    // A remounted panel restores B0 as an unsaved draft over disk D1.
    const refN = { current: null };
    const instN = runtime.mountEditor({
      artifact: { path: p },
      initialText: draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'),
      initialSavedText: 'D1',
      t: T,
    }, refN);
    await tickMicrotasks(20);
    instN.flushRafs();
    assert.equal(refN.current.hasDirty(), true, 'the reopened editor presents the surviving undo as unsaved');
    instN.unmount();
  } finally {
    restoreGlobals();
  }
});

// Round-16 review P2: a rejection taking longer than the debounce lets the
// autosave timer recreated by the 'saving' transition queue another save
// during the current one; the pending branch then resubmitted the identical
// rejected snapshot even after failure. Retry state must stay tied to the
// SUBMITTED snapshot: a queued timer with no fresh edit holds the error
// (same contract as the autosave effect) instead of looping the failed write.
test('round-16 F4: slow rejection does not resubmit an identical snapshot queued by the saving transition', async () => {
  const p = '/fix940/slow-rejection-no-requeue.md';
  let attempts = 0;
  const realSetTimeout = globalThis.setTimeout;
  const realClearTimeout = globalThis.clearTimeout;
  const autosaveTimers = new Map();
  let nextTimerId = 1;
  globalThis.setTimeout = (fn, ms, ...rest) => {
    if (ms === 1000) {
      const id = nextTimerId++;
      autosaveTimers.set(id, () => fn(...rest));
      return id;
    }
    return realSetTimeout(fn, ms, ...rest);
  };
  globalThis.clearTimeout = (id) => {
    if (autosaveTimers.delete(id)) return;
    return realClearTimeout(id);
  };
  const fireAutosaves = async () => {
    const callbacks = [...autosaveTimers.values()];
    autosaveTimers.clear();
    for (const cb of callbacks) cb();
    await tickMicrotasks(20);
  };
  const writeStarted = deferredPromise();
  let releaseWrite = null;
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async () => {
        attempts += 1;
        if (attempts === 1) {
          writeStarted.resolve();
          await new Promise((resolve) => { releaseWrite = resolve; });
        }
        throw new Error('markdown_size_limit');
      },
      artifactInfo: async () => ({}),
      readArtifactText: async () => 'B0',
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = { turndown: (html) => simpleHtmlToMarkdown(html) };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => Promise.resolve(turndown) });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: T }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    await fireAutosaves();
    await writeStarted.promise;
    await tickMicrotasks(5);
    assert.equal(attempts, 1, 'precondition: the gated write is in flight');

    // The 'saving' transition re-ran the autosave effect and armed a timer
    // with NO new edit; it fires while the write is still in flight.
    inst.renderStable();
    assert.equal(autosaveTimers.size, 1, 'precondition: the saving transition queued one timer');
    await fireAutosaves();
    await tickMicrotasks(5);
    assert.equal(attempts, 1, 'the queued call waits behind the in-flight save');

    // The rejection lands after the debounce window elapsed.
    releaseWrite();
    await tickMicrotasks(30);
    inst.renderStable();
    assert.equal(attempts, 1, 'a queued timer with no fresh edit must not resubmit the rejected snapshot');
    assert.ok(inst.hasErrorBadge(), 'the rejection is presented as an error');
    assert.equal(autosaveTimers.size, 0, 'the held error arms no timer without a new edit');
    inst.unmount();
  } finally {
    autosaveTimers.clear();
    globalThis.setTimeout = realSetTimeout;
    globalThis.clearTimeout = realClearTimeout;
    restoreGlobals();
  }
});

// Round-16 review P2 (fast rejection): a rejection landing after newer input
// (D2 typed while only D1 was submitted) must mark the SUBMITTED snapshot as
// the rejected draft. Marking the live draft (D2) froze the hold: the autosave
// effect treated the newer edit as already attempted and D2 was never sent
// until yet another input.
test('round-16 F4: a fast rejection holds the submitted snapshot, not a newer draft typed in the window', async () => {
  const p = '/fix940/fast-rejection-submitted-snapshot.md';
  const writes = [];
  let rejectNext = true;
  const realSetTimeout = globalThis.setTimeout;
  const realClearTimeout = globalThis.clearTimeout;
  const autosaveTimers = new Map();
  let nextTimerId = 1;
  globalThis.setTimeout = (fn, ms, ...rest) => {
    if (ms === 1000) {
      const id = nextTimerId++;
      autosaveTimers.set(id, () => fn(...rest));
      return id;
    }
    return realSetTimeout(fn, ms, ...rest);
  };
  globalThis.clearTimeout = (id) => {
    if (autosaveTimers.delete(id)) return;
    return realClearTimeout(id);
  };
  const fireAutosaves = async () => {
    const callbacks = [...autosaveTimers.values()];
    autosaveTimers.clear();
    for (const cb of callbacks) cb();
    await tickMicrotasks(20);
  };
  const writeStarted = deferredPromise();
  let releaseGatedWrite = null;
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => {
        writes.push(content);
        if (rejectNext) {
          rejectNext = false;
          throw new Error('markdown_size_limit');
        }
        // Only the second write (D2) is gated, so a newer draft can land
        // inside its window; later writes succeed outright.
        if (writes.length === 2) {
          writeStarted.resolve();
          await new Promise((resolve) => { releaseGatedWrite = resolve; });
          throw new Error('markdown_size_limit');
        }
      },
      artifactInfo: async () => ({}),
      readArtifactText: async () => 'B0',
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = { turndown: (html) => simpleHtmlToMarkdown(html) };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => Promise.resolve(turndown) });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: T }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    // Type D1, autosave fires, D1 is submitted and rejects fast.
    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    await fireAutosaves();
    await tickMicrotasks(20);
    inst.renderStable();
    assert.deepEqual(writes, ['D1'], 'precondition: only D1 was submitted');
    assert.ok(inst.hasErrorBadge(), 'the rejection is presented as an error');

    // THE PIN (mislabel leg): D2 is submitted into the gated write, D3 is
    // typed INSIDE that write window, and the rejection lands after it. The
    // hold must reference the SUBMITTED D2 — the newer draft typed in the
    // window (D3) is a real new edit and must re-arm. Marking the live draft
    // instead froze D3 behind the error until yet another input.
    inst.ceEl().innerHTML = '<p>D2</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(autosaveTimers.size, 1, 'the edit arms one autosave timer');
    await fireAutosaves();
    await writeStarted.promise;
    await tickMicrotasks(5);
    assert.deepEqual(writes.slice(-1), ['D2'], 'precondition: D2 is submitted into the gated write');
    inst.renderStable();

    // D3 lands inside the write window (real new edit, arms its own timer).
    inst.ceEl().innerHTML = '<p>D3</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(autosaveTimers.size, 1, 'the window edit arms its autosave timer');

    // The gated write rejects after the window edit landed.
    releaseGatedWrite();
    await tickMicrotasks(30);
    inst.renderStable();
    // The rejection must not freeze the newer window draft behind the error:
    // the hold references the SUBMITTED snapshot (D2), so D3 still re-arms
    // (and the error badge yields to the dirty state of the newer edit).
    assert.equal(
      autosaveTimers.size,
      1,
      'the newer window draft must re-arm (the hold references the submitted snapshot, not the live draft)',
    );
    await fireAutosaves();
    await tickMicrotasks(20);
    inst.renderStable();
    assert.deepEqual(writes, ['D1', 'D2', 'D3'], 'the newer draft is submitted again');
    assert.equal(autosaveTimers.size, 0, 'settled save leaves no timer');
    inst.unmount();
  } finally {
    autosaveTimers.clear();
    globalThis.setTimeout = realSetTimeout;
    globalThis.clearTimeout = realClearTimeout;
    restoreGlobals();
  }
});

// Round-16 review P1 (F2): the web editor binds every file operation to the
// OWNING session. Web workspace-relative paths resolve through the session
// (bridge default: the ACTIVE session), so a save/reload issued after the user
// switched sessions would read or write the same relative path in the OTHER
// session's workspace.
test('round-16 F2: web editor file ops carry the owning session', async () => {
  const p = 'notes.md';
  const calls = { write: [], info: [], read: [] };
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content, sessionId) => {
        calls.write.push([path, content, sessionId]);
      },
      artifactInfo: async (path, sessionId) => {
        calls.info.push([path, sessionId]);
        return {};
      },
      readArtifactText: async (path, sessionId) => {
        calls.read.push([path, sessionId]);
        return 'B0';
      },
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = { turndown: (html) => simpleHtmlToMarkdown(html) };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => Promise.resolve(turndown), isWebFlag: true });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({
      artifact: { path: p, sessionId: 'sess-a' },
      initialText: 'B0',
      initialSavedText: 'B0',
      t: T,
    }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    const ok = await ref.current.flush();
    assert.equal(ok, true, 'the save settles');
    assert.deepEqual(
      calls.write,
      [[p, 'D1', 'sess-a']],
      'the write must carry the owning session, not the active one',
    );
    assert.deepEqual(
      calls.info,
      [[p, 'sess-a']],
      'the save-side metadata read must carry the owning session',
    );

    calls.read.length = 0;
    calls.info.length = 0;
    await ref.current.reloadFromDisk({ force: true });
    assert.deepEqual(
      calls.read,
      [[p, 'sess-a']],
      'the reload read must carry the owning session',
    );
    assert.deepEqual(
      calls.info,
      [[p, 'sess-a']],
      'the reload metadata read must carry the owning session',
    );
    inst.unmount();
  } finally {
    restoreGlobals();
  }
});

// ===================== round-31 finding 3 =====================
// (PR #940 round-31 review P1) Edits can disappear between write confirmation
// and metadata completion. The reviewer's mirror moves the round-16 F3 unmount
// to JUST AFTER the write succeeds, holding the metadata response:
// - the undo (D1 → B0) inside the write window DISCARDS the cache record at
//   input time (net-zero against the then-baseline);
// - the confirmation clears the in-flight flag and advances the baseline to
//   D1, so the unmount fallback (writeInFlight && draft === lastSaved) no
//   longer tracks the successor, and neither the confirmation rebase nor the
//   late settlement rebase can recreate a MISSING entry;
// - reopening shows D1: the user's undo is silently lost.
// With a newer D2 typed during the same wait, a panel render peeks the cache
// against the panel's still-stale preview text (B0) and evicts the freshly
// rebased draft instead. The confirmation must preserve the current successor
// against the confirmed baseline, and the panel's cache reconciliation must
// consult that confirmed baseline instead of its stale preview text.

test('round-31 finding 3: undo settled between write confirmation and the metadata wait survives navigation', async () => {
  const p = '/fix940/post-confirm-undo-handoff.md';
  let disk = 'B0';
  const writeStarted = deferredPromise();
  const infoStarted = deferredPromise();
  let releaseWrite = null;
  let releaseInfo = null;
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => {
        writeStarted.resolve();
        await new Promise((resolve) => { releaseWrite = resolve; });
        disk = content;
      },
      artifactInfo: async () => {
        infoStarted.resolve();
        await new Promise((resolve) => { releaseInfo = resolve; });
        return {};
      },
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = { turndown: (html) => simpleHtmlToMarkdown(html) };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => Promise.resolve(turndown) });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: T }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    // Type D1 and let the flush carry it into the gated write.
    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    const flushPromise = ref.current.flush();
    await writeStarted.promise;
    await tickMicrotasks(5);

    // Undo back to the baseline inside the write window: the net-zero input
    // drops the record (the pre-existing invariant).
    inst.ceEl().innerHTML = '<p>B0</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(draftCacheMod.peekRestorableMarkdownDraft(p, 'B0'), undefined);

    // The write settles at D1 while the metadata response stays held.
    releaseWrite();
    await tickMicrotasks(20);
    assert.equal(disk, 'D1', 'the gated write landed D1');
    // THE PIN: the confirmation must preserve the current successor (the
    // restored B0) against the confirmed baseline (D1) — the rebase alone
    // cannot recreate a record the undo discarded.
    assert.equal(
      draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'),
      'B0',
      'the confirmation must re-register the current successor against the confirmed baseline',
    );

    // Navigate away JUST AFTER the write succeeded, holding the metadata
    // response (the reviewer's unmount position): the unmount fallback no
    // longer tracks (writeInFlight already cleared) — the record must already
    // exist from the confirmation.
    inst.unmount();
    assert.equal(
      draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'),
      'B0',
      'navigation inside the metadata window keeps the preserved successor',
    );

    // The settlement completes late: it must not leave the record missing.
    releaseInfo();
    await flushPromise;
    await tickMicrotasks(20);
    assert.equal(
      draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'),
      'B0',
      'the undo stays restorable at the settled disk text after the full settlement',
    );
    // A remounted panel restores B0 as an unsaved draft over disk D1.
    const refN = { current: null };
    const instN = runtime.mountEditor({
      artifact: { path: p },
      initialText: draftCacheMod.peekRestorableMarkdownDraft(p, 'D1'),
      initialSavedText: 'D1',
      t: T,
    }, refN);
    await tickMicrotasks(20);
    instN.flushRafs();
    assert.equal(refN.current.hasDirty(), true, 'the reopened editor presents the surviving undo as unsaved');
    instN.unmount();
  } finally {
    restoreGlobals();
  }
});

test('round-31 finding 3: the editor hands the confirmed baseline to the panel at write confirmation', async () => {
  const p = '/fix940/confirmed-baseline-delivery.md';
  let disk = 'B0';
  const writeStarted = deferredPromise();
  let releaseWrite = null;
  const confirmed = [];
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => {
        writeStarted.resolve();
        await new Promise((resolve) => { releaseWrite = resolve; });
        disk = content;
      },
      artifactInfo: async () => ({}),
      readArtifactText: async () => disk,
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const turndown = { turndown: (html) => simpleHtmlToMarkdown(html) };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => Promise.resolve(turndown) });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({
      artifact: { path: p },
      initialText: 'B0',
      initialSavedText: 'B0',
      t: T,
      onWriteConfirmed: (text) => { confirmed.push(text); },
    }, ref);
    await tickMicrotasks(20);
    inst.flushRafs();

    inst.ceEl().innerHTML = '<p>D1</p>';
    inst.ce().onInput();
    inst.renderStable();
    const flushPromise = ref.current.flush();
    await writeStarted.promise;
    assert.deepEqual(confirmed, [], 'no confirmation before the write lands');

    releaseWrite();
    await tickMicrotasks(20);
    assert.deepEqual(
      confirmed,
      ['D1'],
      'the write confirmation must deliver the confirmed baseline to the panel before the metadata wait',
    );
    await flushPromise;
  } finally {
    restoreGlobals();
  }
});

// Panel side of finding 3: during the metadata wait the panel's pv.text is
// still the pre-save body, and its render-time peek reconciles the cache
// against that stale text — evicting records whose baseline is the
// just-confirmed content (a D2 typed during the wait dies at the next panel
// redraw). The panel must keep a confirmed-baseline mirror written by the
// editor's onWriteConfirmed callback and reconcile against it until a real
// delivery (onSaved/onReloaded) or a fresh selection load supersedes it.
const PANEL_SOURCE = readFileSync(
  fileURLToPath(new URL('../src/features/artifacts/ArtifactsPanel.jsx', import.meta.url)),
  'utf8',
).replace(/\r\n/g, '\n');

function extractPanelFunction(name) {
  const signature = new RegExp(`\\n\\s*function ${name}\\(`);
  const match = signature.exec(PANEL_SOURCE);
  assert.ok(match, `ArtifactsPanel.jsx must define function ${name}`);
  const start = match.index + 1;
  const open = PANEL_SOURCE.indexOf('{', PANEL_SOURCE.indexOf(')', start));
  assert.ok(open > start, `${name} body is incomplete`);
  let depth = 0;
  for (let i = open; i < PANEL_SOURCE.length; i += 1) {
    if (PANEL_SOURCE[i] === '{') depth += 1;
    else if (PANEL_SOURCE[i] === '}') {
      depth -= 1;
      if (depth === 0) return PANEL_SOURCE.slice(start, i + 1);
    }
  }
  assert.fail(`${name} braces are unbalanced`);
}

test('round-31 finding 3: the panel reconciles the cache against the confirmed baseline, not the stale preview text', () => {
  const mirror = { current: null };
  const setMdConfirmedSave = (value) => { mirror.current = value; };
  const pvState = { text: 'B0' };
  const setPv = (updater) => {
    const prev = { ...pvState };
    const next = typeof updater === 'function' ? updater(prev) : updater;
    Object.assign(pvState, next);
  };
  const selRef = { current: { path: '/panel/notes.md' } };
  const mdEditorSessionRef = { current: 5 };
  const env = {
    isOwnedByCurrentEditor,
    setPv,
    setExternalUpdateBlocked: () => {},
    setInfos: () => {},
    selRef,
    mdEditorSessionRef,
    setMdConfirmedSave,
  };
  const factory = new Function('env', `
    const isOwnedByCurrentEditor = env.isOwnedByCurrentEditor;
    const setPv = env.setPv;
    const setExternalUpdateBlocked = env.setExternalUpdateBlocked;
    const setInfos = env.setInfos;
    const selRef = env.selRef;
    const mdEditorSessionRef = env.mdEditorSessionRef;
    const setMdConfirmedSave = env.setMdConfirmedSave;
    ${extractPanelFunction('updateMarkdownPreview')}
    ${extractPanelFunction('confirmMarkdownPreview')}
    return { updateMarkdownPreview, confirmMarkdownPreview };
  `)(env);

  // The editor confirmed D1 on disk while the panel still shows B0.
  factory.confirmMarkdownPreview('D1', '/panel/notes.md', 5);
  assert.deepEqual(
    mirror.current,
    { path: '/panel/notes.md', text: 'D1' },
    'the confirmed baseline must be mirrored for the peek reconciliation',
  );
  // A stale-session callback must not write the mirror.
  factory.confirmMarkdownPreview('X', '/panel/notes.md', 99);
  assert.deepEqual(mirror.current, { path: '/panel/notes.md', text: 'D1' });

  // The render-time reconciliation reads the mirror as STATE (never a ref)
  // and prefers it over the stale pv.text for the same path.
  const baselineSource = PANEL_SOURCE.match(
    /const markdownPeekBaseline = \(confirmedSave, selPath, pvText\) => \{([\s\S]*?)\n};/,
  );
  assert.ok(baselineSource, 'the panel must carry the markdownPeekBaseline helper');
  assert.match(baselineSource[1], /confirmedSave && confirmedSave\.path === selPath/, 'the mirror wins only for the same path');
  assert.match(baselineSource[1], /return confirmedSave\.text;/, 'the mirror text is the baseline');
  assert.match(baselineSource[1], /return pvText \|\| '';/, 'otherwise the preview text is the baseline');
  assert.match(
    PANEL_SOURCE,
    /const peekBaseline = markdownPeekBaseline\(mdConfirmedSave, sel\.path, pv\.text\);/,
    'the render must reconcile against the confirmed baseline through the helper',
  );
  assert.match(
    PANEL_SOURCE,
    /peekRestorableMarkdownDraft\(sel\.path, peekBaseline, draftScope\)/,
    'the text-half peek must reconcile against the confirmed baseline',
  );
  assert.match(
    PANEL_SOURCE,
    /peekRestorableMarkdownDraftHtml\(sel\.path, peekBaseline, draftScope\)/,
    'the html-half peek must reconcile against the confirmed baseline',
  );
  assert.doesNotMatch(
    PANEL_SOURCE,
    /mdConfirmedSaveRef/,
    'the mirror must be state, not a ref accessed during render',
  );

  // A real delivery supersedes the mirror (pv.text catches up with the disk).
  factory.updateMarkdownPreview('D1', null, '/panel/notes.md', 5);
  assert.equal(mirror.current, null, 'a delivered disk truth must clear the mirror');
  assert.equal(pvState.text, 'D1', 'the delivery back-fills the preview text');
});
