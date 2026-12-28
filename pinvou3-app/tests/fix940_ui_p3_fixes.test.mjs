import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { transformWithOxc } from 'vite';

import { localizeRuntimeErrorMessage } from '../src/shared/runtime-error-messages.mjs';
import { dict } from './helpers/i18n-all.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const appDir = path.join(here, '..');
const srcDir = path.join(appDir, 'src');
const readSrc = (...parts) => readFileSync(path.join(srcDir, ...parts), 'utf8');

const knowledgeSource = readSrc('features', 'knowledge', 'KnowledgeView.jsx');
const codexSource = readSrc('features', 'codex', 'CodexAcpView.jsx');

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
  assert.equal(source.indexOf(header, at + 1), -1, `header must be unique: ${header}`);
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

function functionSource(source, header) {
  const at = source.indexOf(header);
  assert.ok(at >= 0, `function not found: ${header}`);
  assert.equal(source.indexOf(header, at + 1), -1, `function header must be unique: ${header}`);
  const open = source.indexOf('{', at);
  let depth = 0;
  let i = open;
  while (i < source.length) {
    const ch = source[i];
    if (ch === '/' && source[i + 1] === '/') { i = source.indexOf('\n', i); if (i < 0) break; continue; }
    if (ch === '/' && source[i + 1] === '*') { i = source.indexOf('*/', i) + 2; continue; }
    if (ch === '"' || ch === "'" || ch === '`') { i = skipQuoted(source, i); continue; }
    if (ch === '{') depth += 1;
    if (ch === '}') { depth -= 1; if (depth === 0) return source.slice(at, i + 1); }
    i += 1;
  }
  throw new Error(`unterminated function: ${header}`);
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

// ── CodexAcpView: rewind error localization ──────────────────────────────────

function extractLocalizeRewindError() {
  const body = functionSource(codexSource, 'function localizeRewindError(error, lang) {');
  return new Function('localizeRuntimeErrorMessage', `${body}\nreturn localizeRewindError;`)(localizeRuntimeErrorMessage);
}

test('CodexAcpView localizeRewindError maps CHECKPOINT_BUSY, legacy busy text, and passes through other errors', () => {
  const localize = extractLocalizeRewindError();
  for (const [lang, expected] of [
    ['en', 'Checkpoints are being updated. Try again shortly.'],
    ['ja', 'チェックポイントを更新中です。しばらくしてから再度お試しください。'],
    ['zh-Hans', '检查点正在更新，请稍后再回退'],
  ]) {
    assert.equal(localize(new Error('rewind_to_turn: CHECKPOINT_BUSY'), lang), expected);
    assert.equal(localize('Error: CHECKPOINT_BUSY', lang), expected);
    assert.equal(localize(new Error('检查点正在更新，请稍后再回退'), lang), expected);
  }
  assert.equal(localize(new Error('disk full'), 'en'), 'disk full');
});

test('CodexAcpView confirmRewind and confirmRewindUndo localize caught backend busy errors in the dialog language', async () => {
  const localizeRewindError = extractLocalizeRewindError();
  const confirmSrc = functionSource(codexSource, 'async function confirmRewind() {');
  const undoSrc = functionSource(codexSource, 'async function confirmRewindUndo() {');

  async function runCatch(which, lang, rejection) {
    const errors = [];
    const deps = {
      rewindTarget: { keepTurns: 1, conversationOnly: false },
      rewindUndoEntry: { keepTurns: 1 },
      activeId: 's1',
      activeIdRef: { current: 's1' },
      rewinding: false,
      rewindUndoing: false,
      rewindInFlightRef: { current: null },
      rewindUndoInFlightRef: { current: null },
      codexCopy: { rewindInFlightBusy: 'busy', rewindUndoDone: 'done' },
      nativeModelServiceLanguage: lang,
      localizeRewindError,
      setRewindError: (msg) => errors.push(msg),
      setRewindUndoError: (msg) => errors.push(msg),
      setRewinding: () => {},
      setRewindUndoing: () => {},
      setRewindTarget: () => {},
      setRewindUndoEntry: () => {},
      setNativeLaneTick: () => {},
      appendNativeSystemItem: () => {},
      getNativeLane: () => ({}),
      rewindNoticeText: () => '',
      reloadSessionAfterRewind: async () => ({ error: null }),
      rewindCheckpoints: { refresh: () => {} },
      invoke: async () => { throw rejection; },
    };
    const src = which === 'undo' ? undoSrc : confirmSrc;
    const name = which === 'undo' ? 'confirmRewindUndo' : 'confirmRewind';
    const fn = new Function('deps', `with (deps) {\n${src}\nreturn ${name};\n}`)(deps);
    await fn();
    return errors.at(-1);
  }

  assert.equal(
    await runCatch('rewind', 'en', new Error('rewind_to_turn: CHECKPOINT_BUSY')),
    'Checkpoints are being updated. Try again shortly.',
  );
  assert.equal(
    await runCatch('rewind', 'ja', new Error('检查点正在更新，请稍后再回退')),
    'チェックポイントを更新中です。しばらくしてから再度お試しください。',
  );
  assert.equal(
    await runCatch('undo', 'en', new Error('undo_last_rewind: CHECKPOINT_BUSY')),
    'Checkpoints are being updated. Try again shortly.',
  );
  assert.equal(
    await runCatch('undo', 'zh-Hans', new Error('CHECKPOINT_BUSY')),
    '检查点正在更新，请稍后再回退',
  );
  assert.equal(
    await runCatch('undo', 'en', new Error('CHECKPOINT_BUSY')),
    'Checkpoints are being updated. Try again shortly.',
  );
  assert.equal(
    await runCatch('rewind', undefined, new Error('CHECKPOINT_BUSY')),
    '检查点正在更新，请稍后再回退',
    'missing language falls back to zh-Hans',
  );
});

// ── CodexAcpView: nativeModelChoices memoization micro-opt ──────────────────

test('CodexAcpView memoizes selectable native models and tests length without building labels', () => {
  assert.doesNotMatch(codexSource, /const nativeModelChoices = selectableModels\(/,
    'unmemoized label mapping per render is removed');
  assert.match(codexSource, /useMemo\(\s*\(\) =>\s*selectableModels\(/,
    'selectableModels is memoized with useMemo');
  assert.match(codexSource, /\{nativeSelectableModels\.length > 0 && \(/,
    'composer gate reads the memoized model list length');
});

// ── KnowledgeView: stale loadColls generation + `+` shortcut / close error reset ──

function makeKbModalDeps(overrides = {}) {
  const state = {
    colls: [],
    activeColl: null,
    collsLoading: false,
    collsLoadError: '',
    addToKb: null,
  };
  const deps = {
    t: dict.zh,
    useCallback: (fn) => fn,
    KB_DOCS_PAGE_SIZE: 200,
    kbCache: { colls: [], allDocs: [], embedInfo: null, model: null },
    allDocsGenerationRef: { current: 0 },
    addToKbCollsLoadRef: { current: 0 },
    capCachedAllDocs: (docs) => docs,
    setColls: (value) => { state.colls = typeof value === 'function' ? value(state.colls) : value; },
    setActiveColl: (value) => { state.activeColl = typeof value === 'function' ? value(state.activeColl) : value; },
    setAllDocs: () => {},
    setAllDocsLoadError: () => {},
    setAllDocsPaging: () => {},
    setEmbedInfo: () => {},
    setKbModel: () => {},
    replaceIndexState: () => {},
    setCollsLoading: (value) => { state.collsLoading = value; },
    setCollsLoadError: (value) => { state.collsLoadError = value; },
    setAddToKb: (value) => { state.addToKb = value; },
    get colls() { return state.colls; },
    setSub: () => {},
    canPickHostFiles: true,
    indexing: false,
    bridge: { files: { pickFiles: async () => ['/picked/a.pdf'], pickFolders: async () => ['/picked/dir'] } },
    inv: async () => ({}),
    invokeTauri: async (command) => (command === 'kb_collection_list' ? [] : []),
    ...overrides,
  };
  return { deps, state };
}

function extractKbPicker(deps) {
  const headers = [
    'const loadColls = useCallback(async () => {',
    'const refreshAddToKbColls = async () => {',
    'const openAddToKbPicker = (paths) => {',
    'const closeAddToKb = () => {',
    'const pickAndAdd = async (kind, { collectionId, singleCollectionShortcut } = {}) => {',
  ];
  const code = headers.map((header) => statementIn(knowledgeSource, header)).join('\n');
  return new Function('deps', `with (deps) {\n${code}\nreturn { loadColls, refreshAddToKbColls, openAddToKbPicker, closeAddToKb, pickAndAdd };\n}`)(deps);
}

const tick = () => new Promise((resolve) => { setTimeout(resolve, 0); });

test('KnowledgeView stale all-docs generation after successful collection list does not report loadFailed', async () => {
  const firstDocs = deferred();
  let docsCalls = 0;
  const { deps, state } = makeKbModalDeps({
    invokeTauri: async (command) => {
      if (command === 'kb_collection_list') return [{ id: 1, name: 'Existing KB' }];
      if (command === 'kb_documents') {
        docsCalls += 1;
        if (docsCalls === 1) return firstDocs.promise;
        return [];
      }
      return {};
    },
  });
  const { refreshAddToKbColls, loadColls } = extractKbPicker(deps);

  const modalRefresh = refreshAddToKbColls();
  // A newer loadColls bumps allDocsGenerationRef while the first kb_documents is in flight.
  const newerReset = loadColls();
  firstDocs.resolve([{ id: 'doc-1' }]);
  await Promise.all([modalRefresh, newerReset]);

  assert.equal(state.colls.length, 1, 'collection list landed in state');
  assert.equal(state.collsLoading, false);
  assert.equal(state.collsLoadError, '', 'stale all-docs page must not mark successful collection list as failed');

  const { deps: deps2, state: state2 } = makeKbModalDeps({
    invokeTauri: async (command) => {
      if (command === 'kb_collection_list') return [{ id: 2, name: 'KB2' }];
      return [];
    },
  });
  const picker2 = extractKbPicker(deps2);
  deps2.allDocsGenerationRef.current = 5;
  const origInvoke = deps2.invokeTauri;
  deps2.invokeTauri = async (command, args) => {
    const res = await origInvoke(command, args);
    if (command === 'kb_documents') deps2.allDocsGenerationRef.current += 1;
    return res;
  };
  assert.equal(await picker2.loadColls(), true, 'loadColls returns true when kb_collection_list succeeded even if docs generation went stale');
  assert.equal(state2.colls.length, 1);
});

test('KnowledgeView `+` shortcut after failed dialog routes through openAddToKbPicker and close clears collsLoadError', async () => {
  let listShouldFail = true;
  const { deps, state } = makeKbModalDeps({
    invokeTauri: async (command) => {
      if (command === 'kb_collection_list') {
        if (listShouldFail) throw new Error('ipc offline');
        return [{ id: 1, name: 'KB One' }];
      }
      return [];
    },
  });
  const picker = extractKbPicker(deps);

  await picker.openAddToKbPicker(['/first.pdf']);
  await tick();
  assert.equal(state.collsLoadError, dict.zh.uiAcpProviders.loadFailed, 'failed open surfaces load error');

  picker.closeAddToKb();
  assert.equal(state.addToKb, null, 'close dismisses picker');
  assert.equal(state.collsLoadError, '', 'close clears collsLoadError');

  // Leftover error from a failed dialog followed by the 0-collection `+` shortcut.
  state.collsLoadError = 'stale failure';
  state.addToKb = null;
  listShouldFail = false;
  await picker.pickAndAdd('files', { singleCollectionShortcut: true });
  assert.deepEqual(state.addToKb, ['/picked/a.pdf'], '0-collection `+` shortcut opens picker with picked paths');
  assert.equal(state.collsLoadError, '', '`+` shortcut clears stale error immediately via openAddToKbPicker');
  await tick();
  assert.equal(state.collsLoadError, '');
  assert.equal(state.collsLoading, false);

  // Leftover error followed by the >=2-collection `+` shortcut.
  state.colls = [{ id: 1, name: 'A' }, { id: 2, name: 'B' }];
  state.collsLoadError = 'stale failure again';
  listShouldFail = false;
  await picker.pickAndAdd('files', { singleCollectionShortcut: true });
  assert.deepEqual(state.addToKb, ['/picked/a.pdf']);
  assert.equal(state.collsLoadError, '');
  await tick();
  assert.equal(state.collsLoadError, '');
  assert.equal(state.collsLoading, false);
});

// ── ToolWelcomeCard: spacing between first sentence and naturalQuestion ─────

let welcomeCardModulePromise = null;
function loadToolWelcomeCard() {
  if (!welcomeCardModulePromise) {
    welcomeCardModulePromise = (async () => {
      const source = readSrc('features', 'tools', 'ToolWelcomeCard.jsx');
      const transformed = await transformWithOxc(source, 'ToolWelcomeCard.jsx');
      const dir = mkdtempSync(path.join(tmpdir(), 'fix940-welcome-card-'));
      symlinkSync(path.join(appDir, 'node_modules'), path.join(dir, 'node_modules'), 'dir');
      writeFileSync(
        path.join(dir, 'icons.mjs'),
        'export const ChevronRight = () => null;\nexport const Sparkles = () => null;\n',
      );
      writeFileSync(
        path.join(dir, 'tool-common.mjs'),
        [
          'globalThis.__fix940WelcomeTools = globalThis.__fix940WelcomeTools || [];',
          'export const tsToolsData = globalThis.__fix940WelcomeTools;',
          'export const tsToolWelcomeData = [];',
          'export const localizeTool = (tool) => tool;',
          '',
        ].join('\n'),
      );
      const code = transformed.code
        .replace('../../components/icons.jsx', './icons.mjs')
        .replace('./tool-common.jsx', './tool-common.mjs');
      writeFileSync(path.join(dir, 'ToolWelcomeCard.mjs'), code);
      const mod = await import(pathToFileURL(path.join(dir, 'ToolWelcomeCard.mjs')).href);
      return mod.default;
    })();
  }
  return welcomeCardModulePromise;
}

async function renderWelcomeParagraph({ desc, naturalQuestion }) {
  if (!globalThis.__fix940WelcomeTools) globalThis.__fix940WelcomeTools = [];
  globalThis.__fix940WelcomeTools.splice(0, globalThis.__fix940WelcomeTools.length, {
    backendId: 'demo-tool',
    title: 'Demo',
    desc,
    icon: null,
    welcomeQueries: ['q1'],
  });
  const ToolWelcomeCard = await loadToolWelcomeCard();
  const html = renderToStaticMarkup(React.createElement(ToolWelcomeCard, {
    toolId: 'demo-tool',
    t: { uiChat: { installedReady: 'Ready', askMe: 'Ask', naturalQuestion } },
    onSend: () => {},
  }));
  const match = html.match(/<p[^>]*>([\s\S]*?)<\/p>/);
  assert.ok(match, 'welcome card summary paragraph rendered');
  return match[1];
}

test('ToolWelcomeCard separates English first sentence and naturalQuestion with a space, keeps CJK clean', async () => {
  assert.equal(
    await renderWelcomeParagraph({
      desc: 'Connect tools to automate work. Extra detail that should be trimmed.',
      naturalQuestion: 'Ask in natural language.',
    }),
    'Connect tools to automate work. Ask in natural language.',
  );
  assert.equal(
    await renderWelcomeParagraph({
      desc: '连接工具即可。更多说明会被截断。',
      naturalQuestion: '自然语言提问即可。',
    }),
    '连接工具即可。自然语言提问即可。',
  );
  assert.equal(
    await renderWelcomeParagraph({
      desc: 'ツールを接続します。詳細は省略されます。',
      naturalQuestion: '自然な言葉で質問できます。',
    }),
    'ツールを接続します。自然な言葉で質問できます。',
  );
});
