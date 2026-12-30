// Composer save-refusal visibility (PR #1014 review P2, round-3):
// the effort-save refusal banner used to live ONLY inside the selected
// model's reasoning controls. Both host bridges refresh the model list
// BEFORE rethrowing a quarantine refusal, so when that refresh omits the
// session-selected model (or empties the list) the controls — and with
// them the localized refusal copy and its recovery guidance — vanished
// from under the user. This suite renders the SHIPPED ComposerModelSelector
// JSX (extracted verbatim from composer-shared.jsx into a generated .jsx
// fixture, the same extract-and-execute doctrine as settings_race's pins)
// through Vite SSR + renderToStaticMarkup and pins the post-failure
// popover-open state:
//   - controls present            → banner stays in its existing placement;
//   - refreshed list omits model  → banner still rendered (standalone branch);
//   - refreshed list empty        → banner still rendered (no early null);
//   - empty list, no failure      → selector stays hidden (unchanged behavior).
//
// Native Code parent boundary (PR #1014 review P2, round-4, zhuowp +
// JensenChen28): the child-side controls above cannot help when the PARENT
// unmounts the child outright. The native Code composer gated its selector
// mount on nonempty model choices, so a degraded/failed recovery refresh
// (which publishes an empty display list) removed the child — the
// effortSaveError state owner — before the refusal could render. The suite
// therefore also extracts the SHIPPED native parent mount JSX verbatim from
// CodexAcpView.jsx, composes it around the real shipped child fixture, and
// pins: selected model → selector rendered; degraded empty list + pending
// refusal → refusal still rendered; empty list without a refusal → nothing.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test, { after } from 'node:test';
import { fileURLToPath } from 'node:url';
import React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createServer } from 'vite';
import { dict } from './helpers/i18n-all.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const appRoot = path.join(here, '..');
const composerSharedPath = path.join(appRoot, 'src', 'features', 'settings', 'composer-shared.jsx');
const codexViewPath = path.join(appRoot, 'src', 'features', 'codex', 'CodexAcpView.jsx');

// The refusal copy the composer catch stores comes straight from the shipped
// dictionaries (the [refusal:<code>] token selects modelSaveRefusals copy;
// the quarantine and removed-record codes are the two whose recovery refresh
// mutates the list, so they are the codes that can delete the banner's old
// render home).
const t = dict.en;
const REFUSAL_COPY = t.uiSettingsDetail.modelSaveRefusals.settings_read_quarantined;
assert.ok(typeof REFUSAL_COPY === 'string' && REFUSAL_COPY.length > 40, 'the shipped quarantine refusal copy must be reachable for the fixture assertions');
// Round-6 review P2: the removed-record refusal now rides the same bridge
// recovery refresh (both host lanes reload the list on that token too), so
// its copy must survive the same list mutations this suite pins.
const REMOVED_REFUSAL_COPY = t.uiSettingsDetail.modelSaveRefusals.record_removed_during_edit;
assert.ok(typeof REMOVED_REFUSAL_COPY === 'string' && REMOVED_REFUSAL_COPY.length > 40, 'the shipped removed-record refusal copy must be reachable for the fixture assertions');

// Static i18n imports must run BEFORE globalThis.window exists: the
// memory-refusal UMD attaches to `window` when present and the .mjs surface
// then fails its globalThis check (see stock_quote_unit_fixture's window stub).
const hadWindow = Object.prototype.hasOwnProperty.call(globalThis, 'window');

const fixturePath = path.join(os.tmpdir(), `pinvou-composer-refusal-fixture-${process.pid}-${Date.now()}.jsx`);
const nativeFixturePath = path.join(os.tmpdir(), `pinvou-native-mount-fixture-${process.pid}-${Date.now()}.jsx`);

