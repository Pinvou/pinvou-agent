#!/usr/bin/env node
// 未投影 DOM 编辑缓存(pendingHtml)的单元测试(审阅 P2 @3c0a43d01 跟进):
// 懒转换器超时/不可用时 saveNow 登记原始 DOM 状态,重挂实例按同一条基线
// 对账纪律还原。覆盖登记/读取往返、普通草稿覆盖升级、基线失效与迁移。
import assert from 'node:assert/strict';
import test from 'node:test';
import {
  rememberMarkdownDraft,
  rememberPendingHtmlDraft,
  discardMarkdownDraft,
  peekRestorableMarkdownDraft,
  peekRestorableMarkdownDraftHtml,
  migrateMarkdownDraftKey,
} from '../src/features/artifacts/markdown-draft-cache.mjs';

test('a pending-html record restores through both peek halves', () => {
  const disk = 'saved body';
  rememberPendingHtmlDraft('/tmp/a.md', '<p>saved body</p><p>typed more</p>', disk);
  assert.equal(
    peekRestorableMarkdownDraft('/tmp/a.md', disk),
    disk,
    'the text half restores the disk baseline so the editor mounts idle-then-dirty',
  );
  assert.equal(
    peekRestorableMarkdownDraftHtml('/tmp/a.md', disk),
    '<p>saved body</p><p>typed more</p>',
    'the html half restores the raw contenteditable state',
  );
});

test('a plain markdown record has no pending-html half', () => {
  rememberMarkdownDraft('/tmp/b.md', 'typed draft', 'saved body');
  assert.equal(peekRestorableMarkdownDraft('/tmp/b.md', 'saved body'), 'typed draft');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/b.md', 'saved body'), undefined);
});

test('a stale baseline invalidates both halves and deletes the record', () => {
  rememberPendingHtmlDraft('/tmp/c.md', '<p>stale</p>', 'old disk');
  assert.equal(peekRestorableMarkdownDraft('/tmp/c.md', 'new disk'), undefined);
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/c.md', 'old disk'), undefined);
});

test('a later plain remember upgrades the record and drops the pending html', () => {
  const disk = 'saved body';
  rememberPendingHtmlDraft('/tmp/d.md', '<p>unprojected</p>', disk);
  // 转换器就绪后投影回调登记普通草稿:pendingHtml 半边必须随之消失。
  rememberMarkdownDraft('/tmp/d.md', 'projected draft', disk);
  assert.equal(peekRestorableMarkdownDraft('/tmp/d.md', disk), 'projected draft');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/d.md', disk), undefined);
});

test('discard clears both halves', () => {
  const disk = 'saved body';
  rememberPendingHtmlDraft('/tmp/e.md', '<p>x</p>', disk);
  discardMarkdownDraft('/tmp/e.md');
  assert.equal(peekRestorableMarkdownDraft('/tmp/e.md', disk), undefined);
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/e.md', disk), undefined);
});

test('migration carries the pending-html half to the new key', () => {
  const disk = 'saved body';
  rememberPendingHtmlDraft('/tmp/old.md', '<p>kept</p>', disk);
  migrateMarkdownDraftKey('/tmp/old.md', '/tmp/new.md');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/new.md', disk), '<p>kept</p>');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/old.md', disk), undefined);
});

test('missing path or non-string html is ignored', () => {
  rememberPendingHtmlDraft('', '<p>x</p>', 'disk');
  rememberPendingHtmlDraft('/tmp/f.md', null, 'disk');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/f.md', 'disk'), undefined);
});


test('panel peek order never clobbers a matching-baseline pendingHtml record', () => {
  const disk = 'saved body';
  const html = '<p>saved body</p><p>typed more</p>';
  // Mirrors ArtifactsPanel.jsx: text half peek first, HTML half peek second.
  rememberPendingHtmlDraft('/tmp/peek-order-a.md', html, disk);
  assert.equal(peekRestorableMarkdownDraft('/tmp/peek-order-a.md', disk), disk);
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/peek-order-a.md', disk), html);
  // Neither peek may delete or downgrade a valid record on reopen re-render.
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/peek-order-a.md', disk), html);
  assert.equal(peekRestorableMarkdownDraft('/tmp/peek-order-a.md', disk), disk);

  // Reverse order (HTML peek first) must behave identically for valid baselines.
  rememberPendingHtmlDraft('/tmp/peek-order-b.md', html, disk);
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/peek-order-b.md', disk), html);
  assert.equal(peekRestorableMarkdownDraft('/tmp/peek-order-b.md', disk), disk);
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/peek-order-b.md', disk), html);

  // Stale baseline invalidation stays symmetric in either peek order.
  rememberPendingHtmlDraft('/tmp/peek-order-c.md', html, 'old disk');
  assert.equal(peekRestorableMarkdownDraftHtml('/tmp/peek-order-c.md', 'new disk'), undefined);
  assert.equal(peekRestorableMarkdownDraft('/tmp/peek-order-c.md', 'old disk'), undefined);
});

// ============================================================================
// PR #940 review P2-2(a/b/c), turndown-throw robustness, and \u200B net-zero:
// lifecycle tests executing the real EditableMarkdownPreview.jsx compiled with
// TypeScript inside a minimal React-hook runtime, backed by the real
// markdown-draft-cache and real save-confirmation / wait / reload modules.
// ============================================================================

import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import * as draftCacheMod from '../src/features/artifacts/markdown-draft-cache.mjs';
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

function createEditorRuntime({ bridgeMock, turndownFactory }) {
  const rafQueue = [];
  let currentInst = null;
  let factoryImpl = turndownFactory;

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
    if (spec.includes('platform.js')) return { isWeb: false };
    if (spec.endsWith('markdown-draft-cache.mjs')) return draftCacheMod;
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
    rafQueue, mountEditor,
    setTurndownFactory: (fn) => { factoryImpl = fn; },
  };
}

const lifecycleT = { apMdDirty: 'DIRTY_BADGE', apMdSaving: 'SAVING_BADGE', apMdSaveFailed: 'ERROR_BADGE', artifactPreview: {} };

test('P2-2(a): dirty restored draft + unprojected DOM edit flushes no stale text and reopens exact input', async () => {
  const p = '/pr940/a.md';
  let disk = 'B0';
  const writes = [];
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => { writes.push(content); disk = content; },
      artifactInfo: async () => ({}),
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  let turndownAvailable = false;
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => (turndownAvailable
      ? Promise.resolve({ turndown: simpleHtmlToMarkdown })
      : Promise.reject(new Error('turndown chunk failed'))),
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'D1', initialSavedText: 'B0', t: lifecycleT }, ref);
    await tickMicrotasks();
    inst.flushRafs();

    inst.ceEl().innerHTML = '<p>D1 + LATEST USER INPUT</p>';
    inst.ce().onInput();
    inst.renderStable();

    const flushRes = await ref.current.flush();
    assert.equal(flushRes, false, 'unprojected edit cannot report settled');
    assert.deepEqual(writes, [], 'stale D1 must never be written over disk');
    assert.equal(disk, 'B0');
    assert.equal(peekRestorableMarkdownDraftHtml(p, 'B0'), '<p>D1 + LATEST USER INPUT</p>');

    // Best-effort navigation ignores `false` and unmounts immediately.
    inst.unmount();
    await tickMicrotasks(20);
    assert.deepEqual(writes, [], 'unmount cleanup must not write either');
    const reopenText = peekRestorableMarkdownDraft(p, 'B0');
    const reopenHtml = peekRestorableMarkdownDraftHtml(p, 'B0');
    assert.equal(reopenHtml, '<p>D1 + LATEST USER INPUT</p>');

    // Reopen with converter now reachable: mount restores HTML then projects it.
    turndownAvailable = true;
    const refN = { current: null };
    const instN = runtime.mountEditor({
      artifact: { path: p },
      initialText: reopenText,
      initialSavedText: 'B0',
      initialPendingHtml: reopenHtml,
      t: lifecycleT,
    }, refN);
    await tickMicrotasks();
    instN.flushRafs();
    instN.renderStable();

    assert.equal(refN.current.hasDirty(), true);
    assert.equal(peekRestorableMarkdownDraft(p, 'B0'), 'D1 + LATEST USER INPUT');
    assert.equal(peekRestorableMarkdownDraftHtml(p, 'B0'), undefined, 'projected draft upgrades pendingHtml record');

    const saveOk = await refN.current.flush();
    assert.equal(saveOk, true);
    assert.equal(disk, 'D1 + LATEST USER INPUT', 'reopened and saved content is the latest keystrokes, not stale D1');
    instN.unmount();
    discardMarkdownDraft(p);
  } finally {
    restoreGlobals();
  }
});