/** Extract the shipped component and wrap it in a stubbed render harness. */
function buildComposerFixture() {
  // Classic JSX transform (below) compiles JSX to React.createElement calls;
  // the harness binds `React` to the real instance the test hands over on
  // globalThis (same installed copy react-dom/server renders), so the
  // fixture needs no import at all and stays free of bare specifiers that
  // cannot resolve from os.tmpdir (where it lives, never inside the repo).
  const source = fs.readFileSync(composerSharedPath, 'utf8').replace(/\r\n/g, '\n');
  const startMarker = 'const ComposerModelSelector = ({';
  const start = source.indexOf(startMarker);
  assert.ok(start >= 0, 'ComposerModelSelector must stay extractable');
  const endBoundary = source.indexOf('// 产物 HTML 预览', start);
  assert.ok(endBoundary > start, 'the component end boundary comment must stay in place');
  const end = source.lastIndexOf('};', endBoundary);
  assert.ok(end > start, 'ComposerModelSelector must close before the end boundary');
  const sliced = source.slice(start, end + 2);

  // Stub scope mirrors settings_race's extract-and-execute pins: everything
  // NOT under test is a double; the component's own JSX, gates and early
  // return are the shipped code. The useState queue replays the exact hook
  // order of the post-failure render (open stays true — the save flow only
  // closes the popover on success — with effortSaveError already set).
  const stubs = [
    'const useState = (initial) => {',
    '  const queue = globalThis.__PINVOU_FIXTURE_HOOK_QUEUE__;',
    "  if (!queue || !queue.length) throw new Error('fixture useState queue exhausted');",
    '  return queue.shift();',
    '};',
    'const useRef = (initial) => ({ current: initial });',
    'const useEffect = () => {};',
    "const can = (capability) => capability === 'sessionModelSwitch';",
    'const bridge = { available: true, models: {}, interaction: {} };',
    'const ComposerPopover = ({ open, children }) => (open ? <div data-testid="fixture-popover">{children}</div> : null);',
    'const ReasoningTierPicker = ({ tiers }) => <div data-testid="fixture-tiers">{(tiers || []).join("|")}</div>;',
    'const Cpu = () => null;',
    'const ChevronDown = () => null;',
    'const Check = () => null;',
    'const Plus = () => null;',
    'const Users = () => null;',
    'const useModelReasoningTierState = () => globalThis.__PINVOU_FIXTURE_TIER_STATE__;',
    'const visibleUserModels = (models) => (models || []).filter((m) => m && m.id);',
    'const groupModelsForSelector = (models) => ({ preset: [], custom: models });',
    'const selectorMainLabel = (m) => (m && (m.model || m.id)) || \'\';',
    'const selectorSubLabel = (m) => (m && m.base_url) || \'\';',
    'const normalizeStoredReasoningEffort = (_m, stored) => stored || null;',
    'const parseSaveRefusal = () => ({ code: null, message: \'\' });',
    'const refusalCopyFor = () => null;',
  ].join('\n');
  fs.writeFileSync(fixturePath, `const React = globalThis.__PINVOU_FIXTURE_REACT__;\n${stubs}\n\n${sliced}\n\nexport { ComposerModelSelector };\n`);
  return { start, end };
}

buildComposerFixture();

/**
 * Extract the shipped native Code parent mount of ComposerModelSelector
 * (CodexAcpView.jsx, verbatim, anchor comment through the element close).
 * The reviewed defect lived exactly here: gating this mount on model
 * choices unmounted the child — the refusal's state owner — whenever the
 * recovery refresh published an empty display list. The static ban and the
 * behavioral pins below keep the mount unconditional.
 */