test('P2-2(b): unmount before rAF in pendingHtml restore never writes empty string or wipes cache', async () => {
  const p = '/pr940/b.md';
  let disk = 'BASELINE CONTENT';
  const writes = [];
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => { writes.push(content); disk = content; },
      artifactInfo: async () => ({}),
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => Promise.resolve({ turndown: () => '' }),
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    rememberPendingHtmlDraft(p, '<p>recovered-unsaved-edit</p>', 'BASELINE CONTENT');
    const ref = { current: null };
    const inst = runtime.mountEditor({
      artifact: { path: p },
      initialText: 'BASELINE CONTENT',
      initialSavedText: 'BASELINE CONTENT',
      initialPendingHtml: '<p>recovered-unsaved-edit</p>',
      t: lifecycleT,
    }, ref);
    // Turndown resolves in microtasks before rAF clears applyingHtmlRef.
    await tickMicrotasks();
    inst.unmount();
    // Even a late rAF firing after unmount must not cause a write or cache wipe.
    while (runtime.rafQueue.length) runtime.rafQueue.shift()();
    await tickMicrotasks(20);

    assert.deepEqual(writes, []);
    assert.equal(disk, 'BASELINE CONTENT');
    assert.equal(peekRestorableMarkdownDraftHtml(p, 'BASELINE CONTENT'), '<p>recovered-unsaved-edit</p>');
    discardMarkdownDraft(p);
  } finally {
    restoreGlobals();
  }
});

test('P2-2(c): unmounted editor O late settle and queued re-save never clobber editor N cache or disk', async () => {
  for (const unmountWhile of ['artifactInfo', 'writeArtifactText']) {
    const p = `/pr940/c-${unmountWhile}.md`;
    let disk = 'B0';
    const writeCalls = [];
    const infoGate = deferredPromise();
    const writeGate = deferredPromise();
    let infoCalls = 0;
    const bridgeMock = {
      artifacts: {
        writeArtifactText: async (path, content) => {
          writeCalls.push(content);
          if (unmountWhile === 'writeArtifactText' && content === 'C1') await writeGate.promise;
          disk = content;
        },
        artifactInfo: () => {
          infoCalls += 1;
          return infoCalls === 1 ? infoGate.promise : Promise.resolve({});
        },
      },
      rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
      chat: {},
    };
    const runtime = createEditorRuntime({
      bridgeMock,
      turndownFactory: () => Promise.resolve({ turndown: simpleHtmlToMarkdown }),
    });
    const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
    try {
      const refO = { current: null };
      const instO = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: lifecycleT }, refO);
      await tickMicrotasks();
      instO.flushRafs();

      instO.ceEl().innerHTML = '<p>C1</p>';
      instO.ce().onInput();
      instO.renderStable();
      const flushO = refO.current.flush();
      await tickMicrotasks();

      instO.ceEl().innerHTML = '<p>D4</p>';
      instO.ce().onInput();
      instO.renderStable();

      instO.unmount();
      await tickMicrotasks();

      const diskWhenNMounted = disk;
      const refN = { current: null };
      const instN = runtime.mountEditor({
        artifact: { path: p },
        initialText: diskWhenNMounted,
        initialSavedText: diskWhenNMounted,
        t: lifecycleT,
      }, refN);
      await tickMicrotasks();
      instN.flushRafs();
      const baselineN = diskWhenNMounted;
      instN.ceEl().innerHTML = '<p>D_new_from_N</p>';
      instN.ce().onInput();
      instN.renderStable();

      const writeCallsBeforeSettle = writeCalls.length;
      infoGate.resolve({});
      writeGate.resolve();
      await tickMicrotasks(30);

      assert.deepEqual(writeCalls.slice(writeCallsBeforeSettle), [], `no post-unmount writeArtifactText (${unmountWhile})`);
      assert.ok(!writeCalls.includes('D4'), 'O must never write its stale D4 after unmount');
      assert.ok(!writeCalls.includes('D_new_from_N'), 'O must never write N draft');
      assert.equal(disk, unmountWhile === 'writeArtifactText' ? 'C1' : diskWhenNMounted);
      assert.equal(peekRestorableMarkdownDraft(p, baselineN), 'D_new_from_N', 'N cache record survives O settle');
      assert.equal(await refO.current.flush(), false, 'unmounted editor flush reports false without writing');
      assert.deepEqual(writeCalls.slice(writeCallsBeforeSettle), []);

      instN.unmount();
      await tickMicrotasks(20);
      assert.deepEqual(writeCalls.slice(writeCallsBeforeSettle), []);
      assert.equal(peekRestorableMarkdownDraft(p, baselineN), 'D_new_from_N', 'N record still peekable after N unmount');
      discardMarkdownDraft(p);
      await flushO;
    } finally {
      restoreGlobals();
    }
  }
});