function buildNativeMountFixture() {
  const source = fs.readFileSync(codexViewPath, 'utf8').replace(/\r\n/g, '\n');
  const anchor = '{/* The selector must stay mounted';
  const start = source.indexOf(anchor);
  assert.ok(start >= 0, 'the native mount anchor comment must stay in place');
  const elementStart = source.indexOf('<ComposerModelSelector', start);
  assert.ok(elementStart > start, 'the native mount must render ComposerModelSelector after the anchor');
  // Slice through the next sibling so a re-introduced mount gate (whatever
  // it keys on) lands INSIDE the fixture, parses, and is caught by the
  // behavioral pins below — not merely by a parse error.
  const end = source.indexOf('<ComposerToolMenu', elementStart);
  assert.ok(end > elementStart, 'the native mount region must end before ComposerToolMenu');
  const sliced = source.slice(start, end).trimEnd();
  assert.ok(!sliced.includes('nativeModelChoices'), 'the native mount must not be gated on model choices');

  // Bindings mirror the shipped native call site; `bs`/`selectedId` stay
  // render-time globals so each scenario can drive its own bridge state.
  const prelude = [
    'const React = globalThis.__PINVOU_FIXTURE_REACT__;',
    'const ComposerModelSelector = globalThis.__PINVOU_FIXTURE_CHILD_COMPONENT__;',
    'const NativeModelSelectorMount = () => {',
    '  const state = globalThis.__PINVOU_FIXTURE_NATIVE_STATE__;',
    '  const t = globalThis.__PINVOU_FIXTURE_T__;',
    '  const bs = state.bs;',
    '  const onGotoModelSettings = () => {};',
    '  const activeId = state.activeId;',
    '  const nativeSessionModelId = state.selectedId;',
    '  const busy = false;',
    '  const working = false;',
    '  const switchNativeModel = () => {};',
    '  const nativeMultiAgentEnabled = false;',
    '  const nativeMultiAgentAvailable = true;',
    '  const switchNativeMultiAgent = () => {};',
    '  return (',
    '    <>',
    `      ${sliced}`,
    '    </>',
    '  );',
    '};',
    'export { NativeModelSelectorMount };',
  ].join('\n');
  fs.writeFileSync(nativeFixturePath, `${prelude}\n`);
}

buildNativeMountFixture();

globalThis.window = globalThis.window || { TauriBridge: undefined };
// Hand the fixture the REAL React instance the SSR renderer uses, so the
// extracted component builds genuine elements despite the stubbed scope.
globalThis.__PINVOU_FIXTURE_REACT__ = React;
const vite = await createServer({
  configFile: false,
  // fileURLToPath is the portable form of an absolute root (URL pathname is
  // percent-encoded on POSIX and not a native path on Windows).
  root: fileURLToPath(new URL('..', import.meta.url)),
  logLevel: 'error',
  // Classic JSX transform for the generated fixture (see buildComposerFixture):
  // no bare jsx-runtime specifier has to resolve from the temp dir.
  esbuild: { jsx: 'transform', jsxFactory: 'React.createElement' },
  // One-shot SSR module load: no watcher (ENOSPC-safe), no dep discovery.
  server: { middlewareMode: true, watch: null },
  optimizeDeps: { noDiscovery: true },
});
const { ComposerModelSelector } = await vite.ssrLoadModule(fixturePath);
// Compose the shipped native parent mount around the REAL shipped child:
// the parent-boundary regression must exercise the actual parent→child
// handoff, not another double of the selector.
globalThis.__PINVOU_FIXTURE_CHILD_COMPONENT__ = ComposerModelSelector;
globalThis.__PINVOU_FIXTURE_T__ = t;
const { NativeModelSelectorMount } = await vite.ssrLoadModule(nativeFixturePath);

after(async () => {
  await vite.close();
  fs.rmSync(fixturePath, { force: true });
  fs.rmSync(nativeFixturePath, { force: true });
  if (!hadWindow) delete globalThis.window;
});

const noop = () => {};
const TIER_STATE = {
  isLocalCompatible: true,
  probePending: false,
  reasoningEffortTiers: ['off', 'low', 'medium', 'high'],
  noControlThinking: false,
  reasoningEffortDisplay: 'high',
};
const SELECTED = { id: 'model-selected', model: 'gpt-x', base_url: 'http://127.0.0.1:8000/v1', preset: 'openai_compatible' };
const SURVIVOR = { id: 'model-survivor', model: 'other-model', base_url: 'http://127.0.0.1:8001/v1', preset: 'openai_compatible' };

/** Render the shipped component in the given post-failure list/error state. */
function renderPostFailure({ savedModels, selectedId, effortSaveError }) {
  // Hook order pinned to the shipped component's useState call sequence:
  // open, multiAgentBusy, multiAgentRevealing, effortSaveError. An extra
  // entry would go unnoticed, a missing one exhausts the queue and throws.
  globalThis.__PINVOU_FIXTURE_HOOK_QUEUE__ = [
    [true, noop], // open — a failed save keeps the popover open
    [false, noop], // multiAgentBusy
    [false, noop], // multiAgentRevealing
    [effortSaveError, noop], // set by the localized catch before this render
  ];
  globalThis.__PINVOU_FIXTURE_TIER_STATE__ = TIER_STATE;
  return renderToStaticMarkup(React.createElement(ComposerModelSelector, {
    t,
    bs: {
      savedModels,
      activeSessionId: 'session-1',
      activeModelId: selectedId,
      currentSessionModelId: selectedId,
      busy: false,
    },
  }));
}

test('the effort-save refusal banner stays visible across the model-list refresh', () => {
  // Sanity + existing placement: with the selected model still listed the
  // banner renders inside the reasoning controls (next to the tier picker).
  const withControls = renderPostFailure({
    savedModels: [SELECTED],
    selectedId: SELECTED.id,
    effortSaveError: REFUSAL_COPY,
  });
  assert.ok(withControls.includes('data-testid="composer-effort-save-error"'), 'the banner must carry the composer-effort-save-error testid');
  assert.ok(withControls.includes('data-testid="fixture-tiers"'), 'the reasoning controls must render alongside the banner');
  assert.ok(withControls.includes(REFUSAL_COPY), 'the localized refusal copy must render verbatim when the controls are present');

  // The regression itself: the quarantine recovery refresh drops the selected
  // model, the reasoning controls unmount, and the banner must survive in its
  // standalone branch (pre-fix this render lost the copy entirely).
  const changedList = renderPostFailure({
    savedModels: [SURVIVOR],
    selectedId: SELECTED.id,
    effortSaveError: REFUSAL_COPY,
  });
  assert.ok(changedList.includes('data-testid="composer-effort-save-error"'), 'the banner must survive a refresh that omits the selected model');
  assert.ok(changedList.includes(REFUSAL_COPY), 'the localized refusal copy must still render after the selected model disappears');
  assert.ok(!changedList.includes('data-testid="fixture-tiers"'), 'the reasoning controls are gone in this scenario; the banner must not depend on them');

  // The recovery refresh can empty the list entirely: the component must not
  // take the "no models" early return while a refusal is pending to show.
  const emptyList = renderPostFailure({
    savedModels: [],
    selectedId: SELECTED.id,
    effortSaveError: REFUSAL_COPY,
  });
  assert.ok(emptyList.includes('data-testid="composer-effort-save-error"'), 'the banner must survive a refresh that empties the list');
  assert.ok(emptyList.includes(REFUSAL_COPY), 'the localized refusal copy must still render when the refreshed list is empty');
  assert.ok(emptyList.includes(t.modelNonePick), 'the empty-list render keeps the selector trigger so the popover stays anchored');

  // Round-6 review P2: the removed-record refusal now triggers the same
  // bridge recovery refresh on both host lanes, so its copy rides the same
  // list mutation (an edit-intent save whose selected id vanished reloads a
  // list that omits the removed row). The standalone branch must carry the
  // removed-record guidance through the emptied list identically.
  const removedEmptyList = renderPostFailure({
    savedModels: [],
    selectedId: SELECTED.id,
    effortSaveError: REMOVED_REFUSAL_COPY,
  });
  assert.ok(removedEmptyList.includes('data-testid="composer-effort-save-error"'), 'the removed-record banner must survive the recovery refresh that empties the list');
  assert.ok(removedEmptyList.includes(REMOVED_REFUSAL_COPY), 'the removed-record refusal copy must still render when the refreshed list is empty');
  assert.ok(removedEmptyList.includes(t.modelNonePick), 'the empty-list render keeps the selector trigger for the removed-record refusal too');
});

test('an empty list without a pending refusal keeps hiding the selector', () => {
  const emptyNoError = renderPostFailure({
    savedModels: [],
    selectedId: null,
    effortSaveError: '',
  });
  assert.equal(emptyNoError, '', 'the pre-existing no-models early return must stay byte-identical when nothing needs reporting');
  assert.ok(!emptyNoError.includes('composer-effort-save-error'), 'no banner may render without a stored refusal');
});