test('unmounted editor saveNow returns false without writing even if DOM ref is still attached', async () => {
  // React StrictMode simulated-unmount cleanup runs passive effect cleanups
  // while DOM refs are still attached; editorMountedRef must gate saveNow.
  const p = '/pr940/strict-cleanup.md';
  const writes = [];
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => { writes.push(content); },
      artifactInfo: async () => ({}),
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => Promise.resolve({ turndown: simpleHtmlToMarkdown }),
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: lifecycleT }, ref);
    await tickMicrotasks();
    inst.flushRafs();

    inst.ceEl().innerHTML = '<p>D4 still unsaved</p>';
    inst.ce().onInput();
    inst.renderStable();
    const writesBeforeCleanup = writes.length;

    // Passive cleanups only — refs intentionally NOT detached.
    for (const slot of inst.hooks) {
      if (slot && typeof slot.cleanup === 'function') {
        const cleanup = slot.cleanup;
        slot.cleanup = null;
        cleanup();
      }
    }
    await tickMicrotasks();

    assert.equal(await ref.current.flush(), false);
    assert.deepEqual(writes.slice(writesBeforeCleanup), [], 'no write after unmount cleanup even with attached DOM ref');
    assert.equal(peekRestorableMarkdownDraft(p, 'B0'), 'D4 still unsaved', 'cached draft remains intact');

    // Full detach for cleanup; editor is already marked unmounted so cleanups are idempotent.
    inst.unmount();
    discardMarkdownDraft(p);
  } finally {
    restoreGlobals();
  }
});

test('turndown throw in input/save/blur never throws synchronously or rejects and caches pendingHtml', async () => {
  const p = '/pr940/throw.md';
  let disk = 'B0';
  const writes = [];
  const unhandled = [];
  const onUnhandled = (reason) => { unhandled.push(String(reason)); };
  process.on('unhandledRejection', onUnhandled);
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => { writes.push(content); disk = content; },
      artifactInfo: async () => ({}),
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const crashyTurndown = {
    turndown: (html) => {
      if (html.includes('<table')) throw new Error('turndown rule crash');
      return simpleHtmlToMarkdown(html);
    },
  };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => Promise.resolve(crashyTurndown) });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: lifecycleT }, ref);
    await tickMicrotasks();
    inst.flushRafs();

    inst.ceEl().innerHTML = '<table><tr><td>crash input</td></tr></table>';
    assert.doesNotThrow(() => inst.ce().onInput());
    inst.renderStable();
    assert.equal(ref.current.hasDirty(), true, 'failed projection keeps editor marked dirty');

    let flushResult;
    await assert.doesNotReject(async () => { flushResult = await ref.current.flush(); });
    assert.equal(flushResult, false);

    assert.doesNotThrow(() => inst.ce().onBlur());
    inst.unmount();
    await new Promise((resolve) => { setTimeout(resolve, 30); });
    assert.deepEqual(unhandled, [], 'bare onBlur/unmount saveNow calls must not produce unhandled rejections');
    assert.deepEqual(writes, [], 'unprojected crashing HTML must never be written to disk');
    assert.equal(disk, 'B0');
    assert.equal(
      peekRestorableMarkdownDraftHtml(p, 'B0'),
      '<table><tr><td>crash input</td></tr></table>',
      'pendingHtml preserves the exact unprojected DOM after conversion crash',
    );
    discardMarkdownDraft(p);
  } finally {
    process.removeListener('unhandledRejection', onUnhandled);
    restoreGlobals();
  }
});

test('failed turndown import retries cleanly on next input and projects the pending DOM edit', async () => {
  const p = '/pr940/retry.md';
  let factoryCalls = 0;
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async () => {},
      artifactInfo: async () => ({}),
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => {
      factoryCalls += 1;
      if (factoryCalls === 1) return Promise.reject(new Error('chunk load failed'));
      return Promise.resolve({ turndown: simpleHtmlToMarkdown });
    },
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: lifecycleT });
    await tickMicrotasks();
    inst.flushRafs();
    assert.equal(factoryCalls, 1);

    inst.ceEl().innerHTML = '<p>B0 with late input</p>';
    assert.doesNotThrow(() => inst.ce().onInput());
    inst.renderStable();
    await tickMicrotasks(20);
    inst.renderStable();

    assert.equal(factoryCalls, 2, 'next input after failed import retries turndown loading');
    assert.equal(peekRestorableMarkdownDraft(p, 'B0'), 'B0 with late input');
    inst.unmount();
    discardMarkdownDraft(p);
  } finally {
    restoreGlobals();
  }
});