/** Render the shipped native parent mount wrapping the shipped child selector. */
function renderNativeMount({ savedModels, selectedId, effortSaveError, open = true }) {
  // Same hook-order pin as renderPostFailure: the queue is consumed by the
  // SHIPPED child rendered underneath the shipped parent mount.
  globalThis.__PINVOU_FIXTURE_HOOK_QUEUE__ = [
    [open, noop], // open — a failed save keeps the popover open
    [false, noop], // multiAgentBusy
    [false, noop], // multiAgentRevealing
    [effortSaveError, noop], // set by the localized catch before this render
  ];
  // The child fixture's stubbed hook reads this global (the shipped slice
  // destructures the hook result, so an unset global throws on an isolated
  // run). Initialize it here too — round-6 review P3: relying on an earlier
  // test's renderPostFailure call to have set it left the native-parent test
  // unrunnable on its own (a --test-name-pattern run over just that test).
  globalThis.__PINVOU_FIXTURE_TIER_STATE__ = TIER_STATE;
  globalThis.__PINVOU_FIXTURE_NATIVE_STATE__ = {
    activeId: 'session-1',
    selectedId,
    bs: {
      savedModels,
      activeSessionId: 'session-1',
      activeModelId: selectedId,
      currentSessionModelId: selectedId,
      busy: false,
    },
  };
  return renderToStaticMarkup(React.createElement(NativeModelSelectorMount));
}

test('the native Code parent keeps the refusal visible across a degraded recovery refresh', () => {
  // Start state: a selected model is listed, so the native parent renders the
  // selector trigger (the popover starts closed).
  const mounted = renderNativeMount({
    savedModels: [SELECTED],
    selectedId: SELECTED.id,
    effortSaveError: '',
    open: false,
  });
  assert.ok(mounted.includes('gpt-x'), 'the native parent must render the selector while a model is selected');

  // The reviewed parent transition (zhuowp + JensenChen28 P2): the refused
  // save's recovery refresh publishes a degraded EMPTY display list before
  // the refusal rethrows. The mount must not gate on model choices — the
  // child (the effortSaveError state owner) stays mounted through the
  // shipped parent JSX and the localized refusal stays visible. Pre-fix,
  // this render produced empty markup: the parent dropped the child and the
  // notice with it.
  const degraded = renderNativeMount({
    savedModels: [],
    selectedId: SELECTED.id,
    effortSaveError: REFUSAL_COPY,
  });
  assert.ok(degraded.includes('data-testid="composer-effort-save-error"'), 'the refusal banner must survive the degraded empty recovery list at the parent boundary');
  assert.ok(degraded.includes(REFUSAL_COPY), 'the localized refusal copy must render through the shipped native parent mount');

  // Round-6 review P2: the removed-record refusal rides the same recovery
  // refresh (both host lanes reload the list on that token), and the
  // composer's own effort save is an edit-intent save that receives exactly
  // that refusal when the selected model was removed mid-edit. The refreshed
  // list omits the removed row, so the parent boundary must carry the
  // removed-record banner identically.
  const removedDegraded = renderNativeMount({
    savedModels: [],
    selectedId: SELECTED.id,
    effortSaveError: REMOVED_REFUSAL_COPY,
  });
  assert.ok(removedDegraded.includes('data-testid="composer-effort-save-error"'), 'the removed-record banner must survive the removed-refusal recovery refresh at the parent boundary');
  assert.ok(removedDegraded.includes(REMOVED_REFUSAL_COPY), 'the removed-record refusal copy must render through the shipped native parent mount');

  // Unchanged behavior: an empty list without a pending refusal keeps the
  // native parent rendering nothing (the child's own guard hides it).
  const hidden = renderNativeMount({
    savedModels: [],
    selectedId: null,
    effortSaveError: '',
    open: false,
  });
  assert.equal(hidden, '', 'an empty list without a refusal must keep the native selector hidden');
});