test('net-zero projection clears the \\u200B draft marker, dirty badge, and draft cache', async () => {
  const p = '/pr940/netzero.md';
  const turndownGate = deferredPromise();
  const writes = [];
  // Track the 1s autosave debounce timers armed by the [draft] effect: a stale
  // `draft = baseline + \\u200B` keeps this timer alive (and firing saveNow).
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
      writeArtifactText: async (path, content) => { writes.push(content); },
      artifactInfo: async () => ({}),
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const runtime = createEditorRuntime({ bridgeMock, turndownFactory: () => turndownGate.promise });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({ artifact: { path: p }, initialText: 'B0', initialSavedText: 'B0', t: lifecycleT }, ref);
    await tickMicrotasks();
    inst.flushRafs();

    // Typed then undone in DOM while converter is still loading.
    inst.ceEl().innerHTML = '<p>B0x</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.ok(inst.hasDirtyBadge(), 'cold-window input shows dirty badge');
    assert.equal(activeAutosaveTimers.size, 1, 'dirty draft armed the 1s autosave debounce timer');

    inst.ceEl().innerHTML = '<p>B0</p>';
    inst.ce().onInput();
    inst.renderStable();

    turndownGate.resolve({ turndown: simpleHtmlToMarkdown });
    await tickMicrotasks(20);
    inst.renderStable();

    assert.equal(ref.current.hasDirty(), false);
    assert.equal(inst.hasDirtyBadge(), false, 'saveState returns to clean (no permanent dirty badge)');
    assert.equal(activeAutosaveTimers.size, 0, 'net-zero draft cleared autosave timer (React draft back to baseline)');
    assert.equal(peekRestorableMarkdownDraft(p, 'B0'), undefined);
    assert.equal(peekRestorableMarkdownDraftHtml(p, 'B0'), undefined);
    assert.deepEqual(writes, []);

    inst.unmount();
    await new Promise((resolve) => { realSetTimeout(resolve, 20); });
    assert.deepEqual(writes, [], 'no stale autosave write fires after net-zero projection');
  } finally {
    for (const id of activeAutosaveTimers) realClearTimeout(id);
    globalThis.setTimeout = realSetTimeout;
    globalThis.clearTimeout = realClearTimeout;
    restoreGlobals();
  }
});


test('normal mounted editing keeps clean flush and projected flush-to-disk semantics', async () => {
  const p = '/pr940/normal-save.md';
  let disk = 'B0';
  const writes = [];
  const savedCallbacks = [];
  const bridgeMock = {
    artifacts: {
      writeArtifactText: async (path, content) => { writes.push(content); disk = content; },
      artifactInfo: async () => ({}),
    },
    rendering: { renderMarkdown: (md) => `<p>${md}</p>` },
    chat: {},
  };
  const runtime = createEditorRuntime({
    bridgeMock,
    turndownFactory: () => Promise.resolve({ turndown: simpleHtmlToMarkdown }),
  });
  const restoreGlobals = installEditorDomGlobals(runtime.rafQueue);
  try {
    const ref = { current: null };
    const inst = runtime.mountEditor({
      artifact: { path: p },
      initialText: 'B0',
      initialSavedText: 'B0',
      t: lifecycleT,
      onSaved: (text) => { savedCallbacks.push(text); },
    }, ref);
    await tickMicrotasks();
    inst.flushRafs();

    // Clean close / clean flush: reports settled without writing.
    assert.equal(await ref.current.flush(), true);
    assert.deepEqual(writes, []);
    assert.equal(ref.current.hasDirty(), false);

    // Normal projected edit: flush writes projected markdown and clears cache.
    inst.ceEl().innerHTML = '<p>B0 plus normal edit</p>';
    inst.ce().onInput();
    inst.renderStable();
    assert.equal(ref.current.hasDirty(), true);
    assert.equal(peekRestorableMarkdownDraft(p, 'B0'), 'B0 plus normal edit');

    assert.equal(await ref.current.flush(), true);
    assert.deepEqual(writes, ['B0 plus normal edit']);
    assert.equal(disk, 'B0 plus normal edit');
    assert.equal(peekRestorableMarkdownDraft(p, 'B0 plus normal edit'), undefined);
    assert.deepEqual(savedCallbacks, ['B0 plus normal edit']);

    // Clean unmount after a successful save performs no extra write.
    inst.unmount();
    await tickMicrotasks(20);
    assert.deepEqual(writes, ['B0 plus normal edit']);
    discardMarkdownDraft(p);
  } finally {
    restoreGlobals();
  }
});
